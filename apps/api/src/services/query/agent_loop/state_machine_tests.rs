use super::*;
use serde_json::json;

#[test]
fn ui_agent_tool_defs_match_mcp_answer_surface_descriptors() {
    let auth = auth_with_answer_tool_access();
    for agent_vision_available in [false, true] {
        let capabilities = ToolVisibilityCapabilities { agent_vision_available };
        let names = tools::visible_tool_names_with_capabilities(
            &auth,
            McpToolSurface::Answer,
            capabilities,
        );
        let definitions =
            answer_surface_tool_defs(&auth, capabilities).expect("complete answer tool contract");
        assert_eq!(
            definitions.iter().map(|tool| tool.name.as_str()).collect::<Vec<_>>(),
            names.iter().map(String::as_str).collect::<Vec<_>>(),
        );
        assert!(definitions.iter().any(|tool| tool.name == "count_word_occurrences"));
        assert!(!definitions.iter().any(|tool| tool.name == "create_documents"));
        assert_eq!(
            definitions.iter().any(|tool| tool.name == "view_document_image"),
            agent_vision_available,
        );
        for definition in definitions {
            let descriptor = tools::descriptor_for(&definition.name).expect("descriptor");
            assert_eq!(definition.description, descriptor.description);
            assert_eq!(definition.parameters, descriptor.input_schema);
        }
    }
}

#[test]
fn a_permitted_catalogue_without_the_server_answer_tool_is_usable() {
    let tools = vec![ChatToolDef {
        name: READ_DOCUMENT_TOOL_NAME.to_owned(),
        description: "Read a document".to_owned(),
        parameters: json!({"type": "object"}),
    }];
    assert!(validate_agent_tool_definitions(&tools).is_none());
    assert!(validate_agent_tool_definitions(&[]).is_some());
}

#[test]
fn child_execution_identity_comes_only_from_the_explicit_server_answer_result() {
    let query = Uuid::from_u128(71);
    let runtime = Uuid::from_u128(72);
    let value = json!({
        "executionId": query,
        "runtimeExecutionId": runtime,
        "items": [{ "executionId": Uuid::from_u128(73), "runtimeExecutionId": Uuid::from_u128(74) }]
    });
    assert_eq!(extract_child_query_execution_ids(GROUNDED_ANSWER_TOOL_NAME, &value), [query]);
    assert_eq!(extract_child_runtime_execution_ids(GROUNDED_ANSWER_TOOL_NAME, &value), [runtime]);
    assert!(extract_child_query_execution_ids(READ_DOCUMENT_TOOL_NAME, &value).is_empty());
    assert!(extract_child_runtime_execution_ids(SEARCH_DOCUMENTS_TOOL_NAME, &value).is_empty());
}

#[test]
fn a_late_search_result_does_not_remove_the_document_reader() {
    let tools = [ChatToolDef {
        name: READ_DOCUMENT_TOOL_NAME.to_owned(),
        description: String::new(),
        parameters: json!({}),
    }];
    let messages =
        [ChatMessage::tool_result("call-1", SEARCH_DOCUMENTS_TOOL_NAME, "A navigation hit")];
    let started = Instant::now() - Duration::from_secs(36);
    let remaining = deadline_remaining(started, Duration::from_secs(180));

    let plan = prepare_agent_iteration(remaining, &tools, &messages, 4, 10, false).unwrap();
    assert_eq!(plan.tools_for_iteration[0].name, READ_DOCUMENT_TOOL_NAME);
    assert_eq!(plan.request_messages.len(), messages.len());
    assert_eq!(plan.request_messages[0].role, "tool");

    for (iteration, no_progress) in [(10, false), (4, true)] {
        let final_plan =
            prepare_agent_iteration(remaining, &tools, &messages, iteration, 10, no_progress)
                .unwrap();
        assert!(final_plan.tools_for_iteration.is_empty());
        assert_eq!(final_plan.request_messages.len(), messages.len() + 1);
        assert_eq!(final_plan.request_messages.last().unwrap().role, "system");
    }

    let expired = deadline_remaining(started, Duration::from_secs(35));
    assert!(matches!(
        prepare_agent_iteration(expired, &tools, &messages, 4, 10, false),
        Err(AgentStopReason::Deadline)
    ));
}

#[test]
fn final_step_without_advertised_tools_rejects_a_tool_only_response() {
    let tool_call = ChatToolCall {
        id: "call-1".to_string(),
        name: READ_DOCUMENT_TOOL_NAME.to_string(),
        arguments_json: "{}".to_string(),
    };
    let response = |output_text: &str, tool_calls: Vec<ChatToolCall>| ToolUseResponse {
        provider_kind: "neutral-provider".to_string(),
        model_name: "neutral-model".to_string(),
        output_text: output_text.to_string(),
        tool_calls,
        finish_reason: None,
        completion_status: crate::integrations::llm::ChatCompletionStatus::Complete,
        usage_json: json!({}),
        reasoning_content: None,
        responses_replay: None,
    };

    let tool_only = response("", vec![tool_call.clone()]);
    assert!(final_step_tool_only_response_is_a_protocol_failure(&tool_only));
    let text_and_tool = response("Final answer.", vec![tool_call]);
    assert!(!final_step_tool_only_response_is_a_protocol_failure(&text_and_tool));
    let text_only = response("Final answer.", Vec::new());
    assert!(!final_step_tool_only_response_is_a_protocol_failure(&text_only));
}
