mod revision_merge;
mod revision_projection;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};

use anyhow::Context;
use chrono::Utc;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use revision_merge::{
    PureAppendDelta, RevisionGraphMergeSummary, RevisionMergeRecordsInput,
    classify_pure_append_chunks, collect_revision_graph_targets_with_connection,
    merge_revision_graph_records_with_connection, select_latest_revision_extraction_records,
};
use revision_projection::{
    AuthorizedRevisionProjectionInput, RevisionReconcileProjectionPlan,
    authorized_preserve_or_empty_snapshot, execute_authorized_revision_projection,
    is_graph_reconcile_chunk_text_eligible, revision_reconcile_projection_plan, union_targeted_ids,
};

use crate::{
    app::state::AppState,
    domains::ops::{ASYNC_OP_STATUS_READY, GRAPH_STATUS_EMPTY, GRAPH_STATUS_READY},
    infra::knowledge_plane::IngestRevisionWriteAuthority,
    infra::repositories::{
        self, ChunkRow, DocumentRow, RuntimeGraphSnapshotRow, content_chunk_repository,
        content_document_head_repository, content_document_repository, content_revision_repository,
        runtime_graph_repository::{RuntimeGraphRebuildCoordination, RuntimeGraphRebuildGuard},
    },
    services::{
        graph::backfill::{
            GraphReextractCandidate, GraphReextractOutcome, REEXTRACT_MAX_BATCH_SIZE,
            enqueue_graph_reextract_jobs,
        },
        graph::error::GraphServiceError,
        graph::extract::{
            GRAPH_EXTRACTION_VERSION, GraphExtractionCandidateSet, extraction_lifecycle_from_json,
            extraction_lifecycle_from_record, extraction_recovery_summary_from_json,
            extraction_recovery_summary_from_record, repair_graph_extraction_candidate_set,
            repair_graph_extraction_normalized_json,
        },
        graph::merge::{
            GraphMergeScope, MergeChunkInput, RebuildGraphStaging,
            merge_chunk_graph_candidates_with_connection,
        },
        graph::projection::{
            GraphProjectionOutcome, GraphProjectionScope, admit_topology_preparation,
            next_projection_version, project_rebuilt_graph,
        },
        graph::service::GraphRebuildRecovery,
        graph::summary::PendingGraphSummaryRefresh,
        ingest::cancellation::ensure_not_cancelled,
    },
    shared::extraction::text_quality::is_graph_extraction_text_eligible,
};

const MIN_REBUILD_PUBLICATION_FLOOR_PERCENT: usize = 90;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ReadyGraphDocument {
    workspace_id: Uuid,
    revision_id: Uuid,
    activated_by_attempt_id: Option<Uuid>,
    graph_contribution_count: Option<usize>,
}

impl ReadyGraphDocument {
    fn contributes(&self) -> bool {
        self.graph_contribution_count.is_some_and(|count| count > 0)
    }
}

#[derive(Debug)]
enum RebuildTransactionOutcome {
    Published(GraphProjectionOutcome),
    CoverageRejected(RebuildCoverageFailure),
}

pub(crate) async fn rebuild_library_graph(
    state: &AppState,
    library_id: Uuid,
    recovery_policy: GraphRebuildRecovery,
) -> Result<GraphProjectionOutcome, GraphServiceError> {
    let coordination = match recovery_policy {
        GraphRebuildRecovery::DerivedOnly(coordination) => coordination,
        GraphRebuildRecovery::AdmitReextraction => RuntimeGraphRebuildCoordination::Optimistic,
    };
    let mut guard = match repositories::acquire_runtime_library_graph_rebuild_guard(
        &state.persistence.postgres,
        library_id,
        coordination,
    )
    .await
    .context("failed to acquire atomic runtime graph rebuild guard")?
    {
        repositories::RuntimeGraphRebuildGuardAcquireOutcome::Acquired(guard) => guard,
        repositories::RuntimeGraphRebuildGuardAcquireOutcome::LibraryNotFound => {
            return Err(GraphServiceError::LibraryNotFound { library_id });
        }
        repositories::RuntimeGraphRebuildGuardAcquireOutcome::Busy => {
            return Err(GraphServiceError::WriteContention {
                message: "graph rebuild admission or library lifecycle fence is busy".to_string(),
            });
        }
    };

    match rebuild_library_graph_in_transaction(state, library_id, &mut guard).await {
        Ok(RebuildTransactionOutcome::Published(outcome)) => {
            guard.commit().await.context("failed to commit atomic runtime graph rebuild")?;
            admit_topology_preparation(state, library_id).await;
            Ok(outcome)
        }
        Ok(RebuildTransactionOutcome::CoverageRejected(failure)) => {
            guard.rollback().await.context("failed to roll back rejected runtime graph rebuild")?;
            let recovery = match recovery_policy {
                GraphRebuildRecovery::DerivedOnly(_) => None,
                GraphRebuildRecovery::AdmitReextraction => Some(
                    enqueue_graph_reextract_jobs(state, library_id, &failure.recovery_candidates)
                        .await,
                ),
            };
            Err(failure.into_graph_error(library_id, recovery.as_ref()))
        }
        Err(error) => {
            let rollback_result =
                guard.rollback().await.context("failed to roll back atomic runtime graph rebuild");
            match rollback_result {
                Ok(()) => Err(error),
                Err(rollback_error) => Err(rollback_error.context(error.to_string()).into()),
            }
        }
    }
}

