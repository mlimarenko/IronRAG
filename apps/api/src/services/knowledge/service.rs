use sha2::Digest;
use uuid::Uuid;

use crate::{
    app::state::AppState,
    domains::knowledge::{
        KnowledgeChunk, KnowledgeContextBundle, KnowledgeDocument, KnowledgeLibraryGeneration,
        KnowledgeLibrarySummary, KnowledgeRevision, StructuredBlock, StructuredDocumentRevision,
        TypedTechnicalFact,
    },
    infra::{
        knowledge_plane::{
            IngestAttemptMutationOutcome, IngestRevisionExtractArtifact,
            IngestRevisionWriteAuthority,
        },
        repositories,
    },
    interfaces::http::router_support::ApiError,
    services::query::vector_dimensions::invalidate_library_embedding_profile_inventory,
    shared::extraction::technical_facts::{
        TechnicalFactKind, TechnicalFactQualifier, TechnicalFactValue,
    },
};

/// Extract-state projection result: the persisted text state plus the
/// optional readability timestamp. Named so the projection does not carry a
/// long nested `Result` type in its signature.
type RevisionTextStateChange = (&'static str, Option<chrono::DateTime<chrono::Utc>>);

/// Cohesive text-content payload for a revision text-state update.
#[derive(Debug, Clone)]
pub struct RevisionTextContent<'a> {
    pub text_state: &'a str,
    pub normalized_text: Option<&'a str>,
    pub text_checksum: Option<&'a str>,
    pub text_readable_at: Option<chrono::DateTime<chrono::Utc>>,
}

/// Cohesive extract payload for an ingest-fenced revision extract update.
#[derive(Debug, Clone)]
pub struct IngestRevisionExtractContent<'a> {
    pub extract_state: &'a str,
    pub normalized_text: Option<&'a str>,
    pub text_checksum: Option<&'a str>,
    pub image_checksum: Option<&'a str>,
}

fn revision_text_state_from_extract_state(
    extract_state: &str,
    normalized_text: Option<&str>,
) -> Result<RevisionTextStateChange, ApiError> {
    let text_state = match extract_state {
        "accepted" => "accepted",
        "processing" => "extracting_text",
        "ready" => "text_readable",
        "failed" => "failed",
        unsupported => {
            return Err(ApiError::BadRequest(format!("unsupported extract state: {unsupported}")));
        }
    };
    let text_readable_at = (extract_state == "ready")
        .then_some(chrono::Utc::now())
        .filter(|_| normalized_text.is_some_and(|text| !text.trim().is_empty()));
    Ok((text_state, text_readable_at))
}

#[derive(Debug, Clone)]
pub struct CreateKnowledgeDocumentCommand {
    pub document_id: Uuid,
    pub workspace_id: Uuid,
    pub library_id: Uuid,
    pub external_key: String,
    pub file_name: Option<String>,
    pub title: Option<String>,
    pub document_state: String,
}

#[derive(Debug, Clone)]
pub struct CreateKnowledgeRevisionCommand {
    pub revision_id: Uuid,
    pub workspace_id: Uuid,
    pub library_id: Uuid,
    pub document_id: Uuid,
    pub revision_number: i64,
    pub revision_state: String,
    pub revision_kind: String,
    pub storage_ref: Option<String>,
    pub source_uri: Option<String>,
    pub document_hint: Option<String>,
    pub mime_type: String,
    pub checksum: String,
    pub byte_size: i64,
    pub title: Option<String>,
    pub normalized_text: Option<String>,
    pub text_checksum: Option<String>,
    pub text_state: String,
    pub vector_state: String,
    pub graph_state: String,
    pub text_readable_at: Option<chrono::DateTime<chrono::Utc>>,
    pub vector_ready_at: Option<chrono::DateTime<chrono::Utc>>,
    pub graph_ready_at: Option<chrono::DateTime<chrono::Utc>>,
    pub superseded_by_revision_id: Option<Uuid>,
}

#[derive(Debug, Clone)]
pub struct PromoteKnowledgeDocumentCommand {
    pub document_id: Uuid,
}

#[derive(Debug, Clone)]
pub struct CreateKnowledgeChunkCommand {
    pub chunk_id: Uuid,
    pub workspace_id: Uuid,
    pub library_id: Uuid,
    pub document_id: Uuid,
    pub revision_id: Uuid,
    pub chunk_index: i32,
    pub chunk_kind: Option<String>,
    pub content_text: String,
    pub normalized_text: String,
    pub span_start: Option<i32>,
    pub span_end: Option<i32>,
    pub token_count: Option<i32>,
    pub support_block_ids: Vec<Uuid>,
    pub section_path: Vec<String>,
    pub heading_trail: Vec<String>,
    pub literal_digest: Option<String>,
    pub chunk_state: String,
    pub text_generation: Option<i64>,
    pub vector_generation: Option<i64>,
    pub quality_score: Option<f32>,
    pub window_text: Option<String>,
    /// Earliest record timestamp aggregated into this chunk (JSONL ingest
    /// only; None for non-temporal sources). Sourced from the authoritative
    /// `record_jsonl::extract_chunk_temporal_bounds` helper at ingest time.
    pub occurred_at: Option<chrono::DateTime<chrono::Utc>>,
    /// Latest record timestamp aggregated into this chunk. Equals
    /// `occurred_at` for single-record chunks; None when `occurred_at` is
    /// None.
    pub occurred_until: Option<chrono::DateTime<chrono::Utc>>,
}

