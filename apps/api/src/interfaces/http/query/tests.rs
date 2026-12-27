use super::turn_stream::ASSISTANT_TURN_TERMINAL_EVENT_RESERVE;
use super::ui_projection::UI_VISIBLE_REFERENCE_LIMIT;
use super::*;
use crate::domains::query::QueryTurn;
use std::collections::HashMap;

fn activity_event() -> AssistantActivityEvent {
    AssistantActivityEvent {
        event_type: "working",
        deadline_ms: None,
        iteration: None,
        provider_kind: None,
        model_name: None,
        tool_call_count: None,
        has_final_answer: None,
        tool_name: None,
        elapsed_ms: None,
        is_error: None,
        child_execution_id: None,
        result_preview: None,
    }
}

fn assistant_runtime_summary() -> ironrag_contracts::assistant::AssistantRuntimeSummary {
    let now = ironrag_contracts::Timestamp::now();
    ironrag_contracts::assistant::AssistantRuntimeSummary {
        runtime_execution_id: Uuid::new_v4(),
        lifecycle_state: "completed".to_string(),
        active_stage: None,
        turn_budget: 1,
        turn_count: 1,
        parallel_action_limit: 1,
        failure_code: None,
        failure_summary_redacted: None,
        policy_summary: ironrag_contracts::assistant::AssistantPolicySummary {
            allow_count: 0,
            reject_count: 0,
            terminate_count: 0,
            recent_decisions: Vec::new(),
        },
        accepted_at: now,
        completed_at: Some(now),
    }
}

fn chunk_reference(rank: i32, id: u128) -> ironrag_contracts::assistant::AssistantChunkReference {
    ironrag_contracts::assistant::AssistantChunkReference {
        execution_id: Uuid::from_u128(1),
        chunk_id: Uuid::from_u128(id),
        revision_id: None,
        rank: Some(rank),
        score: Some(1.0 / f64::from(rank.max(1))),
        document_id: None,
        document_title: None,
        section_path: Vec::new(),
        excerpt: None,
        source_access: None,
    }
}

fn prepared_segment_reference(
    rank: i32,
    id: u128,
) -> ironrag_contracts::assistant::AssistantPreparedSegmentReference {
    ironrag_contracts::assistant::AssistantPreparedSegmentReference {
        execution_id: Uuid::from_u128(1),
        segment_id: Uuid::from_u128(id),
        revision_id: Uuid::from_u128(id + 100),
        block_kind: "paragraph".to_string(),
        rank,
        score: 1.0 / f64::from(rank.max(1)),
        heading_trail: Vec::new(),
        section_path: Vec::new(),
        document_id: None,
        document_title: None,
        document_hint: None,
        source_access: None,
    }
}

fn document_window_reference(
    rank: i32,
    document_id: Uuid,
    revision_id: Uuid,
    start: usize,
    end: usize,
    excerpt: &str,
) -> ironrag_contracts::assistant::AssistantDocumentWindowReference {
    ironrag_contracts::assistant::AssistantDocumentWindowReference {
        execution_id: Uuid::from_u128(1),
        document_id,
        revision_id,
        document_title: "Runbook".to_string(),
        slice_start_offset: start,
        slice_end_offset: end,
        excerpt: excerpt.to_string(),
        semantic_source_id: None,
        rank,
        source_access: None,
    }
}

fn technical_fact_reference(
    rank: i32,
    id: u128,
) -> ironrag_contracts::assistant::AssistantTechnicalFactReference {
    ironrag_contracts::assistant::AssistantTechnicalFactReference {
        execution_id: Uuid::from_u128(1),
        fact_id: Uuid::from_u128(id),
        revision_id: Uuid::from_u128(id + 100),
        fact_kind: "scalar".to_string(),
        normalized_value: id.to_string(),
        display_value: id.to_string(),
        rank,
        score: 1.0 / f64::from(rank.max(1)),
    }
}

fn technical_fact_reference_with_revision(
    rank: i32,
    id: u128,
    revision_id: u128,
) -> ironrag_contracts::assistant::AssistantTechnicalFactReference {
    ironrag_contracts::assistant::AssistantTechnicalFactReference {
        revision_id: Uuid::from_u128(revision_id),
        ..technical_fact_reference(rank, id)
    }
}

fn entity_reference(rank: i32, id: u128) -> ironrag_contracts::assistant::AssistantEntityReference {
    ironrag_contracts::assistant::AssistantEntityReference {
        execution_id: Uuid::from_u128(1),
        node_id: Uuid::from_u128(id),
        rank,
        score: 1.0 / f64::from(rank.max(1)),
        label: id.to_string(),
        entity_type: None,
        summary: None,
    }
}

fn relation_reference(
    rank: i32,
    id: u128,
) -> ironrag_contracts::assistant::AssistantRelationReference {
    ironrag_contracts::assistant::AssistantRelationReference {
        execution_id: Uuid::from_u128(1),
        edge_id: Uuid::from_u128(id),
        rank,
        score: 1.0 / f64::from(rank.max(1)),
        predicate: id.to_string(),
        normalized_assertion: None,
    }
}

fn evidence_bundle_with_references(
    chunk_references: Vec<ironrag_contracts::assistant::AssistantChunkReference>,
    prepared_segment_references: Vec<
        ironrag_contracts::assistant::AssistantPreparedSegmentReference,
    >,
    technical_fact_references: Vec<ironrag_contracts::assistant::AssistantTechnicalFactReference>,
    entity_references: Vec<ironrag_contracts::assistant::AssistantEntityReference>,
    relation_references: Vec<ironrag_contracts::assistant::AssistantRelationReference>,
) -> ironrag_contracts::assistant::AssistantEvidenceBundle {
    ironrag_contracts::assistant::AssistantEvidenceBundle {
        chunk_references,
        prepared_segment_references,
        document_window_references: Vec::new(),
        technical_fact_references,
        entity_references,
        relation_references,
        reference_summary: None,
        verification_state: ironrag_contracts::assistant::AssistantVerificationState::Verified,
        verification_warnings: Vec::new(),
        semantic_verification: None,
        answer_disposition: ironrag_contracts::assistant::AssistantAnswerDisposition::FactualReady,
        clarification: ironrag_contracts::assistant::AssistantClarification::default(),
        runtime_summary: assistant_runtime_summary(),
        runtime_stage_summaries: Vec::new(),
    }
}

