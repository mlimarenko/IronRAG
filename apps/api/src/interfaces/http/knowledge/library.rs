use axum::{
    Json,
    extract::{Path, Query, State},
};
use serde::Serialize;
use uuid::Uuid;

use super::{
    BENCHMARK_REFUSED, KNOWLEDGE_READ_REQUIRED, KnowledgeLibrarySummaryResponse,
    KnowledgeListPageQuery, paginate_offset_slice,
};
use crate::{
    app::state::AppState,
    domains::knowledge::KnowledgeLibraryGeneration,
    infra::knowledge_rows::{
        KnowledgeBundleChunkReferenceRow, KnowledgeBundleEntityReferenceRow,
        KnowledgeBundleEvidenceReferenceRow, KnowledgeBundleRelationReferenceRow,
        KnowledgeContextBundleRow, KnowledgeRetrievalTraceRow,
    },
    interfaces::http::{
        auth::AuthContext,
        authorization::{POLICY_KNOWLEDGE_READ, load_library_and_authorize},
        router_support::ApiError,
    },
};

#[derive(Debug, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgeContextBundleDetailResponse {
    bundle: KnowledgeContextBundleRow,
    traces: Vec<KnowledgeRetrievalTraceRow>,
    chunk_references: Vec<KnowledgeBundleChunkReferenceRow>,
    entity_references: Vec<KnowledgeBundleEntityReferenceRow>,
    relation_references: Vec<KnowledgeBundleRelationReferenceRow>,
    evidence_references: Vec<KnowledgeBundleEvidenceReferenceRow>,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgeContextBundleListResponse {
    items: Vec<KnowledgeContextBundleRow>,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_cursor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    total: Option<i64>,
}

/// List saved context bundles for a library.
///
/// Each page includes the total number of bundles. Use a bundle ID to
/// inspect the retrieval traces and the sources selected for that query.
#[utoipa::path(
    get,
    path = "/v1/knowledge/libraries/{libraryId}/context-bundles",
    tag = "knowledge",
    operation_id = "listKnowledgeContextBundles",
    params(
        ("libraryId" = uuid::Uuid, Path, description = "Library identifier"),
        KnowledgeListPageQuery,
    ),
    responses(
        (status = 200, description = "Context bundles for the library", body = KnowledgeContextBundleListResponse),
        (status = 400, description = "Invalid cursor or limit"),
        (status = 401, description = KNOWLEDGE_READ_REQUIRED),
        (status = 403, description = BENCHMARK_REFUSED),
        (status = 404, description = "Library not found"),
    ),
)]
#[tracing::instrument(
    level = "info",
    name = "http.knowledge.list_context_bundles",
    skip_all,
    fields(library_id = %library_id, item_count)
)]
pub async fn list_context_bundles(
    auth: AuthContext,
    State(state): State<AppState>,
    Path(library_id): Path<Uuid>,
    Query(query): Query<KnowledgeListPageQuery>,
) -> Result<Json<KnowledgeContextBundleListResponse>, ApiError> {
    let span = tracing::Span::current();
    let _ = load_library_and_authorize(&auth, &state, library_id, POLICY_KNOWLEDGE_READ).await?;
    let bundles = state
        .context_store
        .list_bundles_by_library(library_id)
        .await
        .map_err(|e| ApiError::internal_with_log(e, "internal"))?;
    let (items, next_cursor, total) = paginate_offset_slice(bundles, &query)?;
    span.record("item_count", items.len());
    Ok(Json(KnowledgeContextBundleListResponse {
        items: items.into_iter().map(public_context_bundle).collect(),
        next_cursor,
        total: Some(total),
    }))
}

fn public_context_bundle(mut bundle: KnowledgeContextBundleRow) -> KnowledgeContextBundleRow {
    // Library diagnostics survive execution retention and source withdrawal.
    // Only the execution endpoint can re-authorize answer text and citations.
    if let Some(fields) = bundle.candidate_summary.as_object_mut() {
        fields.retain(|key, value| {
            value.is_number()
                || value.is_boolean()
                || (matches!(key.as_str(), "answerDisposition" | "answerKind") && value.is_string())
        });
    } else {
        bundle.candidate_summary = serde_json::json!({});
    }
    // Warning messages can quote the answer, including unsupported literals.
    if let Some(warnings) = bundle.verification_warnings.as_array_mut() {
        warnings.retain_mut(|warning| {
            let Some(fields) = warning.as_object_mut() else { return false };
            fields.retain(|key, value| key == "code" && value.is_string());
            !fields.is_empty()
        });
    } else {
        bundle.verification_warnings = serde_json::json!([]);
    }
    redact_library_diagnostics(&mut bundle.assembly_diagnostics);
    bundle
}

