//! Stubbed judgments prove selection, provenance and result plumbing, not truth.
use super::*;
use crate::{
    domains::{
        query::{QueryVerificationState as State, QueryVerificationWarning},
        query_ir::{QueryLanguage, VerificationLevel},
    },
    services::query::execution::{
        types::RuntimeAnswerVerification,
        verification_policy::{AnswerVisibilityKind, finalize_answer_visibility},
    },
};
use ironrag_contracts::assistant::semantic_verification::*;
use serde_json::json;
use std::cell::Cell;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn fixture(
    question: &str,
    answer: &str,
    text: &str,
) -> Result<PreparedSemanticVerification, SemanticPreparationError> {
    prepare(
        question,
        answer,
        vec![AuthorizedSemanticSource {
            document_id: Uuid::from_u128(1),
            document_revision_id: Uuid::from_u128(2),
            locator: SemanticSourceLocator::DocumentSlice { start: 0, end: text.len() },
            text: text.into(),
            complete_document: Some(CompleteDocumentProof {
                canonical_text_sha256: answer_hash(text),
                canonical_utf8_bytes: text.len(),
            }),
        }],
    )
}

fn report(
    prepared: &PreparedSemanticVerification,
    support: &str,
    completeness: &str,
    response: &str,
) -> Result<SemanticVerificationReport, SemanticValidationError> {
    let passage = &prepared.passages()[0];
    let link = json!({"passageId": &passage.handle});
    let links = if support == "no_factual_claims" { json!([]) } else { json!([link.clone()]) };
    let units = prepared.units().iter().map(|unit| json!({"unitId":unit.unit_id,"support":support,"assertsDocumentAbsence":response == "correct_source_bounded_abstention","evidence":links,"mustPreservePassages":[]})).collect::<Vec<_>>();
    let caveats = if completeness == "missing_essential_caveats" {
        json!([{"description":"An essential qualification was omitted.","evidence":[link]}])
    } else {
        json!([])
    };
    let raw = json!({"protocolVersion":SEMANTIC_VERIFICATION_PROTOCOL_VERSION,"questionSha256":prepared.question_sha256(),"checkedAnswerSha256":prepared.answer_sha256(),"evidenceManifestSha256":prepared.manifest_sha256(),"units":units,"completeness":completeness,"missingCaveats":caveats,"responseClassification":response}).to_string();
    prepared.parse_response(
        StructuredSemanticOutput {
            json: &raw,
            status: SemanticOutputStatus::Complete,
            output_tokens: Some(100),
        },
        3,
        Some(Uuid::from_u128(8)),
    )
}

fn formal() -> RuntimeAnswerVerification {
    RuntimeAnswerVerification {
        semantic_verification: None,
        state: State::NotRun,
        warnings: vec![warning("semantic_verification_not_run")],
        unsupported_literals: Vec::new(),
    }
}

fn warning(code: &str) -> QueryVerificationWarning {
    QueryVerificationWarning {
        code: code.into(),
        message: "Typed test warning.".into(),
        related_segment_id: None,
        related_fact_id: None,
    }
}

#[test]
fn complete_abstention_without_document_absence_unit_is_rejected() -> TestResult {
    let prepared = fixture(
        "Who is the approver?",
        "The source does not identify a name. The extension requires approval. The corpus does not name an approver. `source`",
        "The document does not identify a name.",
    )?;
    assert_eq!(prepared.units().len(), 4);
    let passage = &prepared.passages()[0].handle;
    let units: Vec<_> = prepared
        .units()
        .iter()
        .enumerate()
        .map(|(index, unit)| {
            let factual = index < 3;
            json!({
                "unitId": unit.unit_id,
                "support": if factual { "supported" } else { "no_factual_claims" },
                "assertsDocumentAbsence": false,
                "evidence": if factual { json!([{"passageId": passage}]) } else { json!([]) },
                "mustPreservePassages": []
            })
        })
        .collect();
    let raw = json!({
        "protocolVersion": SEMANTIC_VERIFICATION_PROTOCOL_VERSION,
        "questionSha256": prepared.question_sha256(),
        "checkedAnswerSha256": prepared.answer_sha256(),
        "evidenceManifestSha256": prepared.manifest_sha256(),
        "units": units,
        "completeness": "complete",
        "missingCaveats": [],
        "responseClassification": "correct_source_bounded_abstention"
    })
    .to_string();
    let result = prepared.parse_response(
        StructuredSemanticOutput {
            json: &raw,
            status: SemanticOutputStatus::Complete,
            output_tokens: Some(100),
        },
        3,
        None,
    );
    assert!(matches!(result, Err(SemanticValidationError::IncoherentAssessment)));
    Ok(())
}

