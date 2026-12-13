use super::*;
use crate::services::query::execution::semantic_verification::{EvidenceAdmission, EvidenceBudget};

/// Admit every model-visible window in a tool result, or withhold the result.
/// A rejected batch must not charge the budget or add sources the model never saw.
pub(super) fn admit_document_references(
    grounding: &mut AssistantGroundingEvidence,
    budget: &mut EvidenceBudget,
    references: &[AssistantGroundingDocumentReference],
) -> bool {
    if references.is_empty() {
        return true;
    }
    let mut trial = budget.clone();
    let mut retained = Vec::new();
    for reference in references {
        match trial.try_admit_document_reference(reference) {
            EvidenceAdmission::Duplicate => {}
            EvidenceAdmission::OverBudget => return false,
            EvidenceAdmission::Retained => retained.push(reference),
        }
    }
    *budget = trial;
    for reference in retained {
        let mut reference = reference.clone();
        reference.rank = i32::try_from(grounding.document_references.len() + 1).unwrap_or(i32::MAX);
        grounding.document_references.push(reference);
    }
    true
}

pub(super) fn admit_tool_grounding(
    grounding: &mut AssistantGroundingEvidence,
    budget: &mut EvidenceBudget,
    outcome: &ToolExecutionOutcome,
) -> bool {
    if outcome.is_error {
        return true;
    }
    if !admit_document_references(grounding, budget, &outcome.document_references) {
        return false;
    }
    for text in &outcome.source_texts {
        push_tool_source_text(grounding, text);
    }
    if let Some(count) = &outcome.word_count
        && !grounding.word_counts.iter().any(|prior| prior.witness == count.witness)
    {
        grounding.word_counts.push(count.as_ref().clone());
    }
    true
}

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
        result_text: Some(message),
        result_json: Some(result_json),
        source_texts: Vec::new(),
        document_references: Vec::new(),
        word_count: None,
        is_error: true,
        is_replay: false,
        duration_ms: 0,
        child_query_execution_ids: Vec::new(),
        child_runtime_execution_ids: Vec::new(),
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
    fut: impl std::future::Future<Output = ToolExecutionOutcome>,
    wait: Duration,
    tool_name: &str,
    iteration: usize,
) -> ToolExecutionOutcome {
    let call_started = Instant::now();
    let provider_call = crate::integrations::retry::with_provider_retry_execution(wait, fut);
    match tokio::time::timeout(wait, provider_call).await {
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
    }
}
