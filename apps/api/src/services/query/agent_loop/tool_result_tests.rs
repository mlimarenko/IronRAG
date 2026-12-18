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
        EvidenceAdmission, EvidenceBudget, MAX_EVIDENCE_UTF8_BYTES, MAX_SOURCE_ENTRIES,
    },
};
use ironrag_contracts::assistant::semantic_verification::{
    SEMANTIC_VERIFICATION_PROTOCOL_VERSION, SemanticEvidenceScope, SemanticNotRunReason,
    SemanticSourceEntry, SemanticSourceLocator, SemanticVerificationOutcome,
    SemanticVerificationReport,
};
use serde_json::json;

fn count_page(
    offset: u64,
    ids: &[u128],
    token: Option<&str>,
) -> crate::mcp_types::McpWordCountResponse {
    crate::mcp_types::McpWordCountResponse {
        library: "library".into(),
        word: "word".into(),
        complete: true,
        total: Some(3),
        matching_documents: Some(3),
        countable_documents: 3,
        incomplete_documents: 0,
        document_grants_only: false,
        evidence: ids
            .iter()
            .map(|id| ironrag_contracts::assistant::semantic_verification::WordCountDocument {
                document_id: Uuid::from_u128(*id),
                revision_id: Uuid::from_u128(*id + 10),
                document_title: None,
                title_unique_in_scope: false,
                count: 1,
            })
            .collect(),
        evidence_offset: offset,
        continuation_token: token.map(str::to_owned),
        evidence_truncated: true,
        witness: Some(crate::mcp_types::McpWordCountWitness {
            principal_id: Uuid::from_u128(20),
            workspace_id: Uuid::from_u128(21),
            library_id: Uuid::from_u128(22),
            word: "word".into(),
            scope_digest: "scope".into(),
            snapshot_digest: "snapshot".into(),
            source_truth_version: 1,
        }),
    }
}

#[test]
fn count_pages_admit_only_a_proven_ordered_prefix() {
    let mut grounding = AssistantGroundingEvidence::default();
    let mut budget = EvidenceBudget::new();
    let mut manifest = AgentEvidenceManifest::default();
    let mut outcome = synthetic_success_outcome();
    let first = count_page(0, &[1], Some("next"));
    let second = count_page(1, &[2, 3], None);
    outcome.word_count = Some(Box::new(second.clone()));
    outcome.arguments_json = Some(json!({"continuationToken": "next"}).to_string());
    assert!(!admit_tool_grounding(&mut grounding, &mut budget, &mut manifest, &outcome));
    assert!(grounding.word_counts.is_empty());
    outcome.word_count = Some(Box::new(first.clone()));
    outcome.arguments_json = Some("{}".into());
    assert!(admit_tool_grounding(&mut grounding, &mut budget, &mut manifest, &outcome));
    assert!(grounding.word_counts[0].evidence_truncated);
    outcome.word_count = Some(Box::new(second.clone()));
    assert!(!admit_tool_grounding(&mut grounding, &mut budget, &mut manifest, &outcome));
    outcome.arguments_json = Some(json!({"continuationToken": "next"}).to_string());
    assert!(admit_tool_grounding(&mut grounding, &mut budget, &mut manifest, &outcome));
    assert_eq!(grounding.word_counts[0].evidence.len(), 3);
    assert!(!grounding.word_counts[0].evidence_truncated);
    assert_eq!(grounding.word_counts[0].total, Some(3));
    assert_eq!(grounding.word_counts[0].continuation_token, None);
    let charged = budget.measurement();
    assert_eq!(charged.source_entries, 1);
    assert_eq!(
        charged.evidence_utf8_bytes,
        serde_json::to_vec(&grounding.word_counts[0].evidence).unwrap().len()
    );
    assert!(admit_tool_grounding(&mut grounding, &mut budget, &mut manifest, &outcome));
    outcome.word_count = Some(Box::new(first));
    outcome.is_replay = true;
    assert!(admit_tool_grounding(&mut grounding, &mut budget, &mut manifest, &outcome));
    assert_eq!(grounding.word_counts[0].evidence.len(), 3);
    assert_eq!(budget.measurement(), charged);
    let mut changed = second;
    changed.evidence[0].count = 9;
    outcome.word_count = Some(Box::new(changed));
    assert!(!admit_tool_grounding(&mut grounding, &mut budget, &mut manifest, &outcome));
}

