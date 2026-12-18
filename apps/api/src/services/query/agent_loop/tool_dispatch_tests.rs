use super::*;

#[test]
fn model_selected_grounded_answer_call_is_dispatched_not_owned_by_the_runtime() {
    // The ordinary portal turn authorizes `grounded_answer` like every other
    // answer-surface tool: the model's call reaches dispatch instead of being
    // refused as a runtime-owned sequence, and the shared duplicate/no-progress
    // budgets still apply to a repeat.
    let call = grounded_tool_call("call-1", "focused subquestion");
    let mut seen = BTreeMap::new();
    let (pending, outcomes) = prepare_focused_turn(std::slice::from_ref(&call), &mut seen);

    assert_eq!(pending.len(), 1);
    assert!(outcomes[0].is_none(), "no runtime-ownership refusal is produced for a model call");
}

/// One grounded-answer tool call under the workspace-a scope every
/// effective-payload test shares; only the id and raw query vary.
fn grounded_tool_call(id: &str, query: &str) -> ChatToolCall {
    ChatToolCall {
        id: id.to_string(),
        name: GROUNDED_ANSWER_TOOL_NAME.to_string(),
        arguments_json: serde_json::json!({
            "library": "workspace-a/library-b",
            "query": query,
            "topK": 8
        })
        .to_string(),
    }
}

/// The single-turn argument context shared by the effective-payload tests.
fn agent_tool_argument_context(user_question: &'static str) -> AgentToolArgumentContext<'static> {
    AgentToolArgumentContext {
        user_question,
        contextual_follow_up: false,
        grounded_top_k: 8,
        library_ref: "workspace-a/library-b",
        grounded_answer_tool_history: &[],
    }
}

fn focused_agent_tool_argument_context() -> AgentToolArgumentContext<'static> {
    agent_tool_argument_context("focused subquestion")
}

/// Prepare one tool-call batch under the shared focused context, returning the
/// pending calls plus the batch's outcome slots.
fn prepare_focused_turn(
    tool_calls: &[ChatToolCall],
    seen: &mut BTreeMap<String, EffectiveToolPayloadEntry>,
) -> (Vec<PendingAgentToolCall>, Vec<Option<ToolExecutionOutcome>>) {
    let mut outcomes = vec![None; tool_calls.len()];
    let pending = prepare_agent_tool_calls(
        tool_calls,
        focused_agent_tool_argument_context(),
        seen,
        &mut outcomes,
    );
    (pending, outcomes)
}

#[test]
fn source_tool_wait_is_bounded_by_remaining_turn_time_and_per_call_max() {
    assert_eq!(
        per_tool_call_wait_for_tool(SEARCH_DOCUMENTS_TOOL_NAME, Duration::from_secs(120)),
        PER_TOOL_CALL_MAX_WAIT
    );
    assert_eq!(
        per_tool_call_wait_for_tool(READ_DOCUMENT_TOOL_NAME, Duration::from_secs(2)),
        Duration::from_secs(2)
    );
}

#[test]
fn grounded_answer_wait_uses_the_remaining_turn_deadline() {
    let remaining = Duration::from_secs(150);
    assert_eq!(per_tool_call_wait_for_tool(GROUNDED_ANSWER_TOOL_NAME, remaining), remaining);
}

// GUARD 1 — per-tool-call timeout.
#[tokio::test]
async fn hanging_tool_future_times_out_within_budget_with_structured_error() {
    // A future that never resolves must yield a structured timeout error
    // within the (small, real-time) budget rather than hang the loop.
    let wait = Duration::from_millis(20);
    let hanging = async {
        std::future::pending::<()>().await;
        synthetic_success_outcome()
    };
    let outcome =
        run_tool_call_within_budget(&test_invocation(), hanging, wait, "search_documents", 3).await;
    assert!(outcome.is_error);
    assert!(!outcome.is_replay);
    let message = outcome.result_text.unwrap_or_default();
    assert!(
        message.contains("timed out") && message.contains("search_documents"),
        "expected a structured timeout error, got: {message}"
    );
    assert_eq!(
        outcome
            .result_json
            .as_ref()
            .and_then(|json| json.get("structuredContent"))
            .and_then(|structured| structured.get("errorKind"))
            .and_then(serde_json::Value::as_str),
        Some("agent_tool_timeout")
    );
    assert_eq!(
        outcome
            .result_json
            .as_ref()
            .and_then(|json| json.get("structuredContent"))
            .and_then(|structured| structured.get("retryable"))
            .and_then(serde_json::Value::as_bool),
        Some(true)
    );
}

