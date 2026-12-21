use super::super::{
    types::AnswerVerificationStage,
    verification::{AnswerVerificationRequest, reconcile_checked_evidence},
};
use super::{
    ClarificationResolution, SEMANTIC_PROVIDER_TIMEOUT, SemanticClarification,
    SemanticPreparationError, apply_semantic_report, execute_semantic_verification,
    load_semantic_sources, preparation_failure_report, prepare_with_clarifications,
    receipt_matches,
};
use crate::domains::query_ir::{
    EntityRole, EvidenceNeed, QueryAct, QueryIR, QueryTargetKind, VerificationLevel,
};
use crate::{
    agent_runtime::tasks::query_answer::QueryProviderCall,
    app::state::AppState,
    domains::query::QueryVerificationWarning,
    interfaces::http::auth::{AuthContext, reload_request_authority},
    services::mcp::access::{word_count_scope_matches, word_count_witness_is_current},
    services::query::{
        llm_context_debug::LlmIterationDebug, provider_billing::QueryProviderExecutionContext,
    },
};
use ironrag_contracts::assistant::semantic_verification::{
    SemanticFailureCode, SemanticPreparationLimit, SemanticVerificationReport,
};
use uuid::Uuid;

/// Called only after draft selection/revision. Paid attempts are retained before
/// any subsequent provenance, visibility, snapshot or persistence can fail.
pub(crate) struct SemanticCandidateContext<'a> {
    pub(crate) state: &'a AppState,
    pub(crate) execution: QueryProviderExecutionContext,
    pub(crate) question: &'a str,
    pub(crate) reuse: Option<&'a SemanticVerificationReport>,
    pub(crate) verification_level: VerificationLevel,
    pub(crate) count_authority: Option<&'a AuthContext>,
}

pub(crate) async fn verify_selected_candidate(
    context: SemanticCandidateContext<'_>,
    stage: &mut AnswerVerificationStage,
    calls: &mut Vec<QueryProviderCall>,
    iterations: &mut Vec<LlmIterationDebug>,
) -> anyhow::Result<()> {
    verify_selected_candidate_inner(context, stage, calls, iterations, &[]).await.map(|_| ())
}

pub(crate) async fn verify_selected_candidate_with_clarifications(
    context: SemanticCandidateContext<'_>,
    stage: &mut AnswerVerificationStage,
    calls: &mut Vec<QueryProviderCall>,
    iterations: &mut Vec<LlmIterationDebug>,
    clarifications: &[SemanticClarification],
) -> anyhow::Result<Vec<ClarificationResolution>> {
    verify_selected_candidate_inner(context, stage, calls, iterations, clarifications).await
}

