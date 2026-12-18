use super::super::semantic_verification::{
    SemanticCandidateContext, SemanticValidationError, append_required_verbatim_warning,
    bind_visible_answer, has_formal_blocker, is_bounded_abstention, validate_verbatim_passages,
    verify_selected_candidate,
};
#[cfg(test)]
use super::QueryAnswerDisposition;
use super::{
    AnswerVerificationStage, AppState, ChatMessage, QueryClarification,
    QueryVerificationPersistence, QueryVerificationState, QueryVerificationWarning,
    RuntimeAnswerQueryResult,
};
use super::{
    answer_snapshot::AnswerSnapshotContext,
    literal_coverage::literal_revision_can_replace_answer,
    output_boundary::enforce_hard_output_boundary,
    output_boundary::merge_generation_usage,
    preflight::persist_llm_context_snapshot,
    verification::{EXACT_WORDING_OMITTED, verify_generated_answer},
};
use crate::agent_runtime::tasks::query_answer::QueryProviderCall;
use crate::services::query::error::QueryServiceError;
use crate::services::query::execution::semantic_verification::{
    EVIDENCE_SELECTION_BOUNDED, SelectedEvidenceMeasurement, bounded_selection_warning,
};
use crate::services::query::execution::types::{
    RetrievalDegradation, RuntimeMatchedRelationship, applicable_preserved_source_spans,
};
use crate::services::query::provider_billing::QueryProviderExecutionContext;

const PRESERVED_SOURCE_SPAN_LIMIT: usize = 24;
const MAX_UNSUPPORTED_CLAIMS_FOR_REVISION: usize = 6;

pub(super) struct SelectedAnswerContext<'a> {
    pub(super) state: &'a AppState,
    pub(super) execution: QueryProviderExecutionContext,
    pub(super) question: &'a str,
    pub(super) conversation_history: &'a [ChatMessage],
    pub(super) snapshot: &'a AnswerSnapshotContext,
    /// Optional retrieval-channel degradations retained with the prepared query.
    /// They are surfaced as nonblocking verification warnings, never as failed
    /// evidence or an empty-success claim.
    pub(super) retrieval_degradations: &'a [RetrievalDegradation],
    /// Present only when the bounded evidence selection dropped authorized
    /// sources. The final warning owner reports the honest partial coverage.
    pub(super) bounded_selection: Option<SelectedEvidenceMeasurement>,
    /// Candidate graph-relation statements considered for verbatim preservation
    /// against the same authorized primary source excerpts.
    pub(super) candidate_relationships: &'a [RuntimeMatchedRelationship],
}

/// The sole factual selected-candidate boundary. Drafts never call a provider,
/// mutate to a visibility fallback, persist an outcome or replace a snapshot.
pub(super) fn finish_selected_answer<'a>(
    context: SelectedAnswerContext<'a>,
    stage: AnswerVerificationStage,
    calls: &'a mut Vec<QueryProviderCall>,
) -> impl std::future::Future<Output = anyhow::Result<RuntimeAnswerQueryResult>> + Send + 'a {
    // Keep one selected-candidate state machine off every enclosing draft-path
    // future, rather than boxing each caller in the escalation chain.
    Box::pin(finish_selected_answer_inner(context, stage, calls))
}

async fn finish_selected_answer_inner(
    context: SelectedAnswerContext<'_>,
    mut stage: AnswerVerificationStage,
    calls: &mut Vec<QueryProviderCall>,
) -> anyhow::Result<RuntimeAnswerQueryResult> {
    let SelectedAnswerContext {
        state,
        execution,
        question,
        conversation_history,
        snapshot,
        retrieval_degradations,
        bounded_selection,
        candidate_relationships,
    } = context;
    let mut iterations = snapshot.take_iterations()?;
    if let Err(error) = verify_selected_candidate(
        SemanticCandidateContext {
            state,
            execution,
            question,
            reuse: None,
            count_authority: None,
            verification_level: stage.generation.query_ir.verification_level(),
        },
        &mut stage,
        calls,
        &mut iterations,
    )
    .await
    {
        persist_semantic_failure_snapshot(
            state,
            execution.query_execution_id,
            snapshot,
            iterations,
        )
        .await;
        return Err(error);
    }
    let revision = AnswerRevisionContext {
        state,
        execution,
        question,
        conversation_history,
        candidate_relationships,
    };
    if let Err(error) =
        revise_unsupported_semantic_claims(&revision, &mut stage, calls, &mut iterations).await
    {
        persist_semantic_failure_snapshot(
            state,
            execution.query_execution_id,
            snapshot,
            iterations,
        )
        .await;
        return Err(error);
    }
    if let Err(error) =
        revise_incomplete_supported_answer(&revision, &mut stage, calls, &mut iterations).await
    {
        persist_semantic_failure_snapshot(
            state,
            execution.query_execution_id,
            snapshot,
            iterations,
        )
        .await;
        return Err(error);
    }
    if let Err(error) = enforce_applicable_preserved_spans(
        SemanticCandidateContext {
            state,
            execution,
            question,
            reuse: None,
            count_authority: None,
            verification_level: stage.generation.query_ir.verification_level(),
        },
        conversation_history,
        candidate_relationships,
        &mut stage,
        calls,
        &mut iterations,
    )
    .await
    {
        persist_semantic_failure_snapshot(
            state,
            execution.query_execution_id,
            snapshot,
            iterations,
        )
        .await;
        return Err(error);
    }
    append_retrieval_degradation_warnings(&mut stage.verification.warnings, retrieval_degradations);
    if let Some(measurement) = bounded_selection
        && !stage
            .verification
            .warnings
            .iter()
            .any(|warning| warning.code == EVIDENCE_SELECTION_BOUNDED)
    {
        stage.verification.warnings.push(bounded_selection_warning(measurement));
    }
    let finalized = super::super::verification_policy::finalize_selected_visibility(
        question,
        stage.generation.query_ir.verification_level(),
        &stage.generation,
        &mut stage.verification,
        [stage.generation.prompt_context.as_str()],
    );
    let disposition = finalized.disposition;
    let visible = finalized.visible_answer.into_owned();
    if let Some(report) = &mut stage.verification.semantic_verification {
        bind_visible_answer(report, &visible);
    }
    let total_iterations = iterations.len();
    persist_llm_context_snapshot(
        state,
        snapshot.snapshot_with_iterations(&visible, iterations, total_iterations),
    )
    .await?;
    super::super::persist_query_verification(QueryVerificationPersistence {
        state,
        execution_id: execution.query_execution_id,
        verification: &stage.verification,
        answer_disposition: disposition,
        clarification: &QueryClarification::default(),
        authoritative_evidence: &stage.generation.authoritative_evidence,
        primary_answer_chunks: &stage.generation.primary_answer_chunks,
        assistant_grounding: &stage.generation.assistant_grounding,
        answer_kind: None,
    })
    .await?;
    Ok(RuntimeAnswerQueryResult { answer: visible, provider_calls: std::mem::take(calls) })
}

