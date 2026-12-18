use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap};

use anyhow::Context;
use uuid::Uuid;

use crate::{
    app::state::AppState,
    domains::query_ir::{
        EventWindow, QueryAct, QueryIR, QueryScope, QueryTargetKind, SourceSliceDirection,
    },
    infra::knowledge_rows::{KnowledgeChunkRow, KnowledgeDocumentRow},
    shared::extraction::table_summary::is_table_summary_text,
};

use super::{
    RuntimeChunkScoreKind, RuntimeMatchedChunk, current_document_revision_id, map_chunk_hit,
    merge_chunks, question_asks_table_aggregation,
};

pub(crate) fn requested_initial_table_row_count(ir: Option<&QueryIR>) -> Option<usize> {
    let ir = ir?;
    let slice = ir.source_slice.as_ref()?;
    if slice.direction != SourceSliceDirection::Head {
        return None;
    }
    let targets_table_rows = ir.targets(QueryTargetKind::TableRow);
    targets_table_rows.then(|| usize::from(slice.count.unwrap_or(12)).clamp(1, 32))
}

pub(super) const TABLE_SUMMARY_LIMIT: usize = 32;

#[derive(Clone, Copy, Default)]
pub(super) struct TableSelection {
    pub(super) initial_rows: usize,
    pub(super) aggregate_rows: usize,
}

pub(super) struct TableChunks<T = RuntimeMatchedChunk> {
    pub(super) initial_rows: Vec<T>,
    pub(super) summaries: Vec<T>,
    pub(super) rows: Vec<T>,
}

impl<T> Default for TableChunks<T> {
    fn default() -> Self {
        Self { initial_rows: Vec::new(), summaries: Vec::new(), rows: Vec::new() }
    }
}

pub(super) async fn load_table_chunks_for_documents(
    state: &AppState,
    document_index: &HashMap<Uuid, KnowledgeDocumentRow>,
    targeted_document_ids: &BTreeSet<Uuid>,
    selection: TableSelection,
    keywords: &[String],
    window: Option<EventWindow>,
) -> anyhow::Result<TableChunks> {
    let mut chunks = TableChunks::default();
    if targeted_document_ids.is_empty()
        || (selection.initial_rows == 0 && selection.aggregate_rows == 0)
    {
        return Ok(chunks);
    }

    let normalized_keywords = if selection.aggregate_rows == 0 {
        Vec::new()
    } else {
        keywords.iter().map(|word| word.trim().to_lowercase()).collect()
    };
    let mapped = |(score, row)| map_chunk_hit(row, score, document_index, keywords);
    for document_id in targeted_document_ids {
        let Some(document) = document_index.get(document_id) else {
            continue;
        };
        let Some(revision_id) = current_document_revision_id(document) else {
            continue;
        };
        let rows =
            state.document_store.list_chunks_by_revision(revision_id).await.with_context(|| {
                format!("failed to load table evidence for document {document_id}")
            })?;
        let selected = select_table_chunks(rows, &normalized_keywords, selection, window);
        chunks.initial_rows.extend(selected.initial_rows.into_iter().filter_map(mapped));
        chunks.summaries.extend(selected.summaries.into_iter().filter_map(mapped));
        chunks.rows.extend(selected.rows.into_iter().filter_map(mapped));
    }

    Ok(chunks)
}

const TABLE_ROW_SCORE_BASE: f32 = 0.5;