#[tokio::test]
async fn tool_call_within_budget_returns_real_outcome() {
    // A future that resolves before the budget passes its outcome through
    // untouched.
    let wait = Duration::from_secs(5);
    let quick = async { synthetic_success_outcome() };
    let outcome =
        run_tool_call_within_budget(&test_invocation(), quick, wait, "search_documents", 1).await;
    assert!(!outcome.is_error);
    assert_eq!(outcome.result_text.as_deref(), Some("ok"));
}

#[tokio::test]
async fn search_receipt_survives_timeout_but_not_refusal_or_replay() {
    use crate::{
        domains::billing::{
            BillingExecutionOwnerKind, BillingExecutionRef, KNOWLEDGE_SEARCH_EMBEDDING_CALL_KIND,
        },
        shared::provider_send::{
            ProviderSendAttribution, ProviderSendScope, claim_current_send_row,
            publish_current_send_row, release_current_send_row, with_provider_send,
        },
    };
    let kind = BillingExecutionOwnerKind::KnowledgeSearch;
    let call = ChatToolCall {
        id: "search".into(),
        name: SEARCH_DOCUMENTS_TOOL_NAME.into(),
        arguments_json: r#"{"libraries":["workspace-a/library-b"],"query":"focused subquestion"}"#
            .into(),
    };
    let mut state = McpAgentLoopState::for_tests();
    let mut observed = ObservedAgentToolOutcomes::default();
    let mut observe = |outcome: &ToolExecutionOutcome| {
        observe_agent_tool_outcome(
            &mut state,
            ObservedToolCall {
                call: &call,
                outcome,
                child_admission: ChildEvidenceAdmission::NotApplicable,
            },
            &mut observed,
        );
        observed.response_tool_calls.last().unwrap().billing_executions.clone().unwrap()
    };
    for (published, refused) in [(true, false), (false, false), (false, true)] {
        let invocation = test_invocation();
        let id = Uuid::now_v7();
        let owner = ProviderSendAttribution {
            workspace_id: invocation.parent.workspace_id,
            library_id: invocation.parent.library_id,
            owning_execution_kind: kind.as_str().into(),
            owning_execution_id: id,
            call_kind: KNOWLEDGE_SEARCH_EMBEDDING_CALL_KIND.into(),
            binding_id: Some(Uuid::now_v7()),
            provider_catalog_id: Uuid::now_v7(),
            model_catalog_id: Uuid::now_v7(),
            runtime_execution_id: None,
            runtime_task_kind: None,
        };
        let foreign = ProviderSendScope::new(
            ProviderSendAttribution { library_id: Uuid::now_v7(), ..owner.clone() },
            Uuid::now_v7(),
        );
        assert!(invocation.track_send(kind, foreign).is_err());
        let scope = ProviderSendScope::new(owner, Uuid::now_v7());
        assert!(
            invocation
                .track_send(BillingExecutionOwnerKind::McpDocumentRead, scope.clone())
                .is_err()
        );
        invocation.track_send(kind, scope.clone()).unwrap();
        assert!(invocation.track_send(kind, scope.clone()).is_err());
        assert_eq!(invocation.billing_execution(), None);
        let future = with_provider_send(scope, async {
            let send = claim_current_send_row().unwrap();
            if refused {
                release_current_send_row(false);
                return tool_execution_error("refused");
            }
            if published {
                publish_current_send_row(send);
            }
            std::future::pending().await
        });
        let outcome = run_tool_call_within_budget(
            &invocation,
            future,
            Duration::from_millis(20),
            &call.name,
            1,
        )
        .await;
        assert!(outcome.is_error);
        let reference =
            BillingExecutionRef { owning_execution_kind: kind, owning_execution_id: id };
        assert_eq!(observe(&outcome), if refused { vec![] } else { vec![reference] });
        if published {
            let mut seen = BTreeMap::new();
            let calls = std::slice::from_ref(&call);
            let (pending, _) = prepare_focused_turn(calls, &mut seen);
            let mut success = synthetic_success_outcome();
            success.billing_execution = Some(reference);
            success.result_json = Some(
                serde_json::json!({"billingExecutions":[{"owningExecutionId": Uuid::now_v7()}]}),
            );
            assert_eq!(observe(&success), [reference]);
            record_effective_tool_payload_outcome(
                &mut seen,
                pending[0].fingerprint.clone().unwrap(),
                raw_tool_call_argument_key(&call.arguments_json),
                &success,
            );
            let (pending, replay) = prepare_focused_turn(calls, &mut seen);
            assert!(pending.is_empty());
            let replay = replay[0].as_ref().unwrap();
            assert!(replay.is_replay);
            assert!(observe(replay).is_empty());
        }
    }
}