#[expect(
    clippy::cognitive_complexity,
    reason = "atomic library rebuild coordinates snapshot, cursor, merge and projection phases"
)]
async fn rebuild_library_graph_in_transaction(
    state: &AppState,
    library_id: Uuid,
    guard: &mut RuntimeGraphRebuildGuard,
) -> Result<RebuildTransactionOutcome, GraphServiceError> {
    let scheduled = guard.is_scheduled();
    let connection = guard.connection();
    let started = std::time::Instant::now();
    tracing::info!(%library_id, phase = "planning", "runtime graph rebuild phase");
    let scheduled_source_truth = if scheduled {
        repositories::catalog_repository::find_library_source_truth_version(&mut *connection, library_id)
            .await
            .context("failed to read library source_truth_version while planning rebuild")?
    } else {
        None
    };
    let snapshot =
        repositories::get_runtime_graph_snapshot_with_executor(&mut *connection, library_id)
            .await
            .context("failed to load graph snapshot while planning rebuild")?;
    let projection_version = next_projection_version(snapshot.as_ref());
    let ready_documents =
        load_ready_graph_documents_with_connection(connection, library_id).await?;
    let baseline_document_ids = load_rebuild_baseline_document_ids_with_connection(
        connection,
        library_id,
        snapshot.as_ref(),
        &ready_documents,
    )
    .await?;
    let contributing_revisions: Vec<_> = ready_documents
        .values()
        .filter(|document| document.contributes())
        .map(|document| document.revision_id)
        .collect();
    let mut extractions =
        repositories::runtime_graph_repository::RuntimeGraphRebuildExtractionCursor::open(
            connection,
            library_id,
            GRAPH_EXTRACTION_VERSION,
            &contributing_revisions,
        )
        .await
        .context("failed to reload runtime graph extraction records for rebuild")?;

    let first_batch = extractions
        .next_batch(connection)
        .await
        .context("failed to fetch runtime graph rebuild extraction")?;
    if first_batch.is_empty() {
        extractions.close(connection).await.context("failed to close rebuild extraction cursor")?;
        let coverage = match assess_rebuild_coverage(
            projection_version,
            &ready_documents,
            &baseline_document_ids,
            &BTreeSet::new(),
        ) {
            Ok(coverage) => coverage,
            Err(failure) => return Ok(RebuildTransactionOutcome::CoverageRejected(failure)),
        };
        if let Some(error) = empty_rebuild_conflict(
            library_id,
            snapshot.as_ref(),
            &ready_documents,
            coverage,
            "no stored graph extractions were eligible for this rebuild",
        ) {
            return Err(error);
        }
        tracing::info!(%library_id, phase = "projection", elapsed_seconds = started.elapsed().as_secs(), "runtime graph rebuild phase");
        let projection = project_rebuilt_graph(
            state,
            guard,
            &GraphProjectionScope::new(library_id, projection_version),
        )
        .await?;
        return Ok(RebuildTransactionOutcome::Published(projection));
    }

    tracing::info!(%library_id, phase = "merge", elapsed_seconds = started.elapsed().as_secs(), "runtime graph rebuild phase");
    let cursor_context = RebuildExtractionCursorContext {
        scope: &GraphMergeScope::new(library_id, projection_version),
        ready_documents: &ready_documents,
        scheduled_source_truth,
        started,
    };
    merge_rebuild_extraction_cursor_with_connection(
        state,
        connection,
        &cursor_context,
        &mut extractions,
        first_batch,
    )
    .await?;
    extractions.close(connection).await.context("failed to close rebuild extraction cursor")?;

    // Final transactional support synchronization recounts all targets. Coverage
    // depends on admitted identities, not the preliminary support counters.
    tracing::info!(%library_id, phase = "coverage", elapsed_seconds = started.elapsed().as_secs(), "runtime graph rebuild phase");
    let projected_document_ids =
        load_projection_document_ids_with_connection(connection, library_id, projection_version)
            .await?;

    let coverage = match assess_rebuild_coverage(
        projection_version,
        &ready_documents,
        &baseline_document_ids,
        &projected_document_ids,
    ) {
        Ok(coverage) => coverage,
        Err(failure) => return Ok(RebuildTransactionOutcome::CoverageRejected(failure)),
    };

    let has_merged_graph = repositories::admitted_runtime_graph_exists_with_connection(
        &mut *connection,
        library_id,
        projection_version,
    )
    .await
    .context("failed to check rebuilt graph nodes and edges")?;

    if !has_merged_graph
        && let Some(error) = empty_rebuild_conflict(
            library_id,
            snapshot.as_ref(),
            &ready_documents,
            coverage,
            "the rebuilt graph produced no admitted nodes or edges",
        )
    {
        return Err(error);
    }

    if let Some(expected) = scheduled_source_truth {
        ensure_scheduled_source_unchanged(&state.persistence.postgres, library_id, expected)
            .await?;
    }
    let projection_scope = GraphProjectionScope::new(library_id, projection_version);
    tracing::info!(%library_id, phase = "projection", elapsed_seconds = started.elapsed().as_secs(), "runtime graph rebuild phase");
    let projection = project_rebuilt_graph(state, guard, &projection_scope).await?;
    Ok(RebuildTransactionOutcome::Published(projection))
}

struct RebuildExtractionCursorContext<'a> {
    scope: &'a GraphMergeScope,
    ready_documents: &'a BTreeMap<Uuid, ReadyGraphDocument>,
    scheduled_source_truth: Option<i64>,
    started: std::time::Instant,
}

async fn ensure_scheduled_source_unchanged(
    pool: &sqlx::PgPool,
    library_id: Uuid,
    expected_source_truth: i64,
) -> Result<(), GraphServiceError> {
    // Never wait for a second connection while holding the rebuild guard;
    // when the pool has no spare slot, fall back to the repeatable-read
    // serialization check in `advance_source_truth`.
    let Some(mut connection) = pool.try_acquire() else {
        return Ok(());
    };
    let current = repositories::catalog_repository::find_library_source_truth_version(
        &mut *connection,
        library_id,
    )
    .await
    .context("failed to re-check library source_truth_version during scheduled rebuild")?;
    drop(connection);
    if current != Some(expected_source_truth) {
        tracing::info!(
            %library_id,
            expected_source_truth,
            current_source_truth = ?current,
            "aborting scheduled graph rebuild early because library source changed",
        );
        return Err(GraphServiceError::WriteContention {
            message: "library source changed during scheduled graph rebuild".to_string(),
        });
    }
    Ok(())
}

