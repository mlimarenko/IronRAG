use super::*;
use crate::{
    infra::repositories::{query_repository, query_result_cache_repository},
    services::query::{
        assistant_grounding::AdmittedAgentSource,
        execution::semantic_verification::{
            EvidenceAdmission, EvidenceBudget, agent_source_evidence_bytes,
            persisted_semantic_verification,
        },
    },
};
use ironrag_contracts::assistant::semantic_verification::{
    SemanticSourceLocator, SemanticVerificationReport,
};

pub(super) mod tool_failure_diagnostics;

pub(super) use tool_failure_diagnostics::ModelToolValidationFailure;
use tool_failure_diagnostics::observe_model_tool_validation_outcomes;

/// Grouped inputs for [`request_agent_model_response`]: the transcript and the
/// tool surface the model sees for one iteration.
pub(super) struct AgentModelRequest {
    pub(super) messages: Vec<ChatMessage>,
    pub(super) tools: Vec<ChatToolDef>,
}

pub(super) async fn request_agent_model_response(
    context: &McpAgentLoopContext<'_>,
    state: &mut McpAgentLoopState,
    iteration: usize,
    deadline_budget: Duration,
    request: AgentModelRequest,
) -> Result<(ToolUseResponse, u64), AgentTurnFailure> {
    let AgentModelRequest { messages, tools } = request;
    let (attribution, mut reservation) = reserve_attributed_provider_call(
        context.input.state,
        context.input.execution_context,
        &context.binding,
        QueryProviderCallKind::QueryAgent,
    )
    .await
    .map_err(AgentTurnFailure::empty)?;
    emit_model_request_activity(context, iteration);
    let started = Instant::now();
    let request = ToolUseRequest {
        provider_kind: context.binding.provider_kind.clone(),
        model_name: context.binding.model_name.clone(),
        api_key_override: context.binding.api_key.clone(),
        base_url_override: context.binding.provider_base_url.clone(),
        temperature: context.binding.temperature,
        top_p: context.binding.top_p,
        max_output_tokens_override: context.binding.max_output_tokens_override,
        messages,
        tools,
        extra_parameters_json: context.binding.extra_parameters_json.clone(),
        // The model decides whether to call a tool; the request never forces
        // one, so a provider that admits no tools still has no tool call to
        // withhold or fabricate.
        require_tool_call: false,
        dispatch: Some(context.binding.dispatch_authority()),
    };
    let provider_call =
        reservation.scoped(crate::integrations::retry::with_provider_retry_execution(
            deadline_budget,
            context.input.state.llm_gateway.generate_with_tools(request),
        ));
    let response = match tokio::time::timeout(deadline_budget, provider_call).await {
        Ok(Ok(response)) => response,
        Ok(Err(error)) => {
            fail_provider_call(&mut reservation).await;
            log_agent_iteration_provider_error(context, iteration, &error);
            return Err(agent_loop_failure(
                state,
                context,
                error.context("MCP-backed assistant agent LLM call failed"),
                AgentStopReason::ProviderError,
            ));
        }
        Err(_) => {
            return Err(agent_loop_failure(
                state,
                context,
                QueryServiceError::DeadlineExceeded,
                AgentStopReason::Deadline,
            ));
        }
    };
    let provider_call = complete_attributed_provider_call(
        &attribution,
        &mut reservation,
        response.usage_json.clone(),
    )
    .await
    .map_err(|error| agent_loop_failure(state, context, error, AgentStopReason::ProviderError))?;
    state.provider_calls.push(provider_call);
    merge_usage_into(&mut state.usage_json, &response.usage_json);
    if response.completion_status == crate::integrations::llm::ChatCompletionStatus::Refused {
        return Err(agent_loop_failure(
            state,
            context,
            QueryServiceError::Provider(
                crate::shared::provider_failure::ProviderFailure::request_rejected(
                    "provider refused the assistant turn",
                ),
            ),
            AgentStopReason::ProviderError,
        ));
    }
    if response.completion_status == crate::integrations::llm::ChatCompletionStatus::Truncated {
        return Err(agent_loop_failure(
            state,
            context,
            ProviderCallError::protocol("provider truncated the assistant turn"),
            AgentStopReason::ProviderError,
        ));
    }
    let duration_ms = started.elapsed().as_millis().try_into().unwrap_or(u64::MAX);
    Ok((response, duration_ms))
}