// GUARD 1 — a timed-out call's error outcome clears the dedup fingerprint so
// a retry of the same call is not suppressed.
#[tokio::test]
async fn timed_out_tool_call_clears_dedup_fingerprint() {
    let call = grounded_tool_call("call-1", "how to configure the gateway?");
    let mut seen = BTreeMap::new();
    let mut outcomes = vec![None; 1];
    let pending = prepare_agent_tool_calls(
        std::slice::from_ref(&call),
        agent_tool_argument_context("how to configure the gateway?"),
        &mut seen,
        &mut outcomes,
    );
    let fingerprint = pending[0].fingerprint.clone().expect("fingerprint");
    let raw_args_key = raw_tool_call_argument_key(&call.arguments_json);

    let invocation = test_invocation();
    let child = test_execution(Uuid::now_v7());
    let wait = Duration::from_millis(20);
    let hanging = async {
        invocation.child.set(child).unwrap();
        std::future::pending::<()>().await;
        synthetic_success_outcome()
    };
    let outcome = run_tool_call_within_budget(&invocation, hanging, wait, &call.name, 1).await;
    assert!(outcome.is_error);
    assert_eq!(outcome.child, Some(child));
    let mut state = McpAgentLoopState::for_tests();
    let mut observed = ObservedAgentToolOutcomes::default();
    for failed in [&tool_execution_error("refused before admission"), &outcome] {
        observe_agent_tool_outcome(
            &mut state,
            ObservedToolCall {
                call: &call,
                outcome: failed,
                child_admission: ChildEvidenceAdmission::NotApplicable,
            },
            &mut observed,
        );
    }
    assert_eq!(observed.response_tool_calls[0].child_started_before_error, Some(false));
    assert_eq!(observed.response_tool_calls[1].child_started_before_error, Some(true));
    assert_eq!(observed.child_query_execution_ids, [child.query_execution_id]);
    assert_eq!(observed.child_runtime_execution_ids, [child.runtime_execution_id]);
    assert!(state.child_query_execution_ids.is_empty());
    record_effective_tool_payload_outcome(&mut seen, fingerprint, raw_args_key, &outcome);

    // The identical call must run again, not be suppressed as a duplicate.
    let mut retry_outcomes = vec![None; 1];
    let retry_pending = prepare_agent_tool_calls(
        std::slice::from_ref(&call),
        agent_tool_argument_context("how to configure the gateway?"),
        &mut seen,
        &mut retry_outcomes,
    );
    assert_eq!(retry_pending.len(), 1);
    assert!(retry_outcomes[0].is_none(), "retry must not be suppressed after a timeout");
}

// GUARD 2 — no-progress early-stop.
#[test]
fn no_progress_iterations_force_final_after_limit() {
    let mut streak = 0usize;
    let mut force_final = false;
    // `NO_PROGRESS_ITERATION_LIMIT` consecutive error/replay-only iterations
    // route into the forced-final path.
    for _ in 0..NO_PROGRESS_ITERATION_LIMIT {
        let (next, force) = next_no_progress_state(streak, false);
        streak = next;
        force_final = force_final || force;
    }
    assert!(force_final);
    assert_eq!(streak, NO_PROGRESS_ITERATION_LIMIT);
    // The forced final answer carries the observable `NoProgress` stop
    // reason, distinct from deadline/iteration-cap.
    assert_eq!(final_answer_stop_reason(true), AgentStopReason::NoProgress);
}

