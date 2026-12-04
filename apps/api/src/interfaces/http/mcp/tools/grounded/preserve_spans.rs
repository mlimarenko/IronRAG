use super::*;
use crate::services::query::execution::{
    PROTECTED_STATEMENT_MAX_CHARS, applicable_preserved_source_spans,
    semantic_verification::validate_verbatim_passages,
};

pub(super) fn grounded_answer_must_preserve_spans(
    answer_text: &str,
    execution_detail: &ironrag_contracts::assistant::AssistantExecutionDetail,
    include_source_statements: bool,
) -> Vec<String> {
    // Only applicable verbatim source statements verified against the same
    // authorized primary source excerpts belong here; unverified graph
    // assertions, entity summaries, and raw document titles are excluded.
    let verified_source_spans = if include_source_statements {
        applicable_preserved_source_spans(
            &execution_detail.execution.query_text,
            grounded_answer_graph_preserve_span_candidates(execution_detail),
            execution_detail.semantic_verification.as_ref(),
            GROUNDED_ANSWER_GRAPH_PRESERVE_SPAN_LIMIT,
        )
    } else {
        Vec::new()
    };
    // The recorded requirements may only repeat exact bytes already in the
    // authorized visible result. A fallback never gains text from its sources.
    let mandatory = execution_detail
        .semantic_verification
        .as_ref()
        .filter(|_| include_source_statements)
        .and_then(|report| {
            validate_verbatim_passages(&report.sources, &report.required_verbatim).ok()
        })
        .unwrap_or_default();
    grounded_answer_must_preserve_spans_for_evidence(
        answer_text,
        mandatory.into_iter().chain(verified_source_spans.iter().map(String::as_str)),
    )
}

pub(crate) fn grounded_answer_must_preserve_spans_for_evidence<'a>(
    answer_text: &str,
    evidence_spans: impl IntoIterator<Item = &'a str>,
) -> Vec<String> {
    let mut spans = Vec::new();
    let mut seen = BTreeSet::new();
    // Mandatory statements come first so compact literals cannot displace them.
    for span in evidence_spans {
        if spans.len() >= GROUNDED_ANSWER_MUST_PRESERVE_SPAN_LIMIT {
            break;
        }
        if span.is_empty() || !answer_text.contains(span) {
            continue;
        }
        if seen.insert(span.to_owned()) {
            spans.push(span.to_owned());
        }
    }
    for span in backtick_literal_spans(answer_text) {
        push_grounded_answer_preserve_span(&mut spans, &mut seen, &span);
        if spans.len() >= GROUNDED_ANSWER_MUST_PRESERVE_SPAN_LIMIT {
            break;
        }
    }
    spans
}

pub(super) fn grounded_answer_graph_preserve_span_candidates(
    execution_detail: &ironrag_contracts::assistant::AssistantExecutionDetail,
) -> Vec<&str> {
    execution_detail
        .relation_references
        .iter()
        .filter(|reference| {
            reference.rank > 0 && reference.rank <= GROUNDED_ANSWER_GRAPH_PRESERVE_MAX_RANK
        })
        .filter_map(|relation| relation.normalized_assertion.as_deref())
        .collect()
}

pub(super) fn push_grounded_answer_preserve_span(
    spans: &mut Vec<String>,
    seen: &mut BTreeSet<String>,
    span: &str,
) {
    let span = span.trim();
    if span.is_empty() {
        return;
    }
    if span.contains('\n') {
        let mut lines = span.lines();
        if let Some(first_line) = lines.next()
            && !is_probable_code_fence_info(first_line)
        {
            push_grounded_answer_preserve_line(spans, seen, first_line);
        }
        for line in lines {
            push_grounded_answer_preserve_line(spans, seen, line);
            if spans.len() >= GROUNDED_ANSWER_MUST_PRESERVE_SPAN_LIMIT {
                break;
            }
        }
        return;
    }
    push_grounded_answer_preserve_candidate(spans, seen, span);
}

pub(super) fn push_grounded_answer_preserve_line(
    spans: &mut Vec<String>,
    seen: &mut BTreeSet<String>,
    line: &str,
) {
    let line = line.trim();
    if line.is_empty() {
        return;
    }
    push_grounded_answer_preserve_candidate(spans, seen, line);
    if let Some((left, right)) = line.split_once('=') {
        push_grounded_answer_preserve_candidate(spans, seen, left.trim());
        push_grounded_answer_preserve_candidate(spans, seen, right.trim());
    }
}

pub(super) fn push_grounded_answer_preserve_candidate(
    spans: &mut Vec<String>,
    seen: &mut BTreeSet<String>,
    candidate: &str,
) {
    if spans.len() >= GROUNDED_ANSWER_MUST_PRESERVE_SPAN_LIMIT {
        return;
    }
    let candidate = candidate.trim();
    if !is_grounded_answer_preserve_candidate(candidate) {
        return;
    }
    if seen.insert(candidate.to_string()) {
        spans.push(candidate.to_string());
    }
}

pub(super) fn is_grounded_answer_preserve_candidate(candidate: &str) -> bool {
    let candidate = candidate.trim();
    if candidate.is_empty()
        || candidate.chars().count() > PROTECTED_STATEMENT_MAX_CHARS
        || !candidate.chars().any(char::is_alphanumeric)
    {
        return false;
    }
    if candidate.starts_with('/') || candidate.starts_with('\\') {
        return true;
    }
    if candidate.contains('/') || candidate.contains('\\') || candidate.contains("://") {
        return true;
    }
    if candidate.contains('=') {
        return candidate.split_once('=').is_some_and(|(left, right)| {
            !left.trim().is_empty()
                && !right.trim().is_empty()
                && left.trim().chars().any(char::is_alphanumeric)
        });
    }
    let unwrapped =
        candidate.trim_matches('[').trim_matches(']').trim_matches('`').trim_matches('"');
    literal_text_is_identifier_shaped(unwrapped) || is_plain_code_span(unwrapped)
}

pub(super) fn is_plain_code_span(candidate: &str) -> bool {
    let candidate = candidate.trim();
    if candidate.is_empty() || candidate.chars().any(char::is_whitespace) {
        return false;
    }
    let alnum_count = candidate.chars().filter(|ch| ch.is_alphanumeric()).count();
    alnum_count >= 2
        && candidate.chars().all(|ch| {
            ch.is_alphanumeric() || matches!(ch, '_' | '-' | '.' | '/' | '\\' | ':' | '=')
        })
}

pub(super) fn is_probable_code_fence_info(line: &str) -> bool {
    let line = line.trim();
    !line.is_empty()
        && line.chars().count() <= 32
        && line
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '+' | '.' | '#'))
}