async fn verify_selected_candidate_inner(
    context: SemanticCandidateContext<'_>,
    stage: &mut AnswerVerificationStage,
    calls: &mut Vec<QueryProviderCall>,
    iterations: &mut Vec<LlmIterationDebug>,
    clarifications: &[SemanticClarification],
) -> anyhow::Result<Vec<ClarificationResolution>> {
    let SemanticCandidateContext {
        state,
        execution,
        question,
        reuse,
        verification_level,
        count_authority,
    } = context;
    // A supplied clarification always requires the explicit verifier choice.
    let query_ir = &stage.generation.query_ir;
    if clarifications.is_empty() && !should_verify_semantically(verification_level, query_ir) {
        tracing::info!(
            execution_id = %execution.query_execution_id,
            ?verification_level,
            "semantic verification skipped for a lenient query"
        );
        return Ok(Vec::new());
    }
    let preparation_started = std::time::Instant::now();
    let observations = &stage.generation.assistant_grounding.word_counts;
    let word_counts =
        authorized_word_counts(state, execution, count_authority, observations).await?;
    let prepared = match prepare_candidate(
        state,
        execution,
        question,
        stage,
        word_counts.clone(),
        clarifications,
    )
    .await
    {
        Ok(prepared) => prepared,
        Err(error) => {
            let preparation_elapsed_ms = preparation_started.elapsed().as_millis() as u64;
            log_preparation_failure(execution.query_execution_id, error, preparation_elapsed_ms);
            let report = preparation_failure_report(
                question,
                &stage.generation.answer,
                error,
                preparation_elapsed_ms,
            );
            apply_semantic_report(&mut stage.verification, report);
            if let Some(measurement) = error.limit_measurement() {
                stage.verification.warnings.push(QueryVerificationWarning {
                    code: format!(
                        "semantic_preparation_{}_exceeded",
                        measurement.bound.as_str()
                    ),
                    message: format!(
                        "semantic evidence preparation refused: bound={} actual={} limit={} preparation_elapsed_ms={}",
                        measurement.bound, measurement.actual, measurement.limit,
                        preparation_elapsed_ms
                    ),
                    related_segment_id: None,
                    related_fact_id: None,
                });
            }
            return Ok(Vec::new());
        }
    };
    let (mut report, mut resolutions) =
        dispatch_selected_with_clarifications(&prepared, reuse, calls, iterations, || async {
            let mut attempt = execute_semantic_verification(
                state,
                execution,
                &prepared,
                SEMANTIC_PROVIDER_TIMEOUT,
            )
            .await?;
            if verification_level == VerificationLevel::Strict {
                super::policy::preserve_strict_excerpt_answer(&mut attempt.report);
            }
            Ok(attempt)
        })
        .await?;
    // A head swap during provider I/O must not turn a paid response into a
    // current-readable verification. Retain the response and its exact usage.
    if let Some(auth) = count_authority.filter(|_| !word_counts.is_empty()) {
        // The post-provider scan must prove the same complete corpus and exact total,
        // not only the positive rows still visible in the model's breakdown.
        let current_auth = reload_request_authority(state, auth).await?;
        let witness_checks =
            futures::future::try_join_all(observations.iter().map(|observation| {
                word_count_witness_is_current(
                    &current_auth,
                    state,
                    &observation.library,
                    observation,
                )
            }))
            .await?;
        anyhow::ensure!(
            witness_checks.into_iter().all(|is_current| is_current),
            "computed evidence changed during answer verification"
        );
    }
    let refreshed =
        prepare_candidate(state, execution, question, stage, word_counts, clarifications).await;
    if !refreshed.as_ref().is_ok_and(|fresh| {
        fresh.clarifications.as_slice() == clarifications && receipt_matches(fresh, &report)
    }) {
        report = prepared.failed(
            SemanticFailureCode::InvalidProvenance,
            report.elapsed_ms,
            report.provider_call_id,
        );
        resolutions.clear();
    }
    reconcile_checked_evidence(
        AnswerVerificationRequest {
            question,
            answer: &stage.generation.answer,
            intent_profile: &stage.generation.intent_profile,
            evidence: &stage.generation.authoritative_evidence,
            chunks: &stage.generation.primary_answer_chunks,
            assistant_grounding: &stage.generation.assistant_grounding,
        },
        &mut stage.verification,
        &report,
    );
    apply_semantic_report(&mut stage.verification, report);
    Ok(resolutions)
}

async fn authorized_word_counts(
    state: &AppState,
    execution: QueryProviderExecutionContext,
    auth: Option<&AuthContext>,
    observations: &[crate::mcp_types::McpWordCountResponse],
) -> anyhow::Result<Vec<ironrag_contracts::assistant::semantic_verification::SemanticWordCount>> {
    if observations.is_empty() {
        return Ok(Vec::new());
    }
    let auth = reload_request_authority(
        state,
        auth.ok_or_else(|| anyhow::anyhow!("word count evidence has no request authority"))?,
    )
    .await?;
    observations
        .iter()
        .map(|observation| {
            anyhow::ensure!(
                observation
                    .witness
                    .as_ref()
                    .is_some_and(|witness| witness.workspace_id == execution.workspace_id
                        && witness.library_id == execution.library_id)
                    && word_count_scope_matches(&auth, observation),
                "computed evidence is outside the current authorized scope"
            );
            super::word_count::project(observation)
                .ok_or_else(|| anyhow::anyhow!("invalid complete word count evidence"))
        })
        .collect()
}

