use std::collections::HashMap;

use uuid::Uuid;

use crate::{
    domains::content::{ContentRevision, ContentSourceAccess},
    infra::{
        knowledge_rows::KnowledgeChunkRow, repositories::catalog_repository::CatalogLibraryRow,
    },
    mcp_types::{
        McpChunkReference, McpEntityReference, McpEvidenceReference, McpExactChunkWindow,
        McpLibraryDescriptor, McpReadabilityState, McpRelationReference, McpSearchExcerptKind,
        McpTechnicalFactReference,
    },
    services::{
        mcp::{
            access::fusion::{LaneRankFusion, SearchLane},
            search_excerpt::{PreviewRank, preview_hit},
        },
        query::vector_dimensions::EmbeddingProfileInventoryVersion,
    },
};

#[derive(Debug, Clone)]
pub(crate) struct VisibleLibraryContext {
    pub(crate) library: CatalogLibraryRow,
    pub(crate) descriptor: McpLibraryDescriptor,
}

#[derive(Debug, Clone)]
pub(crate) struct ResolvedDocumentState {
    pub(crate) snapshot:
        crate::infra::repositories::content_document_head_repository::ContentDocumentReadSnapshot,
    pub(crate) document_id: Uuid,
    pub(crate) document_title: String,
    pub(crate) library: CatalogLibraryRow,
    pub(crate) latest_revision_id: Option<Uuid>,
    pub(crate) readability_state: McpReadabilityState,
    pub(crate) readiness_kind: String,
    pub(crate) graph_coverage_kind: String,
    pub(crate) status_reason: Option<String>,
    pub(crate) mime_type: Option<String>,
    pub(crate) source_uri: Option<String>,
    pub(crate) document_hint: Option<String>,
    pub(crate) source_access: Option<ContentSourceAccess>,
    pub(crate) image_source: Option<ContentRevision>,
    pub(crate) content: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct McpSearchEmbeddingContext {
    pub(crate) model_catalog_id: Uuid,
    pub(crate) embedding_profile_key: String,
    pub(crate) inventory_version: EmbeddingProfileInventoryVersion,
    pub(crate) dimensions: u64,
    pub(crate) query_vector: Vec<f32>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct McpRevisionGroundingReferences {
    pub(crate) chunk_references: Vec<McpChunkReference>,
    pub(crate) technical_fact_references: Vec<McpTechnicalFactReference>,
    pub(crate) entity_references: Vec<McpEntityReference>,
    pub(crate) relation_references: Vec<McpRelationReference>,
    pub(crate) evidence_references: Vec<McpEvidenceReference>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct RankedSearchReference {
    pub(crate) rank: i32,
    pub(crate) score: f64,
    pub(crate) inclusion_reason: Option<String>,
}

/// The selected lexical/vector chunk that produced an excerpt window. Known
/// only at retrieval time, before the hit is projected to wire JSON.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ExcerptChunkOrigin {
    pub(crate) chunk_id: Uuid,
    pub(crate) revision_id: Uuid,
}

impl McpExactChunkWindow {
    /// A chunk ID encodes neither its source span nor the text admitted to the model.
    pub(crate) fn matches_source(&self, chunk: &KnowledgeChunkRow, text: &str) -> bool {
        use crate::services::query::execution::{
            is_source_profile_chunk_row, semantic_verification::admitted_source_from_chunk_row,
        };
        chunk.chunk_id == self.chunk_id
            && chunk.workspace_id == self.workspace_id
            && chunk.library_id == self.library_id
            && chunk.document_id == self.document_id
            && chunk.revision_id == self.revision_id
            && chunk.chunk_state == "ready"
            && !is_source_profile_chunk_row(chunk)
            && chunk.span_start.and_then(|n| usize::try_from(n).ok()) == Some(self.start_offset)
            && chunk.span_end.and_then(|n| usize::try_from(n).ok()) == Some(self.end_offset)
            && self.end_offset.checked_sub(self.start_offset) == Some(text.chars().count())
            && admitted_source_from_chunk_row(chunk).text == text
    }
}

#[derive(Debug, Clone)]
pub(crate) struct McpDocumentAccumulator {
    pub(crate) document_id: Uuid,
    pub(crate) library_id: Uuid,
    pub(crate) workspace_id: Uuid,
    pub(crate) readable_revision_id: Option<Uuid>,
    pub(crate) document_title: String,
    /// Per-lane RRF rank accumulator. The exposed document score is its
    /// [`LaneRankFusion::fused_score`], replacing the previous raw-`max`
    /// combine that compared incommensurate per-lane score scales.
    pub(crate) fusion: LaneRankFusion,
    pub(crate) excerpt: Option<String>,
    selection: Option<(McpSearchExcerptKind, PreviewRank)>,
    pub(crate) excerpt_start_offset: Option<usize>,
    pub(crate) excerpt_end_offset: Option<usize>,
    /// An exact excerpt starts here; a line-only hint backs up near the tail.
    pub(crate) suggested_start_offset: Option<usize>,
    pub(crate) content_char_count: Option<usize>,
    pub(crate) chunk_references: HashMap<Uuid, RankedSearchReference>,
    /// Candidate only. A preview covering part of this span is still a document slice.
    pub(crate) excerpt_chunk_window: Option<McpExactChunkWindow>,
}

impl McpDocumentAccumulator {
    pub(crate) fn from_metadata(
        row: &crate::infra::repositories::content_metadata_search_repository::ContentDocumentMetadataSearchRow,
    ) -> Self {
        let document_title = row
            .revision_title
            .clone()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| row.external_key.clone());
        Self {
            document_id: row.document_id,
            library_id: row.library_id,
            workspace_id: row.workspace_id,
            readable_revision_id: row.readable_revision_id,
            document_title,
            fusion: LaneRankFusion::default(),
            excerpt: None,
            selection: None,
            excerpt_start_offset: None,
            excerpt_end_offset: None,
            suggested_start_offset: row.readable_revision_id.map(|_| 0),
            content_char_count: None,
            chunk_references: HashMap::new(),
            excerpt_chunk_window: None,
        }
    }

    pub(crate) fn from_knowledge(
        document: &crate::infra::knowledge_rows::KnowledgeDocumentRow,
        revision: &crate::infra::knowledge_rows::KnowledgeRevisionRow,
    ) -> Self {
        let document_title = revision
            .title
            .clone()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| document.external_key.clone());
        Self {
            document_id: document.document_id,
            library_id: document.library_id,
            workspace_id: document.workspace_id,
            readable_revision_id: Some(revision.revision_id),
            document_title,
            fusion: LaneRankFusion::default(),
            excerpt: None,
            selection: None,
            excerpt_start_offset: None,
            excerpt_end_offset: None,
            suggested_start_offset: None,
            content_char_count: revision
                .normalized_text
                .as_ref()
                .map(|value| value.chars().count()),
            chunk_references: HashMap::new(),
            excerpt_chunk_window: None,
        }
    }

