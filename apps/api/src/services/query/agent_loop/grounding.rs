use super::*;
use crate::services::query::execution::semantic_verification::{EvidenceAdmission, EvidenceBudget};

/// Join only already admitted continuations. The semantic loader still checks
/// the resulting interval, bytes and checksum against the readable revision.
pub(super) fn join_document_continuations(
    references: &mut Vec<AssistantGroundingDocumentReference>,
) {
    let original_len = references.len();
    let mut index = 0;
    while index < references.len() {
        let first = &references[index];
        if first.slice_start_offset != 0
            || first.revision_id.is_none()
            || first.exact_chunk_window.is_some()
        {
            index += 1;
            continue;
        }
        let next = references.iter().position(|part| {
            part.document_id == first.document_id
                && part.revision_id == first.revision_id
                && part.exact_chunk_window.is_none()
                && part.slice_start_offset == first.slice_end_offset
                && part.slice_end_offset > part.slice_start_offset
                && part.source_access == first.source_access
                && part.source_uri == first.source_uri
                && part.document_title == first.document_title
        });
        let Some(next) = next else {
            index += 1;
            continue;
        };
        if references.iter().any(|other| {
            other.document_id == first.document_id
                && other.revision_id == first.revision_id
                && other.slice_start_offset == 0
                && other.slice_end_offset == references[next].slice_end_offset
        }) {
            index += 1;
            continue;
        }
        let part = references.remove(next);
        if next < index {
            index -= 1;
        }
        let first = &mut references[index];
        first.excerpt.push_str(&part.excerpt);
        first.slice_end_offset = part.slice_end_offset;
        first.rank = first.rank.min(part.rank);
    }
    if references.len() != original_len {
        references.sort_by_key(|reference| reference.rank);
    }
}

/// Admit every model-visible window in a tool result, or withhold the result.
/// A rejected batch must not charge the budget or add sources the model never saw.
pub(super) fn admit_document_references(
    grounding: &mut AssistantGroundingEvidence,
    budget: &mut EvidenceBudget,
    manifest: &mut AgentEvidenceManifest,
    references: &[AssistantGroundingDocumentReference],
) -> bool {
    if references.is_empty() {
        return true;
    }
    let mut trial = budget.clone();
    let mut retained = grounding.document_references.clone();
    for reference in references {
        if let Some(window) = reference.exact_chunk_window {
            if window.document_id != reference.document_id
                || Some(window.revision_id) != reference.revision_id
                || window.start_offset != reference.slice_start_offset
                || window.end_offset != reference.slice_end_offset
                || window.end_offset.checked_sub(window.start_offset)
                    != Some(reference.excerpt.chars().count())
                || manifest.sources.iter().any(|source| {
                    source.chunk_id == window.chunk_id
                        && (source.document_id != reference.document_id
                            || Some(source.document_revision_id) != reference.revision_id
                            || source.text != reference.excerpt)
                })
                || retained.iter().any(|prior| {
                    prior.exact_chunk_window.is_some_and(|existing| {
                        existing.chunk_id == window.chunk_id
                            && (existing != window || prior.excerpt != reference.excerpt)
                    })
                })
            {
                return false;
            }
        }
        if let Some(prior) = retained.iter_mut().find(|prior| {
            prior.document_id == reference.document_id
                && prior.revision_id == reference.revision_id
                && prior.slice_start_offset == reference.slice_start_offset
                && prior.slice_end_offset == reference.slice_end_offset
        }) {
            if prior.excerpt != reference.excerpt
                || matches!((prior.exact_chunk_window, reference.exact_chunk_window),
                    (Some(left), Some(right)) if left != right)
            {
                return false;
            }
            if prior.exact_chunk_window.is_none() {
                prior.exact_chunk_window = reference.exact_chunk_window;
            }
            // A search preview has no source address. Keep the matching read's
            // address as a pair so its continuation can still join this window.
            if prior.source_access.is_none()
                && prior.source_uri.is_none()
                && prior.document_title == reference.document_title
            {
                prior.source_access.clone_from(&reference.source_access);
                prior.source_uri.clone_from(&reference.source_uri);
            }
            trial.promote_exact_reference(prior);
            continue;
        }
        if reference.exact_chunk_window.is_some_and(|window| {
            manifest.sources.iter().any(|source| source.chunk_id == window.chunk_id)
        }) {
            let mut reference = reference.clone();
            reference.rank = i32::try_from(retained.len() + 1).unwrap_or(i32::MAX);
            retained.push(reference);
            continue;
        }
        match trial.try_admit_document_reference(reference) {
            EvidenceAdmission::Duplicate => {}
            EvidenceAdmission::OverBudget => return false,
            EvidenceAdmission::Retained => {
                let mut reference = reference.clone();
                trial.promote_exact_reference(&reference);
                reference.rank = i32::try_from(retained.len() + 1).unwrap_or(i32::MAX);
                retained.push(reference);
            }
        }
    }
    *budget = trial;
    grounding.document_references = retained;
    true
}

