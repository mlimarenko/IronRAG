use super::*;
use crate::{
    domains::content::ContentSourceAccess,
    interfaces::http::mcp::{McpToolResult, tools::documents::COUNT_WORD_OCCURRENCES_TOOL_NAME},
    mcp_types::{McpReadDocumentResponse, McpReadabilityState, McpWordCountResponse},
};
use serde_json::json;

/// Consume only the native dispatcher result. The verifier rechecks the
/// publication and exact character interval against stored text.
pub(crate) fn native_document_read_reference(
    tool_name: &str,
    result: &McpToolResult,
) -> Option<AssistantGroundingDocumentReference> {
    if tool_name != READ_DOCUMENT_TOOL_NAME || result.is_error {
        return None;
    }
    let response: McpReadDocumentResponse =
        serde_json::from_value(result.structured_content.clone()).ok()?;
    if response.readability_state != McpReadabilityState::Readable {
        return None;
    }
    let revision_id = response.latest_revision_id?;
    let excerpt = response.content?;
    let total = response.total_content_length?;
    let length = response.slice_end_offset.checked_sub(response.slice_start_offset)?;
    if excerpt.trim().is_empty()
        || excerpt.chars().count() != length
        || response.slice_end_offset > total
    {
        return None;
    }
    let source_access = response
        .source_access
        .map(|access| serde_json::from_value::<ContentSourceAccess>(json!(access)))
        .transpose()
        .ok()?;
    Some(AssistantGroundingDocumentReference {
        document_id: response.document_id,
        revision_id: Some(revision_id),
        document_title: response.document_title,
        source_uri: response.source_uri,
        source_access,
        slice_start_offset: response.slice_start_offset,
        slice_end_offset: response.slice_end_offset,
        excerpt,
        rank: 1,
    })
}

pub(super) fn native_word_count_observation(
    tool_name: &str,
    native: &McpToolResult,
    projected: &McpToolResult,
) -> Option<McpWordCountResponse> {
    if tool_name != COUNT_WORD_OCCURRENCES_TOOL_NAME || native.is_error || projected.is_error {
        return None;
    }
    let mut observation: McpWordCountResponse =
        serde_json::from_value(projected.structured_content.clone()).ok()?;
    observation.exact_total()?;
    observation.witness =
        serde_json::from_value(native.structured_content.get("witness")?.clone()).ok()?;
    observation.witness.as_ref()?;
    Some(observation)
}

pub(super) fn debug_tool_result_json(result: &McpToolResult) -> Value {
    let full = serde_json::to_value(result).unwrap_or_else(|error| {
        json!({
            "structuredContent": {"errorKind": "serialization", "message": error.to_string()},
            "isError": true
        })
    });
    let Ok(serialized) = serde_json::to_string(&full) else {
        return full;
    };
    if serialized.chars().count() <= TOOL_DEBUG_RESULT_JSON_CHAR_LIMIT {
        return full;
    }
    json!({
        "content": tool_result_preview(&result.content)
            .map(|text| json!([{ "type": "text", "text": text }]))
            .unwrap_or_else(|| json!([])),
        "structuredContent": {
            "truncated": true,
            "clarification": result
                .structured_content
                .get("clarification")
                .cloned()
                .unwrap_or_else(|| json!({"required": false})),
            "jsonPrefix": compact_json_string(&result.structured_content, TOOL_DEBUG_RESULT_JSON_CHAR_LIMIT),
            "originalCharCount": serialized.chars().count()
        },
        "isError": result.is_error
    })
}

