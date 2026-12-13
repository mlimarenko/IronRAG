use super::*;
use crate::{
    interfaces::http::mcp::{
        McpToolResult,
        tools::{
            documents::COUNT_WORD_OCCURRENCES_TOOL_NAME,
            source_evidence::admitted_search_document_references,
        },
    },
    services::query::execution::semantic_verification::{
        EvidenceAdmission, EvidenceBudget, MAX_SOURCE_ENTRIES,
    },
};
use ironrag_contracts::assistant::semantic_verification::{
    SEMANTIC_VERIFICATION_PROTOCOL_VERSION, SemanticEvidenceScope, SemanticNotRunReason,
    SemanticSourceEntry, SemanticSourceLocator, SemanticVerificationOutcome,
    SemanticVerificationReport,
};
use serde_json::json;

fn child_report(locator: SemanticSourceLocator, text_bytes: usize) -> SemanticVerificationReport {
    SemanticVerificationReport {
        word_counts: Vec::new(),
        protocol_version: SEMANTIC_VERIFICATION_PROTOCOL_VERSION,
        question_sha256: "a".repeat(64),
        checked_answer_sha256: "b".repeat(64),
        visible_answer_sha256: None,
        evidence_manifest_sha256: "c".repeat(64),
        answer_units: Vec::new(),
        sources: vec![SemanticSourceEntry {
            source_id: "s1".into(),
            document_id: Uuid::from_u128(1),
            document_revision_id: Uuid::from_u128(2),
            locator,
            scope: SemanticEvidenceScope::SelectedExcerpt,
            text_sha256: "d".repeat(64),
            text: "x".repeat(text_bytes),
        }],
        elapsed_ms: 1,
        provider_call_id: None,
        preparation_limit: None,
        required_verbatim: Vec::new(),
        outcome: SemanticVerificationOutcome::NotRun { reason: SemanticNotRunReason::NoEvidence },
    }
}

fn read_result(content: &str, start: usize, total: usize) -> McpToolResult {
    let end = start + content.chars().count();
    McpToolResult {
        content: Vec::new(),
        structured_content: json!({
            "documentId": Uuid::from_u128(1), "documentTitle": "Selected native document",
            "libraryId": Uuid::from_u128(2), "workspaceId": Uuid::from_u128(3),
            "latestRevisionId": Uuid::from_u128(4), "readMode": "full", "readabilityState": "readable",
            "readinessKind": "ready", "graphCoverageKind": "complete", "content": content,
            "sliceStartOffset": start, "sliceEndOffset": end, "totalContentLength": total,
            "hasMore": end < total, "sourceAccess": {"kind": "stored_document", "href": "/documents/selected/source"}
        }),
        is_error: false,
    }
}

#[test]
fn read_projection_and_replay_keep_revision_window_cursor_and_original_link() {
    let text = "  Условие: без подтверждения перезапуск запрещён.\n";
    let cursor = "x".repeat(444);
    let mut result = read_result(text, 13, 1_000);
    result.structured_content["continuationToken"] = json!(cursor);
    result.structured_content["chunkReferences"] =
        json!(["x".repeat(TOOL_DEBUG_RESULT_JSON_CHAR_LIMIT)]);
    let projected = source_tool_result_for_model(READ_DOCUMENT_TOOL_NAME, &result).unwrap();
    assert!(!projected.is_error);
    assert_eq!(projected.structured_content["continuationToken"], json!(cursor));
    assert_eq!(projected.structured_content["referencesOmitted"], json!(true));
    let reference = native_document_read_reference(READ_DOCUMENT_TOOL_NAME, &projected).unwrap();
    assert_eq!(reference.document_id, Uuid::from_u128(1));
    assert_eq!(reference.revision_id, Some(Uuid::from_u128(4)));
    assert_eq!(reference.excerpt, text);
    assert_eq!(reference.slice_start_offset, 13);
    assert_eq!(reference.slice_end_offset, 13 + text.chars().count());
    assert_eq!(reference.source_access.as_ref().unwrap().href, "/documents/selected/source");
    let mut outcome = synthetic_success_outcome();
    outcome.document_references.push(reference);
    let compact = debug_tool_result_json(&result);
    assert_eq!(compact["structuredContent"]["truncated"], true);
    outcome.result_json = Some(compact);
    let mut seen = BTreeMap::new();
    record_effective_tool_payload_outcome(&mut seen, "effective".into(), "raw".into(), &outcome);
    let EffectiveToolPayloadState::Completed(payload) = seen.remove("effective").unwrap().state
    else {
        panic!("completed payload");
    };
    let replay = replayed_tool_execution_outcome(*payload);
    let mut grounding = AssistantGroundingEvidence::default();
    let mut budget = EvidenceBudget::new();
    assert!(replay.is_replay);
    assert!(admit_tool_grounding(&mut grounding, &mut budget, &outcome));
    assert!(admit_tool_grounding(&mut grounding, &mut budget, &replay));
    assert_eq!(grounding.document_references.len(), 1);
    assert_eq!(grounding.document_references[0].excerpt, text);
}

