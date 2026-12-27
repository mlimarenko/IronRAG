use crate::infra::knowledge_plane::{
    ChunkLexicalQuery, RevisionEvidenceScope, VectorSimilaritySearchInput,
};
use crate::interfaces::http::router_support::current_embedding_search_guard;

use super::grounding::saturating_rank;
use super::resolution::SearchEmbeddingResolution;
use super::*;
use crate::infra::knowledge_plane::LexicalQueryOrigin;
use crate::infra::postgres::pg_document_store::PgDocumentStore;
use crate::infra::repositories::content_document_head_repository;
use crate::mcp_types::{
    McpExactChunkWindow, McpSearchDegradation, McpSearchDegradationReason, McpSearchExcerptKind,
};
use crate::services::query::execution::is_source_profile_chunk_row;

use std::collections::{BTreeSet, HashSet};

const MCP_SEARCH_REVALIDATION_HEADROOM_MULTIPLIER: usize = 3;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, sqlx::FromRow)]
struct SearchEvidenceScope {
    workspace_id: Uuid,
    library_id: Uuid,
    document_id: Uuid,
    readable_revision_id: Option<Uuid>,
}

impl SearchEvidenceScope {
    const fn new(
        workspace_id: Uuid,
        library_id: Uuid,
        document_id: Uuid,
        readable_revision_id: Option<Uuid>,
    ) -> Self {
        Self { workspace_id, library_id, document_id, readable_revision_id }
    }

    fn from_hit(hit: &McpDocumentHit) -> Self {
        Self::new(hit.workspace_id, hit.library_id, hit.document_id, hit.latest_revision_id)
    }
}

fn accumulator_matches_scope(
    accumulator: &McpDocumentAccumulator,
    scope: SearchEvidenceScope,
) -> bool {
    accumulator.workspace_id == scope.workspace_id
        && accumulator.library_id == scope.library_id
        && accumulator.document_id == scope.document_id
        && accumulator.readable_revision_id == scope.readable_revision_id
}

fn accumulator_accepts_scope(
    accumulators: &HashMap<Uuid, McpDocumentAccumulator>,
    scope: SearchEvidenceScope,
) -> bool {
    accumulators
        .get(&scope.document_id)
        .is_none_or(|accumulator| accumulator_matches_scope(accumulator, scope))
}

fn accumulator_for_exact_scope(
    accumulators: &mut HashMap<Uuid, McpDocumentAccumulator>,
    scope: SearchEvidenceScope,
    create: impl FnOnce() -> McpDocumentAccumulator,
) -> Option<&mut McpDocumentAccumulator> {
    use std::collections::hash_map::Entry;

    match accumulators.entry(scope.document_id) {
        Entry::Occupied(entry) => {
            accumulator_matches_scope(entry.get(), scope).then(|| entry.into_mut())
        }
        Entry::Vacant(entry) => {
            let accumulator = create();
            accumulator_matches_scope(&accumulator, scope).then(|| entry.insert(accumulator))
        }
    }
}

struct SearchLibraryMaterial {
    metadata_hits:
        Vec<crate::infra::repositories::content_metadata_search_repository::ContentDocumentMetadataSearchRow>,
    structured_block_hits: Vec<
        crate::infra::repositories::content_structured_block_search_repository::ContentStructuredBlockSearchRow,
    >,
    lexical_chunk_hits: Vec<KnowledgeChunkSearchRow>,
    vector_chunk_hits: Vec<KnowledgeChunkVectorSearchRow>,
    vector_degradation: Option<McpSearchDegradationReason>,
    chunk_map: HashMap<Uuid, KnowledgeChunkRow>,
    document_map: HashMap<Uuid, KnowledgeDocumentRow>,
    revision_map: HashMap<Uuid, KnowledgeRevisionRow>,
}

async fn load_search_library_material(
    state: &AppState,
    library: &VisibleLibraryContext,
    query: &str,
    lexical_limit: usize,
    ui: Option<&UiToolInvocation>,
) -> Result<SearchLibraryMaterial, ApiError> {
    let metadata_hits = content_metadata_search_repository::search_document_metadata_rows(
        &state.persistence.postgres,
        library.library.id,
        query,
        lexical_limit as u32,
    )
    .await
    .map_err(|error| ApiError::internal_with_log(error, "internal"))?;
    let structured_block_hits =
        content_structured_block_search_repository::search_readable_structured_blocks_without_ready_chunks(
            &state.persistence.postgres,
            library.library.id,
            query,
            lexical_limit as u32,
        )
        .await
        .map_err(|error| ApiError::internal_with_log(error, "internal"))?;
    let lexical_chunk_hits =
        search_chunks_with_query_variants(state, library.library.id, query, lexical_limit).await?;
    let embedding_resolution =
        resolve_search_embedding_context(state, library.library.id, query, ui).await?;
    let (vector_chunk_hits, vector_degradation) = match embedding_resolution {
        SearchEmbeddingResolution::Ready(context) => {
            load_vector_search_hits(state, library.library.id, &context, lexical_limit).await?
        }
        SearchEmbeddingResolution::EmptyInventory => (Vec::new(), None),
        SearchEmbeddingResolution::ProviderUnavailable => {
            (Vec::new(), Some(McpSearchDegradationReason::EmbeddingProviderUnavailable))
        }
    };
    let all_chunk_ids = lexical_chunk_hits
        .iter()
        .map(|hit| hit.chunk_id)
        .chain(vector_chunk_hits.iter().map(|hit| hit.chunk_id))
        .collect::<Vec<_>>();
    let chunk_map = load_knowledge_chunks_by_ids(state, &all_chunk_ids)
        .await?
        .into_iter()
        .map(|row| (row.chunk_id, row))
        .collect::<HashMap<_, _>>();
    let chunk_document_ids = unique_chunk_document_ids(&chunk_map);
    let revision_ids = chunk_map
        .values()
        .map(|chunk| chunk.revision_id)
        .chain(structured_block_hits.iter().map(|hit| hit.readable_revision_id))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let (document_rows, revision_rows) = tokio::try_join!(
        state.document_store.list_documents_by_ids(&chunk_document_ids),
        state.document_store.list_revisions_by_ids(&revision_ids),
    )
    .map_err(|error| ApiError::internal_with_log(error, "internal"))?;
    Ok(SearchLibraryMaterial {
        metadata_hits,
        structured_block_hits,
        lexical_chunk_hits,
        vector_chunk_hits,
        vector_degradation,
        chunk_map,
        document_map: document_rows.into_iter().map(|row| (row.document_id, row)).collect(),
        revision_map: revision_rows.into_iter().map(|row| (row.revision_id, row)).collect(),
    })
}

