use super::super::coverage::{
    evaluate_single_shot_evidence_coverage_for_context, single_shot_answer_is_acceptable,
    single_shot_coverage_allows_attempt,
};
use super::super::evidence_reproduction::answer_reproduces_evidence;
use super::super::literal_coverage::{
    answer_generation_question, answer_needs_literal_revision, is_fenced_language_hint,
    requires_no_evidence_candidate,
};
use super::super::literal_revision::{
    LiteralRevisionAttempt, LiteralRevisionPath, revise_answer_literals_if_needed,
};
use super::super::output_boundary::{enforce_hard_output_boundary, preflight_graph_grounding};
use super::super::preflight::{PreflightAnswerCandidate, persist_failed_answer_snapshot};
use super::super::selected_answer::{SelectedAnswerContext, finish_selected_answer};
use super::super::verification::verify_generated_answer;
use super::super::{AnswerGenerationStage, AnswerVerificationStage, RuntimeAnswerQueryResult};
use super::logging::{
    log_preflight_single_shot_accepted, log_preflight_single_shot_canonical_attempt,
    log_preflight_single_shot_done, log_preflight_single_shot_error,
    log_preflight_single_shot_rejected, log_preflight_single_shot_start,
};
use super::{PreflightAnswer, PreflightCarry, PreflightSingleShot};
use crate::services::query::execution::semantic_verification::has_formal_blocker;

/// Runs the evidence-preflight single-shot attempt over the fixed preflight
/// context: the fixed retrieved evidence is used without a second retrieval
/// pass. `Skipped` means the preflight carried no prompt context.
async fn run_preflight_single_shot(
    answer: &PreflightAnswer<'_, '_>,
    provider_calls: &mut Vec<crate::agent_runtime::tasks::query_answer::QueryProviderCall>,
) -> anyhow::Result<PreflightSingleShot> {
    let request = answer.request;
    let prepared = answer.prepared;
    let preflight = answer.preflight;
    if preflight.prompt_context.trim().is_empty() {
        return Ok(PreflightSingleShot::Skipped);
    }
    let state = request.state;
    let execution_context = request.execution_context;
    let library_id = execution_context.library_id;
    let execution_id = execution_context.query_execution_id;
    // One bounded evidence selection, measured before the paid generation call.
    // The assembly owner already trims to the budget; this keeps a typed guard
    // so a provider is never called on evidence the verifier cannot bound.
    let evidence_selection_started = std::time::Instant::now();
    super::refuse_over_budget_evidence(
        execution_id,
        "answer.preflight_evidence_limits",
        &preflight.primary_answer_chunks,
        &preflight.authoritative_evidence,
        &crate::services::query::assistant_grounding::AssistantGroundingEvidence::default(),
    )?;
    let evidence_selection_elapsed_ms = evidence_selection_started.elapsed().as_millis() as u64;
    tracing::info!(
        stage = "answer.preflight_evidence_selected",
        %execution_id,
        selection_elapsed_ms = evidence_selection_elapsed_ms,
        "bounded evidence selection verified before generation"
    );
    let generation_question =
        answer_generation_question(request.effective_question, request.user_question);
    let has_conversation_history =
        request.conversation_history.map(str::trim).is_some_and(|value| !value.is_empty());
    let coverage = evaluate_single_shot_evidence_coverage_for_context(
        &prepared.query_ir,
        &preflight.prompt_context,
        has_conversation_history,
    );
    if !single_shot_coverage_allows_attempt(&coverage) {
        log_preflight_single_shot_canonical_attempt(execution_id, &coverage);
    }
    let started = std::time::Instant::now();
    log_preflight_single_shot_start(
        execution_id,
        library_id,
        preflight.primary_answer_chunks.len(),
        preflight.prompt_context.chars().count(),
    );
    let result = crate::services::query::agent_loop::run_single_shot_turn(
        state,
        execution_context,
        crate::services::query::agent_loop::SingleShotTurnRequest {
            library_id,
            user_question: generation_question,
            conversation_history: request.conversation_history_messages,
            grounded_context: &preflight.prompt_context,
            answer_language: prepared.query_ir.language,
        },
    )
    .await;
    match result {
        Ok(single) => {
            Box::pin(finish_preflight_single_shot(answer, single, started, provider_calls)).await
        }
        Err(error) => {
            log_preflight_single_shot_error(execution_id, &error);
            Ok(PreflightSingleShot::Ran)
        }
    }
}