fn execution_detail_from_evidence(
    evidence: ironrag_contracts::assistant::AssistantEvidenceBundle,
) -> ironrag_contracts::assistant::AssistantExecutionDetail {
    let now = ironrag_contracts::Timestamp::now();
    let context_bundle_id = Uuid::new_v4();
    let execution_id = Uuid::new_v4();
    ironrag_contracts::assistant::AssistantExecutionDetail {
        context_bundle_id,
        execution: ironrag_contracts::assistant::AssistantExecution {
            id: execution_id,
            workspace_id: Uuid::new_v4(),
            library_id: Uuid::new_v4(),
            conversation_id: Uuid::new_v4(),
            context_bundle_id,
            request_turn_id: None,
            response_turn_id: None,
            binding_id: None,
            runtime_execution_id: evidence.runtime_summary.runtime_execution_id,
            lifecycle_state: "completed".to_string(),
            active_stage: None,
            query_text: "neutral question".to_string(),
            failure_code: None,
            started_at: now,
        },
        runtime_summary: evidence.runtime_summary,
        runtime_stage_summaries: evidence.runtime_stage_summaries,
        request_turn: None,
        response_turn: None,
        chunk_references: evidence.chunk_references,
        prepared_segment_references: evidence.prepared_segment_references,
        document_window_references: evidence.document_window_references,
        technical_fact_references: evidence.technical_fact_references,
        entity_references: evidence.entity_references,
        relation_references: evidence.relation_references,
        reference_summary: evidence.reference_summary,
        verification_state: evidence.verification_state,
        verification_warnings: evidence.verification_warnings,
        semantic_verification: evidence.semantic_verification,
        answer_disposition: evidence.answer_disposition,
        clarification: evidence.clarification,
    }
}

fn semantic_report_with_claim(
    locator: ironrag_contracts::assistant::semantic_verification::SemanticSourceLocator,
    document_id: Uuid,
    revision_id: Uuid,
) -> ironrag_contracts::assistant::semantic_verification::SemanticVerificationReport {
    use ironrag_contracts::assistant::semantic_verification::{
        SEMANTIC_VERIFICATION_PROTOCOL_VERSION, SemanticAnswerUnit, SemanticAssessment,
        SemanticByteSpan, SemanticClaimSupport, SemanticCompleteness, SemanticEvidenceLink,
        SemanticEvidenceScope, SemanticResponseClassification, SemanticSourceEntry,
        SemanticUnitVerdict, SemanticVerificationOutcome, SemanticVerificationReport,
    };
    let quote = "Authorized claim support";
    SemanticVerificationReport {
        word_counts: Vec::new(),
        protocol_version: SEMANTIC_VERIFICATION_PROTOCOL_VERSION,
        question_sha256: "b".repeat(64),
        checked_answer_sha256: "c".repeat(64),
        visible_answer_sha256: Some("c".repeat(64)),
        evidence_manifest_sha256: "d".repeat(64),
        answer_units: vec![SemanticAnswerUnit {
            unit_id: "unit-1".to_string(),
            span: SemanticByteSpan { start: 0, end: 1 },
            text: "x".to_string(),
        }],
        sources: vec![SemanticSourceEntry {
            source_id: "source-1".to_string(),
            document_id,
            document_revision_id: revision_id,
            locator,
            scope: SemanticEvidenceScope::SelectedExcerpt,
            text_sha256: "a".repeat(64),
            text: quote.to_string(),
        }],
        elapsed_ms: 1,
        provider_call_id: None,
        preparation_limit: None,
        required_verbatim: Vec::new(),
        outcome: SemanticVerificationOutcome::Completed {
            assessment: SemanticAssessment {
                claim_support: SemanticClaimSupport::Supported,
                units: vec![SemanticUnitVerdict {
                    word_count_claims: Vec::new(),
                    word_document_count_claims: Vec::new(),
                    unit_id: "unit-1".to_string(),
                    support: SemanticClaimSupport::Supported,
                    asserts_document_absence: false,
                    evidence: vec![SemanticEvidenceLink {
                        source_id: "source-1".to_string(),
                        span: SemanticByteSpan { start: 0, end: quote.len() },
                        quote: quote.to_string(),
                    }],
                }],
                completeness: SemanticCompleteness::Complete,
                missing_caveats: Vec::new(),
                response_classification: SemanticResponseClassification::FactualAnswer,
            },
        },
    }
}

fn semantic_report_not_run()
-> ironrag_contracts::assistant::semantic_verification::SemanticVerificationReport {
    use ironrag_contracts::assistant::semantic_verification::{
        SEMANTIC_VERIFICATION_PROTOCOL_VERSION, SemanticNotRunReason, SemanticPreparationBound,
        SemanticPreparationLimit, SemanticVerificationOutcome, SemanticVerificationReport,
    };
    SemanticVerificationReport {
        word_counts: Vec::new(),
        protocol_version: SEMANTIC_VERIFICATION_PROTOCOL_VERSION,
        question_sha256: "b".repeat(64),
        checked_answer_sha256: "c".repeat(64),
        visible_answer_sha256: None,
        evidence_manifest_sha256: "d".repeat(64),
        answer_units: Vec::new(),
        sources: Vec::new(),
        elapsed_ms: 0,
        provider_call_id: None,
        required_verbatim: Vec::new(),
        preparation_limit: Some(SemanticPreparationLimit {
            bound: SemanticPreparationBound::SourceEntries,
            actual: 49,
            limit: 48,
        }),
        outcome: SemanticVerificationOutcome::NotRun {
            reason: SemanticNotRunReason::InputLimitExceeded,
        },
    }
}

