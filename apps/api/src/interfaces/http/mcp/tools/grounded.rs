//! `grounded_answer` - MCP answer tool that runs `IronRAG`'s
//! grounded-answer pipeline for one library question.
//!
//! The implementation is deliberately a thin translator over the
//! compiled query service (`state.application_services.query`). The
//! handler creates an ephemeral conversation, delegates to
//! `execute_grounded_answer_turn`, and reshapes the result into the MCP tool-call
//! payload. The web UI assistant calls this through the in-process MCP
//! dispatcher when its model chooses `grounded_answer`; external clients
//! call the same tool contract through JSON-RPC.
//!
//! Phase 1 scope:
//!   - input: optional `library`, `query`, optional `conversationTurns`,
//!     optional `topK`, optional `includeDebug`
//!   - output: grounded answer text plus the authoritative execution details
//!     `AssistantExecutionDetail`, `runtimeExecutionId`,
//!     `conversationId`, `executionId`

mod args;
mod payload;
mod preserve_spans;
mod repair;
mod semantic_projection;

use args::*;
pub use payload::*;
pub(crate) use preserve_spans::*;

use std::collections::BTreeSet;

use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    domains::{
        agent_runtime::RuntimeSurfaceKind,
        query::{
            DEFAULT_TOP_K, MAX_TOP_K, QueryTurnKind, resolve_contextual_grounded_answer_top_k,
        },
        query_ir::{QueryIR, QueryLanguage, literal_text_is_identifier_shaped},
    },
    infra::repositories::ai_repository::{FinancialDispatchMode, RequiredFinancialScope},
    interfaces::http::{authorization::POLICY_QUERY_RUN, router_support::ApiError},
    mcp_types::{
        MCP_COMPACT_DEFAULT_REFERENCES, MCP_COMPACT_MAX_REFERENCES,
        McpGroundedAnswerResponseProfile,
    },
    services::{
        iam::audit::AppendQueryExecutionAuditCommand,
        mcp::agent_policy,
        query::{
            completion_policy::{
                AnswerCompletionAssessment, AnswerCompletionContract,
                GroundedAnswerCompletionEnvelope, GroundedSequenceBudget,
            },
            provider_billing::QueryProviderExecutionContext,
            service::{
                CreateConversationCommand, ExecuteConversationTurnCommand,
                ExternalConversationTurn, GroundedAnswerOrigin, QUERY_CONVERSATION_TITLE_LIMIT,
                QueryTurnExecutionResult,
            },
        },
    },
    shared::text_tokens::backtick_literal_spans,
};

use super::super::{
    McpToolCallOutput, McpToolDescriptor, McpToolResult, ok_tool_result, resync_tool_result_text,
    tool_error_result,
};
use super::ToolCallContext;

const MCP_GROUNDED_MAX_LIBRARY_CHARS: usize = 256;
const MCP_GROUNDED_MAX_QUERY_CHARS: usize = 4_000;
const MCP_GROUNDED_MAX_CONVERSATION_TURNS: usize = 20;
const MCP_GROUNDED_MAX_CONVERSATION_TURN_CHARS: usize = 1_200;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct GroundedAnswerConversationRouting {
    runtime_surface: RuntimeSurfaceKind,
    storage_surface: &'static str,
}

const fn grounded_answer_conversation_routing(
    runtime_surface: RuntimeSurfaceKind,
) -> GroundedAnswerConversationRouting {
    GroundedAnswerConversationRouting {
        runtime_surface,
        // `query_conversation.request_surface = 'ui'` is reserved for chats
        // visible in the assistant session list. Tool-created child state is
        // transient even when the in-process UI agent initiated the call.
        storage_surface: RuntimeSurfaceKind::Mcp.as_str(),
    }
}

