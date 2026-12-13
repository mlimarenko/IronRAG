use super::*;

/// Build the LLM-facing tool definitions from the MCP
/// descriptors. MCP JSON-RPC and in-process UI agent calls therefore
/// share one schema source of truth, and — given the same
/// [`ToolVisibilityCapabilities`] — the same visible tool set. This is
/// what keeps the UI agent at 1:1 tool parity with external MCP clients,
/// including `view_document_image` when the running agent model is
/// vision-capable.
pub(crate) fn answer_surface_tool_defs(
    auth: &AuthContext,
    capabilities: ToolVisibilityCapabilities,
) -> Result<Vec<ChatToolDef>, tools::McpToolContractError> {
    let contract =
        tools::visible_tool_contract_with_capabilities(auth, McpToolSurface::Answer, capabilities)?;
    tracing::info!(
        tool_contract_hash = %contract.hash,
        tool_count = contract.descriptors.len(),
        vision_available = capabilities.agent_vision_available,
        "assistant tool catalog resolved"
    );
    Ok(contract
        .descriptors
        .into_iter()
        .map(|descriptor| ChatToolDef {
            name: descriptor.name.to_string(),
            description: descriptor.description.to_string(),
            parameters: descriptor.input_schema,
        })
        .collect())
}

/// Run the web UI assistant over the answer MCP surface.
///
/// Every iteration is a real model request over the same authorized MCP
/// catalogue an external agent sees. The model selects its knowledge calls and
/// writes the final answer; no runtime-owned call, required-tool retry or tool-result
/// passthrough stands in for it. A guard that forbids the request shape fails
/// closed at provider admission, exactly as for any other guarded send.
pub(crate) async fn run_mcp_tool_agent_turn(
    input: McpToolAgentTurnInput<'_>,
) -> Result<AgentTurnResult, AgentTurnFailure> {
    let context = initialize_mcp_agent_loop(input).await?;
    let deadline = context.input.deadline;
    Box::pin(crate::integrations::retry::with_provider_retry_execution(
        deadline,
        run_initialized_mcp_tool_agent_turn(context),
    ))
    .await
}

async fn run_initialized_mcp_tool_agent_turn(
    context: McpAgentLoopContext<'_>,
) -> Result<AgentTurnResult, AgentTurnFailure> {
    let mut state = McpAgentLoopState::new(&context);
    for iteration in 1..=context.iteration_cap {
        match run_mcp_agent_iteration(&context, &mut state, iteration)
            .await
            .map_err(|failure| *failure)?
        {
            AgentIterationControl::Continue => {}
            AgentIterationControl::Stop(reason) => {
                state.stopped_reason = reason;
                break;
            }
            AgentIterationControl::Complete(result) => return Ok(*result),
        }
    }
    finish_mcp_agent_loop(&context, state).map_err(|failure| *failure)
}

pub(super) struct McpAgentLoopContext<'a> {
    pub(super) input: McpToolAgentTurnInput<'a>,
    pub(super) binding: ResolvedRuntimeBinding,
    pub(super) tool_defs: Vec<ChatToolDef>,
    pub(super) allowed_tool_names: BTreeSet<String>,
    pub(super) iteration_cap: usize,
    pub(super) max_parallel_actions: usize,
    pub(super) deadline_started: Instant,
}

