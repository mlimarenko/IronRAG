use super::*;

use crate::domains::query_ir::EvidenceNeed;

fn verification_with_evidence_need(
    evidence_need: EvidenceNeed,
    answer: &str,
    chunks: &[RuntimeMatchedChunk],
) -> RuntimeAnswerVerification {
    verify_answer_against_authoritative_evidence(AnswerVerificationRequest {
        question: "Is the rollout complete?",
        answer,
        intent_profile: &QueryIntentProfile { evidence_need, ..QueryIntentProfile::default() },
        evidence: &empty_authoritative_evidence(),
        chunks,
        assistant_grounding: &AssistantGroundingEvidence::default(),
    })
}

#[test]
fn completion_need_without_dated_chunk_blocks_factual_readiness() {
    use crate::domains::{
        query::QueryAnswerDisposition,
        query_ir::{QueryLanguage, VerificationLevel},
    };
    use crate::services::query::execution::verification_policy::{
        AnswerVisibilityKind, finalize_answer_visibility,
    };

    let answer = "Deployment plan for the connector.";
    let chunks = vec![runtime_chunk(answer)];
    let verification = verification_with_evidence_need(EvidenceNeed::Completion, answer, &chunks);

    assert!(
        verification.warnings.iter().any(|warning| warning.code == "evidence_need_unmet"),
        "{:?}",
        verification.warnings
    );
    assert_ne!(verification.state, QueryVerificationState::Verified);

    let finalized = finalize_answer_visibility(
        VerificationLevel::Moderate,
        verification.state,
        &verification.warnings,
        QueryLanguage::En,
        answer,
        AnswerVisibilityKind::FactualCandidate,
    );
    assert_eq!(finalized.disposition, QueryAnswerDisposition::NonTerminal);
}

#[test]
fn completion_and_current_state_dated_chunks_require_semantic_confirmation() {
    use crate::domains::{
        query::QueryAnswerDisposition,
        query_ir::{QueryLanguage, VerificationLevel},
    };
    use crate::services::query::execution::semantic_verification::{
        AuthorizedSemanticSource, SemanticOutputStatus, StructuredSemanticOutput,
        apply_semantic_report, prepare,
    };
    use crate::services::query::execution::verification_policy::{
        AnswerVisibilityKind, finalize_answer_visibility,
    };
    use ironrag_contracts::assistant::semantic_verification::{
        SEMANTIC_VERIFICATION_PROTOCOL_VERSION, SemanticSourceLocator,
    };
    use serde_json::json;

    let build_report = |question: &str,
                        answer: &str,
                        source: &str,
                        support: &str,
                        completeness: &str| {
        let prepared = prepare(
            question,
            answer,
            vec![AuthorizedSemanticSource {
                document_id: Uuid::from_u128(11),
                document_revision_id: Uuid::from_u128(12),
                locator: SemanticSourceLocator::Chunk { chunk_id: Uuid::from_u128(13) },
                text: source.into(),
                complete_document: None,
            }],
        )
        .expect("prepare semantic verification");
        let passage = &prepared.passages()[0];
        let units = prepared
            .units()
            .iter()
            .map(|unit| {
                json!({
                    "unitId": unit.unit_id,
                    "support": support,
                    "assertsDocumentAbsence": false,
                    "evidence": [{"passageId": &passage.handle}],
                    "mustPreservePassages": []
                })
            })
            .collect::<Vec<_>>();
        let caveats = if completeness == "missing_essential_caveats" {
            json!([{"description": "Source describes a plan, not completed delivery.", "evidence": [{"passageId": &passage.handle}]}])
        } else {
            json!([])
        };
        let raw = json!({
            "protocolVersion": SEMANTIC_VERIFICATION_PROTOCOL_VERSION,
            "questionSha256": prepared.question_sha256(),
            "checkedAnswerSha256": prepared.answer_sha256(),
            "evidenceManifestSha256": prepared.manifest_sha256(),
            "units": units,
            "completeness": completeness,
            "missingCaveats": caveats,
            "responseClassification": "factual_answer"
        })
        .to_string();
        prepared
            .parse_response(
                StructuredSemanticOutput {
                    json: &raw,
                    status: SemanticOutputStatus::Complete,
                    output_tokens: Some(80),
                },
                2,
                None,
            )
            .expect("parse semantic report")
    };

    // A bare ISO date in a dated plan must NOT reach Verified/FactualReady deterministically.
    for need in [EvidenceNeed::Completion, EvidenceNeed::CurrentState] {
        let plan = "Deployment plan scheduled for 2026-05-01.";
        let chunks = vec![runtime_chunk(plan)];
        let mut verification = verification_with_evidence_need(need, plan, &chunks);
        assert!(verification.warnings.iter().all(|warning| warning.code != "evidence_need_unmet"));
        assert!(
            verification
                .warnings
                .iter()
                .any(|warning| warning.code == "semantic_evidence_need_unverified"),
            "{:?}",
            verification.warnings
        );
        assert_ne!(verification.state, QueryVerificationState::Verified);
        let deterministic = finalize_answer_visibility(
            VerificationLevel::Moderate,
            verification.state,
            &verification.warnings,
            QueryLanguage::En,
            plan,
            AnswerVisibilityKind::FactualCandidate,
        );
        assert_eq!(deterministic.disposition, QueryAnswerDisposition::NonTerminal);

        // When semantic verification rejects the dated plan as missing completion proof, stay blocked.
        apply_semantic_report(
            &mut verification,
            build_report(
                "Is the rollout complete?",
                plan,
                plan,
                "supported",
                "missing_essential_caveats",
            ),
        );
        assert_eq!(verification.state, QueryVerificationState::PartiallySupported);
        let still_blocked = finalize_answer_visibility(
            VerificationLevel::Moderate,
            verification.state,
            &verification.warnings,
            QueryLanguage::En,
            plan,
            AnswerVisibilityKind::FactualCandidate,
        );
        assert_eq!(still_blocked.disposition, QueryAnswerDisposition::NonTerminal);
    }

    // When semantic verification confirms a dated completion record, readiness is restored.
    let confirmed = "The rollout was completed on 2026-05-12.";
    let chunks = vec![runtime_chunk(confirmed)];
    let mut verification =
        verification_with_evidence_need(EvidenceNeed::Completion, confirmed, &chunks);
    apply_semantic_report(
        &mut verification,
        build_report("Is the rollout complete?", confirmed, confirmed, "supported", "complete"),
    );
    assert_eq!(verification.state, QueryVerificationState::Verified);
    assert!(
        verification
            .warnings
            .iter()
            .all(|warning| warning.code != "semantic_evidence_need_unverified")
    );
    let ready = finalize_answer_visibility(
        VerificationLevel::Moderate,
        verification.state,
        &verification.warnings,
        QueryLanguage::En,
        confirmed,
        AnswerVisibilityKind::FactualCandidate,
    );
    assert_eq!(ready.disposition, QueryAnswerDisposition::FactualReady);

    // Formal missing-date `evidence_need_unmet` cannot be overridden by semantic verification.
    let undated = "Deployment plan for the connector.";
    let undated_chunks = vec![runtime_chunk(undated)];
    let mut missing_date =
        verification_with_evidence_need(EvidenceNeed::Completion, undated, &undated_chunks);
    apply_semantic_report(
        &mut missing_date,
        build_report("Is the rollout complete?", undated, undated, "supported", "complete"),
    );
    assert_ne!(missing_date.state, QueryVerificationState::Verified);
    assert!(missing_date.warnings.iter().any(|warning| warning.code == "evidence_need_unmet"));

    // Structural Date need with an explicit date remains deterministically verifiable.
    let dated = "The rollout date is 2026-05-12.";
    let dated_chunks = vec![runtime_chunk(dated)];
    let date_verification =
        verification_with_evidence_need(EvidenceNeed::Date, dated, &dated_chunks);
    assert_eq!(date_verification.state, QueryVerificationState::Verified);
    let date_finalized = finalize_answer_visibility(
        VerificationLevel::Moderate,
        date_verification.state,
        &date_verification.warnings,
        QueryLanguage::En,
        dated,
        AnswerVisibilityKind::FactualCandidate,
    );
    assert_eq!(date_finalized.disposition, QueryAnswerDisposition::FactualReady);
}