fn query_execution_detail_with_chunks(count: usize) -> QueryExecutionDetail {
    let now = ironrag_contracts::Timestamp::now();
    let execution = query_execution_with_state(
        crate::domains::agent_runtime::RuntimeLifecycleState::Completed,
        None,
        None,
    );
    let execution_id = execution.id;
    QueryExecutionDetail {
        runtime_summary: RuntimeExecutionSummary {
            runtime_execution_id: execution.runtime_execution_id,
            lifecycle_state: crate::domains::agent_runtime::RuntimeLifecycleState::Completed,
            active_stage: None,
            turn_budget: 1,
            turn_count: 1,
            parallel_action_limit: 1,
            failure_code: None,
            failure_summary_redacted: None,
            policy_summary: RuntimePolicySummary::default(),
            accepted_at: now,
            completed_at: Some(now),
        },
        runtime_stage_summaries: Vec::new(),
        request_turn: None,
        response_turn: None,
        chunk_references: (0..count)
            .map(|index| QueryChunkReference {
                execution_id,
                chunk_id: Uuid::from_u128(1_000 + index as u128),
                revision_id: Some(Uuid::from_u128(2_000 + index as u128)),
                rank: Some(i32::try_from(index + 1).expect("test rank fits i32")),
                score: Some(1.0 / (index + 1) as f64),
                document_id: None,
                document_title: None,
                section_path: Vec::new(),
                excerpt: None,
                source_access: None,
            })
            .collect(),
        prepared_segment_references: Vec::new(),
        document_window_references: Vec::new(),
        technical_fact_references: Vec::new(),
        graph_node_references: Vec::new(),
        graph_edge_references: Vec::new(),
        verification_state: QueryVerificationState::Verified,
        verification_warnings: Vec::new(),
        semantic_verification: None,
        answer_disposition: crate::domains::query::QueryAnswerDisposition::FactualReady,
        clarification: QueryClarification::default(),
        query_ir: None,
        execution,
    }
}

fn query_execution_with_state(
    lifecycle_state: crate::domains::agent_runtime::RuntimeLifecycleState,
    request_turn_id: Option<Uuid>,
    response_turn_id: Option<Uuid>,
) -> QueryExecution {
    QueryExecution {
        id: Uuid::new_v4(),
        workspace_id: Uuid::new_v4(),
        library_id: Uuid::new_v4(),
        conversation_id: Uuid::new_v4(),
        context_bundle_id: Uuid::new_v4(),
        request_turn_id,
        response_turn_id,
        binding_id: None,
        runtime_execution_id: Uuid::new_v4(),
        lifecycle_state,
        active_stage: None,
        query_text: "neutral question".to_string(),
        failure_code: None,
        started_at: ironrag_contracts::Timestamp::now(),
    }
}

#[test]
fn pending_session_execution_maps_to_empty_assistant_message() {
    let request_turn_id = Uuid::new_v4();
    let observed_at = ironrag_contracts::Timestamp::now();
    let mut execution = query_execution_with_state(
        crate::domains::agent_runtime::RuntimeLifecycleState::Running,
        Some(request_turn_id),
        None,
    );
    execution.started_at = observed_at - time::SignedDuration::milliseconds(12_345);

    assert!(is_pending_session_execution(&execution));

    let message = map_pending_execution_to_message(&execution, observed_at);
    assert_eq!(message.id, execution.id);
    assert_eq!(message.role, ironrag_contracts::assistant::AssistantTurnRole::Assistant);
    assert!(message.content.is_empty());
    assert_eq!(message.timestamp, execution.started_at);
    assert_eq!(message.elapsed_ms, Some(12_345));
    assert_eq!(message.execution_id, Some(execution.id));
    assert!(message.evidence.is_none());
}

#[test]
fn repair_exhausted_stream_and_history_have_the_same_safe_failure() {
    let request_turn_id = Uuid::new_v4();
    let mut execution = query_execution_with_state(
        crate::domains::agent_runtime::RuntimeLifecycleState::Failed,
        Some(request_turn_id),
        None,
    );
    let error = ApiError::QueryAnswerUnverified;
    execution.failure_code = Some(error.kind().to_string());

    assert!(is_unanswered_terminal_session_execution(&execution));
    assert!(!is_pending_session_execution(&execution));

    let message = map_unanswered_terminal_execution_to_message(&execution);
    assert_eq!(message.id, execution.id);
    assert_eq!(message.role, ironrag_contracts::assistant::AssistantTurnRole::Assistant);
    let event = AssistantTurnStreamEvent::Failed { code: error.kind(), message: error.to_string() };
    let encoded = serde_json::to_value(event).expect("event serializes");
    assert_eq!(encoded["type"], "failed");
    assert_eq!(encoded["code"], "query_answer_unverified");
    assert_eq!(message.content, error.kind());
    assert_eq!(message.execution_id, Some(execution.id));
    assert!(message.elapsed_ms.is_none());
    assert!(message.evidence.is_none());
}

#[test]
fn conversation_messages_insert_followups_after_the_request_turn() {
    let conversation_id = Uuid::new_v4();
    let user_turn_id = Uuid::new_v4();
    let now = ironrag_contracts::Timestamp::now();
    let turns = vec![QueryTurn {
        id: user_turn_id,
        conversation_id,
        turn_index: 1,
        turn_kind: crate::domains::query::QueryTurnKind::User,
        author_principal_id: None,
        content_text: "how do I update the register?".to_string(),
        execution_id: None,
        created_at: now,
    }];
    let mut failed = query_execution_with_state(
        crate::domains::agent_runtime::RuntimeLifecycleState::Failed,
        Some(user_turn_id),
        None,
    );
    failed.failure_code = Some("provider_unavailable".to_string());

    let messages = conversation_messages_from_turns(turns, HashMap::new(), vec![failed], now);
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0].role, ironrag_contracts::assistant::AssistantTurnRole::User);
    assert_eq!(messages[1].role, ironrag_contracts::assistant::AssistantTurnRole::Assistant);
    assert_eq!(messages[1].content, "provider_unavailable");
}