#[test]
fn failed_or_inconsistent_result_cannot_supply_a_source_window() {
    let result = read_result("Read content", 0, 12);
    assert!(native_document_read_reference(SEARCH_DOCUMENTS_TOOL_NAME, &result).is_none());
    let failed = McpToolResult { is_error: true, ..read_result("Read content", 0, 12) };
    assert!(native_document_read_reference(READ_DOCUMENT_TOOL_NAME, &failed).is_none());
    for (field, value) in [
        ("latestRevisionId", Value::Null),
        ("sliceEndOffset", json!(99)),
        ("content", Value::Null),
        ("readabilityState", json!("not_ready")),
    ] {
        let mut invalid = read_result("Read content", 0, 12);
        invalid.structured_content[field] = value;
        assert!(native_document_read_reference(READ_DOCUMENT_TOOL_NAME, &invalid).is_none());
    }
}

#[test]
fn counted_total_survives_model_projection_of_a_large_breakdown() {
    let evidence = (1..=100)
        .map(|index| json!({"documentId": Uuid::from_u128(index), "revisionId": Uuid::from_u128(index + 100), "count": 1}))
        .collect::<Vec<_>>();
    let result = McpToolResult {
        content: Vec::new(),
        structured_content: json!({
            "word": "Zevrin", "library": "ws/lib", "total": 100, "complete": true,
            "countableDocuments": 100, "incompleteDocuments": 0, "evidenceTruncated": false,
            "evidence": evidence
        }),
        is_error: false,
    };
    let projected =
        source_tool_result_for_model(COUNT_WORD_OCCURRENCES_TOOL_NAME, &result).unwrap();
    assert!(!projected.is_error);
    let payload = projected.structured_content;
    assert_eq!(payload["total"], json!(100));
    assert_eq!(payload["complete"], json!(true));
    assert_eq!(payload["evidence"][0], evidence[0]);
    assert_eq!(payload["evidenceTruncated"], json!(true));
    let retained = payload["evidence"].as_array().unwrap().len();
    assert!((1..100).contains(&retained));
    assert_eq!(payload["omittedEvidenceRows"], json!(100 - retained));
}

