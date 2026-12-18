//! Neutral protocol fixtures: mock judgments prove validation, not semantic truth.

use ironrag_contracts::assistant::semantic_verification::{
    SemanticAssessment, SemanticClaimSupport, SemanticCompleteness, SemanticEvidenceLink,
    SemanticEvidenceScope, SemanticFailureCode, SemanticNotRunReason, SemanticPreparationLimit,
    SemanticResponseClassification, SemanticSourceLocator, SemanticUnitVerdict,
    SemanticVerificationOutcome,
};
use serde_json::{Value, json};
use uuid::Uuid;

use super::*;

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn completed_response_cannot_be_replayed_across_questions() -> TestResult {
    let evidence = source("A neutral source with a stated prerequisite.");
    let first =
        prepare("What is the prerequisite?", "A candidate answer.", vec![evidence.clone()])?;
    let second = prepare("What essential caveat applies?", "A candidate answer.", vec![evidence])?;
    assert_eq!(first.answer_sha256(), second.answer_sha256());
    assert_eq!(first.manifest_sha256(), second.manifest_sha256());
    assert_ne!(first.question_sha256(), second.question_sha256());
    assert_eq!(first.request_json()["questionSha256"], first.question_sha256());
    let completed = response(&first);
    assert_eq!(parse(&first, &completed)?.question_sha256, first.question_sha256());
    assert_eq!(parse(&second, &completed).err(), Some(SemanticValidationError::IdentityMismatch));
    Ok(())
}

fn source(text: &str) -> AuthorizedSemanticSource {
    AuthorizedSemanticSource {
        document_id: Uuid::from_u128(1),
        document_revision_id: Uuid::from_u128(2),
        locator: SemanticSourceLocator::DocumentSlice { start: 0, end: text.len() },
        text: text.into(),
        complete_document: None,
    }
}

fn complete_source(text: &str) -> AuthorizedSemanticSource {
    AuthorizedSemanticSource {
        complete_document: Some(CompleteDocumentProof {
            canonical_text_sha256: preparation::sha256(text.as_bytes()),
            canonical_utf8_bytes: text.len(),
        }),
        ..source(text)
    }
}

fn prepared(answer: &str) -> Result<PreparedSemanticVerification, SemanticPreparationError> {
    prepare(
        "What does the selected source establish?",
        answer,
        vec![source("The interval is ten seconds. Keep the guard enabled. café.")],
    )
}

fn passage(input: &PreparedSemanticVerification) -> Value {
    json!({"passageId": input.passages()[0].handle})
}

fn response(input: &PreparedSemanticVerification) -> Value {
    let units: Vec<_> = input.units().iter().map(|unit| json!({
        "unitId":unit.unit_id,"support":"supported","assertsDocumentAbsence":false,"evidence":[passage(input)],"mustPreservePassages":[]
    })).collect();
    json!({
        "protocolVersion":1,"questionSha256":input.question_sha256(),"checkedAnswerSha256":input.answer_sha256(),"evidenceManifestSha256":input.manifest_sha256(),
        "units":units,"completeness":"complete","missingCaveats":[],"responseClassification":"factual_answer"
    })
}

fn parse(
    input: &PreparedSemanticVerification,
    value: &Value,
) -> Result<
    ironrag_contracts::assistant::semantic_verification::SemanticVerificationReport,
    SemanticValidationError,
> {
    input.parse_response(
        StructuredSemanticOutput {
            json: &value.to_string(),
            status: SemanticOutputStatus::Complete,
            output_tokens: Some(200),
        },
        11,
        Some(Uuid::from_u128(9)),
    )
}

#[test]
fn request_schema_binds_identifiers_and_server_rejects_invalid_coverage() -> TestResult {
    let input = prepared("First assertion. Second assertion.")?;
    let other = prepared("A different assertion.")?;
    let schema = response_json_schema(&input);
    let variants = schema["properties"]["units"]["items"]["anyOf"].as_array().unwrap();
    assert_eq!(variants.len(), 2);
    let factual = &variants[0]["properties"];
    let ungrounded = &variants[1]["properties"];
    assert_eq!(factual["support"]["enum"], json!(["supported", "contradicted", "mixed"]));
    assert_eq!(factual["evidence"]["minItems"], 1);
    assert_eq!(
        ungrounded["support"]["enum"],
        json!(["insufficient_evidence", "no_factual_claims"])
    );
    assert_eq!(ungrounded["evidence"]["minItems"], 0);
    assert_eq!(factual["unitId"], ungrounded["unitId"]);
    let ids = factual["unitId"]["enum"].as_array().unwrap();
    assert_eq!(ids.len(), input.units().len());
    for unit in input.units() {
        assert!(ids.contains(&json!(unit.unit_id)));
    }
    let mut typo = input.units()[0].unit_id.clone();
    typo.pop();
    assert!(!ids.contains(&json!(typo)));
    assert!(!ids.contains(&json!(other.units()[0].unit_id)));
    let handles =
        schema["$defs"]["passageRef"]["properties"]["passageId"]["enum"].as_array().unwrap();
    assert_eq!(factual["evidence"]["items"]["$ref"], json!("#/$defs/passageRef"));
    assert_eq!(factual["mustPreservePassages"]["items"]["$ref"], json!("#/$defs/passageRef"));
    assert_eq!(
        schema["properties"]["missingCaveats"]["items"]["properties"]["evidence"]["items"]["$ref"],
        json!("#/$defs/passageRef")
    );
    assert!(handles.contains(&json!(input.passages()[0].handle)));
    assert!(!handles.contains(&json!("foreign-passage")));
    for (field, expected) in [
        ("questionSha256", input.question_sha256()),
        ("checkedAnswerSha256", input.answer_sha256()),
        ("evidenceManifestSha256", input.manifest_sha256()),
    ] {
        assert_eq!(schema["properties"][field]["enum"], json!([expected]));
    }
    let valid = response(&input);
    assert!(parse(&input, &valid).is_ok());
    for invalid in [typo, other.units()[0].unit_id.clone(), input.units()[1].unit_id.clone()] {
        let mut value = valid.clone();
        value["units"][0]["unitId"] = json!(invalid);
        assert_eq!(parse(&input, &value).err(), Some(SemanticValidationError::InvalidUnitCoverage));
    }
    let mut missing = valid.clone();
    missing["units"].as_array_mut().unwrap().pop();
    assert_eq!(parse(&input, &missing).err(), Some(SemanticValidationError::InvalidUnitCoverage));
    let mut foreign_passage = valid.clone();
    foreign_passage["units"][0]["evidence"][0]["passageId"] = json!("foreign-passage");
    assert_eq!(
        parse(&input, &foreign_passage).err(),
        Some(SemanticValidationError::UnknownPassage)
    );
    Ok(())
}

#[test]
fn preparation_units_exhaust_exact_utf8_answer_and_stable_ids() -> TestResult {
    let answer = "\n\nFirst assertion.\n\n  \nDeuxième assertion.\n\n";
    let input = prepared(answer)?;
    assert_eq!(input.units().len(), 2);
    assert_eq!(input.units().iter().map(|unit| unit.text.as_str()).collect::<String>(), answer);
    let mut end = 0;
    for unit in input.units() {
        assert_eq!(unit.span.start, end);
        assert_eq!(answer.get(unit.span.start..unit.span.end), Some(unit.text.as_str()));
        assert!(!unit.text.trim().is_empty());
        end = unit.span.end;
    }
    assert_eq!(end, answer.len());
    assert_eq!(input.units(), prepared(answer)?.units());
    assert_ne!(input.answer_sha256(), prepared(&format!("{answer} "))?.answer_sha256());
    Ok(())
}

#[test]
fn sentence_level_units_isolate_each_assertion() -> TestResult {
    let answer = "Deadline is 90 seconds. Restart is forbidden. The orchestrator keeps confirmations in distributed memory.";
    let input = prepared(answer)?;
    assert_eq!(input.units().len(), 3);
    assert_eq!(input.units().iter().map(|unit| unit.text.as_str()).collect::<String>(), answer);
    assert!(input.units()[2].text.contains("distributed memory"));
    Ok(())
}

#[test]
fn quoted_sentence_and_trailing_citation_stay_in_one_unit() -> TestResult {
    let answer = "RAMP: HB-390; DOCK: VK-118. The document text reads “RAMP: HB-390” and “DOCK: VK-118.” (`019f8aa9-27cc-7583-8c6d-d4c6dd4a5aa0@01a28438-f8b5-756a-a721-54284f384f81`)";
    let input = prepared(answer)?;
    assert_eq!(input.units().len(), 2);
    assert_eq!(input.units().iter().map(|unit| unit.text.as_str()).collect::<String>(), answer);
    assert!(input.units()[1].text.contains("DOCK: VK-118.” (`019f8aa9"));
    Ok(())
}

#[test]
fn decimal_measurements_do_not_create_orphan_answer_units() -> TestResult {
    let answer = "Живая проверка заняла 28.6 с. Предел остался 120 с.";
    let input = prepared(answer)?;
    assert_eq!(input.units().len(), 2);
    assert!(input.units()[0].text.contains("28.6 с"));
    assert!(input.units().iter().all(|unit| !unit.text.trim_start().starts_with("6 ")));
    Ok(())
}

#[test]
fn empty_authorized_source_is_ignored_not_a_provenance_failure() -> TestResult {
    let valid = source("The marker is amber.");
    let empty = AuthorizedSemanticSource { text: "   ".into(), ..source("x") };
    let prepared = prepare("Q", "The marker is amber.", vec![empty, valid])?;
    assert_eq!(prepared.sources().len(), 1);
    Ok(())
}

#[test]
fn all_empty_authorized_sources_are_no_evidence() -> TestResult {
    let empty = AuthorizedSemanticSource { text: "   ".into(), ..source("x") };
    assert!(matches!(
        prepare("Q", "A", vec![empty]).err(),
        Some(SemanticPreparationError::NoEvidence)
    ));
    Ok(())
}

#[test]
fn preparation_hashes_bind_exact_source_identity_scope_text_and_locator() -> TestResult {
    let text = "A neutral document.";
    let base = source(text);
    let a = prepare("Q", "A", vec![base.clone()])?;
    for other in [
        AuthorizedSemanticSource { document_id: Uuid::from_u128(3), ..base.clone() },
        AuthorizedSemanticSource { document_revision_id: Uuid::from_u128(3), ..base.clone() },
        AuthorizedSemanticSource {
            locator: SemanticSourceLocator::Segment { segment_id: Uuid::from_u128(3) },
            ..base.clone()
        },
        source("A neutral document!"),
        complete_source(text),
    ] {
        assert_ne!(a.manifest_sha256(), prepare("Q", "A", vec![other])?.manifest_sha256());
    }
    let other = source("Different source.");
    assert_eq!(
        prepare("Q", "A", vec![base.clone(), other.clone()])?.manifest_sha256(),
        prepare("Q", "A", vec![other, base.clone()])?.manifest_sha256()
    );
    assert_eq!(
        prepare("Q", "A", vec![base.clone(), base]).err(),
        Some(SemanticPreparationError::DuplicateSource)
    );
    Ok(())
}