struct PreparedRebuildExtraction {
    document: DocumentRow,
    chunk: ChunkRow,
    merge_scope: GraphMergeScope,
    candidates: GraphExtractionCandidateSet,
    extraction_recovery: Option<crate::domains::graph_quality::ExtractionRecoverySummary>,
}

struct PreparedRebuildEvidenceChunk {
    document: DocumentRow,
    chunk: ChunkRow,
    scope: GraphMergeScope,
    targets: Vec<repositories::GraphEvidenceTarget>,
}

#[expect(
    clippy::cognitive_complexity,
    reason = "rebuild extraction cursor stages batches, flushes chunk evidence and writes deduplicated nodes and edges"
)]
async fn merge_rebuild_extraction_cursor_with_connection(
    state: &AppState,
    connection: &mut sqlx::PgConnection,
    context: &RebuildExtractionCursorContext<'_>,
    extractions: &mut repositories::RuntimeGraphRebuildExtractionCursor,
    mut batch: Vec<repositories::RuntimeGraphRebuildExtractionRow>,
) -> Result<(), GraphServiceError> {
    let RebuildExtractionCursorContext {
        scope,
        ready_documents,
        scheduled_source_truth,
        started,
    } = *context;
    let mut staging = RebuildGraphStaging::new(scope.library_id, scope.projection_version);
    let mut batches = 0usize;
    let mut records = 0usize;
    while !batch.is_empty() {
        let batch_len = batch.len();
        let document_ids: Vec<_> = batch.iter().map(|record| record.document_id).collect();
        let chunk_ids: Vec<_> = batch.iter().map(|record| record.chunk_id).collect();
        let revision_ids: Vec<_> = batch
            .iter()
            .filter_map(|record| {
                extraction_lifecycle_from_json(record.lifecycle.as_ref()).revision_id
            })
            .collect();
        let identities = repositories::runtime_graph_repository::load_rebuild_identities(
            connection,
            &document_ids,
            &revision_ids,
            &chunk_ids,
        )
        .await
        .context("failed to prefetch rebuild source identities")?;
        let mut filtered_artifacts = Vec::new();
        let mut evidence_chunks = Vec::with_capacity(batch_len);
        for record in batch {
            let expected_completion = ready_documents.get(&record.document_id);
            let Some(prepared) =
                prepare_rebuild_extraction_record(scope, expected_completion, &identities, record)?
            else {
                continue;
            };
            let staged = staging.stage_chunk(
                &state.bulk_ingest_hardening_services.graph_quality_guard,
                &prepared.merge_scope,
                MergeChunkInput {
                    document: &prepared.document,
                    chunk: &prepared.chunk,
                    candidates: &prepared.candidates,
                    extraction_recovery: prepared.extraction_recovery.as_ref(),
                },
            );
            filtered_artifacts.extend(staged.filtered_artifacts);
            if !staged.evidence_targets.is_empty() {
                evidence_chunks.push(PreparedRebuildEvidenceChunk {
                    document: prepared.document,
                    chunk: prepared.chunk,
                    scope: prepared.merge_scope,
                    targets: staged.evidence_targets,
                });
            }
        }
        if !filtered_artifacts.is_empty() {
            repositories::bulk_create_runtime_graph_filtered_artifacts_with_executor(
                &mut *connection,
                scope.library_id,
                &filtered_artifacts,
            )
            .await
            .context("failed to persist filtered graph artifacts during rebuild")?;
        }
        if !evidence_chunks.is_empty() {
            let evidence_contexts: Vec<_> = evidence_chunks
                .iter()
                .map(|item| repositories::GraphEvidenceChunkContext {
                    library_id: item.scope.library_id,
                    document_id: Some(item.document.id),
                    revision_id: item.scope.revision_id,
                    activated_by_attempt_id: item.scope.activated_by_attempt_id,
                    chunk_id: Some(item.chunk.id),
                    source_file_name: Some(&item.document.external_key),
                    evidence_text: &item.chunk.content,
                    confidence_score: None,
                    targets: &item.targets,
                })
                .collect();
            repositories::bulk_create_runtime_graph_evidence_for_chunks_with_executor(
                &mut *connection,
                scope.library_id,
                &evidence_contexts,
            )
            .await
            .context("failed to persist rebuild chunk graph evidence")?;
        }
        batches += 1;
        records += batch_len;
        if batches == 1 || batches.is_multiple_of(16) {
            tracing::info!(library_id = %scope.library_id, batches, records, elapsed_seconds = started.elapsed().as_secs(), "runtime graph rebuild merge progress");
            if let Some(expected) = scheduled_source_truth {
                ensure_scheduled_source_unchanged(
                    &state.persistence.postgres,
                    scope.library_id,
                    expected,
                )
                .await?;
            }
        }
        batch = extractions
            .next_batch(connection)
            .await
            .context("failed to fetch runtime graph rebuild extraction")?;
    }
    if let Some(expected) = scheduled_source_truth {
        ensure_scheduled_source_unchanged(
            &state.persistence.postgres,
            scope.library_id,
            expected,
        )
        .await?;
    }
    staging.flush_to_connection(connection).await?;
    tracing::info!(library_id = %scope.library_id, batches, records, elapsed_seconds = started.elapsed().as_secs(), "runtime graph rebuild merge complete");
    Ok(())
}