#[derive(Clone, Default)]
pub struct KnowledgeService;

impl KnowledgeService {
    #[must_use]
    pub const fn new() -> Self {
        Self
    }

    pub async fn create_document_shell(
        &self,
        state: &AppState,
        command: CreateKnowledgeDocumentCommand,
    ) -> Result<KnowledgeDocument, ApiError> {
        let now = chrono::Utc::now();
        let row = state
            .document_store
            .upsert_document(&crate::infra::knowledge_rows::KnowledgeDocumentRow {
                document_id: command.document_id,
                workspace_id: command.workspace_id,
                library_id: command.library_id,
                external_key: command.external_key,
                file_name: command.file_name,
                title: command.title,
                source_uri: None,
                document_hint: None,
                document_state: command.document_state,
                active_revision_id: None,
                readable_revision_id: None,
                latest_revision_no: None,
                // Parentage/role are finalized on the promote path once the
                // content document's parent is resolved and a revision lands;
                // the shell mirror starts as an unparented primary document.
                parent_document_id: None,
                document_role: crate::domains::content::DOCUMENT_ROLE_PRIMARY.to_string(),
                created_at: now,
                updated_at: now,
                deleted_at: None,
            })
            .await
            .map_err(|e| ApiError::internal_with_log(e, "internal"))?;
        Ok(map_document_row(row))
    }

    pub async fn write_revision(
        &self,
        state: &AppState,
        command: CreateKnowledgeRevisionCommand,
    ) -> Result<KnowledgeRevision, ApiError> {
        let row = state
            .document_store
            .upsert_revision(&crate::infra::knowledge_rows::KnowledgeRevisionRow {
                revision_id: command.revision_id,
                workspace_id: command.workspace_id,
                library_id: command.library_id,
                document_id: command.document_id,
                revision_number: command.revision_number,
                revision_state: command.revision_state,
                revision_kind: command.revision_kind,
                storage_ref: command.storage_ref,
                source_uri: command.source_uri,
                document_hint: command.document_hint,
                mime_type: command.mime_type,
                checksum: command.checksum,
                title: command.title,
                byte_size: command.byte_size,
                normalized_text: command.normalized_text,
                text_checksum: command.text_checksum,
                image_checksum: None,
                text_state: command.text_state,
                vector_state: command.vector_state,
                graph_state: command.graph_state,
                text_readable_at: command.text_readable_at,
                vector_ready_at: command.vector_ready_at,
                graph_ready_at: command.graph_ready_at,
                superseded_by_revision_id: command.superseded_by_revision_id,
                created_at: chrono::Utc::now(),
            })
            .await
            .map_err(|e| ApiError::internal_with_log(e, "internal"))?;
        // PostgreSQL collapses the document→revision edge into the mandatory
        // `knowledge_revision.document_id` column written above. A second
        // graph-store update would only rewrite the same value in another
        // transaction and cannot add consistency.
        Ok(map_revision_row(row))
    }

    pub async fn promote_document(
        &self,
        state: &AppState,
        command: PromoteKnowledgeDocumentCommand,
    ) -> Result<KnowledgeDocument, ApiError> {
        // The command is only a wake-up hint. The repository transaction locks
        // and reads the current document head, so a delayed request cannot carry stale
        // state capable of regressing the projection.
        match repositories::content_knowledge_projection_repository::materialize_knowledge_document_from_readable_head(
            &state.persistence.postgres,
            command.document_id,
        )
        .await
        .map_err(|e| ApiError::internal_with_log(e, "internal"))?
        {
            repositories::content_knowledge_projection_repository::MaterializeKnowledgeDocumentOutcome::Materialized => {}
            repositories::content_knowledge_projection_repository::MaterializeKnowledgeDocumentOutcome::DocumentNotFound => {
                return Err(ApiError::resource_not_found("document", command.document_id));
            }
            repositories::content_knowledge_projection_repository::MaterializeKnowledgeDocumentOutcome::DocumentHeadNotFound
            | repositories::content_knowledge_projection_repository::MaterializeKnowledgeDocumentOutcome::RevisionNotFound => {
                return Err(ApiError::service_unavailable(
                    "document projection is converging; retry the promotion shortly",
                    "document_projection_converging",
                ));
            }
        }
        let row = state
            .document_store
            .get_document(command.document_id)
            .await
            .map_err(|e| ApiError::internal_with_log(e, "internal"))?
            .ok_or_else(|| ApiError::resource_not_found("document", command.document_id))?;
        Ok(map_document_row(row))
    }