fn log_agent_iteration_provider_error(
    context: &McpAgentLoopContext<'_>,
    iteration: usize,
    error: &anyhow::Error,
) {
    tracing::warn!(
        provider = %context.binding.provider_kind,
        model = %context.binding.model_name,
        iteration,
        max_output_tokens_override = ?context.binding.max_output_tokens_override,
        error = %error,
        "MCP-backed assistant agent provider call failed"
    );
}

pub(super) fn emit_model_request_activity(context: &McpAgentLoopContext<'_>, iteration: usize) {
    emit_activity(
        &context.input.activity_tx,
        AgentLoopActivityEvent::ModelRequest {
            iteration,
            provider_kind: context.binding.provider_kind.clone(),
            model_name: context.binding.model_name.clone(),
        },
    );
}

pub(super) fn agent_loop_failure(
    state: &McpAgentLoopState,
    context: &McpAgentLoopContext<'_>,
    error: impl Into<QueryServiceError>,
    stop_reason: AgentStopReason,
) -> AgentTurnFailure {
    AgentTurnFailure::with_loop(
        error,
        state.provider_calls.clone(),
        state.debug_iterations.clone(),
        agent_loop_metadata(
            context.iteration_cap,
            context.input.deadline,
            stop_reason,
            state.total_tool_call_count,
        ),
    )
}

pub(super) fn handle_agent_final_response(
    context: &McpAgentLoopContext<'_>,
    state: &mut McpAgentLoopState,
    iteration: usize,
    iteration_response: AgentIterationResponse,
) -> Result<AgentIterationControl, Box<AgentTurnFailure>> {
    let answer = iteration_response.response.output_text.trim().to_string();
    emit_model_response_activity(context, iteration, 0, !answer.is_empty());
    if answer.is_empty() {
        return Err(Box::new(agent_loop_failure(
            state,
            context,
            ProviderCallError::protocol("assistant agent returned an empty final answer"),
            AgentStopReason::ProviderError,
        )));
    }
    state.debug_iterations.push(LlmIterationDebug {
        iteration,
        provider_kind: context.binding.provider_kind.clone(),
        model_name: context.binding.model_name.clone(),
        request_messages: iteration_response.request_messages,
        response_text: Some(answer.clone()),
        response_tool_calls: Vec::new(),
        usage: iteration_response.response.usage_json,
        duration_ms: Some(iteration_response.model_call_duration_ms),
        child_runtime_execution_ids: Vec::new(),
        child_query_execution_ids: Vec::new(),
    });
    let stop_reason = final_answer_stop_reason(state.no_progress_force_final);
    Ok(AgentIterationControl::Complete(Box::new(state.take_result(context, answer, stop_reason))))
}

pub(super) fn emit_model_response_activity(
    context: &McpAgentLoopContext<'_>,
    iteration: usize,
    tool_call_count: usize,
    has_final_answer: bool,
) {
    emit_activity(
        &context.input.activity_tx,
        AgentLoopActivityEvent::ModelResponse {
            iteration,
            provider_kind: context.binding.provider_kind.clone(),
            model_name: context.binding.model_name.clone(),
            tool_call_count,
            has_final_answer,
        },
    );
}

pub(super) async fn handle_agent_tool_response(
    context: &McpAgentLoopContext<'_>,
    state: &mut McpAgentLoopState,
    iteration: usize,
    iteration_response: AgentIterationResponse,
) -> Result<AgentIterationControl, Box<AgentTurnFailure>> {
    let tool_calls = iteration_response.response.tool_calls.clone();
    emit_model_response_activity(context, iteration, tool_calls.len(), false);
    push_agent_tool_request_message(state, &iteration_response.response, &tool_calls);
    let outcomes = execute_tool_calls(
        context.input.clone(),
        AgentToolDispatch {
            iteration,
            tool_calls: &tool_calls,
            max_parallel_actions: context.max_parallel_actions,
            deadline_started: context.deadline_started,
            allowed_tool_names: &context.allowed_tool_names,
        },
        &mut state.seen_effective_tool_payloads,
    )
    .await;
    state.total_tool_call_count = state.total_tool_call_count.saturating_add(tool_calls.len());
    let terminal_financial_failure = terminal_financial_tool_failure(&tool_calls, &outcomes);
    let child_admissions = child_evidence_admissions(context, state, &outcomes).await;
    let observed = observe_agent_tool_outcomes(
        state,
        ObservedIterationTools {
            tool_calls: &tool_calls,
            outcomes: &outcomes,
            child_admissions: &child_admissions,
        },
    );
    observe_model_tool_validation_outcomes(context, state, iteration, &tool_calls, &outcomes);
    state.debug_iterations.push(LlmIterationDebug {
        iteration,
        provider_kind: context.binding.provider_kind.clone(),
        model_name: context.binding.model_name.clone(),
        request_messages: iteration_response.request_messages,
        response_text: (!iteration_response.response.output_text.trim().is_empty())
            .then(|| iteration_response.response.output_text.trim().to_string()),
        response_tool_calls: observed.response_tool_calls,
        usage: iteration_response.response.usage_json,
        duration_ms: Some(iteration_response.model_call_duration_ms),
        child_runtime_execution_ids: observed.child_runtime_execution_ids,
        child_query_execution_ids: observed.child_query_execution_ids,
    });
    if let Some(failure) = terminal_financial_failure {
        state.last_tool_failure = Some(failure);
        return Ok(AgentIterationControl::Stop(AgentStopReason::ToolError));
    }
    update_agent_no_progress(context, state, iteration, observed.iteration_made_progress);
    Ok(AgentIterationControl::Continue)
}