/// Keep typed source coordinates and the complete read cursor together.
/// A JSON prefix may cut off the address or continuation after the body.
pub(super) fn source_tool_result_for_model(
    tool_name: &str,
    result: &McpToolResult,
) -> Option<McpToolResult> {
    if result.is_error
        || !matches!(
            tool_name,
            SEARCH_DOCUMENTS_TOOL_NAME | READ_DOCUMENT_TOOL_NAME | COUNT_WORD_OCCURRENCES_TOOL_NAME
        )
    {
        return None;
    }

    let mut payload = result.structured_content.clone();
    if tool_name == COUNT_WORD_OCCURRENCES_TOOL_NAME
        && let Some(object) = payload.as_object_mut()
    {
        object.remove("witness");
    }
    let limit = TOOL_MODEL_STRUCTURED_JSON_CHAR_LIMIT;
    if !fits_model_json(&payload, limit) {
        match tool_name {
            SEARCH_DOCUMENTS_TOOL_NAME => {
                if let Some(hits) = payload.get_mut("hits").and_then(Value::as_array_mut) {
                    for hit in hits {
                        omit_model_reference_lists(hit);
                    }
                }
                bound_model_result_list(&mut payload, "hits", "omittedHits", limit);
            }
            READ_DOCUMENT_TOOL_NAME => omit_model_reference_lists(&mut payload),
            COUNT_WORD_OCCURRENCES_TOOL_NAME => {
                bound_model_result_list(&mut payload, "evidence", "omittedEvidenceRows", limit);
                if payload.get("omittedEvidenceRows").is_some() {
                    payload["evidenceTruncated"] = Value::Bool(true);
                }
            }
            _ => {}
        }
    }
    let is_error = !fits_model_json(&payload, limit);
    if is_error {
        payload = json!({
            "errorKind": "agent_tool_context_limit",
            "message": "The result exceeds the agent context limit. Request a smaller window or fewer hits."
        });
    }
    Some(McpToolResult { content: Vec::new(), structured_content: payload, is_error })
}

fn omit_model_reference_lists(payload: &mut Value) {
    let Some(object) = payload.as_object_mut() else { return };
    let mut omitted = false;
    for key in [
        "chunkReferences",
        "technicalFactReferences",
        "entityReferences",
        "relationReferences",
        "evidenceReferences",
    ] {
        omitted |= object.remove(key).is_some();
    }
    if omitted {
        object.insert("referencesOmitted".to_string(), Value::Bool(true));
    }
}

fn bound_model_result_list(payload: &mut Value, field: &str, omitted_field: &str, limit: usize) {
    let mut omitted = 0_usize;
    while !fits_model_json(payload, limit) {
        if payload.get_mut(field).and_then(Value::as_array_mut).and_then(Vec::pop).is_none() {
            break;
        }
        omitted += 1;
        payload[omitted_field] = json!(omitted);
    }
}

fn fits_model_json(payload: &Value, limit: usize) -> bool {
    serde_json::to_string(payload).is_ok_and(|text| text.chars().count() <= limit)
}

pub(super) fn compact_json_string(value: &Value, char_limit: usize) -> String {
    let serialized = match serde_json::to_string(value) {
        Ok(serialized) => serialized,
        Err(error) => {
            return json!({
                "truncated": true,
                "errorKind": "serialization",
                "message": error.to_string()
            })
            .to_string();
        }
    };
    if serialized.chars().count() <= char_limit {
        serialized
    } else {
        json!({
            "truncated": true,
            "jsonPrefix": serialized.chars().take(char_limit).collect::<String>(),
            "originalCharCount": serialized.chars().count()
        })
        .to_string()
    }
}

pub(super) fn tool_result_model_message(tool_name: &str, result: &McpToolResult) -> String {
    let content = tool_result_preview_with_limit(
        &result.content,
        if tool_name == GROUNDED_ANSWER_TOOL_NAME {
            TOOL_MODEL_GROUNDED_ANSWER_CONTENT_CHAR_LIMIT
        } else {
            TOOL_MODEL_DEFAULT_CONTENT_CHAR_LIMIT
        },
    )
    .map_or_else(|| json!([]), |text| json!([{ "type": "text", "text": text }]));
    let structured_content = if tool_name == GROUNDED_ANSWER_TOOL_NAME {
        compact_grounded_answer_structured_content_for_model(
            &result.structured_content,
            TOOL_MODEL_STRUCTURED_JSON_CHAR_LIMIT,
        )
    } else {
        compact_structured_content_for_model(&result.structured_content)
    };
    json!({
        "content": content,
        "structuredContent": structured_content,
        "isError": result.is_error
    })
    .to_string()
}

pub(super) fn parse_grounded_answer_completion_envelope(
    structured_content: &Value,
) -> Option<GroundedAnswerCompletionEnvelope> {
    match GroundedAnswerCompletionEnvelope::from_structured_content(structured_content) {
        Ok(envelope) => Some(envelope),
        Err(error) => {
            tracing::warn!(%error, "grounded answer completion envelope rejected");
            None
        }
    }
}

pub(super) fn try_parse_grounded_answer_completion_envelope(
    structured_content: &Value,
) -> Option<GroundedAnswerCompletionEnvelope> {
    GroundedAnswerCompletionEnvelope::from_structured_content(structured_content).ok()
}