#[test]
fn count_pages_share_the_text_budget_and_keep_the_admitted_prefix_on_overflow() {
    let mut state = McpAgentLoopState::for_tests();
    let observe = |state: &mut McpAgentLoopState, page, arguments: Value| {
        let call = ChatToolCall {
            id: "count".into(),
            name: COUNT_WORD_OCCURRENCES_TOOL_NAME.into(),
            arguments_json: arguments.to_string(),
        };
        let mut outcome = synthetic_success_outcome();
        outcome.arguments_json = Some(call.arguments_json.clone());
        outcome.word_count = Some(Box::new(page));
        let mut observed = ObservedAgentToolOutcomes::default();
        observe_agent_tool_outcome(
            state,
            ObservedToolCall {
                call: &call,
                outcome: &outcome,
                child_admission: ChildEvidenceAdmission::NotApplicable,
            },
            &mut observed,
        );
        observed.iteration_made_progress
    };
    let first = count_page(0, &[1], Some("next"));
    let full = count_page(0, &[1, 2, 3], None);
    let text_bytes =
        MAX_EVIDENCE_UTF8_BYTES - serde_json::to_vec(&full.evidence).unwrap().len() + 1;
    assert_eq!(
        state.evidence_budget.try_admit_chunk(Uuid::from_u128(10), text_bytes),
        EvidenceAdmission::Retained
    );
    assert!(observe(&mut state, first.clone(), json!({})));
    assert!(!state.evidence_selection_bounded);
    let charged = state.evidence_budget.measurement();
    let args = json!({"continuationToken": "next"});
    assert!(!observe(&mut state, count_page(1, &[2, 3], None), args.clone()));
    assert!(state.evidence_selection_bounded);
    assert_eq!(state.evidence_budget.measurement(), charged);
    let retained = &state.assistant_grounding.word_counts[0];
    assert_eq!(retained.evidence, first.evidence);
    assert_eq!(retained.continuation_token, first.continuation_token);
    assert!(retained.evidence_truncated);
    assert!(observe(&mut state, count_page(1, &[2], Some("last")), args));
    assert_eq!(state.evidence_budget.measurement().source_entries, 2);
}