fn grounded_runtime_parent(
    surface: RuntimeSurfaceKind,
    parent: Option<QueryProviderExecutionContext>,
    workspace_id: Uuid,
    library_id: Uuid,
) -> Result<Option<Uuid>, ApiError> {
    match (surface, parent) {
        (RuntimeSurfaceKind::Ui, Some(parent))
            if parent.workspace_id == workspace_id && parent.library_id == library_id =>
        {
            Ok(Some(parent.runtime_execution_id))
        }
        (RuntimeSurfaceKind::Mcp, None) => Ok(None),
        _ => Err(ApiError::Conflict(
            "grounded answer runtime parent does not match the tool scope".to_owned(),
        )),
    }
}

async fn grounded_origin<'a>(
    context: ToolCallContext<'a>,
    request: &PreparedGroundedAnswerRequest,
    required_scope: Option<&'a RequiredFinancialScope>,
    workspace_id: Uuid,
    library_id: Uuid,
) -> Result<(Option<repair::GuardedRepair<'a>>, GroundedAnswerOrigin), ApiError> {
    let parent = grounded_runtime_parent(
        context.surface_kind,
        context.ui_query_parent,
        workspace_id,
        library_id,
    )?;
    let Some(scope) = required_scope else {
        return Ok((
            None,
            parent.map_or(GroundedAnswerOrigin::Primary, GroundedAnswerOrigin::UiChild),
        ));
    };
    let repair = repair::GuardedRepair::new(context, scope, workspace_id, library_id, request)?;
    let origin = repair.authorize(request.sequence_attempt).await?;
    Ok((Some(repair), origin))
}

pub(crate) fn descriptor(name: &str) -> Option<McpToolDescriptor> {
    if name != "grounded_answer" {
        return None;
    }
    Some(McpToolDescriptor {
        name: "grounded_answer",
        description: agent_policy::GROUNDED_ANSWER_TOOL_DESCRIPTION,
        input_schema: json!({
            "type": "object",
            "required": ["query"],
            "properties": {
                "library": {
                    "type": "string",
                    "minLength": 1,
                    "maxLength": MCP_GROUNDED_MAX_LIBRARY_CHARS,
                    "description": "Optional target fully-qualified library ref. An explicit ref is resolved directly and the token MUST have query_run on it. When omitted, IronRAG infers the target only when the token has query_run on exactly one library; zero or multiple query-authorized libraries are rejected."
                },
                "query": {
                    "type": "string",
                    "minLength": 1,
                    "maxLength": MCP_GROUNDED_MAX_QUERY_CHARS,
                    "description": "Natural-language question in the user's language. IronRAG's QueryCompiler turns it into a typed QueryIR (act, scope, target_types) before retrieval — no keyword pre-processing is required on the client side."
                },
                "sequenceAttempt": {
                    "type": "integer",
                    "minimum": 0,
                    "maximum": 1,
                    "default": 0,
                    "description": "Zero for the initial call; one for the follow-up only if sequenceBudget permits it. A server requiring a financial scope also requires a repair offer in MCP transport metadata."
                },
                "conversationTurns": {
                    "type": "array",
                    "maxItems": MCP_GROUNDED_MAX_CONVERSATION_TURNS,
                    "description": "Optional rolling prior chat turns for ordinary chat continuity, follow-ups, and coreference resolution. Pass the actual earlier user/assistant turns in chronological order when the client's tool runtime has them. If the client cannot pass history, rewrite the latest follow-up into one self-contained question before calling the tool.",
                    "items": {
                        "type": "object",
                        "required": ["role", "content"],
                        "properties": {
                            "role": {
                                "type": "string",
                                "enum": ["user", "assistant"]
                            },
                            "content": {
                                "type": "string",
                                "minLength": 1,
                                "maxLength": MCP_GROUNDED_MAX_CONVERSATION_TURN_CHARS
                            }
                        }
                    }
                },
                "topK": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": MAX_TOP_K,
                    "description": format!("Optional retrieval breadth. Defaults to {DEFAULT_TOP_K}, matching the UI assistant. Larger values are rarely useful; the verifier keeps only cited hits.")
                },
                "includeDebug": {
                    "type": "boolean",
                    "description": "Optional flag. When true, the response uses the full profile and carries the same debug metadata the UI debug panel shows (runtime stage summaries, graph expansion, verifier trace). It cannot be combined with responseProfile=compact."
                },
                "responseProfile": {
                    "type": "string",
                    "enum": ["full", "compact"],
                    "default": "compact",
                    "description": "Optional response shape. Ordinary MCP and in-process UI agent calls use `compact`. `full` is reserved for explicit debug requests. Both profiles preserve readiness, verifier outcome, trace IDs, and exact spans."
                },
                "maxReferences": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": agent_policy::AGENT_COMPACT_REFERENCE_LIMIT,
                    "description": "Optional compact-profile reference limit (defaults to 8 when omitted). Valid only when responseProfile is `compact`."
                }
            }
        }),
    })
}