#[test]
fn selected_window_address_is_structural_not_factual_evidence() -> TestResult {
    use crate::services::query::{
        assistant_grounding::{AssistantGroundingDocumentReference, AssistantGroundingEvidence},
        execution::{
            types::AuthoritativeAnswerEvidence,
            verification::{
                AnswerVerificationRequest, reconcile_checked_evidence,
                verify_answer_against_authoritative_evidence,
            },
        },
        planner::QueryIntentProfile,
    };

    let document = Uuid::parse_str("01a26579-34a6-72f7-b4f1-0b6131cdbf5d")?;
    let revision = Uuid::parse_str("01a26579-34d8-720b-bb93-7e23b24b629c")?;
    let other_document = Uuid::from_u128(3);
    let other_revision = Uuid::from_u128(4);
    let quote =
        "This corpus does not identify a named human approver for Gamma Endpoint retention.";
    let address = format!("{document}@{revision}");
    let answer = format!(
        "The source does not identify a personal name for the human approver. It says Gamma Endpoint retention extensions require Privacy Board approval, and explicitly notes that the corpus does not name a human approver. `{address}` (“{quote}”)"
    );
    let reference = |document_id, revision_id| AssistantGroundingDocumentReference {
        exact_chunk_window: None,
        document_id,
        revision_id: Some(revision_id),
        document_title: String::new(),
        source_uri: None,
        source_access: None,
        slice_start_offset: 0,
        slice_end_offset: quote.len(),
        excerpt: quote.into(),
        rank: 1,
    };
    let grounding = AssistantGroundingEvidence {
        document_references: vec![
            reference(document, revision),
            reference(other_document, other_revision),
        ],
        ..Default::default()
    };
    let evidence = AuthoritativeAnswerEvidence {
        bundle: None,
        chunk_rows: Vec::new(),
        structured_blocks: Vec::new(),
        technical_facts: Vec::new(),
    };
    let intent = QueryIntentProfile { exact_literal_technical: true, ..Default::default() };
    let check = |candidate: &str| {
        verify_answer_against_authoritative_evidence(AnswerVerificationRequest {
            question: "Who is the named human approver?",
            answer: candidate,
            intent_profile: &intent,
            evidence: &evidence,
            chunks: &[],
            assistant_grounding: &grounding,
        })
    };
    let result = check(&answer);
    assert!(!result.unsupported_literals.contains(&address));
    assert_ne!(result.state, State::Verified);
    for (candidate, literal) in [
        (
            answer.replace(&address, &format!("{document}@{other_revision}")),
            format!("{document}@{other_revision}"),
        ),
        (
            answer.replace(&address, &format!("{revision}@{document}")),
            format!("{revision}@{document}"),
        ),
        (format!("{answer}\n```\n{address}\n```"), address.clone()),
        (format!("{answer} The release is `9.9.9`."), "9.9.9".to_string()),
    ] {
        assert!(check(&candidate).unsupported_literals.contains(&literal));
    }
    let false_claim = check(&format!("The approver is Alice. Source: `{address}`."));
    assert_ne!(false_claim.state, State::Verified);
    let mut failed = check(&answer);
    let report = fixture("Who is the named human approver?", &answer, quote)?.failed(
        SemanticFailureCode::InvalidProvenance,
        3,
        Some(Uuid::from_u128(8)),
    );
    reconcile_checked_evidence(
        AnswerVerificationRequest {
            question: "Who is the named human approver?",
            answer: &answer,
            intent_profile: &intent,
            evidence: &evidence,
            chunks: &[],
            assistant_grounding: &grounding,
        },
        &mut failed,
        &report,
    );
    apply_semantic_report(&mut failed, report);
    assert!(!failed.unsupported_literals.contains(&address));
    assert_eq!(failed.state, State::Failed);
    assert!(failed.warnings.iter().any(|w| w.code == "semantic_operational_failure"));
    Ok(())
}

#[test]
fn pinned_source_addresses_are_not_mistaken_for_source_text() -> TestResult {
    use crate::services::query::{
        assistant_grounding::AssistantGroundingEvidence,
        execution::{
            types::AuthoritativeAnswerEvidence,
            verification::{
                AnswerVerificationRequest, reconcile_checked_evidence,
                verify_answer_against_authoritative_evidence,
            },
        },
        planner::QueryIntentProfile,
    };

    let question = "What did the search return?";
    let source = "The search returned one result.";
    let document = Uuid::from_u128(1);
    let revision = Uuid::from_u128(2);
    let unrelated = Uuid::from_u128(3);
    let address = format!("{document}@{revision}");
    let answer = format!("{source} Source: `{address}`.");
    let grounding = AssistantGroundingEvidence {
        verification_corpus: vec![source.into()],
        ..Default::default()
    };
    let evidence = AuthoritativeAnswerEvidence {
        bundle: None,
        chunk_rows: Vec::new(),
        structured_blocks: Vec::new(),
        technical_facts: Vec::new(),
    };
    let intent = QueryIntentProfile { exact_literal_technical: true, ..Default::default() };
    let check =
        |candidate: &str, checked: Option<&SemanticVerificationReport>, blockers: &[&str]| {
            let request = || AnswerVerificationRequest {
                question,
                answer: candidate,
                intent_profile: &intent,
                evidence: &evidence,
                chunks: &[],
                assistant_grounding: &grounding,
            };
            let mut verification = verify_answer_against_authoritative_evidence(request());
            verification.warnings.extend(blockers.iter().map(|code| warning(code)));
            if let Some(checked) = checked {
                reconcile_checked_evidence(request(), &mut verification, checked);
                apply_semantic_report(&mut verification, checked.clone());
            }
            verification
        };

    let receipt =
        report(&fixture(question, &answer, source)?, "supported", "complete", "factual_answer")?;
    assert_eq!(check(&answer, None, &[]).unsupported_literals, [address.clone()]);
    let verified = check(&answer, Some(&receipt), &[]);
    assert!(verified.unsupported_literals.is_empty());
    assert_eq!(verified.state, State::Verified);
    let changed = format!("Earlier, {answer}");
    assert_eq!(check(&changed, Some(&receipt), &[]).unsupported_literals, [address.clone()]);
    for blocker in ["partial_coverage", "enumeration_coverage_partial"] {
        let blocked = check(&answer, Some(&receipt), &[blocker]);
        assert!(blocked.unsupported_literals.is_empty());
        assert!(blocked.warnings.iter().any(|warning| warning.code == blocker));
        let visible = finalize_answer_visibility(
            VerificationLevel::Moderate,
            blocked.state,
            &blocked.warnings,
            QueryLanguage::En,
            &answer,
            AnswerVisibilityKind::FactualCandidate,
        );
        assert_eq!(visible.disposition, crate::domains::query::QueryAnswerDisposition::NonTerminal);
    }

    for (candidate, literal) in [
        (format!("{source} Source: `{document}@{unrelated}`."), format!("{document}@{unrelated}")),
        (format!("{source} Source: `{revision}@{document}`."), format!("{revision}@{document}")),
        (format!("{answer}\n\n```\n{address}\n```"), address.clone()),
        (format!("{answer}\n\nThe account name is `{document}`."), document.to_string()),
        (format!("{answer}\n\nThe release was `9.9.9`."), "9.9.9".to_string()),
    ] {
        let receipt = report(
            &fixture(question, &candidate, source)?,
            "supported",
            "complete",
            "factual_answer",
        )?;
        let verification = check(&candidate, Some(&receipt), &[]);
        assert!(verification.unsupported_literals.contains(&literal), "{candidate}");
        assert_ne!(verification.state, State::Verified, "{candidate}");
    }
    Ok(())
}