struct AnswerRevisionContext<'a> {
    state: &'a AppState,
    execution: QueryProviderExecutionContext,
    question: &'a str,
    conversation_history: &'a [ChatMessage],
    candidate_relationships: &'a [RuntimeMatchedRelationship],
}

/// The applicable verbatim statements the graph selector picks from this
/// stage's report and authorized relationships. Selection is unchanged.
fn applicable_preserved_statements_for_stage(
    question: &str,
    candidate_relationships: &[RuntimeMatchedRelationship],
    stage: &AnswerVerificationStage,
) -> Vec<String> {
    applicable_preserved_source_spans(
        question,
        candidate_relationships.iter().filter_map(RuntimeMatchedRelationship::evidence_text),
        stage.verification.semantic_verification.as_ref(),
        PRESERVED_SOURCE_SPAN_LIMIT,
    )
}

/// Every verbatim statement this stage owes: its validated `required_verbatim`
/// passages plus the applicable statements the graph selector picks from the
/// same report.
fn preserved_span_obligations_for_stage(
    question: &str,
    candidate_relationships: &[RuntimeMatchedRelationship],
    stage: &AnswerVerificationStage,
) -> Result<Vec<String>, SemanticValidationError> {
    let report = stage.verification.semantic_verification.as_ref();
    let mut obligations = Vec::new();
    if let Some(report) = report {
        for span in validate_verbatim_passages(&report.sources, &report.required_verbatim)? {
            obligations.push(span.to_owned());
        }
    }
    for span in applicable_preserved_statements_for_stage(question, candidate_relationships, stage)
    {
        if !obligations.contains(&span) {
            obligations.push(span);
        }
    }
    Ok(obligations)
}

fn missing_preserved_spans_for_stage(
    question: &str,
    candidate_relationships: &[RuntimeMatchedRelationship],
    stage: &AnswerVerificationStage,
) -> Result<Vec<String>, SemanticValidationError> {
    Ok(preserved_span_obligations_for_stage(question, candidate_relationships, stage)?
        .into_iter()
        .filter(|span| !stage.generation.answer.contains(span.as_str()))
        .collect())
}

/// Shared policy for both typed literal-revision turns: a local dispatch
/// refusal (`AdmissionRefused` or exhausted `AllowanceExhausted`) is a terminal
/// authorization/financial outcome of the call itself, so the original
/// `QueryServiceError` must reach `RuntimeAnswerQueryFailure` and the grounded
/// mapper instead of becoming a repairable verification gap. Every other
/// failure — provider outage, provider-side quota, and non-provider errors —
/// keeps the bounded omission fallback below.
fn literal_revision_refused(error: &QueryServiceError) -> bool {
    error.provider_failure().is_some_and(|failure| failure.is_refusal())
}

/// Keep the fail-closed omission result after a non-refusal revision attempt:
/// report the still-missing required statements and drop `Verified`, so a
/// factual answer without the required wording never becomes ready.
fn fail_closed_on_remaining_preserved_statements(
    question: &str,
    candidate_relationships: &[RuntimeMatchedRelationship],
    stage: &mut AnswerVerificationStage,
) -> Result<(), SemanticValidationError> {
    append_required_verbatim_warning(&mut stage.verification, &stage.generation.answer);
    let remaining_missing =
        missing_preserved_spans_for_stage(question, candidate_relationships, stage)?;
    if !remaining_missing.is_empty()
        && !stage.verification.warnings.iter().any(|warning| warning.code == EXACT_WORDING_OMITTED)
    {
        stage.verification.warnings.push(QueryVerificationWarning {
            code: EXACT_WORDING_OMITTED.to_string(),
            message: format!(
                "Visible answer omitted {} applicable verbatim source statement(s).",
                remaining_missing.len()
            ),
            related_segment_id: None,
            related_fact_id: None,
        });
        if matches!(stage.verification.state, QueryVerificationState::Verified) {
            stage.verification.state = QueryVerificationState::PartiallySupported;
        }
    }
    Ok(())
}

fn accept_verified_revision(
    stage: &mut AnswerVerificationStage,
    mut revision: AnswerVerificationStage,
) {
    if revision.verification.state != QueryVerificationState::Verified {
        return;
    }
    let Some(current) = &mut revision.verification.semantic_verification else {
        return;
    };
    if let Some(previous) = &stage.verification.semantic_verification {
        for passage in &previous.required_verbatim {
            if !current.required_verbatim.contains(passage) {
                current.required_verbatim.push(passage.clone());
            }
        }
    }
    *stage = revision;
}

/// The preserved-statements turn may replace the body only when the revision
/// keeps every verbatim statement the earlier report made applicable, not just
/// the ones that were missing. Re-verification cites the new wording alone, so
/// the graph selector would no longer see a statement the answer already
/// carried.
fn preserved_statements_revision_keeps_obligations(
    obligations: &[String],
    revised_answer: &str,
) -> bool {
    obligations.iter().all(|span| revised_answer.contains(span.as_str()))
}

/// Extracts unsupported claim texts when a completed semantic verification
/// report is mostly supported (at least one `Supported` unit) and has a small
/// bounded number of unsupported units suitable for one targeted pruning pass.
fn unsupported_semantic_claim_texts(
    report: &ironrag_contracts::assistant::semantic_verification::SemanticVerificationReport,
) -> Vec<String> {
    use ironrag_contracts::assistant::semantic_verification::{
        SemanticClaimSupport, SemanticVerificationOutcome,
    };
    let SemanticVerificationOutcome::Completed { assessment } = &report.outcome else {
        return Vec::new();
    };
    let has_supported =
        assessment.units.iter().any(|unit| matches!(unit.support, SemanticClaimSupport::Supported));
    if !has_supported {
        return Vec::new();
    }
    let unit_text: std::collections::HashMap<&str, &str> =
        report.answer_units.iter().map(|unit| (unit.unit_id.as_str(), unit.text.trim())).collect();
    let unsupported: Vec<String> = assessment
        .units
        .iter()
        .filter(|unit| {
            !matches!(
                unit.support,
                SemanticClaimSupport::Supported | SemanticClaimSupport::NoFactualClaims
            )
        })
        .filter_map(|unit| unit_text.get(unit.unit_id.as_str()).copied())
        .filter(|text| !text.is_empty())
        .map(ToOwned::to_owned)
        .collect();
    if unsupported.is_empty() || unsupported.len() > MAX_UNSUPPORTED_CLAIMS_FOR_REVISION {
        return Vec::new();
    }
    unsupported
}

