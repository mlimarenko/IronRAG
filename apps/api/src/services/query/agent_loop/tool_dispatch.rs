use super::*;
use crate::integrations::llm::ToolImage;
use crate::interfaces::http::mcp::tools::document_image::{
    HARD_MAX_IMAGE_BYTES, VIEW_DOCUMENT_IMAGE_TOOL_NAME,
};
use crate::interfaces::http::mcp::tools::source_evidence::{
    admitted_search_document_references, admitted_source_texts,
};

#[derive(Debug, Clone)]
pub(super) struct ToolExecutionOutcome {
    pub(super) arguments_json: Option<String>,
    pub(super) requested_arguments_json: Option<String>,
    pub(super) message_content: String,
    pub(super) image: Option<ToolImage>,
    pub(super) result_text: Option<String>,
    pub(super) result_json: Option<Value>,
    pub(super) source_texts: Vec<String>,
    pub(super) document_references: Vec<AssistantGroundingDocumentReference>,
    pub(super) has_protected_documents: bool,
    pub(super) word_count: Option<Box<crate::mcp_types::McpWordCountResponse>>,
    pub(super) is_error: bool,
    pub(super) is_replay: bool,
    pub(super) duration_ms: u64,
    pub(super) child: Option<QueryProviderExecutionContext>,
    pub(super) billing_execution: Option<crate::domains::billing::BillingExecutionRef>,
}

/// All earlier tool images are still present in the same live model transcript.
pub(super) struct ImageBudget {
    bytes_left: usize,
    images_left: usize,
    pixels_left: u64,
}

impl ImageBudget {
    pub(super) fn for_messages(messages: &[ChatMessage]) -> Self {
        let mut budget = Self {
            bytes_left: HARD_MAX_IMAGE_BYTES,
            pixels_left: crate::integrations::extraction_protocol::MAX_PIXELS,
            images_left:
                crate::services::query::execution::semantic_verification::MAX_SOURCE_ENTRIES,
        };
        for image in messages.iter().filter_map(|message| message.tool_image.as_ref()) {
            budget.bytes_left = budget.bytes_left.saturating_sub(image.byte_len());
            budget.pixels_left = budget.pixels_left.saturating_sub(image.pixels);
            budget.images_left = budget.images_left.saturating_sub(1);
        }
        budget
    }

    pub(super) fn admit(&mut self, outcome: &mut ToolExecutionOutcome) {
        let Some(image) = &outcome.image else { return };
        if !outcome.has_protected_documents || outcome.is_error {
            *outcome = tool_execution_error("document binding failed");
            return;
        }
        if self.images_left == 0
            || image.byte_len() > self.bytes_left
            || image.pixels > self.pixels_left
        {
            *outcome =
                tool_execution_error("Image omitted: this turn's image budget is exhausted.");
            return;
        }
        self.bytes_left -= image.byte_len();
        self.pixels_left -= image.pixels;
        self.images_left -= 1;
    }
}

#[test]
fn image_budget_charges_each_dimension_inclusively_across_calls() {
    let mut bytes = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(2, 3).write_to(&mut bytes, image::ImageFormat::Png).unwrap();
    let image =
        ToolImage::new((Uuid::now_v7(), Uuid::now_v7()), "image/png", bytes.into_inner()).unwrap();
    let mut outcome = synthetic_success_outcome();
    outcome.has_protected_documents = true;
    outcome.image = Some(image.clone());
    for (bytes_left, pixels_left) in [(image.byte_len(), 12), (image.byte_len() * 2, 6)] {
        let mut budget = ImageBudget { bytes_left, images_left: 2, pixels_left };
        let mut first = outcome.clone();
        budget.admit(&mut first);
        assert!(!first.is_error && first.image.is_some());
        let mut next = outcome.clone();
        budget.admit(&mut next);
        assert!(next.is_error && next.image.is_none());
    }
}

/// Per-iteration dispatch inputs for [`execute_tool_calls`]: the model's tool
/// calls plus the budget, scope and dedup state for this batch.
pub(super) struct AgentToolDispatch<'a> {
    pub(super) iteration: usize,
    pub(super) tool_calls: &'a [ChatToolCall],
    pub(super) max_parallel_actions: usize,
    pub(super) deadline_started: Instant,
    pub(super) allowed_tool_names: &'a BTreeSet<String>,
    pub(super) image_budget: ImageBudget,
}

