use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, Mutex as StdMutex, OnceLock, Weak},
};

use anyhow::Context;
use ironrag_contracts::Timestamp;
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

mod evidence;
mod identity_normalization;
mod materialization;
#[cfg(test)]
mod tests;
mod upserts;

use crate::{
    app::state::AppState,
    domains::content::revision_text_state_is_readable,
    infra::{
        knowledge_plane::{
            IngestAttemptMutationOutcome, IngestRevisionWriteAuthority, RevisionReadinessUpdate,
        },
        knowledge_rows::{
            GraphViewData, GraphViewEdgeWrite, GraphViewNodeWrite, sanitize_graph_view_writes,
        },
        repositories,
    },
    services::{
        graph::error::GraphServiceError,
        graph::extract::GraphExtractionCandidateSet,
        graph::projection::{GraphProjectionOutcome, GraphProjectionScope},
        graph::rebuild::RevisionGraphReconcileOutcome,
        graph::summary::{PendingGraphSummaryRefresh, PublishedGraphSummaryRefreshOutcome},
    },
};

#[cfg(test)]
use evidence::resolve_entity_evidence_support;
use evidence::{
    EntityEvidenceContext, RelationEvidenceContext, normalize_evidence_literal,
    relation_fields_are_semantically_empty,
};
use identity_normalization::RelationCandidateIdentity;
use identity_normalization::{
    MaterializedExtractCandidates, ReconciledEntityCandidate, ReconciledRelationCandidate,
    apply_entity_key_aliases_to_relation_candidate, build_entity_candidate_key_index,
    build_materialized_extract_candidates, build_prefixed_entity_key_aliases,
    build_relation_entity_key_index, deterministic_entity_candidate_id, deterministic_entity_id,
    deterministic_evidence_id, deterministic_relation_candidate_id, deterministic_relation_id,
    normalized_relation_assertion_from_keys, placeholder_entity_parts_from_key,
    reconcile_entity_candidate_row, reconcile_relation_candidate_row,
    relation_candidate_keys_are_materializable, select_primary_entity_label,
};
#[cfg(test)]
use identity_normalization::{entity_identity_normalization_key, normalized_relation_assertion};
use upserts::{UpsertGraphEntityInput, UpsertGraphRelationInput};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GraphRebuildTarget {
    Text,
    Vector,
    Graph,
    Evidence,
    Library,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GraphRebuildOutcome {
    pub target: Option<GraphRebuildTarget>,
    pub scanned_entity_candidates: usize,
    pub scanned_relation_candidates: usize,
    pub upserted_entities: usize,
    pub upserted_relations: usize,
    pub upserted_evidence: usize,
    pub upserted_document_revision_edges: usize,
    pub upserted_revision_chunk_edges: usize,
    pub upserted_chunk_entity_edges: usize,
    pub upserted_relation_subject_edges: usize,
    pub upserted_relation_object_edges: usize,
    pub upserted_evidence_source_edges: usize,
    pub upserted_evidence_support_entity_edges: usize,
    pub upserted_evidence_support_relation_edges: usize,
    pub stale_evidence_marked: usize,
    pub text_reconciled_revisions: usize,
    pub chunk_embeddings_rebuilt: usize,
    pub graph_node_embeddings_rebuilt: usize,
}

impl GraphRebuildOutcome {
    #[must_use]
    pub const fn has_materialized_graph(&self) -> bool {
        self.upserted_entities > 0 || self.upserted_relations > 0 || self.upserted_evidence > 0
    }
}

/// Process-local admission for a library's graph reconcile lifecycle.
///
/// The owned permit is attached to the authority publication guard before the
/// reconcile transaction is used and stays alive until lifecycle publication
/// commits or rolls back, so same-process contenders wait here instead of
/// opening their own pooled transactions and polling the authoritative
/// `PostgreSQL` advisory lock.
type GraphReconcileAdmission = OwnedMutexGuard<()>;

/// Shared registry of weak references. A lookup prunes entries for libraries
/// with no guard or waiter.
type GraphReconcileAdmissionRegistry = StdMutex<HashMap<Uuid, Weak<AsyncMutex<()>>>>;

fn graph_reconcile_admissions() -> &'static GraphReconcileAdmissionRegistry {
    static ADMISSIONS: OnceLock<GraphReconcileAdmissionRegistry> = OnceLock::new();
    ADMISSIONS.get_or_init(GraphReconcileAdmissionRegistry::default)
}