#[test]
fn count_pages_reject_gaps_reordering_and_different_snapshots() {
    let mut grounding = AssistantGroundingEvidence::default();
    let mut budget = EvidenceBudget::new();
    let mut manifest = AgentEvidenceManifest::default();
    let mut outcome = synthetic_success_outcome();
    outcome.word_count = Some(Box::new(count_page(0, &[1], Some("next"))));
    assert!(admit_tool_grounding(&mut grounding, &mut budget, &mut manifest, &outcome));
    outcome.arguments_json = Some(json!({"continuationToken": "next"}).to_string());
    let mut foreign = count_page(1, &[2], None);
    foreign.witness.as_mut().unwrap().snapshot_digest = "other".into();
    let mut changed_metric = count_page(1, &[2], None);
    changed_metric.total = Some(4);
    for bad in [
        count_page(2, &[3], None),
        count_page(1, &[1], None),
        count_page(1, &[3, 2], None),
        foreign,
        changed_metric,
    ] {
        outcome.word_count = Some(Box::new(bad));
        assert!(!admit_tool_grounding(&mut grounding, &mut budget, &mut manifest, &outcome));
    }
    assert_eq!(grounding.word_counts[0].evidence.len(), 1);
    assert!(grounding.word_counts[0].evidence_truncated);
}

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
fn admitted_continuations_join_without_absorbing_search_hits_or_other_revisions() {
    let read = |s, start| {
        native_document_read_reference(READ_DOCUMENT_TOOL_NAME, &read_result(s, start, 8)).unwrap()
    };
    let mut other = read("д", 3);
    other.revision_id = Some(Uuid::now_v7());
    let mut grounding = AssistantGroundingEvidence::default();
    let mut budget = EvidenceBudget::new();
    assert!(admit_document_references(
        &mut grounding,
        &mut budget,
        &mut AgentEvidenceManifest::default(),
        &[read("ёж", 3), read("б", 1), read("абв", 0), other, read("з", 6), read("г", 5)]
    ));
    let charged = budget.measurement();
    let refs = &mut grounding.document_references;
    join_document_continuations(refs);
    assert_eq!(refs.len(), 3);
    let prefix = refs.iter().find(|r| r.slice_start_offset == 0).unwrap();
    assert_eq!(prefix.excerpt, "абвёжгз");
    assert_eq!(prefix.slice_end_offset, 7);
    assert_eq!(prefix.rank, 1);
    assert_eq!(refs.iter().map(|r| r.excerpt.len()).sum::<usize>(), charged.evidence_utf8_bytes);
    assert!(refs.iter().any(|r| r.excerpt == "б"));
    assert!(refs.iter().any(|r| r.excerpt == "д"));
    let mut gap = vec![read("абв", 0), read("ёж", 4)];
    join_document_continuations(&mut gap);
    assert_eq!(gap.len(), 2);
    let mut pages = vec![read("абв", 0), read("гдеёж", 3)];
    join_document_continuations(&mut pages);
    assert_eq!(pages.len(), 1);
    assert_eq!(pages[0].excerpt, "абвгдеёж");
    assert_eq!(pages[0].slice_end_offset, 8);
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
    let replay = *payload;
    let mut grounding = AssistantGroundingEvidence::default();
    let mut budget = EvidenceBudget::new();
    let mut manifest = AgentEvidenceManifest::default();
    assert!(replay.is_replay);
    assert!(admit_tool_grounding(&mut grounding, &mut budget, &mut manifest, &outcome));
    assert!(admit_tool_grounding(&mut grounding, &mut budget, &mut manifest, &replay));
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
fn exact_chunk_projection_uses_spare_space_without_displacing_hits() {
    let window = crate::mcp_types::McpExactChunkWindow {
        workspace_id: Uuid::from_u128(2),
        library_id: Uuid::from_u128(3),
        document_id: Uuid::from_u128(4),
        revision_id: Uuid::from_u128(5),
        chunk_id: Uuid::from_u128(6),
        start_offset: 0,
        end_offset: 379,
    };
    let text = "ю".repeat(379);
    let preview = json!({"hits": [{
        "documentId": window.document_id, "latestRevisionId": window.revision_id,
        "excerptStartOffset": 0, "excerptEndOffset": 300, "excerpt": "ю".repeat(300)
    }, {"documentId": Uuid::from_u128(7)}]});
    let candidates = [(window, text.clone())];
    let mut expanded = preview.clone();
    assert_eq!(project_whole_search_chunks(&mut expanded, &candidates), vec![window]);
    assert_eq!(expanded["hits"][0]["excerpt"], text);
    assert_eq!(expanded["hits"][0]["excerptEndOffset"], 379);
    assert_eq!(expanded["hits"][1], preview["hits"][1]);
    let mut full = preview;
    full["hits"][1]["excerpt"] = json!("");
    let space = TOOL_MODEL_STRUCTURED_JSON_CHAR_LIMIT - full.to_string().chars().count();
    full["hits"][1]["excerpt"] = json!("x".repeat(space));
    let original = full.clone();
    assert!(project_whole_search_chunks(&mut full, &candidates).is_empty());
    assert_eq!(full, original);
}

#[test]
fn exact_chunk_window_is_admitted_once_and_requires_matching_duplicate() {
    let result = read_result("Read content", 0, 12);
    let mut reference = native_document_read_reference(READ_DOCUMENT_TOOL_NAME, &result).unwrap();
    let window = crate::mcp_types::McpExactChunkWindow {
        workspace_id: Uuid::from_u128(2),
        library_id: Uuid::from_u128(3),
        document_id: reference.document_id,
        revision_id: reference.revision_id.unwrap(),
        chunk_id: Uuid::from_u128(77),
        start_offset: reference.slice_start_offset,
        end_offset: reference.slice_end_offset,
    };
    attach_exact_chunk_windows(std::slice::from_mut(&mut reference), &[window]);
    let continuation =
        native_document_read_reference(READ_DOCUMENT_TOOL_NAME, &read_result(" next", 12, 17))
            .unwrap();
    let mut windows = vec![reference.clone(), continuation];
    join_document_continuations(&mut windows);
    assert_eq!(windows.len(), 2);
    assert_eq!(windows[0].exact_chunk_window, Some(window));
    let mut outcome = synthetic_success_outcome();
    outcome.document_references.push(reference.clone());
    let mut grounding = AssistantGroundingEvidence::default();
    let mut budget = EvidenceBudget::new();
    let mut manifest = AgentEvidenceManifest::default();
    assert!(admit_tool_grounding(&mut grounding, &mut budget, &mut manifest, &outcome));
    assert!(manifest.sources.is_empty());
    let charged = budget.measurement();
    assert!(admit_tool_grounding(&mut grounding, &mut budget, &mut manifest, &outcome));
    assert_eq!(budget.measurement(), charged);

    let mut contradictory = reference;
    contradictory.document_id = Uuid::from_u128(99);
    contradictory.exact_chunk_window.as_mut().unwrap().document_id = contradictory.document_id;
    outcome.document_references = vec![contradictory];
    assert!(!admit_tool_grounding(&mut grounding, &mut budget, &mut manifest, &outcome));
    assert_eq!(budget.measurement(), charged);
    assert!(manifest.sources.is_empty());
}

#[test]
fn search_preview_does_not_hide_the_identical_first_read_from_its_continuation() {
    let read = |s, start| {
        let mut result = read_result(s, start, 6);
        result.structured_content["sourceUri"] = json!("urn:stored:selected");
        native_document_read_reference(READ_DOCUMENT_TOOL_NAME, &result).unwrap()
    };
    let first = read("абв", 0);
    let mut preview = first.clone();
    preview.source_access = None;
    preview.source_uri = None;
    let mut grounding = AssistantGroundingEvidence::default();
    let mut budget = EvidenceBudget::new();
    let mut manifest = AgentEvidenceManifest::default();
    for window in [preview, first.clone(), read("где", 3)] {
        assert!(admit_document_references(&mut grounding, &mut budget, &mut manifest, &[window]));
    }
    let charged = budget.measurement();
    assert_eq!(charged.source_entries, 2);
    assert_eq!(charged.evidence_utf8_bytes, "абвгде".len());
    join_document_continuations(&mut grounding.document_references);
    let [joined] = grounding.document_references.as_slice() else {
        panic!("the complete read must survive an earlier matching preview");
    };
    assert_eq!(joined.source_access, first.source_access);
    assert_eq!(joined.source_uri, first.source_uri);
    assert_eq!(joined.excerpt, "абвгде");
    assert_eq!((joined.slice_start_offset, joined.slice_end_offset), (0, 6));
}

#[test]
fn exact_chunk_read_and_search_orders_share_one_window_and_charge() {
    let result = read_result("Read content", 0, 12);
    let read = native_document_read_reference(READ_DOCUMENT_TOOL_NAME, &result).unwrap();
    let window = crate::mcp_types::McpExactChunkWindow {
        workspace_id: Uuid::from_u128(2),
        library_id: Uuid::from_u128(3),
        document_id: read.document_id,
        revision_id: read.revision_id.unwrap(),
        chunk_id: Uuid::from_u128(77),
        start_offset: 0,
        end_offset: 12,
    };
    let mut search = read.clone();
    search.source_access = None;
    attach_exact_chunk_windows(std::slice::from_mut(&mut search), &[window]);
    for (first, second) in [(&read, &search), (&search, &read)] {
        let mut grounding = AssistantGroundingEvidence::default();
        let mut budget = EvidenceBudget::new();
        let mut manifest = AgentEvidenceManifest::default();
        assert!(admit_document_references(
            &mut grounding,
            &mut budget,
            &mut manifest,
            std::slice::from_ref(first)
        ));
        let charged = budget.measurement();
        assert!(admit_document_references(
            &mut grounding,
            &mut budget,
            &mut manifest,
            std::slice::from_ref(second)
        ));
        assert!(admit_document_references(
            &mut grounding,
            &mut budget,
            &mut manifest,
            std::slice::from_ref(&search)
        ));
        assert_eq!(budget.measurement(), charged);
        assert_eq!(grounding.document_references.len(), 1);
        assert_eq!(grounding.document_references[0].exact_chunk_window, Some(window));
        assert_eq!(grounding.document_references[0].source_access, read.source_access);
        assert_eq!(grounding.document_references[0].excerpt, "Read content");
        assert!(manifest.sources.is_empty());
        assert_eq!(manifest.source_texts(&grounding).collect::<Vec<_>>(), ["Read content"]);
        let mut mismatch = search.clone();
        mismatch.excerpt = "Wrong text!!".into();
        assert!(!admit_document_references(
            &mut grounding,
            &mut budget,
            &mut manifest,
            &[mismatch]
        ));
        assert_eq!(budget.measurement(), charged);
    }
}

#[test]
fn search_and_child_share_chunk_in_both_orders_and_replay_atomically() {
    let read = read_result("xxxxxxxxxx", 0, 10);
    let mut reference = native_document_read_reference(READ_DOCUMENT_TOOL_NAME, &read).unwrap();
    let window = crate::mcp_types::McpExactChunkWindow {
        workspace_id: Uuid::from_u128(2),
        library_id: Uuid::from_u128(3),
        document_id: reference.document_id,
        revision_id: reference.revision_id.unwrap(),
        chunk_id: Uuid::from_u128(77),
        start_offset: 0,
        end_offset: 10,
    };
    attach_exact_chunk_windows(std::slice::from_mut(&mut reference), &[window]);
    let mut report = child_report(SemanticSourceLocator::Chunk { chunk_id: window.chunk_id }, 10);
    report.sources[0].document_id = reference.document_id;
    report.sources[0].document_revision_id = window.revision_id;
    let mut other = reference.clone();
    other.document_id = Uuid::from_u128(100);
    other.exact_chunk_window = None;
    let mut outcome = synthetic_success_outcome();
    outcome.document_references = vec![reference.clone(), other];
    outcome.message_content = "visible batch".into();
    for child_first in [false, true] {
        let mut grounding = AssistantGroundingEvidence::default();
        let mut budget = EvidenceBudget::new();
        let mut manifest = AgentEvidenceManifest::default();
        if child_first {
            assert_eq!(
                admit_child_report_sources(&mut budget, &mut manifest, &grounding, &report),
                ChildReportAdmission::Admitted
            );
        }
        let mut seen = BTreeMap::new();
        record_effective_tool_payload_outcome(
            &mut seen,
            "effective".into(),
            "raw".into(),
            &outcome,
        );
        let EffectiveToolPayloadState::Completed(payload) = seen.remove("effective").unwrap().state
        else {
            panic!("completed payload");
        };
        let replay = *payload;
        assert!(replay.is_replay);
        assert!(admit_tool_grounding(&mut grounding, &mut budget, &mut manifest, &replay));
        if !child_first {
            assert_eq!(
                admit_child_report_sources(&mut budget, &mut manifest, &grounding, &report),
                ChildReportAdmission::Admitted
            );
        }
        let charged = budget.measurement();
        assert_eq!(charged.source_entries, 2);
        assert_eq!(charged.evidence_utf8_bytes, 20);
        assert!(admit_tool_grounding(&mut grounding, &mut budget, &mut manifest, &outcome));
        assert_eq!(
            admit_child_report_sources(&mut budget, &mut manifest, &grounding, &report),
            ChildReportAdmission::Admitted
        );
        assert_eq!(budget.measurement(), charged);
        assert_eq!(manifest.sources.len(), 1);
        assert_eq!(grounding.document_references[0].exact_chunk_window, Some(window));
        let mut bad = outcome.clone();
        bad.document_references[0].excerpt = "yyyyyyyyyy".into();
        bad.message_content = "secret contradictory text".into();
        assert!(!admit_tool_grounding(&mut grounding, &mut budget, &mut manifest, &bad));
        assert!(!admitted_tool_message(&bad, false).contains("secret"));
        let mut changed = report.clone();
        changed.sources[0].text = "yyyyyyyyyy".into();
        assert_eq!(
            admit_child_report_sources(&mut budget, &mut manifest, &grounding, &changed),
            ChildReportAdmission::InvalidSource
        );
        assert_eq!(budget.measurement(), charged);
        assert_eq!(grounding.document_references.len(), 2);
    }
}

#[test]
fn exact_chunk_ambiguous_or_unmatched_window_cannot_attach_chunk() {
    let result = read_result("Read content", 0, 12);
    let mut reference = native_document_read_reference(READ_DOCUMENT_TOOL_NAME, &result).unwrap();
    let window = crate::mcp_types::McpExactChunkWindow {
        workspace_id: Uuid::from_u128(2),
        library_id: Uuid::from_u128(3),
        document_id: reference.document_id,
        revision_id: reference.revision_id.unwrap(),
        chunk_id: Uuid::from_u128(77),
        start_offset: 0,
        end_offset: 12,
    };
    attach_exact_chunk_windows(std::slice::from_mut(&mut reference), &[window, window]);
    assert!(reference.exact_chunk_window.is_none());
    let mut wrong = window;
    wrong.revision_id = Uuid::from_u128(123);
    attach_exact_chunk_windows(std::slice::from_mut(&mut reference), &[wrong]);
    assert!(reference.exact_chunk_window.is_none());
}

#[test]
fn non_admitted_exact_window_result_body_is_not_persisted_in_debug() {
    let result = read_result("Read content", 0, 12);
    let mut outcome = synthetic_success_outcome();
    let mut reference = native_document_read_reference(READ_DOCUMENT_TOOL_NAME, &result).unwrap();
    let window = crate::mcp_types::McpExactChunkWindow {
        workspace_id: Uuid::from_u128(2),
        library_id: Uuid::from_u128(3),
        document_id: reference.document_id,
        revision_id: reference.revision_id.unwrap(),
        chunk_id: Uuid::from_u128(77),
        start_offset: 0,
        end_offset: 12,
    };
    attach_exact_chunk_windows(std::slice::from_mut(&mut reference), &[window]);
    outcome.document_references.push(reference);
    outcome.result_text = Some("protected body".into());
    outcome.result_json = Some(json!({"protected": "body"}));

    let (withheld_text, withheld_json) = debug_result_payload(&outcome, false);
    let withheld_text = withheld_text.expect("rejection text");
    assert!(!withheld_text.contains("protected body"));
    assert!(withheld_json.is_none(), "a rejected body must not survive in debug");

    let (admitted_text, admitted_json) = debug_result_payload(&outcome, true);
    assert_eq!(admitted_text.as_deref(), Some("protected body"));
    assert!(admitted_json.is_some());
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
            "matchingDocuments": 100,
            "countableDocuments": 100, "incompleteDocuments": 0, "evidenceTruncated": false,
            "evidenceOffset": 0, "evidence": evidence
        }),
        is_error: false,
    };
    let projected =
        source_tool_result_for_model(COUNT_WORD_OCCURRENCES_TOOL_NAME, &result).unwrap();
    assert!(!projected.is_error);
    let payload = projected.structured_content;
    assert_eq!(payload["total"], json!(100));
    assert_eq!(payload["matchingDocuments"], json!(100));
    assert_eq!(payload["complete"], json!(true));
    assert_eq!(payload["evidence"][0], evidence[0]);
    assert_eq!(payload["evidenceTruncated"], json!(true));
    let retained = payload["evidence"].as_array().unwrap().len();
    assert!((1..100).contains(&retained));
    assert_eq!(payload["omittedEvidenceRows"], json!(100 - retained));
}

