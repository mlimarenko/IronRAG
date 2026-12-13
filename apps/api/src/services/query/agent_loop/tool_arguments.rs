use super::*;

#[cfg(test)]
pub(super) fn effective_tool_call_fingerprint(
    tool_name: &str,
    arguments_json: &str,
    user_question: &str,
    grounded_top_k: usize,
    library_ref: &str,
    grounded_answer_tool_history: &[ExternalConversationTurn],
) -> Option<String> {
    effective_tool_call_fingerprint_with_context(
        tool_name,
        arguments_json,
        AgentToolArgumentContext {
            user_question,
            contextual_follow_up: false,
            grounded_top_k,
            library_ref,
            grounded_answer_tool_history,
        },
    )
}

pub(super) fn effective_tool_call_fingerprint_with_context(
    tool_name: &str,
    arguments_json: &str,
    context: AgentToolArgumentContext<'_>,
) -> Option<String> {
    let mut arguments = serde_json::from_str::<Value>(arguments_json).ok()?;
    normalize_agent_tool_argument_types(tool_name, &mut arguments);
    validate_agent_tool_library_scope(tool_name, &arguments, context.library_ref).ok()?;
    apply_agent_tool_argument_defaults_with_context(tool_name, &mut arguments, context);
    let normalized_arguments = normalized_json_value(&arguments);
    let serialized = serde_json::to_string(&normalized_arguments).ok()?;
    Some(format!("{tool_name}:{serialized}"))
}

pub(super) fn normalized_json_value(value: &Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(items.iter().map(normalized_json_value).collect()),
        Value::Object(object) => {
            let mut sorted = serde_json::Map::new();
            let mut keys = object.keys().collect::<Vec<_>>();
            keys.sort();
            for key in keys {
                if let Some(item) = object.get(key) {
                    sorted.insert(key.clone(), normalized_json_value(item));
                }
            }
            Value::Object(sorted)
        }
        _ => value.clone(),
    }
}