pub(super) struct McpAgentLoopState {
    pub(super) messages: Vec<ChatMessage>,
    pub(super) usage_json: Value,
    pub(super) provider_calls: Vec<QueryProviderCall>,
    pub(super) debug_iterations: Vec<LlmIterationDebug>,
    pub(super) total_tool_call_count: usize,
    pub(super) successful_tool_call_count: usize,
    pub(super) seen_effective_tool_payloads: BTreeMap<String, EffectiveToolPayloadEntry>,
    pub(super) assistant_grounding: AssistantGroundingEvidence,
    pub(super) evidence_manifest: AgentEvidenceManifest,
    pub(super) evidence_budget:
        crate::services::query::execution::semantic_verification::EvidenceBudget,
    pub(super) evidence_selection_bounded: bool,
    pub(super) child_query_execution_ids: Vec<Uuid>,
    pub(super) stopped_reason: AgentStopReason,
    pub(super) no_progress_iterations: usize,
    pub(super) no_progress_force_final: bool,
    /// Classification of the most recent tool-call failure the tool surface
    /// itself produced: a known retryable transient condition, or a trusted
    /// terminal financial refusal from the built-in `grounded_answer` tool.
    /// A later successful tool call clears it. Consulted only when the loop
    /// ends without a final answer, so the terminal failure preserves this
    /// classification instead of collapsing to a generic internal error and
    /// losing the retryable or financial signal.
    pub(super) last_tool_failure: Option<ToolFailureClassification>,
    /// Redacted argument-shape detail for the most recent model-generated MCP
    /// validation error. It is cleared by a later successful model tool call
    /// and used only if the bounded loop exhausts without an answer.
    pub(super) last_model_tool_validation_failure: Option<ModelToolValidationFailure>,
}

/// A tool-call failure the tool surface already classified, carried through to
/// `terminal_agent_loop_failure` so the overall turn failure can be reported
/// with the same classification instead of an opaque internal error. Only the
/// known retryable kinds and the trusted terminal financial kinds defined by
/// `static_retryable_tool_error_kind` / `static_terminal_tool_error_kind` reach
/// this struct; the two lists stay disjoint, so a terminal financial kind can
/// never be mistaken for a retryable one.
#[derive(Debug, Clone)]
pub(super) struct ToolFailureClassification {
    pub(super) kind: &'static str,
    pub(super) message: String,
}

impl McpAgentLoopState {
    pub(super) fn new(context: &McpAgentLoopContext<'_>) -> Self {
        let input = &context.input;
        let mut messages = Vec::with_capacity(
            input
                .conversation_history
                .len()
                .saturating_add(input.follow_up_context_messages.len())
                .saturating_add(context.iteration_cap * 3 + 2),
        );
        messages.push(ChatMessage::system(super::super::assistant_prompt::render(
            input.library_ref,
            None,
        )));
        messages.extend(compact_agent_prompt_history(input.conversation_history));
        messages.push(ChatMessage::user(input.user_question.to_string()));
        messages.extend(input.follow_up_context_messages.iter().cloned());
        Self {
            messages,
            usage_json: serde_json::json!({}),
            provider_calls: Vec::new(),
            debug_iterations: Vec::new(),
            total_tool_call_count: 0,
            successful_tool_call_count: 0,
            seen_effective_tool_payloads: BTreeMap::new(),
            assistant_grounding: AssistantGroundingEvidence::default(),
            evidence_manifest: input.prior_evidence_manifest.clone(),
            evidence_budget:
                crate::services::query::execution::semantic_verification::EvidenceBudget::from_agent_sources(
                    &input.prior_evidence_manifest.sources,
                ),
            evidence_selection_bounded: input.prior_evidence_manifest.selection_bounded,
            child_query_execution_ids: Vec::new(),
            stopped_reason: AgentStopReason::IterationCap,
            no_progress_iterations: 0,
            no_progress_force_final: false,
            last_tool_failure: None,
            last_model_tool_validation_failure: None,
        }
    }

    /// Minimal real state for observation-boundary tests; no provider or
    /// context fixture is needed because the accumulator owner is pure state.
    #[cfg(test)]
    pub(super) fn for_tests() -> Self {
        Self {
            messages: Vec::new(),
            usage_json: serde_json::json!({}),
            provider_calls: Vec::new(),
            debug_iterations: Vec::new(),
            total_tool_call_count: 0,
            successful_tool_call_count: 0,
            seen_effective_tool_payloads: BTreeMap::new(),
            assistant_grounding: AssistantGroundingEvidence::default(),
            evidence_manifest: AgentEvidenceManifest::default(),
            evidence_budget:
                crate::services::query::execution::semantic_verification::EvidenceBudget::new(),
            evidence_selection_bounded: false,
            child_query_execution_ids: Vec::new(),
            stopped_reason: AgentStopReason::IterationCap,
            no_progress_iterations: 0,
            no_progress_force_final: false,
            last_tool_failure: None,
            last_model_tool_validation_failure: None,
        }
    }