#[test]
fn count_page_cannot_silently_skip_an_oversized_first_document() {
    let mut page = count_page(1, &[2], Some("next"));
    page.evidence[0].document_title = Some("я".repeat(TOOL_MODEL_STRUCTURED_JSON_CHAR_LIMIT));
    let native =
        McpToolResult { content: vec![], is_error: false, structured_content: json!(page) };
    let result = source_tool_result_for_model(COUNT_WORD_OCCURRENCES_TOOL_NAME, &native).unwrap();
    assert!(result.is_error);
    assert_eq!(result.structured_content["errorKind"], "agent_tool_context_limit");
    assert!(result.structured_content.get("continuationToken").is_none());
    assert!(
        native_word_count_observation(COUNT_WORD_OCCURRENCES_TOOL_NAME, &native, &result).is_none()
    );
}

#[test]
fn count_continuation_advances_by_visible_rows_and_reassembles_the_list() {
    let mut grounding = AssistantGroundingEvidence::default();
    let mut budget = EvidenceBudget::new();
    let mut manifest = AgentEvidenceManifest::default();
    let mut cursor = None::<String>;
    let mut start = 0;
    let mut full = count_page(0, &(1..=101).collect::<Vec<_>>(), None);
    full.total = Some(101);
    full.matching_documents = Some(101);
    full.countable_documents = 101;
    let witness = full.witness.as_ref().unwrap();
    while start < full.evidence.len() {
        let end = (start + 100).min(full.evidence.len());
        let mut page = full.clone();
        page.evidence = full.evidence[start..end].to_vec();
        page.evidence_offset = start as u64;
        page.continuation_token = (end < 101).then(|| witness.continuation(end as u64));
        let native =
            McpToolResult { content: vec![], is_error: false, structured_content: json!(page) };
        let projected =
            source_tool_result_for_model(COUNT_WORD_OCCURRENCES_TOOL_NAME, &native).unwrap();
        assert!(projected.structured_content.get("witness").is_none());
        let visible =
            native_word_count_observation(COUNT_WORD_OCCURRENCES_TOOL_NAME, &native, &projected)
                .unwrap();
        assert_eq!(visible.evidence_offset, start as u64);
        assert!(!visible.evidence.is_empty());
        start += visible.evidence.len();
        let mut outcome = synthetic_success_outcome();
        outcome.arguments_json = Some(json!({"continuationToken": cursor}).to_string());
        cursor = visible.continuation_token.clone();
        assert_eq!(cursor, (start < 101).then(|| witness.continuation(start as u64)));
        outcome.word_count = Some(Box::new(visible));
        assert!(admit_tool_grounding(&mut grounding, &mut budget, &mut manifest, &outcome));
    }
    assert_eq!(grounding.word_counts.len(), 1);
    assert_eq!(grounding.word_counts[0].evidence, full.evidence);
    assert_eq!(grounding.word_counts[0].total, Some(101));
    assert!(!grounding.word_counts[0].evidence_truncated);
}