#[cfg(test)]
mod public_bundle_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn public_bundle_keeps_counters_but_not_answer_or_source_text() -> anyhow::Result<()> {
        let at = ironrag_contracts::Timestamp::now();
        let row = KnowledgeContextBundleRow {
            bundle_id: Uuid::from_u128(1),
            workspace_id: Uuid::from_u128(2),
            library_id: Uuid::from_u128(3),
            query_execution_id: Some(Uuid::from_u128(4)),
            bundle_state: "complete".into(),
            bundle_strategy: "structured".into(),
            requested_mode: "hybrid".into(),
            resolved_mode: "hybrid".into(),
            selected_fact_ids: Vec::new(),
            verification_state: "verified".into(),
            verification_warnings: json!([{"code": "unsupported_literal", "message": "Literal `source text`"}]),
            freshness_snapshot: json!({}),
            candidate_summary: json!({
                "answerDisposition": "factual_ready",
                "finalChunkReferences": 2,
                "semanticVerification": {"sources": [{"text": "source text"}]},
                "answerClarification": {"answerCandidates": [{"label": "candidate"}]},
                "semanticRequiredVerbatim": [{"sourceId": "s_one", "span": {"start": 3, "end": 47}}]
            }),
            assembly_diagnostics: json!({
                "verificationWarnings": [{"message": "Literal `source text`"}],
                "queryIr": {"subjects": ["source text"]},
                "assistantGrounding": {"documentReferences": [{"excerpt": "source text"}]},
                "structuredEvidence": {"assistantDocumentReferenceCount": 1}
            }),
            created_at: at,
            updated_at: at,
        };
        let wire = serde_json::to_value(public_context_bundle(row.clone()))?;
        assert_eq!(wire["verification_warnings"], json!([{"code": "unsupported_literal"}]));
        assert!(row.verification_warnings[0]["message"].is_string());
        assert_eq!(
            wire["candidate_summary"],
            json!({"answerDisposition": "factual_ready", "finalChunkReferences": 2})
        );
        assert_eq!(
            wire["assembly_diagnostics"],
            json!({"structuredEvidence": {"assistantDocumentReferenceCount": 1}})
        );
        assert!(row.assembly_diagnostics.get("assistantGrounding").is_some());
        assert!(row.candidate_summary.get("semanticVerification").is_some());
        assert!(row.candidate_summary.get("semanticRequiredVerbatim").is_some());
        Ok(())
    }
}

/// Check document and graph coverage.
///
/// Check `graphStatus` before comparing graph sizes. A stale graph includes
/// only nodes and edges backed by current sources and may be incomplete.
#[tracing::instrument(
    level = "info",
    name = "http.knowledge.get_library_summary",
    skip_all,
    fields(library_id = %library_id)
)]
#[utoipa::path(
    get,
    path = "/v1/knowledge/libraries/{libraryId}/summary",
    tag = "knowledge",
    operation_id = "getKnowledgeLibrarySummary",
    params(("libraryId" = uuid::Uuid, Path, description = "Library identifier")),
    responses(
        (status = 200, description = "Knowledge library summary", body = KnowledgeLibrarySummaryResponse),
        (status = 401, description = KNOWLEDGE_READ_REQUIRED),
        (status = 403, description = BENCHMARK_REFUSED),
        (status = 404, description = "Library not found"),
    ),
)]
pub async fn get_library_summary(
    auth: AuthContext,
    State(state): State<AppState>,
    Path(library_id): Path<Uuid>,
) -> Result<Json<KnowledgeLibrarySummaryResponse>, ApiError> {
    let library =
        load_library_and_authorize(&auth, &state, library_id, POLICY_KNOWLEDGE_READ).await?;
    let summary =
        state.application_services.knowledge.get_library_summary(&state, library.id).await?;
    Ok(Json(KnowledgeLibrarySummaryResponse {
        library_id: summary.library_id,
        document_counts_by_status: summary.document_counts_by_status,
        graph_status: summary.graph_status,
        node_count: summary.node_count,
        edge_count: summary.edge_count,
        graph_ready_document_count: summary.graph_ready_document_count,
        graph_sparse_document_count: summary.graph_sparse_document_count,
        typed_fact_document_count: summary.typed_fact_document_count,
        updated_at: summary.updated_at,
        latest_generation: summary.latest_generation,
    }))
}