pub(super) fn push_agent_tool_request_message(
    state: &mut McpAgentLoopState,
    response: &ToolUseResponse,
    tool_calls: &[ChatToolCall],
) {
    state.messages.push(ChatMessage {
        role: "assistant".to_string(),
        content: (!response.output_text.trim().is_empty())
            .then(|| response.output_text.trim().to_string()),
        reasoning_content: response.reasoning_content.clone(),
        responses_replay: response.responses_replay.clone(),
        tool_calls: tool_calls.to_vec(),
        tool_call_id: None,
        name: None,
    });
}

pub(super) struct ObservedAgentToolOutcomes {
    pub(super) response_tool_calls: Vec<ResponseToolCallDebug>,
    pub(super) child_runtime_execution_ids: Vec<Uuid>,
    pub(super) child_query_execution_ids: Vec<Uuid>,
    pub(super) iteration_made_progress: bool,
}

/// Per-outcome decision for a child `grounded_answer` result. `Admitted` means
/// its canonical sources entered the parent evidence budget and manifest;
/// `Refused` means no source from the child may enter any model-visible
/// accumulator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ChildEvidenceAdmission {
    NotApplicable,
    Admitted,
    Refused(ChildEvidenceRefusal),
}

/// Why a child outcome stayed out of the parent manifest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ChildEvidenceRefusal {
    /// Missing, cross-scope, stale or unreadable child data.
    UnverifiableChild,
    /// Current same-scope child whose canonical sources cannot be presented to
    /// the parent model.
    InadmissibleSources,
}

pub(super) async fn child_evidence_admissions(
    context: &McpAgentLoopContext<'_>,
    state: &mut McpAgentLoopState,
    outcomes: &[ToolExecutionOutcome],
) -> Vec<ChildEvidenceAdmission> {
    let mut admissions = Vec::with_capacity(outcomes.len());
    for outcome in outcomes {
        let admission = if outcome.child_query_execution_ids.is_empty() {
            ChildEvidenceAdmission::NotApplicable
        } else {
            admit_child_evidence(context, state, outcome).await
        };
        admissions.push(admission);
    }
    admissions
}