pub(super) fn admit_tool_grounding(
    grounding: &mut AssistantGroundingEvidence,
    budget: &mut EvidenceBudget,
    manifest: &mut AgentEvidenceManifest,
    outcome: &ToolExecutionOutcome,
) -> bool {
    if outcome.is_error {
        return true;
    }
    if let Some(count) = &outcome.word_count {
        return admit_word_count(
            &mut grounding.word_counts,
            budget,
            count,
            outcome.arguments_json.as_deref(),
            outcome.is_replay,
        );
    }
    if !admit_document_references(grounding, budget, manifest, &outcome.document_references) {
        return false;
    }
    for text in &outcome.source_texts {
        push_tool_source_text(grounding, text);
    }
    true
}

fn admit_word_count(
    counts: &mut Vec<crate::mcp_types::McpWordCountResponse>,
    budget: &mut EvidenceBudget,
    page: &crate::mcp_types::McpWordCountResponse,
    arguments: Option<&str>,
    is_replay: bool,
) -> bool {
    let Some(witness) = page.witness.as_ref() else { return false };
    let (Some(_), Some(matching)) = (page.exact_total(), page.exact_matching_documents()) else {
        return false;
    };
    let Ok(start) = usize::try_from(page.evidence_offset) else { return false };
    let Some(end) = start.checked_add(page.evidence.len()) else { return false };
    if end as u64 > matching
        || page.word != witness.word
        || page.evidence.iter().any(|document| document.count == 0)
        || page.evidence.windows(2).any(|pair| pair[0].document_id >= pair[1].document_id)
    {
        return false;
    }
    let Some(prior) = counts.iter_mut().find(|prior| prior.witness.as_ref() == Some(witness))
    else {
        if start != 0 || !budget.try_admit_count_breakdown(&page.evidence, None) {
            return false;
        }
        let mut prefix = page.clone();
        prefix.evidence_truncated = end as u64 != matching;
        counts.push(prefix);
        return true;
    };
    if prior.library != page.library
        || prior.word != page.word
        || prior.complete != page.complete
        || prior.total != page.total
        || prior.matching_documents != page.matching_documents
        || prior.countable_documents != page.countable_documents
        || prior.incomplete_documents != page.incomplete_documents
        || prior.document_grants_only != page.document_grants_only
    {
        return false;
    }
    if end <= prior.evidence.len() {
        return prior.evidence.get(start..end) == Some(page.evidence.as_slice())
            && if end == prior.evidence.len() {
                page.continuation_token == prior.continuation_token
            } else {
                is_replay
            };
    }
    if start != prior.evidence.len()
        || page.evidence.is_empty()
        || prior
            .evidence
            .last()
            .zip(page.evidence.first())
            .is_some_and(|(last, first)| last.document_id >= first.document_id)
    {
        return false;
    }
    let supplied_token = arguments
        .and_then(|arguments| serde_json::from_str::<serde_json::Value>(arguments).ok())
        .and_then(|arguments| arguments.get("continuationToken")?.as_str().map(str::to_owned));
    if prior.continuation_token.is_none() || prior.continuation_token != supplied_token {
        return false;
    }
    prior.evidence.extend_from_slice(&page.evidence);
    if !budget.try_admit_count_breakdown(&prior.evidence, Some(start)) {
        prior.evidence.truncate(start);
        return false;
    }
    prior.continuation_token.clone_from(&page.continuation_token);
    prior.evidence_truncated = end as u64 != matching;
    true
}

pub(super) const CLARIFICATION_REQUIRED_TOOL_MESSAGE: &str = "grounded_answer requested clarification before it could select a factual source. Its draft is not evidence: do not cite a source from this result and ask the user to resolve the missing choice or criterion.";