#[test]
fn provider_payload_exposes_only_opaque_passage_handles() -> TestResult {
    let input = prepared("The interval is ten seconds.")?;
    let request = input.request_json();
    let supplied = &request["sources"][0];
    assert!(supplied.get("locator").is_none());
    assert!(supplied.get("documentId").is_none());
    assert!(supplied.get("documentRevisionId").is_none());
    // Source text crosses the boundary exactly once, partitioned into passages.
    assert!(supplied.get("text").is_none());
    assert_eq!(supplied["sourceId"], input.sources()[0].source_id);
    assert_eq!(supplied["scope"], "selected_excerpt");
    let passages = supplied["passages"].as_array().ok_or("missing passages")?;
    assert_eq!(passages.len(), input.passages().len());
    let supplied_text: String =
        passages.iter().filter_map(|passage| passage["text"].as_str()).collect();
    assert_eq!(supplied_text, input.sources()[0].text);
    for (passage, prepared) in passages.iter().zip(input.passages()) {
        assert_eq!(passage["passageId"], prepared.handle);
        assert!(passage.get("span").is_none());
        assert!(passage.get("sourceId").is_none());
    }
    assert!(!SYSTEM_PROMPT.is_empty());
    assert!(response_json_schema(&input).is_object());
    Ok(())
}

#[test]
fn complete_document_proof_cannot_promote_excerpt_or_wrong_revision_text() -> TestResult {
    let mut item = complete_source("Full canonical text.");
    let input = prepare("Q", "A", vec![item.clone()])?;
    assert_eq!(input.sources()[0].scope, SemanticEvidenceScope::CompleteDocument);
    item.text = "Full".into();
    item.locator = SemanticSourceLocator::DocumentSlice { start: 0, end: 4 };
    assert_eq!(
        prepare("Q", "A", vec![item]).err(),
        Some(SemanticPreparationError::InvalidCompleteDocumentProof)
    );
    let mut item = complete_source("Canonical");
    item.locator = SemanticSourceLocator::Chunk { chunk_id: Uuid::from_u128(4) };
    assert_eq!(
        prepare("Q", "A", vec![item]).err(),
        Some(SemanticPreparationError::InvalidCompleteDocumentProof)
    );
    let mut item = complete_source("Canonical");
    if let Some(proof) = &mut item.complete_document {
        proof.canonical_utf8_bytes += 1;
    }
    assert_eq!(
        prepare("Q", "A", vec![item]).err(),
        Some(SemanticPreparationError::InvalidCompleteDocumentProof)
    );
    Ok(())
}

#[test]
fn preparation_refuses_independent_size_limits_without_truncation() -> TestResult {
    assert_answer_byte_bound();
    assert_answer_unit_bound();
    assert_evidence_byte_bound();
    assert_source_entry_bound();
    assert_question_byte_bound();
    assert_aggregate_evidence_bound();

    assert_eq!(prepared(&"x".repeat(MAX_ANSWER_UTF8_BYTES))?.units().len(), 1);
    let answer = limit_of(prepared(&"é".repeat(MAX_ANSWER_UTF8_BYTES / 2 + 1)).err());
    assert_eq!(answer.bound, SemanticPreparationBound::AnswerUtf8Bytes);
    assert_eq!(prepared(&"x\n".repeat(MAX_ANSWER_UNITS))?.units().len(), MAX_ANSWER_UNITS);
    assert!(prepare("Q", "A", vec![source(&"x".repeat(MAX_EVIDENCE_UTF8_BYTES))]).is_ok());
    let sources = (0..MAX_SOURCE_ENTRIES).map(|i| source(&format!("entry {i}"))).collect();
    assert_eq!(prepare("Q", "A", sources)?.sources().len(), MAX_SOURCE_ENTRIES);
    Ok(())
}

/// The answer byte bound refuses before any truncation.
fn assert_answer_byte_bound() {
    let answer = limit_of(prepared(&"x".repeat(MAX_ANSWER_UTF8_BYTES + 1)).err());
    assert_eq!(answer.bound, SemanticPreparationBound::AnswerUtf8Bytes);
    assert_eq!(answer.actual, (MAX_ANSWER_UTF8_BYTES + 1) as u64);
    assert_eq!(answer.limit, MAX_ANSWER_UTF8_BYTES as u64);
}

/// The unit count bound reports the configured limit, never a truncated answer.
fn assert_answer_unit_bound() {
    let units = limit_of(prepared(&"x\n".repeat(MAX_ANSWER_UNITS + 1)).err());
    assert_eq!(units.bound, SemanticPreparationBound::AnswerUnits);
    assert_eq!(units.limit, MAX_ANSWER_UNITS as u64);
    assert!(units.actual > units.limit);
}

/// The evidence byte bound refuses one oversized source.
fn assert_evidence_byte_bound() {
    let evidence =
        limit_of(prepare("Q", "A", vec![source(&"x".repeat(MAX_EVIDENCE_UTF8_BYTES + 1))]).err());
    assert_eq!(evidence.bound, SemanticPreparationBound::EvidenceUtf8Bytes);
    assert_eq!(evidence.actual, (MAX_EVIDENCE_UTF8_BYTES + 1) as u64);
    assert_eq!(evidence.limit, MAX_EVIDENCE_UTF8_BYTES as u64);
}

/// The source-entry bound refuses one entry beyond the cap.
fn assert_source_entry_bound() {
    let sources: Vec<_> =
        (0..=MAX_SOURCE_ENTRIES).map(|i| source(&format!("source {i}"))).collect();
    let entries = limit_of(prepare("Q", "A", sources).err());
    assert_eq!(entries.bound, SemanticPreparationBound::SourceEntries);
    assert_eq!(entries.actual, (MAX_SOURCE_ENTRIES + 1) as u64);
    assert_eq!(entries.limit, MAX_SOURCE_ENTRIES as u64);
}

/// The question byte bound refuses an oversized question.
fn assert_question_byte_bound() {
    let question =
        limit_of(prepare(&"q".repeat(MAX_QUESTION_UTF8_BYTES + 1), "A", vec![source("S")]).err());
    assert_eq!(question.bound, SemanticPreparationBound::QuestionUtf8Bytes);
    assert_eq!(question.actual, (MAX_QUESTION_UTF8_BYTES + 1) as u64);
    assert_eq!(question.limit, MAX_QUESTION_UTF8_BYTES as u64);
}

/// Two admissible sources together still obey the aggregate byte bound.
fn assert_aggregate_evidence_bound() {
    let aggregate = limit_of(
        prepare(
            "Q",
            "A",
            vec![
                source(&"x".repeat(MAX_EVIDENCE_UTF8_BYTES / 2 + 1)),
                source(&"y".repeat(MAX_EVIDENCE_UTF8_BYTES / 2 + 1)),
            ],
        )
        .err(),
    );
    assert_eq!(aggregate.bound, SemanticPreparationBound::EvidenceUtf8Bytes);
    assert_eq!(aggregate.limit, MAX_EVIDENCE_UTF8_BYTES as u64);
    assert!(aggregate.actual > aggregate.limit);
}

fn limit_of(error: Option<SemanticPreparationError>) -> SemanticPreparationLimit {
    error.expect("expected a typed limit refusal").limit_measurement().expect("typed measurement")
}

#[test]
fn preparation_rejects_empty_and_invalid_sources() {
    assert_eq!(prepared(" \n").err(), Some(SemanticPreparationError::EmptyAnswer));
    assert_eq!(prepare("Q", "A", vec![]).err(), Some(SemanticPreparationError::NoEvidence));
    // A set with only whitespace-only sources carries no evidence.
    assert_eq!(
        prepare("Q", "A", vec![source(" ")]).err(),
        Some(SemanticPreparationError::NoEvidence)
    );
    // Empty sources are ignored when a valid non-empty source remains.
    let mixed = prepare("Q", "A", vec![source(" "), source("abc")])
        .expect("a valid source must survive empty-source filtering");
    assert_eq!(mixed.sources().len(), 1);
    // Invalid non-empty sources still fail closed.
    let mut item = source("abc");
    item.locator = SemanticSourceLocator::DocumentSlice { start: 4, end: 2 };
    assert_eq!(prepare("Q", "A", vec![item]).err(), Some(SemanticPreparationError::InvalidSource));
    let mut item = source("abc");
    item.document_revision_id = Uuid::nil();
    assert_eq!(prepare("Q", "A", vec![item]).err(), Some(SemanticPreparationError::InvalidSource));
}

#[test]
fn over_limit_sentence_answer_falls_back_to_line_units() -> TestResult {
    let paragraph = "Alpha. Beta. Gamma. Delta. Epsilon. Zeta. Eta. Theta. Iota. Kappa.";
    let answer = format!("{paragraph}\n{paragraph}\n{paragraph}\n{paragraph}\n");
    let input = prepared(&answer)?;
    assert!(
        input.units().len() <= MAX_ANSWER_UNITS,
        "sentence splitting over the cap must fall back to paragraph/line units"
    );
    assert_eq!(input.units().iter().map(|unit| unit.text.as_str()).collect::<String>(), answer);
    Ok(())
}

#[test]
fn supported_report_is_bound_ordered_and_formal_output_neutral() -> TestResult {
    let input = prepared("First assertion.\nSecond assertion.")?;
    let mut value = response(&input);
    value["units"].as_array_mut().ok_or("missing units")?.reverse();
    let report = parse(&input, &value)?;
    assert_eq!(report.checked_answer_sha256, input.answer_sha256());
    assert_eq!(report.visible_answer_sha256, None);
    assert_eq!(report.answer_units, input.units());
    assert_eq!(report.sources, input.sources());
    assert_eq!(report.evidence_manifest_sha256, input.manifest_sha256());
    assert_eq!(report.elapsed_ms, 11);
    assert_eq!(report.provider_call_id, Some(Uuid::from_u128(9)));
    let SemanticVerificationOutcome::Completed { assessment } = report.outcome else {
        return Err("expected completed".into());
    };
    assert_eq!(assessment.claim_support, SemanticClaimSupport::Supported);
    assert_eq!(assessment.units[0].unit_id, input.units()[0].unit_id);
    // A provider cannot smuggle a formal/readiness upgrade into the protocol.
    value["verificationState"] = json!("verified");
    assert_eq!(parse(&input, &value).err(), Some(SemanticValidationError::InvalidJson));
    let mut forged_visible = response(&input);
    forged_visible["visibleAnswerSha256"] = json!("a".repeat(64));
    assert_eq!(parse(&input, &forged_visible).err(), Some(SemanticValidationError::InvalidJson));
    Ok(())
}