/// Inspect a query's context bundle.
///
/// Returns retrieval traces and references to the selected chunks,
/// entities, relations and evidence.
#[tracing::instrument(
    level = "info",
    name = "http.get_context_bundle",
    skip_all,
    fields(bundle_id = %bundle_id)
)]
#[utoipa::path(
    get,
    path = "/v1/knowledge/context-bundles/{bundleId}",
    tag = "knowledge",
    operation_id = "getKnowledgeContextBundle",
    params(("bundleId" = uuid::Uuid, Path, description = "Context bundle identifier")),
    responses(
        (status = 200, description = "Context bundle detail", body = KnowledgeContextBundleDetailResponse),
        (status = 401, description = KNOWLEDGE_READ_REQUIRED),
        (status = 403, description = BENCHMARK_REFUSED),
        (status = 404, description = "Bundle or its library not found"),
    ),
)]
pub async fn get_context_bundle(
    auth: AuthContext,
    State(state): State<AppState>,
    Path(bundle_id): Path<Uuid>,
) -> Result<Json<KnowledgeContextBundleDetailResponse>, ApiError> {
    let bundle_set = state
        .context_store
        .get_bundle_reference_set(bundle_id)
        .await
        .map_err(|e| ApiError::internal_with_log(e, "internal"))?
        .ok_or_else(|| ApiError::context_bundle_not_found(bundle_id))?;
    let _ = load_library_and_authorize(
        &auth,
        &state,
        bundle_set.bundle.library_id,
        POLICY_KNOWLEDGE_READ,
    )
    .await?;
    let traces = state
        .context_store
        .list_traces_by_bundle(bundle_set.bundle.bundle_id)
        .await
        .map_err(|e| ApiError::internal_with_log(e, "internal"))?;
    let traces = traces
        .into_iter()
        .map(|mut trace| {
            redact_library_diagnostics(&mut trace.diagnostics_json);
            trace
        })
        .collect();
    Ok(Json(KnowledgeContextBundleDetailResponse {
        bundle: public_context_bundle(bundle_set.bundle),
        traces,
        chunk_references: bundle_set.chunk_references,
        entity_references: bundle_set.entity_references,
        relation_references: bundle_set.relation_references,
        evidence_references: bundle_set.evidence_references,
    }))
}

// Trace diagnostics start as a copy of the bundle's assembly diagnostics.
fn redact_library_diagnostics(diagnostics: &mut serde_json::Value) {
    let Some(fields) = diagnostics.as_object_mut() else {
        *diagnostics = serde_json::json!({});
        return;
    };
    for key in ["candidateIdentityTrace", "assistantGrounding", "verificationWarnings", "queryIr"] {
        fields.remove(key);
    }
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgeLibraryGenerationListResponse {
    items: Vec<KnowledgeLibraryGeneration>,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_cursor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    total: Option<i64>,
}

/// Get the current library generation.
///
/// The list contains at most one entry, derived from text, vector and
/// graph readiness. It is empty if none of the three is ready.
#[tracing::instrument(
    level = "info",
    name = "http.list_library_generations",
    skip_all,
    fields(library_id = %library_id, item_count)
)]
#[utoipa::path(
    get,
    path = "/v1/knowledge/libraries/{libraryId}/generations",
    tag = "knowledge",
    operation_id = "listKnowledgeLibraryGenerations",
    params(("libraryId" = uuid::Uuid, Path, description = "Library identifier")),
    responses(
        (status = 200, description = "Current library generation, if available", body = KnowledgeLibraryGenerationListResponse),
        (status = 401, description = KNOWLEDGE_READ_REQUIRED),
        (status = 403, description = BENCHMARK_REFUSED),
        (status = 404, description = "Library not found"),
    ),
)]
pub async fn list_library_generations(
    auth: AuthContext,
    State(state): State<AppState>,
    Path(library_id): Path<Uuid>,
) -> Result<Json<KnowledgeLibraryGenerationListResponse>, ApiError> {
    let span = tracing::Span::current();
    let _ = load_library_and_authorize(&auth, &state, library_id, POLICY_KNOWLEDGE_READ).await?;
    let generations =
        state.application_services.knowledge.list_library_generations(&state, library_id).await?;
    span.record("item_count", generations.len());
    let total = generations.len() as i64;
    Ok(Json(KnowledgeLibraryGenerationListResponse {
        items: generations,
        next_cursor: None,
        total: Some(total),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn public_bundle_projection_redacts_candidate_identity_trace() {
        let mut diagnostics = json!({
            "candidateIdentityTrace": {"candidates": [{"chunkId": "x"}]},
            "queryIr": {"subjects": ["private"]},
            "bundleAssemblyMs": 3
        });
        redact_library_diagnostics(&mut diagnostics);
        assert_eq!(diagnostics, json!({"bundleAssemblyMs": 3}));
    }

    #[test]
    fn public_bundle_hides_opaque_diagnostics() {
        let mut diagnostics = json!("opaque");
        redact_library_diagnostics(&mut diagnostics);
        assert_eq!(diagnostics, json!({}));
    }
}