    pub(crate) fn from_structured_block(
        row: &crate::infra::repositories::content_structured_block_search_repository::ContentStructuredBlockSearchRow,
    ) -> Self {
        let document_title = row
            .document_title
            .clone()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| row.external_key.clone());
        Self {
            document_id: row.document_id,
            library_id: row.library_id,
            workspace_id: row.workspace_id,
            readable_revision_id: Some(row.readable_revision_id),
            document_title,
            fusion: LaneRankFusion::default(),
            excerpt: None,
            selection: None,
            excerpt_start_offset: None,
            excerpt_end_offset: None,
            suggested_start_offset: None,
            content_char_count: None,
            chunk_references: HashMap::new(),
            excerpt_chunk_window: None,
        }
    }

    pub(crate) fn excerpt_kind(&self) -> Option<McpSearchExcerptKind> {
        self.excerpt.as_ref()?;
        Some(self.selection?.0)
    }

    /// Record that this document appeared in `lane` at the given 1-based
    /// `rank`, keeping the best (lowest) rank per lane. The document's
    /// exposed score is then the RRF fusion over its observed lanes
    /// ([`Self::fused_score`]), so cross-lane ordering no longer depends on
    /// raw, incommensurate per-lane score magnitudes.
    pub(crate) fn observe_lane(&mut self, lane: SearchLane, rank: i32) {
        self.fusion.observe(lane, rank);
    }

    /// Reciprocal-rank-fusion score across the lanes this document hit.
    pub(crate) fn fused_score(&self) -> f64 {
        self.fusion.fused_score()
    }

    pub(crate) fn merge_chunk_reference(
        &mut self,
        chunk_id: Uuid,
        rank: i32,
        score: f64,
        inclusion_reason: Option<String>,
    ) {
        let entry = self.chunk_references.entry(chunk_id).or_insert_with(|| {
            RankedSearchReference { rank, score, inclusion_reason: inclusion_reason.clone() }
        });
        entry.rank = entry.rank.min(rank);
        if score > entry.score {
            entry.score = score;
        }
        if entry.inclusion_reason.is_none() {
            entry.inclusion_reason = inclusion_reason;
        }
    }

    pub(crate) fn populate_metadata_excerpt(&mut self, text: &str, query: &str) {
        let kind = McpSearchExcerptKind::Metadata;
        if let Some(hit) = preview_hit(text, query)
            && Some((kind, hit.rank(true))) > self.selection
        {
            self.selection = Some((kind, hit.rank(true)));
            self.excerpt = Some(hit.excerpt);
            self.excerpt_start_offset = Some(byte_offset_to_char_offset(text, hit.start));
            self.excerpt_end_offset = Some(byte_offset_to_char_offset(text, hit.end));
        }
    }

    /// Only a verbatim excerpt can be shown. A unique matching line may
    /// still guide a read when the surrounding layout has changed.
    pub(crate) fn populate_document_excerpt(
        &mut self,
        canonical: Option<&str>,
        text: &str,
        source_start: Option<i32>,
        query: &str,
        chunk: Option<ExcerptChunkOrigin>,
        read_window_chars: usize,
    ) {
        let kind = McpSearchExcerptKind::DocumentContent;
        let Some(canonical) = canonical else { return };
        let Some(hit) = preview_hit(text, query) else { return };
        let rank = Some((kind, hit.rank(true)));
        let tied_chunk =
            chunk.is_some() && self.excerpt_chunk_window.is_none() && rank == self.selection;
        if !tied_chunk && rank <= self.selection {
            return;
        }
        let candidate_start = source_start
            .and_then(|offset| usize::try_from(offset).ok())
            .and_then(|offset| offset.checked_add(byte_offset_to_char_offset(text, hit.start)));
        let Some(start) = locate_document_excerpt(canonical, &hit.excerpt, candidate_start) else {
            let line_rank = Some((kind, hit.rank(false)));
            let window_chars =
                read_window_chars.clamp(1, crate::mcp_types::AGENT_READ_WINDOW_CHARS as usize);
            if line_rank > self.selection
                && let Some(span) = hit.match_span
                && let Some(start) = locate_document_line(canonical, text, span, window_chars)
            {
                self.selection = line_rank;
                self.suggested_start_offset =
                    Some(window_safe_start_offset(start, self.content_char_count, window_chars));
                self.excerpt = None;
                self.excerpt_start_offset = None;
                self.excerpt_end_offset = None;
                self.excerpt_chunk_window = None;
            }
            return;
        };
        let end = start + hit.excerpt.chars().count();
        // Prove the whole candidate against the revision, not just the short preview.
        let window = chunk.and_then(|origin| {
            let chunk_start = usize::try_from(source_start?).ok()?;
            let chunk_end = chunk_start.checked_add(text.chars().count())?;
            (!origin.chunk_id.is_nil()
                && self.readable_revision_id == Some(origin.revision_id)
                && candidate_start == Some(start)
                && end <= chunk_end
                && !text.is_empty()
                && locate_document_excerpt(canonical, text, None) == Some(chunk_start))
            .then_some(McpExactChunkWindow {
                workspace_id: self.workspace_id,
                library_id: self.library_id,
                document_id: self.document_id,
                revision_id: origin.revision_id,
                chunk_id: origin.chunk_id,
                start_offset: chunk_start,
                end_offset: chunk_end,
            })
        });
        if tied_chunk && window.is_none() {
            return;
        }
        self.selection = rank;
        self.suggested_start_offset = Some(start);
        self.excerpt_chunk_window = window;
        self.excerpt_end_offset = Some(end);
        self.excerpt_start_offset = Some(start);
        self.excerpt = Some(hit.excerpt);
    }

    pub(crate) fn merge_structured_block_match(
        &mut self,
        row: &crate::infra::repositories::content_structured_block_search_repository::ContentStructuredBlockSearchRow,
        canonical: Option<&str>,
        query: &str,
        read_window_chars: usize,
    ) {
        self.populate_document_excerpt(
            canonical,
            &row.source_text,
            row.span_start,
            query,
            None,
            read_window_chars,
        );
    }

    pub(crate) fn take_chunk_references(&mut self) -> Vec<McpChunkReference> {
        let mut rows = self.chunk_references.drain().collect::<Vec<_>>();
        rows.sort_by(|(left_id, left), (right_id, right)| {
            left.rank
                .cmp(&right.rank)
                .then_with(|| right.score.total_cmp(&left.score))
                .then_with(|| left_id.cmp(right_id))
        });
        rows.into_iter()
            .map(|(chunk_id, reference)| McpChunkReference {
                chunk_id,
                rank: reference.rank,
                score: reference.score,
                inclusion_reason: reference.inclusion_reason,
            })
            .collect()
    }
}