#[test]
fn image_is_attached_once_and_never_used_as_text_evidence() {
    let source = (Uuid::now_v7(), Uuid::now_v7());
    let call = ChatToolCall {
        id: "image".into(),
        name: tools::document_image::VIEW_DOCUMENT_IMAGE_TOOL_NAME.into(),
        arguments_json: serde_json::json!({"documentId": source.0}).to_string(),
    };
    let mut bytes = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(2, 2).write_to(&mut bytes, image::ImageFormat::Png).unwrap();
    let image =
        crate::integrations::llm::ToolImage::new(source, "image/png", bytes.into_inner()).unwrap();
    let mut outcome = synthetic_success_outcome();
    outcome.image = Some(image.clone());
    let mut budget = ImageBudget::for_messages(&[]);
    let mut unbound = outcome.clone();
    budget.admit(&mut unbound);
    assert!(unbound.is_error && unbound.image.is_none());
    outcome.has_protected_documents = true;
    budget.admit(&mut outcome);
    let mut state = McpAgentLoopState::for_tests();
    let mut observed = ObservedAgentToolOutcomes::default();
    observe_agent_tool_outcome(
        &mut state,
        ObservedToolCall {
            call: &call,
            outcome: &outcome,
            child_admission: ChildEvidenceAdmission::NotApplicable,
        },
        &mut observed,
    );
    assert_eq!(state.messages[0].tool_image.as_ref().unwrap().byte_len(), image.byte_len());
    assert_eq!(state.messages[0].tool_image.as_ref().unwrap().source, source);
    assert!(state.evidence_manifest.sources.is_empty());
    assert!(state.assistant_grounding.document_references.is_empty());
    let mut seen = BTreeMap::new();
    let calls = std::slice::from_ref(&call);
    let (pending, _) = prepare_focused_turn(calls, &mut seen);
    record_effective_tool_payload_outcome(
        &mut seen,
        pending[0].fingerprint.clone().unwrap(),
        raw_tool_call_argument_key(&call.arguments_json),
        &outcome,
    );
    let (pending, results) = prepare_focused_turn(calls, &mut seen);
    assert!(pending.is_empty());
    let replay = results[0].as_ref().unwrap();
    assert!(replay.is_replay && replay.has_protected_documents);
    assert!(replay.image.is_none());
    assert_eq!(replay.message_content, outcome.message_content);
    let full = vec![
        state.messages[0].clone();
        crate::services::query::execution::semantic_verification::MAX_SOURCE_ENTRIES
    ];
    ImageBudget::for_messages(&full).admit(&mut outcome);
    assert!(outcome.is_error && outcome.image.is_none());
}

#[test]
fn one_no_progress_iteration_below_limit_does_not_force_final() {
    // A single miss must not trip the guard when the limit is above one.
    let (streak, force_final) = next_no_progress_state(0, false);
    assert_eq!(streak, 1);
    assert_eq!(force_final, NO_PROGRESS_ITERATION_LIMIT <= 1);
}

// GUARD 2 — a successful NEW tool result resets the no-progress counter.
#[test]
fn successful_new_tool_result_resets_no_progress_counter() {
    // Build a streak just under the limit, then a progress iteration resets
    // it so the loop is given a fresh window.
    let mut streak = NO_PROGRESS_ITERATION_LIMIT.saturating_sub(1);
    let (reset_streak, force_after_progress) = next_no_progress_state(streak, true);
    assert_eq!(reset_streak, 0);
    assert!(!force_after_progress);
    streak = reset_streak;
    // After the reset, a single fresh miss must not immediately force final
    // (proving the counter restarted rather than carrying over).
    let (after_miss, force_after_miss) = next_no_progress_state(streak, false);
    assert_eq!(after_miss, 1);
    assert_eq!(force_after_miss, NO_PROGRESS_ITERATION_LIMIT <= 1);
}

