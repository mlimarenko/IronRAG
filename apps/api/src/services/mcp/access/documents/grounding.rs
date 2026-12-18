use super::*;
use crate::infra::knowledge_plane::RevisionEvidenceScope;
use crate::infra::repositories::{
    content_document_head_repository::DocumentChannelStates,
    content_knowledge_projection_repository::{prepared_chunk_positions, prepared_fact_references},
};
use crate::services::ops::service::{
    DocumentKnowledgeCoverageState, DocumentKnowledgeSignals, classify_document_knowledge_signals,
};

/// Convert a zero-based index to a one-based rank.
pub(super) fn saturating_rank(index: usize) -> i32 {
    i32::try_from(index.saturating_add(1)).unwrap_or(i32::MAX)
}

async fn revision_chunk_references(
    connection: &mut sqlx::PgConnection,
    scope: RevisionEvidenceScope,
) -> Result<Vec<McpChunkReference>, ApiError> {
    let positions = prepared_chunk_positions(connection, scope)
        .await
        .map_err(|error| ApiError::internal_with_log(error, "internal"))?;
    Ok(positions
        .into_iter()
        .map(|(chunk_id, index)| McpChunkReference {
            chunk_id,
            rank: index.saturating_add(1),
            score: 1.0,
            inclusion_reason: Some("revision_chunk".to_string()),
        })
        .collect())
}

/// A rebuild can replace chunks, facts and graph targets without changing the
/// revision. Resolve them in the same snapshot as the final publication check.
pub(super) async fn begin_reference_read(
    state: &AppState,
) -> Result<sqlx::Transaction<'static, sqlx::Postgres>, ApiError> {
    state
        .persistence
        .postgres
        .begin_with("begin isolation level repeatable read read only")
        .await
        .map_err(|error| ApiError::internal_with_log(error, "reference snapshot failed"))
}

pub(super) struct ReadableDocumentGrounding {
    pub readiness: DocumentKnowledgeCoverageState,
    pub status_reason: Option<String>,
    pub references: McpRevisionGroundingReferences,
}

pub(super) async fn readable_document_grounding(
    connection: &mut sqlx::PgConnection,
    scope: RevisionEvidenceScope,
    channels: &DocumentChannelStates,
    selected_chunks: Option<Vec<McpChunkReference>>,
    limit: i64,
    include_references: bool,
) -> Result<ReadableDocumentGrounding, ApiError> {
    let readiness = document_readiness(channels, true, false);
    let mut references = McpRevisionGroundingReferences::default();
    if include_references || readiness.readiness_kind != DocumentReadiness::Readable {
        references = collect_revision_grounding_references(
            connection,
            scope,
            selected_chunks,
            limit,
            include_references,
        )
        .await?;
    }
    let status_reason =
        readable_status_reason(&readiness, channels.vector_state.as_deref(), &references);
    if !include_references {
        references = McpRevisionGroundingReferences::default();
    }
    Ok(ReadableDocumentGrounding { readiness, status_reason, references })
}