pub(super) async fn execute_tool_calls(
    input: McpToolAgentTurnInput<'_>,
    dispatch: AgentToolDispatch<'_>,
    seen_effective_payloads: &mut BTreeMap<String, EffectiveToolPayloadEntry>,
) -> Vec<ToolExecutionOutcome> {
    let AgentToolDispatch {
        iteration,
        tool_calls,
        max_parallel_actions,
        deadline_started,
        allowed_tool_names,
        mut image_budget,
    } = dispatch;
    let mut outcomes: Vec<Option<ToolExecutionOutcome>> = vec![None; tool_calls.len()];
    let pending_calls = prepare_agent_tool_calls(
        tool_calls,
        AgentToolArgumentContext {
            user_question: input.user_question,
            contextual_follow_up: input.contextual_follow_up,
            grounded_top_k: input.grounded_answer_top_k,
            library_ref: input.library_ref,
            grounded_answer_tool_history: input.grounded_answer_tool_history,
        },
        seen_effective_payloads,
        &mut outcomes,
    );

    let has_images =
        pending_calls.iter().any(|pending| pending.call.name == VIEW_DOCUMENT_IMAGE_TOOL_NAME);
    let pending = stream::iter(pending_calls).map(|pending| {
        let input = input.clone();
        async move {
            let started_at = Instant::now();
            emit_activity(
                &input.activity_tx,
                AgentLoopActivityEvent::ToolCallStarted {
                    iteration,
                    tool_name: pending.call.name.clone(),
                },
            );
            let outcome = match deadline_remaining(deadline_started, input.deadline) {
                Some(remaining) => {
                    // Bound the per-tool-call wait by the smaller of the
                    // remaining turn deadline and the configured per-tool-call
                    // max, so one hung tool future can never run past every
                    // budget. On timeout produce a structured error outcome;
                    // the error path clears the dedup fingerprint so a retry
                    // of the same call is not suppressed.
                    let per_call_wait = per_tool_call_wait_for_tool(&pending.call.name, remaining);
                    let invocation = UiToolInvocation::new(input.execution_context);
                    Box::pin(run_tool_call_within_budget(
                        &invocation,
                        execute_one_tool_call(
                            &input,
                            &pending.call,
                            allowed_tool_names,
                            &invocation,
                        ),
                        per_call_wait,
                        &pending.call.name,
                        iteration,
                    ))
                    .await
                }
                None => tool_execution_error(format!(
                    "tool '{}' was not started because the assistant turn deadline expired",
                    pending.call.name
                )),
            };
            let elapsed_ms = started_at.elapsed().as_millis().try_into().unwrap_or(u64::MAX);
            let raw_args_key = raw_tool_call_argument_key(&pending.call.arguments_json);
            (pending.index, pending.fingerprint, raw_args_key, outcome, elapsed_ms)
        }
    });
    // Charge images in call order, discarding over-budget bytes before caching
    // or accumulating the rest of the batch.
    let mut pending_results = if has_images {
        pending.buffered(max_parallel_actions).left_stream()
    } else {
        pending.buffer_unordered(max_parallel_actions).right_stream()
    };
    while let Some((pending_index, fingerprint, raw_args_key, mut outcome, elapsed_ms)) =
        pending_results.next().await
    {
        image_budget.admit(&mut outcome);
        outcome.duration_ms = elapsed_ms;
        emit_activity(
            &input.activity_tx,
            AgentLoopActivityEvent::ToolCallFinished {
                iteration,
                tool_name: tool_calls[pending_index].name.clone(),
                elapsed_ms,
                is_error: outcome.is_error,
                child_execution_id: outcome
                    .child
                    .filter(|_| !outcome.is_error)
                    .map(|child| child.query_execution_id),
            },
        );
        if let Some(fingerprint) = fingerprint {
            record_effective_tool_payload_outcome(
                seen_effective_payloads,
                fingerprint,
                raw_args_key,
                &outcome,
            );
        }
        outcomes[pending_index] = Some(outcome);
    }

    // A cached result was bound at acquisition, but its grants can change between calls.
    for outcome in &mut outcomes {
        let Some(cached) = outcome.as_ref().filter(|value| value.is_replay) else {
            continue;
        };
        if cached.has_protected_documents
            && crate::interfaces::http::authorization::ensure_live_query_admitted_search_visible(
                input.auth,
                input.state,
                input.execution_context.query_execution_id,
                input.execution_context.workspace_id,
                input.library_id,
            )
            .await
            .is_err()
        {
            *outcome = Some(tool_execution_error("document binding failed"));
        }
    }

    outcomes
        .into_iter()
        .map(|outcome| {
            outcome.unwrap_or_else(|| {
                tool_execution_error("internal agent tool dispatcher did not return a result")
            })
        })
        .collect()
}