fn accumulate_structured_block_search_hits(
    accumulators: &mut HashMap<Uuid, McpDocumentAccumulator>,
    prepared_evidence_scopes: &mut HashSet<SearchEvidenceScope>,
    hits: &[crate::infra::repositories::content_structured_block_search_repository::ContentStructuredBlockSearchRow],
    revisions: &HashMap<Uuid, KnowledgeRevisionRow>,
    query: &str,
    read_window_chars: usize,
) {
    let document_ranks = dense_document_ranks_by_best_hit(hits.iter().filter_map(|hit| {
        let scope = SearchEvidenceScope::new(
            hit.workspace_id,
            hit.library_id,
            hit.document_id,
            Some(hit.readable_revision_id),
        );
        accumulator_accepts_scope(accumulators, scope).then_some((hit.document_id, hit.text_score))
    }));
    for hit in hits {
        let scope = SearchEvidenceScope::new(
            hit.workspace_id,
            hit.library_id,
            hit.document_id,
            Some(hit.readable_revision_id),
        );
        let Some(document_rank) = document_ranks.get(&hit.document_id).copied() else {
            continue;
        };
        let Some(accumulator) = accumulator_for_exact_scope(accumulators, scope, || {
            McpDocumentAccumulator::from_structured_block(hit)
        }) else {
            continue;
        };
        accumulator.observe_lane(SearchLane::StructuredBlock, document_rank);
        let canonical = revisions
            .get(&hit.readable_revision_id)
            .filter(|revision| {
                revision.document_id == hit.document_id
                    && revision.workspace_id == hit.workspace_id
                    && revision.library_id == hit.library_id
            })
            .and_then(|revision| revision.normalized_text.as_deref());
        accumulator.merge_structured_block_match(hit, canonical, query, read_window_chars);
        prepared_evidence_scopes.insert(scope);
    }
}

async fn load_vector_search_hits(
    state: &AppState,
    library_id: Uuid,
    context: &McpSearchEmbeddingContext,
    lexical_limit: usize,
) -> Result<(Vec<KnowledgeChunkVectorSearchRow>, Option<McpSearchDegradationReason>), ApiError> {
    let _vector_guard = current_embedding_search_guard(
        state,
        library_id,
        &context.embedding_profile_key,
        context.inventory_version,
    )
    .await?;
    validate_embedding_vector_dimensions(
        context.dimensions,
        &context.query_vector,
        "MCP document search query",
    )
    .map_err(|error| ApiError::internal_with_log(error, "internal"))?;
    match state
        .search_store
        .search_chunk_vectors_by_document_similarity(
            VectorSimilaritySearchInput {
                dim: context.dimensions,
                library_id,
                embedding_model_key: &context.embedding_profile_key,
                query_vector: &context.query_vector,
                n_probe: None,
            },
            lexical_limit,
            None,
            None,
        )
        .await
    {
        Ok(rows) => Ok((rows, None)),
        Err(error) if is_operational_vector_store_failure(&error) => {
            warn!(
                %library_id,
                model_catalog_id = %context.model_catalog_id,
                error = ?error,
                "mcp search vector lookup failed; degrading to lexical-only MCP search",
            );
            Ok((Vec::new(), Some(McpSearchDegradationReason::VectorStoreUnavailable)))
        }
        Err(error) => Err(ApiError::internal_with_log(error, "internal")),
    }
}

fn is_operational_vector_store_failure(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause.downcast_ref::<sqlx::Error>().is_some_and(|error| match error {
            sqlx::Error::Io(_) | sqlx::Error::PoolTimedOut | sqlx::Error::PoolClosed => true,
            sqlx::Error::Database(database) => {
                database.code().is_some_and(|code| code.starts_with("08") || code == "57P03")
            }
            _ => false,
        })
    })
}

fn ensure_search_outcome_has_evidence(
    has_hits: bool,
    has_degradations: bool,
) -> Result<(), ApiError> {
    if !has_hits && has_degradations {
        return Err(ApiError::ServiceUnavailable {
            message: "document search degraded and returned no evidence".to_string(),
            kind: "retrieval_degraded",
        });
    }
    Ok(())
}

fn unique_chunk_document_ids(chunk_map: &HashMap<Uuid, KnowledgeChunkRow>) -> Vec<Uuid> {
    chunk_map
        .values()
        .map(|chunk| chunk.document_id)
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect()
}

fn accumulate_metadata_search_hits(
    accumulators: &mut HashMap<Uuid, McpDocumentAccumulator>,
    metadata_hits: &[crate::infra::repositories::content_metadata_search_repository::ContentDocumentMetadataSearchRow],
    query: &str,
) {
    for (index, hit) in metadata_hits.iter().enumerate() {
        let scope = SearchEvidenceScope::new(
            hit.workspace_id,
            hit.library_id,
            hit.document_id,
            hit.readable_revision_id,
        );
        let Some(accumulator) = accumulator_for_exact_scope(accumulators, scope, || {
            McpDocumentAccumulator::from_metadata(hit)
        }) else {
            continue;
        };
        accumulator.observe_lane(SearchLane::Metadata, saturating_rank(index));
        accumulator.populate_metadata_excerpt(&hit.matched_text, query);
    }
}

/// Assign one dense RRF rank per document from a chunk-level retrieval lane.
///
/// A document may contribute many leading chunks. Ranking the next document
/// by its raw chunk position would penalize it for the first document's
/// fragmentation (for example, chunk ranks 1/2/3 followed by another
/// document would incorrectly become document ranks 1 and 4). Collapse each
/// document to its best chunk score first, order equal scores by document ID,
/// and only then assign contiguous 1-based ranks.
fn dense_document_ranks_by_best_hit(
    hits: impl IntoIterator<Item = (Uuid, f64)>,
) -> HashMap<Uuid, i32> {
    let mut best_score_by_document = HashMap::<Uuid, f64>::new();
    for (document_id, score) in hits {
        best_score_by_document
            .entry(document_id)
            .and_modify(|best_score| {
                if score.total_cmp(best_score).is_gt() {
                    *best_score = score;
                }
            })
            .or_insert(score);
    }

    let mut ranked_documents = best_score_by_document.into_iter().collect::<Vec<_>>();
    ranked_documents.sort_by(|(left_id, left_score), (right_id, right_score)| {
        right_score.total_cmp(left_score).then_with(|| left_id.cmp(right_id))
    });
    ranked_documents
        .into_iter()
        .enumerate()
        .map(|(index, (document_id, _))| (document_id, saturating_rank(index)))
        .collect()
}

trait ChunkSearchHit {
    const LANE: SearchLane;
    const REFERENCE_SOURCE: &'static str;

    fn material(&self) -> ChunkSearchHitMaterial;
    fn excerpt_text<'a>(&'a self, chunk: &'a KnowledgeChunkRow) -> &'a str;
}

#[derive(Clone, Copy)]
struct ChunkSearchHitMaterial {
    chunk_id: Uuid,
    workspace_id: Uuid,
    library_id: Uuid,
    revision_id: Uuid,
    score: f64,
}

impl ChunkSearchHitMaterial {
    const fn new(
        chunk_id: Uuid,
        workspace_id: Uuid,
        library_id: Uuid,
        revision_id: Uuid,
        score: f64,
    ) -> Self {
        Self { chunk_id, workspace_id, library_id, revision_id, score }
    }
}

impl ChunkSearchHit for KnowledgeChunkSearchRow {
    const LANE: SearchLane = SearchLane::LexicalChunk;
    const REFERENCE_SOURCE: &'static str = "lexical_chunk";

    fn material(&self) -> ChunkSearchHitMaterial {
        ChunkSearchHitMaterial::new(
            self.chunk_id,
            self.workspace_id,
            self.library_id,
            self.revision_id,
            self.score,
        )
    }

    fn excerpt_text<'a>(&'a self, _chunk: &'a KnowledgeChunkRow) -> &'a str {
        &self.normalized_text
    }
}

impl ChunkSearchHit for KnowledgeChunkVectorSearchRow {
    const LANE: SearchLane = SearchLane::VectorChunk;
    const REFERENCE_SOURCE: &'static str = "vector_chunk";