fn select_table_chunks(
    rows: Vec<KnowledgeChunkRow>,
    normalized_keywords: &[String],
    selection: TableSelection,
    window: Option<EventWindow>,
) -> TableChunks<(f32, KnowledgeChunkRow)> {
    let mut selected = TableChunks::default();
    let mut ranked_rows = Vec::new();
    for chunk in rows {
        if selection.aggregate_rows > 0
            && window.is_none()
            && selected.summaries.len() < TABLE_SUMMARY_LIMIT
            && chunk.chunk_kind.as_deref() == Some("metadata_block")
            && is_table_summary_text(&chunk.normalized_text)
        {
            let score = 0.01 - selected.summaries.len() as f32 * 0.0001;
            selected.summaries.push((score, chunk));
            continue;
        }
        if chunk.chunk_kind.as_deref() != Some("table_row")
            || !row_matches_temporal_window(&chunk, window)
        {
            continue;
        }
        // The store orders by (chunk_index, chunk_id). A head slice never uses keyword rank.
        if selected.initial_rows.len() < selection.initial_rows {
            let score = TABLE_ROW_SCORE_BASE - selected.initial_rows.len() as f32 * 0.0001;
            if selection.aggregate_rows == 0 {
                selected.initial_rows.push((score, chunk));
                if selected.initial_rows.len() == selection.initial_rows {
                    break;
                }
                continue;
            }
            selected.initial_rows.push((score, chunk.clone()));
        }
        let ordinal = ranked_rows.len();
        let match_count = table_row_keyword_match_count(&chunk, normalized_keywords) as f32;
        let score = TABLE_ROW_SCORE_BASE + match_count * TABLE_ROW_KEYWORD_SCORE_BOOST
            - ordinal as f32 * 0.0001;
        ranked_rows.push((score, match_count, ordinal, chunk));
    }
    type RankedRow = (f32, f32, usize, KnowledgeChunkRow);
    let compare = |left: &RankedRow, right: &RankedRow| {
        right
            .0
            .partial_cmp(&left.0)
            .unwrap_or(Ordering::Equal)
            .then_with(|| right.1.partial_cmp(&left.1).unwrap_or(Ordering::Equal))
            .then_with(|| left.2.cmp(&right.2))
    };
    if ranked_rows.len() > selection.aggregate_rows {
        ranked_rows.select_nth_unstable_by(selection.aggregate_rows, compare);
        ranked_rows.truncate(selection.aggregate_rows);
    }
    ranked_rows.sort_unstable_by(compare);
    selected.rows = ranked_rows.into_iter().map(|(score, _, _, row)| (score, row)).collect();
    selected
}

fn row_matches_temporal_window(row: &KnowledgeChunkRow, window: Option<EventWindow>) -> bool {
    window.is_none_or(|(start, end)| {
        super::chunk_support::row_matches_temporal_bounds(row, start, end)
    })
}

const TABLE_ROW_KEYWORD_SCORE_BOOST: f32 = 0.08;
const TABLE_SECTION_SIBLING_FORWARD: i32 = 64;
const TABLE_SECTION_SIBLING_BACKWARD: i32 = 3;
const TABLE_SECTION_SIBLING_SCORE_BOOST: f32 = 2.0;

fn table_row_keyword_match_count(
    chunk: &KnowledgeChunkRow,
    normalized_keywords: &[String],
) -> usize {
    if normalized_keywords.is_empty() {
        return 0;
    }
    let haystack = format!("{} {}", chunk.normalized_text, chunk.content_text).to_lowercase();
    normalized_keywords
        .iter()
        .filter(|keyword| !keyword.is_empty())
        .map(|keyword| haystack.matches(keyword.as_str()).count())
        .sum()
}

pub(crate) fn query_ir_requests_table_section_siblings(ir: &QueryIR) -> bool {
    if ir.source_slice.is_some()
        || !matches!(ir.scope, QueryScope::SingleDocument)
        || !matches!(ir.act, QueryAct::Describe | QueryAct::Enumerate | QueryAct::RetrieveValue)
        || question_asks_table_aggregation("", Some(ir))
    {
        return false;
    }
    ir.targets(QueryTargetKind::TableRow) && ir.targets(QueryTargetKind::TableSummary)
}

pub(crate) async fn load_table_section_sibling_chunks(
    state: &AppState,
    document_index: &HashMap<Uuid, KnowledgeDocumentRow>,
    anchor_chunks: &[RuntimeMatchedChunk],
    limit_per_section: usize,
    keywords: &[String],
    window: Option<EventWindow>,
) -> anyhow::Result<Vec<RuntimeMatchedChunk>> {
    if anchor_chunks.is_empty() || limit_per_section == 0 {
        return Ok(Vec::new());
    }

    let anchor_chunk_ids = anchor_chunks.iter().map(|chunk| chunk.chunk_id).collect::<Vec<_>>();
    let anchor_scores = anchor_chunks
        .iter()
        .enumerate()
        .map(|(rank, chunk)| (chunk.chunk_id, (chunk.score.unwrap_or_default(), rank)))
        .collect::<HashMap<_, _>>();
    let anchor_rows = state
        .document_store
        .list_chunks_by_ids(&anchor_chunk_ids)
        .await
        .context("failed to hydrate table section anchor chunks")?;
    let windows = table_section_sibling_windows(&anchor_rows);
    if windows.is_empty() {
        return Ok(Vec::new());
    }

    let sibling_rows = state
        .document_store
        .list_chunks_by_revisions_windows(&windows)
        .await
        .context("failed to load table section sibling chunks")?;
    let selected_rows =
        select_table_section_sibling_rows(&sibling_rows, &anchor_rows, limit_per_section, window);
    let section_scores = table_section_anchor_scores(&anchor_rows, &anchor_scores);
    let mut chunks = Vec::new();
    for (rank, row) in selected_rows.into_iter().enumerate() {
        let section_key = table_section_key(&row);
        let base_score =
            section_scores.get(&section_key).map(|(score, _)| *score).unwrap_or_default();
        let score = base_score + TABLE_SECTION_SIBLING_SCORE_BOOST - rank as f32 * 0.01;
        if let Some(mut chunk) = map_chunk_hit(row, score, document_index, keywords) {
            chunk.score_kind = RuntimeChunkScoreKind::SourceContext;
            chunks.push(chunk);
        }
    }
    Ok(chunks)
}

