use std::{collections::HashSet, sync::Arc};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use crate::integrations::retry::ProviderCallError;

use super::{
    ChatCompletionStatus, ChatToolCall, ToolUseRequest, ToolUseResponse, UnifiedGateway,
    provider::ResolvedProviderRuntime, response::provider_usage_json,
};

pub(super) const TOOL_PATH: &str = "/responses";

/// Provider-originated items retained only for an in-memory tool continuation.
#[derive(Clone)]
pub struct OpenAiResponsesReplay(Arc<[Value]>);

impl std::fmt::Debug for OpenAiResponsesReplay {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("OpenAiResponsesReplay(<redacted>)")
    }
}

pub(super) fn request_body(
    request: &ToolUseRequest,
    resolved: &ResolvedProviderRuntime,
) -> Result<tokio_util::bytes::Bytes> {
    let mut input = Vec::new();
    let mut pending = HashSet::new();
    for message in &request.messages {
        match message.role.as_str() {
            "system" | "user" | "assistant" => {
                if let Some(replay) = &message.responses_replay {
                    if message.role != "assistant" {
                        bail!("Responses replay is only valid on assistant messages");
                    }
                    for item in replay.0.iter() {
                        if item["type"] == "function_call" {
                            let id = item["call_id"].as_str().context("missing replay call_id")?;
                            if !pending.insert(id.to_owned()) {
                                bail!("duplicate Responses call_id");
                            }
                        }
                        input.push(item.clone());
                    }
                } else {
                    if !message.tool_calls.is_empty() {
                        bail!("Responses tool calls require provider replay");
                    }
                    if let Some(content) = &message.content {
                        input.push(json!({"role": message.role, "content": content}));
                    }
                }
            }
            "tool" => {
                let id = message.tool_call_id.as_deref().context("tool result missing call_id")?;
                if !pending.remove(id) {
                    bail!("tool result has no matching Responses function call");
                }
                let output = message.content.as_deref().context("tool result missing content")?;
                let output = if let Some(image) = &message.tool_image {
                    json!([
                        {"type": "input_text", "text": output},
                        {"type": "input_image", "image_url": image.data_url()}
                    ])
                } else {
                    json!(output)
                };
                input
                    .push(json!({"type": "function_call_output", "call_id": id, "output": output}));
            }
            _ => bail!("unsupported Responses message role"),
        }
    }
    if !pending.is_empty() {
        bail!("Responses function calls require matching tool results");
    }

    let tools: Vec<Value> = request
        .tools
        .iter()
        .map(|tool| {
            json!({
                "type": "function", "name": tool.name, "description": tool.description,
                "parameters": tool.parameters, "strict": false
            })
        })
        .collect();
    let (temperature, top_p) =
        resolved.request_policy.sampling_params(request.temperature, request.top_p);
    let mut body = json!({
        "model": request.model_name, "input": input, "store": false,
        "include": ["reasoning.encrypted_content"]
    });
    let obj = body.as_object_mut().expect("object");
    if !tools.is_empty() {
        obj.insert("tools".into(), json!(tools));
        if let Some(choice) = resolved.request_policy.tool_choice(true, request.require_tool_call) {
            obj.insert("tool_choice".into(), json!(choice));
        }
    }
    if let Some(value) = temperature {
        obj.insert("temperature".into(), json!(value));
    }
    if let Some(value) = top_p {
        obj.insert("top_p".into(), json!(value));
    }
    if let Some(value) =
        resolved.request_policy.tool_max_output_tokens(request.max_output_tokens_override)
    {
        obj.insert("max_output_tokens".into(), json!(value));
    }
    if !request.extra_parameters_json.is_object() {
        bail!("provider extra parameters must be an object");
    }
    let extra = UnifiedGateway::upstream_extra_parameters(
        &request.extra_parameters_json,
        resolved.reasoning_wire,
    );
    for (key, value) in extra.as_object().context("provider extra parameters must be an object")? {
        match key.as_str() {
            "reasoning_effort" => {
                obj.insert("reasoning".into(), json!({"effort": value}));
            }
            "verbosity" if matches!(value, Value::String(_) | Value::Null) => {
                obj.insert("text".into(), json!({"verbosity": value}));
            }
            "parallel_tool_calls" if matches!(value, Value::Bool(_) | Value::Null) => {
                obj.insert(key.clone(), value.clone());
            }
            "service_tier"
            | "metadata"
            | "prompt_cache_key"
            | "prompt_cache_retention"
            | "safety_identifier" => {
                obj.insert(key.clone(), value.clone());
            }
            "store" | "background" if value.as_bool() == Some(false) => {}
            "n" if value.as_u64() == Some(1) => {}
            _ => bail!("unsupported parameter for OpenAI Responses"),
        }
    }
    obj.entry("service_tier").or_insert(json!("default"));
    super::request::serialize_request_body(&body)
}

