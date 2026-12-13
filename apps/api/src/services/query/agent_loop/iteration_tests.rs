use super::*;

#[test]
fn agent_iteration_keeps_full_mcp_surface_until_final_answer() {
    let tool_defs = [
        "list_workspaces",
        "list_libraries",
        "grounded_answer",
        "search_documents",
        "search_entities",
        "read_document",
    ]
    .into_iter()
    .map(|name| ChatToolDef {
        name: name.to_string(),
        description: String::new(),
        parameters: serde_json::json!({}),
    })
    .collect::<Vec<_>>();

    let next_tools = tool_defs_for_agent_iteration(&tool_defs, false);
    assert_eq!(
        next_tools.iter().map(|tool| tool.name.as_str()).collect::<Vec<_>>(),
        vec![
            "list_workspaces",
            "list_libraries",
            "grounded_answer",
            "search_documents",
            "search_entities",
            "read_document"
        ]
    );

    assert!(tool_defs_for_agent_iteration(&tool_defs, true).is_empty());
}

#[test]
fn first_iteration_exposes_available_answer_tools() {
    let tool_defs = ["list_workspaces", "list_libraries", "grounded_answer"]
        .into_iter()
        .map(|name| ChatToolDef {
            name: name.to_string(),
            description: String::new(),
            parameters: serde_json::json!({}),
        })
        .collect::<Vec<_>>();

    let next_tools = tool_defs_for_agent_iteration(&tool_defs, false);

    assert_eq!(
        next_tools.iter().map(|tool| tool.name.as_str()).collect::<Vec<_>>(),
        vec!["list_workspaces", "list_libraries", "grounded_answer"]
    );
}

#[test]
fn wildcard_scope_keeps_full_mcp_surface() {
    let tool_defs = ["list_documents", "grounded_answer", "search_documents", "search_entities"]
        .into_iter()
        .map(|name| ChatToolDef {
            name: name.to_string(),
            description: String::new(),
            parameters: serde_json::json!({}),
        })
        .collect::<Vec<_>>();

    let next_tools = tool_defs_for_agent_iteration(&tool_defs, false);
    assert_eq!(
        next_tools.iter().map(|tool| tool.name.as_str()).collect::<Vec<_>>(),
        vec!["list_documents", "grounded_answer", "search_documents", "search_entities"]
    );
}

#[test]
fn atomic_content_question_keeps_full_mcp_surface() {
    let tool_defs = ["list_documents", "grounded_answer", "search_documents", "search_entities"]
        .into_iter()
        .map(|name| ChatToolDef {
            name: name.to_string(),
            description: String::new(),
            parameters: serde_json::json!({}),
        })
        .collect::<Vec<_>>();

    let next_tools = tool_defs_for_agent_iteration(&tool_defs, false);

    assert_eq!(
        next_tools.iter().map(|tool| tool.name.as_str()).collect::<Vec<_>>(),
        vec!["list_documents", "grounded_answer", "search_documents", "search_entities"]
    );
}
