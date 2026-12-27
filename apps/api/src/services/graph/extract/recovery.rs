use crate::{
    agent_runtime::executor::{RuntimeExecutionError, RuntimeExecutionSession},
    agent_runtime::response::{
        RuntimeFailureSummary, RuntimeTerminalOutcome, ingest_failure_summary,
        public_runtime_failure_summary,
    },
    domains::{
        agent_runtime::{RuntimeDecisionKind, RuntimeStageKind, RuntimeStageState},
        graph_quality::{ExtractionOutcomeStatus, ExtractionRecoverySummary},
        runtime_ingestion::{RuntimeProviderFailureClass, RuntimeProviderFailureDetail},
    },
    infra::repositories::RuntimeGraphExtractionRecordRow,
};

use super::prompt::{GRAPH_EXTRACTION_VERSION, normalized_downgrade_level};
use super::types::{
    GraphExtractionCandidateSet, GraphExtractionExecutionError, GraphExtractionFailureOutcome,
    GraphExtractionLifecycle, GraphExtractionRecoveryRecord, GraphExtractionRequest,
    GraphExtractionResumeState, GraphExtractionTaskFailure, GraphExtractionTaskFailureCode,
};

pub(crate) fn map_graph_runtime_execution_error(
    request: &GraphExtractionRequest,
    _runtime_execution_id: Option<uuid::Uuid>,
    error: RuntimeExecutionError,
) -> GraphExtractionExecutionError {
    let message = match error {
        RuntimeExecutionError::InvalidTaskSpec(message) => message,
        RuntimeExecutionError::UnregisteredTask(task_kind) => {
            format!("runtime task is not registered: {}", task_kind.as_str())
        }
        RuntimeExecutionError::TurnBudgetExhausted => {
            "runtime execution budget exhausted".to_string()
        }
        RuntimeExecutionError::PolicyBlocked { reason_code, reason_summary_redacted, .. } => {
            format!("{reason_code}: {reason_summary_redacted}")
        }
    };
    graph_extraction_execution_error(
        request,
        message,
        None,
        ExtractionRecoverySummary {
            status: ExtractionOutcomeStatus::Failed,
            second_pass_applied: false,
            warning: None,
        },
        Vec::new(),
    )
}

pub(crate) fn graph_extraction_execution_error(
    request: &GraphExtractionRequest,
    message: impl Into<Box<str>>,
    provider_failure: Option<RuntimeProviderFailureDetail>,
    recovery_summary: ExtractionRecoverySummary,
    recovery_attempts: Vec<GraphExtractionRecoveryRecord>,
) -> GraphExtractionExecutionError {
    GraphExtractionExecutionError {
        provider_call_id: None,
        message: message.into(),
        request_shape_key: format!("{GRAPH_EXTRACTION_VERSION}:runtime").into(),
        request_size_bytes: request.chunk.content.len(),
        provider_failure: provider_failure.map(Box::new),
        provider_admission_error: None,
        recovery_summary: Box::new(recovery_summary),
        recovery_attempts,
        resume_state: Box::new(GraphExtractionResumeState {
            resumed_from_checkpoint: false,
            replay_count: request.resume_hint.as_ref().map_or(0, |hint| hint.replay_count),
            downgrade_level: normalized_downgrade_level(request),
        }),
        cancelled: false,
    }
}

pub(crate) fn graph_extraction_cancelled_error(
    request: &GraphExtractionRequest,
    request_shape_key: impl Into<Box<str>>,
    request_size_bytes: usize,
) -> GraphExtractionExecutionError {
    GraphExtractionExecutionError {
        provider_call_id: None,
        message: crate::services::ingest::cancellation::StageError::Cancelled.to_string().into(),
        request_shape_key: request_shape_key.into(),
        request_size_bytes,
        provider_failure: None,
        provider_admission_error: None,
        recovery_summary: Box::new(ExtractionRecoverySummary {
            status: ExtractionOutcomeStatus::Failed,
            second_pass_applied: false,
            warning: None,
        }),
        recovery_attempts: Vec::new(),
        resume_state: Box::new(GraphExtractionResumeState {
            resumed_from_checkpoint: false,
            replay_count: request.resume_hint.as_ref().map_or(0, |hint| hint.replay_count),
            downgrade_level: normalized_downgrade_level(request),
        }),
        cancelled: true,
    }
}