fn locate_document_excerpt(
    canonical: &str,
    excerpt: &str,
    candidate_start: Option<usize>,
) -> Option<usize> {
    if let Some(start) = candidate_start
        && let Some((byte, _)) = canonical.char_indices().nth(start)
        && canonical[byte..].starts_with(excerpt)
    {
        return Some(start);
    }
    let byte = unique_excerpt_byte(canonical, excerpt)?;
    Some(canonical[..byte].chars().count())
}

fn unique_excerpt_byte(canonical: &str, excerpt: &str) -> Option<usize> {
    let byte = canonical.find(excerpt)?;
    // Count overlapping occurrences too.
    let next = canonical[byte..].chars().next()?.len_utf8();
    (!canonical[byte + next..].contains(excerpt)).then_some(byte)
}

fn locate_document_line(
    canonical: &str,
    text: &str,
    match_span: (usize, usize),
    window_chars: usize,
) -> Option<usize> {
    let (match_start, match_end) = match_span;
    let matched = text.get(match_start..match_end)?;
    if matched.trim().is_empty() || matched.contains('\n') {
        return None;
    }
    let line_start = text[..match_start].rfind('\n').map_or(0, |index| index + 1);
    let line = text[line_start..].lines().next()?.trim();
    let byte = unique_excerpt_byte(canonical, line)?;
    let canonical_line_start = canonical[..byte].rfind('\n').map_or(0, |index| index + 1);
    if canonical[canonical_line_start..].lines().next()?.trim() != line {
        return None;
    }
    // Keep indentation unless starting at the line boundary would hide the match.
    let hit_end = byte + text[line_start..match_end].trim().len();
    let start = if canonical.get(canonical_line_start..hit_end)?.chars().count() > window_chars {
        byte + text[line_start..match_start].trim_start().len()
    } else {
        canonical_line_start
    };
    Some(canonical[..start].chars().count())
}