pub(crate) async fn call_tool(
    name: &str,
    context: ToolCallContext<'_>,
    arguments: &Value,
) -> Option<McpToolCallOutput> {
    if name != "grounded_answer" {
        return None;
    }
    Some(Box::pin(grounded_answer(context, arguments)).await)
}

async fn grounded_answer(context: ToolCallContext<'_>, arguments: &Value) -> McpToolCallOutput {
    let request = match prepare_grounded_answer_request(arguments) {
        Ok(request) => request,
        Err(error) => {
            return apply_grounded_answer_sequence_budget(tool_error_result(error), 0, false)
                .into();
        }
    };
    let attempt = request.sequence_attempt;
    let required_scope = if context.surface_kind == RuntimeSurfaceKind::Mcp {
        match context.state.settings.financial_dispatch() {
            Ok(FinancialDispatchMode::Guarded(scope)) => Some(scope),
            Ok(FinancialDispatchMode::Unconfigured | FinancialDispatchMode::Ordinary) => None,
            Err(_) => {
                return apply_grounded_answer_sequence_budget(
                    tool_error_result(ApiError::Internal),
                    attempt,
                    false,
                )
                .into();
            }
        }
    } else {
        None
    };
    if required_scope.is_none()
        && context.mcp.is_some_and(|transport| transport.repair_token.is_some())
    {
        return apply_grounded_answer_sequence_budget(
            tool_error_result(ApiError::invalid_mcp_tool_call(
                "grounded answer repair metadata is not accepted on this surface",
            )),
            attempt,
            false,
        )
        .into();
    }
    let mut observation = crate::services::query::telemetry::StageObservation::grounded_call(
        context.surface_kind,
        attempt,
    );
    let McpToolCallOutput { result, meta } =
        crate::services::query::telemetry::with_grounded_attempt(
            attempt,
            execute_grounded_answer(context, request, required_scope.as_ref()),
        )
        .await;
    observation.complete(!result.is_error);
    let allow_follow_up = required_scope.is_none() || meta.is_some();
    let result = apply_grounded_answer_sequence_budget(result, attempt, allow_follow_up);
    McpToolCallOutput { result, meta }
}

