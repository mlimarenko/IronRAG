use super::super::{
    types::RuntimeAnswerVerification,
    verification_policy::verification_warning_blocks_factual_readiness,
};
use crate::domains::query::{QueryVerificationState as State, QueryVerificationWarning};
use ironrag_contracts::assistant::semantic_verification::{
    SemanticClaimSupport as Support, SemanticCompleteness as Completeness, SemanticNotRunReason,
    SemanticResponseClassification as Response, SemanticVerificationOutcome as Outcome,
    SemanticVerificationReport,
};

/// Semantic support may close the formal verifier's semantic limitation, never
/// its literal, conflicting-source, intent or coverage blockers.
pub(crate) fn apply_semantic_report(
    verification: &mut RuntimeAnswerVerification,
    report: SemanticVerificationReport,
) {
    let formal_blocked = has_formal_blocker(verification);
    // A typed outcome supersedes the formal pass's provisional semantic status.
    verification.warnings.retain(|warning| match warning.code.as_str() {
        "semantic_verification_not_run" | "semantic_verification_partial" | "semantic_not_run" => {
            false
        }
        "semantic_evidence_need_unverified" => !matches!(report.outcome, Outcome::Completed { .. }),
        _ => true,
    });
    match &report.outcome {
        Outcome::Completed { assessment } => {
            let (state, warning) = assessment_state(assessment);
            verification.state = preserve_formal_floor(verification, state, formal_blocked);
            if let Some(code) = warning {
                append_warning(verification, code);
            }
            if assessment.response_classification == Response::FalseRefusal {
                append_warning(verification, "semantic_false_refusal");
            }
        }
        Outcome::NotRun { .. } => {
            verification.state = preserve_formal_floor(verification, State::NotRun, formal_blocked);
            append_warning(verification, "semantic_not_run");
        }
        Outcome::Failed { .. } => {
            verification.state = State::Failed;
            append_warning(verification, "semantic_operational_failure");
        }
    }
    verification.semantic_verification = Some(report);
}

fn assessment_state(
    assessment: &ironrag_contracts::assistant::semantic_verification::SemanticAssessment,
) -> (State, Option<&'static str>) {
    match assessment.claim_support {
        Support::Contradicted => (State::Conflicting, Some("semantic_contradiction")),
        Support::InsufficientEvidence => {
            (State::InsufficientEvidence, Some("semantic_unsupported"))
        }
        Support::Mixed => (State::PartiallySupported, Some("semantic_mixed_support")),
        Support::NoFactualClaims => (State::NotRun, Some("semantic_nonfactual_response")),
        Support::Supported
            if assessment.response_classification == Response::CorrectSourceBoundedAbstention =>
        {
            // A source-bounded abstention is the requested behavior, not a
            // verification failure; the body is shown as a system statement.
            (State::NotRun, None)
        }
        Support::Supported if assessment.completeness == Completeness::MissingEssentialCaveats => {
            (State::PartiallySupported, Some("semantic_missing_caveat"))
        }
        Support::Supported if assessment.completeness == Completeness::Undetermined => {
            (State::PartiallySupported, Some("semantic_completeness_undetermined"))
        }
        Support::Supported if assessment.response_classification != Response::FactualAnswer => {
            (State::NotRun, Some("semantic_nonfactual_response"))
        }
        Support::Supported => (State::Verified, None),
    }
}

fn preserve_formal_floor(
    verification: &RuntimeAnswerVerification,
    proposed: State,
    formal_blocked: bool,
) -> State {
    if !formal_blocked || proposed == State::Conflicting {
        return proposed;
    }
    if verification.state == State::Verified {
        if !verification.unsupported_literals.is_empty()
            || verification.warnings.iter().any(|warning| {
                matches!(
                    warning.code.as_str(),
                    "unsupported_literal" | "unsupported_canonical_claim"
                )
            })
        {
            State::InsufficientEvidence
        } else if verification.warnings.iter().any(|warning| warning.code == "conflicting_evidence")
        {
            State::Conflicting
        } else {
            State::PartiallySupported
        }
    } else {
        verification.state
    }
}

pub(crate) fn has_formal_blocker(verification: &RuntimeAnswerVerification) -> bool {
    matches!(verification.state, State::Conflicting | State::Failed | State::InsufficientEvidence)
        || !verification.unsupported_literals.is_empty()
        || verification.warnings.iter().any(|warning| {
            !warning.code.starts_with("semantic_")
                && verification_warning_blocks_factual_readiness(&warning.code)
        })
}

/// A completed semantic judgment may replace the draft with a typed
/// clarification only when insufficient evidence is the sole formal blocker.
/// Failed verification, invalid provenance, literals and non-semantic blockers
/// keep their ordinary refusal path.
pub(crate) fn completed_semantic_insufficient_evidence_only(
    verification: &RuntimeAnswerVerification,
) -> bool {
    matches!(
        verification.semantic_verification.as_ref().map(|report| &report.outcome),
        Some(Outcome::Completed { assessment })
            if assessment.claim_support == Support::InsufficientEvidence
    ) && verification.state == State::InsufficientEvidence
        && verification.unsupported_literals.is_empty()
        && !verification.warnings.iter().any(|warning| {
            !warning.code.starts_with("semantic_")
                && verification_warning_blocks_factual_readiness(&warning.code)
        })
}

