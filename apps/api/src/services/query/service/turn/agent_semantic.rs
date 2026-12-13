use super::*;
use crate::services::query::execution::semantic_verification::{
    SemanticCandidateContext, append_required_verbatim_warning, bind_visible_answer,
    bounded_selection_warning, has_formal_blocker, is_bounded_abstention,
    verify_selected_candidate,
};
use crate::services::query::execution::{
    AnswerVerificationStage, FinalizedAnswerVisibility, append_evidence_reproduction_warning,
};

fn finalize_agent_visibility<'a>(
    stage: &'a mut AnswerVerificationStage,
    abstention: bool,
    manifest: &AgentEvidenceManifest,
) -> FinalizedAnswerVisibility<'a> {
    if !abstention {
        append_evidence_reproduction_warning(
            &stage.generation.answer,
            manifest.source_texts(&stage.generation.assistant_grounding),
            &mut stage.verification,
        );
    }
    finalize_answer_visibility(
        VerificationLevel::Moderate,
        stage.verification.state,
        &stage.verification.warnings,
        stage.generation.query_ir.language,
        &stage.generation.answer,
        if abstention {
            AnswerVisibilityKind::DeterministicStatement
        } else {
            AnswerVisibilityKind::FactualCandidate
        },
    )
}

pub(super) async fn finalize_selected_agent_answer(
    state: &AppState,
    auth: &AuthContext,
    execution: &query_repository::QueryExecutionRow,
    result: &mut AgentTurnResult,
) -> anyhow::Result<()> {
    let mut stage = super::agent_grounding::prepare_agent_verification_stage_with_manifest(
        AgentAnswerVerificationRequest {
            state,
            execution,
            context_bundle_id: execution.context_bundle_id,
            answer_text: &result.answer,
            assistant_grounding: &result.assistant_grounding,
        },
        &result.evidence_manifest,
        false,
    )
    .await?;
    verify_selected_candidate(
        SemanticCandidateContext {
            state,
            execution: QueryProviderExecutionContext {
                workspace_id: execution.workspace_id,
                library_id: execution.library_id,
                query_execution_id: execution.id,
                runtime_execution_id: execution.runtime_execution_id,
            },
            question: &execution.query_text,
            reuse: None,
            // The provider-free Describe placeholder does not prove that the
            // agent answered a low-risk question.
            verification_level: VerificationLevel::Moderate,
            count_authority: Some(auth),
        },
        &mut stage,
        &mut result.provider_calls,
        &mut result.debug_iterations,
    )
    .await?;
    if let Some(warning) = result.evidence_selection_bounded.map(bounded_selection_warning)
        && !stage.verification.warnings.iter().any(|existing| existing.code == warning.code)
    {
        stage.verification.warnings.push(warning);
    }
    append_required_verbatim_warning(&mut stage.verification, &stage.generation.answer);
    let abstention = !has_formal_blocker(&stage.verification)
        && stage.verification.semantic_verification.as_ref().is_some_and(is_bounded_abstention);
    let finalized = finalize_agent_visibility(&mut stage, abstention, &result.evidence_manifest);
    let disposition = finalized.disposition;
    let visible = finalized.visible_answer.into_owned();
    if let Some(report) = &mut stage.verification.semantic_verification {
        bind_visible_answer(report, &visible);
    }
    persist_query_verification(QueryVerificationPersistence {
        state,
        execution_id: execution.id,
        verification: &stage.verification,
        answer_disposition: disposition,
        clarification: &QueryClarification::default(),
        authoritative_evidence: &stage.generation.authoritative_evidence,
        primary_answer_chunks: &stage.generation.primary_answer_chunks,
        assistant_grounding: &stage.generation.assistant_grounding,
        answer_kind: None,
    })
    .await?;
    result.assistant_grounding = stage.generation.assistant_grounding;
    result.answer = visible;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domains::query_ir::QueryLanguage;
    use crate::services::query::assistant_grounding::AdmittedAgentSource;
    use crate::services::query::execution::{
        AnswerGenerationStage, AuthoritativeAnswerEvidence, RuntimeAnswerVerification,
    };

    #[test]
    fn agent_visibility_does_not_replace_synthesis_with_source_text() {
        let feed = (0..12)
            .map(|n| {
                format!("Activity {n}: a participant recorded an ordinary update for the group.")
            })
            .collect::<Vec<_>>()
            .join("\n");
        let manifest = AgentEvidenceManifest {
            sources: vec![AdmittedAgentSource {
                chunk_id: Uuid::from_u128(1),
                document_id: Uuid::from_u128(2),
                document_revision_id: Uuid::from_u128(3),
                text: feed.clone(),
            }],
            selection_bounded: false,
        };
        let synthesis = "The group recorded several updates, including `Activity 5`.";
        let mut query_ir = crate::services::query::compiler::provider_free_fallback_query_ir(
            "Summarize the activity",
        );
        query_ir.language = QueryLanguage::Ru;
        let mut stage = AnswerVerificationStage {
            generation: AnswerGenerationStage {
                intent_profile: Default::default(),
                primary_answer_chunks: super::super::agent_grounding::admitted_manifest_chunks(
                    &manifest,
                ),
                authoritative_evidence: AuthoritativeAnswerEvidence {
                    bundle: None,
                    chunk_rows: Vec::new(),
                    structured_blocks: Vec::new(),
                    technical_facts: Vec::new(),
                },
                assistant_grounding: AssistantGroundingEvidence::default(),
                answer: synthesis.to_owned(),
                usage_json: serde_json::Value::Null,
                prompt_context: String::new(),
                query_ir,
            },
            verification: RuntimeAnswerVerification {
                semantic_verification: None,
                state: QueryVerificationState::Verified,
                warnings: Vec::new(),
                unsupported_literals: Vec::new(),
            },
        };
        let synthesized = finalize_agent_visibility(&mut stage, false, &manifest);
        assert_eq!(synthesized.disposition, QueryAnswerDisposition::FactualReady);
        assert_eq!(synthesized.visible_answer, synthesis);

        stage.generation.answer = feed.clone();
        stage.verification.state = QueryVerificationState::InsufficientEvidence;
        let reproduced = finalize_agent_visibility(&mut stage, false, &manifest);
        assert_eq!(reproduced.disposition, QueryAnswerDisposition::SafeFallback);
        assert_eq!(
            reproduced.visible_answer,
            crate::services::query::i18n::deterministic_query_messages(QueryLanguage::Ru)
                .evidence_reproduction_refusal,
        );
        assert_eq!(stage.generation.primary_answer_chunks[0].source_text, feed);
    }
}