/// All-or-nothing child evidence admission. A trial copy of the budget and
/// manifest is used so no partial child source is charged when the outcome is
/// ultimately refused, and nothing is committed unless every source fits.
async fn admit_child_evidence(
    context: &McpAgentLoopContext<'_>,
    state: &mut McpAgentLoopState,
    outcome: &ToolExecutionOutcome,
) -> ChildEvidenceAdmission {
    let mut trial_budget = state.evidence_budget.clone();
    let mut trial_manifest = state.evidence_manifest.clone();
    for child_id in &outcome.child_query_execution_ids {
        let Ok(Some(child)) = query_repository::get_execution_scope_by_id(
            &context.input.state.persistence.postgres,
            *child_id,
        )
        .await
        else {
            state.evidence_selection_bounded = true;
            return ChildEvidenceAdmission::Refused(ChildEvidenceRefusal::UnverifiableChild);
        };
        if child.workspace_id != context.input.execution_context.workspace_id
            || child.library_id != context.input.library_id
        {
            state.evidence_selection_bounded = true;
            return ChildEvidenceAdmission::Refused(ChildEvidenceRefusal::UnverifiableChild);
        }
        let current = query_result_cache_repository::execution_sources_are_current(
            &context.input.state.persistence.postgres,
            *child_id,
            child.workspace_id,
            child.library_id,
        )
        .await
        .ok();
        let Ok(Some(bundle)) =
            context.input.state.context_store.get_bundle_by_query_execution(*child_id).await
        else {
            state.evidence_selection_bounded = true;
            return ChildEvidenceAdmission::Refused(ChildEvidenceRefusal::UnverifiableChild);
        };
        let Ok(Some(report)) = persisted_semantic_verification(&bundle.candidate_summary) else {
            state.evidence_selection_bounded = true;
            return ChildEvidenceAdmission::Refused(ChildEvidenceRefusal::UnverifiableChild);
        };
        if child_source_evidence_gate(Some(&report), current).is_none() {
            state.evidence_selection_bounded = true;
            return ChildEvidenceAdmission::Refused(ChildEvidenceRefusal::UnverifiableChild);
        }
        match admit_child_report_sources(&mut trial_budget, &mut trial_manifest, &report) {
            ChildReportAdmission::Admitted => {}
            ChildReportAdmission::InvalidSource => {
                state.evidence_selection_bounded = true;
                return ChildEvidenceAdmission::Refused(ChildEvidenceRefusal::UnverifiableChild);
            }
            ChildReportAdmission::InadmissiblePresentation => {
                state.evidence_selection_bounded = true;
                return ChildEvidenceAdmission::Refused(ChildEvidenceRefusal::InadmissibleSources);
            }
        }
    }
    state.evidence_budget = trial_budget;
    state.evidence_manifest = trial_manifest;
    ChildEvidenceAdmission::Admitted
}

/// Typed gate for child evidence: currentness must be explicitly true and the
/// report must carry at least one source. Missing/uncheckable reports never
/// pass to the manifest or a model-visible accumulator.
pub(super) fn child_source_evidence_gate(
    report: Option<&SemanticVerificationReport>,
    sources_current: Option<bool>,
) -> Option<&SemanticVerificationReport> {
    if sources_current != Some(true) {
        return None;
    }
    report.filter(|report| !report.sources.is_empty())
}

/// Outcome of one trial admission. The caller owns the trial copies, so a
/// rejection leaves no partial charge in the parent budget or manifest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ChildReportAdmission {
    Admitted,
    /// Source identity or text cannot be trusted, including a duplicate that
    /// contradicts an already admitted chunk.
    InvalidSource,
    /// A canonical current source that cannot be presented to the parent model:
    /// a non-chunk locator or the parent byte budget.
    InadmissiblePresentation,
}

pub(super) fn admit_child_report_sources(
    budget: &mut EvidenceBudget,
    manifest: &mut AgentEvidenceManifest,
    report: &SemanticVerificationReport,
) -> ChildReportAdmission {
    if report.sources.is_empty() {
        return ChildReportAdmission::InvalidSource;
    }
    let mut presentation = ChildReportAdmission::Admitted;
    for source in &report.sources {
        if source.text.trim().is_empty()
            || source.document_id.is_nil()
            || source.document_revision_id.is_nil()
        {
            return ChildReportAdmission::InvalidSource;
        }
        let SemanticSourceLocator::Chunk { chunk_id } = &source.locator else {
            presentation = ChildReportAdmission::InadmissiblePresentation;
            continue;
        };
        if chunk_id.is_nil() {
            return ChildReportAdmission::InvalidSource;
        }
        match budget.try_admit_chunk(*chunk_id, agent_source_evidence_bytes(&source.text)) {
            EvidenceAdmission::Retained => {
                manifest.push_source(AdmittedAgentSource {
                    chunk_id: *chunk_id,
                    document_id: source.document_id,
                    document_revision_id: source.document_revision_id,
                    text: source.text.clone(),
                });
            }
            EvidenceAdmission::Duplicate => {
                if !manifest.sources.iter().any(|admitted| {
                    admitted.chunk_id == *chunk_id
                        && admitted.document_id == source.document_id
                        && admitted.document_revision_id == source.document_revision_id
                        && admitted.text == source.text
                }) {
                    return ChildReportAdmission::InvalidSource;
                }
            }
            EvidenceAdmission::OverBudget => {
                presentation = ChildReportAdmission::InadmissiblePresentation;
            }
        }
    }
    presentation
}

/// One agent iteration's tool calls, the outcomes they produced and the child
/// evidence admission decided for each.
pub(super) struct ObservedIterationTools<'a> {
    pub(super) tool_calls: &'a [ChatToolCall],
    pub(super) outcomes: &'a [ToolExecutionOutcome],
    pub(super) child_admissions: &'a [ChildEvidenceAdmission],
}