fn table_section_sibling_windows(rows: &[KnowledgeChunkRow]) -> Vec<(Uuid, i32, i32)> {
    rows.iter()
        .filter(|row| is_table_section_anchor_row(row))
        .filter(|row| !row.section_path.is_empty())
        .map(|row| {
            (
                row.revision_id,
                row.chunk_index.saturating_sub(TABLE_SECTION_SIBLING_BACKWARD).max(0),
                row.chunk_index.saturating_add(TABLE_SECTION_SIBLING_FORWARD),
            )
        })
        .collect()
}

/// Aggregate anchor score per table-section key: score plus occurrence count.
type TableSectionAnchorScore = (f32, usize);

fn table_section_anchor_scores(
    rows: &[KnowledgeChunkRow],
    anchor_scores: &HashMap<Uuid, TableSectionAnchorScore>,
) -> HashMap<(Uuid, Vec<String>), TableSectionAnchorScore> {
    let mut scores = HashMap::<(Uuid, Vec<String>), TableSectionAnchorScore>::new();
    for row in rows
        .iter()
        .filter(|row| is_table_section_anchor_row(row))
        .filter(|row| !row.section_path.is_empty())
    {
        let Some((score, rank)) = anchor_scores.get(&row.chunk_id).copied() else {
            continue;
        };
        let key = table_section_key(row);
        scores
            .entry(key)
            .and_modify(|existing| {
                if score > existing.0 || (score == existing.0 && rank < existing.1) {
                    *existing = (score, rank);
                }
            })
            .or_insert((score, rank));
    }
    scores
}

fn select_table_section_sibling_rows(
    rows: &[KnowledgeChunkRow],
    anchors: &[KnowledgeChunkRow],
    limit_per_section: usize,
    window: Option<EventWindow>,
) -> Vec<KnowledgeChunkRow> {
    if rows.is_empty() || anchors.is_empty() || limit_per_section == 0 {
        return Vec::new();
    }
    let anchor_sections = anchors
        .iter()
        .filter(|row| is_table_section_anchor_row(row))
        .filter(|row| !row.section_path.is_empty())
        .map(table_section_key)
        .collect::<BTreeSet<_>>();
    if anchor_sections.is_empty() {
        return Vec::new();
    }

    let mut selected_by_section = HashMap::<(Uuid, Vec<String>), Vec<&KnowledgeChunkRow>>::new();
    let mut eligible_rows = rows
        .iter()
        .filter(|row| table_section_sibling_row_is_visible(row))
        .filter(|row| row_matches_temporal_window(row, window))
        .filter(|row| anchor_sections.contains(&table_section_key(row)))
        .collect::<Vec<_>>();
    eligible_rows.sort_by(|left, right| {
        table_section_key(left)
            .cmp(&table_section_key(right))
            .then_with(|| left.chunk_index.cmp(&right.chunk_index))
            .then_with(|| left.chunk_id.cmp(&right.chunk_id))
    });
    for row in eligible_rows {
        let section_rows = selected_by_section.entry(table_section_key(row)).or_default();
        if section_rows.len() < limit_per_section {
            section_rows.push(row);
        }
    }

    let mut selected = selected_by_section.into_values().flatten().cloned().collect::<Vec<_>>();
    selected.sort_by(|left, right| {
        left.revision_id
            .cmp(&right.revision_id)
            .then_with(|| left.chunk_index.cmp(&right.chunk_index))
            .then_with(|| left.chunk_id.cmp(&right.chunk_id))
    });
    selected
}

