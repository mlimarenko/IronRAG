use crate::domains::query::{QueryVerificationState, QueryVerificationWarning};
use crate::domains::query_ir::{QueryAct, QueryIR, QueryTargetKind};
use crate::shared::extraction::table_summary::{
    TableColumnSummary, TableSummaryValueKind, format_numeric_value, parse_table_column_summary,
};

use super::{
    focused_answer_document_id,
    retrieve::score_value,
    types::{RuntimeAnswerVerification, RuntimeMatchedChunk},
};
use ironrag_contracts::assistant::semantic_verification::{
    SemanticClaimSupport, SemanticSourceLocator, SemanticVerificationOutcome,
};

struct ScoredTableSummary<'a> {
    summary: TableColumnSummary,
    score: f32,
    chunk: &'a RuntimeMatchedChunk,
}

pub(crate) fn build_table_summary_grounded_answer(
    question: &str,
    ir: Option<&QueryIR>,
    chunks: &[RuntimeMatchedChunk],
) -> Option<String> {
    if question_asks_average(ir) && question_asks_most_frequent(ir) {
        return None;
    }
    let summaries = collect_scored_table_summaries(question, chunks, ir);
    let summary = select_best_table_summary(question, &summaries)?;
    if question_asks_average(ir) {
        // A numeric column may also contain non-numeric cells. Non-empty
        // count is not the denominator used for its average.
        return Some(format!(
            "The average of numeric values in `{}` is `{}`.",
            summary.column_name,
            format_numeric_value(summary.average?)
        ));
    }
    format_most_frequent_table_summary_answer(summary)
}

fn collect_scored_table_summaries<'a>(
    question: &str,
    chunks: &'a [RuntimeMatchedChunk],
    ir: Option<&QueryIR>,
) -> Vec<ScoredTableSummary<'a>> {
    // Ingest computes these summaries from the full table projection. Ranked
    // rows prove neither full coverage nor the total for a time interval.
    if !(question_asks_average(ir) || question_asks_most_frequent(ir))
        || ir.and_then(QueryIR::resolved_event_window).is_some()
    {
        return Vec::new();
    }
    let focused_document_id = focused_answer_document_id(question, chunks);
    chunks
        .iter()
        .filter(|chunk| focused_document_id.is_none_or(|id| chunk.document_id == id))
        .filter(|chunk| chunk.chunk_kind.as_deref() == Some("metadata_block"))
        .filter_map(|chunk| {
            let summary = parse_table_column_summary(&chunk.source_text)?;
            summary_matches_requested_aggregation(&summary, ir).then_some(ScoredTableSummary {
                chunk,
                summary,
                score: score_value(chunk.score),
            })
        })
        .collect()
}

fn build_table_summary_searchable_text(summary: &TableColumnSummary) -> String {
    [
        summary.sheet_name.as_deref().unwrap_or_default(),
        summary.table_name.as_deref().unwrap_or_default(),
        summary.column_name.as_str(),
        summary.value_kind.as_str(),
    ]
    .join(" ")
    .to_lowercase()
}

fn select_best_table_summary<'a>(
    question: &str,
    summaries: &'a [ScoredTableSummary<'_>],
) -> Option<&'a TableColumnSummary> {
    let eligible =
        summaries.iter().filter(|entry| entry.summary.aggregation_priority > 0).collect::<Vec<_>>();
    match eligible.as_slice() {
        [] => return None,
        [only] => return Some(&only.summary),
        _ => {}
    }

    let literals = crate::services::query::planner::extract_keywords_preserving_case(question)
        .into_iter()
        .map(|token| token.to_lowercase())
        .filter(|token| token.len() >= 3)
        .collect::<Vec<_>>();
    let mut ranked = eligible
        .into_iter()
        .map(|entry| {
            let searchable_text = build_table_summary_searchable_text(&entry.summary);
            let lexical_hits = literals
                .iter()
                .filter(|literal| searchable_text.contains(literal.as_str()))
                .count();
            let lexical_boost = lexical_hits as f32 * 10.0;
            let total_score = entry.score + lexical_boost;
            (entry, total_score, lexical_hits)
        })
        .collect::<Vec<_>>();
    ranked.sort_by(|left, right| {
        right
            .1
            .total_cmp(&left.1)
            .then_with(|| right.2.cmp(&left.2))
            .then_with(|| left.0.summary.column_name.cmp(&right.0.summary.column_name))
    });
    let (best, best_total_score, lexical_hits) = ranked.first().copied()?;
    if lexical_hits == 0 {
        return None;
    }
    if ranked.get(1).is_some_and(|(_, score, hits)| {
        *hits == lexical_hits && (*score - best_total_score).abs() < 0.001
    }) {
        return None;
    }
    Some(&best.summary)
}

fn format_most_frequent_table_summary_answer(summary: &TableColumnSummary) -> Option<String> {
    if summary.most_frequent_count == 0 {
        return None;
    }
    if summary.most_frequent_count <= 1 && summary.distinct_count > 1 {
        return Some(format!(
            "There is no single most frequent `{}` value: every value appears once.",
            summary.column_name
        ));
    }
    if summary.most_frequent_tie_count > 5 {
        return Some(format!(
            "There is no single leading `{}` value: `{}` different values each appear in `{}` rows.",
            summary.column_name, summary.most_frequent_tie_count, summary.most_frequent_count
        ));
    }
    let rendered_values = summary
        .most_frequent_values
        .iter()
        .map(|value| format!("`{value}`"))
        .collect::<Vec<_>>()
        .join(", ");
    if summary.most_frequent_tie_count == 1 {
        Some(format!(
            "The most frequent `{}` value is {} (`{}` rows).",
            summary.column_name, rendered_values, summary.most_frequent_count
        ))
    } else {
        Some(format!(
            "The most frequent `{}` values are {} (`{}` rows each).",
            summary.column_name, rendered_values, summary.most_frequent_count
        ))
    }
}