pub(super) fn parse_response(
    body: &Value,
    provider_kind: &str,
    model_name: &str,
) -> std::result::Result<ToolUseResponse, ProviderCallError> {
    let status = body["status"]
        .as_str()
        .ok_or_else(|| ProviderCallError::protocol("Responses response missing status"))?;
    let output = body["output"]
        .as_array()
        .ok_or_else(|| ProviderCallError::protocol("Responses response missing output"))?;
    let mut completion_status = match status {
        "completed" => ChatCompletionStatus::Complete,
        "incomplete" if body["incomplete_details"]["reason"] == "content_filter" => {
            ChatCompletionStatus::Refused
        }
        "incomplete" if body["incomplete_details"]["reason"] == "max_output_tokens" => {
            ChatCompletionStatus::Truncated
        }
        _ => return Err(ProviderCallError::protocol("Responses generation did not complete")),
    };
    let mut text = String::new();
    let mut calls = Vec::new();
    let mut replay = Vec::new();
    let mut ids = HashSet::new();
    for item in output {
        match item["type"].as_str() {
            Some("reasoning") => {
                if let (Some(id), Some(encrypted)) =
                    (item["id"].as_str(), item["encrypted_content"].as_str())
                {
                    if !encrypted.is_empty() && !id.is_empty() {
                        replay.push(json!({"type":"reasoning", "id":id, "summary":[], "encrypted_content":encrypted}));
                    }
                }
            }
            Some("message") => {
                if status == "completed"
                    && item["status"].as_str().is_some_and(|s| s != "completed")
                {
                    return Err(ProviderCallError::protocol("Responses message is not complete"));
                }
                let parts = item["content"].as_array().ok_or_else(|| {
                    ProviderCallError::protocol("Responses message missing content")
                })?;
                let mut item_text = String::new();
                for part in parts {
                    match part["type"].as_str() {
                        Some("output_text") => {
                            item_text.push_str(part["text"].as_str().ok_or_else(|| {
                                ProviderCallError::protocol("Responses output text missing text")
                            })?)
                        }
                        Some("refusal") => completion_status = ChatCompletionStatus::Refused,
                        _ => {
                            return Err(ProviderCallError::protocol(
                                "unsupported Responses message content",
                            ));
                        }
                    }
                }
                text.push_str(&item_text);
                if !item_text.is_empty() {
                    let mut message = json!({"role":"assistant", "content":item_text});
                    if let Some(phase @ ("commentary" | "final_answer")) = item["phase"].as_str() {
                        message["phase"] = json!(phase);
                    }
                    replay.push(message);
                }
            }
            Some("function_call") => {
                if status != "completed" {
                    continue;
                }
                if item["status"].as_str().is_some_and(|s| s != "completed") {
                    return Err(ProviderCallError::protocol(
                        "Responses function call is not complete",
                    ));
                }
                let id = item["call_id"].as_str().filter(|s| !s.is_empty()).ok_or_else(|| {
                    ProviderCallError::protocol("Responses function call missing call_id")
                })?;
                let name = item["name"].as_str().filter(|s| !s.is_empty()).ok_or_else(|| {
                    ProviderCallError::protocol("Responses function call missing name")
                })?;
                let arguments = item["arguments"].as_str().ok_or_else(|| {
                    ProviderCallError::protocol("Responses function call missing arguments")
                })?;
                if !ids.insert(id.to_owned()) {
                    return Err(ProviderCallError::protocol(
                        "duplicate Responses function call_id",
                    ));
                }
                calls.push(ChatToolCall {
                    id: id.into(),
                    name: name.into(),
                    arguments_json: arguments.into(),
                });
                replay.push(json!({"type":"function_call", "call_id":id, "name":name, "arguments":arguments}));
            }
            _ => return Err(ProviderCallError::protocol("unsupported Responses output item")),
        }
    }
    if completion_status != ChatCompletionStatus::Complete {
        calls.clear();
        replay.clear();
        if completion_status == ChatCompletionStatus::Refused {
            text.clear();
        }
    }
    let finish_reason = match completion_status {
        ChatCompletionStatus::Complete if !calls.is_empty() => "tool_calls",
        ChatCompletionStatus::Complete => "stop",
        ChatCompletionStatus::Refused => "content_filter",
        ChatCompletionStatus::Truncated => "length",
        ChatCompletionStatus::Unknown => {
            return Err(ProviderCallError::protocol("unknown Responses completion status"));
        }
    };
    let responses_replay = (!calls.is_empty()).then(|| OpenAiResponsesReplay(replay.into()));
    Ok(ToolUseResponse {
        provider_kind: provider_kind.into(),
        model_name: model_name.into(),
        output_text: text,
        tool_calls: calls,
        finish_reason: Some(finish_reason.into()),
        completion_status,
        usage_json: provider_usage_json(body),
        reasoning_content: None,
        responses_replay,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domains::provider_profiles::{
        ProviderAuthScheme, ProviderRequestPolicy, ProviderRuntimeProfile,
        ProviderStructuredOutputMode, ProviderTokenLimitParameter, ProviderToolProtocol,
    };
    use crate::integrations::llm::{ChatMessage, ChatToolDef};

    fn resolved() -> ResolvedProviderRuntime {
        ResolvedProviderRuntime {
            api_key: None,
            base_url: "https://example.invalid/v1".into(),
            allow_private_network: false,
            runtime: ProviderRuntimeProfile {
                kind: "openai".into(),
                tool_protocol: Some(ProviderToolProtocol::OpenAiResponses),
                auth_scheme: ProviderAuthScheme::Bearer,
                token_limit_parameter: ProviderTokenLimitParameter::MaxTokens,
                structured_output: ProviderStructuredOutputMode::Unsupported,
                chat_path: "/chat/completions".into(),
                embeddings_path: None,
                decision_path: None,
                models_path: None,
                score_criteria: vec![],
            },
            request_policy: ProviderRequestPolicy::default(),
            dispatch: None,
            reasoning_wire: None,
        }
    }

    fn request() -> ToolUseRequest {
        ToolUseRequest {
            provider_kind: "openai".into(),
            model_name: "model".into(),
            api_key_override: None,
            base_url_override: None,
            temperature: Some(0.5),
            top_p: None,
            max_output_tokens_override: Some(512),
            messages: vec![ChatMessage::user("hello")],
            tools: vec![ChatToolDef {
                name: "lookup".into(),
                description: "Find".into(),
                parameters: json!({"type":"object","properties":{"optional":{"type":"string"}}}),
            }],
            extra_parameters_json: json!({"reasoning_effort":"high","service_tier":"flex"}),
            require_tool_call: false,
            dispatch: None,
        }
    }

    #[test]
    fn first_request_maps_controls_and_tools() {
        let body: Value =
            serde_json::from_slice(&request_body(&request(), &resolved()).unwrap()).unwrap();
        assert_eq!(body["input"], json!([{"role":"user","content":"hello"}]));
        assert_eq!(body["store"], false);
        assert_eq!(body["include"], json!(["reasoning.encrypted_content"]));
        assert_eq!(body["reasoning"], json!({"effort":"high"}));
        assert_eq!(body["service_tier"], "flex");
        assert_eq!(body["max_output_tokens"], 512);
        assert_eq!(body["temperature"], 0.5);
        assert_eq!(
            body["tools"][0],
            json!({"type":"function","name":"lookup","description":"Find","parameters":{"type":"object","properties":{"optional":{"type":"string"}}},"strict":false})
        );
    }

    #[test]
    fn maps_provider_options_without_releasing_stateless_controls() {
        let mut request = request();
        request.extra_parameters_json = json!({
            "verbosity": "low", "parallel_tool_calls": false, "metadata": {"source": "fixture"},
            "prompt_cache_key": "fixture", "store": false, "background": false, "n": 1,
        });
        let body: Value =
            serde_json::from_slice(&request_body(&request, &resolved()).unwrap()).unwrap();
        assert_eq!(body["text"]["verbosity"], "low");
        assert_eq!(body["parallel_tool_calls"], false);
        assert_eq!(body["metadata"]["source"], "fixture");
        assert_eq!(body["prompt_cache_key"], "fixture");
        assert_eq!(body["store"], false);
        assert!(body.get("verbosity").is_none());
        assert!(body.get("background").is_none());
        assert!(body.get("n").is_none());
        for unsupported in [
            json!({"store":true}),
            json!({"background":true}),
            json!({"previous_response_id":"persisted"}),
            json!({"conversation":"persisted"}),
        ] {
            request.extra_parameters_json = unsupported;
            assert!(request_body(&request, &resolved()).is_err());
        }
    }

    #[test]
    fn tool_round_replays_order_and_exact_call_id() {
        let result = parse_response(&json!({
            "status":"completed",
            "output":[
                {"type":"reasoning","id":"rs_1","summary":[],"encrypted_content":"opaque"},
                {"type":"message","content":[{"type":"output_text","text":"Checking."}]},
                {"type":"function_call","status":"completed","call_id":"call_1","name":"lookup","arguments":"{}"}
            ],
            "usage":{"input_tokens":10,"output_tokens":5}, "service_tier":"default"
        }), "openai", "model").unwrap();
        assert_eq!(result.finish_reason.as_deref(), Some("tool_calls"));
        assert_eq!(result.usage_json["input_tokens"], 10);
        assert_eq!(result.usage_json["service_tier"], "default");
        assert!(!format!("{:?}", result.responses_replay).contains("opaque"));
        let mut assistant = ChatMessage::assistant_with_tool_calls(result.tool_calls);
        assistant.responses_replay = result.responses_replay;
        assert!(serde_json::to_value(&assistant).unwrap().get("responses_replay").is_none());
        let mut req = request();
        req.messages.push(assistant);
        req.messages.push(ChatMessage::tool_result("call_1", "lookup", "found"));
        let body: Value =
            serde_json::from_slice(&request_body(&req, &resolved()).unwrap()).unwrap();
        assert_eq!(body["input"][1]["encrypted_content"], "opaque");
        assert_eq!(body["input"][2]["content"], "Checking.");
        assert_eq!(body["input"][3]["call_id"], "call_1");
        assert_eq!(
            body["input"][4],
            json!({"type":"function_call_output","call_id":"call_1","output":"found"})
        );
        req.messages.last_mut().unwrap().tool_image = Some(
            super::super::ToolImage::new(
                (uuid::Uuid::now_v7(), uuid::Uuid::now_v7()),
                "image/png",
                super::super::types_tests::raster_bytes(image::ImageFormat::Png),
            )
            .unwrap(),
        );
        let body: Value =
            serde_json::from_slice(&request_body(&req, &resolved()).unwrap()).unwrap();
        assert_eq!(body["input"][4]["call_id"], "call_1");
        assert_eq!(body["input"][4]["output"][0], json!({"type":"input_text","text":"found"}));
        assert_eq!(body["input"][4]["output"][1]["type"], "input_image");
        super::super::types_tests::assert_png_data_url(&body["input"][4]["output"][1]["image_url"]);
        req.messages.last_mut().unwrap().tool_call_id = Some("wrong".into());
        assert!(request_body(&req, &resolved()).is_err());
        req.messages.pop();
        req.messages.push(ChatMessage::tool_result("wrong", "lookup", "found"));
        assert!(request_body(&req, &resolved()).is_err());
    }

    #[test]
    fn terminal_refusal_and_incomplete_never_dispatch_calls() {
        let call = json!({"type":"function_call","status":"completed","call_id":"c","name":"lookup","arguments":"{}"});
        let complete = parse_response(&json!({"status":"completed","output":[{"type":"message","content":[{"type":"output_text","text":"done"}]}]}), "openai", "model").unwrap();
        assert_eq!(complete.completion_status, ChatCompletionStatus::Complete);
        assert_eq!(complete.output_text, "done");
        let refused = parse_response(&json!({"status":"completed","output":[call, {"type":"message","content":[{"type":"refusal","refusal":"no"}]}]}), "openai", "model").unwrap();
        assert_eq!(refused.completion_status, ChatCompletionStatus::Refused);
        assert!(refused.tool_calls.is_empty());
        let incomplete = parse_response(&json!({"status":"incomplete","incomplete_details":{"reason":"max_output_tokens"},"output":[call]}), "openai", "model").unwrap();
        assert_eq!(incomplete.completion_status, ChatCompletionStatus::Truncated);
        assert!(incomplete.tool_calls.is_empty());
        let filtered = parse_response(&json!({"status":"incomplete","incomplete_details":{"reason":"content_filter"},"output":[]}), "openai", "model").unwrap();
        assert_eq!(filtered.completion_status, ChatCompletionStatus::Refused);
        assert!(
            parse_response(
                &json!({"status":"failed","output":[{"type":"message","content":[{"type":"output_text","text":"draft"}]}]}),
                "openai",
                "model"
            )
            .is_err()
        );
        assert!(
            parse_response(
                &json!({"status":"completed","output":[{"type":"web_search_call"}]}),
                "openai",
                "model"
            )
            .is_err()
        );
    }
}