async fn finish_preflight_single_shot(
    answer: &PreflightAnswer<'_, '_>,
    single: crate::services::query::agent_loop::AgentTurnResult,
    started: std::time::Instant,
    provider_calls: &mut Vec<crate::agent_runtime::tasks::query_answer::QueryProviderCall>,
) -> anyhow::Result<PreflightSingleShot> {
    let request = answer.request;
    let prepared = answer.prepared;
    let preflight = answer.preflight;
    let state = request.state;
    let execution_context = request.execution_context;
    let execution_id = execution_context.query_execution_id;
    let generation_question =
        answer_generation_question(request.effective_question, request.user_question);
    provider_calls.extend(single.provider_calls.iter().cloned());
    log_preflight_single_shot_done(
        execution_id,
        single.answer.len(),
        started.elapsed().as_millis(),
    );
    let preflight_initial_answer = enforce_hard_output_boundary(
        execution_id,
        "answer.preflight_single_shot",
        &prepared.query_ir,
        single.answer.clone(),
    );
    let mut preflight_debug = single.debug_iterations.clone();
    let mut verification_stage = verify_generated_answer(
        execution_id,
        request.effective_question,
        AnswerGenerationStage {
            intent_profile: prepared.structured.intent_profile.clone(),
            primary_answer_chunks: preflight.primary_answer_chunks.clone(),
            authoritative_evidence: preflight.authoritative_evidence.clone(),
            assistant_grounding: preflight_graph_grounding(prepared, &preflight.prompt_context),
            answer: preflight_initial_answer,
            usage_json: single.usage_json.clone(),
            prompt_context: preflight.prompt_context.clone(),
            query_ir: prepared.query_ir.clone(),
        },
    )
    .await?;
    let revision_result = revise_answer_literals_if_needed(
        LiteralRevisionAttempt {
            state,
            execution_context,
            revision_question: generation_question,
            verification_question: request.effective_question,
            conversation_history: request.conversation_history_messages,
            path: LiteralRevisionPath::AnswerPreflight,
        },
        &mut verification_stage,
        provider_calls,
        &mut preflight_debug,
    )
    .await;
    answer.snapshot_context.record_iterations(preflight_debug)?;
    if let Err(error) = revision_result {
        persist_failed_answer_snapshot(state, answer.snapshot_context).await;
        return Err(error);
    }
    if !has_formal_blocker(&verification_stage.verification)
        && single_shot_answer_is_acceptable(
            &verification_stage.generation.answer,
            &verification_stage,
            prepared.structured.retrieved_documents.len(),
            &prepared.query_ir,
            &preflight.prompt_context,
        )
    {
        log_preflight_single_shot_accepted(
            execution_id,
            verification_stage.verification.state,
            started.elapsed().as_millis(),
        );
        let selected = finish_selected_answer(
            SelectedAnswerContext {
                state,
                execution: execution_context,
                question: request.effective_question,
                conversation_history: request.conversation_history_messages,
                snapshot: answer.snapshot_context,
                retrieval_degradations: &prepared.structured.diagnostics.retrieval_degradations,
                bounded_selection: answer
                    .preflight
                    .evidence_selection_bounded
                    .then_some(answer.preflight.evidence_selection_measurement),
                candidate_relationships: &prepared.structured.graph_relation_references,
            },
            verification_stage,
            provider_calls,
        )
        .await?;
        return Ok(PreflightSingleShot::Accepted(Box::new(selected)));
    }
    let verify_state = verification_stage.verification.state;
    let warning_count = verification_stage.verification.warnings.len();
    log_preflight_single_shot_rejected(execution_id, verify_state, warning_count);
    Ok(PreflightSingleShot::Candidate(Box::new(PreflightAnswerCandidate { verification_stage })))
}