    fn material(&self) -> ChunkSearchHitMaterial {
        ChunkSearchHitMaterial::new(
            self.chunk_id,
            self.workspace_id,
            self.library_id,
            self.revision_id,
            self.score,
        )
    }

    fn excerpt_text<'a>(&'a self, chunk: &'a KnowledgeChunkRow) -> &'a str {
        &chunk.normalized_text
    }
}

/// Chunk/document/revision lookup maps shared by every chunk-derived
/// retrieval lane.
struct SearchLaneMaterials<'a> {
    chunk_map: &'a HashMap<Uuid, KnowledgeChunkRow>,
    document_map: &'a HashMap<Uuid, KnowledgeDocumentRow>,
    revision_map: &'a HashMap<Uuid, KnowledgeRevisionRow>,
}

/// Excerpt projection inputs shared by every chunk-derived retrieval lane.
struct SearchExcerptContext<'a> {
    query: &'a str,
    read_window_chars: usize,
}

fn accumulate_chunk_search_hits<H: ChunkSearchHit>(
    accumulators: &mut HashMap<Uuid, McpDocumentAccumulator>,
    prepared_evidence_scopes: &mut HashSet<SearchEvidenceScope>,
    hits: &[H],
    materials: SearchLaneMaterials<'_>,
    excerpt: SearchExcerptContext<'_>,
) {
    let document_ranks = dense_document_ranks_by_best_hit(hits.iter().filter_map(|hit| {
        chunk_search_hit_context(
            hit,
            materials.chunk_map,
            materials.document_map,
            materials.revision_map,
        )
        .and_then(|(_, document, revision)| {
            let scope = SearchEvidenceScope::new(
                document.workspace_id,
                document.library_id,
                document.document_id,
                Some(revision.revision_id),
            );
            accumulator_accepts_scope(accumulators, scope)
                .then_some((document.document_id, hit.material().score))
        })
    }));
    for (index, hit) in hits.iter().enumerate() {
        let Some((chunk, document, revision)) = chunk_search_hit_context(
            hit,
            materials.chunk_map,
            materials.document_map,
            materials.revision_map,
        ) else {
            continue;
        };
        let scope = SearchEvidenceScope::new(
            document.workspace_id,
            document.library_id,
            document.document_id,
            Some(revision.revision_id),
        );
        let Some(document_rank) = document_ranks.get(&document.document_id).copied() else {
            continue;
        };
        let Some(accumulator) = accumulator_for_exact_scope(accumulators, scope, || {
            McpDocumentAccumulator::from_knowledge(document, revision)
        }) else {
            continue;
        };
        accumulator.observe_lane(H::LANE, document_rank);
        if is_source_profile_chunk_row(chunk) {
            continue;
        }
        accumulator.merge_chunk_reference(
            chunk.chunk_id,
            saturating_rank(index),
            hit.material().score,
            Some(H::REFERENCE_SOURCE.to_string()),
        );
        let canonical = revision.normalized_text.as_deref();
        let source = crate::services::query::execution::semantic_verification::admitted_source_from_chunk_row(chunk);
        let origin = exact_excerpt_origin(chunk, canonical, &source.text);
        accumulator.populate_document_excerpt(
            canonical,
            if origin.is_some() { &source.text } else { hit.excerpt_text(chunk) },
            chunk.span_start,
            excerpt.query,
            origin,
            excerpt.read_window_chars,
        );
        prepared_evidence_scopes.insert(scope);
    }
}

// Retrieval normalization may remove markup. Only the exact verifier input
// at the published offsets can supply a whole chunk to the agent.
fn exact_excerpt_origin(
    chunk: &KnowledgeChunkRow,
    canonical: Option<&str>,
    source: &str,
) -> Option<crate::services::mcp::access::types::ExcerptChunkOrigin> {
    let start = usize::try_from(chunk.span_start?).ok()?;
    let end = usize::try_from(chunk.span_end?).ok()?;
    let canonical = canonical?;
    (chunk.chunk_state == "ready"
        && !source.is_empty()
        && end.checked_sub(start)? == source.chars().count()
        && canonical[canonical.char_indices().nth(start)?.0..].starts_with(source))
    .then_some(crate::services::mcp::access::types::ExcerptChunkOrigin {
        chunk_id: chunk.chunk_id,
        revision_id: chunk.revision_id,
    })
}

fn accumulate_lexical_search_hits(
    accumulators: &mut HashMap<Uuid, McpDocumentAccumulator>,
    prepared_evidence_scopes: &mut HashSet<SearchEvidenceScope>,
    hits: &[KnowledgeChunkSearchRow],
    materials: SearchLaneMaterials<'_>,
    excerpt: SearchExcerptContext<'_>,
) {
    accumulate_chunk_search_hits(accumulators, prepared_evidence_scopes, hits, materials, excerpt);
}

fn accumulate_vector_search_hits(
    accumulators: &mut HashMap<Uuid, McpDocumentAccumulator>,
    prepared_evidence_scopes: &mut HashSet<SearchEvidenceScope>,
    hits: &[KnowledgeChunkVectorSearchRow],
    materials: SearchLaneMaterials<'_>,
    excerpt: SearchExcerptContext<'_>,
) {
    accumulate_chunk_search_hits(accumulators, prepared_evidence_scopes, hits, materials, excerpt);
}

fn chunk_search_hit_context<'a, H: ChunkSearchHit>(
    hit: &H,
    chunk_map: &'a HashMap<Uuid, KnowledgeChunkRow>,
    document_map: &'a HashMap<Uuid, KnowledgeDocumentRow>,
    revision_map: &'a HashMap<Uuid, KnowledgeRevisionRow>,
) -> Option<(&'a KnowledgeChunkRow, &'a KnowledgeDocumentRow, &'a KnowledgeRevisionRow)> {
    let material = hit.material();
    let context = search_hit_context(material.chunk_id, chunk_map, document_map, revision_map)?;
    let (chunk, _, _) = context;
    if material.workspace_id != chunk.workspace_id
        || material.library_id != chunk.library_id
        || material.revision_id != chunk.revision_id
    {
        return None;
    }
    Some(context)
}

fn search_hit_context<'a>(
    chunk_id: Uuid,
    chunk_map: &'a HashMap<Uuid, KnowledgeChunkRow>,
    document_map: &'a HashMap<Uuid, KnowledgeDocumentRow>,
    revision_map: &'a HashMap<Uuid, KnowledgeRevisionRow>,
) -> Option<(&'a KnowledgeChunkRow, &'a KnowledgeDocumentRow, &'a KnowledgeRevisionRow)> {
    let chunk = chunk_map.get(&chunk_id)?;
    let document = document_map.get(&chunk.document_id)?;
    let revision = revision_map.get(&chunk.revision_id)?;
    if document.workspace_id != chunk.workspace_id
        || document.library_id != chunk.library_id
        || revision.document_id != chunk.document_id
        || revision.workspace_id != chunk.workspace_id
        || revision.library_id != chunk.library_id
    {
        return None;
    }
    Some((chunk, document, revision))
}

#[derive(sqlx::FromRow)]
struct CurrentSearchScopeRow {
    #[sqlx(flatten)]
    scope: SearchEvidenceScope,
    is_prepared: bool,
    current_chunk_ids: Vec<Uuid>,
    external_key: String,
    #[sqlx(flatten)]
    channels: content_document_head_repository::DocumentChannelStates,
    operational_revision_failed: bool,
}