pub(super) fn observe_agent_tool_outcomes(
    state: &mut McpAgentLoopState,
    tools: ObservedIterationTools<'_>,
) -> ObservedAgentToolOutcomes {
    let ObservedIterationTools { tool_calls, outcomes, child_admissions } = tools;
    let mut observed = ObservedAgentToolOutcomes {
        response_tool_calls: Vec::with_capacity(tool_calls.len()),
        child_runtime_execution_ids: Vec::new(),
        child_query_execution_ids: Vec::new(),
        iteration_made_progress: false,
    };
    for ((call, outcome), admission) in
        tool_calls.iter().zip(outcomes).zip(child_admissions.iter().copied())
    {
        observe_agent_tool_outcome(
            state,
            ObservedToolCall { call, outcome, child_admission: admission },
            &mut observed,
        );
    }
    observed
}

/// One model tool call paired with the outcome it produced, as observed by
/// [`observe_agent_tool_outcome`].
pub(super) struct ObservedToolCall<'a> {
    pub(super) call: &'a ChatToolCall,
    pub(super) outcome: &'a ToolExecutionOutcome,
    pub(super) child_admission: ChildEvidenceAdmission,
}

pub(super) fn observe_agent_tool_outcome(
    state: &mut McpAgentLoopState,
    tool_call: ObservedToolCall<'_>,
    observed: &mut ObservedAgentToolOutcomes,
) {
    let refused = matches!(tool_call.child_admission, ChildEvidenceAdmission::Refused(_));
    let child_admitted = matches!(tool_call.child_admission, ChildEvidenceAdmission::Admitted);
    let admitted = if refused { false } else { admit_tool_evidence(state, &tool_call) };
    let ObservedToolCall { call, outcome, .. } = tool_call;
    if child_admitted && admitted && !outcome.is_error {
        for id in &outcome.child_query_execution_ids {
            if !state.child_query_execution_ids.contains(id) {
                state.child_query_execution_ids.push(*id);
                observed.child_query_execution_ids.push(*id);
            }
        }
    }
    if !refused && !outcome.is_replay {
        observed
            .child_runtime_execution_ids
            .extend(outcome.child_runtime_execution_ids.iter().copied());
    }
    let retained = if refused || !admitted {
        false
    } else if !outcome.is_error {
        state.successful_tool_call_count = state.successful_tool_call_count.saturating_add(1);
        observed.iteration_made_progress |= !outcome.is_replay;
        state.last_tool_failure = None;
        true
    } else {
        state.last_tool_failure =
            tool_failure_classification_from_result_json(&call.name, outcome.result_json.as_ref());
        true
    };
    observed.response_tool_calls.push(ResponseToolCallDebug {
        id: call.id.clone(),
        name: call.name.clone(),
        arguments_json: outcome
            .arguments_json
            .clone()
            .unwrap_or_else(|| call.arguments_json.clone()),
        requested_arguments_json: outcome.requested_arguments_json.clone(),
        result_text: outcome.result_text.clone(),
        result_json: outcome.result_json.clone(),
        is_error: outcome.is_error,
        duration_ms: Some(outcome.duration_ms),
    });
    state.messages.push(ChatMessage::tool_result(
        call.id.clone(),
        call.name.clone(),
        admitted_tool_message(outcome, retained),
    ));
}

/// Admit the tool result's typed grounding evidence. A result that cannot be
/// admitted as verified evidence is withheld from the model-visible result.
fn admit_tool_evidence(state: &mut McpAgentLoopState, tool_call: &ObservedToolCall<'_>) -> bool {
    if !admit_tool_grounding(
        &mut state.assistant_grounding,
        &mut state.evidence_budget,
        tool_call.outcome,
    ) {
        state.evidence_selection_bounded |= !tool_call.outcome.document_references.is_empty();
        return false;
    }
    true
}

pub(super) fn update_agent_no_progress(
    context: &McpAgentLoopContext<'_>,
    state: &mut McpAgentLoopState,
    iteration: usize,
    iteration_made_progress: bool,
) {
    let force_final;
    (state.no_progress_iterations, force_final) =
        next_no_progress_state(state.no_progress_iterations, iteration_made_progress);
    if !force_final {
        return;
    }
    tracing::warn!(
        request_id = context.input.request_id,
        library_id = %context.input.library_id,
        iteration,
        no_progress_iterations = state.no_progress_iterations,
        "query.agent_loop.no_progress_forced_final"
    );
    state.no_progress_force_final = true;
}