#[test]
fn utc_record_header_does_not_add_a_second_date_to_a_local_timestamp() {
    let mut chunk = runtime_chunk(
        "[unit_ordinal=0 occurred_at=2026-03-07T19:00:00Z] fields: timestamp=2026-03-08T00:00:00+05:00; event=Start",
    );
    chunk.chunk_kind = Some("source_unit".into());
    let ambiguous = |chunk: &RuntimeMatchedChunk| {
        verification_with_evidence_need(EvidenceNeed::Date, "Start", std::slice::from_ref(chunk))
            .warnings
            .iter()
            .any(|w| w.code == "evidence_temporal_ambiguity")
    };
    assert!(!ambiguous(&chunk));
    chunk.source_text.push_str("; deadline=2026-03-09");
    assert!(ambiguous(&chunk));
    chunk.source_text = "[unit_ordinal=0 occurred_at=2026-03-07T19:00:00Z] fields: timestamp=2026-03-08T00:00:01+05:00".into();
    assert!(ambiguous(&chunk));
}

#[test]
fn two_distinct_dates_in_one_document_report_temporal_ambiguity() {
    let document_id = Uuid::now_v7();
    let chunks = vec![
        runtime_chunk_for_document(document_id, "rollout.md", "Planning started 2026-05-01."),
        runtime_chunk_for_document(document_id, "rollout.md", "Rollout completed 2026-06-01."),
    ];
    let verification = verification_with_evidence_need(
        EvidenceNeed::Completion,
        "Planning started 2026-05-01.",
        &chunks,
    );

    assert!(
        verification.warnings.iter().any(|warning| warning.code == "evidence_temporal_ambiguity"),
        "{:?}",
        verification.warnings
    );
    assert!(
        verification.warnings.iter().all(|warning| warning.code != "evidence_need_unmet"),
        "{:?}",
        verification.warnings
    );
    assert!(
        verification
            .warnings
            .iter()
            .any(|warning| warning.code == "semantic_evidence_need_unverified"),
        "{:?}",
        verification.warnings
    );
    assert_ne!(verification.state, QueryVerificationState::Verified);
}

#[test]
fn untyped_need_reports_no_evidence_warnings() {
    let document_id = Uuid::now_v7();
    let chunks = vec![
        runtime_chunk_for_document(document_id, "rollout.md", "Deployment plan for the connector."),
        runtime_chunk_for_document(document_id, "rollout.md", "Planning started 2026-05-01."),
        runtime_chunk_for_document(document_id, "rollout.md", "Rollout completed 2026-06-01."),
    ];
    let verification =
        verification_with_evidence_need(EvidenceNeed::None, "Deployment plan.", &chunks);

    assert!(
        verification.warnings.iter().all(|warning| {
            warning.code != "evidence_need_unmet" && warning.code != "evidence_temporal_ambiguity"
        }),
        "{:?}",
        verification.warnings
    );
}