/// Detect questions that need table-level aggregation from the compiled IR.
pub(crate) fn question_asks_table_aggregation(question: &str, ir: Option<&QueryIR>) -> bool {
    let _ = question;
    ir.is_some_and(|ir| {
        let has_table_summary = ir.targets(QueryTargetKind::TableSummary);
        let has_table_row = ir.targets(QueryTargetKind::TableRow);
        question_asks_average(Some(ir))
            || question_asks_most_frequent(Some(ir))
            || (matches!(ir.act, QueryAct::RetrieveValue | QueryAct::Enumerate)
                && has_table_summary
                && !has_table_row)
    })
}

pub(crate) fn render_table_summary_chunk_section(
    question: &str,
    ir: Option<&QueryIR>,
    chunks: &[RuntimeMatchedChunk],
) -> String {
    let mut summaries = collect_scored_table_summaries(question, chunks, ir);
    if summaries.is_empty() {
        return String::new();
    }
    if summaries.iter().any(|entry| entry.summary.aggregation_priority > 0) {
        summaries.retain(|entry| entry.summary.aggregation_priority > 0);
    }
    summaries.sort_by(|left, right| {
        right
            .summary
            .aggregation_priority
            .cmp(&left.summary.aggregation_priority)
            .then_with(|| right.score.total_cmp(&left.score))
            .then_with(|| left.summary.column_name.cmp(&right.summary.column_name))
    });
    // Frequencies and values are at the end of the record. Spend the same
    // character budget on intact summaries rather than truncated prefixes.
    const LIMIT: usize = 8;
    let mut remaining = 2_560;
    let mut lines = Vec::new();
    for entry in summaries {
        let text = &entry.chunk.source_text;
        let length = text.chars().count();
        if length > remaining {
            continue;
        }
        remaining -= length;
        lines.push(format!("- {text}"));
        if lines.len() == LIMIT {
            break;
        }
    }
    if lines.is_empty() { String::new() } else { format!("Table summaries\n{}", lines.join("\n")) }
}

fn question_asks_average(ir: Option<&QueryIR>) -> bool {
    ir.is_some_and(|ir| ir.targets(QueryTargetKind::TableAverage))
}

fn question_asks_most_frequent(ir: Option<&QueryIR>) -> bool {
    ir.is_some_and(|ir| ir.targets(QueryTargetKind::TableFrequency))
}

fn summary_matches_requested_aggregation(
    summary: &TableColumnSummary,
    ir: Option<&QueryIR>,
) -> bool {
    match summary.value_kind {
        TableSummaryValueKind::Numeric => {
            question_asks_average(ir) && summary.average.is_some_and(f64::is_finite)
        }
        TableSummaryValueKind::Categorical => {
            question_asks_most_frequent(ir) && summary.most_frequent_count > 0
        }
    }
}

pub(super) const TABLE_AGGREGATE_UNPROVEN: &str = "table_aggregate_unproven";

pub(super) fn check_table_aggregate_support(
    question: &str,
    ir: &QueryIR,
    chunks: &[RuntimeMatchedChunk],
    verification: &mut RuntimeAnswerVerification,
) {
    let mut needs_average = question_asks_average(Some(ir));
    let mut needs_frequency = question_asks_most_frequent(Some(ir));
    if !needs_average && !needs_frequency {
        return;
    }
    // A summary elsewhere in the retrieval set cannot vouch for a generated
    // claim that the verifier linked only to individual rows.
    if let Some(report) = &verification.semantic_verification
        && let SemanticVerificationOutcome::Completed { assessment } = &report.outcome
    {
        for ScoredTableSummary { chunk, summary, .. } in
            collect_scored_table_summaries(question, chunks, Some(ir))
        {
            if report.sources.iter().any(|source| {
                source.locator == SemanticSourceLocator::Chunk { chunk_id: chunk.chunk_id }
                    && source.document_id == chunk.document_id
                    && source.document_revision_id == chunk.revision_id
                    && source.text == chunk.source_text
                    && assessment.units.iter().any(|unit| {
                        unit.support == SemanticClaimSupport::Supported
                            && unit.evidence.iter().any(|link| link.source_id == source.source_id)
                    })
            }) {
                match summary.value_kind {
                    TableSummaryValueKind::Numeric => needs_average = false,
                    TableSummaryValueKind::Categorical => needs_frequency = false,
                }
            }
        }
    }
    if needs_average || needs_frequency {
        verification.warnings.push(QueryVerificationWarning {
            code: TABLE_AGGREGATE_UNPROVEN.into(),
            message: "Selected rows do not establish the requested full-table aggregate.".into(),
            related_segment_id: None,
            related_fact_id: None,
        });
        if !matches!(
            verification.state,
            QueryVerificationState::Conflicting | QueryVerificationState::Failed
        ) {
            verification.state = QueryVerificationState::InsufficientEvidence;
        }
    }
}