#[test]
fn mixed_and_contradicted_unit_support_are_not_aggregated_as_supported() -> TestResult {
    let input = prepared("First assertion.\nSecond assertion.")?;
    let mut value = response(&input);
    value["units"][1]["support"] = json!("insufficient_evidence");
    value["units"][1]["evidence"] = json!([]);
    let SemanticVerificationOutcome::Completed { assessment } = parse(&input, &value)?.outcome
    else {
        return Err("expected completed".into());
    };
    assert_eq!(assessment.claim_support, SemanticClaimSupport::Mixed);
    let mut abstention = value.clone();
    abstention["responseClassification"] = json!("correct_source_bounded_abstention");
    abstention["completeness"] = json!("undetermined");
    assert_eq!(
        parse(&input, &abstention).err(),
        Some(SemanticValidationError::IncoherentAssessment)
    );
    value["units"][1]["support"] = json!("contradicted");
    value["units"][1]["evidence"] = json!([passage(&input)]);
    let SemanticVerificationOutcome::Completed { assessment } = parse(&input, &value)?.outcome
    else {
        return Err("expected completed".into());
    };
    assert_eq!(assessment.claim_support, SemanticClaimSupport::Contradicted);
    let single = prepared("A block with multiple assertions.")?;
    let mut value = response(&single);
    value["units"][0]["support"] = json!("mixed");
    let SemanticVerificationOutcome::Completed { assessment } = parse(&single, &value)?.outcome
    else {
        return Err("expected completed".into());
    };
    assert_eq!(assessment.claim_support, SemanticClaimSupport::Mixed);
    Ok(())
}

#[test]
fn missing_essential_caveat_is_independent_of_supported_claims() -> TestResult {
    let input = prepared("The interval is ten seconds.")?;
    let mut value = response(&input);
    value["completeness"] = json!("missing_essential_caveats");
    assert_eq!(parse(&input, &value).err(), Some(SemanticValidationError::IncoherentAssessment));
    value["missingCaveats"] =
        json!([{"description":"The guard condition was omitted.","evidence":[passage(&input)]}]);
    let SemanticVerificationOutcome::Completed { assessment } = parse(&input, &value)?.outcome
    else {
        return Err("expected completed".into());
    };
    assert_eq!(assessment.claim_support, SemanticClaimSupport::Supported);
    assert_eq!(assessment.completeness, SemanticCompleteness::MissingEssentialCaveats);
    value["completeness"] = json!("complete");
    assert_eq!(parse(&input, &value).err(), Some(SemanticValidationError::IncoherentAssessment));
    Ok(())
}

#[test]
fn correct_bounded_abstention_needs_complete_scope_and_does_not_verify_missing_fact() -> TestResult
{
    let excerpt = prepare(
        "Q",
        "The source does not specify the requested fact.",
        vec![source("A complete neutral text.")],
    )?;
    let full = prepare(
        "Q",
        "The source does not specify the requested fact.",
        vec![complete_source("A complete neutral text.")],
    )?;
    for (input, expected) in
        [(&excerpt, Some(SemanticValidationError::IncompleteDocumentScope)), (&full, None)]
    {
        let mut value = response(input);
        value["units"][0]["assertsDocumentAbsence"] = json!(true);
        value["responseClassification"] = json!("correct_source_bounded_abstention");
        let result = parse(input, &value);
        assert_eq!(result.as_ref().err().copied(), expected);
        if let Ok(report) = result {
            let SemanticVerificationOutcome::Completed { assessment } = report.outcome else {
                return Err("expected completed".into());
            };
            assert_eq!(
                assessment.response_classification,
                SemanticResponseClassification::CorrectSourceBoundedAbstention
            );
        }
    }
    let mut value = response(&full);
    value["responseClassification"] = json!("correct_source_bounded_abstention");
    assert_eq!(parse(&full, &value).err(), Some(SemanticValidationError::IncoherentAssessment));

    // Excerpt-bounded abstention (assertsDocumentAbsence=false, selected_excerpt scope) is coherent
    // and normalizes completeness to undetermined without weakening whole-document absence proofs.
    let mut excerpt_abstention = response(&excerpt);
    excerpt_abstention["units"][0]["assertsDocumentAbsence"] = json!(false);
    excerpt_abstention["completeness"] = json!("undetermined");
    excerpt_abstention["responseClassification"] = json!("correct_source_bounded_abstention");
    let report = parse(&excerpt, &excerpt_abstention)?;
    let SemanticVerificationOutcome::Completed { assessment } = report.outcome else {
        return Err("expected completed".into());
    };
    assert_eq!(
        assessment.response_classification,
        SemanticResponseClassification::CorrectSourceBoundedAbstention
    );
    assert_eq!(assessment.completeness, SemanticCompleteness::Undetermined);

    let mut mislabelled = excerpt_abstention;
    mislabelled["responseClassification"] = json!("factual_answer");
    let mut report = parse(&excerpt, &mislabelled)?;
    policy::preserve_strict_excerpt_answer(&mut report);
    assert!(is_bounded_abstention(&report));

    // A whole-document source keeps the factual label: completeness may be
    // undetermined there without turning the answer into an excerpt abstention.
    let mut complete_document = response(&full);
    complete_document["completeness"] = json!("undetermined");
    complete_document["units"][0]["assertsDocumentAbsence"] = json!(false);
    let mut report = parse(&full, &complete_document)?;
    policy::preserve_strict_excerpt_answer(&mut report);
    let SemanticVerificationOutcome::Completed { assessment } = report.outcome else {
        return Err("expected completed".into());
    };
    assert_eq!(assessment.response_classification, SemanticResponseClassification::FactualAnswer);
    Ok(())
}

#[test]
fn supported_events_with_unknown_coverage_are_not_an_abstention() -> TestResult {
    let input = prepare(
        "Which events happened on this local day?",
        "00:00:00 Seal removed.\n10:06:00 Cart checked.",
        vec![source("00:00:00 Seal removed.\n10:06:00 Cart checked.")],
    )?;
    let mut value = response(&input);
    assert_eq!(input.units().len(), 2);
    value["units"][1]["evidence"][0]["passageId"] = json!(input.passages()[1].handle);
    value["completeness"] = json!("undetermined");
    let report = parse(&input, &value)?;
    let SemanticVerificationOutcome::Completed { assessment } = &report.outcome else {
        return Err("expected completed".into());
    };
    assert_eq!(assessment.response_classification, SemanticResponseClassification::FactualAnswer);
    assert_eq!(assessment.completeness, SemanticCompleteness::Undetermined);
    assert!(!is_bounded_abstention(&report));
    Ok(())
}

#[test]
fn recorded_validation_keeps_the_stored_factual_label() -> TestResult {
    let input = prepare("Q", "A candidate answer.", vec![source("A neutral excerpt.")])?;
    let passage = &input.passages()[0];
    let quote = input.sources()[0]
        .text
        .get(passage.span.start..passage.span.end)
        .ok_or("passage span outside source")?
        .to_owned();
    let mut assessment = SemanticAssessment {
        claim_support: SemanticClaimSupport::Supported,
        units: input
            .units()
            .iter()
            .map(|unit| SemanticUnitVerdict {
                word_count_claims: Vec::new(),
                word_document_count_claims: Vec::new(),
                unit_id: unit.unit_id.clone(),
                support: SemanticClaimSupport::Supported,
                asserts_document_absence: false,
                evidence: vec![SemanticEvidenceLink {
                    source_id: passage.source_id.clone(),
                    quote: quote.clone(),
                    span: passage.span.clone(),
                }],
            })
            .collect(),
        missing_caveats: Vec::new(),
        completeness: SemanticCompleteness::Undetermined,
        response_classification: SemanticResponseClassification::FactualAnswer,
    };
    input.validate_assessment(&mut assessment)?;
    assert_eq!(assessment.response_classification, SemanticResponseClassification::FactualAnswer);
    Ok(())
}

#[test]
fn claimless_false_refusal_is_not_vacuous_factual_success() -> TestResult {
    let input = prepared("I cannot provide a supported answer.")?;
    let mut value = response(&input);
    value["units"][0]["support"] = json!("no_factual_claims");
    value["units"][0]["evidence"] = json!([]);
    value["completeness"] = json!("undetermined");
    assert_eq!(parse(&input, &value).err(), Some(SemanticValidationError::IncoherentAssessment));
    value["responseClassification"] = json!("false_refusal");
    let SemanticVerificationOutcome::Completed { assessment } = parse(&input, &value)?.outcome
    else {
        return Err("expected completed".into());
    };
    assert_eq!(assessment.claim_support, SemanticClaimSupport::NoFactualClaims);
    assert_eq!(assessment.response_classification, SemanticResponseClassification::FalseRefusal);
    value["responseClassification"] = json!("correct_source_bounded_abstention");
    assert_eq!(parse(&input, &value).err(), Some(SemanticValidationError::IncoherentAssessment));
    value["responseClassification"] = json!("false_refusal");
    value["completeness"] = json!("complete");
    let SemanticVerificationOutcome::Completed { assessment } = parse(&input, &value)?.outcome
    else {
        return Err("expected completed".into());
    };
    assert_eq!(assessment.completeness, SemanticCompleteness::Undetermined);
    assert_eq!(assessment.response_classification, SemanticResponseClassification::FalseRefusal);
    Ok(())
}

#[test]
fn refusal_completeness_is_derived_undetermined_by_the_server() -> TestResult {
    let input = prepared("I cannot provide a supported answer.")?;
    let mut value = response(&input);
    value["units"][0]["support"] = json!("no_factual_claims");
    value["units"][0]["evidence"] = json!([]);
    value["responseClassification"] = json!("false_refusal");
    value["completeness"] = json!("complete");
    let SemanticVerificationOutcome::Completed { assessment } = parse(&input, &value)?.outcome
    else {
        return Err("expected completed".into());
    };
    assert_eq!(assessment.completeness, SemanticCompleteness::Undetermined);
    assert_eq!(assessment.response_classification, SemanticResponseClassification::FalseRefusal);
    Ok(())
}