const CURRENT_SEARCH_SCOPES_SQL: &str = concat!(
    "select d.id as document_id, d.workspace_id, d.library_id,
        current_revision.revision_id as readable_revision_id,
        (structured_revision.revision_id is not null) as is_prepared,
        coalesce(chunks.ids, '{}') as current_chunk_ids, d.external_key, ",
    content_document_head_repository::document_channel_columns!(),
    "coalesce(active.text_state = 'failed' or active.vector_state = 'failed', false)
            as operational_revision_failed
     from content_document d
      left join content_document_head h on h.document_id = d.id
      ",
    content_document_head_repository::selected_document_revision_join!(
        "revision_id, vector_state, graph_state"
    ),
    " left join content_revision as revision
        on revision.id = current_revision.revision_id
       and revision.document_id = d.id
       and revision.workspace_id = d.workspace_id
       and revision.library_id = d.library_id
     join knowledge_document as knowledge_document
       on knowledge_document.document_id = d.id
      and knowledge_document.workspace_id = d.workspace_id
      and knowledge_document.library_id = d.library_id
      and knowledge_document.document_state = 'active'
      and knowledge_document.deleted_at is null
     left join knowledge_revision active
       on current_revision.revision_id is null
      and active.revision_id = knowledge_document.active_revision_id
      and active.document_id = d.id and active.workspace_id = d.workspace_id
       and active.library_id = d.library_id ",
    content_document_head_repository::document_activity_join!(),
    "left join knowledge_structured_revision as structured_revision
       on structured_revision.revision_id = current_revision.revision_id
       and structured_revision.document_id = d.id
       and structured_revision.workspace_id = d.workspace_id
       and structured_revision.library_id = d.library_id
       and structured_revision.preparation_state = 'prepared'
     left join (
         select workspace_id, library_id, document_id, revision_id, array_agg(chunk_id) as ids
         from knowledge_chunk where chunk_id = any($2::uuid[])
         group by workspace_id, library_id, document_id, revision_id
     ) chunks on chunks.revision_id = structured_revision.revision_id
        and chunks.workspace_id = d.workspace_id and chunks.library_id = d.library_id
        and chunks.document_id = d.id
     where d.id = any($1::uuid[])
        and d.document_state = 'active'
         and d.deleted_at is null
         and not (",
    content_document_head_repository::unresolved_head_suppression!(current_revision),
    ") and (current_revision.revision_id is null or revision.id is not null)",
);

async fn load_current_search_scopes<'e>(
    executor: impl sqlx::Executor<'e, Database = sqlx::Postgres>,
    document_ids: impl IntoIterator<Item = Uuid>,
    chunk_ids: &[Uuid],
) -> Result<HashMap<Uuid, CurrentSearchScopeRow>, ApiError> {
    let document_ids =
        document_ids.into_iter().collect::<BTreeSet<_>>().into_iter().collect::<Vec<_>>();
    if document_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let rows = sqlx::query_as::<_, CurrentSearchScopeRow>(CURRENT_SEARCH_SCOPES_SQL)
        .bind(&document_ids)
        .bind(chunk_ids)
        .fetch_all(executor)
        .await
        .map_err(|error| ApiError::internal_with_log(error, "internal"))?;
    Ok(rows.into_iter().map(|row| (row.scope.document_id, row)).collect())
}

/// Keep candidates only for surviving previews inside the proven span.
fn exact_window_matches_hit(window: &McpExactChunkWindow, hit: &McpDocumentHit) -> bool {
    hit.workspace_id == window.workspace_id
        && hit.library_id == window.library_id
        && hit.document_id == window.document_id
        && hit.latest_revision_id == Some(window.revision_id)
        && hit.chunk_references.iter().any(|chunk| chunk.chunk_id == window.chunk_id)
        && hit.excerpt_kind == Some(McpSearchExcerptKind::DocumentContent)
        && hit.excerpt_start_offset.is_some_and(|start| start >= window.start_offset)
        && hit.excerpt_end_offset.is_some_and(|end| end <= window.end_offset)
}

fn retain_current_search_hits(
    hits: &mut Vec<McpDocumentHit>,
    current_scopes: &HashMap<Uuid, CurrentSearchScopeRow>,
    prepared_evidence_scopes: &HashSet<SearchEvidenceScope>,
) {
    hits.retain(|hit| {
        let hit_scope = SearchEvidenceScope::from_hit(hit);
        current_scopes.get(&hit.document_id).is_some_and(|current| {
            current.scope == hit_scope
                && (current.is_prepared || !prepared_evidence_scopes.contains(&hit_scope))
                && (hit.latest_revision_id.is_some()
                    || operational_hit_has_no_content(hit, &current.external_key))
        })
    });
}

fn operational_hit_has_no_content(hit: &McpDocumentHit, external_key: &str) -> bool {
    hit.readability_state != McpReadabilityState::Readable
        && matches!(hit.readiness_kind.as_str(), "empty" | "processing" | "failed")
        && matches!(hit.graph_coverage_kind.as_str(), "empty" | "processing" | "failed")
        && hit.document_title == external_key
        && operational_excerpt_matches_key(hit, external_key)
        && hit.suggested_start_offset.is_none()
        && hit.chunk_references.is_empty()
        && hit.technical_fact_references.is_empty()
        && hit.entity_references.is_empty()
        && hit.relation_references.is_empty()
        && hit.evidence_references.is_empty()
}

fn operational_excerpt_matches_key(hit: &McpDocumentHit, external_key: &str) -> bool {
    match (hit.excerpt_kind, &hit.excerpt, hit.excerpt_start_offset, hit.excerpt_end_offset) {
        (None, None, None, None) => true,
        (Some(McpSearchExcerptKind::Metadata), Some(excerpt), Some(start), Some(end))
            if start <= end =>
        {
            end <= external_key.chars().count()
                && external_key.chars().skip(start).take(end - start).eq(excerpt.chars())
        }
        _ => false,
    }
}

fn search_revalidation_candidate_cap(limit: usize, max_search_limit: usize) -> usize {
    let max_search_limit = max_search_limit.max(1);
    let bounded_limit = limit.clamp(1, max_search_limit);
    let max_candidate_cap =
        max_search_limit.saturating_mul(MCP_SEARCH_REVALIDATION_HEADROOM_MULTIPLIER);
    bounded_limit
        .checked_mul(MCP_SEARCH_REVALIDATION_HEADROOM_MULTIPLIER)
        .unwrap_or(max_candidate_cap)
        .min(max_candidate_cap)
}

fn merge_bounded_search_reservoir<T>(
    reservoir: &mut Vec<T>,
    candidates: impl IntoIterator<Item = T>,
    candidate_cap: usize,
    mut compare: impl FnMut(&T, &T) -> std::cmp::Ordering,
) {
    reservoir.extend(candidates);
    reservoir.sort_by(&mut compare);
    reservoir.truncate(candidate_cap);
}