    pub async fn set_revision_text_state(
        &self,
        state: &AppState,
        revision_id: Uuid,
        content: RevisionTextContent<'_>,
    ) -> Result<KnowledgeRevision, ApiError> {
        let current = state
            .document_store
            .get_revision(revision_id)
            .await
            .map_err(|e| ApiError::internal_with_log(e, "internal"))?
            .ok_or_else(|| ApiError::resource_not_found("knowledge_revision", revision_id))?;
        let row = state
            .document_store
            .update_revision_text_content(
                revision_id,
                content.normalized_text.or(current.normalized_text.as_deref()),
                content.text_checksum.or(current.text_checksum.as_deref()),
                content.text_state,
                content.text_readable_at.or(current.text_readable_at),
            )
            .await
            .map_err(|e| ApiError::internal_with_log(e, "internal"))?
            .ok_or_else(|| ApiError::resource_not_found("knowledge_revision", revision_id))?;
        Ok(map_revision_row(row))
    }

    pub async fn set_revision_extract_state(
        &self,
        state: &AppState,
        revision_id: Uuid,
        extract_state: &str,
        normalized_text: Option<&str>,
        text_checksum: Option<&str>,
    ) -> Result<KnowledgeRevision, ApiError> {
        let (text_state, text_readable_at) =
            revision_text_state_from_extract_state(extract_state, normalized_text)?;
        self.set_revision_text_state(
            state,
            revision_id,
            RevisionTextContent { text_state, normalized_text, text_checksum, text_readable_at },
        )
        .await
    }

    pub async fn set_ingest_revision_extract_state(
        &self,
        state: &AppState,
        authority: IngestRevisionWriteAuthority,
        content: IngestRevisionExtractContent<'_>,
    ) -> Result<IngestAttemptMutationOutcome<KnowledgeRevision>, ApiError> {
        let (text_state, text_readable_at) =
            revision_text_state_from_extract_state(content.extract_state, content.normalized_text)?;
        let artifact = if content.extract_state == "ready" {
            IngestRevisionExtractArtifact::Replace {
                normalized_text: content.normalized_text.ok_or_else(|| {
                    ApiError::BadRequest(
                        "ready extract state requires normalized text replacement".to_string(),
                    )
                })?,
                text_checksum: content.text_checksum.ok_or_else(|| {
                    ApiError::BadRequest(
                        "ready extract state requires text checksum replacement".to_string(),
                    )
                })?,
                text_readable_at,
                image_checksum: content.image_checksum,
            }
        } else {
            IngestRevisionExtractArtifact::StateOnly
        };
        state
            .document_store
            .update_revision_extract_artifact_fenced(authority, text_state, artifact)
            .await
            .map_err(|e| ApiError::internal_with_log(e, "internal"))
            .map(|outcome| match outcome {
                IngestAttemptMutationOutcome::Applied(row) => {
                    IngestAttemptMutationOutcome::Applied(map_revision_row(row))
                }
                IngestAttemptMutationOutcome::AuthorityLost => {
                    IngestAttemptMutationOutcome::AuthorityLost
                }
            })
    }

    pub async fn set_revision_storage_ref(
        &self,
        state: &AppState,
        revision_id: Uuid,
        storage_ref: Option<&str>,
    ) -> Result<KnowledgeRevision, ApiError> {
        let row = state
            .document_store
            .update_revision_storage_ref(revision_id, storage_ref)
            .await
            .map_err(|e| ApiError::internal_with_log(e, "internal"))?
            .ok_or_else(|| ApiError::resource_not_found("knowledge_revision", revision_id))?;
        Ok(map_revision_row(row))
    }

    pub async fn write_chunk(
        &self,
        state: &AppState,
        command: CreateKnowledgeChunkCommand,
    ) -> Result<KnowledgeChunk, ApiError> {
        let row = state
            .document_store
            .upsert_chunk(&crate::infra::knowledge_rows::KnowledgeChunkRow {
                chunk_id: command.chunk_id,
                workspace_id: command.workspace_id,
                library_id: command.library_id,
                document_id: command.document_id,
                revision_id: command.revision_id,
                chunk_index: command.chunk_index,
                chunk_kind: command.chunk_kind,
                content_text: command.content_text,
                normalized_text: command.normalized_text,
                span_start: command.span_start,
                span_end: command.span_end,
                token_count: command.token_count,
                support_block_ids: command.support_block_ids,
                section_path: command.section_path,
                heading_trail: command.heading_trail,
                literal_digest: command.literal_digest,
                chunk_state: command.chunk_state,
                text_generation: command.text_generation,
                vector_generation: command.vector_generation,
                quality_score: command.quality_score,
                window_text: command.window_text.clone(),
                occurred_at: command.occurred_at,
                occurred_until: command.occurred_until,
            })
            .await
            .map_err(|e| ApiError::internal_with_log(e, "internal"))?;
        state
            .graph_store
            .upsert_revision_chunk_edge(command.revision_id, command.chunk_id, command.library_id)
            .await
            .map_err(|e| ApiError::internal_with_log(e, "internal"))?;
        Ok(map_chunk_row(row))
    }

