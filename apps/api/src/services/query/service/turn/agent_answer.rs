use super::*;

pub(super) struct AgentAnswerStageInput<'a> {
    pub(super) state: &'a AppState,
    pub(super) auth: &'a AuthContext,
    pub(super) library: &'a CatalogLibrary,
    pub(super) library_ref: &'a str,
    pub(super) content_text: &'a str,
    pub(super) conversation: &'a query_repository::QueryConversationRow,
    pub(super) conversation_context: &'a ConversationRuntimeContext,
    pub(super) request_turn: &'a query_repository::QueryTurnRow,
    pub(super) execution: &'a query_repository::QueryExecutionRow,
    pub(super) execution_context_bundle_id: Uuid,
    pub(super) provider_execution_context: QueryProviderExecutionContext,
    pub(super) prior_grounded_answer_context: &'a PriorGroundedAnswerContext,
    pub(super) agent_conversation_history: &'a [crate::integrations::llm::ChatMessage],
    pub(super) agent_grounded_answer_tool_history: &'a [ExternalConversationTurn],
    pub(super) agent_request_id: &'a str,
    pub(super) activity_tx: Option<Sender<AgentLoopActivityEvent>>,
    pub(super) top_k: usize,
    pub(super) runtime_session: &'a mut RuntimeExecutionSession,
}

pub(super) async fn execute_agent_answer_stages(
    mut input: AgentAnswerStageInput<'_>,
) -> RuntimeTerminalOutcome<QueryAnswerTaskSuccess, QueryAnswerTaskFailure> {
    if let Err(failure) = begin_agent_answer_stage(&mut input).await {
        return *failure;
    }
    let answer_started = Timestamp::now();
    match run_mcp_tool_agent_turn(agent_turn_input(&input)).await {
        Ok(agent_result) => {
            Box::pin(complete_agent_answer_stage(&mut input, agent_result, answer_started)).await
        }
        Err(agent_failure) => {
            fail_agent_answer_stage(&mut input, agent_failure, answer_started).await
        }
    }
}

fn agent_turn_input<'a>(input: &'a AgentAnswerStageInput<'a>) -> McpToolAgentTurnInput<'a> {
    McpToolAgentTurnInput {
        state: input.state,
        execution_context: input.provider_execution_context,
        auth: input.auth,
        library_id: input.library.id,
        library_ref: input.library_ref,
        user_question: input.content_text,
        contextual_follow_up: input.conversation_context.has_prior_conversation,
        conversation_history: input.agent_conversation_history,
        follow_up_context_messages: &input.prior_grounded_answer_context.messages,
        prior_evidence_manifest: &input.prior_grounded_answer_context.manifest,
        grounded_answer_tool_history: input.agent_grounded_answer_tool_history,
        request_id: input.agent_request_id,
        grounded_answer_top_k: input.top_k,
        iteration_cap: ui_agent_iteration_cap(),
        max_parallel_actions: usize::from(QueryAnswerTask::spec().max_parallel_actions),
        deadline: Duration::from_millis(ASSISTANT_AGENT_LOOP_DEADLINE_MS),
        activity_tx: input.activity_tx.clone(),
    }
}

// The `Err` variant is itself the terminal outcome; boxing it here (rather
// than in the generic `RuntimeTerminalOutcome` used across the runtime layer)
// keeps `clippy::result_large_err` quiet without changing the serialized
// `utoipa::ToSchema` shape of that protocol type.
async fn begin_agent_answer_stage(
    input: &mut AgentAnswerStageInput<'_>,
) -> Result<(), Box<RuntimeTerminalOutcome<QueryAnswerTaskSuccess, QueryAnswerTaskFailure>>> {
    let Err(failure) = begin_query_runtime_stage(
        input.state.agent_runtime.executor(),
        input.runtime_session,
        RuntimeStageKind::Answer,
    )
    .await
    else {
        return Ok(());
    };
    record_query_runtime_stage(
        input.state.agent_runtime.executor(),
        input.runtime_session,
        RuntimeStageKind::Answer,
        false,
        Some(&failure),
        None,
    );
    Err(Box::new(make_query_terminal_failure_outcome(failure)))
}