#[test]
fn false_source_absence_can_be_contradicted_by_an_excerpt() -> TestResult {
    let input = prepared("The source does not specify an interval.")?;
    let mut value = response(&input);
    value["units"][0]["support"] = json!("contradicted");
    value["units"][0]["assertsDocumentAbsence"] = json!(true);
    value["responseClassification"] = json!("false_refusal");
    value["completeness"] = json!("undetermined");
    let SemanticVerificationOutcome::Completed { assessment } = parse(&input, &value)?.outcome
    else {
        return Err("expected completed".into());
    };
    assert_eq!(assessment.claim_support, SemanticClaimSupport::Contradicted);
    assert_eq!(assessment.response_classification, SemanticResponseClassification::FalseRefusal);
    Ok(())
}

#[test]
fn forged_and_unknown_passage_handles_and_provider_spans_fail_closed() -> TestResult {
    let input = prepared("A factual block.")?;
    let mut value = response(&input);
    value["units"][0]["evidence"][0]["passageId"] = json!("p_forged");
    assert_eq!(parse(&input, &value).err(), Some(SemanticValidationError::UnknownPassage));
    let mut value = response(&input);
    value["units"][0]["evidence"][0]["passageId"] = json!("");
    assert_eq!(parse(&input, &value).err(), Some(SemanticValidationError::UnknownPassage));
    let text = &input.sources()[0].text;
    for (start, end) in [(0, text.len()), (1, 2), (0, text.len() + 1), (1, 0), (0, 0)] {
        let mut value = response(&input);
        value["units"][0]["evidence"][0]["span"] = json!({"start":start,"end":end});
        assert_eq!(parse(&input, &value).err(), Some(SemanticValidationError::InvalidJson));
    }
    // A literal quote is not an accepted provider input and cannot bypass handles.
    let mut value = response(&input);
    value["units"][0]["evidence"][0]["quote"] = json!("é");
    assert_eq!(parse(&input, &value).err(), Some(SemanticValidationError::InvalidJson));
    let mut value = response(&input);
    value["units"][0]["evidence"][0]["sourceId"] = json!("s_forged");
    assert_eq!(parse(&input, &value).err(), Some(SemanticValidationError::InvalidJson));
    Ok(())
}

#[test]
fn missing_duplicate_unknown_and_empty_unit_coverage_fail_closed() -> TestResult {
    let input = prepared("First.\nSecond.")?;
    let base = response(&input);
    let mut value = base.clone();
    value["units"] = json!([]);
    assert_eq!(parse(&input, &value).err(), Some(SemanticValidationError::InvalidUnitCoverage));
    let mut value = base.clone();
    value["units"] = json!([base["units"][0]]);
    assert_eq!(parse(&input, &value).err(), Some(SemanticValidationError::InvalidUnitCoverage));
    let mut value = base.clone();
    value["units"][1] = base["units"][0].clone();
    assert_eq!(parse(&input, &value).err(), Some(SemanticValidationError::InvalidUnitCoverage));
    let mut value = base;
    value["units"][1]["unitId"] = json!("u_unknown");
    assert_eq!(parse(&input, &value).err(), Some(SemanticValidationError::InvalidUnitCoverage));
    Ok(())
}

#[test]
fn malformed_truncated_duplicate_field_and_wrapped_json_fail_closed() -> TestResult {
    let input = prepared("A fact.")?;
    for raw in [
        "{",
        "null",
        "[]",
        "```json\n{}\n```",
        "{} trailing",
        "{\"protocolVersion\":1,\"protocolVersion\":1}",
    ] {
        assert_eq!(
            input
                .parse_response(
                    StructuredSemanticOutput {
                        json: raw,
                        status: SemanticOutputStatus::Complete,
                        output_tokens: None
                    },
                    1,
                    None
                )
                .err(),
            Some(SemanticValidationError::InvalidJson)
        );
    }
    let value = response(&input).to_string();
    let duplicate_field = value.replacen('{', "{\"protocolVersion\":1,", 1);
    assert_eq!(
        input
            .parse_response(
                StructuredSemanticOutput {
                    json: &duplicate_field,
                    status: SemanticOutputStatus::Complete,
                    output_tokens: None
                },
                1,
                None
            )
            .err(),
        Some(SemanticValidationError::InvalidJson)
    );
    assert_eq!(
        input
            .parse_response(
                StructuredSemanticOutput {
                    json: &value,
                    status: SemanticOutputStatus::Truncated,
                    output_tokens: None
                },
                1,
                None
            )
            .err(),
        Some(SemanticValidationError::Truncated)
    );
    assert_eq!(
        input
            .parse_response(
                StructuredSemanticOutput {
                    json: &value[..value.len() - 1],
                    status: SemanticOutputStatus::Complete,
                    output_tokens: None
                },
                1,
                None
            )
            .err(),
        Some(SemanticValidationError::InvalidJson)
    );
    Ok(())
}

#[test]
fn stale_answer_manifest_protocol_and_forged_authority_fail_closed() -> TestResult {
    let input = prepared("A fact.")?;
    for (field, replacement) in [
        ("questionSha256", json!("c".repeat(64))),
        ("checkedAnswerSha256", json!("a".repeat(64))),
        ("evidenceManifestSha256", json!("b".repeat(64))),
        ("protocolVersion", json!(2)),
    ] {
        let mut value = response(&input);
        value[field] = replacement;
        assert_eq!(parse(&input, &value).err(), Some(SemanticValidationError::IdentityMismatch));
    }
    assert_eq!(
        parse(&prepared("Changed answer.")?, &response(&input)).err(),
        Some(SemanticValidationError::IdentityMismatch)
    );
    let mut old_shape = response(&input);
    old_shape.as_object_mut().ok_or("expected object")?.remove("questionSha256");
    assert_eq!(parse(&input, &old_shape).err(), Some(SemanticValidationError::InvalidJson));
    let mut value = response(&input);
    value["units"][0]["evidence"][0]["documentId"] = json!(Uuid::from_u128(99));
    assert_eq!(parse(&input, &value).err(), Some(SemanticValidationError::InvalidJson));
    for field in ["text", "span"] {
        let mut value = response(&input);
        value["units"][0][field] = json!("forged answer block");
        assert_eq!(parse(&input, &value).err(), Some(SemanticValidationError::InvalidJson));
    }
    Ok(())
}

#[test]
fn output_token_byte_link_and_caveat_caps_are_independent() -> TestResult {
    let input = prepared("A fact.")?;
    let value = response(&input).to_string();
    assert_eq!(
        input
            .parse_response(
                StructuredSemanticOutput {
                    json: &value,
                    status: SemanticOutputStatus::Complete,
                    output_tokens: Some(MAX_OUTPUT_TOKENS + 1)
                },
                1,
                None
            )
            .err(),
        Some(SemanticValidationError::OutputTooLarge)
    );
    let large = format!("{}{}", value, " ".repeat(MAX_OUTPUT_UTF8_BYTES));
    assert_eq!(
        input
            .parse_response(
                StructuredSemanticOutput {
                    json: &large,
                    status: SemanticOutputStatus::Complete,
                    output_tokens: Some(1)
                },
                1,
                None
            )
            .err(),
        Some(SemanticValidationError::OutputTooLarge)
    );
    let mut value = response(&input);
    value["units"][0]["evidence"] = json!(vec![passage(&input); MAX_LINKS_PER_UNIT + 1]);
    assert_eq!(parse(&input, &value).err(), Some(SemanticValidationError::AssessmentTooLarge));
    let mut value = response(&input);
    value["completeness"] = json!("missing_essential_caveats");
    value["missingCaveats"] = json!(vec![
        json!({"description":"A caveat.","evidence":[passage(&input)]});
        MAX_MISSING_CAVEATS + 1
    ]);
    assert_eq!(parse(&input, &value).err(), Some(SemanticValidationError::AssessmentTooLarge));
    value["missingCaveats"] = json!([{"description":"é".repeat(MAX_CAVEAT_UTF8_BYTES / 2 + 1),"evidence":[passage(&input)]}]);
    assert_eq!(parse(&input, &value).err(), Some(SemanticValidationError::AssessmentTooLarge));
    Ok(())
}

#[test]
fn factual_verdicts_and_missing_caveats_require_exact_evidence_links() -> TestResult {
    let input = prepared("A fact.")?;
    for support in ["supported", "mixed", "contradicted"] {
        let mut value = response(&input);
        value["units"][0]["support"] = json!(support);
        value["units"][0]["evidence"] = json!([]);
        assert_eq!(parse(&input, &value).err(), Some(SemanticValidationError::MissingEvidence));
    }
    let mut value = response(&input);
    value["completeness"] = json!("missing_essential_caveats");
    value["missingCaveats"] = json!([{"description":"Omission.","evidence":[]}]);
    assert_eq!(parse(&input, &value).err(), Some(SemanticValidationError::MissingEvidence));
    let schema = response_json_schema(&input);
    let caveat_links = &schema["properties"]["missingCaveats"]["items"]["properties"]["evidence"];
    assert_eq!(caveat_links["minItems"], 1);
    value["missingCaveats"][0]["evidence"] = json!([passage(&input)]);
    assert!(parse(&input, &value).is_ok());
    value["missingCaveats"][0]["evidence"][0]["passageId"] = json!("p_forged");
    assert_eq!(parse(&input, &value).err(), Some(SemanticValidationError::UnknownPassage));
    Ok(())
}

#[test]
fn operational_outcomes_have_no_semantic_assessment() -> TestResult {
    let input = prepared("A fact.")?;
    let not_run = input.not_run(SemanticNotRunReason::UnsupportedStructuredTransport, 0);
    assert!(matches!(not_run.outcome, SemanticVerificationOutcome::NotRun { .. }));
    for code in [
        SemanticFailureCode::Timeout,
        SemanticFailureCode::ProviderRefusal,
        SemanticValidationError::UnknownPassage.failure_code(),
    ] {
        let failed = input.failed(code, 5, Some(Uuid::from_u128(9)));
        assert!(matches!(failed.outcome, SemanticVerificationOutcome::Failed { .. }));
    }
    Ok(())
}

#[test]
fn complete_document_cannot_launder_an_absence_assertion_about_an_excerpt() -> TestResult {
    let input = prepare(
        "Q",
        "Neither source specifies the fact.",
        vec![complete_source("Whole document."), source("An excerpt.")],
    )?;
    let mut value = response(&input);
    let mut links = Vec::new();
    for source in input.sources() {
        let passage = input
            .passages()
            .iter()
            .find(|passage| passage.source_id == source.source_id)
            .ok_or("missing passage for a source")?;
        links.push(json!({"passageId": &passage.handle}));
    }
    value["units"][0]["assertsDocumentAbsence"] = json!(true);
    value["units"][0]["evidence"] = json!(links);
    assert_eq!(parse(&input, &value).err(), Some(SemanticValidationError::IncompleteDocumentScope));
    Ok(())
}