    pub async fn write_chunks(
        &self,
        state: &AppState,
        commands: Vec<CreateKnowledgeChunkCommand>,
    ) -> Result<Vec<KnowledgeChunk>, ApiError> {
        if commands.is_empty() {
            return Ok(Vec::new());
        }

        let rows = commands
            .iter()
            .map(|command| crate::infra::knowledge_rows::KnowledgeChunkRow {
                chunk_id: command.chunk_id,
                workspace_id: command.workspace_id,
                library_id: command.library_id,
                document_id: command.document_id,
                revision_id: command.revision_id,
                chunk_index: command.chunk_index,
                chunk_kind: command.chunk_kind.clone(),
                content_text: command.content_text.clone(),
                normalized_text: command.normalized_text.clone(),
                span_start: command.span_start,
                span_end: command.span_end,
                token_count: command.token_count,
                support_block_ids: command.support_block_ids.clone(),
                section_path: command.section_path.clone(),
                heading_trail: command.heading_trail.clone(),
                literal_digest: command.literal_digest.clone(),
                chunk_state: command.chunk_state.clone(),
                text_generation: command.text_generation,
                vector_generation: command.vector_generation,
                quality_score: command.quality_score,
                window_text: command.window_text.clone(),
                occurred_at: command.occurred_at,
                occurred_until: command.occurred_until,
            })
            .collect::<Vec<_>>();

        let inserted = state
            .document_store
            .insert_chunks(&rows)
            .await
            .map_err(|e| ApiError::internal_with_log(e, "internal"))?;

        let mut chunk_ids_by_revision =
            std::collections::BTreeMap::<Uuid, (Uuid, Vec<Uuid>)>::new();
        for command in &commands {
            let entry = chunk_ids_by_revision
                .entry(command.revision_id)
                .or_insert_with(|| (command.library_id, Vec::new()));
            entry.1.push(command.chunk_id);
        }
        for (revision_id, (library_id, chunk_ids)) in chunk_ids_by_revision {
            state
                .graph_store
                .insert_revision_chunk_edges(revision_id, &chunk_ids, library_id)
                .await
                .map_err(|e| ApiError::internal_with_log(e, "internal"))?;
        }

        Ok(inserted.into_iter().map(map_chunk_row).collect())
    }

    pub async fn list_revision_chunks(
        &self,
        state: &AppState,
        revision_id: Uuid,
    ) -> Result<Vec<KnowledgeChunk>, ApiError> {
        let rows = state
            .document_store
            .list_chunks_by_revision(revision_id)
            .await
            .map_err(|e| ApiError::internal_with_log(e, "internal"))?;
        Ok(rows.into_iter().map(map_chunk_row).collect())
    }

    pub async fn get_structured_revision(
        &self,
        state: &AppState,
        revision_id: Uuid,
    ) -> Result<Option<StructuredDocumentRevision>, ApiError> {
        let row = state
            .document_store
            .get_structured_revision(revision_id)
            .await
            .map_err(|e| ApiError::internal_with_log(e, "internal"))?;
        row.map(map_structured_revision_row).transpose()
    }

    pub async fn list_document_structured_revisions(
        &self,
        state: &AppState,
        document_id: Uuid,
    ) -> Result<Vec<StructuredDocumentRevision>, ApiError> {
        let rows = state
            .document_store
            .list_structured_revisions_by_document(document_id)
            .await
            .map_err(|e| ApiError::internal_with_log(e, "internal"))?;
        rows.into_iter().map(map_structured_revision_row).collect()
    }

    pub async fn list_structured_blocks(
        &self,
        state: &AppState,
        revision_id: Uuid,
    ) -> Result<Vec<StructuredBlock>, ApiError> {
        let rows = state
            .document_store
            .list_structured_blocks_by_revision(revision_id)
            .await
            .map_err(|e| ApiError::internal_with_log(e, "internal"))?;
        rows.into_iter().map(map_structured_block_row).collect()
    }

    pub async fn list_typed_technical_facts(
        &self,
        state: &AppState,
        revision_id: Uuid,
    ) -> Result<Vec<TypedTechnicalFact>, ApiError> {
        let rows = state
            .document_store
            .list_technical_facts_by_revision(revision_id)
            .await
            .map_err(|e| ApiError::internal_with_log(e, "internal"))?;
        rows.into_iter().map(map_typed_technical_fact_row).collect()
    }