#[derive(Debug, Clone)]
pub(super) enum EffectiveToolPayloadState {
    InFlight,
    Completed(Box<ToolExecutionOutcome>),
}

/// One entry in the cross-iteration dedup map keyed by the *effective*
/// (post-normalization) fingerprint. `raw_args_key` is the stable hash of
/// the *raw* arguments the model actually sent, so two distinct raw queries
/// that normalize to the same effective fingerprint are not confused for each
/// other: only a genuine raw duplicate is suppressed, while a distinct raw call
/// replays a prior successful result (or runs on its own when none exists yet).
#[derive(Debug, Clone)]
pub(super) struct EffectiveToolPayloadEntry {
    pub(super) raw_args_key: String,
    pub(super) state: EffectiveToolPayloadState,
}

/// How a pending call is dispatched after dedup classification.
pub(super) enum PreparedToolCallDisposition {
    /// Execute the call; record its outcome under `fingerprint` afterwards.
    Execute,
    /// Suppress as a genuine same-raw in-flight duplicate.
    SuppressDuplicate,
    /// Replay a prior successful call's cached result instead of executing.
    Replay(Box<ToolExecutionOutcome>),
}

#[derive(Debug, Clone)]
pub(super) struct PendingAgentToolCall {
    pub(super) index: usize,
    pub(super) call: ChatToolCall,
    pub(super) fingerprint: Option<String>,
}

pub(super) fn prepare_agent_tool_calls(
    tool_calls: &[ChatToolCall],
    context: AgentToolArgumentContext<'_>,
    seen_effective_payloads: &mut BTreeMap<String, EffectiveToolPayloadEntry>,
    outcomes: &mut [Option<ToolExecutionOutcome>],
) -> Vec<PendingAgentToolCall> {
    tool_calls
        .iter()
        .cloned()
        .enumerate()
        .filter_map(|(pending_index, call)| {
            let fingerprint = effective_tool_call_fingerprint_with_context(
                &call.name,
                &call.arguments_json,
                context,
            );
            if let Some(fingerprint) = &fingerprint {
                let raw_args_key = raw_tool_call_argument_key(&call.arguments_json);
                match classify_effective_tool_call(
                    seen_effective_payloads,
                    fingerprint,
                    &raw_args_key,
                ) {
                    PreparedToolCallDisposition::SuppressDuplicate => {
                        outcomes[pending_index] =
                            Some(tool_execution_error(duplicate_tool_call_message(&call.name)));
                        return None;
                    }
                    PreparedToolCallDisposition::Replay(payload) => {
                        outcomes[pending_index] = Some(*payload);
                        return None;
                    }
                    PreparedToolCallDisposition::Execute => {
                        seen_effective_payloads.insert(
                            fingerprint.clone(),
                            EffectiveToolPayloadEntry {
                                raw_args_key,
                                state: EffectiveToolPayloadState::InFlight,
                            },
                        );
                    }
                }
            }
            Some(PendingAgentToolCall { index: pending_index, call, fingerprint })
        })
        .collect::<Vec<_>>()
}

/// Decide how a pending tool call is dispatched given the dedup map.
///
/// The dedup map exists to curb genuine same-arguments spam, not to dead-end a
/// distinct raw call that merely *normalizes* to the same effective fingerprint
/// as an earlier call. Therefore:
/// - a genuine same-raw in-flight duplicate is suppressed (true spam);
/// - a same-raw completed duplicate replays the cached successful result;
/// - a distinct-raw call replays a prior *completed* result (effective args are
///   identical, so the answer is the same), or, when the colliding entry is
///   still in-flight (same iteration batch, no result yet), is allowed to run so
///   the model's distinct intent is never dead-ended.
pub(super) fn classify_effective_tool_call(
    seen_effective_payloads: &BTreeMap<String, EffectiveToolPayloadEntry>,
    fingerprint: &str,
    raw_args_key: &str,
) -> PreparedToolCallDisposition {
    let Some(entry) = seen_effective_payloads.get(fingerprint) else {
        return PreparedToolCallDisposition::Execute;
    };
    match &entry.state {
        EffectiveToolPayloadState::Completed(payload) => {
            PreparedToolCallDisposition::Replay(payload.clone())
        }
        EffectiveToolPayloadState::InFlight => {
            if entry.raw_args_key == raw_args_key {
                PreparedToolCallDisposition::SuppressDuplicate
            } else {
                PreparedToolCallDisposition::Execute
            }
        }
    }
}