pub(crate) fn make_graph_terminal_failure_outcome(
    failure: GraphExtractionTaskFailure,
) -> RuntimeTerminalOutcome<GraphExtractionCandidateSet, GraphExtractionTaskFailure> {
    let summary = make_graph_runtime_failure_summary(&failure.code);
    if matches!(
        failure.code.as_str(),
        "runtime_policy_rejected"
            | "runtime_policy_terminated"
            | "runtime_policy_blocked"
            | "ingest_stage_cancelled"
    ) {
        RuntimeTerminalOutcome::Canceled { failure, summary }
    } else {
        RuntimeTerminalOutcome::Failed { failure, summary }
    }
}

pub(crate) const fn graph_async_operation_status(
    outcome: &RuntimeTerminalOutcome<GraphExtractionCandidateSet, GraphExtractionTaskFailure>,
) -> &'static str {
    match outcome {
        RuntimeTerminalOutcome::Completed { .. } | RuntimeTerminalOutcome::Recovered { .. } => {
            "ready"
        }
        RuntimeTerminalOutcome::Canceled { .. } => "canceled",
        RuntimeTerminalOutcome::Failed { .. } => "failed",
    }
}

pub(crate) fn graph_failure_code_from_outcome(
    failure: &GraphExtractionFailureOutcome,
) -> &'static str {
    if failure.cancelled {
        return "ingest_stage_cancelled";
    }
    match failure.provider_failure.as_ref().map(|value| value.failure_class.clone()) {
        Some(RuntimeProviderFailureClass::InvalidModelOutput) => {
            GraphExtractionTaskFailureCode::MalformedOutput.as_str()
        }
        _ => "graph_extract_failed",
    }
}

pub(crate) fn make_graph_runtime_failure_summary(code: &str) -> RuntimeFailureSummary {
    RuntimeFailureSummary { code: code.to_string(), summary_redacted: ingest_failure_summary(code) }
}

fn graph_policy_action_kind(failure_code: &str) -> Option<&'static str> {
    match failure_code {
        "runtime_policy_rejected" => Some("graph_extract.runtime.policy.rejected"),
        "runtime_policy_terminated" => Some("graph_extract.runtime.policy.terminated"),
        "runtime_policy_blocked" => Some("graph_extract.runtime.policy.blocked"),
        _ => None,
    }
}

pub(crate) async fn append_graph_runtime_policy_audit(
    state: &crate::app::state::AppState,
    request: &GraphExtractionRequest,
    graph_extraction_id: uuid::Uuid,
    runtime_result: &crate::agent_runtime::task::RuntimeTaskResult<
        crate::agent_runtime::tasks::graph_extract::GraphExtractTask,
    >,
) {
    let RuntimeTerminalOutcome::Canceled { summary, .. } = &runtime_result.outcome else {
        return;
    };
    let Some(action_kind) = graph_policy_action_kind(&summary.code) else {
        return;
    };
    let typed_policy_summary = crate::agent_runtime::trace::policy_summary(&runtime_result.trace);
    let redacted_message =
        public_runtime_failure_summary(Some(&summary.code), &typed_policy_summary);
    if let Err(error) = state
        .application_services
        .audit
        .append_event(
            state,
            crate::services::iam::audit::AppendAuditEventCommand {
                actor_principal_id: None,
                surface_kind: "worker".to_string(),
                action_kind: action_kind.to_string(),
                request_id: None,
                trace_id: None,
                result_kind: "rejected".to_string(),
                redacted_message,
                internal_message: Some(format!(
                    "runtime policy canceled graph extraction {} for document {} via runtime execution {} with code {}",
                    graph_extraction_id, request.document.id, runtime_result.execution.id, summary.code
                )),
                subjects: vec![state.application_services.audit.runtime_execution_subject(
                    runtime_result.execution.id,
                    None,
                    None,
                )],
            },
        )
        .await
    {
        tracing::warn!(stage = "graph", error = %error, "audit append failed");
    }
}