#[test]
fn completed_effective_tool_payload_replays_cached_result() {
    // A duplicate of a COMPLETED call replays the stored data instead of a
    // refusal, so the agent gets the answer it asked for.
    let tool_calls = vec![grounded_tool_call("call-1", "focused subquestion")];
    let mut seen = BTreeMap::new();
    let (first_pending, _first_outcomes) = prepare_focused_turn(&tool_calls, &mut seen);
    let fingerprint = first_pending[0].fingerprint.clone().expect("fingerprint");
    let raw_args_key = raw_tool_call_argument_key(&tool_calls[0].arguments_json);

    // The original call completed successfully with a real answer body.
    let mut success = tool_execution_error("placeholder");
    success.is_error = false;
    success.message_content = "{\"answer\":\"edge service upgrade steps\"}".to_string();
    success.result_text = Some("edge service upgrade steps".to_string());
    success.child = Some(test_execution(Uuid::from_u128(31)));
    success.has_protected_documents = true;
    record_effective_tool_payload_outcome(&mut seen, fingerprint, raw_args_key, &success);

    let (second_pending, second_outcomes) = prepare_focused_turn(&tool_calls, &mut seen);

    assert!(second_pending.is_empty());
    let replay = second_outcomes[0].as_ref().expect("replayed outcome");
    assert!(!replay.is_error);
    assert!(replay.is_replay);
    assert_eq!(replay.child, success.child);
    assert!(replay.has_protected_documents);
    assert_eq!(replay.result_text.as_deref(), Some("edge service upgrade steps"));
    assert!(
        replay
            .result_text
            .as_deref()
            .is_some_and(|text| !text.contains("duplicate MCP tool call suppressed"))
    );
}

#[test]
fn completed_effective_tool_payload_tracking_is_turn_scoped() {
    let tool_calls = vec![grounded_tool_call("call-1", "focused subquestion")];
    let mut seen = BTreeMap::new();
    let (first_pending, first_outcomes) = prepare_focused_turn(&tool_calls, &mut seen);
    let fingerprint = first_pending[0].fingerprint.clone().expect("fingerprint");
    let raw_args_key = raw_tool_call_argument_key(&tool_calls[0].arguments_json);
    let mut success = synthetic_success_outcome();
    success.result_text = Some("cached body".to_string());
    record_effective_tool_payload_outcome(&mut seen, fingerprint, raw_args_key, &success);
    let (second_pending, second_outcomes) = prepare_focused_turn(&tool_calls, &mut seen);

    // The dedup entry is turn-scoped and persists across prepare rounds, so
    // the second identical call is not re-dispatched; it replays the cached
    // successful result instead of dead-ending.
    assert_eq!(first_pending.len(), 1);
    assert!(second_pending.is_empty());
    assert!(first_outcomes[0].is_none());
    let replay = second_outcomes[0].as_ref().expect("replayed outcome");
    assert!(!replay.is_error);
    assert_eq!(replay.result_text.as_deref(), Some("cached body"));
}

#[test]
fn duplicate_effective_tool_payload_can_retry_after_actual_error() {
    let tool_calls = vec![grounded_tool_call("call-1", "focused subquestion")];
    let mut seen = BTreeMap::new();
    let (first_pending, first_outcomes) = prepare_focused_turn(&tool_calls, &mut seen);
    let fingerprint = first_pending[0].fingerprint.clone().expect("fingerprint");
    let raw_args_key = raw_tool_call_argument_key(&tool_calls[0].arguments_json);
    let error = tool_execution_error("upstream timeout");
    record_effective_tool_payload_outcome(&mut seen, fingerprint, raw_args_key, &error);
    let (second_pending, second_outcomes) = prepare_focused_turn(&tool_calls, &mut seen);

    assert_eq!(first_pending.len(), 1);
    assert_eq!(second_pending.len(), 1);
    assert!(first_outcomes[0].is_none());
    assert!(second_outcomes[0].is_none());
}

#[test]
fn distinct_effective_tool_payloads_remain_allowed_in_one_turn() {
    let tool_calls = vec![grounded_tool_call("call-1", "focused subquestion B")];
    let mut seen = BTreeMap::new();
    let (first_pending, first_outcomes) =
        prepare_focused_turn(&[grounded_tool_call("call-0", "focused subquestion A")], &mut seen);
    let (second_pending, second_outcomes) = prepare_focused_turn(&tool_calls, &mut seen);

    assert_eq!(first_pending.len(), 1);
    assert_eq!(second_pending.len(), 1);
    assert!(first_outcomes[0].is_none());
    assert!(second_outcomes[0].is_none());
}