fn byte_offset_to_char_offset(text: &str, byte_offset: usize) -> usize {
    let mut boundary = byte_offset.min(text.len());
    while boundary > 0 && !text.is_char_boundary(boundary) {
        boundary -= 1;
    }
    text[..boundary].chars().count()
}

fn window_safe_start_offset(
    requested_start: usize,
    total_content_chars: Option<usize>,
    window_chars: usize,
) -> usize {
    let Some(total_content_chars) = total_content_chars else {
        return requested_start;
    };
    let latest_useful_start = total_content_chars.saturating_sub(window_chars);
    requested_start.min(latest_useful_start)
}

#[cfg(test)]
mod tests {
    use super::{
        McpDocumentAccumulator, McpSearchExcerptKind, byte_offset_to_char_offset,
        window_safe_start_offset,
    };
    use crate::infra::repositories::{
        content_metadata_search_repository::ContentDocumentMetadataSearchRow,
        content_structured_block_search_repository::ContentStructuredBlockSearchRow,
    };
    use uuid::Uuid;

    fn structured_row(
        source_text: &str,
        span_start: Option<i32>,
    ) -> ContentStructuredBlockSearchRow {
        ContentStructuredBlockSearchRow {
            document_id: Uuid::from_u128(1),
            workspace_id: Uuid::from_u128(2),
            library_id: Uuid::from_u128(3),
            external_key: "synthetic-document".to_string(),
            readable_revision_id: Uuid::from_u128(4),
            document_title: None,
            source_text: source_text.to_string(),
            span_start,
            text_score: 0.5,
        }
    }