#[test]
fn completed_assessments_map_without_conflating_caveats_refusals_or_operations() -> TestResult {
    let prepared = fixture("Q", "A raw candidate.", "A neutral selected source.")?;
    for (support, completeness, response, expected) in [
        ("supported", "complete", "factual_answer", State::Verified),
        ("mixed", "complete", "factual_answer", State::PartiallySupported),
        ("contradicted", "complete", "factual_answer", State::Conflicting),
        ("insufficient_evidence", "undetermined", "factual_answer", State::InsufficientEvidence),
        ("supported", "missing_essential_caveats", "factual_answer", State::PartiallySupported),
        ("supported", "undetermined", "factual_answer", State::PartiallySupported),
        ("no_factual_claims", "undetermined", "false_refusal", State::NotRun),
        ("contradicted", "undetermined", "false_refusal", State::Conflicting),
        ("supported", "complete", "correct_source_bounded_abstention", State::NotRun),
    ] {
        let mut verification = formal();
        apply_semantic_report(
            &mut verification,
            report(&prepared, support, completeness, response)?,
        );
        assert_eq!(verification.state, expected);
        assert_eq!(
            verification.warnings.iter().any(|w| w.code == "semantic_false_refusal"),
            response == "false_refusal"
        );
        assert!(
            !verification
                .warnings
                .iter()
                .any(|warning| warning.code == "semantic_verification_not_run")
        );
    }
    let mut failed = formal();
    failed.warnings.push(warning("semantic_evidence_need_unverified"));
    apply_semantic_report(&mut failed, prepared.failed(SemanticFailureCode::Timeout, 12, None));
    assert_eq!(failed.state, State::Failed);
    assert!(failed.warnings.iter().any(|w| w.code == "semantic_evidence_need_unverified"));
    assert!(failed.warnings.iter().any(|w| w.code == "semantic_operational_failure"));
    assert!(!failed.warnings.iter().any(|w| w.code == "semantic_verification_not_run"));
    assert!(matches!(
        failed.semantic_verification.as_ref().map(|report| &report.outcome),
        Some(SemanticVerificationOutcome::Failed { code: SemanticFailureCode::Timeout })
    ));
    let mut not_run = formal();
    not_run.warnings = vec![warning("semantic_verification_partial")];
    not_run.state = State::Verified;
    apply_semantic_report(
        &mut not_run,
        prepared.not_run(SemanticNotRunReason::UnsupportedStructuredTransport, 0),
    );
    assert_eq!(not_run.state, State::NotRun);
    assert_eq!(not_run.warnings.len(), 1);
    assert_eq!(not_run.warnings[0].code, "semantic_not_run");
    let mut blocked_not_run = formal();
    blocked_not_run.state = State::Verified;
    blocked_not_run.warnings.push(warning("partial_coverage"));
    apply_semantic_report(
        &mut blocked_not_run,
        prepared.not_run(SemanticNotRunReason::BindingUnavailable, 0),
    );
    assert_eq!(blocked_not_run.state, State::PartiallySupported);
    Ok(())
}

#[test]
fn supported_semantics_never_remove_formal_or_coverage_blockers() -> TestResult {
    let prepared = fixture("Q", "A raw candidate.", "A neutral source.")?;
    let completed = report(&prepared, "supported", "complete", "factual_answer")?;
    for code in [
        "unsupported_literal",
        "conflicting_evidence",
        "partial_coverage",
        "enumeration_coverage_partial",
        "variant_coverage_incomplete",
        "no_canonical_evidence",
    ] {
        let mut verification = formal();
        verification.state = State::Verified;
        verification.warnings.push(warning(code));
        apply_semantic_report(&mut verification, completed.clone());
        assert_ne!(verification.state, State::Verified);
        assert!(verification.warnings.iter().any(|warning| warning.code == code));
    }
    let mut verification = formal();
    verification.state = State::Conflicting;
    apply_semantic_report(&mut verification, completed);
    assert_eq!(verification.state, State::Conflicting);
    Ok(())
}