/// The deterministic insufficient-evidence candidate finalized when retrieval
/// produced no answer context and no fast-path candidate survived.
async fn build_no_evidence_candidate(
    answer: &PreflightAnswer<'_, '_>,
) -> anyhow::Result<PreflightAnswerCandidate> {
    let request = answer.request;
    let prepared = answer.prepared;
    let execution_id = request.execution_context.query_execution_id;
    let no_evidence_answer = "No grounded evidence was retrieved for this question.".to_string();
    tracing::info!(
        stage = "answer.no_evidence_finalized",
        %execution_id,
        "finalizing deterministic insufficient-evidence answer because retrieval produced no answer context"
    );
    let verification_stage = verify_generated_answer(
        execution_id,
        request.effective_question,
        AnswerGenerationStage {
            intent_profile: prepared.structured.intent_profile.clone(),
            primary_answer_chunks: Vec::new(),
            authoritative_evidence: super::super::super::AuthoritativeAnswerEvidence {
                bundle: None,
                chunk_rows: Vec::new(),
                structured_blocks: Vec::new(),
                technical_facts: Vec::new(),
            },
            assistant_grounding:
                crate::services::query::assistant_grounding::AssistantGroundingEvidence::default(),
            answer: no_evidence_answer,
            usage_json: serde_json::json!({
                "deterministic": true,
                "reason": "no_grounded_evidence",
            }),
            prompt_context: String::new(),
            query_ir: prepared.query_ir.clone(),
        },
    )
    .await?;
    Ok(PreflightAnswerCandidate { verification_stage })
}

/// A second draft can lose the code fence around quoted fragments. Keep the
/// original formatting only if the nonempty lines still agree byte for byte.
fn lost_code_fence(previous: &str, current: &AnswerVerificationStage) -> bool {
    if !current.verification.warnings.iter().any(|warning| warning.code == "intent_mismatch") {
        return false;
    }
    let Some((hint, body)) = previous
        .trim()
        .strip_prefix("```")
        .and_then(|block| block.strip_suffix("```"))
        .and_then(|block| block.split_once('\n'))
    else {
        return false;
    };
    if !body.ends_with('\n')
        || body.contains('`')
        || (!hint.trim().is_empty() && !is_fenced_language_hint(hint.trim()))
    {
        return false;
    }
    let lines = body.lines().filter(|line| !line.is_empty());
    if !lines.clone().eq(current.generation.answer.lines().filter(|line| !line.is_empty())) {
        return false;
    }
    current.generation.primary_answer_chunks.iter().any(|chunk| {
        let mut source = chunk.source_text.lines();
        lines.clone().all(|line| source.any(|candidate| candidate == line))
    })
}

async fn select_preflight_candidate(
    execution_id: uuid::Uuid,
    question: &str,
    previous: Option<PreflightAnswerCandidate>,
    candidate: PreflightAnswerCandidate,
) -> anyhow::Result<PreflightAnswerCandidate> {
    let Some(previous) = previous else {
        return Ok(candidate);
    };
    let previous = previous.verification_stage.generation;
    let current = &candidate.verification_stage;
    if previous.answer == current.generation.answer
        || !(answer_needs_literal_revision(current) || lost_code_fence(&previous.answer, current))
        || answer_reproduces_evidence(&previous.answer, &previous.prompt_context)
    {
        return Ok(candidate);
    }

    // Keep the full preflight evidence boundary. An earlier draft cannot carry
    // its former verification result or citations into the selected answer.
    let mut generation = candidate.verification_stage.generation.clone();
    generation.answer = previous.answer;
    generation.usage_json = previous.usage_json;
    let verification_stage = verify_generated_answer(execution_id, question, generation).await?;
    if has_formal_blocker(&verification_stage.verification) {
        return Ok(candidate);
    }

    tracing::info!(
        %execution_id,
        stage = "answer.preflight_kept_earlier_draft",
        "earlier draft cleared formal verification against preflight evidence"
    );
    Ok(PreflightAnswerCandidate { verification_stage })
}

#[derive(Debug)]
enum FastPathReuseOutcome {
    Accepted(Box<AnswerVerificationStage>),
    NeedsLiteralRevision(Box<AnswerVerificationStage>),
    NotReusable,
}