    #[test]
    fn window_safe_start_keeps_middle_chunk_anchor() {
        assert_eq!(window_safe_start_offset(200, Some(1_000), 300), 200);
    }

    #[test]
    fn window_safe_start_backs_up_for_tail_chunk_anchor() {
        assert_eq!(window_safe_start_offset(900, Some(1_000), 300), 700);
    }

    #[test]
    fn window_safe_start_returns_zero_when_document_fits_window() {
        assert_eq!(window_safe_start_offset(900, Some(1_000), 2_000), 0);
    }

    #[test]
    fn window_safe_start_tolerates_unknown_or_empty_content_length() {
        assert_eq!(window_safe_start_offset(900, None, 300), 900);
        assert_eq!(window_safe_start_offset(900, Some(0), 300), 0);
    }

    #[test]
    fn structured_block_excerpt_identifies_its_occurrence_in_the_revision() {
        let row = structured_row("context search-anchor suffix", Some(240));
        let mut accumulator = McpDocumentAccumulator::from_structured_block(&row);
        let canonical = format!("{}{}", "я".repeat(240), row.source_text);

        accumulator.merge_structured_block_match(&row, Some(&canonical), "search-anchor", 120);

        assert_eq!(accumulator.excerpt.as_deref(), Some(row.source_text.as_str()));
        assert_eq!(accumulator.excerpt_start_offset, Some(240));
        assert_eq!(accumulator.excerpt_end_offset, Some(canonical.chars().count()));
        assert_eq!(accumulator.suggested_start_offset, Some(240));
    }

    #[test]
    fn populated_chunk_excerpt_corrects_a_drifted_span_without_losing_source_glyphs() {
        let normalized_text = format!("{}Résumé suffix", "α".repeat(100));
        let canonical = format!("Title\n{normalized_text}");
        let row = structured_row("", None);
        let mut accumulator = McpDocumentAccumulator::from_structured_block(&row);

        accumulator.populate_document_excerpt(
            Some(&canonical),
            &normalized_text,
            Some(0),
            "resume",
            None,
            120,
        );

        assert_eq!(accumulator.suggested_start_offset, Some(66));
        assert!(accumulator.excerpt.as_deref().is_some_and(|value| value.contains("Résumé")));
        assert_eq!(accumulator.excerpt_start_offset, Some(66));
    }