#[test]
fn raw_checked_candidate_is_not_relabelled_as_the_visible_strict_fallback() -> TestResult {
    let raw = "A selected raw candidate.";
    let prepared = fixture("Q", raw, "A selected neutral source.")?;
    let mut verification = formal();
    apply_semantic_report(
        &mut verification,
        report(&prepared, "contradicted", "complete", "factual_answer")?,
    );
    let finalized = finalize_answer_visibility(
        VerificationLevel::Strict,
        verification.state,
        &verification.warnings,
        QueryLanguage::Auto,
        raw,
        AnswerVisibilityKind::FactualCandidate,
    );
    assert_ne!(finalized.visible_answer, raw);
    let mut completed = verification.semantic_verification.take().ok_or("missing report")?;
    bind_visible_answer(&mut completed, &finalized.visible_answer);
    assert_eq!(completed.checked_answer_sha256, answer_hash(raw));
    assert_eq!(
        completed.answer_units.iter().map(|unit| unit.text.as_str()).collect::<String>(),
        raw
    );
    assert_ne!(
        completed.visible_answer_sha256.as_deref(),
        Some(completed.checked_answer_sha256.as_str())
    );
    let stored = attach_semantic_verification(
        json!({"answerDisposition":"safe_fallback"}),
        Some(&completed),
    )?;
    assert_eq!(persisted_semantic_verification(&stored)?, Some(completed));
    Ok(())
}

#[test]
fn historical_absence_is_none_but_corrupt_or_projected_metadata_fails() -> TestResult {
    assert_eq!(persisted_semantic_verification(&json!({}))?, None);
    for malformed in [
        json!(null),
        json!({"projection":"summary","outcome":"completed"}),
        json!({"protocolVersion":1}),
    ] {
        assert!(
            persisted_semantic_verification(&json!({"semanticVerification":malformed})).is_err()
        );
    }
    let prepared = fixture("Q", "A candidate.", "A source.")?;
    let completed = report(&prepared, "supported", "complete", "factual_answer")?;
    let mut stored = attach_semantic_verification(json!({}), Some(&completed))?;
    stored["semanticVerification"]["outcome"]["assessment"]["units"][0]["evidence"][0]["span"]["start"] =
        json!(1);
    assert!(persisted_semantic_verification(&stored).is_err());
    Ok(())
}

#[tokio::test]
async fn selected_dispatch_occurs_once_and_exact_receipt_reuse_does_not_dispatch() -> TestResult {
    let prepared = fixture("Q", "A selected candidate.", "A source.")?;
    let completed = report(&prepared, "supported", "complete", "factual_answer")?;
    let invoked = Cell::new(0);
    let mut calls = Vec::new();
    let mut iterations = Vec::new();
    let fresh = super::orchestration::dispatch_selected(
        &prepared,
        None,
        &mut calls,
        &mut iterations,
        || async {
            invoked.set(invoked.get() + 1);
            Ok(SemanticProviderAttempt {
                report: completed.clone(),
                provider_call: None,
                iteration: None,
                clarification_resolutions: Vec::new(),
                completion_error: None,
            })
        },
    )
    .await?;
    assert_eq!(invoked.get(), 1);
    let reused = super::orchestration::dispatch_selected(
        &prepared,
        Some(&fresh),
        &mut calls,
        &mut iterations,
        || async {
            invoked.set(invoked.get() + 1);
            Ok(SemanticProviderAttempt {
                report: completed.clone(),
                provider_call: None,
                iteration: None,
                clarification_resolutions: Vec::new(),
                completion_error: None,
            })
        },
    )
    .await?;
    assert_eq!(invoked.get(), 1);
    assert_eq!(fresh, reused);
    for changed in [
        fixture("Changed question", "A selected candidate.", "A source.")?,
        fixture("Q", "Changed candidate.", "A source.")?,
        fixture("Q", "A selected candidate.", "Changed source.")?,
    ] {
        assert!(!receipt_matches(&changed, &fresh));
        let changed_report = report(&changed, "supported", "complete", "factual_answer")?;
        super::orchestration::dispatch_selected(
            &changed,
            Some(&fresh),
            &mut calls,
            &mut iterations,
            || async {
                invoked.set(invoked.get() + 1);
                Ok(SemanticProviderAttempt {
                    report: changed_report,
                    provider_call: None,
                    iteration: None,
                    clarification_resolutions: Vec::new(),
                    completion_error: None,
                })
            },
        )
        .await?;
    }
    assert_eq!(invoked.get(), 4);
    Ok(())
}

#[tokio::test]
async fn clarification_input_never_reuses_a_receipt() -> TestResult {
    let prepared = prepare_with_clarifications(
        "Which route should I use?",
        "Use route A.",
        vec![AuthorizedSemanticSource {
            document_id: Uuid::from_u128(1),
            document_revision_id: Uuid::from_u128(2),
            locator: SemanticSourceLocator::DocumentSlice { start: 0, end: 4 },
            text: "Road".into(),
            complete_document: None,
        }],
        vec![SemanticClarification {
            clarification_id: "c0".to_string(),
            child_query_execution_id: Uuid::from_u128(70),
            question: "Which route should I use?".to_string(),
            candidates: vec![SemanticClarificationCandidate {
                candidate_id: "c0_0".to_string(),
                label: "route-a".to_string(),
                kind: "document".to_string(),
            }],
        }],
    )?;
    let reuse = prepared.failed(SemanticFailureCode::ProviderError, 1, None);
    let invoked = Cell::new(0);
    let mut calls = Vec::new();
    let mut iterations = Vec::new();
    let (_, resolutions) = super::orchestration::dispatch_selected_with_clarifications(
        &prepared,
        Some(&reuse),
        &mut calls,
        &mut iterations,
        || async {
            invoked.set(invoked.get() + 1);
            Ok(SemanticProviderAttempt {
                report: reuse.clone(),
                provider_call: None,
                iteration: None,
                clarification_resolutions: Vec::new(),
                completion_error: None,
            })
        },
    )
    .await?;
    assert_eq!(invoked.get(), 1);
    assert!(resolutions.is_empty());
    Ok(())
}

