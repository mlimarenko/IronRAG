use super::*;

pub(super) fn verification_state_storage_label(state: QueryVerificationState) -> &'static str {
    match state {
        QueryVerificationState::NotRun => "not_run",
        QueryVerificationState::Verified => "verified",
        QueryVerificationState::PartiallySupported => "partially_supported",
        QueryVerificationState::Conflicting => "conflicting",
        QueryVerificationState::InsufficientEvidence => "insufficient_evidence",
        QueryVerificationState::Failed => "failed",
    }
}

pub(super) fn no_verifiable_tool_evidence_warnings() -> serde_json::Value {
    serde_json::to_value([QueryVerificationWarning {
        code: "no_verifiable_tool_evidence".to_string(),
        message: "The UI agent used MCP tools, but none returned evidence that can verify the final answer.".to_string(),
        related_segment_id: None,
        related_fact_id: None,
    }])
    .unwrap_or_else(|_| serde_json::json!([]))
}

pub(super) fn no_agent_tool_evidence_warnings() -> serde_json::Value {
    serde_json::to_value([QueryVerificationWarning {
        code: "no_agent_tool_evidence".to_string(),
        message:
            "The UI agent produced a final answer before collecting verifier-grade MCP evidence."
                .to_string(),
        related_segment_id: None,
        related_fact_id: None,
    }])
    .unwrap_or_else(|_| serde_json::json!([]))
}

pub(super) fn context_reference_set_has_grounding(
    reference_set: &KnowledgeContextBundleReferenceSetRow,
) -> bool {
    !reference_set.chunk_references.is_empty()
        || !reference_set.entity_references.is_empty()
        || !reference_set.relation_references.is_empty()
        || !reference_set.evidence_references.is_empty()
        || !reference_set.bundle.selected_fact_ids.is_empty()
}

pub(super) fn agent_has_verifiable_tool_evidence(
    child_query_execution_ids: &[Uuid],
    manifest: &AgentEvidenceManifest,
    assistant_grounding: &AssistantGroundingEvidence,
) -> bool {
    !child_query_execution_ids.is_empty()
        || !assistant_grounding.word_counts.is_empty()
        || manifest.source_texts(assistant_grounding).next().is_some()
}

pub(super) fn ui_agent_iteration_cap() -> usize {
    usize::from(QueryAnswerTask::spec().max_turns)
        .saturating_add(2)
        .max(ASSISTANT_AGENT_LOOP_MIN_ITERATIONS)
}
