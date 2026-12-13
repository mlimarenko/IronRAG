use super::*;

/// Finish a bounded model-driven turn that produced no final answer.
///
/// The loop never substitutes a tool result for the model's answer: an
/// exhausted turn fails closed through its typed terminal error, and the parent
/// turn decides how a limited or clarifying reply is presented.
pub(super) fn finish_mcp_agent_loop(
    context: &McpAgentLoopContext<'_>,
    mut state: McpAgentLoopState,
) -> Result<AgentTurnResult, Box<AgentTurnFailure>> {
    normalize_agent_loop_stop_reason(&mut state);
    Err(Box::new(terminal_agent_loop_failure(context, state)))
}

pub(super) fn normalize_agent_loop_stop_reason(state: &mut McpAgentLoopState) {
    if matches!(state.stopped_reason, AgentStopReason::IterationCap)
        && state.successful_tool_call_count == 0
        && state.total_tool_call_count > 0
    {
        state.stopped_reason = AgentStopReason::ToolError;
    }
}

/// Advance the no-progress streak counter after one tool-running iteration.
///
/// A *new* successful tool result (`iteration_made_progress`) resets the
/// streak; otherwise it grows by one. Returns the updated streak and whether
/// it has reached [`NO_PROGRESS_ITERATION_LIMIT`], at which point the next
/// iteration must be forced into the final-answer path instead of burning the
/// remaining budget on a stuck model.
pub(super) fn next_no_progress_state(
    no_progress_iterations: usize,
    iteration_made_progress: bool,
) -> (usize, bool) {
    if iteration_made_progress {
        return (0, false);
    }
    let updated = no_progress_iterations.saturating_add(1);
    (updated, updated >= NO_PROGRESS_ITERATION_LIMIT)
}

/// Stop reason for a model-emitted final answer: `NoProgress` when the loop
/// forced this final answer because of a no-progress streak, otherwise the
/// ordinary `FinalAnswer`.
pub(super) fn final_answer_stop_reason(no_progress_force_final: bool) -> AgentStopReason {
    if no_progress_force_final { AgentStopReason::NoProgress } else { AgentStopReason::FinalAnswer }
}

pub(super) fn agent_loop_metadata(
    iteration_cap: usize,
    deadline: Duration,
    stopped_reason: AgentStopReason,
    total_tool_call_count: usize,
) -> AgentLoopMetadata {
    let provider_retry = crate::integrations::retry::current_provider_retry_telemetry();
    AgentLoopMetadata {
        iteration_cap,
        deadline_ms: deadline.as_millis().try_into().unwrap_or(u64::MAX),
        stopped_reason,
        tool_call_count: total_tool_call_count,
        provider_429_count: provider_retry.provider_429_count,
        provider_retry_count: provider_retry.provider_retry_count,
        degraded_completion_count: provider_retry.degraded_completion_count,
    }
}

pub(super) fn tool_defs_for_agent_iteration(
    tool_defs: &[ChatToolDef],
    force_final_answer: bool,
) -> Vec<ChatToolDef> {
    if force_final_answer || tool_defs.is_empty() {
        return Vec::new();
    }
    tool_defs.to_vec()
}

pub(super) fn final_answer_request_messages(
    messages: &[ChatMessage],
    force_final_answer: bool,
) -> Vec<ChatMessage> {
    let mut request_messages = messages.to_vec();
    if force_final_answer {
        request_messages.push(ChatMessage::system(final_answer_required_reminder()));
    }
    request_messages
}

pub(super) fn final_answer_required_reminder() -> String {
    "No more MCP tool calls are available in this turn. Write the final answer now from the tool results already in the transcript. If the evidence is partial, answer only the supported parts and mark missing parts plainly.".to_string()
}
