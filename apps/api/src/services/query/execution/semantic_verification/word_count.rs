use std::collections::BTreeSet;

use ironrag_contracts::assistant::semantic_verification::{
    SemanticClaimSupport, SemanticEvidenceScope, SemanticSourceEntry, SemanticSourceLocator,
    SemanticUnitVerdict, SemanticVerificationOutcome, SemanticVerificationReport,
    SemanticWordCount, SemanticWordCountClaim, SemanticWordCountClaimScope as Scope,
    WordCountDocument,
};
use uuid::Uuid;

use super::{
    MAX_LINKS_PER_UNIT, PreparedSemanticVerification, SemanticValidationError, preparation,
};
use crate::{
    infra::repositories::content_document_list_repository::ExactWord,
    mcp_types::McpWordCountResponse,
};

pub(super) const WORD_COUNT_INSTRUCTIONS: &str = "wordCounts contains exact whole-word observations, not passages. In wordCountClaims copy the exact assertion from the unit with its stated occurrences, scope, evidenceId and documentIndex (null for a total, otherwise its zero-based document row). Use `<label>: <n> occurrences of <word> (<scope>)`, or `<label>: <n> вхождений слова <word> (<scope>)`. For a total use Total/Итого and library/библиотека or authorized documents/доступные документы. For a document use its title, a label from the heading read at the beginning of that revision, or Document/Документ. Use scope `document: <title or ID>` (RU `документ:`). A title identifies a document only when titleUniqueInScope is true; a UUID always identifies by ID. Do not interpret bare numbers, doc/message counts or unrelated facts as word counts. Other facts require passages. Do not infer a per-document zero or sum a truncated breakdown. A zero total proves absence of the word only in that scope. assertsDocumentAbsence concerns document text, not the count.";

pub(super) fn project(observation: &McpWordCountResponse) -> Option<SemanticWordCount> {
    let witness = observation.witness.as_ref()?;
    let mut count = SemanticWordCount {
        evidence_id: String::new(),
        library_id: witness.library_id,
        library: observation.library.clone(),
        word: observation.word.clone(),
        total: observation.exact_total()?,
        countable_documents: observation.countable_documents,
        document_grants_only: observation.document_grants_only,
        snapshot_sha256: witness.snapshot_digest.clone(),
        source_truth_version: witness.source_truth_version,
        documents: observation.evidence.clone(),
        evidence_truncated: observation.evidence_truncated,
    };
    if witness.word != count.word {
        return None;
    }
    count.evidence_id = count_id(&count)?;
    valid(&count).then_some(count)
}

fn count_id(count: &SemanticWordCount) -> Option<String> {
    let mut canonical = count.clone();
    canonical.evidence_id.clear();
    let bytes = serde_json::to_vec(&canonical).ok()?;
    Some(format!("wc_{}", preparation::sha256(&bytes)))
}

pub(super) fn valid(count: &SemanticWordCount) -> bool {
    let sum = count.documents.iter().try_fold(0_u64, |sum, document| {
        if document.document_id.is_nil() || document.revision_id.is_nil() || document.count == 0 {
            return None;
        }
        sum.checked_add(document.count)
    });
    !count.library_id.is_nil()
        && !count.library.is_empty()
        && ExactWord::parse(&count.word).is_ok()
        && count.snapshot_sha256.len() == 64
        && count.snapshot_sha256.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        && count.documents.len() <= 100
        && count.documents.len() as u64 <= count.countable_documents
        && count.documents.windows(2).all(|pair| pair[0].document_id < pair[1].document_id)
        && sum.is_some_and(|sum| {
            if count.evidence_truncated {
                sum < count.total && (count.documents.len() as u64) < count.countable_documents
            } else {
                sum == count.total
            }
        })
        && count_id(count).as_ref() == Some(&count.evidence_id)
}