async fn complete_agent_answer_stage(
    input: &mut AgentAnswerStageInput<'_>,
    mut agent_result: AgentTurnResult,
    answer_started: ironrag_contracts::Timestamp,
) -> RuntimeTerminalOutcome<QueryAnswerTaskSuccess, QueryAnswerTaskFailure> {
    record_query_runtime_stage(
        input.state.agent_runtime.executor(),
        input.runtime_session,
        RuntimeStageKind::Answer,
        false,
        None,
        Some(answer_started),
    );
    // Retain the already-paid agent transcript before verification can block or
    // be cancelled. It is not yet a finalized public answer.
    persist_agent_debug_snapshot(input, &agent_result, None).await;
    let verification = Box::pin(verify_agent_result(input, &mut agent_result)).await;
    if let Some(outcome) = verification.outcome {
        return outcome;
    }
    persist_verified_agent_result(input, agent_result).await
}

struct AgentVerificationStageResult {
    outcome: Option<RuntimeTerminalOutcome<QueryAnswerTaskSuccess, QueryAnswerTaskFailure>>,
}

async fn verify_agent_result(
    input: &mut AgentAnswerStageInput<'_>,
    agent_result: &mut AgentTurnResult,
) -> AgentVerificationStageResult {
    let Err(begin_failure) = begin_query_runtime_stage(
        input.state.agent_runtime.executor(),
        input.runtime_session,
        RuntimeStageKind::Verify,
    )
    .await
    else {
        return Box::pin(run_agent_evidence_verification(input, agent_result)).await;
    };
    let failure = begin_failure.with_provider_calls(agent_result.provider_calls.clone());
    persist_agent_debug_snapshot(input, agent_result, None).await;
    record_query_runtime_stage(
        input.state.agent_runtime.executor(),
        input.runtime_session,
        RuntimeStageKind::Verify,
        false,
        Some(&failure),
        None,
    );
    AgentVerificationStageResult { outcome: Some(make_query_terminal_failure_outcome(failure)) }
}

async fn run_agent_evidence_verification(
    input: &mut AgentAnswerStageInput<'_>,
    agent_result: &mut AgentTurnResult,
) -> AgentVerificationStageResult {
    let verify_started = Timestamp::now();
    let result = match Box::pin(verify_agent_evidence(input, agent_result)).await {
        Ok(()) => Box::pin(super::agent_semantic::finalize_selected_agent_answer(
            input.state,
            input.auth,
            input.execution,
            input.agent_conversation_history,
            agent_result,
        ))
        .await
        .map_err(|error| {
            make_query_answer_failure(
                "query_agent_semantic_finalize_failed",
                format!("selected UI answer finalization failed: {error}"),
            )
        }),
        Err(error) => Err(error),
    };
    // Final selected body and all paid iterations survive both success and
    // post-provider failure. No earlier draft snapshot replaces this row.
    let final_answer = result.as_ref().ok().map(|_| agent_result.answer.as_str());
    persist_agent_debug_snapshot(input, agent_result, final_answer).await;
    match result {
        Ok(_) => {
            record_query_runtime_stage(
                input.state.agent_runtime.executor(),
                input.runtime_session,
                RuntimeStageKind::Verify,
                false,
                None,
                Some(verify_started),
            );
            AgentVerificationStageResult { outcome: None }
        }
        Err(failure) => {
            let failure = failure.with_provider_calls(agent_result.provider_calls.clone());
            record_query_runtime_stage(
                input.state.agent_runtime.executor(),
                input.runtime_session,
                RuntimeStageKind::Verify,
                false,
                Some(&failure),
                Some(verify_started),
            );
            AgentVerificationStageResult {
                outcome: Some(make_query_terminal_failure_outcome(failure)),
            }
        }
    }
}