fn reconcile_admission_lock(library_id: Uuid) -> Arc<AsyncMutex<()>> {
    let mut locks =
        graph_reconcile_admissions().lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    locks.retain(|_, lock| lock.strong_count() > 0);
    if let Some(lock) = locks.get(&library_id).and_then(Weak::upgrade) {
        return lock;
    }
    let lock = Arc::new(AsyncMutex::new(()));
    locks.insert(library_id, Arc::downgrade(&lock));
    lock
}

/// Waits for same-process admission to a library's graph reconcile before any
/// heartbeat-pool transaction is opened.
///
/// The wait is bounded by the caller's stage deadline and races the caller's
/// cancellation token, matching the authoritative `PostgreSQL` guard retry.
async fn acquire_graph_reconcile_admission(
    library_id: Uuid,
    cancellation_token: &CancellationToken,
    deadline: tokio::time::Instant,
) -> Result<GraphReconcileAdmission, GraphServiceError> {
    let lock = reconcile_admission_lock(library_id);
    tokio::select! {
        biased;
        () = cancellation_token.cancelled() => Err(GraphServiceError::Cancelled),
        acquired = tokio::time::timeout_at(deadline, lock.lock_owned()) => match acquired {
            Ok(admission) => Ok(admission),
            Err(_) => Err(GraphServiceError::WriteContention {
                message: format!(
                    "timed out waiting for same-process graph reconcile admission for library {library_id}"
                ),
            }),
        },
    }
}

/// Graph application service. Library merge serialization is owned by a
/// `PostgreSQL` transaction-scoped advisory lock so it works across worker
/// replicas. Same-process graph reconcile admission uses the bounded,
/// `Weak`-keyed process registry above.
#[derive(Clone, Default)]
pub struct GraphService;

/// Controls whether a rejected rebuild may admit graph re-extraction jobs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GraphRebuildRecovery {
    /// Rebuild solely from stored, current source material.
    DerivedOnly(repositories::runtime_graph_repository::RuntimeGraphRebuildCoordination),
    /// Admit bounded re-extraction when coverage prevents publication.
    AdmitReextraction,
}

/// Graph reconcile result coupled to the still-held ingest authority guard.
/// Callers must consume `publication_guard` in the matching lifecycle
/// publication, including when `outcome` is a degraded graph error. The guard
/// owns the same-process admission permit until that publication commits or
/// rolls back.
pub struct AuthorizedRevisionGraphReconcile {
    pub outcome: Result<RevisionGraphReconcileOutcome, GraphServiceError>,
    pub publication_guard:
        repositories::runtime_graph_repository::IngestRevisionGraphPublicationGuard,
}

impl GraphService {
    #[must_use]
    pub const fn new() -> Self {
        Self
    }

    #[must_use]
    pub fn merge_projection_data(
        current: &GraphViewData,
        incoming: &GraphViewData,
    ) -> GraphViewData {
        let mut nodes = BTreeMap::<String, GraphViewNodeWrite>::new();
        for node in current.nodes.iter().chain(incoming.nodes.iter()) {
            nodes.insert(node.identity_key.clone(), node.clone());
        }

        let mut edges = BTreeMap::<String, GraphViewEdgeWrite>::new();
        for edge in current.edges.iter().chain(incoming.edges.iter()) {
            edges.insert(edge.identity_key.clone(), edge.clone());
        }

        let merged = GraphViewData {
            nodes: nodes.into_values().collect(),
            edges: edges.into_values().collect(),
        };
        let (nodes, edges, _) = sanitize_graph_view_writes(&merged.nodes, &merged.edges);
        GraphViewData { nodes, edges }
    }