    #[test]
    fn drifted_structured_block_anchor_uses_a_real_canonical_line() {
        let canonical = "head\n\n  unique-hit-line {\n    value = 1\n  }\n";
        let row = structured_row("unique-hit-line {\n\nvalue = 1\n\n}", Some(0));
        let mut accumulator = McpDocumentAccumulator::from_structured_block(&row);

        accumulator.merge_structured_block_match(&row, Some(canonical), "unique-hit-line", 120);

        assert_eq!(accumulator.suggested_start_offset, Some(6));
        assert!(accumulator.excerpt.is_none());
    }

    #[test]
    fn drifted_chunk_excerpt_anchor_uses_only_the_matched_canonical_line() {
        let canonical = "head\n\n  unique-hit-line {\n    value = 1\n  }\n";
        let normalized = "unique-hit-line {\n\nvalue = 1\n\n}";
        let row = structured_row("", None);
        let mut accumulator = McpDocumentAccumulator::from_structured_block(&row);

        accumulator.populate_document_excerpt(
            Some(canonical),
            normalized,
            Some(0),
            "unique-hit-line",
            None,
            120,
        );

        assert_eq!(accumulator.suggested_start_offset, Some(6));
        assert!(accumulator.excerpt.is_none());
        assert!(accumulator.excerpt_chunk_window.is_none());
    }

    #[test]
    fn line_hint_keeps_a_match_inside_the_agents_first_read() {
        let window = crate::mcp_types::AGENT_READ_WINDOW_CHARS as usize;
        let row = structured_row("unique marker\n\nnext", Some(0));
        for suffix in [String::new(), "я".repeat(window)] {
            let canonical = format!("{}\n  unique marker\n    next\n{suffix}", "ф".repeat(window));
            let total = canonical.chars().count();
            let mut accumulator = McpDocumentAccumulator::from_structured_block(&row);
            accumulator.content_char_count = Some(total);
            accumulator.merge_structured_block_match(
                &row,
                Some(&canonical),
                "unique marker",
                48_000,
            );
            let start = accumulator.suggested_start_offset.unwrap();
            let read = canonical.chars().skip(start).take(window).collect::<String>();
            assert!(read.contains("unique marker"));
            assert_eq!(read.chars().count(), window);
            assert!(accumulator.excerpt.is_none());
            assert!(accumulator.excerpt_chunk_window.is_none());
        }
    }

    #[test]
    fn line_hint_reaches_a_repeated_preview_deep_in_a_unique_line() {
        let window = crate::mcp_types::AGENT_READ_WINDOW_CHARS as usize;
        let repeated = format!("{}Résumé{}", "a".repeat(90), "b".repeat(180));
        let line = format!("{} {repeated} end", "ф".repeat(window));
        let canonical = format!("  {line}\nother {repeated}\n");
        let row = structured_row(&line, Some(0));
        for total in [None, Some(canonical.chars().count())] {
            let mut accumulator = McpDocumentAccumulator::from_structured_block(&row);
            accumulator.content_char_count = total;
            accumulator.merge_structured_block_match(&row, Some(&canonical), "resume", 48_000);
            let start = accumulator.suggested_start_offset.unwrap();
            let read = canonical.chars().skip(start).take(window).collect::<String>();
            assert!(read.contains("Résumé"));
            assert!(start <= canonical[..canonical.find("Résumé").unwrap()].chars().count());
            assert!(accumulator.excerpt.is_none());
            assert!(accumulator.excerpt_chunk_window.is_none());
        }
    }