pub(super) fn provider_entries(prepared: &PreparedSemanticVerification) -> Vec<serde_json::Value> {
    prepared
        .word_counts
        .iter()
        .map(|count| {
            let documents = count
                .documents
                .iter()
                .map(|document| {
                    let source_ids = prepared
                        .sources
                        .iter()
                        .filter(|source| {
                            source.document_id == document.document_id
                                && source.document_revision_id == document.revision_id
                        })
                        .map(|source| &source.source_id)
                        .collect::<Vec<_>>();
                    serde_json::json!({
                        "occurrences": document.count,
                        "documentId": document.document_id,
                        "documentTitle": document.document_title,
                        "titleUniqueInScope": document.title_unique_in_scope,
                        "sourceIds": source_ids
                    })
                })
                .collect::<Vec<_>>();
            serde_json::json!({
                "evidenceId": count.evidence_id,
                "library": count.library,
                "word": count.word,
                "totalOccurrences": count.total,
                "countableDocuments": count.countable_documents,
                "documentGrantsOnly": count.document_grants_only,
                "documents": documents,
                "evidenceTruncated": count.evidence_truncated,
            })
        })
        .collect()
}

pub(super) fn validate_links(
    prepared: &PreparedSemanticVerification,
    verdict: &SemanticUnitVerdict,
    text: &str,
) -> Result<(), SemanticValidationError> {
    if verdict.word_count_claims.is_empty() {
        return Ok(());
    }
    if verdict.word_count_claims.len() + verdict.evidence.len() > MAX_LINKS_PER_UNIT {
        return Err(SemanticValidationError::AssessmentTooLarge);
    }
    let mut seen = BTreeSet::new();
    let mut spans = Vec::new();
    let mut contradicts = false;
    for claim in &verdict.word_count_claims {
        if !seen.insert((&claim.evidence_id, claim.document_index)) {
            return Err(SemanticValidationError::DuplicateEvidence);
        }
        let count = prepared
            .word_counts
            .iter()
            .find(|count| count.evidence_id == claim.evidence_id)
            .ok_or(SemanticValidationError::InvalidEvidenceLink)?;
        let document = match (claim.scope, claim.document_index) {
            (Scope::Library, None) if !count.document_grants_only => None,
            (Scope::AuthorizedDocuments, None) if count.document_grants_only => None,
            (Scope::Document, Some(index)) => Some(
                count.documents.get(index).ok_or(SemanticValidationError::InvalidEvidenceLink)?,
            ),
            _ => return Err(SemanticValidationError::InvalidEvidenceLink),
        };
        let exact = document.map_or(count.total, |document| document.count);
        contradicts |= claim.occurrences != exact;
        let span = assertion_span(text, &claim.assertion)
            .ok_or(SemanticValidationError::InvalidEvidenceLink)?;
        if !is_exact_count_field(claim, count, document, &prepared.sources) {
            return Err(SemanticValidationError::InvalidEvidenceLink);
        }
        spans.push(span);
    }
    if (matches!(verdict.support, SemanticClaimSupport::Supported | SemanticClaimSupport::Mixed)
        && contradicts)
        || (verdict.support == SemanticClaimSupport::Contradicted
            && verdict.evidence.is_empty()
            && !contradicts)
    {
        return Err(SemanticValidationError::InvalidEvidenceLink);
    }
    spans.sort_unstable_by_key(|span| span.start);
    let mut prior_end = 0;
    for span in spans {
        if span.start < prior_end
            || (verdict.evidence.is_empty()
                && text[prior_end..span.start].chars().any(char::is_alphanumeric))
        {
            return Err(SemanticValidationError::InvalidEvidenceLink);
        }
        prior_end = span.end;
    }
    if verdict.evidence.is_empty() && text[prior_end..].chars().any(char::is_alphanumeric) {
        return Err(SemanticValidationError::InvalidEvidenceLink);
    }
    Ok(())
}

fn assertion_span(text: &str, assertion: &str) -> Option<std::ops::Range<usize>> {
    if assertion.trim().is_empty() || assertion.len() > 512 {
        return None;
    }
    let mut matches = text.match_indices(assertion);
    let (start, _) = matches.next()?;
    matches.next().is_none().then_some(start..start + assertion.len())
}

fn strip_marks(text: &str) -> &str {
    text.trim().trim_matches(['`', '*', '"', '«', '»']).trim()
}

fn counted_word_matches(count: &SemanticWordCount, literal: &str) -> bool {
    ExactWord::parse(literal).is_ok()
        && ExactWord::parse(&count.word).is_ok_and(|word| word.matches(literal))
}