async fn execute_grounded_answer(
    context: ToolCallContext<'_>,
    request: PreparedGroundedAnswerRequest,
    required_scope: Option<&RequiredFinancialScope>,
) -> McpToolCallOutput {
    let routing = grounded_answer_conversation_routing(context.surface_kind);

    // Scope check: the same POLICY_QUERY_RUN the UI handler uses for
    // `create_session` / `create_session_turn`. An MCP token without
    // query_run on the library gets a clean 401-equivalent tool error
    // instead of silently degrading to a stub answer.
    let library_result = match request.library.as_deref() {
        Some(library_ref) => {
            crate::services::mcp::access::load_library_by_catalog_ref(
                context.auth,
                context.state,
                library_ref,
                POLICY_QUERY_RUN,
            )
            .await
        }
        None => {
            crate::services::mcp::access::load_sole_query_authorized_library(
                context.auth,
                context.state,
            )
            .await
        }
    };
    let library = match library_result {
        Ok(library) => library,
        Err(error) => return tool_error_result(error).into(),
    };
    let (guarded_repair, origin) =
        match grounded_origin(context, &request, required_scope, library.workspace_id, library.id)
            .await
        {
            Ok(resolved) => resolved,
            Err(error) => return tool_error_result(error).into(),
        };

    // Transient execution state: `execute_grounded_answer_turn` is
    // conversation-scoped because the grounded-answer pipeline consumes
    // recent turns for coreference resolution. The durable audit
    // record is written separately below; completed tool-created conversation
    // rows use bounded transient storage and never appear in the UI session
    // list, even when the in-process UI agent initiated this call.
    let conversation = match context
        .state
        .application_services
        .query
        .create_conversation(
            context.state,
            CreateConversationCommand {
                workspace_id: library.workspace_id,
                library_id: library.id,
                created_by_principal_id: Some(context.auth.principal_id),
                title: Some(conversation_title(routing.runtime_surface.as_str(), &request.query)),
                request_surface: routing.storage_surface.to_string(),
            },
        )
        .await
    {
        Ok(conversation) => conversation,
        Err(error) => return tool_error_result(error).into(),
    };

    let outcome = match Box::pin(
        context.state.application_services.query.execute_grounded_answer_turn(
            context.state,
            ExecuteConversationTurnCommand {
                conversation_id: conversation.id,
                author_principal_id: Some(context.auth.principal_id),
                surface_kind: routing.runtime_surface,
                content_text: request.query.clone(),
                external_prior_turns: request.external_prior_turns,
                top_k: request.top_k,
                include_debug: request.include_debug,
            },
            origin,
            context.mcp.map(|call| call.cancellation),
        ),
    )
    .await
    {
        Ok(outcome) => outcome,
        Err(error) => {
            log_grounded_answer_execution_failure(
                context.request_id,
                library.id,
                conversation.id,
                &error,
            );
            enforce_transient_conversation_retention(&context, library.id, conversation.id).await;
            return tool_error_result(sanitize_grounded_answer_execution_error(error)).into();
        }
    };

    append_grounded_answer_audit(&context, routing, &outcome).await;
    enforce_transient_conversation_retention(&context, library.id, conversation.id).await;
    let offer_root = guarded_repair
        .as_ref()
        .filter(|_| request.sequence_attempt == 0)
        .and_then(|repair| repair.completed_root(&outcome));
    let result = grounded_answer_result(
        outcome,
        context.request_id,
        request.response_profile,
        request.compact_reference_limit,
    );
    let meta = if let (Some(repair), Some(root)) = (guarded_repair, offer_root) {
        repair.offer_metadata(root, &result).await
    } else {
        None
    };
    McpToolCallOutput { result, meta }
}

fn apply_grounded_answer_sequence_budget(
    mut result: McpToolResult,
    attempt: u8,
    allow_follow_up: bool,
) -> McpToolResult {
    let previous_content = result.structured_content.clone();
    let content = &mut result.structured_content;
    let budget = if result.is_error {
        let retryable = content.get("retryable").and_then(Value::as_bool) == Some(true);
        let budget = GroundedSequenceBudget::failure(attempt, retryable && allow_follow_up);
        if budget.remaining_calls == 0 {
            content["retryable"] = json!(false);
            if retryable {
                let message = if allow_follow_up {
                    "Grounded answer temporarily unavailable; the sequence retry budget is exhausted."
                } else {
                    "Grounded answer temporarily unavailable; no further call is authorized."
                };
                content["message"] = json!(message);
                for block in &mut result.content {
                    block.text = message.to_string();
                }
            }
            if let Some(object) = content.as_object_mut() {
                object.remove("retryAfterMs");
                object.remove("repairHint");
            }
        }
        budget
    } else if let Ok(envelope) = GroundedAnswerCompletionEnvelope::from_structured_content(content)
    {
        let envelope = envelope.with_attempt(attempt, allow_follow_up);
        content["repairPolicy"] = json!(&envelope.repair_policy);
        content["readiness"] = json!(&envelope.readiness);
        envelope.sequence_budget
    } else {
        GroundedSequenceBudget::failure(attempt, false)
    };
    content["sequenceBudget"] = json!(budget);
    resync_tool_result_text(&mut result, &previous_content);
    result
}