    #[test]
    fn a_verified_line_outranks_an_unrelated_preview_in_either_order() {
        let canonical = "α\n  target phrase\n    next\nunrelated head\n";
        let matching = structured_row("target phrase\n\nnext", Some(0));
        let mut unrelated = structured_row("unrelated head", None);
        unrelated.text_score = 100.0;
        for (window, expected) in [(15, 2), (13, 4)] {
            for hits in [[&matching, &unrelated], [&unrelated, &matching]] {
                let mut accumulator = McpDocumentAccumulator::from_structured_block(&matching);
                for row in hits {
                    accumulator.merge_structured_block_match(
                        row,
                        Some(canonical),
                        "target phrase",
                        window,
                    );
                }
                assert_eq!(accumulator.suggested_start_offset, Some(expected));
                assert!(accumulator.excerpt.is_none());
                assert!(accumulator.excerpt_kind().is_none());
                assert!(accumulator.excerpt_start_offset.is_none());
                assert!(accumulator.excerpt_end_offset.is_none());
                assert!(accumulator.excerpt_chunk_window.is_none());
            }
        }
    }

    #[test]
    fn a_line_hint_replaces_a_token_window_but_not_a_verbatim_phrase() {
        let canonical = "target token\n  target phrase\n    next\n";
        let row = structured_row("target phrase\n\nnext", Some(0));
        let origin = super::ExcerptChunkOrigin {
            chunk_id: Uuid::from_u128(5),
            revision_id: row.readable_revision_id,
        };
        let mut acc = McpDocumentAccumulator::from_structured_block(&row);
        acc.content_char_count = Some(canonical.chars().count());
        acc.populate_document_excerpt(
            Some(canonical),
            "target token",
            Some(0),
            "target phrase",
            Some(origin),
            30,
        );
        assert!(acc.excerpt_chunk_window.is_some());
        acc.merge_structured_block_match(&row, Some(canonical), "target phrase", 30);
        assert_eq!(acc.suggested_start_offset, Some(canonical.chars().count() - 30));
        assert!(acc.excerpt_chunk_window.is_none());
        assert!(acc.excerpt.is_none());
        let full = structured_row("  target phrase\n    next", None);
        acc.merge_structured_block_match(&full, Some(canonical), "target phrase", 30);
        acc.merge_structured_block_match(&row, Some(canonical), "target phrase", 30);
        assert_eq!(acc.excerpt.as_deref(), Some("target phrase\n    next"));
        assert_eq!(acc.suggested_start_offset, acc.excerpt_start_offset);
        assert_eq!(acc.excerpt_kind(), Some(McpSearchExcerptKind::DocumentContent));
    }

    #[test]
    fn a_unique_neighbor_cannot_anchor_an_unproven_match() {
        let canonical = "unique neighbor\nrepeated\nmiddle\nrepeated\n";
        for (line, query) in [
            ("repeated", "repeated"),
            ("absent target", "absent target"),
            ("projected tail", "unmatched query"),
            ("idd", "idd"),
        ] {
            let row = structured_row(&format!("unique neighbor\n\n{line}"), Some(0));
            let mut accumulator = McpDocumentAccumulator::from_structured_block(&row);
            accumulator.merge_structured_block_match(&row, Some(canonical), query, 120);
            assert_eq!(accumulator.suggested_start_offset, None, "{query}");
            assert!(accumulator.excerpt.is_none());
        }
    }

    #[test]
    fn unicode_line_anchor_counts_characters_not_bytes() {
        let canonical = format!("{}\nмаркер-строка {{\n    value = 1\n}}\n", "я".repeat(40));
        let row = structured_row("маркер-строка {\n\nvalue = 1\n\n}", Some(0));
        let mut accumulator = McpDocumentAccumulator::from_structured_block(&row);

        accumulator.merge_structured_block_match(&row, Some(&canonical), "value", 120);

        let offset = accumulator.suggested_start_offset.unwrap();
        assert_eq!(canonical.chars().skip(offset).collect::<String>(), "    value = 1\n}\n");
    }

    #[test]
    fn ambiguous_unanchored_or_projected_excerpt_is_not_document_content() {
        assert_eq!(super::locate_document_excerpt("абаба", "аба", None), None);
        assert_eq!(super::locate_document_excerpt("абаба", "аба", Some(2)), Some(2));
        assert_eq!(super::locate_document_excerpt("published text", "projected text", None), None);
    }