fn table_section_key(row: &KnowledgeChunkRow) -> (Uuid, Vec<String>) {
    (row.revision_id, row.section_path.clone())
}

fn is_table_section_anchor_row(row: &KnowledgeChunkRow) -> bool {
    // The caller has already required typed table-inventory QueryIR. At this
    // layer chunk kind is the only structural discriminator; heading wording
    // must never become another language-specific intent classifier.
    matches!(row.chunk_kind.as_deref(), Some("heading" | "table_row"))
}

fn table_section_sibling_row_is_visible(row: &KnowledgeChunkRow) -> bool {
    matches!(row.chunk_kind.as_deref(), Some("heading" | "table_row"))
        && (!row.content_text.trim().is_empty()
            || row.window_text.as_deref().is_some_and(|text| !text.trim().is_empty()))
}

pub(crate) fn is_table_analytics_chunk(chunk: &RuntimeMatchedChunk) -> bool {
    let text = chunk.source_text.trim();
    is_table_summary_text(text) || super::table_row_answer::parse_table_row_chunk(chunk).is_some()
}

pub(crate) fn merge_table_aggregation_chunks(
    existing_chunks: Vec<RuntimeMatchedChunk>,
    direct_summary_chunks: Vec<RuntimeMatchedChunk>,
    direct_row_chunks: Vec<RuntimeMatchedChunk>,
    top_k: usize,
) -> Vec<RuntimeMatchedChunk> {
    if direct_summary_chunks.is_empty() && direct_row_chunks.is_empty() {
        return existing_chunks;
    }

    let direct_chunks = merge_chunks(direct_summary_chunks, direct_row_chunks, top_k);
    let mut merged = merge_chunks(direct_chunks, existing_chunks, top_k);
    if merged.iter().any(is_table_analytics_chunk) {
        merged.retain(is_table_analytics_chunk);
    }
    merged
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domains::query_ir::QueryLanguage;
    use crate::infra::knowledge_rows::KnowledgeChunkRow;
    use chrono::{DateTime, Utc};

    fn table_row(
        chunk_id: Uuid,
        chunk_index: usize,
        normalized_text: &str,
        content_text: &str,
        kind: &str,
    ) -> KnowledgeChunkRow {
        KnowledgeChunkRow {
            chunk_id,
            workspace_id: Uuid::now_v7(),
            library_id: Uuid::now_v7(),
            document_id: Uuid::now_v7(),
            revision_id: Uuid::now_v7(),
            chunk_index: chunk_index as i32,
            chunk_kind: Some(kind.to_string()),
            content_text: content_text.to_string(),
            normalized_text: normalized_text.to_string(),
            span_start: None,
            span_end: None,
            token_count: None,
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
        }
    }

    fn section_row(
        document_id: Uuid,
        revision_id: Uuid,
        chunk_index: usize,
        kind: &str,
        text: &str,
        section_path: &[&str],
    ) -> KnowledgeChunkRow {
        let mut row = table_row(Uuid::now_v7(), chunk_index, text, text, kind);
        row.document_id = document_id;
        row.revision_id = revision_id;
        row.section_path = section_path.iter().map(|part| (*part).to_string()).collect();
        row
    }

    fn table_section_ir() -> QueryIR {
        QueryIR {
            act: QueryAct::Enumerate,
            scope: QueryScope::SingleDocument,
            language: QueryLanguage::Auto,
            target_types: vec![
                crate::domains::query_ir::QueryTargetKind::TableRow,
                crate::domains::query_ir::QueryTargetKind::TableSummary,
            ],
            target_entities: Vec::new(),
            literal_constraints: Vec::new(),
            temporal_constraints: Vec::new(),
            comparison: None,
            document_focus: None,
            conversation_refs: Vec::new(),
            needs_clarification: None,
            source_slice: None,
            evidence_need: Default::default(),
            retrieval_query: None,
            confidence: 0.9,
        }
    }

    #[test]
    fn table_section_siblings_keep_heading_and_same_section_rows() {
        let document_id = Uuid::now_v7();
        let revision_id = Uuid::now_v7();
        let rows = vec![
            section_row(
                document_id,
                revision_id,
                0,
                "heading",
                "## records",
                &["schema", "records"],
            ),
            section_row(
                document_id,
                revision_id,
                1,
                "table_row",
                "| field_one | text |",
                &["schema", "records"],
            ),
            section_row(
                document_id,
                revision_id,
                2,
                "table_row",
                "| field_two | text |",
                &["schema", "records"],
            ),
            section_row(document_id, revision_id, 3, "paragraph", "notes", &["schema", "records"]),
            section_row(document_id, revision_id, 4, "heading", "## events", &["schema", "events"]),
            section_row(
                document_id,
                revision_id,
                5,
                "table_row",
                "| event_id | text |",
                &["schema", "events"],
            ),
        ];
        let anchors = vec![rows[2].clone()];

        let selected = select_table_section_sibling_rows(&rows, &anchors, 8, None);

        assert_eq!(selected.iter().map(|row| row.chunk_index).collect::<Vec<_>>(), vec![0, 1, 2]);

        let mut dated_rows = rows;
        let start = utc("2026-03-01T00:00:00Z");
        let end = utc("2026-04-01T00:00:00Z");
        dated_rows[1].occurred_at = Some(end);
        dated_rows[2].occurred_at = Some(start);
        let dated = select_table_section_sibling_rows(
            &dated_rows,
            &dated_rows[2..3],
            1,
            Some((start, end)),
        );
        assert_eq!(dated.iter().map(|row| row.chunk_index).collect::<Vec<_>>(), [2]);
    }

    #[test]
    fn typed_table_section_accepts_arbitrary_heading_text_as_anchor() {
        let row = table_row(Uuid::now_v7(), 0, "dataset_17", "## dataset_17", "heading");

        assert!(is_table_section_anchor_row(&row));
    }

    #[test]
    fn table_section_siblings_require_typed_table_inventory_ir() {
        let mut ir = table_section_ir();
        assert!(query_ir_requests_table_section_siblings(&ir));

        ir.target_types = vec![crate::domains::query_ir::QueryTargetKind::TableRow];
        assert!(!query_ir_requests_table_section_siblings(&ir));

        ir = table_section_ir();
        ir.scope = QueryScope::MultiDocument;
        assert!(!query_ir_requests_table_section_siblings(&ir));
    }

    #[test]
    fn table_row_keyword_match_count_prefers_matching_rows_for_exact_value_queries() {
        let keywords = vec!["route_map".to_string(), "threshold".to_string()];
        let matching_row = table_row(
            Uuid::now_v7(),
            20,
            "system route_map inventory route_map = enabled",
            "unused",
            "table_row",
        );
        let distant_matching_row = table_row(
            Uuid::now_v7(),
            0,
            "other unrelated table_row",
            "route_map threshold 42",
            "table_row",
        );
        let non_matching_row = table_row(
            Uuid::now_v7(),
            2,
            "other unrelated table_row",
            "no technical tokens",
            "table_row",
        );

        let matching = table_row_keyword_match_count(&matching_row, &keywords);
        let distant_matching = table_row_keyword_match_count(&distant_matching_row, &keywords);
        let non_matching = table_row_keyword_match_count(&non_matching_row, &keywords);

        assert_eq!(matching, 2);
        assert_eq!(distant_matching, 2);
        assert_eq!(non_matching, 0);
    }

    #[test]
    fn table_row_keyword_match_count_is_case_insensitive() {
        let keywords = vec!["route_map".to_string()];
        let row = table_row(Uuid::now_v7(), 0, "Route_Map Inventory", "", "table_row");

        assert_eq!(table_row_keyword_match_count(&row, &keywords), 1);
    }

    #[test]
    fn table_row_selection_preserves_document_order_for_head_slice() {
        let start = utc("2026-03-01T00:00:00Z");
        let end = utc("2026-04-01T00:00:00Z");
        let revision = Uuid::now_v7();
        let row = |index, text, at| {
            let mut row = table_row(Uuid::now_v7(), index, text, text, "table_row");
            row.revision_id = revision;
            row.occurred_at = Some(at);
            row
        };
        let selected = |selection| {
            let rows = vec![
                row(0, "keyword outside", end),
                row(1, "first eligible", start),
                row(2, "second eligible", start),
                row(3, "Keyword match", start),
                table_row(Uuid::now_v7(), 4, "Table Summary", "", "metadata_block"),
            ];
            select_table_chunks(rows, &["keyword".into()], selection, Some((start, end)))
        };
        let indices = |rows: &[(f32, KnowledgeChunkRow)]| {
            rows.iter().map(|(_, row)| row.chunk_index).collect::<Vec<_>>()
        };
        let head = selected(TableSelection { initial_rows: 2, aggregate_rows: 0 });
        assert_eq!(indices(&head.initial_rows), [1, 2]);
        assert!(head.rows.is_empty() && head.summaries.is_empty());
        let combined = selected(TableSelection { initial_rows: 2, aggregate_rows: 2 });
        assert_eq!(indices(&combined.initial_rows), [1, 2]);
        assert_eq!(indices(&combined.rows), [3, 1]);
        assert!(combined.summaries.is_empty());
    }

    #[test]
    fn table_summary_and_row_quotas_are_independent_with_a_short_head() {
        let mut chunks = vec![
            table_row(Uuid::now_v7(), 0, "Table Summary", "", "paragraph"),
            table_row(Uuid::now_v7(), 1, "other metadata", "", "metadata_block"),
            table_row(Uuid::now_v7(), 2, "first", "", "table_row"),
        ];
        chunks.extend(
            (3..3 + TABLE_SUMMARY_LIMIT + 1)
                .map(|i| table_row(Uuid::now_v7(), i, "Table Summary", "", "metadata_block")),
        );
        let last = table_row(Uuid::now_v7(), chunks.len(), "exact", "", "table_row");
        let last_id = last.chunk_id;
        chunks.push(last);
        let selected = select_table_chunks(
            chunks,
            &["exact".into()],
            TableSelection { initial_rows: 3, aggregate_rows: 1 },
            None,
        );
        assert_eq!(selected.summaries.len(), TABLE_SUMMARY_LIMIT);
        assert_eq!(selected.summaries[0].1.chunk_index, 3);
        assert_eq!(selected.initial_rows.len(), 2);
        assert_eq!(selected.initial_rows[0].1.chunk_index, 2);
        assert_eq!(selected.initial_rows[1].1.chunk_id, last_id);
        assert_eq!(selected.rows.len(), 1);
        assert_eq!(selected.rows[0].1.chunk_id, last_id);
    }

    fn utc(value: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(value).expect("valid timestamp").with_timezone(&Utc)
    }

    #[test]
    fn table_row_selection_filters_event_time_before_limit() {
        let start = utc("2026-03-01T00:00:00Z");
        let end = utc("2026-04-01T00:00:00Z");
        let unknown_time =
            table_row(Uuid::now_v7(), 0, "unknown time row", "unknown time row", "table_row");
        let mut out_of_window =
            table_row(Uuid::now_v7(), 1, "evt evt later row", "evt evt later row", "table_row");
        out_of_window.occurred_at = Some(utc("2026-05-01T00:00:00Z"));
        let mut right_boundary = table_row(
            Uuid::now_v7(),
            2,
            "evt evt right boundary row",
            "evt evt right boundary row",
            "table_row",
        );
        right_boundary.occurred_at = Some(end);
        let mut in_window =
            table_row(Uuid::now_v7(), 3, "in window row", "in window row", "table_row");
        in_window.occurred_at = Some(utc("2026-03-15T12:00:00Z"));
        let mut overlapping_window =
            table_row(Uuid::now_v7(), 4, "overlap row", "overlap row", "table_row");
        overlapping_window.occurred_at = Some(utc("2026-02-20T12:00:00Z"));
        overlapping_window.occurred_until = Some(utc("2026-03-05T12:00:00Z"));
        let expected = vec![in_window.chunk_id, overlapping_window.chunk_id];

        let selected = select_table_chunks(
            vec![unknown_time, out_of_window, right_boundary, in_window, overlapping_window],
            &["evt".to_string()],
            TableSelection { aggregate_rows: 2, ..Default::default() },
            Some((start, end)),
        );

        assert_eq!(
            selected.rows.into_iter().map(|(_, row)| row.chunk_id).collect::<Vec<_>>(),
            expected
        );
    }

    #[test]
    fn table_row_selection_skips_event_time_filter_without_full_window() {
        let mut later = table_row(Uuid::now_v7(), 0, "later row", "later row", "table_row");
        later.occurred_at = Some(utc("2026-05-01T00:00:00Z"));
        let unknown_time = table_row(Uuid::now_v7(), 1, "unknown row", "unknown row", "table_row");
        let expected = vec![later.chunk_id, unknown_time.chunk_id];

        let selected = select_table_chunks(
            vec![later, unknown_time],
            &[],
            TableSelection { aggregate_rows: 8, ..Default::default() },
            None,
        );
        assert_eq!(
            selected.rows.into_iter().map(|(_, row)| row.chunk_id).collect::<Vec<_>>(),
            expected
        );
    }
}