#[tokio::test]
async fn paid_attempt_is_retained_before_completion_failure_is_propagated() -> TestResult {
    use crate::{
        agent_runtime::tasks::query_answer::{QueryProviderCallAttribution, QueryProviderCallKind},
        domains::{ai::AiBindingPurpose, provider_profiles::ProviderModelSelection},
        interfaces::http::router_support::ApiError,
        services::query::llm_context_debug::LlmIterationDebug,
    };
    let prepared = fixture("Q", "A selected candidate.", "A source.")?;
    let usage = json!({"prompt_tokens":10,"completion_tokens":11});
    let call = QueryProviderCallAttribution::try_new(
        Uuid::from_u128(7),
        AiBindingPurpose::QueryAnswer,
        ProviderModelSelection {
            provider_kind: "neutral".into(),
            model_name: "neutral-model".into(),
        },
        QueryProviderCallKind::QueryAnswerSemanticVerification,
    )?
    .record(Uuid::from_u128(8), usage.clone());
    let debug = LlmIterationDebug {
        iteration: 0,
        provider_kind: "neutral".into(),
        model_name: "neutral-model".into(),
        request_messages: Vec::new(),
        response_text: Some("A paid malformed response.".into()),
        response_tool_calls: Vec::new(),
        usage: usage.clone(),
        duration_ms: Some(1),
        child_runtime_execution_ids: Vec::new(),
        child_query_execution_ids: Vec::new(),
    };
    let mut calls = Vec::new();
    let mut iterations = Vec::new();
    let outcome = super::orchestration::dispatch_selected(
        &prepared,
        None,
        &mut calls,
        &mut iterations,
        || async {
            Ok(SemanticProviderAttempt {
                report: prepared.failed(
                    SemanticFailureCode::ProviderError,
                    1,
                    Some(Uuid::from_u128(8)),
                ),
                provider_call: Some(call.clone()),
                iteration: Some(debug),
                clarification_resolutions: Vec::new(),
                completion_error: Some(ApiError::Conflict("completion failed".into())),
            })
        },
    )
    .await;
    assert!(outcome.is_err());
    assert_eq!(calls, vec![call]);
    assert_eq!(iterations[0].usage, usage);
    assert_eq!(iterations[0].response_text.as_deref(), Some("A paid malformed response."));
    assert_eq!(iterations[0].iteration, 1);
    Ok(())
}

#[test]
fn preparation_refusal_remains_empty_unchecked_metadata_after_reload() -> TestResult {
    let error = SemanticPreparationError::AnswerTooLarge(preparation_limit(
        SemanticPreparationBound::AnswerUtf8Bytes,
        MAX_ANSWER_UTF8_BYTES + 1,
    ));
    let mut refused =
        preparation_failure_report("Q", &"x".repeat(MAX_ANSWER_UTF8_BYTES + 1), error, 1);
    bind_visible_answer(&mut refused, "A system fallback.");
    assert!(refused.answer_units.is_empty() && refused.sources.is_empty());
    let stored = attach_semantic_verification(json!({}), Some(&refused))?;
    assert_eq!(persisted_semantic_verification(&stored)?, Some(refused));
    Ok(())
}

#[test]
fn source_admission_rejects_stale_heads_deleted_documents_and_cross_library_rows() -> TestResult {
    use crate::{
        infra::knowledge_rows::{KnowledgeDocumentRow, KnowledgeRevisionRow},
        services::query::provider_billing::QueryProviderExecutionContext,
    };
    let execution = QueryProviderExecutionContext {
        workspace_id: Uuid::from_u128(3),
        library_id: Uuid::from_u128(4),
        query_execution_id: Uuid::from_u128(5),
        runtime_execution_id: Uuid::from_u128(6),
    };
    let document: KnowledgeDocumentRow = serde_json::from_value(json!({
        "document_id":Uuid::from_u128(1),"workspace_id":execution.workspace_id,"library_id":execution.library_id,"external_key":"neutral", "document_state":"active", "readable_revision_id":Uuid::from_u128(2),"created_at":"2026-01-01T00:00:00Z","updated_at":"2026-01-01T00:00:00Z"
    }))?;
    let revision: KnowledgeRevisionRow = serde_json::from_value(json!({
        "revision_id":Uuid::from_u128(2),"document_id":document.document_id,"workspace_id":execution.workspace_id,"library_id":execution.library_id,"revision_number":1,"revision_state":"ready","revision_kind":"upload","mime_type":"text/plain","checksum":"neutral","byte_size":1,"text_state":"ready","vector_state":"ready","graph_state":"ready","text_readable_at":"2026-01-01T00:00:00Z","created_at":"2026-01-01T00:00:00Z"
    }))?;
    assert!(super::evidence::source_scope_matches(execution, &document, &revision));
    let mut stale = document.clone();
    stale.readable_revision_id = Some(Uuid::from_u128(99));
    assert!(!super::evidence::source_scope_matches(execution, &stale, &revision));
    let mut other_library = revision.clone();
    other_library.library_id = Uuid::from_u128(99);
    assert!(!super::evidence::source_scope_matches(execution, &document, &other_library));
    let mut other_workspace = document.clone();
    other_workspace.workspace_id = Uuid::from_u128(99);
    assert!(!super::evidence::source_scope_matches(execution, &other_workspace, &revision));
    let mut deleted = document;
    deleted.deleted_at = Some(ironrag_contracts::Timestamp::now());
    assert!(!super::evidence::source_scope_matches(execution, &deleted, &revision));
    Ok(())
}