fn log_grounded_answer_execution_failure(
    request_id: &str,
    library_id: uuid::Uuid,
    conversation_id: uuid::Uuid,
    error: &ApiError,
) {
    tracing::error!(
        request_id,
        %library_id,
        %conversation_id,
        error_kind = error.kind(),
        error = %error,
        "grounded_answer execution failed"
    );
}

async fn append_grounded_answer_audit(
    context: &ToolCallContext<'_>,
    routing: GroundedAnswerConversationRouting,
    outcome: &QueryTurnExecutionResult,
) {
    if let Err(error) = context
        .state
        .application_services
        .audit
        .append_query_execution_event(
            context.state,
            AppendQueryExecutionAuditCommand {
                actor_principal_id: context.auth.principal_id,
                surface_kind: routing.runtime_surface.as_str().to_string(),
                request_id: Some(context.request_id.to_string()),
                query_session_id: outcome.conversation.id,
                query_execution_id: outcome.execution.id,
                runtime_execution_id: Some(outcome.execution.runtime_execution_id),
                context_bundle_id: outcome.context_bundle_id,
                workspace_id: outcome.execution.workspace_id,
                library_id: outcome.execution.library_id,
                question_preview: (routing.runtime_surface == RuntimeSurfaceKind::Mcp)
                    .then(|| outcome.request_turn.content_text.clone()),
            },
        )
        .await
    {
        tracing::warn!(stage = "audit", error = %error, "audit append failed");
    }
}

fn grounded_answer_result(
    outcome: QueryTurnExecutionResult,
    request_id: &str,
    response_profile: McpGroundedAnswerResponseProfile,
    compact_reference_limit: Option<usize>,
) -> McpToolResult {
    let answer_text =
        outcome.response_turn.as_ref().map(|turn| turn.content_text.clone()).unwrap_or_default();

    let Some(query_ir) = outcome.query_ir.as_ref() else {
        tracing::error!(
            request_id,
            query_execution_id = %outcome.execution.id,
            "grounded answer completed without compiled typed query IR"
        );
        return tool_error_result(ApiError::Internal);
    };
    let completion = AnswerCompletionContract::from_query_ir(query_ir).evaluate(&answer_text);
    let query_language = query_ir.language;
    let execution_detail = crate::interfaces::http::query::map_turn_execution_response(outcome);

    let mut result = grounded_answer_tool_result_with_profile_and_completion(
        &answer_text,
        &execution_detail,
        response_profile,
        compact_reference_limit,
        &completion,
    );
    attach_grounded_answer_query_language(&mut result, query_language);
    result
}

fn attach_grounded_answer_query_language(result: &mut McpToolResult, language: QueryLanguage) {
    let previous_content = result.structured_content.clone();
    if let Some(structured_content) = result.structured_content.as_object_mut() {
        structured_content.insert("queryLanguage".to_string(), json!(language));
    }
    resync_tool_result_text(result, &previous_content);
}

async fn enforce_transient_conversation_retention(
    context: &ToolCallContext<'_>,
    library_id: uuid::Uuid,
    protected_conversation_id: uuid::Uuid,
) {
    match context
        .state
        .application_services
        .query
        .enforce_transient_conversation_retention(
            context.state,
            library_id,
            protected_conversation_id,
        )
        .await
    {
        Ok(deleted_count) if deleted_count > 0 => {
            log_transient_conversations_pruned(library_id, deleted_count);
        }
        Ok(_) => {}
        Err(error) => log_transient_conversation_retention_failure(
            library_id,
            protected_conversation_id,
            &error,
        ),
    }
}

fn log_transient_conversations_pruned(library_id: uuid::Uuid, deleted_count: u64) {
    tracing::debug!(
        stage = "transient_tool_conversation_retention",
        %library_id,
        deleted_count,
        "pruned completed transient tool conversation state"
    );
}