async fn collect_revision_grounding_references(
    connection: &mut sqlx::PgConnection,
    scope: RevisionEvidenceScope,
    selected_chunks: Option<Vec<McpChunkReference>>,
    limit: i64,
    include_references: bool,
) -> Result<McpRevisionGroundingReferences, ApiError> {
    // Without references the status only needs to know if any evidence or fact exists.
    let limit = if include_references { limit } else { 1 };
    let mut references = McpRevisionGroundingReferences::default();
    if include_references {
        references.chunk_references = match selected_chunks {
            Some(ranked) => ranked,
            None => revision_chunk_references(connection, scope).await?,
        };
    }
    let chunk_ids =
        references.chunk_references.iter().map(|chunk| chunk.chunk_id).collect::<Vec<_>>();
    let rows = crate::infra::repositories::revision_references(
        connection,
        scope,
        &chunk_ids,
        limit,
        include_references,
    )
    .await
    .map_err(|error| ApiError::internal_with_log(error, "internal"))?;
    if include_references || rows.is_empty() {
        references.technical_fact_references =
            prepared_fact_references(connection, scope, &chunk_ids, limit)
                .await
                .map_err(|error| ApiError::internal_with_log(error, "internal"))?
                .into_iter()
                .enumerate()
                .map(|(index, fact)| McpTechnicalFactReference {
                    fact_id: fact.fact_id,
                    fact_kind: fact.fact_kind,
                    normalized_value: fact.normalized_value,
                    display_value: fact.display_value,
                    rank: saturating_rank(index),
                    score: fact.confidence.unwrap_or(1.0),
                    inclusion_reason: Some(
                        if fact.chunk_supported { "chunk_supported_fact" } else { "revision_fact" }
                            .to_string(),
                    ),
                })
                .collect();
    }
    for row in rows {
        let rank = row.rank.unwrap_or(i32::MAX);
        let score = row.score.unwrap_or(0.0);
        match row.kind.as_str() {
            "node" => references.entity_references.push(McpEntityReference {
                entity_id: row.id,
                rank,
                score,
                inclusion_reason: row.inclusion_reason,
            }),
            "edge" => references.relation_references.push(McpRelationReference {
                relation_id: row.id,
                rank,
                score,
                inclusion_reason: row.inclusion_reason,
            }),
            "evidence" => references.evidence_references.push(McpEvidenceReference {
                evidence_id: row.id,
                rank: saturating_rank(references.evidence_references.len()),
                score: row.score.unwrap_or(1.0),
                inclusion_reason: Some("revision_evidence".to_string()),
            }),
            _ => return Err(ApiError::Internal),
        }
    }
    Ok(references)
}

pub(super) fn document_readiness(
    channels: &DocumentChannelStates,
    published: bool,
    operational_revision_failed: bool,
) -> DocumentKnowledgeCoverageState {
    classify_document_knowledge_signals(DocumentKnowledgeSignals::from_states(
        channels.mutation_state.as_deref(),
        channels.queue_state.as_deref(),
        published,
        operational_revision_failed,
        channels.vector_state.as_deref(),
        channels.graph_state.as_deref(),
    ))
}

fn readable_status_reason(
    readiness: &DocumentKnowledgeCoverageState,
    vector_state: Option<&str>,
    grounding: &McpRevisionGroundingReferences,
) -> Option<String> {
    if readiness.readiness_kind == DocumentReadiness::Readable {
        let reason = match (vector_state, readiness.graph_coverage_kind.as_str()) {
            (Some("failed"), "failed") => {
                "document text is readable, but vector indexing and graph extraction failed"
            }
            (Some("failed"), _) => "document text is readable, but vector indexing failed",
            (_, "failed") => "document text is readable, but graph extraction failed",
            (Some("ready"), _) => "document text is readable, but graph coverage is unavailable",
            _ => "document text is readable, but vector search is unavailable",
        };
        return Some(reason.to_string());
    }
    if !grounding.technical_fact_references.is_empty()
        || !grounding.entity_references.is_empty()
        || !grounding.relation_references.is_empty()
        || !grounding.evidence_references.is_empty()
    {
        return None;
    }
    if readiness.graph_coverage_kind == "graph_sparse" {
        return Some(
            "document text is readable, but graph coverage is still sparse for this revision"
                .to_string(),
        );
    }
    Some(
        "document text is readable, but normalized technical facts and graph evidence are not available yet"
            .to_string(),
    )
}

pub(crate) const fn readability_state_from_kind(
    readiness_kind: DocumentReadiness,
) -> McpReadabilityState {
    match readiness_kind {
        DocumentReadiness::Failed => McpReadabilityState::Failed,
        DocumentReadiness::Processing => McpReadabilityState::Processing,
        DocumentReadiness::Empty => McpReadabilityState::Unavailable,
        DocumentReadiness::Readable
        | DocumentReadiness::GraphSparse
        | DocumentReadiness::GraphReady => McpReadabilityState::Readable,
    }
}
