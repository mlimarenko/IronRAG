use super::*;
use crate::infra::repositories::query_result_cache_repository;
use crate::services::query::agent_loop::semantic_clarifications_for_verification;
use crate::services::query::execution::semantic_verification::{
    ClarificationBasis, ClarificationDecision, ClarificationResolution, SelectionConfirmation,
    SemanticCandidateContext, SemanticClarification, append_required_verbatim_warning,
    bind_visible_answer, bounded_selection_warning, completed_semantic_contradiction_only,
    completed_semantic_insufficient_evidence_only, has_formal_blocker, is_bounded_abstention,
    verify_selected_candidate_with_clarifications,
};
use crate::services::query::execution::{
    AnswerVerificationStage, ClarificationPromptKind, FinalizedAnswerVisibility,
    deterministic_clarification_question, finalize_selected_visibility,
    finalize_typed_clarification_verification, render_typed_clarification_answer,
};
use ironrag_contracts::assistant::semantic_verification::SemanticVerificationOutcome;

fn terminal_clarification(language: crate::domains::query_ir::QueryLanguage) -> QueryClarification {
    QueryClarification {
        required: true,
        question: Some(
            deterministic_clarification_question(
                language,
                ClarificationPromptKind::SourceOrCriterion,
            )
            .to_owned(),
        ),
        answer_candidates: Vec::new(),
    }
}

fn clarification_only_candidate(
    result: &AgentTurnResult,
    verification: &crate::services::query::execution::RuntimeAnswerVerification,
) -> bool {
    use crate::services::query::llm_context_debug::AgentStopReason;
    if result.child_clarifications.is_empty() {
        return false;
    }
    result.agent_loop.as_ref().is_some_and(|metadata| {
        matches!(
            metadata.stopped_reason,
            AgentStopReason::FinalAnswer | AgentStopReason::NoProgress
        ) && metadata.degraded_completion_count == 0
    }) && result.child_query_execution_ids.is_empty()
        && result.evidence_manifest.sources.is_empty()
        && !result.evidence_manifest.selection_bounded
        && result.assistant_grounding.source_texts().next().is_none()
        && result.assistant_grounding.word_counts.is_empty()
        && result.child_clarifications.iter().all(|child| child.clarification.required)
        && verification.semantic_verification.is_none()
        && verification.state == QueryVerificationState::InsufficientEvidence
        && verification.unsupported_literals.is_empty()
        && verification.warnings.len() == 1
}

async fn current_child_clarification(
    state: &AppState,
    execution: &query_repository::QueryExecutionRow,
    child: &crate::services::query::agent_loop::AgentChildClarification,
) -> anyhow::Result<bool> {
    let id = child.child_query_execution_id;
    if id == execution.id {
        return Ok(false);
    }
    let Some(scope) =
        query_repository::get_execution_scope_by_id(&state.persistence.postgres, id).await?
    else {
        return Ok(false);
    };
    if scope.workspace_id != execution.workspace_id || scope.library_id != execution.library_id {
        return Ok(false);
    }
    if !query_result_cache_repository::execution_sources_are_current(
        &state.persistence.postgres,
        id,
        scope.workspace_id,
        scope.library_id,
    )
    .await?
    {
        return Ok(false);
    }
    let Some(bundle) = state.context_store.get_bundle_by_query_execution(id).await? else {
        return Ok(false);
    };
    let (disposition, clarification) = persisted_query_answer_outcome(&bundle.candidate_summary)?;
    Ok(disposition == QueryAnswerDisposition::Clarification && clarification == child.clarification)
}

async fn ensure_current_child_clarifications(
    state: &AppState,
    execution: &query_repository::QueryExecutionRow,
    result: &AgentTurnResult,
) -> anyhow::Result<()> {
    for child in &result.child_clarifications {
        anyhow::ensure!(
            current_child_clarification(state, execution, child).await?,
            "child clarification is no longer current"
        );
    }
    Ok(())
}

async fn persist_terminal_clarification(
    state: &AppState,
    execution: &query_repository::QueryExecutionRow,
    result: &mut AgentTurnResult,
    query_ir: &QueryIR,
) -> anyhow::Result<()> {
    let language = query_ir.language;
    let clarification = terminal_clarification(language);
    let answer = render_typed_clarification_answer(language, &clarification);
    finalize_typed_clarification_verification(
        state,
        execution.id,
        &execution.query_text,
        &answer,
        query_ir,
        &clarification,
    )
    .await?;
    result.answer = answer;
    result.assistant_grounding = AssistantGroundingEvidence::default();
    Ok(())
}