fn build_search_document_hit(
    mut accumulator: McpDocumentAccumulator,
    current: &CurrentSearchScopeRow,
    include_unreadable: bool,
) -> Option<McpDocumentHit> {
    if !accumulator_matches_scope(&accumulator, current.scope) {
        return None;
    }
    let readiness_summary = document_readiness(
        &current.channels,
        current.scope.readable_revision_id.is_some(),
        current.operational_revision_failed,
    );
    let readability_state = readability_state_from_kind(readiness_summary.readiness_kind);
    if !include_unreadable && readability_state != McpReadabilityState::Readable {
        return None;
    }
    let fused_score = accumulator.fused_score();
    let chunk_references = accumulator.take_chunk_references();
    let status_reason = match readability_state {
        McpReadabilityState::Readable => None,
        McpReadabilityState::Failed => {
            Some("latest readable revision extraction failed".to_string())
        }
        McpReadabilityState::Processing => {
            Some("latest revision is still being extracted".to_string())
        }
        McpReadabilityState::Unavailable => {
            Some("document has no readable revision yet".to_string())
        }
    };
    let excerpt_kind = accumulator.excerpt_kind();
    Some(McpDocumentHit {
        document_id: accumulator.document_id,
        library_id: accumulator.library_id,
        workspace_id: accumulator.workspace_id,
        document_title: accumulator.document_title,
        latest_revision_id: accumulator.readable_revision_id,
        score: fused_score,
        excerpt: accumulator.excerpt,
        excerpt_kind,
        excerpt_start_offset: accumulator.excerpt_start_offset,
        excerpt_end_offset: accumulator.excerpt_end_offset,
        suggested_start_offset: accumulator.suggested_start_offset,
        readability_state,
        readiness_kind: readiness_summary.readiness_kind.as_str().to_string(),
        graph_coverage_kind: readiness_summary.graph_coverage_kind,
        status_reason,
        chunk_references,
        technical_fact_references: Vec::new(),
        entity_references: Vec::new(),
        relation_references: Vec::new(),
        evidence_references: Vec::new(),
    })
}

async fn finalize_search_hits(
    state: &AppState,
    hits: &mut Vec<McpDocumentHit>,
    windows: &mut Vec<(McpExactChunkWindow, String)>,
    prepared_scopes: &HashSet<SearchEvidenceScope>,
    limit: usize,
    include_references: bool,
) -> Result<(), ApiError> {
    if hits.is_empty() {
        windows.clear();
        return Ok(());
    }
    #[cfg(feature = "test-support")]
    if include_references || !windows.is_empty() {
        for hit in hits.iter() {
            state.runtime_graph_projection_cache.pause_selected_graph_read(hit.library_id).await;
        }
    }
    let chunk_ids = if include_references {
        hits.iter().flat_map(|hit| hit.chunk_references.iter().map(|r| r.chunk_id)).collect()
    } else {
        windows.iter().map(|(window, _)| window.chunk_id).collect::<Vec<_>>()
    };
    let mut tx = begin_reference_read(state).await?;
    let current_scopes =
        load_current_search_scopes(&mut *tx, hits.iter().map(|hit| hit.document_id), &chunk_ids)
            .await?;
    retain_current_search_hits(hits, &current_scopes, prepared_scopes);
    hits.sort_by(search_document_hit_order);
    hits.truncate(limit);
    // Keep search ranks, but never expand an excerpt from a discarded chunk,
    // even when the caller omitted references from the wire response.
    for hit in hits.iter_mut() {
        let current = current_scopes.get(&hit.document_id).ok_or(ApiError::Internal)?;
        hit.chunk_references.retain(|chunk| current.current_chunk_ids.contains(&chunk.chunk_id));
    }
    windows.retain(|(window, _)| hits.iter().any(|hit| exact_window_matches_hit(window, hit)));
    if !windows.is_empty() {
        // Only a surviving agent window needs its actual source, never the whole revision.
        let ids = windows.iter().map(|(window, _)| window.chunk_id).collect::<Vec<_>>();
        let chunks = PgDocumentStore::list_prepared_chunks_by_ids(&mut *tx, &ids)
            .await
            .map_err(|error| ApiError::internal_with_log(error, "search window lookup failed"))?;
        windows
            .retain(|(window, text)| chunks.iter().any(|chunk| window.matches_source(chunk, text)));
    }
    for hit in hits {
        let Some(revision_id) = hit.latest_revision_id else {
            continue;
        };
        let current = current_scopes.get(&hit.document_id).ok_or(ApiError::Internal)?;
        let grounding = readable_document_grounding(
            &mut tx,
            RevisionEvidenceScope {
                workspace_id: hit.workspace_id,
                library_id: hit.library_id,
                document_id: hit.document_id,
                revision_id,
            },
            &current.channels,
            Some(std::mem::take(&mut hit.chunk_references)),
            8,
            include_references,
        )
        .await?;
        hit.status_reason = grounding.status_reason;
        hit.readiness_kind = grounding.readiness.readiness_kind.as_str().to_string();
        hit.graph_coverage_kind = grounding.readiness.graph_coverage_kind;
        hit.chunk_references = grounding.references.chunk_references;
        hit.technical_fact_references = grounding.references.technical_fact_references;
        hit.entity_references = grounding.references.entity_references;
        hit.relation_references = grounding.references.relation_references;
        hit.evidence_references = grounding.references.evidence_references;
    }
    tx.commit().await.map_err(|error| ApiError::internal_with_log(error, "internal"))
}