    pub async fn merge_graph_candidates(
        &self,
        state: &AppState,
        revision_id: Uuid,
        chunk_id: Uuid,
        candidates: &GraphExtractionCandidateSet,
    ) -> Result<GraphRebuildOutcome, GraphServiceError> {
        let revision = state
            .document_store
            .get_revision(revision_id)
            .await
            .context("failed to load knowledge revision for knowledge graph merge")?
            .ok_or_else(|| anyhow::anyhow!("knowledge_revision {revision_id} not found"))?;

        self.materialize_current_candidate_batch(state, &revision, chunk_id, candidates, true)
            .await
            .with_context(|| {
                format!(
                    "failed to materialize knowledge graph candidates for revision {revision_id}"
                )
            })?;

        let mut outcome =
            self.build_and_refresh_graph_from_candidates(state, revision.library_id, None).await?;
        outcome.target = Some(GraphRebuildTarget::Graph);
        Ok(outcome)
    }

    pub async fn invalidate_revision_graph_artifacts(
        &self,
        state: &AppState,
        revision_id: Uuid,
        superseded_by_revision_id: Option<Uuid>,
    ) -> Result<GraphRebuildOutcome, GraphServiceError> {
        let revision = state
            .document_store
            .get_revision(revision_id)
            .await
            .context("failed to load knowledge revision for knowledge graph invalidation")?
            .ok_or_else(|| anyhow::anyhow!("knowledge_revision {revision_id} not found"))?;

        let stale_evidence = state
            .graph_store
            .list_evidence_by_revision((&revision).into(), None)
            .await
            .context("failed to load knowledge evidence rows for invalidation")?;
        let mut marked_stale = 0usize;
        for evidence in stale_evidence {
            let _ = state
                .graph_store
                .upsert_evidence(&crate::infra::knowledge_rows::NewKnowledgeEvidence {
                    evidence_id: evidence.evidence_id,
                    workspace_id: evidence.workspace_id,
                    library_id: evidence.library_id,
                    document_id: evidence.document_id,
                    revision_id: evidence.revision_id,
                    chunk_id: evidence.chunk_id,
                    block_id: evidence.block_id,
                    fact_id: evidence.fact_id,
                    span_start: evidence.span_start,
                    span_end: evidence.span_end,
                    quote_text: evidence.quote_text,
                    literal_spans_json: evidence.literal_spans_json,
                    evidence_kind: evidence.evidence_kind,
                    extraction_method: evidence.extraction_method,
                    confidence: evidence.confidence,
                    evidence_state: "superseded".to_string(),
                    freshness_generation: evidence.freshness_generation,
                    created_at: Some(evidence.created_at),
                    updated_at: Some(Timestamp::now()),
                })
                .await
                .context("failed to supersede stale knowledge evidence")?;
            marked_stale += 1;
        }

        let _ = state
            .document_store
            .update_revision_readiness(RevisionReadinessUpdate {
                revision_id,
                text_state: &revision.text_state,
                vector_state: &revision.vector_state,
                graph_state: &revision.graph_state,
                text_readable_at: revision.text_readable_at,
                vector_ready_at: revision.vector_ready_at,
                graph_ready_at: revision.graph_ready_at,
                superseded_by_revision_id,
            })
            .await
            .context("failed to mark knowledge revision as superseded")?;

        let _ = state
            .graph_store
            .delete_entity_candidates_by_revision(revision_id)
            .await
            .context("failed to delete stale entity candidates")?;
        let _ = state
            .graph_store
            .delete_relation_candidates_by_revision(revision_id)
            .await
            .context("failed to delete stale relation candidates")?;

        let mut outcome =
            self.reconcile_library_candidates(state, revision.library_id, None).await?;
        outcome.stale_evidence_marked += marked_stale;
        outcome.target = Some(GraphRebuildTarget::Evidence);
        Ok(outcome)
    }