    pub(super) fn take_result(
        &mut self,
        context: &McpAgentLoopContext<'_>,
        answer: String,
        stopped_reason: AgentStopReason,
    ) -> AgentTurnResult {
        AgentTurnResult {
            answer,
            usage_json: std::mem::replace(&mut self.usage_json, serde_json::json!({})),
            provider_calls: std::mem::take(&mut self.provider_calls),
            assistant_grounding: std::mem::take(&mut self.assistant_grounding),
            evidence_manifest: std::mem::take(&mut self.evidence_manifest),
            evidence_selection_bounded: self
                .evidence_selection_bounded
                .then(|| self.evidence_budget.measurement()),
            child_query_execution_ids: std::mem::take(&mut self.child_query_execution_ids),
            debug_iterations: std::mem::take(&mut self.debug_iterations),
            agent_loop: Some(agent_loop_metadata(
                context.iteration_cap,
                context.input.deadline,
                stopped_reason,
                self.total_tool_call_count,
            )),
        }
    }
}

pub(super) async fn initialize_mcp_agent_loop(
    input: McpToolAgentTurnInput<'_>,
) -> Result<McpAgentLoopContext<'_>, AgentTurnFailure> {
    let binding = input
        .state
        .application_services
        .ai_catalog
        .resolve_active_runtime_binding(input.state, input.library_id, AiBindingPurpose::Agent)
        .await
        .map_err(AgentTurnFailure::empty)?
        .ok_or_else(|| missing_agent_binding(input.library_id))?;
    let agent_vision_available = resolve_agent_vision_available(&input, &binding).await;
    let tool_defs =
        answer_surface_tool_defs(input.auth, ToolVisibilityCapabilities { agent_vision_available })
            .map_err(|error| AgentTurnFailure::empty(anyhow::Error::new(error)))?;
    if let Some(failure) = validate_agent_tool_definitions(&tool_defs) {
        return Err(failure);
    }
    let allowed_tool_names = tool_defs.iter().map(|tool| tool.name.clone()).collect();
    Ok(McpAgentLoopContext {
        iteration_cap: input.iteration_cap.max(1),
        max_parallel_actions: input.max_parallel_actions.max(1),
        input,
        binding,
        tool_defs,
        allowed_tool_names,
        deadline_started: Instant::now(),
    })
}

pub(super) fn missing_agent_binding(library_id: Uuid) -> AgentTurnFailure {
    AgentTurnFailure::empty(QueryServiceError::BindingNotConfigured {
        message: format!("no active agent binding configured for library {library_id}"),
    })
}

pub(super) async fn resolve_agent_vision_available(
    input: &McpToolAgentTurnInput<'_>,
    binding: &ResolvedRuntimeBinding,
) -> bool {
    input
        .state
        .application_services
        .ai_catalog
        .get_model_catalog(input.state, binding.model_catalog_id)
        .await
        .is_ok_and(|model| model.allowed_binding_purposes.contains(&AiBindingPurpose::ExtractText))
}

pub(super) fn validate_agent_tool_definitions(
    tool_defs: &[ChatToolDef],
) -> Option<AgentTurnFailure> {
    if tool_defs.is_empty() {
        return Some(AgentTurnFailure::empty(QueryServiceError::StateConflict {
            message: "no MCP answer tools are visible for the current caller".to_string(),
        }));
    }
    None
}

pub(super) enum AgentIterationControl {
    Continue,
    Stop(AgentStopReason),
    Complete(Box<AgentTurnResult>),
}

pub(super) struct AgentIterationPlan {
    pub(super) deadline_budget: Duration,
    pub(super) tools_for_iteration: Vec<ChatToolDef>,
    pub(super) request_messages: Vec<ChatMessage>,
}

pub(super) struct AgentIterationResponse {
    pub(super) response: ToolUseResponse,
    pub(super) request_messages: Vec<ChatMessage>,
    pub(super) model_call_duration_ms: u64,
}