/// When semantic verification marks a mostly-supported answer `PartiallySupported`
/// because a small number of units went beyond the authorized sources, runs one
/// bounded revision pass over those exact authorized sources to prune or ground
/// the unsupported units, then re-verifies fail-closed.
async fn revise_unsupported_semantic_claims(
    context: &AnswerRevisionContext<'_>,
    stage: &mut AnswerVerificationStage,
    calls: &mut Vec<QueryProviderCall>,
    iterations: &mut Vec<crate::services::query::llm_context_debug::LlmIterationDebug>,
) -> anyhow::Result<()> {
    if has_formal_blocker(&stage.verification)
        || stage.verification.state != QueryVerificationState::PartiallySupported
    {
        return Ok(());
    }
    let Some(report) = stage.verification.semantic_verification.as_ref() else {
        return Ok(());
    };
    if is_bounded_abstention(report) {
        return Ok(());
    }
    let unsupported_claims = unsupported_semantic_claim_texts(report);
    if unsupported_claims.is_empty() {
        return Ok(());
    }
    let source_context = report
        .sources
        .iter()
        .map(|source| source.text.trim())
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    if source_context.is_empty() {
        return Ok(());
    }
    match crate::services::query::agent_loop::run_literal_revision_turn(
        context.state,
        context.execution,
        crate::services::query::agent_loop::LiteralRevisionRequest::UnsupportedClaims {
            library_id: context.execution.library_id,
            user_question: context.question,
            conversation_history: context.conversation_history,
            original_answer: &stage.generation.answer,
            unsupported_claims: &unsupported_claims,
            revision_context: &source_context,
        },
    )
    .await
    {
        Ok(revision) => {
            calls.extend(revision.provider_calls);
            iterations.extend(revision.debug_iterations);
            let revised_answer = enforce_hard_output_boundary(
                context.execution.query_execution_id,
                "answer.unsupported_claims_revision",
                &stage.generation.query_ir,
                revision.answer,
            );
            if literal_revision_can_replace_answer(&stage.generation.answer, &revised_answer) {
                let mut generation = stage.generation.clone();
                generation.answer = revised_answer;
                generation.usage_json =
                    merge_generation_usage(generation.usage_json, &revision.usage_json);
                let mut revised_stage = verify_generated_answer(
                    context.execution.query_execution_id,
                    context.question,
                    generation,
                )
                .await?;
                verify_selected_candidate(
                    SemanticCandidateContext {
                        state: context.state,
                        execution: context.execution,
                        question: context.question,
                        reuse: None,
                        count_authority: None,
                        verification_level: revised_stage.generation.query_ir.verification_level(),
                    },
                    &mut revised_stage,
                    calls,
                    iterations,
                )
                .await?;
                accept_verified_revision(stage, revised_stage);
            }
        }
        Err(error) => {
            if literal_revision_refused(&error) {
                return Err(error.into());
            }
            tracing::warn!(
                execution_id = %context.execution.query_execution_id,
                %error,
                "unsupported-claims revision failed; keeping initial semantic verification result"
            );
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Eq, PartialEq)]
struct CompletenessRevisionTargets {
    missing_caveats: Vec<String>,
    completion_gap: Option<String>,
}

/// Identifies a proven-supported answer whose remaining gap is limited to
/// missing caveats or an incomplete procedure/troubleshooting/answer structure
/// that can be repaired from the same already-authorized `report.sources`
/// without bypassing widened-`topK` re-retrieval when sources are insufficient.
fn completeness_revision_targets(
    stage: &AnswerVerificationStage,
) -> Option<CompletenessRevisionTargets> {
    use crate::services::query::completion_policy::{
        AnswerCompletionContract, AnswerCompletionGapReason,
    };
    use ironrag_contracts::assistant::semantic_verification::{
        SemanticClaimSupport, SemanticCompleteness, SemanticVerificationOutcome,
    };

    let report = stage.verification.semantic_verification.as_ref()?;
    if is_bounded_abstention(report) || report.sources.is_empty() {
        return None;
    }
    let SemanticVerificationOutcome::Completed { assessment } = &report.outcome else {
        return None;
    };
    if assessment.claim_support != SemanticClaimSupport::Supported {
        return None;
    }

    let completion = AnswerCompletionContract::from_query_ir(&stage.generation.query_ir)
        .evaluate(&stage.generation.answer);
    if has_formal_blocker(&stage.verification) {
        use super::super::verification_policy::verification_warning_blocks_factual_readiness;
        use ironrag_contracts::assistant::semantic_verification::SemanticResponseClassification;

        // A missing numbered procedure itself emits intent_mismatch. It blocks the
        // draft, not one attempt to reformat an otherwise fully supported answer.
        let verification = &stage.verification;
        if completion.reason != Some(AnswerCompletionGapReason::Procedure)
            || assessment.response_classification != SemanticResponseClassification::FactualAnswer
            || assessment.completeness != SemanticCompleteness::Complete
            || verification.state != QueryVerificationState::PartiallySupported
            || !verification.unsupported_literals.is_empty()
            || verification.warnings.iter().any(|warning| {
                warning.code != "intent_mismatch"
                    && verification_warning_blocks_factual_readiness(&warning.code)
            })
        {
            return None;
        }
    }

    let missing_caveats =
        if assessment.completeness == SemanticCompleteness::MissingEssentialCaveats {
            assessment
                .missing_caveats
                .iter()
                .map(|caveat| caveat.description.trim())
                .filter(|text| !text.is_empty())
                .map(ToOwned::to_owned)
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };

    let completion_gap = if !completion.complete {
        match completion.reason {
            Some(AnswerCompletionGapReason::Procedure) => Some(format!(
                "Procedure answer is incomplete (observed {} of at least {} required steps).",
                completion.observed.unwrap_or(0),
                completion.expected.unwrap_or(2)
            )),
            Some(AnswerCompletionGapReason::Troubleshooting) => Some(format!(
                "Troubleshooting answer is incomplete (observed {} of {} required elements).",
                completion.observed.unwrap_or(0),
                completion.expected.unwrap_or(2)
            )),
            Some(AnswerCompletionGapReason::AnswerStructure) => {
                Some("Answer structure is incomplete for the compiled query contract.".to_string())
            }
            Some(AnswerCompletionGapReason::OrderedInventory) | None => None,
        }
    } else {
        None
    };

    if missing_caveats.is_empty() && completion_gap.is_none() {
        return None;
    }
    Some(CompletenessRevisionTargets { missing_caveats, completion_gap })
}

/// When semantic verification confirms that all claims in the draft answer are
/// `Supported` by the already-authorized `report.sources`, but essential
/// caveats or required procedure/structure steps were omitted, runs one
/// bounded revision pass over those exact authorized sources and re-verifies
/// fail-closed. If the sources are genuinely insufficient, the revision is
/// rejected and the caller's existing widened-`topK` repair loop still runs.
async fn revise_incomplete_supported_answer(
    context: &AnswerRevisionContext<'_>,
    stage: &mut AnswerVerificationStage,
    calls: &mut Vec<QueryProviderCall>,
    iterations: &mut Vec<crate::services::query::llm_context_debug::LlmIterationDebug>,
) -> anyhow::Result<()> {
    use crate::services::query::completion_policy::AnswerCompletionContract;

    let Some(targets) = completeness_revision_targets(stage) else {
        return Ok(());
    };
    let Some(report) = stage.verification.semantic_verification.as_ref() else {
        return Ok(());
    };
    let Ok(required) = preserved_span_obligations_for_stage(
        context.question,
        context.candidate_relationships,
        stage,
    ) else {
        return Ok(());
    };
    let mut source_context = report
        .sources
        .iter()
        .map(|source| source.text.trim())
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    if source_context.is_empty() {
        return Ok(());
    }
    if !required.is_empty() {
        source_context = serde_json::json!({
            "requiredQuotations": required,
            "excerpts": source_context,
        })
        .to_string();
    }

    match crate::services::query::agent_loop::run_literal_revision_turn(
        context.state,
        context.execution,
        crate::services::query::agent_loop::LiteralRevisionRequest::CompletenessRepair {
            library_id: context.execution.library_id,
            user_question: context.question,
            conversation_history: context.conversation_history,
            original_answer: &stage.generation.answer,
            missing_caveats: &targets.missing_caveats,
            completion_gap: targets.completion_gap.as_deref(),
            revision_context: &source_context,
        },
    )
    .await
    {
        Ok(revision) => {
            calls.extend(revision.provider_calls);
            iterations.extend(revision.debug_iterations);
            let revised_answer = enforce_hard_output_boundary(
                context.execution.query_execution_id,
                "answer.completeness_revision",
                &stage.generation.query_ir,
                revision.answer,
            );
            if literal_revision_can_replace_answer(&stage.generation.answer, &revised_answer)
                && preserved_statements_revision_keeps_obligations(&required, &revised_answer)
                && AnswerCompletionContract::from_query_ir(&stage.generation.query_ir)
                    .evaluate(&revised_answer)
                    .complete
            {
                let mut generation = stage.generation.clone();
                generation.answer = revised_answer;
                generation.usage_json =
                    merge_generation_usage(generation.usage_json, &revision.usage_json);
                let mut revised_stage = verify_generated_answer(
                    context.execution.query_execution_id,
                    context.question,
                    generation,
                )
                .await?;
                verify_selected_candidate(
                    SemanticCandidateContext {
                        state: context.state,
                        execution: context.execution,
                        question: context.question,
                        reuse: None,
                        count_authority: None,
                        verification_level: revised_stage.generation.query_ir.verification_level(),
                    },
                    &mut revised_stage,
                    calls,
                    iterations,
                )
                .await?;
                accept_verified_revision(stage, revised_stage);
            }
        }
        Err(error) => {
            if literal_revision_refused(&error) {
                return Err(error.into());
            }
            tracing::warn!(
                execution_id = %context.execution.query_execution_id,
                %error,
                "completeness revision failed; keeping initial semantic verification result"
            );
        }
    }
    Ok(())
}

/// Checks applicable verbatim source statements against the visible answer
/// before finalizing readiness. When a verified answer paraphrased a required
/// statement, runs one bounded revision pass over the same authorized sources
/// and re-verifies; any remaining omission blocks `FactualReady` fail-closed.
pub(crate) async fn enforce_applicable_preserved_spans(
    context: SemanticCandidateContext<'_>,
    conversation_history: &[ChatMessage],
    candidate_relationships: &[RuntimeMatchedRelationship],
    stage: &mut AnswerVerificationStage,
    calls: &mut Vec<QueryProviderCall>,
    iterations: &mut Vec<crate::services::query::llm_context_debug::LlmIterationDebug>,
) -> anyhow::Result<()> {
    let nonfactual = !has_formal_blocker(&stage.verification)
        && stage.verification.semantic_verification.as_ref().is_some_and(is_bounded_abstention);
    if nonfactual {
        return Ok(());
    }
    let Ok(obligations) =
        preserved_span_obligations_for_stage(context.question, candidate_relationships, stage)
    else {
        append_required_verbatim_warning(&mut stage.verification, &stage.generation.answer);
        return Ok(());
    };
    let missing: Vec<String> = obligations
        .iter()
        .filter(|span| !stage.generation.answer.contains(span.as_str()))
        .cloned()
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    if stage.verification.state == QueryVerificationState::Verified
        && let Some(report) = stage.verification.semantic_verification.as_ref()
    {
        let source_context = report
            .sources
            .iter()
            .map(|source| source.text.trim())
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n");
        if !source_context.is_empty() {
            match crate::services::query::agent_loop::run_literal_revision_turn(
                context.state,
                context.execution,
                crate::services::query::agent_loop::LiteralRevisionRequest::PreservedStatements {
                    library_id: context.execution.library_id,
                    user_question: context.question,
                    conversation_history,
                    original_answer: &stage.generation.answer,
                    required_statements: &missing,
                    revision_context: &source_context,
                },
            )
            .await
            {
                Ok(revision) => {
                    calls.extend(revision.provider_calls);
                    iterations.extend(revision.debug_iterations);
                    let revised_answer = enforce_hard_output_boundary(
                        context.execution.query_execution_id,
                        "answer.preserved_statements_revision",
                        &stage.generation.query_ir,
                        revision.answer,
                    );
                    if literal_revision_can_replace_answer(
                        &stage.generation.answer,
                        &revised_answer,
                    ) && preserved_statements_revision_keeps_obligations(
                        &obligations,
                        &revised_answer,
                    ) {
                        let mut generation = stage.generation.clone();
                        generation.answer = revised_answer;
                        generation.usage_json =
                            merge_generation_usage(generation.usage_json, &revision.usage_json);
                        let mut revised_stage = verify_generated_answer(
                            context.execution.query_execution_id,
                            context.question,
                            generation,
                        )
                        .await?;
                        verify_selected_candidate(
                            SemanticCandidateContext { reuse: None, ..context },
                            &mut revised_stage,
                            calls,
                            iterations,
                        )
                        .await?;
                        accept_verified_revision(stage, revised_stage);
                    }
                }
                Err(error) => {
                    if literal_revision_refused(&error) {
                        return Err(error.into());
                    }
                    tracing::warn!(
                        execution_id = %context.execution.query_execution_id,
                        %error,
                        "preserved-statements revision failed; failing closed on missing spans"
                    );
                }
            }
        }
    }
    fail_closed_on_remaining_preserved_statements(
        context.question,
        candidate_relationships,
        stage,
    )?;
    Ok(())
}

/// Surface optional retrieval-channel degradation as distinct nonblocking
/// warnings. They are metadata about a completed retrieval over the remaining
/// authorized evidence: the supported facts and the answer disposition do not
/// change, and a zero-evidence run is still refused elsewhere.
fn append_retrieval_degradation_warnings(
    warnings: &mut Vec<QueryVerificationWarning>,
    degradations: &[RetrievalDegradation],
) {
    for degradation in degradations {
        let warning = degradation.warning();
        if warnings.iter().any(|existing| existing.code == warning.code) {
            continue;
        }
        warnings.push(warning);
    }
}

async fn persist_semantic_failure_snapshot(
    state: &AppState,
    execution_id: uuid::Uuid,
    snapshot: &AnswerSnapshotContext,
    iterations: Vec<crate::services::query::llm_context_debug::LlmIterationDebug>,
) {
    let count = iterations.len();
    let mut failed_snapshot = snapshot.snapshot_with_iterations("", iterations, count);
    failed_snapshot.final_answer = None;
    if let Err(error) = persist_llm_context_snapshot(state, failed_snapshot).await {
        tracing::warn!(%error, %execution_id, "failed to retain paid semantic failure snapshot");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retrieval_degradation_warnings_are_distinct_and_nonblocking() {
        let degradations = [
            RetrievalDegradation::VectorStore,
            RetrievalDegradation::VectorStore,
            RetrievalDegradation::GraphStore,
        ];
        let mut warnings = Vec::new();
        append_retrieval_degradation_warnings(&mut warnings, &degradations);
        assert_eq!(warnings.len(), 2);
        assert_eq!(warnings[0].code, "retrieval_vector_store_unavailable");
        assert_eq!(warnings[1].code, "retrieval_graph_store_unavailable");
        assert!(warnings.iter().all(|warning| {
            !crate::services::query::execution::verification_policy::verification_warning_blocks_factual_readiness(&warning.code)
        }));
    }

    #[test]
    fn bounded_selection_warning_reports_partial_coverage_without_blocking() {
        let warning = bounded_selection_warning(SelectedEvidenceMeasurement {
            source_entries: 12,
            evidence_utf8_bytes: 22_000,
        });
        assert_eq!(warning.code, "evidence_selection_bounded");
        assert!(warning.message.contains("12"));
        assert!(warning.message.contains("22000"));
        assert!(
            !crate::services::query::execution::verification_policy::verification_warning_blocks_factual_readiness(&warning.code)
        );
    }

    #[test]
    fn missing_preserved_span_warning_blocks_factual_readiness() {
        assert!(
            crate::services::query::execution::verification_policy::verification_warning_blocks_factual_readiness(
                EXACT_WORDING_OMITTED
            )
        );
    }

    #[test]
    fn typed_literal_revision_refusals_return_the_original_error() {
        use crate::shared::provider_failure::ProviderFailure;

        for failure in [
            ProviderFailure::admission_refused("dispatch_authority"),
            ProviderFailure::allowance_exhausted("dispatch_exhausted"),
        ] {
            let error = QueryServiceError::Provider(failure);
            assert!(
                literal_revision_refused(&error),
                "a typed local refusal must reach the grounded mapper instead of a repairable omission"
            );
        }
    }

    #[test]
    fn non_refusal_revision_failures_keep_the_bounded_fallback() {
        use crate::shared::provider_failure::ProviderFailure;

        let errors = [
            QueryServiceError::Provider(ProviderFailure::unavailable("provider offline")),
            QueryServiceError::Provider(ProviderFailure::quota_exhausted("provider quota")),
            QueryServiceError::Internal(anyhow::anyhow!("revision reservation failed")),
            QueryServiceError::StateConflict { message: "selection changed".to_string() },
        ];
        for error in errors {
            assert!(
                !literal_revision_refused(&error),
                "{error:?} must keep the fail-closed omission fallback"
            );
        }
    }

    #[test]
    fn failed_revision_still_blocks_ready_on_omitted_graph_statement() -> anyhow::Result<()> {
        use super::super::evidence_reproduction_tests::verification_stage;
        use crate::domains::query_ir::VerificationLevel;
        use crate::services::query::execution::verification_policy::{
            AnswerVisibilityKind, finalize_answer_visibility,
        };
        use ironrag_contracts::assistant::semantic_verification::{
            SEMANTIC_VERIFICATION_PROTOCOL_VERSION, SemanticAnswerUnit, SemanticAssessment,
            SemanticByteSpan, SemanticClaimSupport, SemanticCompleteness, SemanticEvidenceLink,
            SemanticEvidenceScope, SemanticResponseClassification, SemanticSourceEntry,
            SemanticSourceLocator, SemanticUnitVerdict, SemanticVerificationOutcome,
            SemanticVerificationReport,
        };

        let statement = "Retain the calibration record.";
        let source_text = format!("{statement} The switch was also replaced.");
        let report = SemanticVerificationReport {
            word_counts: Vec::new(),
            protocol_version: SEMANTIC_VERIFICATION_PROTOCOL_VERSION,
            question_sha256: "a".repeat(64),
            checked_answer_sha256: "b".repeat(64),
            visible_answer_sha256: None,
            evidence_manifest_sha256: "c".repeat(64),
            answer_units: vec![SemanticAnswerUnit {
                unit_id: "u1".to_string(),
                span: SemanticByteSpan { start: 0, end: 29 },
                text: "The switch was also replaced.".to_string(),
            }],
            sources: vec![SemanticSourceEntry {
                source_id: "s1".to_string(),
                document_id: uuid::Uuid::from_u128(1),
                document_revision_id: uuid::Uuid::from_u128(2),
                locator: SemanticSourceLocator::Chunk { chunk_id: uuid::Uuid::from_u128(3) },
                scope: SemanticEvidenceScope::SelectedExcerpt,
                text_sha256: "d".repeat(64),
                text: source_text.clone(),
            }],
            elapsed_ms: 1,
            provider_call_id: None,
            preparation_limit: None,
            required_verbatim: Vec::new(),
            outcome: SemanticVerificationOutcome::Completed {
                assessment: SemanticAssessment {
                    claim_support: SemanticClaimSupport::Supported,
                    completeness: SemanticCompleteness::Complete,
                    missing_caveats: Vec::new(),
                    response_classification: SemanticResponseClassification::FactualAnswer,
                    units: vec![SemanticUnitVerdict {
                        word_count_claims: Vec::new(),
                        word_document_count_claims: Vec::new(),
                        unit_id: "u1".to_string(),
                        support: SemanticClaimSupport::Supported,
                        asserts_document_absence: false,
                        evidence: vec![SemanticEvidenceLink {
                            source_id: "s1".to_string(),
                            span: SemanticByteSpan { start: 0, end: source_text.len() },
                            quote: source_text,
                        }],
                    }],
                },
            },
        };
        let mut stage =
            verification_stage("The switch was also replaced.".to_string(), String::new());
        stage.verification.state = QueryVerificationState::Verified;
        stage.verification.semantic_verification = Some(report);
        let relationship = RuntimeMatchedRelationship {
            edge_id: uuid::Uuid::from_u128(4),
            relation_type: "requires".to_string(),
            from_node_id: uuid::Uuid::from_u128(5),
            from_label: "Operator".to_string(),
            to_node_id: uuid::Uuid::from_u128(6),
            to_label: "Calibration record".to_string(),
            summary: Some(statement.to_string()),
            support_count: 1,
            score: None,
        };
        fail_closed_on_remaining_preserved_statements(
            "What must be done with the calibration record?",
            std::slice::from_ref(&relationship),
            &mut stage,
        )?;
        assert!(
            stage.verification.warnings.iter().any(|warning| warning.code == EXACT_WORDING_OMITTED)
        );
        assert_eq!(stage.verification.state, QueryVerificationState::PartiallySupported);
        let finalized = finalize_answer_visibility(
            VerificationLevel::Moderate,
            stage.verification.state,
            &stage.verification.warnings,
            stage.generation.query_ir.language,
            &stage.generation.answer,
            AnswerVisibilityKind::FactualCandidate,
        );
        assert_eq!(finalized.disposition, QueryAnswerDisposition::NonTerminal);
        Ok(())
    }

    #[test]
    fn verified_replacement_cannot_drop_an_earlier_required_passage() -> anyhow::Result<()> {
        use super::super::evidence_reproduction_tests::verification_stage;
        use crate::domains::query_ir::VerificationLevel;
        use crate::services::query::execution::semantic_verification::{
            AuthorizedSemanticSource, SemanticOutputStatus, StructuredSemanticOutput,
            apply_semantic_report, prepare,
        };
        use crate::services::query::execution::verification_policy::{
            AnswerVisibilityKind, finalize_answer_visibility,
        };
        use ironrag_contracts::assistant::semantic_verification::SemanticSourceLocator;
        use serde_json::json;

        let first = "Retain the calibration record.";
        let second = "An independent operator signs the handoff.";
        let source = AuthorizedSemanticSource {
            document_id: uuid::Uuid::from_u128(11),
            document_revision_id: uuid::Uuid::from_u128(12),
            locator: SemanticSourceLocator::Chunk { chunk_id: uuid::Uuid::from_u128(13) },
            text: format!("{first}\n{second}"),
            complete_document: None,
        };
        let mut initial =
            verification_stage(format!("{second}\nThe switch was also replaced."), String::new());
        let revised_answer = format!("{first}\n");
        let mut revised = verification_stage(revised_answer.clone(), String::new());
        for (initial_pass, stage) in [(true, &mut initial), (false, &mut revised)] {
            let prepared =
                prepare("What must be done?", &stage.generation.answer, vec![source.clone()])?;
            let handles = prepared
                .passages()
                .iter()
                .map(|passage| json!({"passageId": passage.handle}))
                .collect::<Vec<_>>();
            assert_eq!(handles.len(), 2);
            let units = prepared.units().iter().enumerate().map(|(index, unit)| {
                let unsupported = index > 0;
                json!({
                    "unitId": unit.unit_id,
                    "support": if unsupported { "insufficient_evidence" } else { "supported" },
                    "assertsDocumentAbsence": false,
                    "evidence": if unsupported { &[][..] } else { &handles[..] },
                    "mustPreservePassages": if initial_pass && !unsupported { &handles[..] } else { &[][..] },
                })
            }).collect::<Vec<_>>();
            let message = json!({
                "protocolVersion": ironrag_contracts::assistant::semantic_verification::SEMANTIC_VERIFICATION_PROTOCOL_VERSION,
                "questionSha256": prepared.question_sha256(),
                "checkedAnswerSha256": prepared.answer_sha256(),
                "evidenceManifestSha256": prepared.manifest_sha256(),
                "units": units,
                "completeness": "complete",
                "missingCaveats": [],
                "responseClassification": "factual_answer",
            }).to_string();
            let report = prepared.parse_response(
                StructuredSemanticOutput {
                    json: &message,
                    status: SemanticOutputStatus::Complete,
                    output_tokens: None,
                },
                0,
                None,
            )?;
            stage.verification.state = QueryVerificationState::NotRun;
            apply_semantic_report(&mut stage.verification, report);
        }
        assert_eq!(initial.verification.state, QueryVerificationState::PartiallySupported);
        assert_eq!(revised.verification.state, QueryVerificationState::Verified);

        accept_verified_revision(&mut initial, revised);
        assert_eq!(initial.generation.answer, revised_answer);
        assert_eq!(
            missing_preserved_spans_for_stage("What must be done?", &[], &initial)?,
            [second]
        );
        append_required_verbatim_warning(&mut initial.verification, &initial.generation.answer);
        let finalized = finalize_answer_visibility(
            VerificationLevel::Moderate,
            initial.verification.state,
            &initial.verification.warnings,
            initial.generation.query_ir.language,
            &initial.generation.answer,
            AnswerVisibilityKind::FactualCandidate,
        );
        assert_eq!(finalized.disposition, QueryAnswerDisposition::NonTerminal);
        Ok(())
    }

    #[test]
    fn verified_revision_cannot_drop_a_prior_applicable_graph_statement() -> anyhow::Result<()> {
        use super::super::evidence_reproduction_tests::verification_stage;
        use crate::domains::query_ir::VerificationLevel;
        use crate::services::query::execution::semantic_verification::{
            AuthorizedSemanticSource, SemanticOutputStatus, StructuredSemanticOutput,
            apply_semantic_report, prepare,
        };
        use crate::services::query::execution::verification_policy::{
            AnswerVisibilityKind, finalize_answer_visibility,
        };
        use ironrag_contracts::assistant::semantic_verification::SemanticSourceLocator;
        use serde_json::json;

        let question = "What does the relay calibration record require?";
        let retained = "The relay calibration record is valid only at room temperature.";
        let revised_span = "The relay calibration record excludes the spare relay.";
        let paraphrase = "The spare relay is outside the scope of the calibration record.";
        let source = AuthorizedSemanticSource {
            document_id: uuid::Uuid::from_u128(21),
            document_revision_id: uuid::Uuid::from_u128(22),
            locator: SemanticSourceLocator::Chunk { chunk_id: uuid::Uuid::from_u128(23) },
            text: format!("{retained}\n{revised_span}"),
            complete_document: None,
        };
        let relationship = |summary: &str, seed: u128| RuntimeMatchedRelationship {
            edge_id: uuid::Uuid::from_u128(seed),
            relation_type: "requires".to_string(),
            from_node_id: uuid::Uuid::from_u128(seed + 1),
            from_label: "Relay calibration".to_string(),
            to_node_id: uuid::Uuid::from_u128(seed + 2),
            to_label: "Storage condition".to_string(),
            summary: Some(summary.to_string()),
            support_count: 1,
            score: None,
        };
        let relationships = [relationship(retained, 24), relationship(revised_span, 34)];
        // Each reported unit is supported by the listed source passages, so every
        // cited passage becomes a quote the graph selector can protect verbatim.
        let verified = |answer: &str,
                        links: &[&[usize]]|
         -> anyhow::Result<AnswerVerificationStage> {
            let mut stage = verification_stage(answer.to_string(), String::new());
            let prepared = prepare(question, answer, vec![source.clone()])?;
            let handles = prepared
                .passages()
                .iter()
                .map(|passage| json!({"passageId": passage.handle}))
                .collect::<Vec<_>>();
            assert_eq!(handles.len(), 2, "the source keeps one passage per statement");
            assert_eq!(prepared.units().len(), links.len(), "one verdict per answer unit");
            let units = prepared
                .units()
                .iter()
                .zip(links)
                .map(|(unit, evidence)| {
                    json!({
                        "unitId": unit.unit_id,
                        "support": "supported",
                        "assertsDocumentAbsence": false,
                        "evidence": evidence
                            .iter()
                            .map(|index| handles[*index].clone())
                            .collect::<Vec<_>>(),
                        "mustPreservePassages": Vec::<serde_json::Value>::new(),
                    })
                })
                .collect::<Vec<_>>();
            let message = json!({
                "protocolVersion": ironrag_contracts::assistant::semantic_verification::SEMANTIC_VERIFICATION_PROTOCOL_VERSION,
                "questionSha256": prepared.question_sha256(),
                "checkedAnswerSha256": prepared.answer_sha256(),
                "evidenceManifestSha256": prepared.manifest_sha256(),
                "units": units,
                "completeness": "complete",
                "missingCaveats": [],
                "responseClassification": "factual_answer",
            })
            .to_string();
            let report = prepared.parse_response(
                StructuredSemanticOutput {
                    json: &message,
                    status: SemanticOutputStatus::Complete,
                    output_tokens: None,
                },
                0,
                None,
            )?;
            stage.verification.state = QueryVerificationState::NotRun;
            apply_semantic_report(&mut stage.verification, report);
            assert_eq!(stage.verification.state, QueryVerificationState::Verified);
            Ok(stage)
        };
        let ready = |stage: &AnswerVerificationStage| {
            finalize_answer_visibility(
                VerificationLevel::Moderate,
                stage.verification.state,
                &stage.verification.warnings,
                stage.generation.query_ir.language,
                &stage.generation.answer,
                AnswerVisibilityKind::FactualCandidate,
            )
            .disposition
        };

        // The earlier report keeps A verbatim in the answer and paraphrases B, so
        // only B is owed; both statements are cited and selected by the graph.
        let initial_answer = format!("{retained}\n{paraphrase}");
        assert_eq!(
            missing_preserved_spans_for_stage(
                question,
                &relationships,
                &verified(&initial_answer, &[&[0], &[1]])?
            )?,
            [revised_span.to_string()]
        );

        // The real acceptance seam of the preserved-statements turn: the gate
        // decides over the obligations already collected for the missing set,
        // then the shared accepted-revision owner replaces the body.
        let preserved_acceptance = |stage: &mut AnswerVerificationStage,
                                    revised: AnswerVerificationStage|
         -> anyhow::Result<()> {
            let obligations =
                preserved_span_obligations_for_stage(question, &relationships, stage)?;
            if preserved_statements_revision_keeps_obligations(
                &obligations,
                &revised.generation.answer,
            ) {
                accept_verified_revision(stage, revised);
            }
            Ok(())
        };

        // Negative revision: B is now verbatim but A is gone and the shorter
        // re-verification no longer cites it.
        let mut losing_stage = verified(&initial_answer, &[&[0], &[1]])?;
        let losing_original = losing_stage.generation.answer.clone();
        preserved_acceptance(&mut losing_stage, verified(revised_span, &[&[1]])?)?;
        fail_closed_on_remaining_preserved_statements(question, &relationships, &mut losing_stage)?;
        let lost_retained = losing_stage.generation.answer != losing_original;
        let omission_warned = losing_stage
            .verification
            .warnings
            .iter()
            .any(|warning| warning.code == EXACT_WORDING_OMITTED);
        let losing_disposition = ready(&losing_stage);
        assert!(
            !lost_retained
                && omission_warned
                && losing_disposition == QueryAnswerDisposition::NonTerminal,
            "a revision must not publish answers that drop {retained:?}: replaced={lost_retained}, \
             omission_warned={omission_warned}, disposition={losing_disposition:?}"
        );

        // Control revision: both statements stay verbatim, so the same seam
        // accepts it and the ordinary readiness path is reached.
        let keeping_answer = format!("{retained}\n{revised_span}");
        let mut keeping_stage = verified(&initial_answer, &[&[0], &[1]])?;
        preserved_acceptance(&mut keeping_stage, verified(&keeping_answer, &[&[0], &[1]])?)?;
        assert_eq!(keeping_stage.generation.answer, keeping_answer);
        assert!(
            missing_preserved_spans_for_stage(question, &relationships, &keeping_stage)?.is_empty()
        );
        fail_closed_on_remaining_preserved_statements(
            question,
            &relationships,
            &mut keeping_stage,
        )?;
        assert_eq!(ready(&keeping_stage), QueryAnswerDisposition::FactualReady);
        Ok(())
    }

    #[test]
    fn unsupported_semantic_claim_texts_selects_only_partial_supported_answers() {
        use ironrag_contracts::assistant::semantic_verification::{
            SEMANTIC_VERIFICATION_PROTOCOL_VERSION, SemanticAnswerUnit, SemanticAssessment,
            SemanticByteSpan, SemanticClaimSupport, SemanticCompleteness,
            SemanticResponseClassification, SemanticUnitVerdict, SemanticVerificationOutcome,
            SemanticVerificationReport,
        };

        let build = |units: Vec<(&str, &str, SemanticClaimSupport)>| SemanticVerificationReport {
            word_counts: Vec::new(),
            protocol_version: SEMANTIC_VERIFICATION_PROTOCOL_VERSION,
            question_sha256: "a".repeat(64),
            checked_answer_sha256: "b".repeat(64),
            visible_answer_sha256: None,
            evidence_manifest_sha256: "c".repeat(64),
            answer_units: units
                .iter()
                .map(|(id, text, _)| SemanticAnswerUnit {
                    unit_id: (*id).to_string(),
                    span: SemanticByteSpan { start: 0, end: text.len() },
                    text: (*text).to_string(),
                })
                .collect(),
            sources: Vec::new(),
            elapsed_ms: 1,
            provider_call_id: None,
            preparation_limit: None,
            required_verbatim: Vec::new(),
            outcome: SemanticVerificationOutcome::Completed {
                assessment: SemanticAssessment {
                    claim_support: SemanticClaimSupport::InsufficientEvidence,
                    completeness: SemanticCompleteness::Complete,
                    missing_caveats: Vec::new(),
                    response_classification: SemanticResponseClassification::FactualAnswer,
                    units: units
                        .into_iter()
                        .map(|(id, _, support)| SemanticUnitVerdict {
                            word_count_claims: Vec::new(),
                            word_document_count_claims: Vec::new(),
                            unit_id: id.to_string(),
                            support,
                            asserts_document_absence: false,
                            evidence: Vec::new(),
                        })
                        .collect(),
                },
            },
        };

        let partial = build(vec![
            ("u1", "Supported fact.", SemanticClaimSupport::Supported),
            ("u2", "Unsupported extra claim.", SemanticClaimSupport::InsufficientEvidence),
        ]);
        assert_eq!(
            unsupported_semantic_claim_texts(&partial),
            vec!["Unsupported extra claim.".to_string()]
        );

        let all_unsupported =
            build(vec![("u1", "Nothing supported.", SemanticClaimSupport::InsufficientEvidence)]);
        assert!(unsupported_semantic_claim_texts(&all_unsupported).is_empty());
    }

    #[test]
    fn completeness_revision_targets_selects_only_supported_incomplete_answers() {
        use super::super::evidence_reproduction_tests::verification_stage;
        use crate::domains::query_ir::QueryAct;
        use ironrag_contracts::assistant::semantic_verification::{
            SEMANTIC_VERIFICATION_PROTOCOL_VERSION, SemanticAnswerUnit, SemanticAssessment,
            SemanticByteSpan, SemanticClaimSupport, SemanticCompleteness, SemanticEvidenceLink,
            SemanticEvidenceScope, SemanticMissingCaveat, SemanticResponseClassification,
            SemanticSourceEntry, SemanticSourceLocator, SemanticUnitVerdict,
            SemanticVerificationOutcome, SemanticVerificationReport,
        };

        let make_stage = |act: QueryAct,
                          answer: &str,
                          claim_support: SemanticClaimSupport,
                          completeness: SemanticCompleteness,
                          caveats: Vec<&str>,
                          formal_warning: Option<&str>| {
            let source_text = "1. Open the lantern settings.\n2. Set brightness to medium.\nApplies only in local mode.";
            let report = SemanticVerificationReport {
                word_counts: Vec::new(),
                protocol_version: SEMANTIC_VERIFICATION_PROTOCOL_VERSION,
                question_sha256: "a".repeat(64),
                checked_answer_sha256: "b".repeat(64),
                visible_answer_sha256: None,
                evidence_manifest_sha256: "c".repeat(64),
                answer_units: vec![SemanticAnswerUnit {
                    unit_id: "u1".to_string(),
                    span: SemanticByteSpan { start: 0, end: answer.len() },
                    text: answer.to_string(),
                }],
                sources: vec![SemanticSourceEntry {
                    source_id: "s1".to_string(),
                    document_id: uuid::Uuid::from_u128(1),
                    document_revision_id: uuid::Uuid::from_u128(2),
                    locator: SemanticSourceLocator::Chunk { chunk_id: uuid::Uuid::from_u128(3) },
                    scope: SemanticEvidenceScope::SelectedExcerpt,
                    text_sha256: "d".repeat(64),
                    text: source_text.to_string(),
                }],
                elapsed_ms: 1,
                provider_call_id: None,
                preparation_limit: None,
                required_verbatim: Vec::new(),
                outcome: SemanticVerificationOutcome::Completed {
                    assessment: SemanticAssessment {
                        claim_support,
                        completeness,
                        missing_caveats: caveats
                            .into_iter()
                            .map(|desc| SemanticMissingCaveat {
                                description: desc.to_string(),
                                evidence: vec![SemanticEvidenceLink {
                                    source_id: "s1".to_string(),
                                    span: SemanticByteSpan { start: 0, end: source_text.len() },
                                    quote: source_text.to_string(),
                                }],
                            })
                            .collect(),
                        response_classification: SemanticResponseClassification::FactualAnswer,
                        units: vec![SemanticUnitVerdict {
                            word_count_claims: Vec::new(),
                            word_document_count_claims: Vec::new(),
                            unit_id: "u1".to_string(),
                            support: claim_support,
                            asserts_document_absence: false,
                            evidence: vec![SemanticEvidenceLink {
                                source_id: "s1".to_string(),
                                span: SemanticByteSpan { start: 0, end: source_text.len() },
                                quote: source_text.to_string(),
                            }],
                        }],
                    },
                },
            };
            let mut stage = verification_stage(answer.to_string(), source_text.to_string());
            stage.verification.state = QueryVerificationState::PartiallySupported;
            stage.generation.query_ir.act = act;
            stage.verification.semantic_verification = Some(report);
            if let Some(code) = formal_warning {
                stage.verification.warnings.push(QueryVerificationWarning {
                    code: code.to_string(),
                    message: "Formal blocker.".to_string(),
                    related_segment_id: None,
                    related_fact_id: None,
                });
            }
            stage
        };

        // 1. Supported + MissingEssentialCaveats -> eligible.
        let missing_caveat = make_stage(
            QueryAct::Describe,
            "Open the lantern settings and set brightness to medium.",
            SemanticClaimSupport::Supported,
            SemanticCompleteness::MissingEssentialCaveats,
            vec!["Applies only in local mode."],
            None,
        );
        let targets = completeness_revision_targets(&missing_caveat).expect("eligible caveat gap");
        assert_eq!(targets.missing_caveats, vec!["Applies only in local mode.".to_string()]);
        assert_eq!(targets.completion_gap, None);

        // 2. Supported + Undetermined + incomplete ConfigureHow procedure -> eligible.
        let incomplete_procedure = make_stage(
            QueryAct::ConfigureHow,
            "1. Open the lantern settings.",
            SemanticClaimSupport::Supported,
            SemanticCompleteness::Undetermined,
            Vec::new(),
            None,
        );
        let targets =
            completeness_revision_targets(&incomplete_procedure).expect("eligible procedure gap");
        assert!(targets.missing_caveats.is_empty());
        assert!(targets.completion_gap.as_deref().is_some_and(|gap| gap.contains("Procedure")));

        let mut prose = make_stage(
            QueryAct::ConfigureHow,
            "Open the lantern settings, then set brightness to medium.",
            SemanticClaimSupport::Supported,
            SemanticCompleteness::Complete,
            Vec::new(),
            Some("intent_mismatch"),
        );
        assert!(completeness_revision_targets(&prose).is_some());
        assert!(has_formal_blocker(&prose.verification));
        prose.verification.unsupported_literals.push("unknown".into());
        assert!(completeness_revision_targets(&prose).is_none());
        prose.verification.unsupported_literals.clear();
        for blocker in
            ["conflicting_evidence", "variant_coverage_incomplete", "unsupported_literal"]
        {
            prose.verification.warnings.push(QueryVerificationWarning {
                code: blocker.into(),
                message: String::new(),
                related_segment_id: None,
                related_fact_id: None,
            });
            assert!(completeness_revision_targets(&prose).is_none());
            prose.verification.warnings.pop();
        }

        // 3. InsufficientEvidence / Contradicted / formal blocker / already complete -> ineligible.
        for ineligible in [
            make_stage(
                QueryAct::ConfigureHow,
                "1. Open the lantern settings.",
                SemanticClaimSupport::InsufficientEvidence,
                SemanticCompleteness::Undetermined,
                Vec::new(),
                None,
            ),
            make_stage(
                QueryAct::ConfigureHow,
                "1. Open the lantern settings.",
                SemanticClaimSupport::Contradicted,
                SemanticCompleteness::MissingEssentialCaveats,
                vec!["Applies only in local mode."],
                None,
            ),
            make_stage(
                QueryAct::ConfigureHow,
                "1. Open the lantern settings.",
                SemanticClaimSupport::Supported,
                SemanticCompleteness::MissingEssentialCaveats,
                vec!["Applies only in local mode."],
                Some("unsupported_literal"),
            ),
            make_stage(
                QueryAct::ConfigureHow,
                "1. Open the lantern settings.\n2. Set brightness to medium.",
                SemanticClaimSupport::Supported,
                SemanticCompleteness::Complete,
                Vec::new(),
                None,
            ),
        ] {
            assert_eq!(completeness_revision_targets(&ineligible), None);
        }
    }
}