fn prepare_rebuild_extraction_record(
    scope: &GraphMergeScope,
    expected_completion: Option<&ReadyGraphDocument>,
    identities: &repositories::runtime_graph_repository::RuntimeGraphRebuildIdentities,
    record: repositories::runtime_graph_repository::RuntimeGraphRebuildExtractionRow,
) -> Result<Option<PreparedRebuildExtraction>, GraphServiceError> {
    if record.status != ASYNC_OP_STATUS_READY {
        return Ok(None);
    }
    let Some(document_row) = identities.documents.get(&record.document_id) else {
        return Ok(None);
    };
    if record.library_id != scope.library_id
        || document_row.library_id != scope.library_id
        || document_row.deleted_at.is_some()
    {
        return Ok(None);
    }
    let Some(document_head) = identities.heads.get(&record.document_id) else {
        return Ok(None);
    };
    let extraction_lifecycle = extraction_lifecycle_from_json(record.lifecycle.as_ref());
    let Some(revision_id) = extraction_lifecycle.revision_id else {
        return Ok(None);
    };
    let Some(expected_completion) = expected_completion else {
        return Ok(None);
    };
    if !expected_completion.contributes()
        || expected_completion.revision_id != revision_id
        || expected_completion.activated_by_attempt_id
            != extraction_lifecycle.activated_by_attempt_id
        || active_readable_revision_id(document_head) != Some(revision_id)
    {
        return Ok(None);
    }
    let Some(revision) = identities.revisions.get(&revision_id) else {
        return Ok(None);
    };
    if revision.document_id != record.document_id
        || revision.workspace_id != document_row.workspace_id
        || revision.library_id != scope.library_id
    {
        return Ok(None);
    }
    let Some(chunk_row) = identities.chunks.get(&record.chunk_id) else {
        return Ok(None);
    };
    if chunk_row.revision_id != revision_id
        || !is_graph_reconcile_chunk_text_eligible(&chunk_row.normalized_text)
    {
        return Ok(None);
    }

    let document = synthesize_document_row(document_row, document_head, Some(revision));
    let chunk =
        synthesize_chunk_row(chunk_row, document_row.id, scope.library_id, revision.created_at);
    let extraction_recovery =
        extraction_recovery_summary_from_json(record.recovery_summary.as_ref());
    let candidates = repaired_graph_extraction_candidates(record.normalized_output_json)
        .with_context(|| {
            format!(
                "failed to decode normalized graph extraction for document {} chunk {}",
                record.document_id, record.chunk_id
            )
        })?;
    if candidates.entities.is_empty() && candidates.relations.is_empty() {
        return Ok(None);
    }

    let merge_scope = scope
        .clone()
        .with_lifecycle(Some(revision_id), extraction_lifecycle.activated_by_attempt_id);
    Ok(Some(PreparedRebuildExtraction {
        document,
        chunk,
        merge_scope,
        candidates,
        extraction_recovery,
    }))
}

#[derive(Debug, Clone)]
pub struct RevisionGraphReconcileOutcome {
    pub projection: GraphProjectionOutcome,
    pub graph_contribution_count: usize,
    pub graph_ready: bool,
    pub pending_summary_refresh: Option<PendingGraphSummaryRefresh>,
    /// Chunks whose stored graph candidates were withheld because their text is
    /// low-confidence and therefore not reliable relation evidence. Reported in
    /// the graph stage details; `graph_ready` keeps its layer-completion meaning.
    pub text_ineligible_chunk_count: usize,
}