pub(crate) async fn search_documents(
    auth: &AuthContext,
    state: &AppState,
    request: McpSearchDocumentsRequest,
    ui: Option<&UiToolInvocation>,
) -> Result<McpSearchDocumentsResponse, ApiError> {
    auth.require_any_scope(POLICY_MCP_MEMORY_READ)?;
    let settings = &state.mcp_memory;
    let include_references = request.include_references.unwrap_or(false);
    let include_unreadable = request.include_unreadable.unwrap_or(false);
    let query = request.query.trim();
    if query.is_empty() {
        return Err(ApiError::BadRequest("query must not be empty".into()));
    }

    let limit =
        request.limit.unwrap_or(settings.default_search_limit).clamp(1, settings.max_search_limit);
    let revalidation_candidate_cap =
        search_revalidation_candidate_cap(limit, settings.max_search_limit);
    let requested_library_refs = request.requested_library_refs();
    let libraries =
        resolve_search_libraries(auth, state, requested_library_refs.as_deref()).await?;
    if let Some(call) = ui
        && !matches!(libraries.as_slice(), [item] if call.matches_library(item.library.workspace_id, item.library.id))
    {
        return Err(ApiError::invalid_mcp_tool_call(
            "search must stay in the conversation library",
        ));
    }
    let library_refs =
        libraries.iter().map(|item| item.descriptor.catalog_ref.clone()).collect::<Vec<_>>();
    let mut hits = Vec::new();
    let mut exact_chunk_windows = Vec::new();
    let mut degradations = Vec::new();
    let mut all_prepared_evidence_scopes = HashSet::new();
    for library in libraries {
        let lexical_limit = limit.saturating_mul(3).max(6);
        let SearchLibraryMaterial {
            metadata_hits,
            structured_block_hits,
            lexical_chunk_hits,
            vector_chunk_hits,
            vector_degradation,
            chunk_map,
            document_map,
            revision_map,
        } = load_search_library_material(state, &library, query, lexical_limit, ui).await?;
        if let Some(reason) = vector_degradation {
            degradations.push(McpSearchDegradation {
                library: library.descriptor.catalog_ref.clone(),
                reason,
            });
        }
        let mut prepared_evidence_scopes = HashSet::new();
        let mut document_accumulators = HashMap::<Uuid, McpDocumentAccumulator>::new();

        // Metadata reflects the content-plane readable head. Freeze that
        // exact identity first, then admit knowledge/body lanes only when
        // their complete scope and revision agree with it.
        accumulate_metadata_search_hits(&mut document_accumulators, &metadata_hits, query);
        accumulate_structured_block_search_hits(
            &mut document_accumulators,
            &mut prepared_evidence_scopes,
            &structured_block_hits,
            &revision_map,
            query,
            settings.default_read_window_chars,
        );
        accumulate_lexical_search_hits(
            &mut document_accumulators,
            &mut prepared_evidence_scopes,
            &lexical_chunk_hits,
            SearchLaneMaterials {
                chunk_map: &chunk_map,
                document_map: &document_map,
                revision_map: &revision_map,
            },
            SearchExcerptContext { query, read_window_chars: settings.default_read_window_chars },
        );
        accumulate_vector_search_hits(
            &mut document_accumulators,
            &mut prepared_evidence_scopes,
            &vector_chunk_hits,
            SearchLaneMaterials {
                chunk_map: &chunk_map,
                document_map: &document_map,
                revision_map: &revision_map,
            },
            SearchExcerptContext { query, read_window_chars: settings.default_read_window_chars },
        );

        let mut library_hits = Vec::new();
        let mut library_windows = Vec::new();
        let selected_scopes = load_current_search_scopes(
            &state.persistence.postgres,
            document_accumulators.keys().copied(),
            &[],
        )
        .await?;
        for accumulator in document_accumulators.into_values() {
            let Some(current) = selected_scopes.get(&accumulator.document_id) else {
                continue;
            };
            let window = accumulator.excerpt_chunk_window;
            if let Some(hit) = build_search_document_hit(accumulator, current, include_unreadable) {
                if ui.is_some()
                    && let Some(window) = window
                {
                    library_windows.push(window);
                }
                library_hits.push(hit);
            }
        }
        // Do not let a stale high-ranked hit consume this library's bound.
        // A second global validation below closes advances that happen while
        // later libraries are being searched.
        let current_scopes = load_current_search_scopes(
            &state.persistence.postgres,
            library_hits.iter().map(|hit| hit.document_id),
            &[],
        )
        .await?;
        retain_current_search_hits(&mut library_hits, &current_scopes, &prepared_evidence_scopes);
        library_hits.sort_by(search_document_hit_order);
        library_hits.truncate(revalidation_candidate_cap);
        exact_chunk_windows.extend(
            library_windows.into_iter().filter_map(|window| {
                if !library_hits.iter().any(|hit| exact_window_matches_hit(&window, hit)) {
                    return None;
                }
                let chunk = chunk_map.get(&window.chunk_id)?;
                let source = crate::services::query::execution::semantic_verification::admitted_source_from_chunk_row(chunk);
                Some((window, source.text))
            }),
        );
        all_prepared_evidence_scopes.extend(
            library_hits
                .iter()
                .map(SearchEvidenceScope::from_hit)
                .filter(|scope| prepared_evidence_scopes.contains(scope)),
        );
        merge_bounded_search_reservoir(
            &mut hits,
            library_hits,
            revalidation_candidate_cap,
            search_document_hit_order,
        );
        let retained_scopes =
            hits.iter().map(SearchEvidenceScope::from_hit).collect::<HashSet<_>>();
        all_prepared_evidence_scopes.retain(|scope| retained_scopes.contains(scope));
    }
    finalize_search_hits(
        state,
        &mut hits,
        &mut exact_chunk_windows,
        &all_prepared_evidence_scopes,
        limit,
        include_references,
    )
    .await?;
    ensure_search_outcome_has_evidence(!hits.is_empty(), !degradations.is_empty())?;

    Ok(McpSearchDocumentsResponse {
        query: query.to_string(),
        limit,
        libraries: library_refs,
        hits,
        degradations,
        exact_chunk_windows,
    })
}

#[cfg(test)]
mod degradation_tests {
    use super::*;

    #[test]
    fn degraded_search_requires_revalidated_evidence() {
        assert!(ensure_search_outcome_has_evidence(true, true).is_ok());
        assert!(ensure_search_outcome_has_evidence(false, true).is_err());
        assert!(ensure_search_outcome_has_evidence(false, false).is_ok());
    }

    #[test]
    fn vector_store_degradation_does_not_hide_unknown_integrity_failures() {
        assert!(is_operational_vector_store_failure(&anyhow::Error::new(
            sqlx::Error::PoolTimedOut
        )));
        assert!(!is_operational_vector_store_failure(&anyhow::anyhow!(
            "projection identity mismatch"
        )));
    }
}

const fn search_readability_rank(state: &McpReadabilityState) -> u8 {
    match state {
        McpReadabilityState::Readable => 0,
        McpReadabilityState::Processing => 1,
        McpReadabilityState::Failed => 2,
        McpReadabilityState::Unavailable => 3,
    }
}

pub(super) fn search_document_hit_order(
    left: &McpDocumentHit,
    right: &McpDocumentHit,
) -> std::cmp::Ordering {
    search_readability_rank(&left.readability_state)
        .cmp(&search_readability_rank(&right.readability_state))
        .then_with(|| right.score.total_cmp(&left.score))
        .then_with(|| {
            dotted_version_key(&right.document_title).cmp(&dotted_version_key(&left.document_title))
        })
        .then_with(|| left.document_id.cmp(&right.document_id))
}

async fn search_chunks_with_query_variants(
    state: &AppState,
    library_id: Uuid,
    query: &str,
    limit: usize,
) -> Result<Vec<crate::infra::knowledge_rows::KnowledgeChunkSearchRow>, ApiError> {
    let variants = chunk_search_query_variants(query);
    let mut rows_by_chunk = std::collections::HashMap::<
        Uuid,
        crate::infra::knowledge_rows::KnowledgeChunkSearchRow,
    >::new();

    for (variant_index, variant) in variants.iter().enumerate() {
        let mut rows = state
            .search_store
            .search_chunks(ChunkLexicalQuery {
                library_id,
                query: variant,
                query_origin: LexicalQueryOrigin::DerivedProbe,
                limit,
                temporal_start: None,
                temporal_end: None,
                text_search_config: None,
            })
            .await
            .map_err(|error| ApiError::internal_with_log(error, "internal"))?;
        if variant_index > 0 {
            for row in &mut rows {
                row.score *= 0.82;
            }
        }
        for row in rows {
            match rows_by_chunk.get_mut(&row.chunk_id) {
                Some(existing) if row.score > existing.score => {
                    *existing = row;
                }
                Some(_) => {}
                None => {
                    rows_by_chunk.insert(row.chunk_id, row);
                }
            }
        }
        if rows_by_chunk.len() >= limit && variant_index == 0 {
            break;
        }
    }

    let mut rows = rows_by_chunk.into_values().collect::<Vec<_>>();
    rows.sort_by(|left, right| {
        right.score.total_cmp(&left.score).then_with(|| left.chunk_id.cmp(&right.chunk_id))
    });
    rows.truncate(limit);
    Ok(rows)
}

pub(super) fn chunk_search_query_variants(query: &str) -> Vec<String> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    vec![trimmed.to_string()]
}