fn parse_count_assertion(assertion: &str) -> Option<(&str, u64, &str, &str)> {
    let (label, body) = strip_marks(assertion.trim().trim_end_matches('.')).split_once(':')?;
    let (number, metric) = body.trim().split_once(char::is_whitespace)?;
    let number = strip_marks(number).parse::<u64>().ok()?;
    let subject_scope = [
        "occurrence of ",
        "occurrences of ",
        "вхождение слова ",
        "вхождения слова ",
        "вхождений слова ",
    ]
    .into_iter()
    .find_map(|prefix| metric.trim_start().strip_prefix(prefix))?;
    let (subject, scope) = subject_scope.split_once('(')?;
    Some((strip_marks(label), number, strip_marks(subject), scope.strip_suffix(')')?.trim()))
}

fn scope_label_matches(label: &str, expected: &[&str]) -> bool {
    let label = label.to_lowercase();
    expected.contains(&label.as_str())
}

fn total_label_matches(label: &str) -> bool {
    scope_label_matches(label, &["total", "итого", "всего"])
}

fn document_label_matches(
    document: &WordCountDocument,
    label: &str,
    sources: &[SemanticSourceEntry],
) -> bool {
    if label.is_empty()
        || total_label_matches(label)
        || scope_label_matches(
            label,
            &["library", "библиотека", "authorized documents", "доступные документы"],
        )
    {
        return false;
    }
    if scope_label_matches(label, &["document", "документ"]) {
        return true;
    }
    let label = label.to_lowercase();
    let matches_name = |title: &str| {
        title.to_lowercase().strip_prefix(&label).is_some_and(|rest| {
            rest.chars().next().is_none_or(|ch| !ch.is_alphanumeric() && ch != '_')
        })
    };
    document.document_title.as_deref().is_some_and(matches_name)
        || sources.iter().any(|source| {
            source.document_id == document.document_id
                && source.document_revision_id == document.revision_id
                && document_heading(source).is_some_and(matches_name)
        })
}

fn document_heading(source: &SemanticSourceEntry) -> Option<&str> {
    let complete = source.scope == SemanticEvidenceScope::CompleteDocument;
    if !complete && !matches!(source.locator, SemanticSourceLocator::DocumentSlice { start: 0, .. })
    {
        return None;
    }
    let line = source.text.split_inclusive('\n').find(|line| !line.trim().is_empty())?;
    // The end of a read window is not proof that the heading ends there.
    if !complete && !line.ends_with('\n') {
        return None;
    }
    line.trim().strip_prefix("# ")
}

fn document_scope_matches(document: &WordCountDocument, scope: &str) -> bool {
    let Some((kind, value)) = scope.split_once(':') else { return false };
    if !scope_label_matches(kind, &["document", "документ"]) {
        return false;
    }
    let value = strip_marks(value);
    match Uuid::parse_str(value) {
        Ok(id) => id == document.document_id,
        Err(_) => {
            document.title_unique_in_scope && document.document_title.as_deref() == Some(value)
        }
    }
}

fn is_exact_count_field(
    claim: &SemanticWordCountClaim,
    count: &SemanticWordCount,
    document: Option<&WordCountDocument>,
    sources: &[SemanticSourceEntry],
) -> bool {
    let Some((label, number, subject, scope)) = parse_count_assertion(&claim.assertion) else {
        return false;
    };
    if number != claim.occurrences || !counted_word_matches(count, subject) {
        return false;
    }
    match (claim.scope, document) {
        (Scope::Library, None) => {
            total_label_matches(label) && scope_label_matches(scope, &["library", "библиотека"])
        }
        (Scope::AuthorizedDocuments, None) => {
            total_label_matches(label)
                && scope_label_matches(scope, &["authorized documents", "доступные документы"])
        }
        (Scope::Document, Some(document)) => {
            document_label_matches(document, label, sources)
                && document_scope_matches(document, scope)
        }
        _ => false,
    }
}

pub(in crate::services::query::execution) fn supports_literal(
    report: &SemanticVerificationReport,
    answer: &str,
    literal: &str,
) -> bool {
    let SemanticVerificationOutcome::Completed { assessment } = &report.outcome else {
        return false;
    };
    let literal = literal.trim();
    if literal.is_empty() || !answer.contains(literal) {
        return false;
    }
    answer.match_indices(literal).all(|(start, _)| {
        report.answer_units.iter().zip(&assessment.units).any(|(unit, verdict)| {
            unit.span.start <= start
                && start + literal.len() <= unit.span.end
                && verdict.support == SemanticClaimSupport::Supported
                && verdict.word_count_claims.iter().any(|claim| {
                    assertion_span(&unit.text, &claim.assertion).is_some_and(|span| {
                        unit.span.start + span.start <= start
                            && start + literal.len() <= unit.span.start + span.end
                    }) && (literal.parse::<u64>().ok() == Some(claim.occurrences)
                        || report.word_counts.iter().any(|count| {
                            count.evidence_id == claim.evidence_id
                                && counted_word_matches(count, literal)
                        }))
                })
        })
    })
}

