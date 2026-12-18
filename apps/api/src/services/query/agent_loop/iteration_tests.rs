use super::*;
use crate::{
    domains::query::{QueryAnswerCandidate, QueryAnswerCandidateProvenance, QueryClarification},
    infra::repositories::query_repository,
};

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

fn child_scope(
    id: Uuid,
    workspace_id: Uuid,
    library_id: Uuid,
) -> query_repository::QueryExecutionScopeRow {
    query_repository::QueryExecutionScopeRow {
        id,
        workspace_id,
        library_id,
        runtime_execution_id: Uuid::from_u128(900),
    }
}

fn persisted_clarification(required: bool) -> QueryClarification {
    QueryClarification {
        required,
        question: Some("Which route should I use?".to_string()),
        answer_candidates: vec![QueryAnswerCandidate {
            label: "route-a".to_string(),
            kind: "document".to_string(),
            confidence: None,
            provenance: QueryAnswerCandidateProvenance::default(),
        }],
    }
}

#[test]
fn current_same_scope_child_clarification_is_carried_without_becoming_evidence() {
    let child_id = Uuid::from_u128(70);
    let scope = child_scope(child_id, Uuid::from_u128(3), Uuid::from_u128(2));
    let clarification = persisted_clarification(true);
    let carried = child_clarification_gate(
        child_id,
        Some(scope),
        scope.workspace_id,
        scope.library_id,
        Some(true),
        Some(clarification.clone()),
    )
    .expect("current same-scope clarification");
    assert_eq!(carried.child_query_execution_id, child_id);
    assert_eq!(carried.clarification, clarification);
}

#[test]
fn child_clarification_rejects_a_substituted_child_or_scope() {
    let child_id = Uuid::from_u128(70);
    let scope = child_scope(child_id, Uuid::from_u128(3), Uuid::from_u128(2));
    let clarification = persisted_clarification(true);
    for substituted in [
        child_scope(Uuid::from_u128(71), scope.workspace_id, scope.library_id),
        child_scope(child_id, Uuid::from_u128(33), scope.library_id),
        child_scope(child_id, scope.workspace_id, Uuid::from_u128(22)),
    ] {
        assert!(
            child_clarification_gate(
                child_id,
                Some(substituted),
                scope.workspace_id,
                scope.library_id,
                Some(true),
                Some(clarification.clone()),
            )
            .is_none()
        );
    }
    assert!(
        child_clarification_gate(
            child_id,
            None,
            scope.workspace_id,
            scope.library_id,
            Some(true),
            Some(clarification),
        )
        .is_none()
    );
}

#[test]
fn child_clarification_refuses_stale_or_nonclarification_outcomes() {
    let child_id = Uuid::from_u128(70);
    let scope = child_scope(child_id, Uuid::from_u128(3), Uuid::from_u128(2));
    let clarification = persisted_clarification(true);
    for current in [Some(false), None] {
        assert!(
            child_clarification_gate(
                child_id,
                Some(scope),
                scope.workspace_id,
                scope.library_id,
                current,
                Some(clarification.clone()),
            )
            .is_none()
        );
    }
    assert!(
        child_clarification_gate(
            child_id,
            Some(scope),
            scope.workspace_id,
            scope.library_id,
            Some(true),
            None,
        )
        .is_none()
    );
    assert!(
        child_clarification_gate(
            child_id,
            Some(scope),
            scope.workspace_id,
            scope.library_id,
            Some(true),
            Some(persisted_clarification(false)),
        )
        .is_none()
    );
}

#[test]
fn clarification_admission_hides_child_content_and_creates_no_evidence() {
    let call = ChatToolCall {
        id: "call-clarify".to_string(),
        name: GROUNDED_ANSWER_TOOL_NAME.to_string(),
        arguments_json: "{}".to_string(),
    };
    let child_id = Uuid::from_u128(80);
    let mut outcome = synthetic_success_outcome();
    outcome.message_content =
        "UNCONFIRMED_CHILD_CONTENT: Which route should I use? route-a".to_string();
    outcome.result_text = Some(outcome.message_content.clone());
    outcome.result_json = Some(serde_json::json!({"draft": outcome.message_content}));
    outcome.source_texts = vec!["UNCONFIRMED_CHILD_TEXT".to_string()];
    let child = test_execution(child_id);
    outcome.child = Some(child);
    outcome.document_references.push(AssistantGroundingDocumentReference {
        exact_chunk_window: None,
        document_id: Uuid::from_u128(81),
        revision_id: Some(Uuid::from_u128(82)),
        document_title: "Unconfirmed child reference".to_string(),
        source_uri: None,
        source_access: None,
        slice_start_offset: 0,
        slice_end_offset: 1,
        excerpt: "X".to_string(),
        rank: 1,
    });
    let mut state = McpAgentLoopState::for_tests();
    state.child_clarifications.push(AgentChildClarification {
        child_query_execution_id: child_id,
        clarification: persisted_clarification(true),
    });
    let mut observed = ObservedAgentToolOutcomes::default();
    observe_agent_tool_outcome(
        &mut state,
        ObservedToolCall {
            call: &call,
            outcome: &outcome,
            child_admission: ChildEvidenceAdmission::Clarification,
        },
        &mut observed,
    );
    let message = state.messages.last().expect("tool result message");
    assert_eq!(message.role, "tool");
    let content = message.content.as_deref().expect("tool message content");
    assert!(content.contains("requested clarification"));
    assert!(!content.contains("UNCONFIRMED_CHILD_CONTENT"));
    assert!(!content.contains("UNCONFIRMED_CHILD_TEXT"));
    let debug = &observed.response_tool_calls[0];
    assert_eq!(debug.result_text.as_deref(), Some(content));
    assert!(debug.result_json.is_none());
    assert!(state.child_query_execution_ids.is_empty());
    assert!(state.evidence_manifest.sources.is_empty());
    assert!(state.assistant_grounding.document_references.is_empty());
    assert!(state.assistant_grounding.source_texts().next().is_none());
    assert!(!state.evidence_selection_bounded);
    assert_eq!(state.child_clarifications.len(), 1);
    assert_eq!(observed.child_query_execution_ids, [child_id]);
    assert_eq!(observed.child_runtime_execution_ids, [child.runtime_execution_id]);
    assert!(observed.iteration_made_progress);
}