    pub async fn rebuild_library_text(
        &self,
        state: &AppState,
        library_id: Uuid,
    ) -> Result<GraphRebuildOutcome, GraphServiceError> {
        let library = state
            .application_services
            .catalog
            .get_library(state, library_id)
            .await
            .context("failed to load library for knowledge text rebuild")?;
        let documents = state
            .document_store
            .list_documents_by_library(library.workspace_id, library_id, false)
            .await
            .context("failed to list documents for knowledge text rebuild")?;
        let mut reconciled_revisions = 0usize;
        for document in documents {
            let revisions = state
                .document_store
                .list_revisions_by_document(document.document_id)
                .await
                .context("failed to list revisions for knowledge text rebuild")?;
            for revision in revisions {
                if revision_text_state_is_readable(&revision.text_state) {
                    continue;
                }
                let chunks = state
                    .document_store
                    .list_chunks_by_revision(revision.revision_id)
                    .await
                    .context("failed to list chunks for knowledge text rebuild")?;
                if chunks.is_empty() {
                    continue;
                }
                let _ = state
                    .application_services
                    .knowledge
                    .set_revision_text_state(
                        state,
                        revision.revision_id,
                        crate::services::knowledge::service::RevisionTextContent {
                            text_state: "text_readable",
                            normalized_text: None,
                            text_checksum: None,
                            text_readable_at: Some(Timestamp::now()),
                        },
                    )
                    .await
                    .context("failed to reconcile knowledge text readiness")?;
                reconciled_revisions += 1;
            }
        }

        Ok(GraphRebuildOutcome {
            target: Some(GraphRebuildTarget::Text),
            text_reconciled_revisions: reconciled_revisions,
            ..Default::default()
        })
    }

    pub async fn rebuild_library_vector(
        &self,
        state: &AppState,
        library_id: Uuid,
    ) -> Result<GraphRebuildOutcome, GraphServiceError> {
        let vector_rebuild = state
            .application_services
            .search
            .rebuild_vector_plane_for_library(state, library_id)
            .await?;
        Ok(GraphRebuildOutcome {
            target: Some(GraphRebuildTarget::Vector),
            chunk_embeddings_rebuilt: vector_rebuild.chunk_embeddings_rebuilt,
            graph_node_embeddings_rebuilt: vector_rebuild.graph_node_embeddings_rebuilt,
            ..Default::default()
        })
    }

    pub async fn reconcile_library_graph(
        &self,
        state: &AppState,
        library_id: Uuid,
    ) -> Result<GraphRebuildOutcome, GraphServiceError> {
        self.with_runtime_graph_lock(state, library_id, async {
            let mut outcome =
                self.build_and_refresh_graph_from_candidates(state, library_id, None).await?;
            outcome.target = Some(GraphRebuildTarget::Graph);
            Ok(outcome)
        })
        .await
        .map_err(Into::into)
    }

    pub async fn rebuild_library_evidence(
        &self,
        state: &AppState,
        library_id: Uuid,
    ) -> Result<GraphRebuildOutcome, GraphServiceError> {
        self.with_runtime_graph_lock(state, library_id, async {
            self.refresh_library_candidate_materialization(state, library_id).await?;
            let mut outcome = self.reconcile_library_candidates(state, library_id, None).await?;
            outcome.target = Some(GraphRebuildTarget::Evidence);
            Ok(outcome)
        })
        .await
        .map_err(Into::into)
    }

    pub async fn rebuild_library_graph_artifacts(
        &self,
        state: &AppState,
        library_id: Uuid,
    ) -> Result<GraphRebuildOutcome, GraphServiceError> {
        self.with_runtime_graph_lock(state, library_id, async {
            let text = self.rebuild_library_text(state, library_id).await?;
            self.refresh_library_candidate_materialization(state, library_id).await?;
            let graph = self.reconcile_library_candidates(state, library_id, None).await?;
            let vector = self.rebuild_library_vector(state, library_id).await?;
            let mut outcome = GraphRebuildOutcome {
                target: Some(GraphRebuildTarget::Library),
                ..Default::default()
            };
            outcome.text_reconciled_revisions = text.text_reconciled_revisions;
            outcome.chunk_embeddings_rebuilt = vector.chunk_embeddings_rebuilt;
            outcome.graph_node_embeddings_rebuilt = vector.graph_node_embeddings_rebuilt;
            outcome.scanned_entity_candidates = graph.scanned_entity_candidates;
            outcome.scanned_relation_candidates = graph.scanned_relation_candidates;
            outcome.upserted_entities = graph.upserted_entities;
            outcome.upserted_relations = graph.upserted_relations;
            outcome.upserted_evidence = graph.upserted_evidence;
            outcome.upserted_document_revision_edges = graph.upserted_document_revision_edges;
            outcome.upserted_revision_chunk_edges = graph.upserted_revision_chunk_edges;
            outcome.upserted_chunk_entity_edges = graph.upserted_chunk_entity_edges;
            outcome.upserted_relation_subject_edges = graph.upserted_relation_subject_edges;
            outcome.upserted_relation_object_edges = graph.upserted_relation_object_edges;
            outcome.upserted_evidence_source_edges = graph.upserted_evidence_source_edges;
            outcome.upserted_evidence_support_entity_edges =
                graph.upserted_evidence_support_entity_edges;
            outcome.upserted_evidence_support_relation_edges =
                graph.upserted_evidence_support_relation_edges;
            outcome.stale_evidence_marked = graph.stale_evidence_marked;
            Ok(outcome)
        })
        .await
        .map_err(Into::into)
    }