/// Attach the MCP tool evidence the agent gathered and hand the chosen answer
/// to the selected-answer verifier. Only that verifier may request a revision.
async fn verify_agent_evidence(
    input: &AgentAnswerStageInput<'_>,
    agent_result: &AgentTurnResult,
) -> Result<(), QueryAnswerTaskFailure> {
    let child_execution_ids = &agent_result.child_query_execution_ids;
    let has_evidence = agent_has_verifiable_tool_evidence(
        child_execution_ids,
        &agent_result.evidence_manifest,
        &agent_result.assistant_grounding,
    );
    ensure_agent_grounding_available(input, agent_result, child_execution_ids, has_evidence).await
}

async fn ensure_agent_grounding_available(
    input: &AgentAnswerStageInput<'_>,
    agent_result: &AgentTurnResult,
    child_execution_ids: &[Uuid],
    has_verifiable_tool_evidence: bool,
) -> Result<(), QueryAnswerTaskFailure> {
    if !has_verifiable_tool_evidence {
        return mark_agent_answer_unverifiable(input, agent_result).await;
    }
    if child_execution_ids.is_empty() {
        return Ok(());
    }
    match materialize_agent_grounding_from_child_execution(
        input.state,
        input.execution,
        input.execution_context_bundle_id,
        child_execution_ids,
    )
    .await
    {
        Ok(Some(materialized)) => {
            tracing::info!(
                execution_id = %input.execution.id,
                source_execution_id = %materialized.source_execution_id,
                primary_execution_id = %materialized.primary_execution_id,
                "attached child grounded-answer evidence to UI agent execution"
            );
            Ok(())
        }
        Ok(None) => Ok(()),
        Err(error) => Err(make_query_answer_failure(
            "query_agent_grounding_failed",
            format!("failed to attach MCP tool evidence to UI agent execution: {error}"),
        )),
    }
}

async fn mark_agent_answer_unverifiable(
    input: &AgentAnswerStageInput<'_>,
    agent_result: &AgentTurnResult,
) -> Result<(), QueryAnswerTaskFailure> {
    let called_any_tool =
        agent_result.agent_loop.as_ref().is_some_and(|metadata| metadata.tool_call_count > 0);
    let warnings = if called_any_tool {
        no_verifiable_tool_evidence_warnings()
    } else {
        no_agent_tool_evidence_warnings()
    };
    ensure_agent_tool_context_bundle(
        input.state,
        input.execution,
        input.execution_context_bundle_id,
        &agent_result.assistant_grounding,
        QueryVerificationState::InsufficientEvidence,
        warnings,
    )
    .await
    .map_err(|error| {
        make_query_answer_failure(
            "query_agent_verify_failed",
            format!("failed to mark UI agent answer as unverifiable: {error}"),
        )
    })
}

async fn persist_verified_agent_result(
    input: &mut AgentAnswerStageInput<'_>,
    agent_result: AgentTurnResult,
) -> RuntimeTerminalOutcome<QueryAnswerTaskSuccess, QueryAnswerTaskFailure> {
    let Err(begin_failure) = begin_query_runtime_stage(
        input.state.agent_runtime.executor(),
        input.runtime_session,
        RuntimeStageKind::Persist,
    )
    .await
    else {
        return persist_agent_result_body(input, agent_result).await;
    };
    let failure = begin_failure.with_provider_calls(agent_result.provider_calls);
    record_query_runtime_stage(
        input.state.agent_runtime.executor(),
        input.runtime_session,
        RuntimeStageKind::Persist,
        true,
        Some(&failure),
        None,
    );
    make_query_terminal_failure_outcome(failure)
}