pub(crate) fn has_checked_counts(report: &SemanticVerificationReport) -> bool {
    matches!(&report.outcome, SemanticVerificationOutcome::Completed { assessment }
        if assessment.units.iter().any(|unit| unit.support == SemanticClaimSupport::Supported
            && !unit.word_count_claims.is_empty()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use uuid::Uuid;

    use crate::mcp_types::McpWordCountWitness;
    use crate::services::query::execution::semantic_verification::{
        SemanticOutputStatus, StructuredSemanticOutput, attach_semantic_verification,
        persisted_semantic_verification,
    };

    fn observation(total: u64, positive_counts: &[u64], truncated: bool) -> McpWordCountResponse {
        McpWordCountResponse {
            library: "qa/counts".into(),
            word: "Zevrin".into(),
            complete: true,
            total: Some(total),
            countable_documents: 2,
            incomplete_documents: 0,
            document_grants_only: false,
            evidence: positive_counts
                .iter()
                .enumerate()
                .map(|(index, count)| WordCountDocument {
                    document_id: Uuid::from_u128(10 + index as u128),
                    revision_id: Uuid::from_u128(20 + index as u128),
                    document_title: Some(format!("QA document {}", index + 1)),
                    title_unique_in_scope: true,
                    count: *count,
                })
                .collect(),
            evidence_truncated: truncated,
            witness: Some(McpWordCountWitness {
                principal_id: Uuid::from_u128(1),
                workspace_id: Uuid::from_u128(2),
                library_id: Uuid::from_u128(3),
                word: "Zevrin".into(),
                scope_digest: "0".repeat(64),
                snapshot_digest: "a".repeat(64),
                source_truth_version: 11,
            }),
        }
    }

    fn prepare_count(
        answer: &str,
        observation: &McpWordCountResponse,
    ) -> PreparedSemanticVerification {
        preparation::prepare_with_word_counts(
            "How many whole-word occurrences of Zevrin are in my library?",
            answer,
            Vec::new(),
            vec![project(observation).expect("complete observation")],
        )
        .expect("prepare count evidence")
    }

    fn claims(
        prepared: &PreparedSemanticVerification,
        values: &[(Option<usize>, u64, &str)],
    ) -> Value {
        json!(
            values
                .iter()
                .map(|(document_index, occurrences, assertion)| json!({
                    "evidenceId": prepared.word_counts[0].evidence_id,
                    "documentIndex": document_index,
                    "occurrences": occurrences,
                    "assertion": assertion,
                    "scope": if document_index.is_some() {
                        "document"
                    } else if prepared.word_counts[0].document_grants_only {
                        "authorized_documents"
                    } else {
                        "library"
                    },
                }))
                .collect::<Vec<_>>()
        )
    }

    fn parse(
        prepared: &PreparedSemanticVerification,
        units: Vec<(&str, Value)>,
    ) -> Result<SemanticVerificationReport, SemanticValidationError> {
        let body = json!({
            "protocolVersion": 1,
            "questionSha256": prepared.question_sha256(),
            "checkedAnswerSha256": prepared.answer_sha256(),
            "evidenceManifestSha256": prepared.manifest_sha256(),
            "units": prepared.units().iter().zip(units).map(|(unit, (support, claims))| json!({
                "unitId": unit.unit_id,
                "support": support,
                "assertsDocumentAbsence": false,
                "evidence": [],
                "mustPreservePassages": [],
                "wordCountClaims": claims,
            })).collect::<Vec<_>>(),
            "completeness": "complete",
            "missingCaveats": [],
            "responseClassification": "factual_answer",
        });
        prepared.parse_response(
            StructuredSemanticOutput {
                json: &body.to_string(),
                status: SemanticOutputStatus::Complete,
                output_tokens: None,
            },
            1,
            None,
        )
    }

    #[test]
    fn complete_count_and_breakdown_have_no_fabricated_quote() {
        use crate::domains::{
            query::QueryAnswerDisposition,
            query_ir::{QueryLanguage, VerificationLevel},
        };
        use crate::services::query::{
            assistant_grounding::AssistantGroundingEvidence,
            execution::{
                AuthoritativeAnswerEvidence,
                semantic_verification::apply_semantic_report,
                verification::{AnswerVerificationRequest, verify_answer_with_checked_evidence},
                verification_policy::{AnswerVisibilityKind, finalize_answer_visibility},
            },
        };

        let total = "Итого: 7 вхождений слова Zevrin (библиотека)";
        let first = "Заметки: 3 вхождения слова Zevrin (документ: Заметки о передаче смены)";
        let second = "Стенограмма: 4 вхождения слова Zevrin (документ: Стенограмма приемки)";
        let answer = format!("{total}\n{first}\n{second}");
        let mut count = observation(7, &[3, 4], false);
        count.evidence[0].document_title = Some("Заметки о передаче смены".into());
        count.evidence[1].document_title = Some("Стенограмма приемки".into());
        let prepared = prepare_count(&answer, &count);
        let report = parse(
            &prepared,
            vec![
                ("supported", claims(&prepared, &[(None, 7, total)])),
                ("supported", claims(&prepared, &[(Some(0), 3, first)])),
                ("supported", claims(&prepared, &[(Some(1), 4, second)])),
            ],
        )
        .unwrap();
        assert!(has_checked_counts(&report));
        assert!(report.sources.is_empty());
        assert!(supports_literal(&report, &answer, "Zevrin"));
        assert!(supports_literal(&report, &answer, "7"));
        let mut formal = verify_answer_with_checked_evidence(
            AnswerVerificationRequest {
                question: &prepared.question,
                answer: &answer,
                intent_profile: &Default::default(),
                evidence: &AuthoritativeAnswerEvidence {
                    bundle: None,
                    chunk_rows: Vec::new(),
                    structured_blocks: Vec::new(),
                    technical_facts: Vec::new(),
                },
                chunks: &[],
                assistant_grounding: &AssistantGroundingEvidence::default(),
            },
            Some(&report),
        );
        apply_semantic_report(&mut formal, report.clone());
        let visible = finalize_answer_visibility(
            VerificationLevel::Moderate,
            formal.state,
            &formal.warnings,
            QueryLanguage::Ru,
            &answer,
            AnswerVisibilityKind::FactualCandidate,
        );
        assert_eq!(visible.disposition, QueryAnswerDisposition::FactualReady);
        assert_eq!(visible.visible_answer, answer);
        let mut stored = attach_semantic_verification(json!({}), Some(&report)).unwrap();
        assert_eq!(persisted_semantic_verification(&stored).unwrap(), Some(report));
        stored["semanticVerification"]["wordCounts"][0]["total"] = json!(4);
        assert!(persisted_semantic_verification(&stored).is_err());
    }

    #[test]
    fn truncated_breakdown_does_not_change_total_or_prove_an_unlisted_document() {
        let truncated = observation(7, &[3], true);
        let correct = "Total: 7 occurrences of Zevrin (library)";
        let prepared = prepare_count(correct, &truncated);
        assert!(
            parse(&prepared, vec![("supported", claims(&prepared, &[(None, 7, correct)]))]).is_ok()
        );
        let wrong_text = "Total: 3 occurrences of Zevrin (library)";
        let wrong = prepare_count(wrong_text, &truncated);
        assert_eq!(
            parse(&wrong, vec![("supported", claims(&wrong, &[(None, 3, wrong_text)]))])
                .unwrap_err(),
            SemanticValidationError::InvalidEvidenceLink
        );
        assert_eq!(
            parse(&wrong, vec![("supported", claims(&wrong, &[(Some(1), 3, wrong_text)]))])
                .unwrap_err(),
            SemanticValidationError::InvalidEvidenceLink
        );
    }

    #[test]
    fn complete_zero_is_not_incomplete_or_similar_word_evidence() {
        let zero = observation(0, &[], false);
        let correct = "Total: 0 occurrences of Zevrin (library)";
        let prepared = prepare_count(correct, &zero);
        assert!(
            parse(&prepared, vec![("supported", claims(&prepared, &[(None, 0, correct)]))]).is_ok()
        );
        let similar_text = "Total: 0 occurrences of Zevrins (library)";
        let similar = prepare_count(similar_text, &zero);
        assert!(
            parse(&similar, vec![("supported", claims(&similar, &[(None, 0, similar_text)]))])
                .is_err()
        );
        assert!(
            project(&McpWordCountResponse { complete: false, incomplete_documents: 1, ..zero })
                .is_none()
        );
    }

    #[test]
    fn count_evidence_does_not_verify_a_second_claim_or_its_literals() {
        let count = "Total: 7 occurrences of Zevrin (library)";
        let answer = format!("{count}\nIncident number `7` was reported by Ada.");
        let prepared = prepare_count(&answer, &observation(7, &[3, 4], false));
        let report = parse(
            &prepared,
            vec![
                ("supported", claims(&prepared, &[(None, 7, count)])),
                ("insufficient_evidence", json!([])),
            ],
        )
        .unwrap();
        assert!(!supports_literal(&report, &answer, "7"));
        let SemanticVerificationOutcome::Completed { assessment } = report.outcome else {
            panic!("no assessment")
        };
        assert_eq!(assessment.claim_support, SemanticClaimSupport::Mixed);
    }

    #[test]
    fn count_binding_rejects_swapped_documents_and_uncovered_claims_in_one_unit() {
        let count = observation(7, &[3, 4], false);
        let first = "QA document 1: 4 occurrences of Zevrin (document: QA document 1)";
        let second = "QA document 2: 3 occurrences of Zevrin (document: QA document 2)";
        let prepared = prepare_count(&format!("{first}; {second}"), &count);
        let swapped = claims(&prepared, &[(Some(1), 4, first), (Some(0), 3, second)]);
        assert!(parse(&prepared, vec![("supported", swapped)]).is_err());
        let total = "Total: 7 occurrences of Zevrin (library)";
        let prepared = prepare_count(&format!("{total}; Ada approved the release"), &count);
        assert!(
            parse(&prepared, vec![("supported", claims(&prepared, &[(None, 7, total)]))]).is_err()
        );
    }

    #[test]
    fn count_assertion_rejects_bare_numbers_and_non_occurrence_metrics() {
        let count = observation(7, &[3, 4], false);
        for wrong in [
            "Zevrin: 7",
            "7 occurrences",
            "Total: 7 documents mentioning Zevrin (library)",
            "Total: 7 messages with Zevrin (library)",
            "Total: 7",
        ] {
            let prepared = prepare_count(wrong, &count);
            assert!(
                parse(&prepared, vec![("supported", claims(&prepared, &[(None, 7, wrong)]))])
                    .is_err(),
                "accepted a non-occurrence count assertion: {wrong}"
            );
        }
    }

    #[test]
    fn count_scope_is_bound_to_the_typed_claim_and_the_observation() {
        let mut count = observation(7, &[3, 4], false);
        let total = "Total: 7 occurrences of Zevrin (library)";
        let prepared = prepare_count(total, &count);
        assert!(
            parse(&prepared, vec![("supported", claims(&prepared, &[(None, 7, total)]))]).is_ok()
        );
        count.document_grants_only = true;
        let narrow = "Итого: 7 вхождений слова Zevrin (доступные документы)";
        let prepared = prepare_count(narrow, &count);
        let scoped = claims(&prepared, &[(None, 7, narrow)]);
        assert!(parse(&prepared, vec![("supported", scoped.clone())]).is_ok());
        let mut broad = scoped;
        broad[0]["scope"] = json!("library");
        assert!(parse(&prepared, vec![("supported", broad)]).is_err());
        let prepared = prepare_count(total, &count);
        assert!(
            parse(&prepared, vec![("supported", claims(&prepared, &[(None, 7, total)]))]).is_err()
        );
    }

    #[test]
    fn document_title_identifies_only_a_unique_authorized_title_but_uuid_is_exact() {
        let mut count = observation(7, &[3, 4], false);
        count.evidence[0].title_unique_in_scope = false;
        let title_claim = "Document: 3 occurrences of Zevrin (document: QA document 1)";
        let prepared = prepare_count(title_claim, &count);
        assert!(
            parse(&prepared, vec![("supported", claims(&prepared, &[(Some(0), 3, title_claim)]))])
                .is_err(),
            "a title shared with a zero-count document identified the row"
        );
        let id_claim = format!(
            "Document: 3 occurrences of Zevrin (document: {})",
            count.evidence[0].document_id
        );
        let prepared = prepare_count(&id_claim, &count);
        assert!(
            parse(
                &prepared,
                vec![("supported", claims(&prepared, &[(Some(0), 3, id_claim.as_str())]))]
            )
            .is_ok(),
            "an exact document UUID did not identify the row"
        );
    }

    #[test]
    fn document_titles_cannot_impersonate_corpus_scopes_or_another_uuid() {
        let mut count = observation(7, &[3, 4], false);
        count.document_grants_only = true;
        count.evidence[0].document_title = Some("authorized documents".into());
        let disguised_total = "Total: 3 occurrences of Zevrin (authorized documents)";
        let prepared = prepare_count(disguised_total, &count);
        assert!(
            parse(
                &prepared,
                vec![("supported", claims(&prepared, &[(Some(0), 3, disguised_total)]))]
            )
            .is_err()
        );
        let other_id = count.evidence[1].document_id;
        count.evidence[0].document_title = Some(other_id.to_string());
        let disguised_id = format!("Document: 3 occurrences of Zevrin (document: {other_id})");
        let prepared = prepare_count(&disguised_id, &count);
        assert!(
            parse(
                &prepared,
                vec![("supported", claims(&prepared, &[(Some(0), 3, &disguised_id)]))]
            )
            .is_err()
        );
    }

    #[test]
    fn a_label_from_a_read_heading_cannot_be_swapped_to_another_document() {
        let count = observation(7, &[3, 4], false);
        let text = "# Заметки о передаче смены\n";
        let source = preparation::AuthorizedSemanticSource {
            document_id: count.evidence[0].document_id,
            document_revision_id: count.evidence[0].revision_id,
            locator: SemanticSourceLocator::DocumentSlice { start: 0, end: text.len() },
            text: text.into(),
            complete_document: None,
        };
        for (index, occurrences, valid) in [(0, 3, true), (1, 4, false)] {
            let id = count.evidence[index].document_id;
            let answer = format!("Заметки: {occurrences} вхождения слова Zevrin (документ: {id})");
            let prepared = preparation::prepare_with_word_counts(
                "Сколько вхождений слова Zevrin в заметках?",
                &answer,
                vec![source.clone()],
                vec![project(&count).unwrap()],
            )
            .unwrap();
            let output = claims(&prepared, &[(Some(index), occurrences, &answer)]);
            assert_eq!(parse(&prepared, vec![("supported", output)]).is_ok(), valid);
        }
    }

    #[test]
    fn a_document_count_label_needs_a_complete_heading() {
        let count = observation(7, &[3, 4], false);
        let document = &count.evidence[0];
        let answer =
            format!("Заметки: 3 вхождения слова Zevrin (документ: {})", document.document_id);
        for (text, start, complete, expected) in [
            ("# Заметки", 0, false, false),
            ("\n# Заметки", 0, false, false),
            ("\n# Заметки\r", 0, false, false),
            ("\n# Заметки о передаче смены\r\nфрагмент", 0, false, true),
            ("# Заметки о передаче смены\n", 12, false, false),
            ("# Заметки", 0, true, true),
        ] {
            let source = preparation::AuthorizedSemanticSource {
                document_id: document.document_id,
                document_revision_id: document.revision_id,
                locator: SemanticSourceLocator::DocumentSlice { start, end: start + text.len() },
                text: text.into(),
                complete_document: complete.then(|| preparation::CompleteDocumentProof {
                    canonical_text_sha256: preparation::sha256(text.as_bytes()),
                    canonical_utf8_bytes: text.len(),
                }),
            };
            let prepared = preparation::prepare_with_word_counts(
                "Сколько вхождений слова Zevrin в заметках?",
                &answer,
                vec![source],
                vec![project(&count).unwrap()],
            )
            .unwrap();
            let output = claims(&prepared, &[(Some(0), 3, &answer)]);
            assert_eq!(
                parse(&prepared, vec![("supported", output)]).is_ok(),
                expected,
                "text={text:?}, start={start}, complete={complete}"
            );
        }
    }
}