pub(super) fn record_effective_tool_payload_outcome(
    seen_effective_payloads: &mut BTreeMap<String, EffectiveToolPayloadEntry>,
    fingerprint: String,
    raw_args_key: String,
    outcome: &ToolExecutionOutcome,
) {
    if outcome.is_error {
        seen_effective_payloads.remove(&fingerprint);
        return;
    }
    seen_effective_payloads.insert(
        fingerprint,
        EffectiveToolPayloadEntry {
            raw_args_key,
            state: EffectiveToolPayloadState::Completed(Box::new(ToolExecutionOutcome {
                arguments_json: None,
                requested_arguments_json: None,
                // The original image stays attached to its first call in this turn.
                image: None,
                is_replay: true,
                duration_ms: 0,
                billing_execution: None,
                ..outcome.clone()
            })),
        },
    );
}

/// Stable hash of the *raw* (pre-normalization) tool-call arguments, used to
/// tell genuine same-arguments duplicates apart from distinct raw calls that
/// happen to normalize to the same effective fingerprint. Unparseable JSON
/// falls back to the verbatim string so it still keys deterministically.
pub(super) fn raw_tool_call_argument_key(arguments_json: &str) -> String {
    match serde_json::from_str::<Value>(arguments_json) {
        Ok(value) => serde_json::to_string(&normalized_json_value(&value))
            .unwrap_or_else(|_| arguments_json.to_string()),
        Err(_) => arguments_json.to_string(),
    }
}

pub(super) fn duplicate_tool_call_message(tool_name: &str) -> String {
    format!(
        "duplicate MCP tool call suppressed: `{tool_name}` already used the same effective arguments in this model iteration; vary the sub-question, change arguments, or choose another MCP tool"
    )
}

pub(super) fn emit_activity(
    sender: &Option<Sender<AgentLoopActivityEvent>>,
    event: AgentLoopActivityEvent,
) {
    if let Some(sender) = sender {
        // Diagnostic activity must not back-pressure tool execution; the
        // authoritative transcript is still persisted in debug_iterations.
        let _ = sender.try_send(event);
    }
}