pub(crate) async fn reconcile_revision_graph_authorized(
    state: &AppState,
    authority: IngestRevisionWriteAuthority,
    document_id: Uuid,
    connection: &mut sqlx::PgConnection,
    cancellation_token: &CancellationToken,
) -> Result<RevisionGraphReconcileOutcome, GraphServiceError> {
    ensure_not_cancelled(cancellation_token)?;
    let document_row = content_document_repository::get_document_by_id_with_executor(
        &mut *connection,
        document_id,
    )
    .await
    .with_context(|| format!("failed to load content document {document_id}"))?
    .with_context(|| format!("content document {document_id} not found"))?;
    let document_head =
        content_document_head_repository::get_document_head_for_update_with_executor(
            &mut *connection,
            document_id,
        )
        .await
        .with_context(|| format!("failed to load content document head {document_id}"))?
        .with_context(|| format!("content document head {document_id} not found"))?;
    let revision = content_revision_repository::get_revision_by_id_with_executor(
        &mut *connection,
        authority.revision_id,
    )
    .await
    .with_context(|| format!("failed to load content revision {}", authority.revision_id))?
    .with_context(|| format!("content revision {} not found", authority.revision_id))?;
    let revision_chunks = content_chunk_repository::list_chunks_by_revision_with_executor(
        &mut *connection,
        authority.revision_id,
    )
    .await
    .with_context(|| {
        format!("failed to list chunks for content revision {}", authority.revision_id)
    })?;
    if document_row.workspace_id != authority.workspace_id
        || document_row.library_id != authority.library_id
        || revision.workspace_id != authority.workspace_id
        || revision.library_id != authority.library_id
        || revision.document_id != document_id
    {
        return Err(GraphServiceError::StateConflict {
            message: "authorized graph reconcile scope mismatch".to_string(),
        });
    }
    ensure_not_cancelled(cancellation_token)?;

    let document = synthesize_document_row(&document_row, &document_head, Some(&revision));
    let revision_chunk_ids = revision_chunks.iter().map(|chunk| chunk.id).collect::<BTreeSet<_>>();
    let chunk_rows_by_id = revision_chunks
        .iter()
        .map(|chunk| {
            (
                chunk.id,
                synthesize_chunk_row(chunk, document_id, authority.library_id, revision.created_at),
            )
        })
        .collect::<BTreeMap<_, _>>();
    let previous_active_revision_id = document_head
        .active_revision_id
        .filter(|revision_id| *revision_id != authority.revision_id);

    let snapshot = repositories::get_runtime_graph_snapshot_with_executor(
        &mut *connection,
        authority.library_id,
    )
    .await
    .context("failed to load graph snapshot while reconciling authorized revision graph")?;
    let projection_scope = GraphProjectionScope::new(
        authority.library_id,
        crate::services::graph::projection::active_projection_version(snapshot.as_ref()),
    )
    .defer_source_truth_to_lifecycle();
    let existing_graph_is_empty =
        snapshot.as_ref().is_none_or(|row| row.node_count <= 0 && row.edge_count <= 0);

    // Deletion convergence owns removal of a deleted document's evidence.
    // Bail out before retry replacement mutates any evidence: preserving an
    // old snapshot after deleting its support rows would publish internally
    // inconsistent counts. The document/head locks held above serialize this
    // decision with deletion lifecycle publication.
    if document_row.document_state == "deleted" || document_row.deleted_at.is_some() {
        return preserve_deleted_document_graph_snapshot(
            connection,
            &projection_scope,
            snapshot.as_ref(),
        )
        .await;
    }

    // Same-revision retry replacement is mandatory: remove all evidence from
    // A before merging B. Previous-revision evidence is removed as a separate
    // footprint when the head is moving to a new revision.
    let (mut replaced_node_ids, mut replaced_edge_ids) =
        collect_revision_graph_targets_with_connection(
            connection,
            authority.library_id,
            document_id,
            authority.revision_id,
            false,
            cancellation_token,
        )
        .await?;
    // A pure append carries every previous chunk forward at the same index with
    // the same text checksum. Its evidence is moved to the new revision and the
    // new chunk ids in place; only the appended chunks are extracted and merged
    // again. Any other change (edit, delete, reorder) keeps the full teardown
    // path below unchanged.
    let pure_append =
        load_pure_append_delta(connection, previous_active_revision_id, &revision_chunks).await?;
    let carried_evidence_target_count = carry_previous_revision_graph_evidence(
        connection,
        PreviousRevisionCarry {
            authority: &authority,
            document_id,
            previous_active_revision_id,
            pure_append: pure_append.as_ref(),
            cancellation_token,
        },
        &mut replaced_node_ids,
        &mut replaced_edge_ids,
    )
    .await?;

    let extraction_records =
        repositories::list_runtime_graph_extraction_records_by_document_with_executor(
            &mut *connection,
            document_id,
            GRAPH_EXTRACTION_VERSION,
        )
        .await
        .with_context(|| {
            format!("failed to list graph extraction records for document {document_id}")
        })?;
    let mut latest_records_by_chunk = select_latest_revision_extraction_records(
        extraction_records,
        &revision_chunk_ids,
        authority.revision_id,
        authority.attempt_id,
        cancellation_token,
    )?;
    if let Some(delta) = pure_append.as_ref() {
        latest_records_by_chunk.retain(|chunk_id, _| delta.added_chunk_ids.contains(chunk_id));
    }
    let merge_scope =
        GraphMergeScope::new(authority.library_id, projection_scope.projection_version)
            .with_lifecycle(Some(authority.revision_id), Some(authority.attempt_id));
    let merge_summary = merge_revision_graph_records_with_connection(
        connection,
        state,
        RevisionMergeRecordsInput {
            document,
            chunk_rows_by_id,
            merge_scope,
            records: latest_records_by_chunk,
        },
        cancellation_token,
    )
    .await?;
    let graph_contribution_count =
        merge_summary.graph_contribution_count.saturating_add(carried_evidence_target_count);
    let targeted_node_ids = union_targeted_ids(&merge_summary.changed_node_ids, &replaced_node_ids);
    let targeted_edge_ids = union_targeted_ids(&merge_summary.changed_edge_ids, &replaced_edge_ids);
    let plan = revision_reconcile_projection_plan(
        previous_active_revision_id.is_some()
            || !replaced_node_ids.is_empty()
            || !replaced_edge_ids.is_empty(),
        graph_contribution_count,
        existing_graph_is_empty,
        snapshot.is_some(),
        &targeted_node_ids,
        &targeted_edge_ids,
    );
    let pending_summary_refresh = pending_summary_refresh_for_plan(plan, &merge_summary);
    let text_ineligible_chunk_count = merge_summary.text_ineligible_chunk_count;
    let projection = execute_authorized_revision_projection(
        connection,
        &projection_scope,
        AuthorizedRevisionProjectionInput {
            authority,
            document_id,
            snapshot: snapshot.as_ref(),
            plan,
            targeted_node_ids: &targeted_node_ids,
            targeted_edge_ids: &targeted_edge_ids,
        },
        cancellation_token,
    )
    .await?;
    finish_revision_graph_reconcile(
        connection,
        authority.library_id,
        snapshot.as_ref(),
        projection,
        RevisionGraphAccounting {
            graph_contribution_count,
            text_ineligible_chunk_count,
            pending_summary_refresh,
        },
    )
    .await
}

/// Per-revision accounting the reconcile finalizer reports alongside the
/// projection.
struct RevisionGraphAccounting {
    graph_contribution_count: usize,
    text_ineligible_chunk_count: usize,
    pending_summary_refresh: PendingGraphSummaryRefresh,
}

/// Per-revision results remain ready while library-wide topology is stale, but
/// a targeted refresh cannot certify aggregates removed by another source's GC.
async fn finish_revision_graph_reconcile(
    connection: &mut sqlx::PgConnection,
    library_id: Uuid,
    snapshot: Option<&RuntimeGraphSnapshotRow>,
    mut projection: GraphProjectionOutcome,
    accounting: RevisionGraphAccounting,
) -> Result<RevisionGraphReconcileOutcome, GraphServiceError> {
    let RevisionGraphAccounting {
        graph_contribution_count,
        text_ineligible_chunk_count,
        pending_summary_refresh,
    } = accounting;
    if snapshot.is_some_and(|snapshot| snapshot.graph_status == "stale") {
        // A targeted refresh cannot reconstruct aggregates shared with sources
        // removed by GC. Only a complete retained-input rebuild clears stale.
        repositories::invalidate_runtime_graph_snapshot(connection, library_id, false).await?;
        projection.graph_status = "stale".to_owned();
    }
    Ok(RevisionGraphReconcileOutcome {
        graph_ready: graph_contribution_count > 0
            && matches!(projection.graph_status.as_str(), GRAPH_STATUS_READY | "stale"),
        graph_contribution_count,
        pending_summary_refresh: (projection.graph_status == GRAPH_STATUS_READY)
            .then_some(pending_summary_refresh),
        projection,
        text_ineligible_chunk_count,
    })
}