fn preflight_generation_from_fast_path(
    answer: &PreflightAnswer<'_, '_>,
    previous: &PreflightAnswerCandidate,
) -> AnswerGenerationStage {
    let prepared = answer.prepared;
    let preflight = answer.preflight;
    AnswerGenerationStage {
        intent_profile: prepared.structured.intent_profile.clone(),
        primary_answer_chunks: preflight.primary_answer_chunks.clone(),
        authoritative_evidence: preflight.authoritative_evidence.clone(),
        assistant_grounding: preflight_graph_grounding(prepared, &preflight.prompt_context),
        answer: previous.verification_stage.generation.answer.clone(),
        usage_json: previous.verification_stage.generation.usage_json.clone(),
        prompt_context: preflight.prompt_context.clone(),
        query_ir: prepared.query_ir.clone(),
    }
}

async fn evaluate_fast_path_draft_against_preflight(
    execution_id: uuid::Uuid,
    effective_question: &str,
    retrieved_document_count: usize,
    previous_answer: &str,
    generation: AnswerGenerationStage,
) -> anyhow::Result<FastPathReuseOutcome> {
    if previous_answer.trim().is_empty()
        || answer_reproduces_evidence(previous_answer, &generation.prompt_context)
    {
        return Ok(FastPathReuseOutcome::NotReusable);
    }
    let query_ir = generation.query_ir.clone();
    let prompt_context = generation.prompt_context.clone();
    let reverified = verify_generated_answer(execution_id, effective_question, generation).await?;
    if !has_formal_blocker(&reverified.verification)
        && single_shot_answer_is_acceptable(
            &reverified.generation.answer,
            &reverified,
            retrieved_document_count,
            &query_ir,
            &prompt_context,
        )
    {
        return Ok(FastPathReuseOutcome::Accepted(Box::new(reverified)));
    }
    if answer_needs_literal_revision(&reverified) {
        return Ok(FastPathReuseOutcome::NeedsLiteralRevision(Box::new(reverified)));
    }
    Ok(FastPathReuseOutcome::NotReusable)
}

async fn try_reuse_fast_path_candidate(
    answer: &PreflightAnswer<'_, '_>,
    previous: Option<&PreflightAnswerCandidate>,
    provider_calls: &mut Vec<crate::agent_runtime::tasks::query_answer::QueryProviderCall>,
) -> anyhow::Result<Option<RuntimeAnswerQueryResult>> {
    let Some(previous) = previous else {
        return Ok(None);
    };
    if answer.preflight.prompt_context.trim().is_empty() {
        return Ok(None);
    }
    let state = answer.request.state;
    let execution_context = answer.request.execution_context;
    let execution_id = execution_context.query_execution_id;
    let retrieved_document_count = answer.prepared.structured.retrieved_documents.len();
    let generation = preflight_generation_from_fast_path(answer, previous);
    let reverified = match evaluate_fast_path_draft_against_preflight(
        execution_id,
        answer.request.effective_question,
        retrieved_document_count,
        &previous.verification_stage.generation.answer,
        generation,
    )
    .await?
    {
        FastPathReuseOutcome::Accepted(stage) => *stage,
        FastPathReuseOutcome::NeedsLiteralRevision(mut stage) => {
            let mut revision_debug = Vec::new();
            let revision_result = revise_answer_literals_if_needed(
                LiteralRevisionAttempt {
                    state,
                    execution_context,
                    revision_question: answer_generation_question(
                        answer.request.effective_question,
                        answer.request.user_question,
                    ),
                    verification_question: answer.request.effective_question,
                    conversation_history: answer.request.conversation_history_messages,
                    path: LiteralRevisionPath::AnswerPreflight,
                },
                &mut stage,
                provider_calls,
                &mut revision_debug,
            )
            .await;
            if !revision_debug.is_empty() {
                answer.snapshot_context.record_iterations(revision_debug)?;
            }
            if let Err(error) = revision_result {
                persist_failed_answer_snapshot(state, answer.snapshot_context).await;
                return Err(error);
            }
            if has_formal_blocker(&stage.verification)
                || !single_shot_answer_is_acceptable(
                    &stage.generation.answer,
                    &stage,
                    retrieved_document_count,
                    &answer.prepared.query_ir,
                    &answer.preflight.prompt_context,
                )
            {
                return Ok(None);
            }
            *stage
        }
        FastPathReuseOutcome::NotReusable => return Ok(None),
    };
    if let Err(error) = super::refuse_over_budget_evidence(
        execution_id,
        "answer.preflight_reuse_evidence_limits",
        &answer.preflight.primary_answer_chunks,
        &answer.preflight.authoritative_evidence,
        &reverified.generation.assistant_grounding,
    ) {
        return Err(error);
    }
    tracing::info!(
        stage = "answer.preflight_reused_fast_path_draft",
        %execution_id,
        verify_state = ?reverified.verification.state,
        "reused fast-path grounded answer after preflight verification without regeneration"
    );
    let selected = finish_selected_answer(
        SelectedAnswerContext {
            state,
            execution: execution_context,
            question: answer.request.effective_question,
            conversation_history: answer.request.conversation_history_messages,
            snapshot: answer.snapshot_context,
            retrieval_degradations: &answer.prepared.structured.diagnostics.retrieval_degradations,
            bounded_selection: answer
                .preflight
                .evidence_selection_bounded
                .then_some(answer.preflight.evidence_selection_measurement),
            candidate_relationships: &answer.prepared.structured.graph_relation_references,
        },
        reverified,
        provider_calls,
    )
    .await?;
    Ok(Some(selected))
}