    async fn with_runtime_graph_lock<T, F>(
        &self,
        state: &AppState,
        library_id: Uuid,
        operation: F,
    ) -> anyhow::Result<T>
    where
        F: std::future::Future<Output = anyhow::Result<T>>,
    {
        let graph_lock = repositories::acquire_runtime_library_graph_lock(
            &state.persistence.postgres,
            library_id,
        )
        .await
        .context("failed to acquire runtime graph advisory lock")?;
        let result = operation.await;
        let release_result =
            repositories::release_runtime_library_graph_lock(graph_lock, library_id)
                .await
                .context("failed to release runtime graph advisory lock");
        match (result, release_result) {
            (Ok(outcome), Ok(())) => Ok(outcome),
            (Err(error), Ok(())) => Err(error),
            (Ok(_), Err(release_error)) => Err(release_error),
            (Err(error), Err(release_error)) => Err(release_error).context(error.to_string()),
        }
    }

    pub async fn apply_published_summary_refresh(
        &self,
        state: &AppState,
        library_id: Uuid,
        source_truth_version: i64,
        pending: &PendingGraphSummaryRefresh,
    ) -> Result<PublishedGraphSummaryRefreshOutcome, GraphServiceError> {
        state
            .retrieval_intelligence_services
            .graph_summary
            .apply_published_refresh(state, library_id, source_truth_version, pending)
            .await
    }

    pub async fn project_normalized_graph(
        &self,
        state: &AppState,
        scope: &GraphProjectionScope,
    ) -> Result<GraphProjectionOutcome, GraphServiceError> {
        crate::services::graph::projection::project_normalized_graph(state, scope).await
    }

    /// Rebuilds the graph from stored inputs using the caller's recovery policy.
    pub async fn rebuild_library_graph(
        &self,
        state: &AppState,
        library_id: Uuid,
        recovery: GraphRebuildRecovery,
    ) -> Result<GraphProjectionOutcome, GraphServiceError> {
        crate::services::graph::rebuild::rebuild_library_graph(state, library_id, recovery).await
    }