async fn persist_agent_result_body(
    input: &mut AgentAnswerStageInput<'_>,
    agent_result: AgentTurnResult,
) -> RuntimeTerminalOutcome<QueryAnswerTaskSuccess, QueryAnswerTaskFailure> {
    let persist_started = Timestamp::now();
    if let Err(error) = super::agent_grounding::persist_admitted_search_chunks(
        input.state,
        input.auth,
        input.execution,
        input.execution_context_bundle_id,
        &agent_result.assistant_grounding,
    )
    .await
    {
        let failure = make_query_answer_failure(
            anyhow_failure_code(&error, "query_agent_grounding_failed"),
            format!("failed to persist admitted search chunks: {error}"),
        )
        .with_provider_calls(agent_result.provider_calls);
        record_query_runtime_stage(
            input.state.agent_runtime.executor(),
            input.runtime_session,
            RuntimeStageKind::Persist,
            true,
            Some(&failure),
            Some(persist_started),
        );
        return make_query_terminal_failure_outcome(failure);
    }
    match persist_agent_answer(
        input.state,
        input.conversation.id,
        input.execution.id,
        input.request_turn.id,
        &agent_result.answer,
    )
    .await
    {
        Ok(answer_text) => {
            record_query_runtime_stage(
                input.state.agent_runtime.executor(),
                input.runtime_session,
                RuntimeStageKind::Persist,
                true,
                None,
                Some(persist_started),
            );
            RuntimeTerminalOutcome::Completed {
                success: QueryAnswerTaskSuccess {
                    answer_text,
                    provider_calls: agent_result.provider_calls,
                },
            }
        }
        Err(failure) => {
            let failure = failure.with_provider_calls(agent_result.provider_calls);
            record_query_runtime_stage(
                input.state.agent_runtime.executor(),
                input.runtime_session,
                RuntimeStageKind::Persist,
                true,
                Some(&failure),
                Some(persist_started),
            );
            make_query_terminal_failure_outcome(failure)
        }
    }
}

/// Writes this turn's debug snapshot row.
///
/// Called twice for one `execution_id` when verification revises the answer,
/// and each write replaces the row whole. Every field must therefore be derived
/// from `agent_result` at write time, as it is here, so the later write is a
/// superset of the earlier one. `query_ir` and `spans` are empty because the
/// parent agent turn compiles no IR and records no retrieval spans — those
/// belong to the child `grounded_answer` executions, which own their own rows.
async fn persist_agent_debug_snapshot(
    input: &AgentAnswerStageInput<'_>,
    agent_result: &AgentTurnResult,
    final_answer: Option<&str>,
) {
    if let Err(error) = crate::services::query::llm_context_debug::upsert_snapshot(
        &input.state.persistence.postgres,
        &agent_debug_snapshot(
            input.execution.id,
            input.library.id,
            input.content_text,
            agent_result,
            final_answer,
        ),
    )
    .await
    {
        warn!(error = %error, execution_id = %input.execution.id, finalized = final_answer.is_some(), "failed to persist UI agent LLM context snapshot");
    }
}

fn agent_debug_snapshot(
    execution_id: Uuid,
    library_id: Uuid,
    question: &str,
    agent_result: &AgentTurnResult,
    final_answer: Option<&str>,
) -> crate::services::query::llm_context_debug::LlmContextSnapshot {
    crate::services::query::llm_context_debug::LlmContextSnapshot {
        execution_id,
        library_id,
        question: question.to_owned(),
        iterations: agent_result.debug_iterations.clone(),
        total_iterations: agent_result.debug_iterations.len(),
        final_answer: final_answer.map(str::to_owned),
        captured_at: Timestamp::now(),
        query_ir: None,
        agent_loop: agent_result.agent_loop.clone(),
        spans: Vec::new(),
    }
}

#[cfg(test)]
#[path = "agent_snapshot_tests.rs"]
mod snapshot_tests;

async fn fail_agent_answer_stage(
    input: &mut AgentAnswerStageInput<'_>,
    agent_failure: AgentTurnFailure,
    answer_started: ironrag_contracts::Timestamp,
) -> RuntimeTerminalOutcome<QueryAnswerTaskSuccess, QueryAnswerTaskFailure> {
    persist_failed_agent_debug_snapshot(
        input.state,
        input.execution.id,
        input.library.id,
        input.content_text,
        &agent_failure,
    )
    .await;
    let failure = make_query_answer_failure(
        query_service_failure_code(&agent_failure.error, "query_agent_loop_failed"),
        agent_failure.to_string(),
    )
    .with_provider_calls(agent_failure.provider_calls.into_vec());
    record_query_runtime_stage(
        input.state.agent_runtime.executor(),
        input.runtime_session,
        RuntimeStageKind::Answer,
        false,
        Some(&failure),
        Some(answer_started),
    );
    make_query_terminal_failure_outcome(failure)
}