#[test]
fn native_count_observation_keeps_exact_matching_documents_and_witness() {
    let witness = json!({
        "principalId": Uuid::from_u128(1), "workspaceId": Uuid::from_u128(2),
        "libraryId": Uuid::from_u128(3), "word": "Zevrin",
        "scopeDigest": "0".repeat(64), "snapshotDigest": "a".repeat(64),
        "sourceTruthVersion": 11
    });
    let payload = json!({
        "library": "ws/lib", "word": "Zevrin", "complete": true,
        "total": 7, "matchingDocuments": 2, "countableDocuments": 3,
        "incompleteDocuments": 0, "documentGrantsOnly": false,
        "evidenceOffset": 0, "evidence": [], "evidenceTruncated": false
    });
    let projected =
        McpToolResult { content: Vec::new(), structured_content: payload.clone(), is_error: false };
    let mut native_payload = payload.clone();
    native_payload["witness"] = witness;
    let native =
        McpToolResult { content: Vec::new(), structured_content: native_payload, is_error: false };
    let observation =
        native_word_count_observation(COUNT_WORD_OCCURRENCES_TOOL_NAME, &native, &projected)
            .expect("complete count observation");
    assert_eq!(observation.exact_total(), Some(7));
    assert_eq!(observation.exact_matching_documents(), Some(2));
    assert!(observation.witness.is_some());

    let mut missing_payload = payload;
    missing_payload.as_object_mut().unwrap().remove("matchingDocuments");
    let missing =
        McpToolResult { content: Vec::new(), structured_content: missing_payload, is_error: false };
    assert!(
        native_word_count_observation(COUNT_WORD_OCCURRENCES_TOOL_NAME, &native, &missing)
            .is_none()
    );
    let mut incomplete = projected;
    incomplete.structured_content["complete"] = json!(false);
    incomplete.structured_content["total"] = Value::Null;
    incomplete.structured_content["matchingDocuments"] = json!(0);
    assert!(
        native_word_count_observation(COUNT_WORD_OCCURRENCES_TOOL_NAME, &native, &incomplete)
            .is_none()
    );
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
    let mut manifest = AgentEvidenceManifest::default();
    assert!(!admit_tool_grounding(&mut grounding, &mut budget, &mut manifest, &outcome));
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
            admit_child_report_sources(
                &mut budget,
                &mut manifest,
                &AssistantGroundingEvidence::default(),
                &report
            ),
            ChildReportAdmission::InadmissiblePresentation
        );
        assert!(manifest.sources.is_empty());
        assert_eq!(budget.measurement(), before);
    }
    let report = child_report(SemanticSourceLocator::Chunk { chunk_id: Uuid::from_u128(13) }, 10);
    assert_eq!(
        admit_child_report_sources(
            &mut budget,
            &mut manifest,
            &AssistantGroundingEvidence::default(),
            &report
        ),
        ChildReportAdmission::Admitted
    );
    let admitted = budget.measurement();
    assert_eq!(
        admit_child_report_sources(
            &mut budget,
            &mut manifest,
            &AssistantGroundingEvidence::default(),
            &report
        ),
        ChildReportAdmission::Admitted
    );
    let mut changed = report;
    changed.sources[0].document_revision_id = Uuid::from_u128(99);
    assert_eq!(
        admit_child_report_sources(
            &mut budget,
            &mut manifest,
            &AssistantGroundingEvidence::default(),
            &changed
        ),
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
    let child = test_execution(Uuid::from_u128(60));
    outcome.child = Some(child);
    outcome.message_content = "refused child draft".into();
    outcome.result_text = Some(outcome.message_content.clone());
    outcome.result_json = Some(serde_json::json!({"answer": "refused child draft"}));
    let mut state = McpAgentLoopState::for_tests();
    let before = state.evidence_budget.measurement();
    let mut observed = ObservedAgentToolOutcomes::default();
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
    let debug = &observed.response_tool_calls[0];
    assert!(debug.result_json.is_none());
    assert_eq!(debug.result_text, state.messages[0].content);
    assert!(state.assistant_grounding.source_texts().next().is_none());
    assert!(state.child_query_execution_ids.is_empty());
    assert_eq!(observed.child_query_execution_ids, [child.query_execution_id]);
    assert_eq!(observed.child_runtime_execution_ids, [child.runtime_execution_id]);
    assert!(!observed.iteration_made_progress);
    assert_eq!(state.evidence_budget.measurement(), before);
}