fn log_transient_conversation_retention_failure(
    library_id: uuid::Uuid,
    protected_conversation_id: uuid::Uuid,
    error: &ApiError,
) {
    tracing::warn!(
        stage = "transient_tool_conversation_retention",
        %library_id,
        %protected_conversation_id,
        error_kind = error.kind(),
        "completed transient tool conversation retention enforcement failed"
    );
}

pub(crate) fn resolve_grounded_answer_top_k(
    requested_top_k: Option<usize>,
    has_contextual_turns: bool,
) -> usize {
    resolve_contextual_grounded_answer_top_k(requested_top_k, has_contextual_turns, MAX_TOP_K)
}

fn conversation_title(surface_kind: &str, query: &str) -> String {
    // Keep tool-created conversations visually distinct from ordinary
    // user sessions while preserving the real request surface.
    let prefix = format!("[{}]", surface_kind.to_ascii_uppercase());
    let trimmed = query.trim();
    let title = if trimmed.is_empty() {
        format!("{prefix} grounded_answer")
    } else {
        format!("{prefix} {trimmed}")
    };
    title.chars().take(QUERY_CONVERSATION_TITLE_LIMIT).collect()
}

/// Convert execution-stage failures into a stable, non-sensitive MCP error.
///
/// Query execution errors may contain the verbatim question, SQL context, or
/// an upstream provider chain. The detailed error is logged at the call site;
/// external callers receive only a bounded error kind and message. Known
/// retryable deadline, projection, provider, binding, and retrieval failures
/// remain distinguishable through stable safe kinds; every other execution
/// failure collapses to the generic redacted boundary.
fn sanitize_grounded_answer_execution_error(error: ApiError) -> ApiError {
    match error {
        ApiError::ServiceUnavailable { kind: "document_projection_converging", .. } => {
            ApiError::service_unavailable(
                "document projection is still updating; retry shortly",
                "document_projection_converging",
            )
        }
        ApiError::GatewayTimeout { .. } => ApiError::query_deadline_exceeded(),
        ApiError::ServiceUnavailable { kind: "query_state_conflict", .. } => {
            ApiError::service_unavailable(
                "query execution encountered a state conflict",
                "query_state_conflict",
            )
        }
        ApiError::ServiceUnavailable { kind: "query_provider_unavailable", .. } => {
            ApiError::service_unavailable(
                "query provider is temporarily unavailable; retry shortly",
                "query_provider_unavailable",
            )
        }
        ApiError::ServiceUnavailable { kind: "query_provider_admission_refused", .. } => {
            ApiError::service_unavailable(
                "query provider admission was refused",
                "query_provider_admission_refused",
            )
        }
        ApiError::ServiceUnavailable { kind: "query_provider_allowance_exhausted", .. } => {
            ApiError::service_unavailable(
                "query provider allowance is exhausted",
                "query_provider_allowance_exhausted",
            )
        }
        ApiError::ServiceUnavailable { kind: "query_provider_quota_exhausted", .. } => {
            ApiError::service_unavailable(
                "query provider quota is exhausted",
                "query_provider_quota_exhausted",
            )
        }
        ApiError::ServiceUnavailable { kind: "query_provider_request_rejected", .. } => {
            ApiError::service_unavailable(
                "query provider rejected the request",
                "query_provider_request_rejected",
            )
        }
        ApiError::ServiceUnavailable {
            kind: "query_binding_unavailable" | "query_binding_not_configured",
            ..
        } => ApiError::service_unavailable(
            "query AI binding is unavailable; retry after configuration is restored",
            "query_binding_unavailable",
        ),
        ApiError::ServiceUnavailable {
            kind: "query_retrieval_unavailable" | "query_dependency_unavailable",
            ..
        } => ApiError::service_unavailable(
            "query retrieval is temporarily unavailable; retry shortly",
            "query_retrieval_unavailable",
        ),
        _ => ApiError::service_unavailable(
            "grounded answer execution failed",
            "query_execution_failed",
        ),
    }
}

#[cfg(test)]
mod tests;