#[test]
fn search_projection_and_admission_never_separate_excerpt_from_revision() {
    let excerpt = "текст\n".repeat(180);
    let hits = (1..=12).map(|index| json!({
        "documentId": Uuid::from_u128(index), "latestRevisionId": Uuid::from_u128(index + 30),
        "libraryId": Uuid::from_u128(40), "workspaceId": Uuid::from_u128(41),
        "documentTitle": "Source", "score": 1.0, "readabilityState": "readable",
        "readinessKind": "ready", "graphCoverageKind": "complete",
        "excerptKind": "document_content", "excerpt": excerpt, "excerptStartOffset": 30,
        "excerptEndOffset": 30 + excerpt.chars().count()
    })).collect::<Vec<_>>();
    let result = McpToolResult {
        content: Vec::new(),
        structured_content: json!({"query": "текст", "limit": 12, "libraries": ["ws/lib"], "hits": hits}),
        is_error: false,
    };
    let projected = source_tool_result_for_model(SEARCH_DOCUMENTS_TOOL_NAME, &result).unwrap();
    let mut outcome = synthetic_success_outcome();
    outcome.document_references = admitted_search_document_references(&projected);
    outcome.message_content = tool_result_model_message(SEARCH_DOCUMENTS_TOOL_NAME, &projected);
    assert!((2..12).contains(&outcome.document_references.len()));
    assert_eq!(
        projected.structured_content["omittedHits"],
        json!(12 - outcome.document_references.len())
    );
    assert_eq!(outcome.document_references[0].revision_id, Some(Uuid::from_u128(31)));
    let mut grounding = AssistantGroundingEvidence::default();
    let mut budget = EvidenceBudget::new();
    for index in 0..MAX_SOURCE_ENTRIES - 1 {
        assert_eq!(
            budget.try_admit_chunk(Uuid::from_u128(100 + index as u128), 1),
            EvidenceAdmission::Retained
        );
    }
    let before = budget.measurement();
    assert!(!admit_tool_grounding(&mut grounding, &mut budget, &outcome));
    assert!(grounding.document_references.is_empty());
    assert_eq!(budget.measurement(), before);
    assert!(!admitted_tool_message(&outcome, false).contains("текст"));
}

#[test]
fn child_source_gate_requires_current_typed_sources() {
    let report = child_report(SemanticSourceLocator::Chunk { chunk_id: Uuid::from_u128(20) }, 10);
    assert!(child_source_evidence_gate(Some(&report), Some(true)).is_some());
    assert!(child_source_evidence_gate(None, Some(true)).is_none());
    assert!(child_source_evidence_gate(Some(&report), Some(false)).is_none());
    assert!(child_source_evidence_gate(Some(&report), None).is_none());
    let empty = SemanticVerificationReport { sources: Vec::new(), ..report };
    assert!(child_source_evidence_gate(Some(&empty), Some(true)).is_none());
}

#[test]
fn child_sources_cannot_widen_past_the_budget_or_replace_an_admitted_identity() {
    let mut budget = EvidenceBudget::new();
    let mut manifest = AgentEvidenceManifest::default();
    assert_eq!(budget.try_admit_chunk(Uuid::from_u128(10), 16_000), EvidenceAdmission::Retained);
    let before = budget.measurement();
    let oversized =
        child_report(SemanticSourceLocator::Chunk { chunk_id: Uuid::from_u128(11) }, 8_000);
    let segment =
        child_report(SemanticSourceLocator::Segment { segment_id: Uuid::from_u128(12) }, 10);
    for report in [oversized, segment] {
        assert_eq!(
            admit_child_report_sources(&mut budget, &mut manifest, &report),
            ChildReportAdmission::InadmissiblePresentation
        );
        assert!(manifest.sources.is_empty());
        assert_eq!(budget.measurement(), before);
    }
    let report = child_report(SemanticSourceLocator::Chunk { chunk_id: Uuid::from_u128(13) }, 10);
    assert_eq!(
        admit_child_report_sources(&mut budget, &mut manifest, &report),
        ChildReportAdmission::Admitted
    );
    let admitted = budget.measurement();
    assert_eq!(
        admit_child_report_sources(&mut budget, &mut manifest, &report),
        ChildReportAdmission::Admitted
    );
    let mut changed = report;
    changed.sources[0].document_revision_id = Uuid::from_u128(99);
    assert_eq!(
        admit_child_report_sources(&mut budget, &mut manifest, &changed),
        ChildReportAdmission::InvalidSource
    );
    assert_eq!(budget.measurement(), admitted);
    assert_eq!(manifest.sources.len(), 1);
    assert_eq!(manifest.sources[0].document_revision_id, Uuid::from_u128(2));
}