pub(super) fn admitted_tool_message(outcome: &ToolExecutionOutcome, admitted: bool) -> String {
    if admitted {
        outcome.message_content.clone()
    } else {
        "[tool result omitted: source identity was invalid or the evidence budget was exhausted]"
            .to_string()
    }
}

pub(super) fn agent_tool_limit_cap(tool_name: &str) -> Option<usize> {
    match tool_name {
        SEARCH_DOCUMENTS_TOOL_NAME | "search_entities" => Some(12),
        "list_relations" | "get_communities" => Some(16),
        "get_graph_topology" => Some(24),
        _ => None,
    }
}

pub(super) fn push_tool_source_text(grounding: &mut AssistantGroundingEvidence, source_text: &str) {
    let excerpt: String =
        source_text.trim().chars().take(TOOL_GROUNDING_FRAGMENT_CHAR_LIMIT).collect();
    if excerpt.is_empty() || grounding.verification_corpus.contains(&excerpt) {
        return;
    }
    let existing_chars = grounding
        .verification_corpus
        .iter()
        .map(|fragment| fragment.chars().count())
        .sum::<usize>();
    let remaining = TOOL_GROUNDING_TOTAL_CHAR_LIMIT.saturating_sub(existing_chars);
    if remaining != 0 {
        grounding.verification_corpus.push(excerpt.chars().take(remaining).collect());
    }
}

pub(super) fn tool_execution_error(message: impl Into<String>) -> ToolExecutionOutcome {
    tool_execution_error_with_kind("agent_tool_call", message, false)
}

pub(super) fn invalid_mcp_tool_call_outcome(message: impl Into<String>) -> ToolExecutionOutcome {
    tool_execution_error_with_kind("invalid_mcp_tool_call", message, false)
}

fn tool_execution_error_with_kind(
    error_kind: &'static str,
    message: impl Into<String>,
    retryable: bool,
) -> ToolExecutionOutcome {
    let message = message.into();
    let result_json = serde_json::json!({
        "content": [{"type": "text", "text": message}],
        "structuredContent": {
            "errorKind": error_kind,
            "message": message,
            "retryable": retryable
        },
        "isError": true
    });
    ToolExecutionOutcome {
        arguments_json: None,
        requested_arguments_json: None,
        message_content: result_json.to_string(),
        image: None,
        result_text: Some(message),
        result_json: Some(result_json),
        source_texts: Vec::new(),
        document_references: Vec::new(),
        has_protected_documents: false,
        word_count: None,
        is_error: true,
        is_replay: false,
        duration_ms: 0,
        child: None,
        billing_execution: None,
    }
}

pub(super) fn deadline_remaining(started: Instant, deadline: Duration) -> Option<Duration> {
    deadline.checked_sub(started.elapsed()).filter(|remaining| !remaining.is_zero())
}

/// The explicit server answer pipeline uses the remainder of the turn budget.
pub(super) fn per_tool_call_wait_for_tool(
    tool_name: &str,
    remaining_turn_deadline: Duration,
) -> Duration {
    if tool_name == GROUNDED_ANSWER_TOOL_NAME {
        return remaining_turn_deadline;
    }
    remaining_turn_deadline.min(PER_TOOL_CALL_MAX_WAIT)
}

pub(super) async fn run_tool_call_within_budget(
    invocation: &UiToolInvocation,
    fut: impl std::future::Future<Output = ToolExecutionOutcome>,
    wait: Duration,
    tool_name: &str,
    iteration: usize,
) -> ToolExecutionOutcome {
    let call_started = Instant::now();
    let provider_call = crate::integrations::retry::with_provider_retry_execution(wait, fut);
    let mut outcome = match tokio::time::timeout(wait, provider_call).await {
        Ok(outcome) => outcome,
        Err(_) => {
            let waited_ms = call_started.elapsed().as_millis().try_into().unwrap_or(u64::MAX);
            tracing::warn!(
                tool_name,
                iteration,
                waited_ms,
                "MCP-backed assistant agent tool call timed out before producing a result"
            );
            tool_execution_error_with_kind(
                "agent_tool_timeout",
                format!(
                    "tool '{tool_name}' timed out after {waited_ms} ms before producing a result"
                ),
                true,
            )
        }
    };
    outcome.child = invocation.child.get().copied();
    outcome.billing_execution = invocation.billing_execution();
    if tool_name == GROUNDED_ANSWER_TOOL_NAME && !outcome.is_error && outcome.child.is_none() {
        return tool_execution_error("missing grounded answer execution");
    }
    outcome
}