#[test]
fn terminal_or_answered_execution_is_not_session_pending() {
    let request_turn_id = Uuid::new_v4();
    let response_turn_id = Uuid::new_v4();
    let answered = query_execution_with_state(
        crate::domains::agent_runtime::RuntimeLifecycleState::Running,
        Some(request_turn_id),
        Some(response_turn_id),
    );
    let failed = query_execution_with_state(
        crate::domains::agent_runtime::RuntimeLifecycleState::Failed,
        Some(request_turn_id),
        None,
    );
    let orphan = query_execution_with_state(
        crate::domains::agent_runtime::RuntimeLifecycleState::Running,
        None,
        None,
    );

    assert!(!is_pending_session_execution(&answered));
    assert!(!is_pending_session_execution(&failed));
    assert!(!is_pending_session_execution(&orphan));
}

#[tokio::test]
async fn assistant_activity_stream_reserves_terminal_capacity() {
    let (sender, mut receiver) = tokio::sync::mpsc::channel::<AssistantTurnStreamEvent>(
        ASSISTANT_TURN_TERMINAL_EVENT_RESERVE + 2,
    );

    for _ in 0..100 {
        send_assistant_activity(&sender, activity_event());
    }

    assert_eq!(sender.capacity(), ASSISTANT_TURN_TERMINAL_EVENT_RESERVE);
    tokio::time::timeout(
        Duration::from_millis(50),
        send_required_turn_stream_event(
            &sender,
            AssistantTurnStreamEvent::Failed { code: "internal", message: "panic".to_string() },
        ),
    )
    .await
    .expect("terminal event should not wait behind activity backlog");

    let mut saw_failure = false;
    while let Ok(Some(event)) =
        tokio::time::timeout(Duration::from_millis(50), receiver.recv()).await
    {
        if matches!(event, AssistantTurnStreamEvent::Failed { .. }) {
            saw_failure = true;
            break;
        }
    }
    assert!(saw_failure);
}

#[test]
fn map_turn_to_message_preserves_hydrated_evidence() {
    let now = ironrag_contracts::Timestamp::now();
    let execution_id = Uuid::new_v4();
    let evidence = ironrag_contracts::assistant::AssistantEvidenceBundle {
        chunk_references: Vec::new(),
        prepared_segment_references: Vec::new(),
        document_window_references: Vec::new(),
        technical_fact_references: Vec::new(),
        entity_references: Vec::new(),
        relation_references: Vec::new(),
        reference_summary: None,
        verification_state: ironrag_contracts::assistant::AssistantVerificationState::Verified,
        verification_warnings: Vec::new(),
        semantic_verification: None,
        answer_disposition: ironrag_contracts::assistant::AssistantAnswerDisposition::FactualReady,
        clarification: ironrag_contracts::assistant::AssistantClarification::default(),
        runtime_summary: ironrag_contracts::assistant::AssistantRuntimeSummary {
            runtime_execution_id: Uuid::new_v4(),
            lifecycle_state: "completed".to_string(),
            active_stage: None,
            turn_budget: 4,
            turn_count: 1,
            parallel_action_limit: 2,
            failure_code: None,
            failure_summary_redacted: None,
            policy_summary: ironrag_contracts::assistant::AssistantPolicySummary {
                allow_count: 0,
                reject_count: 0,
                terminate_count: 0,
                recent_decisions: Vec::new(),
            },
            accepted_at: now,
            completed_at: Some(now),
        },
        runtime_stage_summaries: vec![ironrag_contracts::assistant::AssistantRuntimeStageSummary {
            stage_kind: "retrieve".to_string(),
            stage_label: "Retrieve".to_string(),
            duration_ms: None,
        }],
    };

    let message = map_turn_to_message(
        QueryTurn {
            id: Uuid::new_v4(),
            conversation_id: Uuid::new_v4(),
            turn_index: 1,
            turn_kind: crate::domains::query::QueryTurnKind::Assistant,
            author_principal_id: None,
            content_text: "answer".to_string(),
            execution_id: Some(execution_id),
            created_at: now,
        },
        Some(evidence),
    );

    let hydrated_evidence =
        message.evidence.expect("hydrated session messages must retain assistant evidence");
    assert_eq!(message.execution_id, Some(execution_id));
    assert_eq!(
        hydrated_evidence.verification_state,
        ironrag_contracts::assistant::AssistantVerificationState::Verified
    );
    assert_eq!(hydrated_evidence.runtime_stage_summaries.len(), 1);
    assert_eq!(hydrated_evidence.runtime_stage_summaries[0].stage_kind, "retrieve");
}

#[test]
fn ui_reference_projection_caps_metadata_after_document_sources() {
    let evidence = evidence_bundle_with_references(
        (0..8).map(|index| chunk_reference(20 + index, 10 + index as u128)).collect(),
        Vec::new(),
        (0..5).map(|index| technical_fact_reference(1 + index, 30 + index as u128)).collect(),
        Vec::new(),
        Vec::new(),
    );

    let projected = project_ui_evidence_bundle(evidence);
    let returned_count = projected.chunk_references.len()
        + projected.prepared_segment_references.len()
        + projected.technical_fact_references.len()
        + projected.entity_references.len()
        + projected.relation_references.len();

    assert_eq!(returned_count, UI_VISIBLE_REFERENCE_LIMIT);
    assert_eq!(projected.chunk_references.len(), 8);
    assert_eq!(projected.technical_fact_references.len(), 4);
    assert_eq!(
        projected.reference_summary,
        Some(ironrag_contracts::assistant::AssistantReferenceSummary {
            total_count: 13,
            returned_count: UI_VISIBLE_REFERENCE_LIMIT,
            truncated: true,
        })
    );
}