#[test]
fn a_child_first_admitted_on_replay_is_available_for_reference_materialization() {
    let child = test_execution(Uuid::from_u128(61));
    let call = ChatToolCall {
        id: "server-answer".into(),
        name: GROUNDED_ANSWER_TOOL_NAME.into(),
        arguments_json: "{}".into(),
    };
    let mut outcome = synthetic_success_outcome();
    outcome.child = Some(child);
    let mut state = McpAgentLoopState::for_tests();
    let mut observed = ObservedAgentToolOutcomes::default();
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
    assert_eq!(observed.child_query_execution_ids, [child.query_execution_id]);
    assert_eq!(observed.child_runtime_execution_ids, [child.runtime_execution_id]);
    assert!(observed.response_tool_calls[0].replayed_query_execution_id.is_none());
    observed.response_tool_calls.clear();
    observed.child_query_execution_ids.clear();
    observed.child_runtime_execution_ids.clear();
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
    assert_eq!(state.child_query_execution_ids, [child.query_execution_id]);
    assert!(observed.child_query_execution_ids.is_empty());
    assert!(observed.child_runtime_execution_ids.is_empty());
    assert_eq!(observed.response_tool_calls.len(), 2);
    assert!(
        observed
            .response_tool_calls
            .iter()
            .all(|call| { call.replayed_query_execution_id == Some(child.query_execution_id) })
    );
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
    let message: Value =
        serde_json::from_str(state.messages[0].content.as_deref().unwrap()).unwrap();
    assert_eq!(message["structuredContent"]["errorKind"], "stale_revision");
    assert_eq!(state.successful_tool_call_count, 0);
    assert!(state.assistant_grounding.source_texts().next().is_none());
}