#[test]
fn refused_child_draft_does_not_reach_the_model_or_provide_evidence() {
    let call = ChatToolCall {
        id: "call-1".into(),
        name: GROUNDED_ANSWER_TOOL_NAME.into(),
        arguments_json: "{}".into(),
    };
    let mut outcome = synthetic_success_outcome();
    outcome.child_query_execution_ids = vec![Uuid::from_u128(60)];
    outcome.message_content = "refused child draft".into();
    let mut state = McpAgentLoopState::for_tests();
    let before = state.evidence_budget.measurement();
    let mut observed = ObservedAgentToolOutcomes {
        response_tool_calls: Vec::new(),
        child_runtime_execution_ids: Vec::new(),
        child_query_execution_ids: Vec::new(),
        iteration_made_progress: false,
    };
    observe_agent_tool_outcome(
        &mut state,
        ObservedToolCall {
            call: &call,
            outcome: &outcome,
            child_admission: ChildEvidenceAdmission::Refused(
                ChildEvidenceRefusal::InadmissibleSources,
            ),
        },
        &mut observed,
    );
    assert!(!state.messages[0].content.as_deref().unwrap().contains("refused child draft"));
    assert!(state.assistant_grounding.source_texts().next().is_none());
    assert!(state.child_query_execution_ids.is_empty());
    assert!(!observed.iteration_made_progress);
    assert_eq!(state.evidence_budget.measurement(), before);
}

#[test]
fn a_child_first_admitted_on_replay_is_available_for_reference_materialization() {
    let child = Uuid::from_u128(61);
    let call = ChatToolCall {
        id: "server-answer".into(),
        name: GROUNDED_ANSWER_TOOL_NAME.into(),
        arguments_json: "{}".into(),
    };
    let mut outcome = synthetic_success_outcome();
    outcome.child_query_execution_ids.push(child);
    let mut state = McpAgentLoopState::for_tests();
    let mut observed = ObservedAgentToolOutcomes {
        response_tool_calls: Vec::new(),
        child_runtime_execution_ids: Vec::new(),
        child_query_execution_ids: Vec::new(),
        iteration_made_progress: false,
    };
    observe_agent_tool_outcome(
        &mut state,
        ObservedToolCall {
            call: &call,
            outcome: &outcome,
            child_admission: ChildEvidenceAdmission::Refused(
                ChildEvidenceRefusal::UnverifiableChild,
            ),
        },
        &mut observed,
    );
    assert!(state.child_query_execution_ids.is_empty());
    outcome.is_replay = true;
    for _ in 0..2 {
        observe_agent_tool_outcome(
            &mut state,
            ObservedToolCall {
                call: &call,
                outcome: &outcome,
                child_admission: ChildEvidenceAdmission::Admitted,
            },
            &mut observed,
        );
    }
    assert_eq!(state.child_query_execution_ids, [child]);
    assert_eq!(observed.child_query_execution_ids, [child]);
    assert!(observed.child_runtime_execution_ids.is_empty());
}

#[test]
fn a_stale_read_is_visible_to_the_model_as_an_error_not_as_evidence() {
    let call = ChatToolCall {
        id: "pinned-read".into(),
        name: READ_DOCUMENT_TOOL_NAME.into(),
        arguments_json: "{}".into(),
    };
    let response = McpToolResult {
        content: Vec::new(),
        structured_content: json!({"errorKind": "stale_revision", "message": "Publication changed"}),
        is_error: true,
    };
    let mut outcome = tool_execution_error("Publication changed");
    outcome.message_content = tool_result_model_message(READ_DOCUMENT_TOOL_NAME, &response);
    outcome.result_json = Some(debug_tool_result_json(&response));
    let mut state = McpAgentLoopState::for_tests();
    let mut observed = ObservedAgentToolOutcomes {
        response_tool_calls: Vec::new(),
        child_runtime_execution_ids: Vec::new(),
        child_query_execution_ids: Vec::new(),
        iteration_made_progress: false,
    };
    observe_agent_tool_outcome(
        &mut state,
        ObservedToolCall {
            call: &call,
            outcome: &outcome,
            child_admission: ChildEvidenceAdmission::NotApplicable,
        },
        &mut observed,
    );
    let message: Value =
        serde_json::from_str(state.messages[0].content.as_deref().unwrap()).unwrap();
    assert_eq!(message["structuredContent"]["errorKind"], "stale_revision");
    assert_eq!(state.successful_tool_call_count, 0);
    assert!(state.assistant_grounding.source_texts().next().is_none());
}