#[cfg(test)]
mod tests {
    use super::{
        CurrentSearchScopeRow, MCP_SEARCH_REVALIDATION_HEADROOM_MULTIPLIER, SearchEvidenceScope,
        SearchExcerptContext, SearchLaneMaterials, accumulate_lexical_search_hits,
        accumulate_metadata_search_hits, accumulator_accepts_scope,
        dense_document_ranks_by_best_hit, exact_window_matches_hit, merge_bounded_search_reservoir,
        retain_current_search_hits, search_revalidation_candidate_cap,
    };
    use crate::infra::{
        knowledge_rows::{
            KnowledgeChunkRow, KnowledgeChunkSearchRow, KnowledgeDocumentRow, KnowledgeRevisionRow,
        },
        repositories::content_metadata_search_repository::ContentDocumentMetadataSearchRow,
    };
    use crate::mcp_types::{
        McpChunkReference, McpDocumentHit, McpExactChunkWindow, McpReadabilityState,
        McpSearchExcerptKind,
    };
    use ironrag_contracts::Timestamp;
    use std::collections::{HashMap, HashSet};
    use uuid::Uuid;

    fn operational_hit() -> McpDocumentHit {
        McpDocumentHit {
            document_id: Uuid::from_u128(3),
            workspace_id: Uuid::from_u128(1),
            library_id: Uuid::from_u128(2),
            document_title: "beacon".to_string(),
            latest_revision_id: None,
            score: 1.0,
            excerpt: Some("beacon".to_string()),
            excerpt_kind: Some(McpSearchExcerptKind::Metadata),
            excerpt_start_offset: Some(0),
            excerpt_end_offset: Some(6),
            suggested_start_offset: None,
            readability_state: McpReadabilityState::Unavailable,
            readiness_kind: "empty".to_string(),
            graph_coverage_kind: "empty".to_string(),
            status_reason: Some("document has no readable revision yet".to_string()),
            chunk_references: Vec::new(),
            technical_fact_references: Vec::new(),
            entity_references: Vec::new(),
            relation_references: Vec::new(),
            evidence_references: Vec::new(),
        }
    }

    fn current_operational_scope(hit: &McpDocumentHit) -> HashMap<Uuid, CurrentSearchScopeRow> {
        HashMap::from([(
            hit.document_id,
            CurrentSearchScopeRow {
                scope: SearchEvidenceScope::from_hit(hit),
                is_prepared: false,
                current_chunk_ids: Vec::new(),
                external_key: hit.document_title.clone(),
                channels: Default::default(),
                operational_revision_failed: false,
            },
        )])
    }

    #[test]
    fn exact_window_requires_the_matched_chunk_even_if_the_revision_is_unchanged() {
        let mut hit = operational_hit();
        let window = McpExactChunkWindow {
            workspace_id: hit.workspace_id,
            library_id: hit.library_id,
            document_id: hit.document_id,
            revision_id: Uuid::from_u128(4),
            chunk_id: Uuid::from_u128(5),
            start_offset: 0,
            end_offset: 6,
        };
        hit.latest_revision_id = Some(window.revision_id);
        hit.readability_state = McpReadabilityState::Readable;
        hit.excerpt_kind = Some(McpSearchExcerptKind::DocumentContent);
        hit.chunk_references.push(McpChunkReference {
            chunk_id: window.chunk_id,
            rank: 1,
            score: 1.0,
            inclusion_reason: None,
        });
        assert!(exact_window_matches_hit(&window, &hit));
        hit.chunk_references[0].chunk_id = Uuid::from_u128(6);
        assert!(!exact_window_matches_hit(&window, &hit));
    }

    #[test]
    fn operational_metadata_is_retained_only_while_scope_and_null_publication_agree() {
        let hit = operational_hit();
        let mut scopes = current_operational_scope(&hit);
        let mut hits = vec![hit.clone()];
        retain_current_search_hits(&mut hits, &scopes, &HashSet::new());
        assert_eq!(hits.len(), 1);
        if let Some(row) = scopes.get_mut(&hit.document_id) {
            row.scope.readable_revision_id = Some(Uuid::from_u128(4));
        }
        retain_current_search_hits(&mut hits, &scopes, &HashSet::new());
        assert!(hits.is_empty(), "None-to-Some publication must withdraw stale metadata");
        let mut scopes = current_operational_scope(&hit);
        if let Some(row) = scopes.get_mut(&hit.document_id) {
            row.scope.library_id = Uuid::from_u128(99);
        }
        let mut hits = vec![hit.clone()];
        retain_current_search_hits(&mut hits, &scopes, &HashSet::new());
        assert!(hits.is_empty(), "scope reassignment must withdraw metadata");
        let mut hits = vec![hit];
        retain_current_search_hits(&mut hits, &HashMap::new(), &HashSet::new());
        assert!(hits.is_empty(), "operational deletion must withdraw metadata");
    }

    #[test]
    fn null_publication_rejects_content_readability_references_and_non_key_excerpt() {
        let hit = operational_hit();
        let scopes = current_operational_scope(&hit);
        let mut readable = hit.clone();
        readable.readability_state = McpReadabilityState::Readable;
        let mut body = hit.clone();
        body.excerpt = Some("hidden candidate body".to_string());
        let mut references = hit.clone();
        references.chunk_references.push(McpChunkReference {
            chunk_id: Uuid::from_u128(4),
            rank: 1,
            score: 1.0,
            inclusion_reason: None,
        });
        let mut hits = vec![readable, body, references];
        retain_current_search_hits(&mut hits, &scopes, &HashSet::new());
        assert!(hits.is_empty());
        let mut failed = hit;
        failed.readability_state = McpReadabilityState::Failed;
        failed.readiness_kind = "failed".to_string();
        let mut hits = vec![failed];
        retain_current_search_hits(&mut hits, &scopes, &HashSet::new());
        assert_eq!(hits.len(), 1, "failure metadata remains an operational member");
    }

    #[test]
    fn operational_metadata_never_accepts_a_published_body_scope() {
        let hit = ContentDocumentMetadataSearchRow {
            document_id: Uuid::from_u128(3),
            workspace_id: Uuid::from_u128(1),
            library_id: Uuid::from_u128(2),
            external_key: "beacon".to_string(),
            readable_revision_id: None,
            revision_title: None,
            metadata_score: 1.0,
            matched_text: "beacon".to_string(),
        };
        let mut accumulators = HashMap::new();
        accumulate_metadata_search_hits(&mut accumulators, &[hit], "beacon");
        assert!(!accumulator_accepts_scope(
            &accumulators,
            SearchEvidenceScope::new(
                Uuid::from_u128(1),
                Uuid::from_u128(2),
                Uuid::from_u128(3),
                Some(Uuid::from_u128(4)),
            )
        ));
        assert!(accumulators[&Uuid::from_u128(3)].chunk_references.is_empty());
    }

    #[test]
    fn chunk_lane_assigns_dense_document_ranks_from_each_documents_best_hit() {
        let document_a = Uuid::from_u128(1);
        let document_b = Uuid::from_u128(2);

        let ranks = dense_document_ranks_by_best_hit([
            (document_a, 0.99),
            (document_a, 0.98),
            (document_a, 0.97),
            (document_b, 0.96),
        ]);

        assert_eq!(ranks.get(&document_a), Some(&1));
        assert_eq!(ranks.get(&document_b), Some(&2));
    }