    #[test]
    fn exact_chunk_candidate_requires_unique_anchored_text_and_preserves_partial_preview() {
        let row = ContentStructuredBlockSearchRow {
            external_key: "document".to_string(),
            ..structured_row("", None)
        };
        let origin = super::ExcerptChunkOrigin {
            chunk_id: Uuid::from_u128(5),
            revision_id: row.readable_revision_id,
        };
        let mut accumulator = McpDocumentAccumulator::from_structured_block(&row);
        accumulator.populate_document_excerpt(
            Some("exact source"),
            "exact source",
            Some(0),
            "exact",
            Some(origin),
            120,
        );
        assert_eq!(accumulator.excerpt_chunk_window.unwrap().chunk_id, origin.chunk_id);

        let mut repeated = McpDocumentAccumulator::from_structured_block(&row);
        repeated.populate_document_excerpt(
            Some("exact source exact source"),
            "exact source",
            Some(0),
            "exact",
            Some(origin),
            120,
        );
        assert!(repeated.excerpt_chunk_window.is_none());
        let mut partial = McpDocumentAccumulator::from_structured_block(&row);
        let text = format!("{} anchor {}", "x".repeat(300), "y".repeat(300));
        partial.populate_document_excerpt(Some(&text), &text, Some(0), "anchor", Some(origin), 120);
        let candidate = partial.excerpt_chunk_window.unwrap();
        assert_eq!((candidate.start_offset, candidate.end_offset), (0, text.chars().count()));
        assert_ne!(partial.excerpt.as_deref(), Some(text.as_str()));
        assert_ne!(partial.excerpt_start_offset, Some(candidate.start_offset));
        let mut structured = McpDocumentAccumulator::from_structured_block(&row);
        structured.populate_document_excerpt(
            Some("exact source"),
            "exact source",
            Some(0),
            "exact",
            None,
            120,
        );
        assert!(structured.excerpt_chunk_window.is_none());
        structured.populate_document_excerpt(
            Some("exact source"),
            "exact source",
            Some(0),
            "exact",
            Some(origin),
            120,
        );
        assert_eq!(structured.excerpt_chunk_window.unwrap().chunk_id, origin.chunk_id);
    }

    #[test]
    fn body_excerpt_has_priority_over_matching_metadata() {
        let row = ContentDocumentMetadataSearchRow {
            document_id: Uuid::from_u128(1),
            workspace_id: Uuid::from_u128(2),
            library_id: Uuid::from_u128(3),
            external_key: "synthetic-document".to_string(),
            readable_revision_id: Some(Uuid::from_u128(4)),
            revision_title: Some("Upload Proof".to_string()),
            metadata_score: 150.0,
            matched_text: "Shared operation proof".to_string(),
        };
        let mut accumulator = McpDocumentAccumulator::from_metadata(&row);

        accumulator.populate_metadata_excerpt(&row.matched_text, "shared operation proof");
        assert_eq!(accumulator.excerpt.as_deref(), Some("Shared operation proof"));

        let body = "The original passage records a completed handoff.";
        accumulator.populate_document_excerpt(
            Some(body),
            body,
            Some(0),
            "shared operation proof",
            None,
            120,
        );

        assert!(
            accumulator
                .excerpt
                .as_deref()
                .is_some_and(|excerpt| excerpt.contains("completed handoff"))
        );
        assert_eq!(accumulator.excerpt_kind(), Some(McpSearchExcerptKind::DocumentContent));
        assert_eq!(accumulator.excerpt_start_offset, Some(0));
        assert_eq!(accumulator.suggested_start_offset, Some(0));
    }

    #[test]
    fn byte_offsets_are_converted_to_character_offsets_without_splitting_utf8() {
        assert_eq!(byte_offset_to_char_offset("αβgamma", 4), 2);
        assert_eq!(byte_offset_to_char_offset("αβgamma", 3), 1);
    }
}