pub(crate) async fn begin_graph_runtime_stage(
    executor: &crate::agent_runtime::executor::RuntimeExecutor,
    session: &mut RuntimeExecutionSession,
    stage_kind: RuntimeStageKind,
) -> std::result::Result<ironrag_contracts::Timestamp, GraphExtractionTaskFailure> {
    executor.begin_stage(session, stage_kind).await.map_err(|error| match error {
        RuntimeExecutionError::TurnBudgetExhausted => GraphExtractionTaskFailure {
            code: "runtime_budget_exhausted".to_string(),
            summary: "runtime execution budget exhausted".to_string(),
        },
        RuntimeExecutionError::InvalidTaskSpec(message) => GraphExtractionTaskFailure {
            code: "invalid_runtime_task_spec".to_string(),
            summary: message,
        },
        RuntimeExecutionError::UnregisteredTask(task_kind) => GraphExtractionTaskFailure {
            code: "unregistered_runtime_task".to_string(),
            summary: format!("runtime task is not registered: {}", task_kind.as_str()),
        },
        RuntimeExecutionError::PolicyBlocked {
            decision_kind,
            reason_code,
            reason_summary_redacted,
        } => GraphExtractionTaskFailure {
            code: match decision_kind {
                RuntimeDecisionKind::Reject => "runtime_policy_rejected".to_string(),
                RuntimeDecisionKind::Terminate => "runtime_policy_terminated".to_string(),
                RuntimeDecisionKind::Allow => "runtime_policy_blocked".to_string(),
            },
            summary: format!("{reason_code}: {reason_summary_redacted}"),
        },
    })
}

/// The stage transition recorded by one [`record_graph_runtime_stage`] call:
/// the stage kind, its terminal state, whether it was deterministic, the
/// failure that ended it (if any), and when it started.
pub(crate) struct GraphRuntimeStageUpdate<'a> {
    pub(crate) stage_kind: RuntimeStageKind,
    pub(crate) stage_state: RuntimeStageState,
    pub(crate) deterministic: bool,
    pub(crate) failure: Option<&'a GraphExtractionTaskFailure>,
    pub(crate) started_at: Option<ironrag_contracts::Timestamp>,
}

pub(crate) fn record_graph_runtime_stage(
    executor: &crate::agent_runtime::executor::RuntimeExecutor,
    session: &mut RuntimeExecutionSession,
    update: GraphRuntimeStageUpdate<'_>,
) {
    let resolved_started_at = update.started_at.unwrap_or_else(ironrag_contracts::Timestamp::now);
    executor.complete_stage(
        session,
        crate::agent_runtime::executor::StageCompletion {
            stage_kind: update.stage_kind,
            stage_state: update.stage_state,
            deterministic: update.deterministic,
            failure_code: update.failure.map(|value| value.code.clone()),
            failure_summary_redacted: update
                .failure
                .and_then(|value| make_graph_runtime_failure_summary(&value.code).summary_redacted),
            started_at: resolved_started_at,
        },
    );
}

#[must_use]
pub(crate) fn extraction_lifecycle_from_record(
    record: &RuntimeGraphExtractionRecordRow,
) -> GraphExtractionLifecycle {
    extraction_lifecycle_from_json(record.raw_output_json.get("lifecycle"))
}

#[must_use]
pub(crate) fn extraction_recovery_summary_from_record(
    record: &RuntimeGraphExtractionRecordRow,
) -> Option<ExtractionRecoverySummary> {
    extraction_recovery_summary_from_json(record.raw_output_json.get("recovery_summary"))
}

pub(crate) fn extraction_lifecycle_from_json(
    value: Option<&serde_json::Value>,
) -> GraphExtractionLifecycle {
    value.and_then(|value| serde_json::from_value(value.clone()).ok()).unwrap_or_default()
}

pub(crate) fn extraction_recovery_summary_from_json(
    value: Option<&serde_json::Value>,
) -> Option<ExtractionRecoverySummary> {
    value.and_then(|value| serde_json::from_value(value.clone()).ok())
}