/// Classifies append reuse against the predecessor's immutable chunk identities.
async fn load_pure_append_delta(
    connection: &mut sqlx::PgConnection,
    previous_revision_id: Option<Uuid>,
    revision_chunks: &[content_chunk_repository::ContentChunkRow],
) -> Result<Option<PureAppendDelta>, GraphServiceError> {
    let Some(previous_revision_id) = previous_revision_id else {
        return Ok(None);
    };
    let previous_chunks = content_chunk_repository::list_chunks_by_revision_with_executor(
        connection, previous_revision_id,
    ).await.with_context(|| format!(
        "failed to list previous revision chunks {previous_revision_id} while classifying append"
    ))?;
    Ok(classify_pure_append_chunks(&previous_chunks, revision_chunks))
}

/// Inputs for carrying or replacing a previous revision's graph evidence.
struct PreviousRevisionCarry<'a> {
    authority: &'a IngestRevisionWriteAuthority,
    document_id: Uuid,
    previous_active_revision_id: Option<Uuid>,
    pure_append: Option<&'a PureAppendDelta>,
    cancellation_token: &'a CancellationToken,
}

/// Carries a pure append's evidence forward or replaces the previous revision's
/// footprint, extending the replaced id sets. Returns the carried target count.
async fn carry_previous_revision_graph_evidence(
    connection: &mut sqlx::PgConnection,
    carry: PreviousRevisionCarry<'_>,
    replaced_node_ids: &mut BTreeSet<Uuid>,
    replaced_edge_ids: &mut BTreeSet<Uuid>,
) -> Result<usize, GraphServiceError> {
    let PreviousRevisionCarry {
        authority,
        document_id,
        previous_active_revision_id,
        pure_append,
        cancellation_token,
    } = carry;
    let mut carried_evidence_target_count = 0usize;
    if let Some(previous_revision_id) = previous_active_revision_id {
        if let Some(delta) = pure_append {
            repositories::query_repository::delete_query_execution_references_by_content_revision_with_executor(
                &mut *connection,
                authority.library_id,
                document_id,
                previous_revision_id,
            )
            .await
            .with_context(|| {
                format!(
                    "failed to delete superseded query references for document {document_id} revision {previous_revision_id}"
                )
            })?;
            let carried = repositories::runtime_graph_repository::retag_runtime_graph_evidence_to_revision(
                &mut *connection,
                repositories::runtime_graph_repository::RetagRuntimeGraphEvidenceInput {
                    library_id: authority.library_id,
                    document_id,
                    previous_revision_id,
                    revision_id: authority.revision_id,
                    activated_by_attempt_id: authority.attempt_id,
                    kept_previous_chunk_ids: &delta.kept_previous_chunk_ids(),
                    kept_revision_chunk_ids: &delta.kept_revision_chunk_ids(),
                },
            )
            .await
            .with_context(|| {
                format!(
                    "failed to retag carried graph evidence for document {document_id} revision {previous_revision_id}"
                )
            })?;
            carried_evidence_target_count = carried.len();
        } else {
            let (nodes, edges) = collect_revision_graph_targets_with_connection(
                connection,
                authority.library_id,
                document_id,
                previous_revision_id,
                true,
                cancellation_token,
            )
            .await?;
            replaced_node_ids.extend(nodes);
            replaced_edge_ids.extend(edges);
        }
    }
    Ok(carried_evidence_target_count)
}

/// Preserves or empties a deleted document's snapshot without mutating evidence.
async fn preserve_deleted_document_graph_snapshot(
    connection: &mut sqlx::PgConnection,
    scope: &GraphProjectionScope,
    snapshot: Option<&RuntimeGraphSnapshotRow>,
) -> Result<RevisionGraphReconcileOutcome, GraphServiceError> {
    let projection = authorized_preserve_or_empty_snapshot(connection, scope, snapshot).await?;
    Ok(RevisionGraphReconcileOutcome {
        graph_ready: false,
        graph_contribution_count: 0,
        pending_summary_refresh: None,
        projection,
        text_ineligible_chunk_count: 0,
    })
}

/// Selects the queued summary refresh for a reconcile projection plan.
fn pending_summary_refresh_for_plan(
    plan: RevisionReconcileProjectionPlan,
    merge_summary: &RevisionGraphMergeSummary,
) -> PendingGraphSummaryRefresh {
    if plan.broad_summary_refresh() {
        PendingGraphSummaryRefresh::broad()
    } else {
        PendingGraphSummaryRefresh::targeted(
            merge_summary.changed_node_ids.clone(),
            merge_summary.changed_edge_ids.clone(),
        )
    }
}

fn empty_rebuild_conflict(
    library_id: Uuid,
    snapshot: Option<&RuntimeGraphSnapshotRow>,
    ready_documents: &BTreeMap<Uuid, ReadyGraphDocument>,
    coverage: RebuildCoverageCounts,
    reason: &str,
) -> Option<GraphServiceError> {
    let snapshot = snapshot
        .filter(|snapshot| snapshot.graph_status == GRAPH_STATUS_READY)
        .filter(|snapshot| snapshot.node_count > 0 || snapshot.edge_count > 0)?;
    if authoritative_zero_rebuild_is_proven(ready_documents, coverage) {
        return None;
    }
    Some(GraphServiceError::StateConflict {
        message: format!(
            "runtime graph rebuild for library {library_id} would publish an empty projection because {reason}, but active projection {} is ready with {} nodes and {} edges; rebuild source material is inconsistent and the active projection was left unchanged",
            snapshot.projection_version, snapshot.node_count, snapshot.edge_count
        ),
    })
}