async fn prepare_candidate(
    state: &AppState,
    execution: QueryProviderExecutionContext,
    question: &str,
    stage: &AnswerVerificationStage,
    word_counts: Vec<ironrag_contracts::assistant::semantic_verification::SemanticWordCount>,
    clarifications: &[SemanticClarification],
) -> Result<super::PreparedSemanticVerification, SemanticPreparationError> {
    let sources = load_semantic_sources(
        state,
        execution,
        &stage.generation.primary_answer_chunks,
        &stage.generation.authoritative_evidence,
        &stage.generation.assistant_grounding,
    )
    .await;
    if word_counts.is_empty() {
        return prepare_with_clarifications(
            question,
            &stage.generation.answer,
            sources?,
            clarifications.to_vec(),
        );
    }
    let sources = match sources {
        Err(SemanticPreparationError::NoEvidence) => Vec::new(),
        sources => sources?,
    };
    super::preparation::prepare_with_word_counts_and_clarifications(
        question,
        &stage.generation.answer,
        sources,
        word_counts,
        clarifications.to_vec(),
    )
}

/// Matching literals cannot prove that each requested property belongs to
/// the right subject, or that a described procedure covers every step.
#[must_use]
pub(crate) fn should_verify_semantically(level: VerificationLevel, query_ir: &QueryIR) -> bool {
    let mut objects = query_ir
        .target_entities
        .iter()
        .filter(|entity| entity.role == EntityRole::Object)
        .map(|entity| entity.label.trim())
        .filter(|label| !label.is_empty());
    !matches!(level, VerificationLevel::Lenient)
        || !matches!(query_ir.act, QueryAct::Describe | QueryAct::Meta)
        || matches!(query_ir.evidence_need, EvidenceNeed::CurrentState | EvidenceNeed::Completion)
        || query_ir.targets_any(&[
            QueryTargetKind::Procedure,
            QueryTargetKind::Value,
            QueryTargetKind::State,
            QueryTargetKind::TableAverage,
            QueryTargetKind::TableFrequency,
        ])
        || objects.next().is_some_and(|first| objects.any(|other| other != first))
}

/// Typed diagnostics for a refused preparation: bound, measured size, limit and
/// preparation time. The persisted report stays the canonical outcome; these
/// fields are the operational receipt that the old anonymous refusal lacked.
fn log_preparation_failure(
    execution_id: Uuid,
    error: SemanticPreparationError,
    preparation_elapsed_ms: u64,
) {
    let Some(measurement) = error.limit_measurement() else {
        log_preparation_refusal(execution_id, &error, preparation_elapsed_ms);
        return;
    };
    log_preparation_bound_exceeded(execution_id, measurement, preparation_elapsed_ms);
}

fn log_preparation_refusal(
    execution_id: Uuid,
    error: &SemanticPreparationError,
    preparation_elapsed_ms: u64,
) {
    tracing::warn!(
        execution_id = %execution_id,
        error = ?error,
        preparation_elapsed_ms,
        "semantic preparation failed"
    );
}

fn log_preparation_bound_exceeded(
    execution_id: Uuid,
    measurement: SemanticPreparationLimit,
    preparation_elapsed_ms: u64,
) {
    tracing::warn!(
        execution_id = %execution_id,
        bound = measurement.bound.as_str(),
        actual = measurement.actual,
        limit = measurement.limit,
        preparation_elapsed_ms,
        "semantic evidence preparation exceeded a typed input bound"
    );
}

/// FnOnce admits at most one selected-candidate dispatch. A reused receipt is
/// checked before invoking the callback; financial errors follow retention.
#[cfg(test)]
pub(super) async fn dispatch_selected<F, Fut>(
    prepared: &super::PreparedSemanticVerification,
    reuse: Option<&SemanticVerificationReport>,
    calls: &mut Vec<QueryProviderCall>,
    iterations: &mut Vec<LlmIterationDebug>,
    dispatch: F,
) -> anyhow::Result<SemanticVerificationReport>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<
            Output = Result<
                super::SemanticProviderAttempt,
                crate::interfaces::http::router_support::ApiError,
            >,
        >,
{
    dispatch_selected_with_clarifications(prepared, reuse, calls, iterations, dispatch)
        .await
        .map(|(report, _)| report)
}