    pub async fn list_typed_technical_facts_by_ids(
        &self,
        state: &AppState,
        fact_ids: &[Uuid],
    ) -> Result<Vec<TypedTechnicalFact>, ApiError> {
        if fact_ids.is_empty() {
            return Ok(Vec::new());
        }
        let rows = state
            .document_store
            .list_technical_facts_by_ids(fact_ids)
            .await
            .map_err(|e| ApiError::internal_with_log(e, "internal"))?;
        rows.into_iter().map(map_typed_technical_fact_row).collect()
    }

    pub async fn delete_revision_chunks(
        &self,
        state: &AppState,
        revision_id: Uuid,
    ) -> Result<Vec<KnowledgeChunk>, ApiError> {
        let revision = state
            .document_store
            .get_revision(revision_id)
            .await
            .map_err(|e| ApiError::internal_with_log(e, "internal"))?
            .ok_or_else(|| ApiError::resource_not_found("knowledge_revision", revision_id))?;
        let _vector_guard = state
            .application_services
            .search
            .vector_plane_write_guard(state, revision.library_id)
            .await
            .map_err(|e| ApiError::internal_with_log(e, "internal"))?;
        let expected_source_truth_version = repositories::get_library_source_truth_version(
            &state.persistence.postgres,
            revision.library_id,
        )
        .await
        .map_err(|e| ApiError::internal_with_log(e, "internal"))?;
        let _ = state
            .search_store
            .delete_chunk_vectors_by_revision_fenced(
                revision.library_id,
                revision_id,
                expected_source_truth_version,
            )
            .await
            .map_err(|e| ApiError::internal_with_log(e, "internal"))?;
        invalidate_library_embedding_profile_inventory(revision.library_id);
        let _ = state
            .graph_store
            .delete_revision_chunk_edges(revision_id)
            .await
            .map_err(|e| ApiError::internal_with_log(e, "internal"))?;
        let rows = state
            .document_store
            .delete_chunks_by_revision(revision_id)
            .await
            .map_err(|e| ApiError::internal_with_log(e, "internal"))?;
        Ok(rows.into_iter().map(map_chunk_row).collect())
    }

    pub fn get_bundle(
        &self,
        _state: &AppState,
        bundle_id: Uuid,
    ) -> Result<KnowledgeContextBundle, ApiError> {
        Err(ApiError::context_bundle_not_found(bundle_id))
    }

    pub async fn list_library_generations(
        &self,
        state: &AppState,
        library_id: Uuid,
    ) -> Result<Vec<KnowledgeLibraryGeneration>, ApiError> {
        let rows = self.derive_library_generation_rows(state, library_id).await?;
        Ok(rows.into_iter().map(map_library_generation_row).collect())
    }

    /// Authoritative library summary. Document metrics, graph topology, and
    /// typed-fact coverage are loaded from one repeatable-read repository
    /// snapshot so a concurrent graph publication cannot produce a mixed
    /// response.
    pub async fn get_library_summary(
        &self,
        state: &AppState,
        library_id: Uuid,
    ) -> Result<KnowledgeLibrarySummary, ApiError> {
        let (dashboard_snapshot, generations) = tokio::try_join!(
            async {
                repositories::content_document_list_repository::load_library_dashboard_snapshot(
                    &state.persistence.postgres,
                    library_id,
                )
                .await
                .map_err(|e| ApiError::internal_with_log(e, "internal"))
            },
            self.list_library_generations(state, library_id),
        )?;

        Ok(build_library_summary_from_dashboard_snapshot(
            library_id,
            &dashboard_snapshot,
            generations.into_iter().next(),
        ))
    }
}

pub(crate) fn build_library_summary_from_dashboard_snapshot(
    library_id: Uuid,
    dashboard_snapshot: &repositories::content_document_list_repository::LibraryDashboardSnapshot,
    latest_generation: Option<KnowledgeLibraryGeneration>,
) -> KnowledgeLibrarySummary {
    let metrics = &dashboard_snapshot.metrics;
    let graph_ready_document_count = metrics.graph_ready;
    let graph_sparse_document_count = metrics.graph_sparse;

    build_library_summary(
        library_id,
        LibrarySummaryInputs {
            document_counts_by_status: metrics.status_counts(),
            graph_ready_document_count,
            graph_sparse_document_count,
            typed_fact_document_count: dashboard_snapshot.typed_fact_document_count,
            graph_snapshot: dashboard_snapshot.graph_snapshot.as_ref(),
            latest_generation,
        },
    )
}

struct LibrarySummaryInputs<'a> {
    document_counts_by_status: std::collections::BTreeMap<String, i64>,
    graph_ready_document_count: i64,
    graph_sparse_document_count: i64,
    typed_fact_document_count: i64,
    graph_snapshot: Option<&'a repositories::RuntimeGraphSnapshotRow>,
    latest_generation: Option<KnowledgeLibraryGeneration>,
}