#[test]
fn ui_reference_projection_keeps_small_sets_without_truncation() {
    let evidence = evidence_bundle_with_references(
        vec![chunk_reference(2, 10)],
        vec![prepared_segment_reference(1, 20)],
        vec![technical_fact_reference(3, 30)],
        vec![entity_reference(4, 40)],
        vec![relation_reference(5, 50)],
    );

    let projected = project_ui_evidence_bundle(evidence);

    assert_eq!(projected.chunk_references.len(), 1);
    assert_eq!(projected.prepared_segment_references.len(), 1);
    assert_eq!(projected.technical_fact_references.len(), 1);
    assert_eq!(projected.entity_references.len(), 1);
    assert_eq!(projected.relation_references.len(), 1);
    assert_eq!(
        projected.reference_summary,
        Some(ironrag_contracts::assistant::AssistantReferenceSummary {
            total_count: 5,
            returned_count: 5,
            truncated: false,
        })
    );
}

#[test]
fn ui_reference_projection_keeps_typed_document_windows_without_phantom_segments() {
    let document_id = Uuid::from_u128(500);
    let revision_id = Uuid::from_u128(501);
    let mut evidence =
        evidence_bundle_with_references(Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
    evidence.document_window_references =
        vec![document_window_reference(1, document_id, revision_id, 2, 5, "234")];

    let projected = project_ui_evidence_bundle(evidence);

    assert!(projected.prepared_segment_references.is_empty());
    assert_eq!(projected.document_window_references.len(), 1);
    let window = &projected.document_window_references[0];
    assert_eq!(window.document_id, document_id);
    assert_eq!(window.revision_id, revision_id);
    assert_eq!(window.slice_start_offset, 2);
    assert_eq!(window.slice_end_offset, 5);
    assert_eq!(window.excerpt, "234");
    assert_eq!(
        projected.reference_summary,
        Some(ironrag_contracts::assistant::AssistantReferenceSummary {
            total_count: 1,
            returned_count: 1,
            truncated: false,
        })
    );
}

#[test]
fn ui_reference_projection_breaks_rank_ties_by_kind_then_original_order() {
    let evidence = evidence_bundle_with_references(
        vec![chunk_reference(1, 12), chunk_reference(1, 11), chunk_reference(1, 10)],
        vec![
            prepared_segment_reference(1, 22),
            prepared_segment_reference(1, 21),
            prepared_segment_reference(1, 20),
        ],
        vec![
            technical_fact_reference(1, 32),
            technical_fact_reference(1, 31),
            technical_fact_reference(1, 30),
        ],
        vec![entity_reference(1, 42), entity_reference(1, 41), entity_reference(1, 40)],
        vec![relation_reference(1, 50)],
    );

    let projected = project_ui_evidence_bundle(evidence);

    assert_eq!(
        projected.chunk_references.iter().map(|reference| reference.chunk_id).collect::<Vec<_>>(),
        vec![Uuid::from_u128(12), Uuid::from_u128(11), Uuid::from_u128(10)]
    );
    assert_eq!(projected.entity_references.len(), 3);
    assert!(projected.relation_references.is_empty());
}

#[test]
fn ui_reference_projection_keeps_cross_document_sources_before_same_revision_metadata() {
    let document_a = Uuid::from_u128(200);
    let document_b = Uuid::from_u128(201);
    let revision_id = Uuid::from_u128(202);
    let mut chunk = chunk_reference(1, 203);
    chunk.document_id = Some(document_a);
    chunk.document_title = Some("Card source".to_string());
    chunk.section_path = vec!["Ops".to_string()];
    chunk.excerpt = Some("Opening of the card source".to_string());
    let mut segment = prepared_segment_reference(6, 204);
    segment.revision_id = revision_id;
    segment.document_id = Some(document_b);
    segment.document_title = Some("Claim source".to_string());
    let facts = (0..7)
        .map(|index| technical_fact_reference_with_revision(1, 210 + index, revision_id.as_u128()))
        .collect();
    let evidence =
        evidence_bundle_with_references(vec![chunk], vec![segment], facts, Vec::new(), Vec::new());

    let projected = project_ui_evidence_bundle(evidence);

    assert_eq!(projected.chunk_references.len(), 1);
    assert_eq!(projected.prepared_segment_references.len(), 1);
    assert_eq!(projected.technical_fact_references.len(), 2);
    assert_eq!(projected.chunk_references[0].document_id, Some(document_a));
    assert_eq!(projected.prepared_segment_references[0].document_id, Some(document_b));
    assert_eq!(
        projected.reference_summary,
        Some(ironrag_contracts::assistant::AssistantReferenceSummary {
            total_count: 9,
            returned_count: 4,
            truncated: true,
        })
    );
}

#[test]
fn ui_reference_projection_keeps_unranked_missing_caveat_source() {
    use ironrag_contracts::assistant::semantic_verification::{
        SemanticMissingCaveat, SemanticSourceLocator, SemanticVerificationOutcome,
    };
    let id = Uuid::from_u128(9000);
    let document = Uuid::from_u128(9001);
    let mut references = (0..15).map(|i| chunk_reference(i as i32, 9100 + i)).collect::<Vec<_>>();
    let mut cited = chunk_reference(99, 9000);
    cited.rank = None;
    cited.document_id = Some(document);
    references.push(cited);
    let mut report = semantic_report_with_claim(
        SemanticSourceLocator::Chunk { chunk_id: id },
        document,
        Uuid::from_u128(9002),
    );
    let SemanticVerificationOutcome::Completed { assessment } = &mut report.outcome else {
        unreachable!()
    };
    let links = assessment.units.remove(0).evidence;
    assessment
        .missing_caveats
        .push(SemanticMissingCaveat { description: "qualification".into(), evidence: links });
    let mut evidence =
        evidence_bundle_with_references(references, Vec::new(), Vec::new(), Vec::new(), Vec::new());
    evidence.semantic_verification = Some(report);
    let projected = project_ui_evidence_bundle(evidence);
    let cited = projected
        .chunk_references
        .iter()
        .find(|reference| reference.chunk_id == id)
        .expect("caveat source");
    assert_eq!(cited.rank, None);
    assert_eq!(projected.chunk_references.len(), UI_VISIBLE_REFERENCE_LIMIT);
}

#[test]
fn ui_reference_projection_prefers_semantic_claim_source_over_higher_ranked_metadata() {
    use ironrag_contracts::assistant::semantic_verification::SemanticSourceLocator;

    let linked_chunk = Uuid::from_u128(220);
    let other_chunk = Uuid::from_u128(221);
    let linked_document = Uuid::from_u128(222);
    let mut linked = chunk_reference(9, 220);
    linked.document_id = Some(linked_document);
    let mut other = chunk_reference(1, 221);
    other.document_id = Some(Uuid::from_u128(223));
    let report = semantic_report_with_claim(
        SemanticSourceLocator::Chunk { chunk_id: linked_chunk },
        linked_document,
        Uuid::from_u128(224),
    );
    let mut evidence = evidence_bundle_with_references(
        vec![other, linked],
        Vec::new(),
        vec![technical_fact_reference(1, 225)],
        Vec::new(),
        Vec::new(),
    );
    evidence.semantic_verification = Some(report.clone());

    let projected = project_ui_evidence_bundle(evidence);

    assert_eq!(
        projected.chunk_references.iter().map(|reference| reference.chunk_id).collect::<Vec<_>>(),
        vec![linked_chunk, other_chunk]
    );
    assert_eq!(projected.semantic_verification.as_ref(), Some(&report));
}

#[test]
fn ui_reference_projection_retains_unavailable_semantics_without_inventing_sources() {
    let mut chunk = chunk_reference(1, 230);
    chunk.document_id = Some(Uuid::from_u128(231));
    let facts =
        (0..7).map(|index| technical_fact_reference_with_revision(1, 232 + index, 300)).collect();
    let report = semantic_report_not_run();
    let mut evidence =
        evidence_bundle_with_references(vec![chunk], Vec::new(), facts, Vec::new(), Vec::new());
    evidence.semantic_verification = Some(report.clone());

    let projected = project_ui_evidence_bundle(evidence);

    assert_eq!(projected.chunk_references.len(), 1);
    assert_eq!(projected.technical_fact_references.len(), 2);
    assert_eq!(projected.semantic_verification.as_ref(), Some(&report));
    assert_eq!(
        projected.reference_summary,
        Some(ironrag_contracts::assistant::AssistantReferenceSummary {
            total_count: 8,
            returned_count: 3,
            truncated: true,
        })
    );
}

#[test]
fn ui_reference_projection_does_not_fabricate_a_reference_for_document_slice_claims() {
    use ironrag_contracts::assistant::semantic_verification::SemanticSourceLocator;

    let report = semantic_report_with_claim(
        SemanticSourceLocator::DocumentSlice { start: 0, end: 10 },
        Uuid::from_u128(240),
        Uuid::from_u128(241),
    );
    let mut evidence = evidence_bundle_with_references(
        vec![chunk_reference(1, 242)],
        Vec::new(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
    evidence.semantic_verification = Some(report.clone());

    let projected = project_ui_evidence_bundle(evidence);

    assert_eq!(projected.chunk_references.len(), 1);
    assert_eq!(
        projected.reference_summary,
        Some(ironrag_contracts::assistant::AssistantReferenceSummary {
            total_count: 1,
            returned_count: 1,
            truncated: false,
        })
    );
    assert_eq!(projected.semantic_verification.as_ref(), Some(&report));
}

#[test]
fn ui_reference_projection_retains_a_claim_linked_document_window_under_the_limit() {
    use ironrag_contracts::assistant::semantic_verification::SemanticSourceLocator;

    let document_id = Uuid::from_u128(243);
    let revision_id = Uuid::from_u128(244);
    let report = semantic_report_with_claim(
        SemanticSourceLocator::DocumentSlice { start: 4, end: 28 },
        document_id,
        revision_id,
    );
    let excerpt = &report.sources[0].text;
    let mut window = document_window_reference(
        100,
        document_id,
        revision_id,
        2,
        2 + excerpt.chars().count(),
        excerpt,
    );
    window.semantic_source_id = Some(report.sources[0].source_id.clone());
    let mut evidence = evidence_bundle_with_references(
        (0..UI_VISIBLE_REFERENCE_LIMIT)
            .map(|index| chunk_reference(1, 1000 + index as u128))
            .collect(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
    evidence.document_window_references = vec![window.clone()];
    evidence.semantic_verification = Some(report);

    let projected = project_ui_evidence_bundle(evidence);

    assert_eq!(projected.document_window_references, vec![window]);
    assert_eq!(projected.chunk_references.len(), UI_VISIBLE_REFERENCE_LIMIT - 1);
}

#[test]
fn ui_reference_projection_selects_a_lower_ranked_document_diverse_chunk() {
    let document_a = Uuid::from_u128(250);
    let document_b = Uuid::from_u128(251);
    let mut chunks = (0..20)
        .map(|index| {
            let mut reference = chunk_reference(index + 1, 300 + index as u128);
            reference.document_id = Some(document_a);
            reference
        })
        .collect::<Vec<_>>();
    let mut lower = chunk_reference(40, 400);
    lower.document_id = Some(document_b);
    chunks.push(lower);
    let evidence =
        evidence_bundle_with_references(chunks, Vec::new(), Vec::new(), Vec::new(), Vec::new());

    let projected = project_ui_evidence_bundle(evidence);

    assert_eq!(projected.chunk_references.len(), UI_VISIBLE_REFERENCE_LIMIT);
    assert!(
        projected
            .chunk_references
            .iter()
            .any(|reference| reference.chunk_id == Uuid::from_u128(400))
    );
    assert_eq!(
        projected.reference_summary,
        Some(ironrag_contracts::assistant::AssistantReferenceSummary {
            total_count: 21,
            returned_count: UI_VISIBLE_REFERENCE_LIMIT,
            truncated: true,
        })
    );
}

#[test]
fn mapped_chunk_reference_carries_the_authoritative_revision() {
    let revision_id = Uuid::from_u128(410);
    let mapped = map_chunk_reference(QueryChunkReference {
        execution_id: Uuid::from_u128(1),
        chunk_id: Uuid::from_u128(411),
        revision_id: Some(revision_id),
        rank: Some(3),
        score: Some(0.5),
        document_id: Some(Uuid::from_u128(412)),
        document_title: Some("Source document".to_string()),
        section_path: vec!["Ops".to_string()],
        excerpt: Some("Opening text".to_string()),
        source_access: Some(crate::domains::content::ContentSourceAccess {
            kind: crate::domains::content::ContentSourceAccessKind::StoredDocument,
            href: "urn:stored:runbook".to_string(),
        }),
    });

    assert_eq!(mapped.revision_id, Some(revision_id));
    assert_eq!(mapped.document_id, Some(Uuid::from_u128(412)));
    assert_eq!(mapped.rank, Some(3));
    assert_eq!(mapped.score, Some(0.5));
    assert_eq!(
        mapped.source_access,
        Some(ironrag_contracts::assistant::AssistantContentSourceAccess {
            kind: "stored_document".to_string(),
            href: "urn:stored:runbook".to_string(),
        })
    );
}

#[test]
fn ui_projection_keeps_unranked_citation_null_and_sorts_it_last() {
    let mut unranked = chunk_reference(1, 500);
    unranked.rank = None;
    unranked.score = None;
    let mut chunks = vec![unranked.clone()];
    chunks.extend(
        (0..UI_VISIBLE_REFERENCE_LIMIT).map(|index| chunk_reference(1, 600 + index as u128)),
    );
    let evidence =
        evidence_bundle_with_references(chunks, Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let projected = project_ui_evidence_bundle(evidence);
    assert_eq!(projected.chunk_references.len(), UI_VISIBLE_REFERENCE_LIMIT);
    assert!(
        projected.chunk_references.iter().all(|reference| reference.chunk_id != unranked.chunk_id),
        "an unranked citation sorted ahead of ranked references"
    );

    let evidence = evidence_bundle_with_references(
        vec![unranked],
        Vec::new(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
    let wire = serde_json::to_value(project_ui_evidence_bundle(evidence))
        .expect("serialize projected evidence");
    assert_eq!(wire["chunkReferences"][0]["rank"], serde_json::json!(null));
    assert_eq!(wire["chunkReferences"][0]["score"], serde_json::json!(null));
    assert_eq!(wire["chunkReferences"][0]["sourceAccess"], serde_json::json!(null));
}

#[test]
fn ui_completion_and_hydration_serialize_bounded_reference_summaries() {
    let evidence = evidence_bundle_with_references(
        (0..13).map(|index| chunk_reference(index + 1, 100 + index as u128)).collect(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
    let projected_evidence = project_ui_evidence_bundle(evidence.clone());
    let projected_detail = project_ui_execution_detail(execution_detail_from_evidence(evidence));

    let json_completion = serde_json::to_value(&projected_detail).expect("serialize completion");
    assert_eq!(json_completion["referenceSummary"]["totalCount"], 13);
    assert_eq!(json_completion["referenceSummary"]["returnedCount"], 12);
    assert_eq!(json_completion["chunkReferences"].as_array().map(Vec::len), Some(12));

    let stream_completion = serde_json::to_value(AssistantTurnStreamEvent::Completed {
        detail: Box::new(projected_detail),
    })
    .expect("serialize terminal stream event");
    assert_eq!(stream_completion["type"], "completed");
    assert_eq!(stream_completion["detail"]["referenceSummary"]["totalCount"], 13);
    assert_eq!(stream_completion["detail"]["chunkReferences"].as_array().map(Vec::len), Some(12));

    let hydrated = serde_json::to_value(projected_evidence).expect("serialize hydration");
    assert_eq!(hydrated["referenceSummary"]["totalCount"], 13);
    assert_eq!(hydrated["referenceSummary"]["returnedCount"], 12);
}

#[test]
fn semantic_report_survives_live_stream_history_and_reference_projection() {
    use crate::services::query::execution::semantic_verification::{
        AuthorizedSemanticSource, prepare,
    };
    use ironrag_contracts::assistant::semantic_verification::{
        SemanticFailureCode, SemanticSourceLocator,
    };
    let prepared = prepare(
        "Question",
        "Raw candidate",
        vec![AuthorizedSemanticSource {
            document_id: Uuid::from_u128(10),
            document_revision_id: Uuid::from_u128(11),
            locator: SemanticSourceLocator::Chunk { chunk_id: Uuid::from_u128(12) },
            text: "Authorized selected source".into(),
            complete_document: None,
        }],
    )
    .expect("valid preparation");
    let mut report =
        prepared.failed(SemanticFailureCode::ProviderRefusal, 17, Some(Uuid::from_u128(13)));
    report.visible_answer_sha256 = Some("b".repeat(64));
    let mut detail = query_execution_detail_with_chunks(13);
    detail.semantic_verification = Some(report.clone());
    let public = map_execution_detail(detail.clone());
    assert_eq!(public.semantic_verification.as_ref(), Some(&report));
    let live = project_ui_execution_detail(public);
    let history = map_execution_detail_to_evidence(detail);
    assert_eq!(live.semantic_verification, history.semantic_verification);
    assert_eq!(live.semantic_verification.as_ref(), Some(&report));
    assert!(live.reference_summary.as_ref().is_some_and(|summary| summary.truncated));
    assert!(history.reference_summary.as_ref().is_some_and(|summary| summary.truncated));
    let stream =
        serde_json::to_value(AssistantTurnStreamEvent::Completed { detail: Box::new(live) })
            .expect("stream projection");
    assert_eq!(stream["detail"]["semanticVerification"], serde_json::json!(report));
    assert_eq!(
        serde_json::to_value(history).expect("history projection")["semanticVerification"],
        stream["detail"]["semanticVerification"]
    );
}

#[test]
fn historical_execution_does_not_invent_a_semantic_assessment() {
    let public = map_execution_detail(query_execution_detail_with_chunks(1));
    assert!(public.semantic_verification.is_none());
    let mut encoded = serde_json::to_value(&public).expect("serialize historical detail");
    assert!(encoded.get("semanticVerification").is_none());
    let decoded: ironrag_contracts::assistant::AssistantExecutionDetail =
        serde_json::from_value(encoded.clone()).expect("historical detail remains readable");
    assert!(decoded.semantic_verification.is_none());
    encoded["semanticVerification"] = serde_json::json!({"outcome":{"status":"verified"}});
    assert!(
        serde_json::from_value::<ironrag_contracts::assistant::AssistantExecutionDetail>(encoded)
            .is_err()
    );
}

#[test]
fn unprojected_debug_detail_remains_unbounded_and_omits_ui_summary() {
    let evidence = evidence_bundle_with_references(
        (0..13).map(|index| chunk_reference(index + 1, 200 + index as u128)).collect(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
    let debug_detail = execution_detail_from_evidence(evidence);

    let serialized = serde_json::to_value(debug_detail).expect("serialize debug detail");

    assert_eq!(serialized["chunkReferences"].as_array().map(Vec::len), Some(13));
    assert!(serialized.get("referenceSummary").is_none());
}

#[test]
fn session_hydration_projects_references_while_debug_mapping_stays_complete() {
    let durable_detail = query_execution_detail_with_chunks(13);

    let debug_detail = map_execution_detail(durable_detail.clone());
    let hydrated_evidence = map_execution_detail_to_evidence(durable_detail);

    assert_eq!(debug_detail.chunk_references.len(), 13);
    assert!(debug_detail.reference_summary.is_none());
    assert_eq!(hydrated_evidence.chunk_references.len(), 12);
    assert_eq!(
        hydrated_evidence.reference_summary,
        Some(ironrag_contracts::assistant::AssistantReferenceSummary {
            total_count: 13,
            returned_count: 12,
            truncated: true,
        })
    );
}

#[test]
fn session_hydration_preserves_typed_clarification_and_candidates() {
    let mut durable_detail = query_execution_detail_with_chunks(0);
    let candidate = QueryAnswerCandidate {
        label: "Neutral variant".to_string(),
        kind: "document".to_string(),
        confidence: Some(0.75),
        provenance: crate::domains::query::QueryAnswerCandidateProvenance::default(),
    };
    durable_detail.answer_disposition =
        crate::domains::query::QueryAnswerDisposition::Clarification;
    durable_detail.clarification = QueryClarification {
        required: true,
        question: Some("Which neutral variant?".to_string()),
        answer_candidates: vec![candidate],
    };

    let hydrated = map_execution_detail_to_evidence(durable_detail);

    assert_eq!(
        hydrated.answer_disposition,
        ironrag_contracts::assistant::AssistantAnswerDisposition::Clarification,
    );
    assert!(hydrated.clarification.required);
    assert_eq!(hydrated.clarification.question.as_deref(), Some("Which neutral variant?"));
    assert_eq!(hydrated.clarification.answer_candidates.len(), 1);
    assert_eq!(hydrated.clarification.answer_candidates[0].label, "Neutral variant");
}

#[test]
fn panic_payload_message_accepts_dyn_any_payload() {
    let payload: Box<dyn std::any::Any + Send> = Box::new("boom");

    assert_eq!(panic_payload_message(payload.as_ref()), "boom");
}

#[test]
fn a_failed_turn_event_carries_the_same_code_every_other_error_surface_uses() {
    // The screen has to say what happened in the reader's language. Prose alone
    // left it with nothing to key a translation off, so it apologised and said
    // "try again" — which is wrong advice for a library that is still indexing,
    // for a missing binding, and for every other reason a turn fails.
    let error = ApiError::knowledge_not_ready("library content is still being indexed");
    let event = AssistantTurnStreamEvent::Failed { code: error.kind(), message: error.to_string() };
    let encoded = serde_json::to_value(&event).expect("event serializes");

    assert_eq!(encoded["type"], "failed");
    assert_eq!(encoded["code"], "knowledge_not_ready");
    assert!(
        encoded["message"].as_str().is_some_and(|message| message.contains("still being indexed")),
        "the server's own words stay available as the fallback"
    );
}

#[tokio::test(start_paused = true)]
async fn progress_reporter_guard_aborts_loop_on_drop() {
    // `ASSISTANT_TURN_ACTIVITY_INTERVAL` is 5s; advance well past four
    // intervals. The 16-slot channel stays above the terminal-event reserve, so
    // a still-running loop would send and be observed. The test therefore fails
    // if the `AbortOnDrop` guard is replaced by a bare detached `JoinHandle`.
    let (tx, mut rx) = tokio::sync::mpsc::channel(16);
    let guard = super::turn_stream::spawn_progress_reporter(tx, tokio::time::Instant::now());

    // Let the loop register its first `sleep` interval before the drop, so the
    // clock advance below has a live timer to fire if the guard detaches
    // instead of aborting.
    tokio::task::yield_now().await;
    drop(guard);

    tokio::time::advance(std::time::Duration::from_secs(20)).await;
    tokio::task::yield_now().await;

    assert!(
        rx.try_recv().is_err(),
        "dropping the AbortOnDrop guard must abort the progress loop before it reports",
    );
}

#[test]
fn project_ui_evidence_bundle_deduplicates_identical_uncited_segments() {
    let rev_id = Uuid::from_u128(42);
    let doc_id = Uuid::from_u128(43);
    let segments = (100..107_u128)
        .map(|segment_id| {
            let mut seg = prepared_segment_reference(2, segment_id);
            seg.revision_id = rev_id;
            seg.document_id = Some(doc_id);
            seg.document_title = Some("attachment.jpg".into());
            seg
        })
        .collect();
    let evidence = evidence_bundle_with_references(
        vec![chunk_reference(1, 10)],
        segments,
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
    let projected = project_ui_evidence_bundle(evidence);
    assert_eq!(projected.prepared_segment_references.len(), 1);
    assert_eq!(projected.reference_summary.as_ref().map(|s| s.total_count), Some(2));
}
