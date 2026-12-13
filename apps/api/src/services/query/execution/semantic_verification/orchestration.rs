use super::super::{
    types::AnswerVerificationStage,
    verification::{AnswerVerificationRequest, reconcile_checked_evidence},
};
use super::{
    SEMANTIC_PROVIDER_TIMEOUT, SemanticPreparationError, apply_semantic_report,
    execute_semantic_verification, load_semantic_sources, preparation_failure_report, prepare,
    receipt_matches,
};
use crate::domains::query_ir::{QueryAct, VerificationLevel};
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
    let SemanticCandidateContext {
        state,
        execution,
        question,
        reuse,
        verification_level,
        count_authority,
    } = context;
    // Lenient queries are descriptive answers covered by the deterministic
    // literal/claim/conflict verifier. Their semantic pass is the single
    // largest latency cost and is not required for factual readiness at this
    // level; exact-value and comparison queries stay on the full verifier.
    let query_act = stage.generation.query_ir.act;
    if !should_verify_semantically(verification_level, query_act) {
        tracing::info!(
            execution_id = %execution.query_execution_id,
            ?verification_level,
            "semantic verification skipped for a lenient query"
        );
        return Ok(());
    }
    let preparation_started = std::time::Instant::now();
    let observations = &stage.generation.assistant_grounding.word_counts;
    let word_counts =
        authorized_word_counts(state, execution, count_authority, observations).await?;
    let prepared = match prepare_candidate(state, execution, question, stage, word_counts.clone())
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
            return Ok(());
        }
    };
    let mut report = dispatch_selected(&prepared, reuse, calls, iterations, || {
        execute_semantic_verification(state, execution, &prepared, SEMANTIC_PROVIDER_TIMEOUT)
    })
    .await?;
    // A head swap during provider I/O must not turn a paid response into a
    // current-readable verification. Retain the response and its exact usage.
    if let Some(auth) = count_authority.filter(|_| !word_counts.is_empty()) {
        // The post-provider scan must prove the same complete corpus and exact total,
        // not only the positive rows still visible in the model's breakdown.
        let current_auth = reload_request_authority(state, auth).await?;
        for observation in observations {
            anyhow::ensure!(
                word_count_witness_is_current(
                    &current_auth,
                    state,
                    &observation.library,
                    observation
                )
                .await?,
                "computed evidence changed during answer verification"
            );
        }
    }
    let refreshed = prepare_candidate(state, execution, question, stage, word_counts).await;
    if !refreshed.as_ref().is_ok_and(|fresh| receipt_matches(fresh, &report)) {
        report = prepared.failed(
            SemanticFailureCode::InvalidProvenance,
            report.elapsed_ms,
            report.provider_call_id,
        );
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
    Ok(())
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
        return prepare(question, &stage.generation.answer, sources?);
    }
    let sources = match sources {
        Err(SemanticPreparationError::NoEvidence) => Vec::new(),
        sources => sources?,
    };
    super::preparation::prepare_with_word_counts(
        question,
        &stage.generation.answer,
        sources,
        word_counts,
    )
}

/// Semantic verification is mandatory where formal checks cannot bound the
/// answer: exact-value, comparison, enumeration and procedural queries keep the
/// full verifier. Only descriptive and meta questions, which the deterministic
/// literal/claim/conflict verifier covers at `Lenient`, skip the paid pass.
#[must_use]
pub(crate) const fn should_verify_semantically(level: VerificationLevel, act: QueryAct) -> bool {
    !matches!(level, VerificationLevel::Lenient)
        || !matches!(act, QueryAct::Describe | QueryAct::Meta)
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
    if let Some(receipt) = reuse.filter(|receipt| receipt_matches(prepared, receipt)) {
        return Ok(receipt.clone());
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
    Ok(attempt.report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lenient_descriptive_and_meta_queries_skip_the_semantic_provider() {
        assert!(!should_verify_semantically(VerificationLevel::Lenient, QueryAct::Describe));
        assert!(!should_verify_semantically(VerificationLevel::Lenient, QueryAct::Meta));
        assert!(should_verify_semantically(VerificationLevel::Lenient, QueryAct::ConfigureHow));
        assert!(should_verify_semantically(VerificationLevel::Lenient, QueryAct::Enumerate));
        assert!(should_verify_semantically(VerificationLevel::Moderate, QueryAct::Describe));
        assert!(should_verify_semantically(VerificationLevel::Strict, QueryAct::Meta));
    }
}