fn build_library_summary(
    library_id: Uuid,
    inputs: LibrarySummaryInputs<'_>,
) -> KnowledgeLibrarySummary {
    use ironrag_contracts::graph::GraphStatus;
    let graph_status = match inputs.graph_snapshot {
        None => GraphStatus::Empty,
        Some(snapshot) => match snapshot.graph_status.as_str() {
            "ready" if inputs.graph_sparse_document_count > 0 => GraphStatus::Partial,
            "ready" => GraphStatus::Ready,
            "empty" => GraphStatus::Empty,
            "stale" => GraphStatus::Stale,
            "building" if snapshot.node_count > 0 || snapshot.edge_count > 0 => {
                GraphStatus::Rebuilding
            }
            "building" => GraphStatus::Building,
            _ => GraphStatus::Failed,
        },
    };
    KnowledgeLibrarySummary {
        library_id,
        graph_status,
        document_counts_by_status: inputs.document_counts_by_status,
        node_count: inputs.graph_snapshot.map_or(0, |snapshot| i64::from(snapshot.node_count)),
        edge_count: inputs.graph_snapshot.map_or(0, |snapshot| i64::from(snapshot.edge_count)),
        graph_ready_document_count: inputs.graph_ready_document_count,
        graph_sparse_document_count: inputs.graph_sparse_document_count,
        typed_fact_document_count: inputs.typed_fact_document_count,
        updated_at: chrono::Utc::now(),
        latest_generation: inputs.latest_generation,
    }
}

impl KnowledgeService {
    pub async fn derive_library_generation_rows(
        &self,
        state: &AppState,
        library_id: Uuid,
    ) -> Result<Vec<crate::infra::knowledge_rows::KnowledgeLibraryGenerationRow>, ApiError> {
        // Shared one-shot aggregate — the previous implementation
        // iterated every document + fetched its revision list one document at a
        // time, producing thousands of sequential knowledge-store round-trips
        // on large libraries and dominating dashboard latency. The aggregate
        // returns the three readable revision numbers and a `latest_created_at`
        // field in one store call.
        let library = state.application_services.catalog.get_library(state, library_id).await?;
        let signals = aggregate_library_generation_signals_cached(state, library_id).await?;

        if !signals.has_ready_text && !signals.has_ready_vector && !signals.has_ready_graph {
            return Ok(Vec::new());
        }

        let degraded_state =
            if signals.has_ready_text && signals.has_ready_vector && signals.has_ready_graph {
                "ready"
            } else {
                "degraded"
            };
        let generation_id = derive_library_generation_id(
            library_id,
            signals.active_text_generation,
            signals.active_vector_generation,
            signals.active_graph_generation,
            degraded_state,
        );
        Ok(vec![crate::infra::knowledge_rows::KnowledgeLibraryGenerationRow {
            generation_id,
            workspace_id: library.workspace_id,
            library_id,
            active_text_generation: signals.active_text_generation,
            active_vector_generation: signals.active_vector_generation,
            active_graph_generation: signals.active_graph_generation,
            degraded_state: degraded_state.to_string(),
            updated_at: signals.latest_created_at.unwrap_or_else(chrono::Utc::now),
        }])
    }
}

fn map_document_row(row: crate::infra::knowledge_rows::KnowledgeDocumentRow) -> KnowledgeDocument {
    KnowledgeDocument {
        id: row.document_id,
        workspace_id: row.workspace_id,
        library_id: row.library_id,
        external_key: row.external_key,
        title: row.title,
        document_state: row.document_state,
        active_revision_id: row.active_revision_id,
        readable_revision_id: row.readable_revision_id,
        created_at: row.created_at,
        updated_at: row.updated_at,
    }
}

fn map_revision_row(row: crate::infra::knowledge_rows::KnowledgeRevisionRow) -> KnowledgeRevision {
    KnowledgeRevision {
        id: row.revision_id,
        document_id: row.document_id,
        revision_number: row.revision_number,
        revision_state: row.revision_state,
        source_uri: row.source_uri,
        document_hint: row.document_hint,
        mime_type: row.mime_type,
        checksum: row.checksum,
        title: row.title,
        byte_size: row.byte_size,
        normalized_text: row.normalized_text,
        text_checksum: row.text_checksum,
        text_state: row.text_state,
        vector_state: row.vector_state,
        graph_state: row.graph_state,
        text_readable_at: row.text_readable_at,
        vector_ready_at: row.vector_ready_at,
        graph_ready_at: row.graph_ready_at,
        created_at: row.created_at,
    }
}

fn map_chunk_row(row: crate::infra::knowledge_rows::KnowledgeChunkRow) -> KnowledgeChunk {
    KnowledgeChunk {
        id: row.chunk_id,
        revision_id: row.revision_id,
        chunk_index: row.chunk_index,
        content_text: row.content_text,
        token_count: row.token_count,
    }
}