#[test]
fn document_character_offsets_are_converted_without_inventing_complete_scope() -> TestResult {
    let prefix = "До.\n";
    let quote = "ёж.";
    let text = format!("{prefix}{quote}\nПосле.");
    let start_chars = prefix.chars().count();
    let end_chars = start_chars + quote.chars().count();
    let (start, end, selected) =
        super::evidence::canonical_document_slice(&text, start_chars, end_chars)?;
    assert_eq!(selected, quote);
    assert_eq!(start, prefix.len());
    assert_eq!(end, prefix.len() + quote.len());
    assert_ne!(end, text.len());
    let (start, end, selected) =
        super::evidence::canonical_document_slice(&text, 0, text.chars().count())?;
    assert_eq!((start, end, selected), (0, text.len(), text.as_str()));
    assert!(super::evidence::canonical_document_slice(&text, 0, usize::MAX).is_err());
    assert!(super::evidence::canonical_document_slice(&text, end_chars, start_chars).is_err());
    Ok(())
}

#[test]
fn selected_rows_do_not_certify_an_aggregate_even_after_a_supported_verdict() -> TestResult {
    use crate::domains::{
        query::QueryAnswerDisposition,
        query_ir::{QueryAct, QueryIR, QueryScope, QueryTargetKind, TemporalConstraint},
    };
    use crate::services::query::execution::{
        table_summary_answer::check_table_aggregate_support,
        types::{RuntimeChunkScoreKind, RuntimeMatchedChunk},
    };
    use crate::shared::extraction::table_summary::{
        build_table_column_summaries, render_table_column_summary,
    };

    let question = "What is the average Stock?";
    let answer = "The average Stock is 13.";
    let summaries = build_table_column_summaries(
        Default::default(),
        &["Stock".into()],
        &[vec!["7".into()], vec!["19".into()]],
    );
    let summary = RuntimeMatchedChunk {
        chunk_id: Uuid::now_v7(),
        document_id: Uuid::now_v7(),
        revision_id: Uuid::now_v7(),
        chunk_index: 3,
        chunk_kind: Some("metadata_block".into()),
        document_label: "Inventory".into(),
        excerpt: String::new(),
        score_kind: RuntimeChunkScoreKind::Relevance,
        score: None,
        source_text: render_table_column_summary(&summaries[0]),
    };
    let row = RuntimeMatchedChunk {
        chunk_id: Uuid::now_v7(),
        chunk_index: 1,
        chunk_kind: Some("table_row".into()),
        source_text: "Row 1 | Stock: 7".into(),
        ..summary.clone()
    };
    let mut ir = QueryIR::test_with_act_scope(QueryAct::RetrieveValue, QueryScope::SingleDocument);
    ir.target_types = vec![QueryTargetKind::TableAverage];
    let check = |ir: &QueryIR, cited: &RuntimeMatchedChunk, expected| -> TestResult {
        let prepared = prepare(
            question,
            answer,
            vec![AuthorizedSemanticSource {
                document_id: cited.document_id,
                document_revision_id: cited.revision_id,
                locator: SemanticSourceLocator::Chunk { chunk_id: cited.chunk_id },
                text: cited.source_text.clone(),
                complete_document: None,
            }],
        )?;
        let mut verification = formal();
        apply_semantic_report(
            &mut verification,
            report(&prepared, "supported", "complete", "factual_answer")?,
        );
        assert_eq!(verification.state, State::Verified);
        check_table_aggregate_support(
            question,
            ir,
            &[row.clone(), summary.clone()],
            &mut verification,
        );
        for level in
            [VerificationLevel::Strict, VerificationLevel::Moderate, VerificationLevel::Lenient]
        {
            let result = finalize_answer_visibility(
                level,
                verification.state,
                &verification.warnings,
                QueryLanguage::En,
                answer,
                AnswerVisibilityKind::FactualCandidate,
            );
            assert_eq!(result.disposition, expected);
            assert_eq!(
                result.visible_answer == answer,
                expected == QueryAnswerDisposition::FactualReady
            );
        }
        Ok(())
    };
    check(&ir, &row, QueryAnswerDisposition::SafeFallback)?;
    check(&ir, &summary, QueryAnswerDisposition::FactualReady)?;
    let stale = RuntimeMatchedChunk { revision_id: Uuid::now_v7(), ..summary.clone() };
    check(&ir, &stale, QueryAnswerDisposition::SafeFallback)?;
    ir.target_types.push(QueryTargetKind::TableFrequency);
    check(&ir, &summary, QueryAnswerDisposition::SafeFallback)?;
    ir.target_types = vec![QueryTargetKind::TableRow];
    check(&ir, &row, QueryAnswerDisposition::FactualReady)?;
    ir.target_types = vec![QueryTargetKind::TableAverage];
    ir.temporal_constraints.push(TemporalConstraint {
        surface: "March".into(),
        start: Some("2026-03-01T00:00:00Z".into()),
        end: Some("2026-04-01T00:00:00Z".into()),
    });
    check(&ir, &summary, QueryAnswerDisposition::SafeFallback)
}