fn ensure_selection_confirmation(confirmation: &SelectionConfirmation) -> anyhow::Result<()> {
    anyhow::ensure!(confirmation.confirmed, "unconfirmed clarification selection");
    anyhow::ensure!(
        !confirmation.criterion_context.trim().is_empty(),
        "empty clarification criterion context"
    );
    anyhow::ensure!(!confirmation.unit_id.is_empty(), "empty clarification selection unit");
    anyhow::ensure!(
        !confirmation.unit_quote.trim().is_empty(),
        "empty clarification selection quote"
    );
    Ok(())
}

fn unresolved_clarification(
    clarifications: &[SemanticClarification],
    resolutions: &[ClarificationResolution],
    completed: bool,
) -> anyhow::Result<bool> {
    if clarifications.is_empty() && resolutions.is_empty() {
        return Ok(false);
    }
    anyhow::ensure!(
        completed && clarifications.len() == resolutions.len(),
        "clarification verification incomplete"
    );
    let mut unresolved = false;
    for clarification in clarifications {
        let mut matches = resolutions.iter().filter(|resolution| {
            resolution.clarification_id == clarification.clarification_id
                && resolution.child_query_execution_id == clarification.child_query_execution_id
        });
        let resolution =
            matches.next().ok_or_else(|| anyhow::anyhow!("clarification resolution missing"))?;
        anyhow::ensure!(matches.next().is_none(), "duplicate clarification resolution");
        match &resolution.decision {
            ClarificationDecision::Unresolved => unresolved = true,
            ClarificationDecision::Resolved { candidate_index, basis } => {
                anyhow::ensure!(
                    *candidate_index < clarification.candidates.len(),
                    "invalid clarification candidate"
                );
                match basis {
                    ClarificationBasis::UserCriterion { confirmation } => {
                        ensure_selection_confirmation(confirmation)?
                    }
                    ClarificationBasis::SourceApplicability { evidence, confirmation } => {
                        anyhow::ensure!(!evidence.is_empty(), "empty clarification evidence");
                        ensure_selection_confirmation(confirmation)?;
                    }
                }
            }
        }
    }
    Ok(unresolved)
}

fn unresolved_clarification_is_terminal(
    unresolved: bool,
    verification: &crate::services::query::execution::RuntimeAnswerVerification,
) -> bool {
    unresolved
        && (!has_formal_blocker(verification)
            || completed_semantic_insufficient_evidence_only(verification)
            || completed_semantic_contradiction_only(verification))
}

fn finalize_agent_visibility<'a>(
    stage: &'a mut AnswerVerificationStage,
    question: &str,
    manifest: &AgentEvidenceManifest,
) -> FinalizedAnswerVisibility<'a> {
    finalize_selected_visibility(
        question,
        VerificationLevel::Moderate,
        &stage.generation,
        &mut stage.verification,
        manifest.source_texts(&stage.generation.assistant_grounding),
    )
}