fn map_structured_revision_row(
    row: crate::infra::knowledge_rows::KnowledgeStructuredRevisionRow,
) -> Result<StructuredDocumentRevision, ApiError> {
    let outline = serde_json::from_value(row.outline_json)
        .map_err(|e| ApiError::internal_with_log(e, "internal"))?;
    Ok(StructuredDocumentRevision {
        revision_id: row.revision_id,
        document_id: row.document_id,
        workspace_id: row.workspace_id,
        library_id: row.library_id,
        preparation_state: row.preparation_state,
        normalization_profile: row.normalization_profile,
        source_format: row.source_format,
        language_code: row.language_code,
        block_count: row.block_count,
        chunk_count: row.chunk_count,
        typed_fact_count: row.typed_fact_count,
        outline,
        prepared_at: row.prepared_at,
    })
}

pub(crate) fn map_structured_block_row(
    row: crate::infra::knowledge_rows::KnowledgeStructuredBlockRow,
) -> Result<StructuredBlock, ApiError> {
    let block_kind =
        row.block_kind.parse().map_err(|e| ApiError::internal_with_log(e, "internal"))?;
    let table_coordinates = row
        .table_coordinates_json
        .map(serde_json::from_value)
        .transpose()
        .map_err(|e| ApiError::internal_with_log(e, "internal"))?;
    Ok(StructuredBlock {
        block_id: row.block_id,
        revision_id: row.revision_id,
        ordinal: row.ordinal,
        block_kind,
        text: row.text,
        normalized_text: row.normalized_text,
        heading_trail: row.heading_trail,
        section_path: row.section_path,
        page_number: row.page_number,
        source_span: row.span_start.zip(row.span_end).map(|(start_offset, end_offset)| {
            crate::shared::extraction::structured_document::StructuredSourceSpan {
                start_offset,
                end_offset,
            }
        }),
        parent_block_id: row.parent_block_id,
        table_coordinates,
        code_language: row.code_language,
    })
}

fn map_typed_technical_fact_row(
    row: crate::infra::knowledge_rows::KnowledgeTechnicalFactRow,
) -> Result<TypedTechnicalFact, ApiError> {
    let fact_kind = row
        .fact_kind
        .parse::<TechnicalFactKind>()
        .map_err(|e| ApiError::internal_with_log(e, "internal"))?;
    let normalized_value = serde_json::from_value::<TechnicalFactValue>(row.normalized_value_json)
        .map_err(|e| ApiError::internal_with_log(e, "internal"))?;
    let qualifiers = serde_json::from_value::<Vec<TechnicalFactQualifier>>(row.qualifiers_json)
        .map_err(|e| ApiError::internal_with_log(e, "internal"))?;
    Ok(TypedTechnicalFact {
        fact_id: row.fact_id,
        revision_id: row.revision_id,
        document_id: row.document_id,
        workspace_id: row.workspace_id,
        library_id: row.library_id,
        fact_kind,
        normalized_value,
        display_value: row.display_value,
        qualifiers,
        support_block_ids: row.support_block_ids,
        support_chunk_ids: row.support_chunk_ids,
        confidence: row.confidence,
        extraction_kind: row.extraction_kind,
        conflict_group_id: row.conflict_group_id,
        created_at: row.created_at,
    })
}

fn map_library_generation_row(
    row: crate::infra::knowledge_rows::KnowledgeLibraryGenerationRow,
) -> KnowledgeLibraryGeneration {
    let generation_state = if row.active_graph_generation > 0 {
        "graph_ready"
    } else if row.active_vector_generation > 0 {
        "vector_ready"
    } else if row.active_text_generation > 0 {
        "text_readable"
    } else {
        "accepted"
    };
    KnowledgeLibraryGeneration {
        id: row.generation_id,
        library_id: row.library_id,
        generation_kind: "library".to_string(),
        generation_state: generation_state.to_string(),
        source_revision_id: None,
        created_at: row.updated_at,
        completed_at: None,
    }
}

fn derive_library_generation_id(
    library_id: Uuid,
    active_text_generation: i64,
    active_vector_generation: i64,
    active_graph_generation: i64,
    degraded_state: &str,
) -> Uuid {
    let seed = format!(
        "library-generation:{library_id}:{active_text_generation}:{active_vector_generation}:{active_graph_generation}:{degraded_state}"
    );
    let digest = sha2::Sha256::digest(seed.as_bytes());
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x50;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Uuid::from_bytes(bytes)
}

const LIBRARY_GENERATION_SIGNALS_CACHE_TTL_SECONDS: u64 = 30;

fn library_generation_signals_cache_key(library_id: Uuid) -> String {
    // Bumped v1→v2 when generation signals stopped reading the retired
    // single-dim vector relation and started deriving `vector_ready_max` from
    // `knowledge_revision.vector_state == "ready"`. The bump invalidates the
    // stale v1 entries on first read after deploy.
    format!("lib_generation_signals:v2:{library_id}")
}