#[test]
fn unsupported_and_claimless_units_preserve_their_distinct_meanings() -> TestResult {
    let input = prepared("An unestablished assertion.")?;
    let mut value = response(&input);
    value["units"][0]["support"] = json!("insufficient_evidence");
    value["units"][0]["evidence"] = json!([]);
    value["completeness"] = json!("undetermined");
    let SemanticVerificationOutcome::Completed { assessment } = parse(&input, &value)?.outcome
    else {
        return Err("expected completed".into());
    };
    assert_eq!(assessment.claim_support, SemanticClaimSupport::InsufficientEvidence);
    value["units"][0]["support"] = json!("no_factual_claims");
    value["responseClassification"] = json!("unresolved_refusal");
    assert!(parse(&input, &value).is_ok());
    value["units"][0]["assertsDocumentAbsence"] = json!(true);
    assert_eq!(parse(&input, &value).err(), Some(SemanticValidationError::IncoherentAssessment));
    value["units"][0]["assertsDocumentAbsence"] = json!(false);
    value["units"][0]["evidence"] = json!([passage(&input)]);
    assert_eq!(parse(&input, &value).err(), Some(SemanticValidationError::IncoherentAssessment));
    Ok(())
}

#[test]
fn correct_bounded_abstention_can_include_supported_context() -> TestResult {
    let input = prepare(
        "Q",
        "The source states a prerequisite.\nIt does not specify an instance identifier.",
        vec![complete_source("A neutral complete document.")],
    )?;
    let mut value = response(&input);
    value["responseClassification"] = json!("correct_source_bounded_abstention");
    value["units"][1]["assertsDocumentAbsence"] = json!(true);
    let SemanticVerificationOutcome::Completed { assessment } = parse(&input, &value)?.outcome
    else {
        return Err("expected completed".into());
    };
    assert_eq!(
        assessment.response_classification,
        SemanticResponseClassification::CorrectSourceBoundedAbstention
    );
    assert_eq!(assessment.units[0].support, SemanticClaimSupport::Supported);
    Ok(())
}

#[test]
fn cyrillic_passages_resolve_to_public_utf8_byte_spans() -> TestResult {
    let prefix = "До: ёж.\n";
    let literal = "Проверка включена.";
    let text = format!("{prefix}{literal}\nПосле.");
    let input = prepare("Какое условие указано?", "Нейтральный ответ.", vec![source(&text)])?;
    let target = input
        .passages()
        .iter()
        .find(|passage| passage.span.start == prefix.len())
        .ok_or("missing passage at the exact byte prefix")?;
    let link = json!({"passageId": &target.handle});
    let mut value = response(&input);
    value["units"][0]["evidence"] = json!([link.clone()]);
    value["completeness"] = json!("missing_essential_caveats");
    value["missingCaveats"] =
        json!([{"description":"An essential condition was omitted.","evidence":[link]}]);
    let SemanticVerificationOutcome::Completed { assessment } = parse(&input, &value)?.outcome
    else {
        return Err("expected completed".into());
    };
    assert_ne!(prefix.len(), prefix.chars().count());
    for resolved in [&assessment.units[0].evidence[0], &assessment.missing_caveats[0].evidence[0]] {
        assert_eq!(resolved.span, target.span);
        assert_eq!(resolved.span.start, prefix.len());
        assert_eq!(text.get(resolved.span.start..resolved.span.end), Some(resolved.quote.as_str()));
        assert!(resolved.quote.starts_with(literal));
    }
    let mut value = response(&input);
    value["units"][0]["evidence"][0]["passageId"] = json!(literal);
    assert_eq!(parse(&input, &value).err(), Some(SemanticValidationError::UnknownPassage));
    Ok(())
}

#[test]
fn repeated_identical_text_gets_distinct_exact_passages_and_handles() -> TestResult {
    let text = "Повтор.\nПовтор.\n";
    let input = prepare("Q", "A candidate answer.", vec![source(text)])?;
    let repeated: Vec<_> = input
        .passages()
        .iter()
        .filter(|passage| text.get(passage.span.start..passage.span.end) == Some("Повтор.\n"))
        .collect();
    assert_eq!(repeated.len(), 2);
    assert_ne!(repeated[0].handle, repeated[1].handle);
    assert_ne!(repeated[0].span, repeated[1].span);
    let links: Vec<_> =
        repeated.iter().map(|passage| json!({"passageId": &passage.handle})).collect();
    let mut value = response(&input);
    value["units"][0]["evidence"] = json!(links);
    let SemanticVerificationOutcome::Completed { assessment } = parse(&input, &value)?.outcome
    else {
        return Err("expected completed".into());
    };
    let evidence = &assessment.units[0].evidence;
    assert_eq!(evidence.len(), 2);
    assert_eq!(evidence[0].quote, evidence[1].quote);
    assert_ne!(evidence[0].span, evidence[1].span);
    let mut duplicate = response(&input);
    duplicate["units"][0]["evidence"] = json!([
        {"passageId": &repeated[0].handle},
        {"passageId": &repeated[0].handle}
    ]);
    assert_eq!(parse(&input, &duplicate).err(), Some(SemanticValidationError::DuplicateEvidence));
    Ok(())
}

#[test]
fn provider_link_spans_and_authoritative_ids_are_rejected_including_caveats() -> TestResult {
    let input = prepared("A factual block.")?;
    for (field, supplied) in [
        ("span", json!({"start":0,"end":input.sources()[0].text.len()})),
        ("documentId", json!(Uuid::from_u128(1))),
        ("chunkId", json!(Uuid::from_u128(3))),
        ("sourceId", json!(input.sources()[0].source_id)),
        ("quote", json!(input.sources()[0].text)),
    ] {
        let mut value = response(&input);
        value["units"][0]["evidence"][0][field] = supplied.clone();
        assert_eq!(parse(&input, &value).err(), Some(SemanticValidationError::InvalidJson));
        let mut value = response(&input);
        value["completeness"] = json!("missing_essential_caveats");
        value["missingCaveats"] = json!([{"description":"Omission.","evidence":[passage(&input)]}]);
        value["missingCaveats"][0]["evidence"][0][field] = supplied;
        assert_eq!(parse(&input, &value).err(), Some(SemanticValidationError::InvalidJson));
    }
    Ok(())
}

#[test]
fn citations_keep_numbered_steps_urls_and_dotted_keys_intact() -> TestResult {
    let text = concat!(
        "1. Open https://docs.example.org/api.json?view=full.\n",
        "  2. Read `service.name` from `~/.app/config.toml`. ",
        "Use 1.5 seconds.\n",
        "3.\nNot part of the marker.",
    );
    let input = prepare("Q", "Read `service.name`.", vec![source(text)])?;
    let passages =
        input.passages().iter().map(|p| text[p.span.start..p.span.end].trim()).collect::<Vec<_>>();
    assert_eq!(
        passages,
        [
            "1. Open https://docs.example.org/api.json?view=full.",
            "2. Read `service.name` from `~/.app/config.toml`.",
            "Use 1.5 seconds.",
            "3.",
            "Not part of the marker.",
        ]
    );
    let report = parse(&input, &response(&input))?;
    let summary = attach_semantic_verification(json!({}), Some(&report))?;
    assert_eq!(persisted_semantic_verification(&summary)?, Some(report));
    Ok(())
}

#[test]
fn passages_partition_each_source_and_stay_bounded() -> TestResult {
    for text in ["a.\n".repeat(400), "日".repeat(200)] {
        let input = prepare("Q", "A candidate answer.", vec![source(&text)])?;
        assert!(input.passages().len() <= MAX_EVIDENCE_PASSAGES);
        let mut rebuilt = String::new();
        let mut handles = std::collections::HashSet::new();
        let mut end = 0;
        for passage in input.passages() {
            assert_eq!(passage.span.start, end);
            assert!(text.is_char_boundary(passage.span.start));
            assert!(text.is_char_boundary(passage.span.end));
            let exact = text
                .get(passage.span.start..passage.span.end)
                .ok_or("passage span is not an exact UTF-8 range")?;
            rebuilt.push_str(exact);
            assert!(handles.insert(passage.handle.clone()));
            end = passage.span.end;
        }
        assert_eq!(rebuilt, text);
        assert_eq!(end, text.len());
    }
    Ok(())
}

#[test]
fn persisted_exact_links_round_trip_and_reject_tampered_spans() -> TestResult {
    let text = "Повтор.\nПовтор.\n";
    let input = prepare("Q", "A candidate answer.", vec![source(text)])?;
    let repeated: Vec<_> = input
        .passages()
        .iter()
        .filter(|passage| text.get(passage.span.start..passage.span.end) == Some("Повтор.\n"))
        .collect();
    assert_eq!(repeated.len(), 2);
    let links: Vec<_> =
        repeated.iter().map(|passage| json!({"passageId": &passage.handle})).collect();
    let mut value = response(&input);
    value["units"][0]["evidence"] = json!(links);
    let report = parse(&input, &value)?;
    let summary = attach_semantic_verification(json!({}), Some(&report))?;
    let restored = persisted_semantic_verification(&summary)?.ok_or("missing persisted report")?;
    assert_eq!(restored, report);
    let SemanticVerificationOutcome::Completed { assessment } = &restored.outcome else {
        return Err("expected completed".into());
    };
    assert_eq!(assessment.units[0].evidence[0].quote, assessment.units[0].evidence[1].quote);
    assert_ne!(assessment.units[0].evidence[0].span, assessment.units[0].evidence[1].span);
    let mut tampered = summary.clone();
    let span = &mut tampered["semanticVerification"]["outcome"]["assessment"]["units"][0]["evidence"]
        [0]["span"];
    let start = span["start"].as_u64().ok_or("missing span start")?;
    span["start"] = json!(start + 1);
    assert!(persisted_semantic_verification(&tampered).is_err());
    // Two links with the same exact coordinates are one citation, not two.
    let mut duplicated = summary.clone();
    let first = duplicated["semanticVerification"]["outcome"]["assessment"]["units"][0]["evidence"]
        [0]
    .clone();
    duplicated["semanticVerification"]["outcome"]["assessment"]["units"][0]["evidence"][1] = first;
    assert!(persisted_semantic_verification(&duplicated).is_err());
    Ok(())
}