    pub async fn reconcile_revision_graph(
        &self,
        state: &AppState,
        authority: IngestRevisionWriteAuthority,
        document_id: Uuid,
        cancellation_token: &CancellationToken,
    ) -> Result<IngestAttemptMutationOutcome<AuthorizedRevisionGraphReconcile>, GraphServiceError>
    {
        crate::services::ingest::cancellation::ensure_not_cancelled(cancellation_token)?;
        let timeout = std::time::Duration::from_secs(
            state.settings.runtime_graph_extract_stage_timeout_seconds.max(1),
        );
        let deadline = tokio::time::Instant::now().checked_add(timeout).ok_or_else(|| {
            GraphServiceError::StateConflict {
                message: "graph extraction timeout is out of range".to_string(),
            }
        })?;
        // Same-process contenders for one library serialize here, before any
        // heartbeat-pool transaction exists. The owned permit is attached to
        // the authority guard so it stays alive until lifecycle publication
        // commits or rolls back.
        let admission =
            acquire_graph_reconcile_admission(authority.library_id, cancellation_token, deadline)
                .await?;
        let publication_guard = loop {
            crate::services::ingest::cancellation::ensure_not_cancelled(cancellation_token)?;
            match repositories::runtime_graph_repository::acquire_ingest_revision_graph_reconcile_guard(
                &state.persistence.heartbeat_postgres,
                authority,
                document_id,
            )
            .await
            .context("failed to acquire ingest-authorized graph reconcile guard")?
            {
                repositories::runtime_graph_repository::IngestRevisionGraphGuardAcquireOutcome::Acquired(guard) => {
                    break guard.with_reconcile_admission(admission);
                }
                repositories::runtime_graph_repository::IngestRevisionGraphGuardAcquireOutcome::AuthorityLost => {
                    return Ok(IngestAttemptMutationOutcome::AuthorityLost);
                }
                repositories::runtime_graph_repository::IngestRevisionGraphGuardAcquireOutcome::Superseded => {
                    return Err(GraphServiceError::RevisionSuperseded {
                        revision_id: authority.revision_id,
                    });
                }
                repositories::runtime_graph_repository::IngestRevisionGraphGuardAcquireOutcome::Busy => {
                    if tokio::time::Instant::now() >= deadline {
                        return Err(GraphServiceError::WriteContention {
                            message: format!(
                                "timed out waiting for graph reconcile ownership for library {} revision {}",
                                authority.library_id, authority.revision_id
                            ),
                        });
                    }
                    tokio::select! {
                        () = cancellation_token.cancelled() => {
                            return Err(GraphServiceError::Cancelled);
                        }
                        () = tokio::time::sleep(std::time::Duration::from_millis(25)) => {}
                    }
                }
            }
        };

        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let mut publication_guard = publication_guard;
        // Own everything captured by the higher-ranked savepoint future. The
        // only borrow tied to a particular invocation is `connection`; keeping
        // caller references in the boxed future would incorrectly require
        // them to be `'static` for every possible connection lifetime.
        let reconcile_state = state.clone();
        let reconcile_cancellation_token = cancellation_token.clone();
        let outcome = publication_guard
            .run_graph_savepoint(deadline, move |connection| {
                Box::pin(async move {
                    match tokio::time::timeout(
                        remaining,
                        crate::services::graph::rebuild::reconcile_revision_graph_authorized(
                            &reconcile_state,
                            authority,
                            document_id,
                            connection,
                            &reconcile_cancellation_token,
                        ),
                    )
                    .await
                    {
                        Ok(outcome) => outcome,
                        Err(_) => Err(GraphServiceError::StateConflict {
                            message: format!(
                                "graph reconcile exceeded configured timeout of {}s for revision {}",
                                timeout.as_secs(),
                                authority.revision_id
                            ),
                        }),
                    }
                })
            })
            .await;
        let outcome = match outcome {
            Ok(outcome) => Ok(outcome),
            Err(repositories::runtime_graph_repository::GraphSavepointError::Operation(
                GraphServiceError::Cancelled,
            )) => return Err(GraphServiceError::Cancelled),
            Err(repositories::runtime_graph_repository::GraphSavepointError::Operation(error)) => {
                Err(error)
            }
            Err(repositories::runtime_graph_repository::GraphSavepointError::Sqlx(error)) => {
                return Err(GraphServiceError::Internal(error.into()));
            }
        };
        Ok(IngestAttemptMutationOutcome::Applied(AuthorizedRevisionGraphReconcile {
            outcome,
            publication_guard,
        }))
    }
}

#[derive(Debug, Clone)]
struct GraphRevisionContext {
    revision_id: Uuid,
    document_id: Uuid,
    workspace_id: Uuid,
    library_id: Uuid,
    revision_number: i64,
}

impl From<crate::infra::knowledge_rows::KnowledgeRevisionRow> for GraphRevisionContext {
    fn from(row: crate::infra::knowledge_rows::KnowledgeRevisionRow) -> Self {
        Self {
            revision_id: row.revision_id,
            document_id: row.document_id,
            workspace_id: row.workspace_id,
            library_id: row.library_id,
            revision_number: row.revision_number,
        }
    }
}