/// Redis-cached wrapper around `DocumentStore::aggregate_library_generation_signals`.
///
/// The aggregate spans every `knowledge_revision` row in the library and can be
/// expensive under concurrent ingest. The hot callers — dashboard polling every
/// 2.5 s, knowledge summary, and the `library_summary` branch of assistant turns —
/// all tolerate a 30 s staleness window on the generation fingerprint (it tracks
/// revision completion, not per-turn state), so a short TTL swaps the aggregate
/// read for a 1–5 ms Redis GET without changing the contract.
async fn aggregate_library_generation_signals_cached(
    state: &AppState,
    library_id: Uuid,
) -> Result<crate::infra::knowledge_rows::LibraryGenerationSignals, ApiError> {
    use redis::AsyncCommands;
    let cache_key = library_generation_signals_cache_key(library_id);

    if let Ok(mut conn) = crate::infra::process_witness::witnessed_multiplexed_connection(
        &state.persistence.redis,
        Some(&state.persistence.process_witness),
        "connect to redis for library generation signals read",
    )
    .await
        && let Ok(Some(bytes)) = conn.get::<_, Option<Vec<u8>>>(&cache_key).await
        && let Ok(signals) =
            serde_json::from_slice::<crate::infra::knowledge_rows::LibraryGenerationSignals>(&bytes)
    {
        return Ok(signals);
    }

    let signals = state
        .document_store
        .aggregate_library_generation_signals(library_id)
        .await
        .map_err(|e| ApiError::internal_with_log(e, "internal"))?;

    if let Ok(mut conn) = crate::infra::process_witness::witnessed_multiplexed_connection(
        &state.persistence.redis,
        Some(&state.persistence.process_witness),
        "connect to redis for library generation signals write",
    )
    .await
        && let Ok(encoded) = serde_json::to_vec(&signals)
    {
        let _: Result<(), _> = conn
            .set_ex::<_, _, ()>(cache_key, encoded, LIBRARY_GENERATION_SIGNALS_CACHE_TTL_SECONDS)
            .await;
    }

    Ok(signals)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_state_maps_text_readiness_only_when_ready_text_is_nonblank() {
        for (extract_state, text, expected_state, readable) in [
            ("accepted", Some("text"), "accepted", false),
            ("processing", Some("text"), "extracting_text", false),
            ("failed", Some("text"), "failed", false),
            ("ready", None, "text_readable", false),
            ("ready", Some(" \n\t"), "text_readable", false),
            ("ready", Some("text"), "text_readable", true),
        ] {
            let (state, readable_at) =
                revision_text_state_from_extract_state(extract_state, text).expect("known state");
            assert_eq!(state, expected_state, "{extract_state}");
            assert_eq!(readable_at.is_some(), readable, "{extract_state}: {text:?}");
        }
        assert!(matches!(
            revision_text_state_from_extract_state("unknown", Some("text")),
            Err(ApiError::BadRequest(message)) if message == "unsupported extract state: unknown",
        ));
    }

    #[test]
    fn library_summary_reports_measured_typed_fact_document_count() {
        let summary = build_library_summary(
            Uuid::nil(),
            LibrarySummaryInputs {
                document_counts_by_status: std::collections::BTreeMap::new(),
                graph_ready_document_count: 0,
                graph_sparse_document_count: 0,
                typed_fact_document_count: 3,
                graph_snapshot: None,
                latest_generation: None,
            },
        );

        assert_eq!(summary.typed_fact_document_count, 3);
    }

    #[test]
    fn library_summary_uses_status_buckets_independent_of_graph_coverage() {
        let snapshot = repositories::content_document_list_repository::LibraryDashboardSnapshot {
            metrics: ironrag_contracts::documents::LibraryDocumentMetrics {
                total: 8,
                ready: 1,
                processing: 1,
                queued: 1,
                paused: 1,
                failed: 1,
                canceled: 1,
                pending_materialization: 1,
                empty: 1,
                graph_ready: 0,
                graph_sparse: 1,
                readable: 2,
                recomputed_at: chrono::Utc::now(),
            },
            graph_snapshot: None,
            typed_fact_document_count: 0,
            oldest_available_queued_job_at: None,
        };
        let summary = build_library_summary_from_dashboard_snapshot(Uuid::nil(), &snapshot, None);
        assert_eq!(summary.document_counts_by_status.len(), 8);
        for status in ironrag_contracts::documents::DocumentStatus::ALL {
            assert_eq!(summary.document_counts_by_status.get(status.as_str()), Some(&1));
        }
        assert_eq!(summary.graph_sparse_document_count, 1);
        assert!(!summary.document_counts_by_status.contains_key("graph_sparse"));
    }
}