#[test]
fn preparation_failure_reports_map_every_error_without_semantic_success() {
    use SemanticPreparationError as Error;
    use SemanticVerificationOutcome::{Failed, NotRun};

    let measured = |bound| preparation_limit(bound, 1);
    let cases = [
        (Error::EmptyAnswer, NotRun { reason: SemanticNotRunReason::EmptyAnswer }),
        (Error::NoEvidence, NotRun { reason: SemanticNotRunReason::NoEvidence }),
        (
            Error::AnswerTooLarge(measured(SemanticPreparationBound::AnswerUtf8Bytes)),
            NotRun { reason: SemanticNotRunReason::InputLimitExceeded },
        ),
        (
            Error::QuestionTooLarge(measured(SemanticPreparationBound::QuestionUtf8Bytes)),
            NotRun { reason: SemanticNotRunReason::InputLimitExceeded },
        ),
        (
            Error::TooManyUnits(measured(SemanticPreparationBound::AnswerUnits)),
            NotRun { reason: SemanticNotRunReason::InputLimitExceeded },
        ),
        (
            Error::TooManySources(measured(SemanticPreparationBound::SourceEntries)),
            NotRun { reason: SemanticNotRunReason::InputLimitExceeded },
        ),
        (
            Error::EvidenceTooLarge(measured(SemanticPreparationBound::EvidenceUtf8Bytes)),
            NotRun { reason: SemanticNotRunReason::InputLimitExceeded },
        ),
        (Error::InvalidSource, Failed { code: SemanticFailureCode::InvalidProvenance }),
        (
            Error::InvalidCompleteDocumentProof,
            Failed { code: SemanticFailureCode::InvalidProvenance },
        ),
        (Error::DuplicateSource, Failed { code: SemanticFailureCode::InvalidProvenance }),
    ];
    let question = " Question: ёж? ";
    let answer = " Raw candidate. ";
    for (error, expected) in cases {
        let report = preparation_failure_report(question, answer, error, 13);
        assert_eq!(report.outcome, expected);
        assert_eq!(report.question_sha256, preparation::sha256(question.as_bytes()));
        assert_eq!(report.checked_answer_sha256, preparation::sha256(answer.as_bytes()));
        assert_eq!(report.evidence_manifest_sha256, preparation::manifest_sha256(&[], &[]));
        assert!(report.answer_units.is_empty());
        assert!(report.sources.is_empty());
        assert_eq!(report.provider_call_id, None);
        assert_eq!(report.visible_answer_sha256, None);
        assert_eq!(report.elapsed_ms, 13);
    }
}

#[test]
fn preparation_failure_reports_do_not_retain_oversized_answers_or_invalid_sources() -> TestResult {
    let question = "A question.";
    let answer = "x".repeat(MAX_ANSWER_UTF8_BYTES + 1);
    let error = prepare(question, &answer, vec![source("A selected source.")])
        .err()
        .ok_or("expected cap refusal")?;
    assert_eq!(
        error.limit_measurement().map(|measurement| measurement.bound),
        Some(SemanticPreparationBound::AnswerUtf8Bytes)
    );
    let report = preparation_failure_report(question, &answer, error, 1);
    assert!(report.answer_units.is_empty());
    assert!(report.sources.is_empty());
    assert_eq!(report.checked_answer_sha256, preparation::sha256(answer.as_bytes()));
    assert!(serde_json::to_string(&report)?.len() < answer.len());

    let mut invalid = complete_source("Canonical text must not become verified evidence.");
    if let Some(proof) = &mut invalid.complete_document {
        proof.canonical_utf8_bytes += 1;
    }
    let error =
        prepare(question, "A candidate.", vec![invalid]).err().ok_or("expected proof refusal")?;
    assert_eq!(error, SemanticPreparationError::InvalidCompleteDocumentProof);
    let report = preparation_failure_report(question, "A candidate.", error, 2);
    assert_eq!(
        report.outcome,
        SemanticVerificationOutcome::Failed { code: SemanticFailureCode::InvalidProvenance }
    );
    assert_eq!(report.evidence_manifest_sha256, preparation::manifest_sha256(&[], &[]));
    assert!(report.answer_units.is_empty());
    assert!(report.sources.is_empty());
    assert_eq!(report.provider_call_id, None);
    Ok(())
}

#[test]
fn declared_verbatim_passage_resolves_exact_multibyte_bytes() -> TestResult {
    let text = "  Доставка образца оплачивается отдельно.\nУпаковка входит в стоимость.";
    let required = "  Доставка образца оплачивается отдельно.\n";
    let input = prepare("Что входит в стоимость?", "Пересказ.", vec![source(text)])?;
    let target = input
        .passages()
        .iter()
        .find(|passage| passage.span.start == 0)
        .ok_or("missing first passage")?;
    assert_eq!(input.request_json()["sources"][0]["passages"][0]["text"], required);
    let handle = json!({"passageId": &target.handle});
    let mut value = response(&input);
    value["units"][0]["evidence"] = json!([handle.clone()]);
    value["units"][0]["mustPreservePassages"] = json!([handle]);
    let report = parse(&input, &value)?;
    let link = &report.required_verbatim[0];
    assert_eq!(validate_verbatim_passages(&report.sources, &report.required_verbatim)?, [required]);
    assert_eq!(input.sources()[0].text.get(link.span.start..link.span.end), Some(required));
    let exact = validate_verbatim_passages(&report.sources, &report.required_verbatim)?;
    assert!(
        !required.trim().contains(exact[0]),
        "left and right margins are part of the declared bytes"
    );
    assert_ne!(link.span.end - link.span.start, required.chars().count());
    Ok(())
}

#[test]
fn report_without_declaration_reads_as_no_verbatim_requirement() -> TestResult {
    let input = prepared("First assertion. Second assertion.")?;
    let report = parse(&input, &response(&input))?;
    assert!(report.required_verbatim.is_empty());
    Ok(())
}

#[test]
fn declared_passage_must_already_be_the_units_evidence() -> TestResult {
    let input = prepared("First assertion. Second assertion.")?;
    let other = input.passages().get(1).ok_or("missing second passage")?;
    let mut value = response(&input);
    value["units"][0]["mustPreservePassages"] = json!([{"passageId": &other.handle}]);
    assert_eq!(parse(&input, &value).err(), Some(SemanticValidationError::InvalidEvidenceLink));
    Ok(())
}

#[test]
fn declared_passage_requires_supported_or_mixed_support() -> TestResult {
    let input = prepared("First assertion. Second assertion.")?;
    let handle = json!({"passageId": &input.passages()[0].handle});
    let mut value = response(&input);
    value["units"][0]["support"] = json!("contradicted");
    value["units"][0]["mustPreservePassages"] = json!([handle]);
    assert_eq!(parse(&input, &value).err(), Some(SemanticValidationError::IncoherentAssessment));
    Ok(())
}

#[test]
fn response_schema_exposes_declared_verbatim_passages() -> TestResult {
    let input = prepared("First assertion. Second assertion.")?;
    let schema = response_json_schema(&input);
    let unit = &schema["properties"]["units"]["items"]["anyOf"][0];
    let property = &unit["properties"]["mustPreservePassages"];
    assert_eq!(property["type"], json!("array"));
    assert_eq!(property["items"]["$ref"], json!("#/$defs/passageRef"));
    let handles = schema["$defs"]["passageRef"]["properties"]["passageId"]["enum"]
        .as_array()
        .ok_or("missing enum")?;
    assert!(handles.contains(&json!(input.passages()[0].handle)));
    assert!(
        unit["required"]
            .as_array()
            .ok_or("missing required")?
            .contains(&json!("mustPreservePassages"))
    );
    Ok(())
}

#[test]
fn fresh_response_without_must_preserve_is_rejected() -> TestResult {
    let input = prepared("First assertion.")?;
    let mut value = response(&input);
    value["units"][0].as_object_mut().ok_or("unit object")?.remove("mustPreservePassages");
    assert_eq!(parse(&input, &value).err(), Some(SemanticValidationError::InvalidJson));
    Ok(())
}

#[test]
fn fresh_passage_declarations_reject_positional_json() -> TestResult {
    let input = prepared("First assertion.")?;
    let mut value = response(&input);
    value["units"][0]["mustPreservePassages"] = json!([[input.passages()[0].handle]]);
    assert_eq!(parse(&input, &value).err(), Some(SemanticValidationError::InvalidJson));

    let mut value = response(&input);
    value["units"][0] =
        json!([input.units()[0].unit_id, "supported", false, [passage(&input)], []]);
    assert_eq!(parse(&input, &value).err(), Some(SemanticValidationError::InvalidJson));
    Ok(())
}

#[test]
fn public_report_wire_omits_declarations_and_legacy_reads_empty() -> TestResult {
    let input = prepared("First assertion.")?;
    let mut value = response(&input);
    value["units"][0]["mustPreservePassages"] = json!([{"passageId": input.passages()[0].handle}]);
    let report = parse(&input, &value)?;
    let wire = serde_json::to_value(&report)?;
    assert!(wire.get("requiredVerbatim").is_none());
    let legacy = persisted_semantic_verification(&json!({"semanticVerification": wire}))?
        .ok_or("missing legacy report")?;
    assert!(legacy.required_verbatim.is_empty());
    let stored = attach_semantic_verification(json!({}), Some(&report))?;
    assert_eq!(persisted_semantic_verification(&stored)?, Some(report));
    assert_eq!(stored["semanticVerification"], wire);
    let mut tampered = stored;
    tampered["semanticRequiredVerbatim"][0]["sourceId"] = json!("foreign source");
    assert!(persisted_semantic_verification(&tampered).is_err());
    Ok(())
}

#[test]
fn declared_passages_exceeding_the_delivery_budget_fail_closed() -> TestResult {
    let records = (0..17).map(|n| format!("Recorded check {n} was accepted.")).collect::<Vec<_>>();
    let input = prepare(
        "Which checks were accepted?",
        "First.\nSecond.\nThird.",
        vec![source(&records.join("\n"))],
    )?;
    let mut value = response(&input);
    assert_eq!(input.units().len(), 3);
    assert_eq!(input.passages().len(), 17);
    for (index, passages) in input.passages().chunks(8).enumerate() {
        let handles =
            passages.iter().map(|passage| json!({"passageId": passage.handle})).collect::<Vec<_>>();
        value["units"][index]["evidence"] = json!(&handles);
        value["units"][index]["mustPreservePassages"] = json!(handles);
    }
    assert_eq!(parse(&input, &value).err(), Some(SemanticValidationError::AssessmentTooLarge));
    Ok(())
}

fn clarification_prepared() -> Result<PreparedSemanticVerification, SemanticPreparationError> {
    prepare_with_clarifications(
        "Which route should I use? The user requires the fastest route.",
        "Use Route A.",
        vec![source("Route A is the fastest route. Route B is the safer route.")],
        vec![SemanticClarification {
            clarification_id: "c0".to_string(),
            child_query_execution_id: Uuid::from_u128(70),
            question: "Which route should I use?".to_string(),
            candidates: vec![
                SemanticClarificationCandidate {
                    candidate_id: "c0_0".to_string(),
                    label: "Route A".to_string(),
                    kind: "document".to_string(),
                },
                SemanticClarificationCandidate {
                    candidate_id: "c0_1".to_string(),
                    label: "Route B".to_string(),
                    kind: "document".to_string(),
                },
            ],
        }],
    )
}