fn authoritative_zero_rebuild_is_proven(
    ready_documents: &BTreeMap<Uuid, ReadyGraphDocument>,
    coverage: RebuildCoverageCounts,
) -> bool {
    // The completion query left-joins every readable current head, so an
    // all-zero, exact-attempt result proves the absence of graph input. Keep
    // the set non-empty so a vacuous no-readable-document result cannot retire
    // a live projection without affirmative lifecycle evidence.
    coverage.is_publishable()
        && !ready_documents.is_empty()
        && ready_documents.values().all(|document| {
            document.activated_by_attempt_id.is_some()
                && document.graph_contribution_count == Some(0)
        })
}

async fn load_ready_graph_documents_with_connection(
    connection: &mut sqlx::PgConnection,
    library_id: Uuid,
) -> Result<BTreeMap<Uuid, ReadyGraphDocument>, GraphServiceError> {
    let completion_rows = repositories::runtime_graph_repository::
        list_graph_rebuild_document_completions_with_executor(
            &mut *connection,
            library_id,
            GRAPH_EXTRACTION_VERSION,
        )
        .await
        .context("failed to load graph extraction completions for rebuild coverage")?;
    Ok(completion_rows
        .into_iter()
        .map(|completion| {
            (
                completion.document_id,
                ReadyGraphDocument {
                    workspace_id: completion.workspace_id,
                    revision_id: completion.revision_id,
                    activated_by_attempt_id: completion.activated_by_attempt_id,
                    graph_contribution_count: completion.graph_contribution_count,
                },
            )
        })
        .collect())
}

fn active_readable_revision_id(
    head: &content_document_head_repository::ContentDocumentHeadRow,
) -> Option<Uuid> {
    let active_revision_id = head.active_revision_id?;
    (head.readable_revision_id == Some(active_revision_id)).then_some(active_revision_id)
}

async fn load_rebuild_baseline_document_ids_with_connection(
    connection: &mut sqlx::PgConnection,
    library_id: Uuid,
    snapshot: Option<&RuntimeGraphSnapshotRow>,
    ready_documents: &BTreeMap<Uuid, ReadyGraphDocument>,
) -> Result<BTreeSet<Uuid>, GraphServiceError> {
    let Some(snapshot) = snapshot.filter(|snapshot| snapshot.graph_status == GRAPH_STATUS_READY)
    else {
        return Ok(BTreeSet::new());
    };
    let active_document_ids = load_projection_document_ids_with_connection(
        connection,
        library_id,
        snapshot.projection_version,
    )
    .await?;
    let previous_document_ids = if snapshot.projection_version > 1 {
        load_projection_document_ids_with_connection(
            connection,
            library_id,
            snapshot.projection_version - 1,
        )
        .await?
    } else {
        BTreeSet::new()
    };
    Ok(select_rebuild_baseline_document_ids(
        active_document_ids,
        previous_document_ids,
        ready_documents,
    ))
}

async fn load_projection_document_ids_with_connection(
    connection: &mut sqlx::PgConnection,
    library_id: Uuid,
    projection_version: i64,
) -> Result<BTreeSet<Uuid>, GraphServiceError> {
    let document_keys = repositories::list_admitted_runtime_graph_document_keys_with_executor(
        &mut *connection,
        library_id,
        projection_version,
    )
    .await
    .with_context(|| {
        format!(
            "failed to load projection {projection_version} document baseline for graph rebuild"
        )
    })?;
    Ok(document_keys
        .iter()
        .filter_map(|key| key.strip_prefix("document:"))
        .filter_map(|document_id| Uuid::parse_str(document_id).ok())
        .collect())
}