/// Finalizes the fixed-evidence answer: reuses a verified fast-path candidate
/// when possible, otherwise runs the preflight single-shot attempt, supplies the
/// deterministic no-evidence candidate when nothing survived, then verifies and
/// persists the winning candidate.
pub(super) async fn finalize_preflight_answer(
    answer: &PreflightAnswer<'_, '_>,
    mut carry: PreflightCarry,
    provider_calls: &mut Vec<crate::agent_runtime::tasks::query_answer::QueryProviderCall>,
) -> anyhow::Result<RuntimeAnswerQueryResult> {
    let state = answer.request.state;
    let execution_id = answer.request.execution_context.query_execution_id;
    if let Some(selected) =
        Box::pin(try_reuse_fast_path_candidate(answer, carry.candidate.as_ref(), provider_calls))
            .await?
    {
        return Ok(selected);
    }
    match Box::pin(run_preflight_single_shot(answer, provider_calls)).await? {
        PreflightSingleShot::Accepted(result) => return Ok(*result),
        PreflightSingleShot::Candidate(candidate) => {
            carry.candidate = Some(
                Box::pin(select_preflight_candidate(
                    execution_id,
                    answer.request.effective_question,
                    carry.candidate.take(),
                    *candidate,
                ))
                .await?,
            );
            carry.attempted_answer_generation = true;
        }
        PreflightSingleShot::Ran => carry.attempted_answer_generation = true,
        PreflightSingleShot::Skipped => {}
    }
    if requires_no_evidence_candidate(carry.candidate.is_none(), carry.attempted_answer_generation)
    {
        carry.candidate = Some(build_no_evidence_candidate(answer).await?);
    }

    let Some(candidate) = carry.candidate else {
        anyhow::bail!(
            "grounded-answer generation produced no answer candidate for execution {execution_id}"
        );
    };
    tracing::info!(
        stage = "answer.fixed_evidence_finalized",
        %execution_id,
        verify_state = ?candidate.verification_stage.verification.state,
        warning_count = candidate.verification_stage.verification.warnings.len(),
        "finalizing grounded answer from fixed retrieved evidence without a second retrieval pass"
    );
    finish_selected_answer(
        SelectedAnswerContext {
            state,
            execution: answer.request.execution_context,
            question: answer.request.effective_question,
            conversation_history: answer.request.conversation_history_messages,
            snapshot: answer.snapshot_context,
            retrieval_degradations: &answer.prepared.structured.diagnostics.retrieval_degradations,
            bounded_selection: answer
                .preflight
                .evidence_selection_bounded
                .then_some(answer.preflight.evidence_selection_measurement),
            candidate_relationships: &answer.prepared.structured.graph_relation_references,
        },
        candidate.verification_stage,
        provider_calls,
    )
    .await
}

#[cfg(test)]
mod tests;