fn parse_with_clarifications(
    input: &PreparedSemanticVerification,
    value: &Value,
) -> Result<
    (
        ironrag_contracts::assistant::semantic_verification::SemanticVerificationReport,
        Vec<ClarificationResolution>,
    ),
    SemanticValidationError,
> {
    input.parse_response_with_clarifications(
        StructuredSemanticOutput {
            json: &value.to_string(),
            status: SemanticOutputStatus::Complete,
            output_tokens: Some(200),
        },
        11,
        Some(Uuid::from_u128(9)),
    )
}

fn selection_value(
    input: &PreparedSemanticVerification,
    unit_index: usize,
    confirmed: bool,
) -> Value {
    let unit = &input.units()[unit_index];
    json!({
        "criterionContextSha256": input.question_sha256(),
        "selectionUnitId": unit.unit_id.clone(),
        "confirmed": confirmed
    })
}

#[test]
fn child_clarification_is_bound_and_resolved_explicitly() -> TestResult {
    let input = clarification_prepared()?;
    assert_eq!(input.request_json()["clarifications"][0]["clarificationId"], "c0");
    assert_eq!(input.request_json()["clarifications"][0]["candidates"][0]["candidateId"], "c0_0");
    let schema = response_json_schema(&input);
    assert_eq!(schema["properties"]["clarificationResolutions"]["minItems"], 1);
    assert!(schema["required"].as_array().unwrap().contains(&json!("clarificationResolutions")));

    let mut value = response(&input);
    value["clarificationResolutions"] = json!([{
        "clarificationId": "c0",
        "decision": "user_criterion",
        "candidateId": "c0_1",
        "selection": selection_value(&input, 0, true),
        "evidence": []
    }]);
    assert_eq!(
        parse_with_clarifications(&input, &value).err(),
        Some(SemanticValidationError::InvalidClarificationDecision)
    );

    let passage = &input.passages()[0].handle;
    value["clarificationResolutions"] = json!([{
        "clarificationId": "c0",
        "decision": "source_applicability",
        "candidateId": "c0_0",
        "selection": selection_value(&input, 0, true),
        "evidence": [{"passageId": passage}]
    }]);
    let (_, resolutions) = parse_with_clarifications(&input, &value)?;
    let ClarificationDecision::Resolved {
        candidate_index,
        basis: ClarificationBasis::SourceApplicability { evidence, confirmation },
    } = &resolutions[0].decision
    else {
        panic!("source applicability");
    };
    assert_eq!(*candidate_index, 0);
    assert_eq!(evidence.len(), 1);
    assert!(confirmation.confirmed);
    assert_eq!(confirmation.criterion_context, input.question);
    assert_eq!(confirmation.unit_id, input.units()[0].unit_id);
    assert_eq!(confirmation.unit_quote, input.units()[0].text);

    // The source names Route A as fastest; selecting Route B with that passage
    // or with irrelevant evidence must not resolve the ambiguity.
    for (candidate, passage) in [
        ("c0_1", &input.passages()[0].handle),
        ("c0_1", &input.passages()[1].handle),
        ("c0_0", &input.passages()[1].handle),
    ] {
        value["clarificationResolutions"] = json!([{
            "clarificationId": "c0",
            "decision": "source_applicability",
            "candidateId": candidate,
            "selection": selection_value(&input, 0, true),
            "evidence": [{"passageId": passage}]
        }]);
        assert_eq!(
            parse_with_clarifications(&input, &value).err(),
            Some(SemanticValidationError::InvalidClarificationDecision)
        );
    }

    value["clarificationResolutions"] = json!([{
        "clarificationId": "c0",
        "decision": "source_applicability",
        "candidateId": "c0_0",
        "selection": selection_value(&input, 0, false),
        "evidence": [{"passageId": passage}]
    }]);
    assert_eq!(
        parse_with_clarifications(&input, &value).err(),
        Some(SemanticValidationError::InvalidClarificationDecision)
    );

    let mut partial_context = response(&input);
    partial_context["clarificationResolutions"] = json!([{
        "clarificationId": "c0",
        "decision": "source_applicability",
        "candidateId": "c0_0",
        "selection": selection_value(&input, 0, true),
        "evidence": [{"passageId": passage}]
    }]);
    partial_context["clarificationResolutions"][0]["selection"]["criterionContextSha256"] =
        json!(super::answer_hash("fastest"));
    assert_eq!(
        parse_with_clarifications(&input, &partial_context).err(),
        Some(SemanticValidationError::InvalidClarificationDecision)
    );

    let mut missing_selection = response(&input);
    missing_selection["clarificationResolutions"] = json!([{
        "clarificationId": "c0",
        "decision": "source_applicability",
        "candidateId": "c0_0",
        "evidence": [{"passageId": passage}]
    }]);
    assert!(parse_with_clarifications(&input, &missing_selection).is_err());

    value["clarificationResolutions"] = json!([{
        "clarificationId": "c0",
        "decision": "unresolved",
        "candidateId": null,
        "selection": null,
        "evidence": []
    }]);
    let (_, resolutions) = parse_with_clarifications(&input, &value)?;
    assert_eq!(resolutions[0].decision, ClarificationDecision::Unresolved);

    let missing = response(&input);
    assert_eq!(
        parse_with_clarifications(&input, &missing).err(),
        Some(SemanticValidationError::InvalidClarificationCoverage)
    );
    let mut foreign = response(&input);
    foreign["clarificationResolutions"] = json!([{
        "clarificationId": "c9",
        "decision": "unresolved",
        "candidateId": null,
        "selection": null,
        "evidence": []
    }]);
    assert_eq!(
        parse_with_clarifications(&input, &foreign).err(),
        Some(SemanticValidationError::InvalidClarificationCoverage)
    );
    let mut no_evidence = response(&input);
    no_evidence["clarificationResolutions"] = json!([{
        "clarificationId": "c0",
        "decision": "source_applicability",
        "candidateId": "c0_0",
        "selection": selection_value(&input, 0, true),
        "evidence": []
    }]);
    assert_eq!(
        parse_with_clarifications(&input, &no_evidence).err(),
        Some(SemanticValidationError::MissingEvidence)
    );
    Ok(())
}

#[test]
fn provider_schema_omits_unsupported_conditional_keywords() -> TestResult {
    let input = clarification_prepared()?;
    let schema = response_json_schema(&input);
    fn assert_absent(value: &Value, path: &str) {
        match value {
            Value::Object(map) => {
                for (key, child) in map {
                    assert!(!matches!(key.as_str(), "allOf" | "if" | "then"), "{path}.{key}");
                    assert_absent(child, &format!("{path}.{key}"));
                }
            }
            Value::Array(items) => {
                for (index, child) in items.iter().enumerate() {
                    assert_absent(child, &format!("{path}[{index}]"));
                }
            }
            Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {}
        }
    }
    assert_absent(&schema, "schema");
    Ok(())
}

#[test]
fn four_selections_reference_large_context_without_echoing_it() -> TestResult {
    let question = "Which route should I use?".to_owned() + &"x".repeat(2_000 - 25);
    let answer = "Route A ".to_owned() + &"x".repeat(15_000 - 8);
    let clarifications = (0..4)
        .map(|index| SemanticClarification {
            clarification_id: format!("c{index}"),
            child_query_execution_id: Uuid::from_u128(100 + index),
            question: "Which route should I use?".into(),
            candidates: vec![
                SemanticClarificationCandidate {
                    candidate_id: format!("c{index}_0"),
                    label: "Route A".into(),
                    kind: "document".into(),
                },
                SemanticClarificationCandidate {
                    candidate_id: format!("c{index}_1"),
                    label: "Route B".into(),
                    kind: "document".into(),
                },
            ],
        })
        .collect();
    let input = prepare_with_clarifications(
        &question,
        &answer,
        vec![source("Route A is available.")],
        clarifications,
    )?;
    let passage = &input.passages()[0].handle;
    let mut value = response(&input);
    value["clarificationResolutions"] = Value::Array(
        (0..4)
            .map(|index| {
                json!({
                    "clarificationId": format!("c{index}"),
                    "decision": "source_applicability",
                    "candidateId": format!("c{index}_0"),
                    "selection": selection_value(&input, 0, true),
                    "evidence": [{"passageId": passage}]
                })
            })
            .collect(),
    );
    assert!(value.to_string().len() <= MAX_OUTPUT_UTF8_BYTES);
    let (_, resolutions) = parse_with_clarifications(&input, &value)?;
    assert_eq!(resolutions.len(), 4);
    Ok(())
}