/// The same rule for a purely semantic contradiction: `Completed` with
/// `Contradicted` sets `Conflicting`, but a formal conflicting-source warning
/// or literal blocker still keeps the ordinary refusal path.
pub(crate) fn completed_semantic_contradiction_only(
    verification: &RuntimeAnswerVerification,
) -> bool {
    matches!(
        verification.semantic_verification.as_ref().map(|report| &report.outcome),
        Some(Outcome::Completed { assessment })
            if assessment.claim_support == Support::Contradicted
    ) && verification.state == State::Conflicting
        && verification.unsupported_literals.is_empty()
        && !verification.warnings.iter().any(|warning| {
            !warning.code.starts_with("semantic_")
                && verification_warning_blocks_factual_readiness(&warning.code)
        })
}

fn append_warning(verification: &mut RuntimeAnswerVerification, code: &str) {
    if !verification.warnings.iter().any(|warning| warning.code == code) {
        verification.warnings.push(QueryVerificationWarning {
            code: code.into(),
            message: "Semantic verification did not establish a complete factual answer.".into(),
            related_segment_id: None,
            related_fact_id: None,
        });
    }
}

/// Strict visibility otherwise replaces a supported excerpt-only answer with
/// a generic refusal. Never reinterpret a stored receipt or a lenient list.
pub(super) fn preserve_strict_excerpt_answer(report: &mut SemanticVerificationReport) {
    use ironrag_contracts::assistant::semantic_verification::SemanticEvidenceScope;
    let Outcome::Completed { assessment } = &mut report.outcome else { return };
    if assessment.response_classification == Response::FactualAnswer
        && assessment.claim_support == Support::Supported
        && assessment.completeness == Completeness::Undetermined
        && report
            .sources
            .iter()
            .all(|source| source.scope == SemanticEvidenceScope::SelectedExcerpt)
        && assessment.units.iter().all(|unit| {
            !unit.asserts_document_absence
                && unit.word_count_claims.is_empty()
                && unit.word_document_count_claims.is_empty()
        })
    {
        assessment.response_classification = Response::CorrectSourceBoundedAbstention;
    }
}

pub(crate) fn is_bounded_abstention(report: &SemanticVerificationReport) -> bool {
    matches!(&report.outcome, Outcome::Completed { assessment } if assessment.response_classification == Response::CorrectSourceBoundedAbstention)
}

pub(crate) fn bind_visible_answer(report: &mut SemanticVerificationReport, visible: &str) {
    report.visible_answer_sha256 = Some(super::preparation::sha256(visible.as_bytes()));
}

pub(crate) fn append_required_verbatim_warning(
    verification: &mut RuntimeAnswerVerification,
    answer: &str,
) {
    let Some(report) = &mut verification.semantic_verification else {
        return;
    };
    let message = match super::validate_verbatim_passages(
        &report.sources,
        &report.required_verbatim,
    ) {
        Ok(required) if required.iter().all(|&span| answer.contains(span)) => return,
        Ok(_) => "The answer omitted a required verbatim source passage.",
        Err(_) => {
            // An invalid set cannot be exported or retained as checked provenance.
            report.required_verbatim.clear();
            "The required verbatim passages exceeded their budget or no longer matched the evidence."
        }
    };
    let code = super::super::answer_pipeline::EXACT_WORDING_OMITTED;
    if !verification.warnings.iter().any(|warning| warning.code == code) {
        verification.warnings.push(QueryVerificationWarning {
            code: code.into(),
            message: message.into(),
            related_segment_id: None,
            related_fact_id: None,
        });
    }
    if verification.state == State::Verified {
        verification.state = State::PartiallySupported;
    }
}

pub(crate) fn nonfactual_report(question: &str, answer: &str) -> SemanticVerificationReport {
    let mut report = super::preparation_failure_report(
        question,
        answer,
        super::SemanticPreparationError::NoEvidence,
        0,
    );
    report.outcome = Outcome::NotRun { reason: SemanticNotRunReason::NonFactualResponse };
    bind_visible_answer(&mut report, answer);
    report
}

pub(crate) fn receipt_matches(
    prepared: &super::PreparedSemanticVerification,
    report: &SemanticVerificationReport,
) -> bool {
    report.protocol_version == ironrag_contracts::assistant::semantic_verification::SEMANTIC_VERIFICATION_PROTOCOL_VERSION
        && report.question_sha256 == prepared.question_sha256()
        && report.checked_answer_sha256 == prepared.answer_sha256()
        && report.evidence_manifest_sha256 == prepared.manifest_sha256()
        && report.answer_units == prepared.units()
        && report.sources == prepared.sources()
        && report.word_counts == prepared.word_counts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_bounded_abstention_is_not_a_verification_failure() {
        let assessment = ironrag_contracts::assistant::semantic_verification::SemanticAssessment {
            claim_support: Support::Supported,
            units: Vec::new(),
            missing_caveats: Vec::new(),
            completeness: Completeness::Undetermined,
            response_classification: Response::CorrectSourceBoundedAbstention,
        };
        assert_eq!(assessment_state(&assessment), (State::NotRun, None));
    }
}
