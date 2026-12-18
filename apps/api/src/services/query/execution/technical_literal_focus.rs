use std::collections::{HashMap, HashSet};
use uuid::Uuid;

use crate::domains::query_ir::{
    LiteralKind, QueryAct, QueryIR, QueryScope, QueryTargetKind, literal_text_is_identifier_shaped,
};
use crate::services::query::effective_query::current_question_segment;
use crate::services::query::planner::strip_leading_question_marker;

use super::retrieve::score_value;
use super::technical_literal_extractors::{
    extract_config_section_literals, extract_explicit_path_literals, extract_http_methods,
    extract_package_command_literals, extract_parameter_literals, extract_prefix_literals,
    extract_url_literals,
};
use super::types::RuntimeMatchedChunk;

const TECHNICAL_LITERAL_INVENTORY_SCORE_CAP: isize = 48;

/// Extracts focus keywords for technical chunk ranking.
///
/// When `ir` carries literal constraints, tokens from those constraints are
/// emitted first because they are the strongest focus signal. The remaining
/// structural tokens from the question are still retained afterwards: exact
/// technical answers often require the surrounding verb, endpoint role, or
/// setting purpose to disambiguate between nearby literal blocks.
///
/// When `ir` is `None` (retrieval runs in parallel with IR compilation, so
/// the lexical query builder cannot see the IR yet) or carries no literal
/// constraints (Describe / ConfigureHow / Enumerate questions), every
/// ≥4-char token from the question is kept. Downstream ranking already
/// weighs tokens by their presence in document text, so tokens that do not
/// appear in candidate chunks contribute nothing without needing a
/// hard-coded stop list.
pub(super) fn technical_literal_focus_keywords(
    question: &str,
    ir: Option<&QueryIR>,
) -> Vec<String> {
    let mut keywords = Vec::new();
    let mut seen = HashSet::new();
    if let Some(ir) = ir {
        for literal in &ir.literal_constraints {
            for token in technical_literal_question_tokens(&literal.text) {
                if seen.insert(token.clone()) {
                    keywords.push(token);
                }
            }
        }
    }
    let current_question = current_question_segment(question);
    for token in strip_leading_question_marker(current_question)
        .split(|ch: char| !ch.is_alphanumeric() && ch != '_' && ch != '/')
        .map(str::trim)
        .filter(|token| should_keep_technical_focus_token(token))
        .map(str::to_lowercase)
    {
        if seen.insert(token.clone()) {
            keywords.push(token.clone());
        }
    }
    keywords
}

fn technical_literal_question_tokens(value: &str) -> impl Iterator<Item = String> + '_ {
    value
        .split(|ch: char| !ch.is_alphanumeric() && ch != '_' && ch != '/')
        .map(str::trim)
        .filter(|token| should_keep_technical_focus_token(token))
        .map(str::to_lowercase)
}

fn should_keep_technical_focus_token(token: &str) -> bool {
    token.chars().count() >= 4 || is_short_technical_focus_token(token)
}

fn is_short_technical_focus_token(token: &str) -> bool {
    let char_count = token.chars().count();
    (2..=3).contains(&char_count)
        && token.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
        && token.chars().any(|ch| ch.is_ascii_uppercase() || ch.is_ascii_digit())
}

pub(super) fn technical_keyword_present(lowered_text: &str, keyword: &str) -> bool {
    technical_keyword_exact_token_present(lowered_text, keyword)
}

pub(super) fn technical_keyword_weight(lowered_text: &str, keyword: &str) -> usize {
    if technical_keyword_exact_token_present(lowered_text, keyword) {
        return keyword.chars().count().min(24);
    }
    0
}

fn technical_focus_text_tokens(value: &str) -> impl Iterator<Item = &str> + '_ {
    value
        .split(|ch: char| !ch.is_alphanumeric() && ch != '_' && ch != '/')
        .map(str::trim)
        .filter(|token| !token.is_empty())
}

fn technical_keyword_exact_token_present(lowered_text: &str, keyword: &str) -> bool {
    technical_focus_text_tokens(lowered_text).any(|token| token == keyword)
}