/// A clarification-bearing input cannot reuse a receipt that does not include
/// the exact clarification choices. The prepared input and the refreshed
/// receipt check still bind the dispatch to those choices.
pub(super) async fn dispatch_selected_with_clarifications<F, Fut>(
    prepared: &super::PreparedSemanticVerification,
    reuse: Option<&SemanticVerificationReport>,
    calls: &mut Vec<QueryProviderCall>,
    iterations: &mut Vec<LlmIterationDebug>,
    dispatch: F,
) -> anyhow::Result<(SemanticVerificationReport, Vec<ClarificationResolution>)>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<
            Output = Result<
                super::SemanticProviderAttempt,
                crate::interfaces::http::router_support::ApiError,
            >,
        >,
{
    if prepared.clarifications.is_empty()
        && let Some(receipt) = reuse.filter(|receipt| receipt_matches(prepared, receipt))
    {
        return Ok((receipt.clone(), Vec::new()));
    }
    let attempt = dispatch()
        .await
        .map_err(|error| anyhow::anyhow!("semantic provider/billing operation failed: {error}"))?;
    if let Some(call) = attempt.provider_call {
        calls.push(call);
    }
    if let Some(mut iteration) = attempt.iteration {
        iteration.iteration = iterations.len() + 1;
        iterations.push(iteration);
    }
    if let Some(error) = attempt.completion_error {
        anyhow::bail!("semantic usage completion failed after paid response: {error}");
    }
    Ok((attempt.report, attempt.clarification_resolutions))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domains::query_ir::QueryScope;

    #[test]
    fn lenient_descriptive_and_meta_queries_skip_the_semantic_provider() {
        let mut ir = QueryIR::test_with_act_scope(QueryAct::Describe, QueryScope::SingleDocument);
        ir.target_types = vec![QueryTargetKind::Concept];
        assert!(!should_verify_semantically(VerificationLevel::Lenient, &ir));
        ir.act = QueryAct::Meta;
        ir.target_types.clear();
        assert!(!should_verify_semantically(VerificationLevel::Lenient, &ir));
        ir.act = QueryAct::ConfigureHow;
        assert!(should_verify_semantically(VerificationLevel::Lenient, &ir));
        ir.act = QueryAct::Enumerate;
        assert!(should_verify_semantically(VerificationLevel::Lenient, &ir));
        ir.act = QueryAct::Describe;
        assert!(should_verify_semantically(VerificationLevel::Moderate, &ir));
        ir.act = QueryAct::Meta;
        assert!(should_verify_semantically(VerificationLevel::Strict, &ir));
    }

    #[test]
    fn lenient_description_verifies_distinct_requested_properties() {
        use crate::domains::query_ir::EntityMention;

        let mut ir = QueryIR::test_with_act_scope(QueryAct::Describe, QueryScope::SingleDocument);
        ir.target_types = vec![QueryTargetKind::Attribute];
        ir.target_entities = vec![
            EntityMention { label: "orders".into(), role: EntityRole::Subject },
            EntityMention { label: "offset".into(), role: EntityRole::Object },
            EntityMention { label: " offset ".into(), role: EntityRole::Object },
        ];
        assert!(!should_verify_semantically(VerificationLevel::Lenient, &ir));
        ir.target_entities[2].label = "hasMore".into();
        assert!(should_verify_semantically(VerificationLevel::Lenient, &ir));
    }

    #[test]
    fn lenient_factual_targets_require_semantic_verification() {
        for act in [QueryAct::Describe, QueryAct::Meta] {
            let mut ir = QueryIR::test_with_act_scope(act, QueryScope::SingleDocument);
            for target in [
                QueryTargetKind::Procedure,
                QueryTargetKind::Value,
                QueryTargetKind::State,
                QueryTargetKind::TableAverage,
                QueryTargetKind::TableFrequency,
            ] {
                ir.target_types = vec![target];
                assert!(should_verify_semantically(VerificationLevel::Lenient, &ir));
            }
        }
        let mut ir = QueryIR::test_with_act_scope(QueryAct::Describe, QueryScope::SingleDocument);
        ir.target_types = vec![QueryTargetKind::State, QueryTargetKind::Value];
        assert!(should_verify_semantically(VerificationLevel::Lenient, &ir));
    }

    #[test]
    fn lenient_current_state_and_completion_need_semantic_verification() {
        for act in [QueryAct::Describe, QueryAct::Meta] {
            let mut ir = QueryIR::test_with_act_scope(act, QueryScope::SingleDocument);
            for need in [EvidenceNeed::CurrentState, EvidenceNeed::Completion] {
                ir.evidence_need = need;
                assert!(should_verify_semantically(VerificationLevel::Lenient, &ir));
            }
            for need in [EvidenceNeed::None, EvidenceNeed::Date, EvidenceNeed::Version] {
                ir.evidence_need = need;
                assert!(!should_verify_semantically(VerificationLevel::Lenient, &ir));
            }
        }
    }
}