pub(super) async fn finalize_selected_agent_answer(
    state: &AppState,
    auth: &AuthContext,
    execution: &query_repository::QueryExecutionRow,
    conversation_history: &[crate::integrations::llm::ChatMessage],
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
    if clarification_only_candidate(result, &stage.verification) {
        ensure_current_child_clarifications(state, execution, result).await?;
        return persist_terminal_clarification(
            state,
            execution,
            result,
            &stage.generation.query_ir,
        )
        .await;
    }
    let clarifications = semantic_clarifications_for_verification(&result.child_clarifications);
    let candidate = || SemanticCandidateContext {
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
    };
    let resolutions = verify_selected_candidate_with_clarifications(
        candidate(),
        &mut stage,
        &mut result.provider_calls,
        &mut result.debug_iterations,
        &clarifications,
    )
    .await?;
    ensure_current_child_clarifications(state, execution, result).await?;
    let completed = stage.verification.semantic_verification.as_ref().is_some_and(|report| {
        matches!(&report.outcome, SemanticVerificationOutcome::Completed { .. })
    });
    let unresolved = unresolved_clarification(&clarifications, &resolutions, completed)?;
    // A clarification decision belongs to the exact draft it verified.
    // Never carry it over to a rewritten body.
    if clarifications.is_empty()
        && !has_formal_blocker(&stage.verification)
        && stage.verification.semantic_verification.as_ref().is_some_and(|report| {
            !report.required_verbatim.is_empty() && !is_bounded_abstention(report)
        })
    {
        Box::pin(crate::services::query::execution::enforce_applicable_preserved_spans(
            candidate(),
            conversation_history,
            &[],
            &mut stage,
            &mut result.provider_calls,
            &mut result.debug_iterations,
        ))
        .await?;
    } else {
        append_required_verbatim_warning(&mut stage.verification, &stage.generation.answer);
    }
    if let Some(warning) = result.evidence_selection_bounded.map(bounded_selection_warning)
        && !stage.verification.warnings.iter().any(|existing| existing.code == warning.code)
    {
        stage.verification.warnings.push(warning);
    }
    if unresolved_clarification_is_terminal(unresolved, &stage.verification) {
        return persist_terminal_clarification(
            state,
            execution,
            result,
            &stage.generation.query_ir,
        )
        .await;
    }
    let finalized =
        finalize_agent_visibility(&mut stage, &execution.query_text, &result.evidence_manifest);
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
    use crate::services::query::execution::semantic_verification::{
        SelectedEvidenceMeasurement, SemanticClarificationCandidate,
    };
    use crate::services::query::execution::{
        AnswerGenerationStage, AuthoritativeAnswerEvidence, RuntimeAnswerVerification,
    };
    use ironrag_contracts::assistant::semantic_verification::{
        SEMANTIC_VERIFICATION_PROTOCOL_VERSION, SemanticAssessment, SemanticClaimSupport,
        SemanticCompleteness, SemanticFailureCode, SemanticResponseClassification,
        SemanticVerificationReport,
    };

    fn selection_confirmation() -> SelectionConfirmation {
        SelectionConfirmation {
            criterion_context: "Which route should I use?".into(),
            unit_id: "u_route".into(),
            unit_quote: "Use route A.".into(),
            confirmed: true,
        }
    }

    fn completed_report(support: SemanticClaimSupport) -> SemanticVerificationReport {
        SemanticVerificationReport {
            protocol_version: SEMANTIC_VERIFICATION_PROTOCOL_VERSION,
            question_sha256: String::new(),
            checked_answer_sha256: String::new(),
            visible_answer_sha256: None,
            evidence_manifest_sha256: String::new(),
            answer_units: Vec::new(),
            sources: Vec::new(),
            word_counts: Vec::new(),
            elapsed_ms: 0,
            provider_call_id: None,
            preparation_limit: None,
            required_verbatim: Vec::new(),
            outcome: SemanticVerificationOutcome::Completed {
                assessment: SemanticAssessment {
                    claim_support: support,
                    units: Vec::new(),
                    missing_caveats: Vec::new(),
                    completeness: SemanticCompleteness::Undetermined,
                    response_classification: SemanticResponseClassification::FactualAnswer,
                },
            },
        }
    }

    #[test]
    fn completed_insufficient_evidence_with_unresolved_replaces_draft_only() {
        let mut verification = RuntimeAnswerVerification {
            semantic_verification: Some(completed_report(
                SemanticClaimSupport::InsufficientEvidence,
            )),
            state: QueryVerificationState::InsufficientEvidence,
            warnings: vec![QueryVerificationWarning {
                code: "semantic_unsupported".into(),
                message: String::new(),
                related_segment_id: None,
                related_fact_id: None,
            }],
            unsupported_literals: Vec::new(),
        };
        assert!(unresolved_clarification_is_terminal(true, &verification));
        assert!(!unresolved_clarification_is_terminal(false, &verification));

        verification.unsupported_literals.push("literal".into());
        assert!(!unresolved_clarification_is_terminal(true, &verification));
        verification.unsupported_literals.clear();

        verification.warnings.push(QueryVerificationWarning {
            code: "no_canonical_evidence".into(),
            message: String::new(),
            related_segment_id: None,
            related_fact_id: None,
        });
        assert!(!unresolved_clarification_is_terminal(true, &verification));
        verification.warnings.retain(|warning| warning.code == "semantic_unsupported");

        verification.state = QueryVerificationState::Failed;
        assert!(!unresolved_clarification_is_terminal(true, &verification));
        verification.state = QueryVerificationState::InsufficientEvidence;

        let mut failed = completed_report(SemanticClaimSupport::InsufficientEvidence);
        failed.outcome =
            SemanticVerificationOutcome::Failed { code: SemanticFailureCode::InvalidProvenance };
        verification.semantic_verification = Some(failed);
        assert!(!unresolved_clarification_is_terminal(true, &verification));
    }

    #[test]
    fn completed_contradiction_with_unresolved_replaces_draft_only() {
        let mut verification = RuntimeAnswerVerification {
            semantic_verification: Some(completed_report(SemanticClaimSupport::Contradicted)),
            state: QueryVerificationState::Conflicting,
            warnings: vec![QueryVerificationWarning {
                code: "semantic_contradiction".into(),
                message: String::new(),
                related_segment_id: None,
                related_fact_id: None,
            }],
            unsupported_literals: Vec::new(),
        };
        assert!(unresolved_clarification_is_terminal(true, &verification));
        assert!(!unresolved_clarification_is_terminal(false, &verification));

        verification.warnings.push(QueryVerificationWarning {
            code: "conflicting_evidence".into(),
            message: String::new(),
            related_segment_id: None,
            related_fact_id: None,
        });
        assert!(!unresolved_clarification_is_terminal(true, &verification));
        verification.warnings.retain(|warning| warning.code == "semantic_contradiction");

        verification.unsupported_literals.push("literal".into());
        assert!(!unresolved_clarification_is_terminal(true, &verification));
    }

    #[test]
    fn no_evidence_or_no_progress_shortcut_uses_deterministic_clarification() {
        use crate::services::query::agent_loop::AgentChildClarification;
        use crate::services::query::llm_context_debug::{AgentLoopMetadata, AgentStopReason};
        let question = "Which source?";
        let mut result = AgentTurnResult {
            answer: "A model-authored response".into(),
            usage_json: serde_json::Value::Null,
            provider_calls: Vec::new(),
            assistant_grounding: AssistantGroundingEvidence::default(),
            evidence_manifest: AgentEvidenceManifest::default(),
            evidence_selection_bounded: None,
            child_query_execution_ids: Vec::new(),
            child_clarifications: vec![AgentChildClarification {
                child_query_execution_id: Uuid::from_u128(1),
                clarification: QueryClarification {
                    required: true,
                    question: Some(question.into()),
                    answer_candidates: Vec::new(),
                },
            }],
            debug_iterations: Vec::new(),
            agent_loop: Some(AgentLoopMetadata {
                iteration_cap: 2,
                deadline_ms: 100,
                stopped_reason: AgentStopReason::FinalAnswer,
                tool_call_count: 1,
                provider_429_count: 0,
                provider_retry_count: 0,
                degraded_completion_count: 0,
            }),
        };
        let evidence = AuthoritativeAnswerEvidence {
            bundle: None,
            chunk_rows: Vec::new(),
            structured_blocks: Vec::new(),
            technical_facts: Vec::new(),
        };
        let intent_profile = Default::default();
        let mut verification =
            verify_answer_against_authoritative_evidence(AnswerVerificationRequest {
                question: "Original user question",
                answer: &result.answer,
                intent_profile: &intent_profile,
                evidence: &evidence,
                chunks: &[],
                assistant_grounding: &result.assistant_grounding,
            });
        assert!(clarification_only_candidate(&result, &verification));
        result.agent_loop.as_mut().unwrap().stopped_reason = AgentStopReason::NoProgress;
        assert!(clarification_only_candidate(&result, &verification));
        result.evidence_selection_bounded =
            Some(SelectedEvidenceMeasurement { source_entries: 1, evidence_utf8_bytes: 128 });
        assert!(clarification_only_candidate(&result, &verification));
        result.agent_loop.as_mut().unwrap().stopped_reason = AgentStopReason::FinalAnswer;
        assert!(clarification_only_candidate(&result, &verification));
        result.evidence_selection_bounded = None;
        let deterministic = render_typed_clarification_answer(
            QueryLanguage::En,
            &terminal_clarification(QueryLanguage::En),
        );
        assert_ne!(deterministic, result.answer);
        assert!(!deterministic.contains(&result.answer));
        result.agent_loop.as_mut().unwrap().tool_call_count = 2;
        assert!(clarification_only_candidate(&result, &verification));
        result.child_clarifications[0].clarification.required = false;
        assert!(!clarification_only_candidate(&result, &verification));
        result.child_clarifications[0].clarification.required = true;
        verification.state = QueryVerificationState::Failed;
        assert!(!clarification_only_candidate(&result, &verification));
        verification.state = QueryVerificationState::InsufficientEvidence;
        verification.warnings.push(QueryVerificationWarning {
            code: "conflicting_evidence".into(),
            message: String::new(),
            related_segment_id: None,
            related_fact_id: None,
        });
        assert!(!clarification_only_candidate(&result, &verification));
    }

    #[test]
    fn clarification_resolution_requires_complete_checked_decisions() {
        let child = SemanticClarification {
            clarification_id: "c0".into(),
            child_query_execution_id: Uuid::from_u128(1),
            question: "Which source?".into(),
            candidates: vec![SemanticClarificationCandidate {
                candidate_id: "v0".into(),
                label: "private candidate".into(),
                kind: "document".into(),
            }],
        };
        let mut resolution = ClarificationResolution {
            clarification_id: child.clarification_id.clone(),
            child_query_execution_id: child.child_query_execution_id,
            decision: ClarificationDecision::Unresolved,
        };
        assert!(unresolved_clarification(&[child.clone()], &[resolution.clone()], true).unwrap());
        assert!(unresolved_clarification(&[child.clone()], &[resolution.clone()], false).is_err());
        assert!(unresolved_clarification(&[child.clone()], &[], true).is_err());
        assert!(
            unresolved_clarification(
                &[child.clone()],
                &[resolution.clone(), resolution.clone()],
                true
            )
            .is_err()
        );
        resolution.decision = ClarificationDecision::Resolved {
            candidate_index: 0,
            basis: ClarificationBasis::UserCriterion { confirmation: selection_confirmation() },
        };
        assert!(!unresolved_clarification(&[child.clone()], &[resolution.clone()], true).unwrap());
        resolution.decision = ClarificationDecision::Resolved {
            candidate_index: 1,
            basis: ClarificationBasis::UserCriterion { confirmation: selection_confirmation() },
        };
        assert!(unresolved_clarification(&[child], &[resolution], true).is_err());
        assert!(!unresolved_clarification(&[], &[], false).unwrap());
    }

    #[test]
    fn unresolved_question_has_no_candidates_or_source_labels() {
        for (language, expected) in [
            (QueryLanguage::En, "Which source or selection criterion should I use?"),
            (QueryLanguage::Ru, "На какой источник или критерий выбора ориентироваться?"),
        ] {
            let clarification = terminal_clarification(language);
            let answer = render_typed_clarification_answer(language, &clarification);
            assert!(clarification.required);
            assert!(clarification.answer_candidates.is_empty());
            assert_eq!(clarification.question.as_deref(), Some(expected));
            assert_eq!(answer, expected);
            assert!(!answer.contains("private candidate"));
        }
    }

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
                    &[],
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
        let synthesized =
            finalize_agent_visibility(&mut stage, "Summarize the activity", &manifest);
        assert_eq!(synthesized.disposition, QueryAnswerDisposition::FactualReady);
        assert_eq!(synthesized.visible_answer, synthesis);

        stage.generation.answer = feed.clone();
        stage.verification.state = QueryVerificationState::InsufficientEvidence;
        let reproduced = finalize_agent_visibility(&mut stage, "Summarize the activity", &manifest);
        assert_eq!(reproduced.disposition, QueryAnswerDisposition::SafeFallback);
        assert_eq!(
            reproduced.visible_answer,
            crate::services::query::i18n::deterministic_query_messages(QueryLanguage::Ru)
                .evidence_reproduction_refusal,
        );
        assert_eq!(stage.generation.primary_answer_chunks[0].source_text, feed);

        stage.generation.answer = "The average is 5.".into();
        stage.generation.query_ir.target_types =
            vec![crate::domains::query_ir::QueryTargetKind::TableAverage];
        stage.verification.state = QueryVerificationState::Verified;
        stage.verification.warnings.clear();
        let aggregate = finalize_agent_visibility(&mut stage, "What is the average?", &manifest);
        assert_eq!(aggregate.disposition, QueryAnswerDisposition::SafeFallback);
        assert_ne!(aggregate.visible_answer, "The average is 5.");
    }
}