pub(super) fn technical_literal_focus_keyword_segments(
    question: &str,
    ir: Option<&QueryIR>,
) -> Vec<Vec<String>> {
    if let Some(ir) = ir
        && matches!(ir.scope, QueryScope::MultiDocument)
    {
        let literal_segments = ir
            .literal_constraints
            .iter()
            .map(|literal| technical_literal_question_tokens(&literal.text).collect::<Vec<_>>())
            .filter(|keywords| !keywords.is_empty())
            .collect::<Vec<_>>();
        if !literal_segments.is_empty() {
            return literal_segments;
        }
    }

    let current_question = current_question_segment(question);
    let segments = current_question
        .split([';', ',', '\n'])
        .map(|segment| technical_literal_focus_keywords(segment, ir))
        .filter(|keywords| !keywords.is_empty())
        .collect::<Vec<_>>();
    if segments.is_empty() {
        let fallback = technical_literal_focus_keywords(current_question, ir);
        if fallback.is_empty() { Vec::new() } else { vec![fallback] }
    } else {
        segments
    }
}

pub(super) fn chunks_by_document(
    chunks: &[RuntimeMatchedChunk],
) -> (Vec<Uuid>, HashMap<Uuid, Vec<&RuntimeMatchedChunk>>) {
    let mut order = Vec::new();
    let mut groups = HashMap::new();
    for chunk in chunks {
        groups
            .entry(chunk.document_id)
            .or_insert_with(|| {
                order.push(chunk.document_id);
                Vec::new()
            })
            .push(chunk);
    }
    (order, groups)
}

pub(super) fn document_local_focus_keywords(
    question: &str,
    ir: Option<&QueryIR>,
    chunks: &[&RuntimeMatchedChunk],
    question_keywords: &[String],
) -> Vec<String> {
    if question_keywords.is_empty() {
        return Vec::new();
    }

    let document_text = chunks
        .iter()
        .map(|chunk| chunk.source_text.as_str())
        .collect::<Vec<_>>()
        .join("\n")
        .to_lowercase();
    let best_segment = technical_literal_focus_keyword_segments(question, ir)
        .into_iter()
        .map(|segment_keywords| {
            let score = segment_keywords
                .iter()
                .map(|keyword| technical_keyword_weight(&document_text, keyword))
                .sum::<usize>();
            (score, segment_keywords)
        })
        .max_by_key(|(score, _)| *score)
        .filter(|(score, _)| *score > 0)
        .map(|(_, segment_keywords)| segment_keywords);
    if let Some(segment_keywords) = best_segment {
        let local_segment_keywords = segment_keywords
            .iter()
            .filter(|keyword| technical_keyword_present(&document_text, keyword))
            .cloned()
            .collect::<Vec<_>>();
        if !local_segment_keywords.is_empty() {
            return local_segment_keywords;
        }
        return segment_keywords;
    }
    let local_keywords = question_keywords
        .iter()
        .filter(|keyword| technical_keyword_present(&document_text, keyword))
        .cloned()
        .collect::<Vec<_>>();
    if local_keywords.is_empty() { question_keywords.to_vec() } else { local_keywords }
}

pub(super) fn technical_chunk_selection_score(text: &str, keywords: &[String]) -> isize {
    let lowered = text.to_lowercase();
    let keyword_count = keywords.len();
    keywords
        .iter()
        .enumerate()
        .map(|(index, keyword)| {
            let priority = keyword_count.saturating_sub(index).max(1) as isize;
            (technical_keyword_weight(&lowered, keyword) as isize) * priority
        })
        .sum::<isize>()
}

fn query_ir_literal_inventory_boost_multiplier(ir: Option<&QueryIR>) -> isize {
    let Some(ir) = ir else {
        return 0;
    };
    if matches!(ir.act, QueryAct::Compare) && ir.comparison.is_some() {
        return 2;
    }
    if ir.is_exact_literal_technical()
        || matches!(ir.act, QueryAct::ConfigureHow | QueryAct::RetrieveValue)
    {
        return 1;
    }
    if ir.targets_any(&[
        QueryTargetKind::Endpoint,
        QueryTargetKind::Path,
        QueryTargetKind::Url,
        QueryTargetKind::Wsdl,
        QueryTargetKind::BaseUrl,
        QueryTargetKind::Parameter,
        QueryTargetKind::ConfigKey,
        QueryTargetKind::SoftwareModule,
        QueryTargetKind::Package,
        QueryTargetKind::ConfigurationFile,
        QueryTargetKind::FilesystemPath,
        QueryTargetKind::HttpMethod,
        QueryTargetKind::Port,
        QueryTargetKind::Protocol,
        QueryTargetKind::Connection,
    ]) {
        return 1;
    }
    if ir.literal_constraints.iter().any(|literal| match literal.kind {
        LiteralKind::Url | LiteralKind::Path => true,
        LiteralKind::Identifier => literal_text_is_identifier_shaped(&literal.text),
        LiteralKind::Version | LiteralKind::NumericCode | LiteralKind::Other => false,
    }) {
        return 1;
    }
    0
}