#[test]
fn explicit_user_choice_binds_a_normal_sentence_not_the_whole_answer() -> TestResult {
    let clarifications = clarification_prepared()?.clarifications.clone();
    let input = prepare_with_clarifications(
        "Which route should I use? I prefer Route A.",
        "Use Route A; it is available.",
        vec![source("Route A is available. Route B is the safer route.")],
        clarifications.clone(),
    )?;
    let mut value = response(&input);
    value["clarificationResolutions"] = json!([{
        "clarificationId": "c0",
        "decision": "user_criterion",
        "candidateId": "c0_0",
        "selection": selection_value(&input, 0, true),
        "evidence": []
    }]);
    let (_, resolutions) = parse_with_clarifications(&input, &value)?;
    assert_eq!(
        resolutions[0].decision,
        ClarificationDecision::Resolved {
            candidate_index: 0,
            basis: ClarificationBasis::UserCriterion {
                confirmation: SelectionConfirmation {
                    criterion_context: input.question.clone(),
                    unit_id: input.units()[0].unit_id.clone(),
                    unit_quote: input.units()[0].text.clone(),
                    confirmed: true,
                },
            },
        }
    );

    let mut substituted = value.clone();
    substituted["clarificationResolutions"][0]["candidateId"] = json!("c0_1");
    assert_eq!(
        parse_with_clarifications(&input, &substituted).err(),
        Some(SemanticValidationError::InvalidClarificationDecision)
    );

    let mut partial_context = value.clone();
    partial_context["clarificationResolutions"][0]["selection"]["criterionContextSha256"] =
        json!(super::answer_hash("I prefer Route A."));
    assert_eq!(
        parse_with_clarifications(&input, &partial_context).err(),
        Some(SemanticValidationError::InvalidClarificationDecision)
    );

    let mut abbreviated_unit = value.clone();
    abbreviated_unit["clarificationResolutions"][0]["selection"]["selectionUnitId"] =
        json!("not-a-prepared-unit");
    assert_eq!(
        parse_with_clarifications(&input, &abbreviated_unit).err(),
        Some(SemanticValidationError::InvalidClarificationDecision)
    );

    let mut unconfirmed = value.clone();
    unconfirmed["clarificationResolutions"][0]["selection"]["confirmed"] = json!(false);
    assert_eq!(
        parse_with_clarifications(&input, &unconfirmed).err(),
        Some(SemanticValidationError::InvalidClarificationDecision)
    );

    let mismatch = prepare_with_clarifications(
        "Which route should I use? I prefer Route A.",
        "Use Route B; it is safer.",
        vec![source("Route A is available. Route B is the safer route.")],
        clarifications.clone(),
    )?;
    let mut mismatch_response = response(&mismatch);
    mismatch_response["clarificationResolutions"] = json!([{
        "clarificationId": "c0",
        "decision": "user_criterion",
        "candidateId": "c0_0",
        "selection": selection_value(&mismatch, 0, true),
        "evidence": []
    }]);
    assert_eq!(
        parse_with_clarifications(&mismatch, &mismatch_response).err(),
        Some(SemanticValidationError::InvalidClarificationDecision)
    );

    let ambiguous = prepare_with_clarifications(
        "Which route, Route A or Route B, should I use?",
        "Use Route A; it is available.",
        vec![source("Route A is available. Route B is the safer route.")],
        clarifications,
    )?;
    let mut ambiguous_response = response(&ambiguous);
    ambiguous_response["clarificationResolutions"] = json!([{
        "clarificationId": "c0",
        "decision": "user_criterion",
        "candidateId": "c0_0",
        "selection": selection_value(&ambiguous, 0, true),
        "evidence": []
    }]);
    assert_eq!(
        parse_with_clarifications(&ambiguous, &ambiguous_response).err(),
        Some(SemanticValidationError::InvalidClarificationDecision)
    );
    Ok(())
}

#[test]
fn negated_user_selection_fragment_is_not_a_choice() -> TestResult {
    let clarifications = clarification_prepared()?.clarifications.clone();
    let input = prepare_with_clarifications(
        "Do not use Route A. Which route should I use?",
        "Route A is open.",
        vec![source("Route A is open. Route B is open.")],
        clarifications,
    )?;
    let mut value = response(&input);
    value["clarificationResolutions"] = json!([{
        "clarificationId": "c0",
        "decision": "user_criterion",
        "candidateId": "c0_0",
        "selection": selection_value(&input, 0, false),
        "evidence": []
    }]);
    assert_eq!(
        parse_with_clarifications(&input, &value).err(),
        Some(SemanticValidationError::InvalidClarificationDecision)
    );

    let mut fragment = response(&input);
    fragment["clarificationResolutions"] = json!([{
        "clarificationId": "c0",
        "decision": "user_criterion",
        "candidateId": "c0_0",
        "selection": selection_value(&input, 0, true),
        "evidence": []
    }]);
    fragment["clarificationResolutions"][0]["selection"]["criterionContextSha256"] =
        json!(super::answer_hash("Which route should I use?"));
    assert_eq!(
        parse_with_clarifications(&input, &fragment).err(),
        Some(SemanticValidationError::InvalidClarificationDecision)
    );
    Ok(())
}

#[test]
fn independent_supported_unit_does_not_cancel_confirmed_selection() -> TestResult {
    let input = prepare_with_clarifications(
        "Which route should I use? I prefer Route A.",
        "Use Route A. Route B is slower.",
        vec![source("Route A is available. Route B is slower.")],
        clarification_prepared()?.clarifications,
    )?;
    let mut value = response(&input);
    value["clarificationResolutions"] = json!([{
        "clarificationId": "c0",
        "decision": "user_criterion",
        "candidateId": "c0_0",
        "selection": selection_value(&input, 0, true),
        "evidence": []
    }]);
    let (_, resolutions) = parse_with_clarifications(&input, &value)?;
    assert!(matches!(
        resolutions[0].decision,
        ClarificationDecision::Resolved { candidate_index: 0, .. }
    ));
    Ok(())
}

#[test]
fn overlapping_full_labels_do_not_create_false_ambiguity() -> TestResult {
    let clarifications = vec![SemanticClarification {
        clarification_id: "c0".into(),
        child_query_execution_id: Uuid::from_u128(70),
        question: "Which route should I use?".into(),
        candidates: vec![
            SemanticClarificationCandidate {
                candidate_id: "c0_0".into(),
                label: "Route A".into(),
                kind: "document".into(),
            },
            SemanticClarificationCandidate {
                candidate_id: "c0_1".into(),
                label: "Route AB".into(),
                kind: "document".into(),
            },
        ],
    }];
    let input = prepare_with_clarifications(
        "Which route should I use? I prefer Route AB.",
        "Use Route AB.",
        vec![source("Route AB is available.")],
        clarifications.clone(),
    )?;
    let mut value = response(&input);
    value["clarificationResolutions"] = json!([{
        "clarificationId": "c0",
        "decision": "user_criterion",
        "candidateId": "c0_1",
        "selection": selection_value(&input, 0, true),
        "evidence": []
    }]);
    let (_, resolutions) = parse_with_clarifications(&input, &value)?;
    assert!(matches!(
        resolutions[0].decision,
        ClarificationDecision::Resolved { candidate_index: 1, .. }
    ));

    let both_in_question = prepare_with_clarifications(
        "Do you mean Route A or Route AB? I prefer Route AB.",
        "Use Route AB.",
        vec![source("Route AB is available.")],
        clarifications.clone(),
    )?;
    let mut question_response = response(&both_in_question);
    question_response["clarificationResolutions"] = json!([{
        "clarificationId": "c0",
        "decision": "user_criterion",
        "candidateId": "c0_1",
        "selection": selection_value(&both_in_question, 0, true),
        "evidence": []
    }]);
    assert_eq!(
        parse_with_clarifications(&both_in_question, &question_response).err(),
        Some(SemanticValidationError::InvalidClarificationDecision)
    );

    let both_in_unit = prepare_with_clarifications(
        "Which route should I use? I prefer Route AB.",
        "Use Route A and Route AB.",
        vec![source("Route AB is available.")],
        clarifications,
    )?;
    let mut unit_response = response(&both_in_unit);
    unit_response["clarificationResolutions"] = json!([{
        "clarificationId": "c0",
        "decision": "user_criterion",
        "candidateId": "c0_1",
        "selection": selection_value(&both_in_unit, 0, true),
        "evidence": []
    }]);
    assert_eq!(
        parse_with_clarifications(&both_in_unit, &unit_response).err(),
        Some(SemanticValidationError::InvalidClarificationDecision)
    );
    Ok(())
}

#[test]
fn excluded_candidate_availability_does_not_confirm_selection() -> TestResult {
    let clarifications = clarification_prepared()?.clarifications.clone();
    let input = prepare_with_clarifications(
        "Which route should I use? The user requires the fastest route.",
        "Route B is open.",
        vec![source("Route B is open, but is not the fastest route.")],
        clarifications,
    )?;
    let passage = &input.passages()[0].handle;
    let mut value = response(&input);
    value["clarificationResolutions"] = json!([{
        "clarificationId": "c0",
        "decision": "source_applicability",
        "candidateId": "c0_1",
        "selection": selection_value(&input, 0, false),
        "evidence": [{"passageId": passage}]
    }]);
    assert_eq!(
        parse_with_clarifications(&input, &value).err(),
        Some(SemanticValidationError::InvalidClarificationDecision)
    );

    let mut fragment = response(&input);
    fragment["clarificationResolutions"] = json!([{
        "clarificationId": "c0",
        "decision": "source_applicability",
        "candidateId": "c0_1",
        "selection": selection_value(&input, 0, true),
        "evidence": [{"passageId": passage}]
    }]);
    fragment["clarificationResolutions"][0]["selection"]["criterionContextSha256"] =
        json!(super::answer_hash("fastest"));
    assert_eq!(
        parse_with_clarifications(&input, &fragment).err(),
        Some(SemanticValidationError::InvalidClarificationDecision)
    );
    Ok(())
}

#[test]
fn confirmed_selection_binds_full_context_and_exact_unit() -> TestResult {
    let input = prepare_with_clarifications(
        "Which route should I use? The user requires the fastest route.",
        "Use Route A because it is the fastest route.",
        vec![source("Route A is the fastest route.")],
        clarification_prepared()?.clarifications,
    )?;
    let passage = &input.passages()[0].handle;
    let mut value = response(&input);
    value["clarificationResolutions"] = json!([{
        "clarificationId": "c0",
        "decision": "source_applicability",
        "candidateId": "c0_0",
        "selection": selection_value(&input, 0, true),
        "evidence": [{"passageId": passage}]
    }]);
    let (_, resolutions) = parse_with_clarifications(&input, &value)?;
    let ClarificationDecision::Resolved {
        candidate_index,
        basis: ClarificationBasis::SourceApplicability { evidence, confirmation },
    } = &resolutions[0].decision
    else {
        panic!("confirmed source applicability");
    };
    assert_eq!(*candidate_index, 0);
    assert_eq!(evidence.len(), 1);
    assert!(confirmation.confirmed);
    assert_eq!(confirmation.criterion_context, input.question);
    assert_eq!(confirmation.unit_quote, "Use Route A because it is the fastest route.");
    Ok(())
}

#[test]
fn clarification_wire_requires_exact_presence() -> TestResult {
    let plain = prepare("Question?", "Answer.", vec![source("Answer.")])?;
    let mut value = response(&plain);
    value["clarificationResolutions"] = json!([]);
    assert!(parse_with_clarifications(&plain, &value).is_err());
    value["clarificationResolutions"] = Value::Null;
    assert!(parse_with_clarifications(&plain, &value).is_err());

    let input = clarification_prepared()?;
    let mut value = response(&input);
    let resolution = json!({
        "clarificationId": "c0",
        "decision": "unresolved",
        "candidateId": null,
        "selection": null,
        "evidence": []
    });
    value["clarificationResolutions"] = json!([resolution]);
    assert!(parse_with_clarifications(&input, &value).is_ok());
    for key in ["candidateId", "selection", "evidence"] {
        let mut missing = value.clone();
        missing["clarificationResolutions"][0].as_object_mut().unwrap().remove(key);
        assert!(parse_with_clarifications(&input, &missing).is_err(), "{key}");
    }
    value["clarificationResolutions"] = Value::Null;
    assert!(parse_with_clarifications(&input, &value).is_err());
    Ok(())
}