pub(super) async fn execute_one_tool_call(
    input: &McpToolAgentTurnInput<'_>,
    call: &ChatToolCall,
    allowed_tool_names: &BTreeSet<String>,
    invocation: &UiToolInvocation,
) -> ToolExecutionOutcome {
    if let Err(message) = validate_ui_agent_tool_allowed(&call.name, allowed_tool_names) {
        return tool_execution_error(message);
    }
    let mut arguments = match serde_json::from_str::<Value>(&call.arguments_json) {
        Ok(arguments) => arguments,
        Err(error) => {
            return invalid_mcp_tool_call_outcome(format!("invalid tool arguments JSON: {error}"));
        }
    };
    let requested_arguments = arguments.clone();
    normalize_agent_tool_argument_types(&call.name, &mut arguments);
    if let Err(message) =
        validate_agent_tool_library_scope(&call.name, &arguments, input.library_ref)
    {
        return tool_execution_error(message);
    }
    apply_agent_tool_argument_defaults_with_context(
        &call.name,
        &mut arguments,
        AgentToolArgumentContext {
            user_question: input.user_question,
            contextual_follow_up: input.contextual_follow_up,
            grounded_top_k: input.grounded_answer_top_k,
            library_ref: input.library_ref,
            grounded_answer_tool_history: input.grounded_answer_tool_history,
        },
    );

    let context = ToolCallContext {
        auth: input.auth,
        state: input.state,
        request_id: input.request_id,
        surface_kind: RuntimeSurfaceKind::Ui,
        ui: Some(invocation),
        // The agent loop runs inside a UI turn, not on an MCP session, so no
        // session-derived caller identity exists to publish.
        mcp: None,
    };
    let Some(output) = Box::pin(tools::call_named_tool(&call.name, context, &arguments)).await
    else {
        return tool_execution_error(format!("unsupported MCP answer tool '{}'", call.name));
    };
    let candidates = output
        .exact_chunk_windows
        .into_iter()
        .filter(|(window, _)| {
            window.workspace_id == input.execution_context.workspace_id
                && window.library_id == input.library_id
        })
        .collect::<Vec<_>>();
    let result = output.result;

    let mut projection = source_tool_result_for_model(&call.name, &result);
    let exact_chunk_windows = match projection.as_mut() {
        Some(projected) if !projected.is_error && !candidates.is_empty() => {
            project_whole_search_chunks(&mut projected.structured_content, &candidates)
        }
        _ => Vec::new(),
    };
    let model_result = projection.as_ref().unwrap_or(&result);
    let is_error = model_result.is_error;
    let result_text =
        tool_result_preview(if is_error { &model_result.content } else { &result.content });
    let mut image = None;
    let bindings = if call.name == VIEW_DOCUMENT_IMAGE_TOOL_NAME && !is_error {
        let Some(attachment) = output.document_image else {
            return tool_execution_error("invalid document image result");
        };
        let (document_id, revision_id) = attachment.source;
        image = Some(attachment);
        vec![(document_id, Some(revision_id))]
    } else if call.name == SEARCH_DOCUMENTS_TOOL_NAME && !is_error {
        // Debug retains the native result, which may contain hits omitted from
        // the bounded model projection. Bind those documents as well.
        let Ok(response) = serde_json::from_value::<crate::mcp_types::McpSearchDocumentsResponse>(
            result.structured_content.clone(),
        ) else {
            return tool_execution_error("invalid search document result");
        };
        response
            .hits
            .iter()
            .map(|hit| (hit.document_id, hit.latest_revision_id))
            .collect::<Vec<_>>()
    } else if call.name == READ_DOCUMENT_TOOL_NAME && !is_error {
        let Ok(response) = serde_json::from_value::<crate::mcp_types::McpReadDocumentResponse>(
            result.structured_content.clone(),
        ) else {
            return tool_execution_error("invalid document read result");
        };
        vec![(response.document_id, response.latest_revision_id)]
    } else {
        Vec::new()
    };
    if !bindings.is_empty() && !bind_tool_documents(input, &bindings).await {
        return tool_execution_error("document binding failed");
    }
    let message_content = tool_result_model_message(&call.name, model_result);
    let source_texts = admitted_source_texts(&call.name, model_result);
    let word_count = native_word_count_observation(&call.name, &result, model_result).map(Box::new);
    let mut document_references = match call.name.as_str() {
        SEARCH_DOCUMENTS_TOOL_NAME => admitted_search_document_references(model_result),
        READ_DOCUMENT_TOOL_NAME => {
            let reference = native_document_read_reference(&call.name, model_result);
            if reference.is_none()
                && !is_error
                && model_result.structured_content["content"]
                    .as_str()
                    .is_some_and(|text| !text.trim().is_empty())
            {
                return tool_execution_error(
                    "document text was returned without a valid source window",
                );
            }
            reference.into_iter().collect()
        }
        _ => Vec::new(),
    };
    attach_exact_chunk_windows(&mut document_references, &exact_chunk_windows);
    let result_json = Some(debug_tool_result_json(if is_error { model_result } else { &result }));
    let arguments_json = Some(arguments.to_string());
    let requested_arguments_json =
        (requested_arguments != arguments).then(|| call.arguments_json.clone());

    ToolExecutionOutcome {
        arguments_json,
        requested_arguments_json,
        message_content,
        image,
        result_text,
        result_json,
        source_texts,
        document_references,
        has_protected_documents: !bindings.is_empty(),
        word_count,
        is_error,
        is_replay: false,
        duration_ms: 0,
        child: None,
        billing_execution: None,
    }
}

pub(super) async fn bind_tool_documents(
    input: &McpToolAgentTurnInput<'_>,
    ids: &[(Uuid, Option<Uuid>)],
) -> bool {
    let execution = input.execution_context;
    if input.library_id != execution.library_id {
        return false;
    }
    match crate::infra::repositories::query_repository::record_execution_protected_documents(
        &input.state.persistence.postgres,
        execution.query_execution_id,
        execution.workspace_id,
        execution.library_id,
        ids,
    )
    .await
    {
        Ok(recorded) => recorded,
        Err(error) => {
            tracing::warn!(%error, "tool document binding failed");
            false
        }
    }
}