pub(super) async fn run_mcp_agent_iteration(
    context: &McpAgentLoopContext<'_>,
    state: &mut McpAgentLoopState,
    iteration: usize,
) -> Result<AgentIterationControl, Box<AgentTurnFailure>> {
    let plan = match prepare_agent_iteration(
        deadline_remaining(context.deadline_started, context.input.deadline),
        &context.tool_defs,
        &state.messages,
        iteration,
        context.iteration_cap,
        state.no_progress_force_final,
    ) {
        Ok(plan) => plan,
        Err(reason) => return Ok(AgentIterationControl::Stop(reason)),
    };
    let iteration_response =
        request_agent_iteration(context, state, iteration, &plan).await.map_err(Box::new)?;
    if plan.tools_for_iteration.is_empty() {
        // The final-answer step advertises no tools. A response that carries
        // nothing but tool calls ignored that surface: fail closed with a typed
        // protocol error instead of dispatching unrequested tools or making a
        // hidden follow-up request.
        if final_step_tool_only_response_is_a_protocol_failure(&iteration_response.response) {
            return Err(Box::new(agent_loop_failure(
                state,
                context,
                ProviderCallError::protocol(
                    "assistant agent requested tools when none were advertised",
                ),
                AgentStopReason::ProviderError,
            )));
        }
        if !iteration_response.response.tool_calls.is_empty() {
            tracing::warn!(
                request_id = context.input.request_id,
                library_id = %context.input.library_id,
                iteration,
                tool_call_count = iteration_response.response.tool_calls.len(),
                "assistant agent returned tools alongside its final answer; using the answer text"
            );
        }
        return handle_agent_final_response(context, state, iteration, iteration_response);
    }
    if iteration_response.response.tool_calls.is_empty() {
        return handle_agent_final_response(context, state, iteration, iteration_response);
    }
    handle_agent_tool_response(context, state, iteration, iteration_response).await
}

/// A step that advertises no tools must produce the model's final answer. Tool
/// calls in its response cannot be dispatched; when they are the whole response
/// the turn fails closed rather than running them or re-requesting an answer.
/// Text alongside them is still the model's chosen final answer.
pub(super) fn final_step_tool_only_response_is_a_protocol_failure(
    response: &ToolUseResponse,
) -> bool {
    response.output_text.trim().is_empty() && !response.tool_calls.is_empty()
}

/// Plan one model request: the bounded deadline for this call, whether tools
/// are still available, and the transcript the model sees. Nothing here
/// selects a tool or a follow-up call on the model's behalf.
pub(super) fn prepare_agent_iteration(
    deadline_budget: Option<Duration>,
    tool_defs: &[ChatToolDef],
    messages: &[ChatMessage],
    iteration: usize,
    iteration_cap: usize,
    no_progress_force_final: bool,
) -> Result<AgentIterationPlan, AgentStopReason> {
    let deadline_budget = deadline_budget.ok_or(AgentStopReason::Deadline)?;
    let force_final_answer = iteration >= iteration_cap || no_progress_force_final;
    Ok(AgentIterationPlan {
        deadline_budget,
        tools_for_iteration: tool_defs_for_agent_iteration(tool_defs, force_final_answer),
        request_messages: final_answer_request_messages(messages, force_final_answer),
    })
}

pub(super) async fn request_agent_iteration(
    context: &McpAgentLoopContext<'_>,
    state: &mut McpAgentLoopState,
    iteration: usize,
    plan: &AgentIterationPlan,
) -> Result<AgentIterationResponse, AgentTurnFailure> {
    let (response, duration_ms) = request_agent_model_response(
        context,
        state,
        iteration,
        plan.deadline_budget,
        AgentModelRequest {
            messages: plan.request_messages.clone(),
            tools: plan.tools_for_iteration.clone(),
        },
    )
    .await?;
    Ok(AgentIterationResponse {
        response,
        request_messages: plan.request_messages.clone(),
        model_call_duration_ms: duration_ms,
    })
}