#[test]
fn selected_semantic_chunk_cites_only_its_own_fragment() -> TestResult {
    use crate::infra::knowledge_rows::KnowledgeChunkRow;
    use ironrag_contracts::assistant::semantic_verification::SemanticEvidenceScope;
    let mut row: KnowledgeChunkRow = serde_json::from_value(json!({
        "chunk_id":Uuid::from_u128(1), "workspace_id":Uuid::from_u128(2),
        "library_id":Uuid::from_u128(3), "document_id":Uuid::from_u128(4),
        "revision_id":Uuid::from_u128(5), "chunk_index":0, "chunk_kind":"paragraph",
        "content_text":"An operator may restart the service.",
        "normalized_text":"An operator may restart the service.",
        "window_text":"An operator may restart the service. If confirmation is missing, restart is forbidden.",
        "section_path":["Procedure"], "heading_trail":["Procedure"], "chunk_state":"ready"
    }))?;
    let source = super::evidence::selected_chunk_source(&row);
    let prepared =
        prepare("When is restart allowed?", "Restart requires confirmation.", vec![source])?;
    let sent = prepared.request_json();
    let passages = sent["sources"][0]["passages"].as_array().ok_or("missing passages")?;
    let sent_text: String =
        passages.iter().filter_map(|passage| passage["text"].as_str()).collect();
    // The cited range belongs to this chunk id, which holds only its own text:
    // the containing window is answer context, not this chunk's evidence.
    assert!(sent_text.contains("may restart the service"));
    assert!(!sent_text.contains("restart is forbidden"), "{sent_text}");
    assert_eq!(prepared.sources()[0].scope, SemanticEvidenceScope::SelectedExcerpt);
    row.chunk_kind = Some("table_row".into());
    row.content_text = "LP-080 | 20 GB".into();
    row.normalized_text = "- Plan code: LP-080\n- Export size: 20 GB".into();
    row.window_text = Some("Adjacent unrelated table prose.".into());
    let table = super::evidence::selected_chunk_source(&row);
    let prepared = prepare("What is the export limit?", "The export limit is 20 GB.", vec![table])?;
    assert!(prepared.sources()[0].text.contains("Export size: 20 GB"));
    assert!(!prepared.sources()[0].text.contains("unrelated"));
    assert_eq!(prepared.sources()[0].scope, SemanticEvidenceScope::SelectedExcerpt);
    Ok(())
}

#[test]
fn required_limitation_blocks_paraphrase_and_passes_verbatim_with_exact_visible_bytes() -> TestResult
{
    use crate::domains::query::QueryAnswerDisposition;
    use crate::services::query::execution::answer_pipeline::EXACT_WORDING_OMITTED;

    let question = "Where does the visitor see the operator reply, and is email delivery included?";
    let main_fact = "Ответ сотрудника отображается в том же окне чата на странице.";
    let limitation = "Автоматическая отправка по электронной почте в эту поставку не входит.";
    let peripheral = "Внутренний аудит доступов не меняется.";
    let make_prepared = |answer: &str| {
        prepare(
            question,
            answer,
            vec![
                AuthorizedSemanticSource {
                    document_id: Uuid::from_u128(1),
                    document_revision_id: Uuid::from_u128(2),
                    locator: SemanticSourceLocator::DocumentSlice {
                        start: 0,
                        end: main_fact.len(),
                    },
                    text: main_fact.into(),
                    complete_document: None,
                },
                AuthorizedSemanticSource {
                    document_id: Uuid::from_u128(1),
                    document_revision_id: Uuid::from_u128(2),
                    locator: SemanticSourceLocator::DocumentSlice {
                        start: main_fact.len() + 1,
                        end: main_fact.len() + 1 + limitation.len(),
                    },
                    text: limitation.into(),
                    complete_document: None,
                },
                AuthorizedSemanticSource {
                    document_id: Uuid::from_u128(1),
                    document_revision_id: Uuid::from_u128(2),
                    locator: SemanticSourceLocator::DocumentSlice {
                        start: main_fact.len() + limitation.len() + 2,
                        end: main_fact.len() + limitation.len() + 2 + peripheral.len(),
                    },
                    text: peripheral.into(),
                    complete_document: None,
                },
            ],
        )
    };

    let parse_with_limitation =
        |prepared: &PreparedSemanticVerification| -> Result<SemanticVerificationReport, SemanticValidationError> {
            let main_passage = &prepared.passages()[0];
            let limitation_passage = &prepared.passages()[1];
            let units = prepared
                .units()
                .iter()
                .map(|unit| {
                    json!({
                        "unitId": unit.unit_id,
                        "support": "supported",
                        "assertsDocumentAbsence": false,
                        "evidence": [
                            {"passageId": &main_passage.handle},
                            {"passageId": &limitation_passage.handle}
                        ],
                        "mustPreservePassages": [{"passageId": &limitation_passage.handle}]
                    })
                })
                .collect::<Vec<_>>();
            let raw = json!({
                "protocolVersion": SEMANTIC_VERIFICATION_PROTOCOL_VERSION,
                "questionSha256": prepared.question_sha256(),
                "checkedAnswerSha256": prepared.answer_sha256(),
                "evidenceManifestSha256": prepared.manifest_sha256(),
                "units": units,
                "completeness": "complete",
                "missingCaveats": [],
                "responseClassification": "factual_answer"
            })
            .to_string();
            prepared.parse_response(
                StructuredSemanticOutput {
                    json: &raw,
                    status: SemanticOutputStatus::Complete,
                    output_tokens: Some(120),
                },
                5,
                Some(Uuid::from_u128(41)),
            )
        };

    // Paraphrased answer omits the exact limitation bytes -> downgraded and non-ready.
    let paraphrased = "Ответ сотрудника появляется в том же чате; письма не отправляются.";
    let prepared_paraphrase = make_prepared(paraphrased)?;
    let mut verification = formal();
    apply_semantic_report(&mut verification, parse_with_limitation(&prepared_paraphrase)?);
    append_required_verbatim_warning(&mut verification, paraphrased);
    assert_eq!(verification.state, State::PartiallySupported);
    assert!(verification.warnings.iter().any(|warning| warning.code == EXACT_WORDING_OMITTED));

    let moderate = finalize_answer_visibility(
        VerificationLevel::Moderate,
        verification.state,
        &verification.warnings,
        QueryLanguage::Auto,
        paraphrased,
        AnswerVisibilityKind::FactualCandidate,
    );
    assert_eq!(moderate.disposition, QueryAnswerDisposition::NonTerminal);

    let strict = finalize_answer_visibility(
        VerificationLevel::Strict,
        verification.state,
        &verification.warnings,
        QueryLanguage::Auto,
        paraphrased,
        AnswerVisibilityKind::FactualCandidate,
    );
    assert_eq!(strict.disposition, QueryAnswerDisposition::SafeFallback);
    assert_ne!(strict.visible_answer, paraphrased);
    assert!(!strict.visible_answer.contains("Внутренний аудит доступов"));
    let mut strict_report = verification.semantic_verification.take().ok_or("missing report")?;
    bind_visible_answer(&mut strict_report, &strict.visible_answer);
    assert_ne!(
        strict_report.visible_answer_sha256.as_deref(),
        Some(strict_report.checked_answer_sha256.as_str())
    );

    // Verbatim answer preserves the declared limitation -> Verified + FactualReady with exact bytes.
    let verbatim =
        format!("Ответ сотрудника отображается в том же окне чата на странице. {limitation}");
    let prepared_verbatim = make_prepared(&verbatim)?;
    let mut verification = formal();
    apply_semantic_report(&mut verification, parse_with_limitation(&prepared_verbatim)?);
    append_required_verbatim_warning(&mut verification, &verbatim);
    assert_eq!(verification.state, State::Verified);
    assert!(!verification.warnings.iter().any(|warning| warning.code == EXACT_WORDING_OMITTED));

    let finalized = finalize_answer_visibility(
        VerificationLevel::Moderate,
        verification.state,
        &verification.warnings,
        QueryLanguage::Auto,
        &verbatim,
        AnswerVisibilityKind::FactualCandidate,
    );
    assert_eq!(finalized.disposition, QueryAnswerDisposition::FactualReady);
    assert_eq!(finalized.visible_answer, verbatim);

    let mut ready_report = verification.semantic_verification.take().ok_or("missing report")?;
    bind_visible_answer(&mut ready_report, &finalized.visible_answer);
    assert_eq!(
        ready_report.visible_answer_sha256.as_deref(),
        Some(ready_report.checked_answer_sha256.as_str())
    );
    assert!(!ready_report.required_verbatim.is_empty());
    let stored = attach_semantic_verification(json!({}), Some(&ready_report))?;
    let reloaded = persisted_semantic_verification(&stored)?.ok_or("missing persisted report")?;
    assert_eq!(reloaded.required_verbatim, ready_report.required_verbatim);
    Ok(())
}