fn technical_literal_inventory_score(text: &str) -> isize {
    let score = extract_parameter_literals(text, 16).len().saturating_mul(4)
        + extract_config_section_literals(text, 8).len().saturating_mul(3)
        + extract_explicit_path_literals(text, 8).len().saturating_mul(3)
        + extract_package_command_literals(text, 4).len().saturating_mul(3)
        + extract_url_literals(text, 4).len().saturating_mul(2)
        + extract_prefix_literals(text, 4).len().saturating_mul(2)
        + extract_http_methods(text, 4).len();
    (score as isize).min(TECHNICAL_LITERAL_INVENTORY_SCORE_CAP)
}

/// Inputs for document-balanced chunk selection.
pub(super) struct DocumentBalancedChunkSelection<'query, 'chunks> {
    pub(super) question: &'query str,
    pub(super) ir: Option<&'query QueryIR>,
    pub(super) chunks: &'chunks [RuntimeMatchedChunk],
    pub(super) keywords: &'query [String],
    pub(super) max_total_chunks: usize,
    pub(super) max_chunks_per_group: usize,
    // Inventories distinguish revisions. Primary answer slots remain a per-document budget.
    pub(super) group_by_revision: bool,
}

pub(super) fn select_document_balanced_chunks<'chunks>(
    request: DocumentBalancedChunkSelection<'_, 'chunks>,
) -> Vec<&'chunks RuntimeMatchedChunk> {
    let DocumentBalancedChunkSelection {
        question,
        ir,
        chunks,
        keywords,
        max_total_chunks,
        max_chunks_per_group,
        group_by_revision,
    } = request;
    let mut ordered_source_ids = Vec::new();
    let mut per_source_chunks = HashMap::new();

    for chunk in chunks {
        let source = (chunk.document_id, group_by_revision.then_some(chunk.revision_id));
        per_source_chunks
            .entry(source)
            .or_insert_with(|| {
                ordered_source_ids.push(source);
                Vec::new()
            })
            .push(chunk);
    }

    let lookup = ir.and_then(super::source_context::EvidenceLookup::from_ir);
    for source_chunks in per_source_chunks.values_mut() {
        let local_keywords = document_local_focus_keywords(question, ir, source_chunks, keywords);
        let literal_inventory_boost_multiplier = query_ir_literal_inventory_boost_multiplier(ir);
        let score_by_chunk_id = source_chunks
            .iter()
            .map(|chunk| {
                let evidence_text = format!("{} {}", chunk.document_label, chunk.source_text);
                let match_score = technical_chunk_selection_score(&evidence_text, &local_keywords);
                let inventory_score = if literal_inventory_boost_multiplier == 0 {
                    0
                } else {
                    technical_literal_inventory_score(&evidence_text)
                        .saturating_mul(literal_inventory_boost_multiplier)
                };
                (
                    chunk.chunk_id,
                    (
                        lookup.as_ref().map_or(0, |key| key.score_within_document(chunk)),
                        match_score + inventory_score,
                        match_score,
                        inventory_score,
                        score_value(chunk.score),
                    ),
                )
            })
            .collect::<HashMap<_, _>>();
        source_chunks.sort_by(|left, right| {
            let (left_lookup, left_total, left_match, left_inventory, left_score) =
                score_by_chunk_id.get(&left.chunk_id).copied().unwrap_or_default();
            let (right_lookup, right_total, right_match, right_inventory, right_score) =
                score_by_chunk_id.get(&right.chunk_id).copied().unwrap_or_default();
            right_lookup
                .cmp(&left_lookup)
                .then_with(|| right_total.cmp(&left_total))
                .then_with(|| right_match.cmp(&left_match))
                .then_with(|| right_inventory.cmp(&left_inventory))
                .then_with(|| right_score.total_cmp(&left_score))
        });
    }

    let mut selected = Vec::new();
    for target_source_slot in 0..max_chunks_per_group {
        for source in &ordered_source_ids {
            if selected.len() >= max_total_chunks {
                return selected;
            }
            if let Some(chunk) = per_source_chunks
                .get(source)
                .and_then(|source_chunks| source_chunks.get(target_source_slot))
            {
                selected.push(*chunk);
            }
        }
    }

    selected
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domains::query_ir::QueryLanguage;

    fn test_chunk(
        document_id: Uuid,
        label: &str,
        index: i32,
        source_text: &str,
    ) -> RuntimeMatchedChunk {
        RuntimeMatchedChunk {
            chunk_id: Uuid::now_v7(),
            document_id,
            revision_id: Uuid::now_v7(),
            chunk_index: index,
            chunk_kind: Some("text".to_string()),
            document_label: label.to_string(),
            excerpt: source_text.to_string(),
            score_kind: crate::services::query::execution::RuntimeChunkScoreKind::Relevance,
            score: Some(1.0),
            source_text: source_text.to_string(),
        }
    }

    fn test_query_ir() -> QueryIR {
        QueryIR {
            act: QueryAct::ConfigureHow,
            scope: QueryScope::SingleDocument,
            language: QueryLanguage::Auto,
            target_types: Vec::new(),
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
            confidence: 1.0,
        }
    }

    #[test]
    fn technical_keyword_weight_rejects_related_prefix_without_exact_token() {
        assert_eq!(technical_keyword_weight("acmealpha payment configuration", "acmew"), 0);
    }

    #[test]
    fn technical_keyword_weight_rejects_short_prefix_target_tokens() {
        assert_eq!(technical_keyword_weight("acmealpha payment configuration", "acmr"), 0);
    }

    #[test]
    fn technical_keyword_weight_respects_short_token_boundaries() {
        assert_eq!(technical_keyword_weight("liquid marker", "id"), 0);
        assert_eq!(technical_keyword_weight("alpha id marker", "id"), 2);
        assert_eq!(technical_keyword_weight("[alpha.qr]", "qr"), 2);
    }

    #[test]
    fn technical_keyword_weight_respects_four_char_token_boundaries() {
        assert_eq!(technical_keyword_weight("metamode value", "mode"), 0);
        assert_eq!(technical_keyword_weight("mode value", "mode"), 4);
    }

    #[test]
    fn technical_keyword_weight_does_not_implement_language_stemming() {
        assert_eq!(technical_keyword_weight("config value", "configuration"), 0);
        assert_eq!(technical_keyword_weight("configuration value", "config"), 0);
        assert_eq!(technical_keyword_weight("configuration value", "configuration"), 13);
    }

    #[test]
    fn chunk_selection_uses_document_label_and_literal_inventory_for_config_chunks() {
        let document_id = Uuid::now_v7();
        let overview = test_chunk(
            document_id,
            "Alpha Connector setup guide",
            0,
            "General behavior without settings.",
        );
        let mut config = test_chunk(
            document_id,
            "Alpha Connector setup guide",
            1,
            "[Main]\nalphaMerchantId = 10\nsecretKey = value\npollInterval = 30",
        );
        config.revision_id = overview.revision_id;
        let mut ir = test_query_ir();
        ir.target_types = vec![crate::domains::query_ir::QueryTargetKind::ConfigKey];

        let chunks = [overview, config.clone()];
        let selected = select_document_balanced_chunks(DocumentBalancedChunkSelection {
            question: "Alpha Connector configuration parameters",
            ir: Some(&ir),
            chunks: &chunks,
            keywords: &technical_literal_focus_keywords(
                "Alpha Connector configuration parameters",
                Some(&ir),
            ),
            max_total_chunks: 1,
            max_chunks_per_group: 1,
            group_by_revision: true,
        });

        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].chunk_id, config.chunk_id);
    }

    #[test]
    fn comparison_chunk_selection_boosts_structural_literal_inventory() {
        let document_id = Uuid::now_v7();
        let overview = test_chunk(
            document_id,
            "Alpha Beta comparison",
            0,
            "Alpha and Beta both describe threshold control behavior in prose.",
        );
        let mut exact = test_chunk(
            document_id,
            "Alpha Beta comparison",
            1,
            "AlphaLimitRequests: read SAMPLE_LIMIT_REQUESTS=100\n\
             AlphaLimitWindowSeconds: read SAMPLE_LIMIT_WINDOW_SECONDS=60",
        );
        exact.revision_id = overview.revision_id;
        let mut ir = test_query_ir();
        ir.act = QueryAct::Compare;
        ir.comparison = Some(crate::domains::query_ir::ComparisonSpec {
            a: Some("Alpha".to_string()),
            b: Some("Beta".to_string()),
            dimension: "threshold control".to_string(),
        });

        let chunks = [overview, exact.clone()];
        let selected = select_document_balanced_chunks(DocumentBalancedChunkSelection {
            question: "How do Alpha and Beta control thresholds?",
            ir: Some(&ir),
            chunks: &chunks,
            keywords: &technical_literal_focus_keywords(
                "How do Alpha and Beta control thresholds?",
                Some(&ir),
            ),
            max_total_chunks: 1,
            max_chunks_per_group: 1,
            group_by_revision: true,
        });

        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].chunk_id, exact.chunk_id);
    }

    #[test]
    fn cut_display_token_cannot_displace_the_matching_source() {
        let document_id = Uuid::now_v7();
        let mut partial = test_chunk(document_id, "Guide", 0, "inventoryworker");
        partial.excerpt = crate::services::query::execution::focused_excerpt_for(
            &partial.source_text,
            &[],
            "inventory".len(),
        );
        assert_eq!(partial.excerpt, "inventory...");
        let mut exact = test_chunk(document_id, "Guide", 1, "inventory");
        exact.revision_id = partial.revision_id;
        exact.score = Some(0.1);
        let chunks = [partial, exact];
        let selected = select_document_balanced_chunks(DocumentBalancedChunkSelection {
            question: "inventory",
            ir: None,
            chunks: &chunks,
            keywords: &["inventory".into()],
            max_total_chunks: 1,
            max_chunks_per_group: 1,
            group_by_revision: true,
        });
        assert_eq!(selected[0].chunk_id, chunks[1].chunk_id);
    }

    #[test]
    fn document_balanced_selection_keeps_revision_sources_within_total_limit() {
        let document_id = Uuid::now_v7();
        let first = test_chunk(document_id, "Routes", 0, "GET /one");
        let mut second = test_chunk(document_id, "Routes", 1, "GET /two");
        second.revision_id = first.revision_id;
        let other_first = test_chunk(document_id, "Routes", 0, "GET /three");
        let mut other_second = test_chunk(document_id, "Routes", 1, "GET /four");
        other_second.revision_id = other_first.revision_id;
        let chunks = [first, second, other_first, other_second];

        let selected = select_document_balanced_chunks(DocumentBalancedChunkSelection {
            question: "Which endpoints are defined?",
            ir: None,
            chunks: &chunks,
            keywords: &[],
            max_total_chunks: 3,
            max_chunks_per_group: 2,
            group_by_revision: true,
        });

        let revisions = selected.iter().map(|chunk| chunk.revision_id).collect::<Vec<_>>();
        assert_eq!(
            revisions,
            [chunks[0].revision_id, chunks[2].revision_id, chunks[0].revision_id]
        );
    }

    #[test]
    fn technical_focus_keywords_keep_short_technical_tokens_by_shape() {
        let keywords = technical_literal_focus_keywords(
            "Which QR ID setting maps to the alpha flag?",
            Some(&test_query_ir()),
        );

        assert!(keywords.iter().any(|keyword| keyword == "qr"));
        assert!(keywords.iter().any(|keyword| keyword == "id"));
        assert!(!keywords.iter().any(|keyword| keyword == "to"));
    }

    #[test]
    fn literal_inventory_boost_requires_typed_query_ir_signal() {
        let mut ir = test_query_ir();
        ir.act = QueryAct::Describe;
        ir.confidence = 0.25;

        assert_eq!(query_ir_literal_inventory_boost_multiplier(Some(&ir)), 0);

        ir.target_types = vec![QueryTargetKind::ConfigKey];
        assert_eq!(query_ir_literal_inventory_boost_multiplier(Some(&ir)), 1);
    }
}