fn select_rebuild_baseline_document_ids(
    mut active_document_ids: BTreeSet<Uuid>,
    mut previous_document_ids: BTreeSet<Uuid>,
    ready_documents: &BTreeMap<Uuid, ReadyGraphDocument>,
) -> BTreeSet<Uuid> {
    let requires_retention = |document_id: &Uuid| {
        ready_documents
            .get(document_id)
            .is_some_and(|document| document.graph_contribution_count != Some(0))
    };
    active_document_ids.retain(|document_id| requires_retention(document_id));
    previous_document_ids.retain(requires_retention);
    if previous_document_ids.len() > active_document_ids.len() {
        previous_document_ids
    } else {
        active_document_ids
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RebuildCoverageCounts {
    retained_baseline: usize,
    baseline: usize,
    completed: usize,
    ready: usize,
    projected_positive: usize,
    positive: usize,
}

#[derive(Debug)]
struct RebuildCoverageFailure {
    projection_version: i64,
    coverage: RebuildCoverageCounts,
    recovery_candidates: Vec<GraphReextractCandidate>,
}

impl RebuildCoverageFailure {
    fn into_graph_error(
        self,
        library_id: Uuid,
        recovery: Option<&GraphReextractOutcome>,
    ) -> GraphServiceError {
        let coverage = self.coverage;
        let retention_percent = coverage_percent(coverage.retained_baseline, coverage.baseline);
        let completion_coverage_percent = coverage_percent(coverage.completed, coverage.ready);
        let positive_projection_percent =
            coverage_percent(coverage.projected_positive, coverage.positive);
        let recovery_message = match recovery {
            Some(recovery) => format!(
                "graph_refresh recovery jobs were enqueued={}, deduplicated={}, failed={}",
                recovery.enqueued, recovery.skipped_dedupe, recovery.failures,
            ),
            None => {
                "graph_refresh recovery admission was skipped (derived-only rebuild)".to_string()
            }
        };
        GraphServiceError::StateConflict {
            message: format!(
                "runtime graph rebuild for library {library_id} refused projection {}: it retains {} of {} baseline documents ({retention_percent:.2}%), has current completion markers for {} of {} ready documents ({completion_coverage_percent:.2}%), and projects {} of {} positive-contribution completions ({positive_projection_percent:.2}%); all three must meet the {MIN_REBUILD_PUBLICATION_FLOOR_PERCENT}% publication floor; active projection was left unchanged, all staging writes were rolled back, and {recovery_message}",
                self.projection_version,
                coverage.retained_baseline,
                coverage.baseline,
                coverage.completed,
                coverage.ready,
                coverage.projected_positive,
                coverage.positive,
            ),
        }
    }
}

impl RebuildCoverageCounts {
    fn is_publishable(self) -> bool {
        rebuild_coverage_meets_publication_floor(self.retained_baseline, self.baseline)
            && rebuild_coverage_meets_publication_floor(self.completed, self.ready)
            && rebuild_coverage_meets_publication_floor(self.projected_positive, self.positive)
    }
}

fn rebuild_coverage_counts(
    projected_document_ids: &BTreeSet<Uuid>,
    baseline_document_ids: &BTreeSet<Uuid>,
    ready_documents: &BTreeMap<Uuid, ReadyGraphDocument>,
) -> RebuildCoverageCounts {
    let retained_baseline = projected_document_ids.intersection(baseline_document_ids).count();
    let completed = ready_documents
        .values()
        .filter(|document| document.graph_contribution_count.is_some())
        .count();
    let positive = ready_documents.values().filter(|document| document.contributes()).count();
    let projected_positive = ready_documents
        .iter()
        .filter(|(document_id, document)| {
            document.contributes() && projected_document_ids.contains(document_id)
        })
        .count();
    RebuildCoverageCounts {
        retained_baseline,
        baseline: baseline_document_ids.len(),
        completed,
        ready: ready_documents.len(),
        projected_positive,
        positive,
    }
}

fn rebuild_coverage_meets_publication_floor(
    covered_document_count: usize,
    required_document_count: usize,
) -> bool {
    if required_document_count == 0 {
        return true;
    }
    (covered_document_count as u128) * 100
        >= (required_document_count as u128) * (MIN_REBUILD_PUBLICATION_FLOOR_PERCENT as u128)
}

fn missing_reextract_candidates(
    ready_documents: &BTreeMap<Uuid, ReadyGraphDocument>,
    projected_document_ids: &BTreeSet<Uuid>,
) -> Vec<GraphReextractCandidate> {
    ready_documents
        .iter()
        .filter(|(document_id, document)| match document.graph_contribution_count {
            None => true,
            Some(0) => false,
            Some(_) => !projected_document_ids.contains(document_id),
        })
        .map(|(document_id, document)| GraphReextractCandidate {
            workspace_id: document.workspace_id,
            document_id: *document_id,
            revision_id: document.revision_id,
        })
        .take(usize::try_from(REEXTRACT_MAX_BATCH_SIZE).unwrap_or(usize::MAX))
        .collect()
}

fn assess_rebuild_coverage(
    projection_version: i64,
    ready_documents: &BTreeMap<Uuid, ReadyGraphDocument>,
    baseline_document_ids: &BTreeSet<Uuid>,
    projected_document_ids: &BTreeSet<Uuid>,
) -> Result<RebuildCoverageCounts, RebuildCoverageFailure> {
    let coverage =
        rebuild_coverage_counts(projected_document_ids, baseline_document_ids, ready_documents);
    if coverage.is_publishable() {
        return Ok(coverage);
    }

    let recovery_candidates = missing_reextract_candidates(ready_documents, projected_document_ids);
    Err(RebuildCoverageFailure { projection_version, coverage, recovery_candidates })
}

fn coverage_percent(covered: usize, total: usize) -> f64 {
    if total == 0 { 100.0 } else { covered as f64 * 100.0 / total as f64 }
}

fn repaired_graph_extraction_candidates(
    normalized_output_json: serde_json::Value,
) -> anyhow::Result<GraphExtractionCandidateSet> {
    serde_json::from_value::<GraphExtractionCandidateSet>(repair_graph_extraction_normalized_json(
        normalized_output_json,
    ))
    .map(repair_graph_extraction_candidate_set)
    .context("normalized graph extraction does not match the candidate contract")
}

fn synthesize_document_row(
    document_row: &content_document_repository::ContentDocumentRow,
    document_head: &content_document_head_repository::ContentDocumentHeadRow,
    revision: Option<&content_revision_repository::ContentRevisionRow>,
) -> DocumentRow {
    DocumentRow {
        id: document_row.id,
        library_id: document_row.library_id,
        source_id: None,
        external_key: document_row.external_key.clone(),
        title: revision.and_then(|value| value.title.clone()),
        mime_type: revision.map(|value| value.mime_type.clone()),
        checksum: revision.map(|value| value.checksum.clone()),
        active_revision_id: document_head.active_revision_id,
        document_state: document_row.document_state.clone(),
        mutation_kind: None,
        mutation_status: None,
        deleted_at: document_row.deleted_at,
        created_at: document_row.created_at,
        updated_at: document_head.head_updated_at,
    }
}

fn synthesize_chunk_row(
    chunk_row: &content_chunk_repository::ContentChunkRow,
    document_id: Uuid,
    library_id: Uuid,
    created_at: chrono::DateTime<Utc>,
) -> ChunkRow {
    ChunkRow {
        id: chunk_row.id,
        document_id,
        library_id,
        ordinal: chunk_row.chunk_index,
        content: chunk_row.normalized_text.clone(),
        token_count: chunk_row.token_count,
        metadata_json: serde_json::json!({
            "revision_id": chunk_row.revision_id,
            "start_offset": chunk_row.start_offset,
            "end_offset": chunk_row.end_offset,
            "text_checksum": chunk_row.text_checksum,
        }),
        created_at,
    }
}