    #[test]
    fn equal_best_chunk_scores_use_document_id_as_stable_tie_break() {
        let lower_document_id = Uuid::from_u128(10);
        let higher_document_id = Uuid::from_u128(20);

        let ranks =
            dense_document_ranks_by_best_hit([(higher_document_id, 0.8), (lower_document_id, 0.8)]);

        assert_eq!(ranks.get(&lower_document_id), Some(&1));
        assert_eq!(ranks.get(&higher_document_id), Some(&2));
    }

    #[test]
    fn metadata_revision_rejects_stale_chunks_and_accepts_exact_current_markdown() {
        let workspace_id = Uuid::from_u128(1);
        let library_id = Uuid::from_u128(2);
        let document_id = Uuid::from_u128(3);
        let stale_revision_id = Uuid::from_u128(4);
        let metadata_revision_id = Uuid::from_u128(5);
        let stale_chunk_id = Uuid::from_u128(6);
        let query = "stable-metadata-anchor";
        let metadata_hit = ContentDocumentMetadataSearchRow {
            document_id,
            workspace_id,
            library_id,
            external_key: query.to_string(),
            readable_revision_id: Some(metadata_revision_id),
            revision_title: Some(query.to_string()),
            metadata_score: 1_400.0,
            matched_text: query.to_string(),
        };
        let mut accumulators = HashMap::new();
        accumulate_metadata_search_hits(&mut accumulators, &[metadata_hit], query);
        let metadata_score = accumulators[&document_id].fused_score();
        let metadata_excerpt = accumulators[&document_id].excerpt.clone();

        let now = Timestamp::now();
        let stale_document = KnowledgeDocumentRow {
            document_id,
            workspace_id,
            library_id,
            external_key: query.to_string(),
            file_name: None,
            title: Some("retired title".to_string()),
            source_uri: None,
            document_hint: None,
            document_state: "active".to_string(),
            active_revision_id: Some(stale_revision_id),
            readable_revision_id: Some(stale_revision_id),
            latest_revision_no: Some(1),
            parent_document_id: None,
            document_role: crate::domains::content::DOCUMENT_ROLE_PRIMARY.to_string(),
            created_at: now,
            updated_at: now,
            deleted_at: None,
        };
        let stale_revision = KnowledgeRevisionRow {
            revision_id: stale_revision_id,
            workspace_id,
            library_id,
            document_id,
            revision_number: 1,
            revision_state: "active".to_string(),
            revision_kind: "upload".to_string(),
            storage_ref: None,
            source_uri: None,
            document_hint: None,
            mime_type: "text/plain".to_string(),
            checksum: "stale-checksum".to_string(),
            title: Some("retired title".to_string()),
            byte_size: 64,
            normalized_text: Some(format!("{query} retired-body-only-marker")),
            text_checksum: Some("stale-text-checksum".to_string()),
            image_checksum: None,
            text_state: "text_readable".to_string(),
            vector_state: "ready".to_string(),
            graph_state: "accepted".to_string(),
            text_readable_at: Some(now),
            vector_ready_at: Some(now),
            graph_ready_at: None,
            superseded_by_revision_id: None,
            created_at: now,
        };
        let body = format!("# {query}\n\nRésumé");
        let stale_chunk = KnowledgeChunkRow {
            chunk_id: stale_chunk_id,
            workspace_id,
            library_id,
            document_id,
            revision_id: stale_revision_id,
            chunk_index: 0,
            chunk_kind: Some("paragraph".to_string()),
            content_text: body.clone(),
            normalized_text: format!("{query}\n\nRésumé"),
            span_start: Some(0),
            span_end: Some(i32::try_from(body.chars().count()).unwrap()),
            token_count: Some(2),
            support_block_ids: Vec::new(),
            section_path: Vec::new(),
            heading_trail: Vec::new(),
            literal_digest: None,
            chunk_state: "ready".to_string(),
            text_generation: Some(1),
            vector_generation: Some(1),
            quality_score: Some(1.0),
            window_text: None,
            occurred_at: None,
            occurred_until: None,
        };
        let stale_hit = KnowledgeChunkSearchRow {
            chunk_id: stale_chunk_id,
            workspace_id,
            library_id,
            revision_id: stale_revision_id,
            content_text: stale_chunk.content_text.clone(),
            normalized_text: stale_chunk.normalized_text.clone(),
            section_path: Vec::new(),
            heading_trail: Vec::new(),
            score: 100.0,
            exact_identifier_rarity: 0.0,
            exact_identifier_terms: Vec::new(),
            rare_exact_identifier_terms: Vec::new(),
            quality_score: Some(1.0),
        };
        let mut prepared_evidence_scopes = HashSet::new();
        let chunk_map = HashMap::from([(stale_chunk_id, stale_chunk)]);
        let document_map = HashMap::from([(document_id, stale_document)]);
        let mut revision_map = HashMap::from([(stale_revision_id, stale_revision)]);
        accumulate_lexical_search_hits(
            &mut accumulators,
            &mut prepared_evidence_scopes,
            std::slice::from_ref(&stale_hit),
            SearchLaneMaterials {
                chunk_map: &chunk_map,
                document_map: &document_map,
                revision_map: &revision_map,
            },
            SearchExcerptContext { query, read_window_chars: 512 },
        );

        let accumulator = &accumulators[&document_id];
        assert_eq!(accumulator.readable_revision_id, Some(metadata_revision_id));
        assert_eq!(accumulator.fused_score(), metadata_score);
        assert_eq!(accumulator.excerpt, metadata_excerpt);
        assert!(accumulator.chunk_references.is_empty());
        assert!(prepared_evidence_scopes.is_empty());

        accumulators.clear();
        let chunk = &chunk_map[&stale_chunk_id];
        let source = crate::services::query::execution::semantic_verification::admitted_source_from_chunk_row(chunk);
        assert_eq!(source.text, body);
        assert!(super::exact_excerpt_origin(chunk, Some("different text"), &body).is_none());
        revision_map.get_mut(&stale_revision_id).unwrap().normalized_text =
            Some(format!("{body}\n"));
        accumulate_lexical_search_hits(
            &mut accumulators,
            &mut prepared_evidence_scopes,
            &[stale_hit],
            SearchLaneMaterials {
                chunk_map: &chunk_map,
                document_map: &document_map,
                revision_map: &revision_map,
            },
            SearchExcerptContext { query, read_window_chars: 512 },
        );
        let window = accumulators[&document_id].excerpt_chunk_window.unwrap();
        assert!(window.matches_source(chunk, &body));
    }

    #[test]
    fn final_revalidation_headroom_is_clamped_by_the_configured_search_limit() {
        assert_eq!(search_revalidation_candidate_cap(2, 25), 6);
        assert_eq!(search_revalidation_candidate_cap(usize::MAX, 25), 75);
        assert_eq!(
            search_revalidation_candidate_cap(2, 25),
            2 * MCP_SEARCH_REVALIDATION_HEADROOM_MULTIPLIER,
        );
    }

    #[test]
    fn repeated_library_merges_never_grow_the_global_candidate_reservoir() {
        let candidate_cap = search_revalidation_candidate_cap(2, 25);
        let mut reservoir = Vec::new();
        for library in 0..10_000 {
            merge_bounded_search_reservoir(
                &mut reservoir,
                (0..100).map(|rank| library * 100 + rank),
                candidate_cap,
                Ord::cmp,
            );
            assert!(reservoir.len() <= candidate_cap);
        }
        assert_eq!(reservoir, (0..candidate_cap).collect::<Vec<_>>());
    }
}