#[test]
fn neutral_prose_without_declared_passages_stays_ready_while_missing_caveats_block() -> TestResult {
    use crate::domains::query::QueryAnswerDisposition;
    use crate::services::query::execution::answer_pipeline::EXACT_WORDING_OMITTED;

    let question = "How does the archive job run?";
    let source = "The archive job compacts older partitions nightly, unless the freeze flag is active. Up to 4 batches run per window.";
    let answer = "The archive job compacts older partitions nightly unless the freeze flag is active, running up to 4 batches per window.";

    // Complete neutral prose with no declared mustPreservePassages stays ready without false blocks.
    let prepared = fixture(question, answer, source)?;
    let mut ready = formal();
    apply_semantic_report(
        &mut ready,
        report(&prepared, "supported", "complete", "factual_answer")?,
    );
    append_required_verbatim_warning(&mut ready, answer);
    assert_eq!(ready.state, State::Verified);
    assert!(!ready.warnings.iter().any(|warning| warning.code == EXACT_WORDING_OMITTED));
    assert!(
        ready.semantic_verification.as_ref().is_some_and(|rep| rep.required_verbatim.is_empty())
    );
    let finalized = finalize_answer_visibility(
        VerificationLevel::Moderate,
        ready.state,
        &ready.warnings,
        QueryLanguage::Auto,
        answer,
        AnswerVisibilityKind::FactualCandidate,
    );
    assert_eq!(finalized.disposition, QueryAnswerDisposition::FactualReady);

    // Omitting an essential scope/limit caveat blocks factual readiness via missing_essential_caveats.
    let omitted = "The archive job compacts older partitions nightly.";
    let prepared_omitted = fixture(question, omitted, source)?;
    let mut blocked = formal();
    apply_semantic_report(
        &mut blocked,
        report(&prepared_omitted, "supported", "missing_essential_caveats", "factual_answer")?,
    );
    assert_eq!(blocked.state, State::PartiallySupported);
    assert!(blocked.warnings.iter().any(|warning| warning.code == "semantic_missing_caveat"));
    let finalized_blocked = finalize_answer_visibility(
        VerificationLevel::Moderate,
        blocked.state,
        &blocked.warnings,
        QueryLanguage::Auto,
        omitted,
        AnswerVisibilityKind::FactualCandidate,
    );
    assert_ne!(finalized_blocked.disposition, QueryAnswerDisposition::FactualReady);
    Ok(())
}
