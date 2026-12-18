use std::collections::BTreeSet;

use ironrag_contracts::assistant::semantic_verification::{
    SemanticClaimSupport, SemanticEvidenceScope, SemanticSourceEntry, SemanticSourceLocator,
    SemanticUnitVerdict, SemanticVerificationOutcome, SemanticVerificationReport,
    SemanticWordCount, SemanticWordCountClaim, SemanticWordCountClaimScope as Scope,
    SemanticWordDocumentCountClaim, SemanticWordDocumentCountClaimScope as DocumentScope,
    WordCountDocument,
};
use uuid::Uuid;

use super::{
    MAX_LINKS_PER_UNIT, PreparedSemanticVerification, SemanticValidationError, preparation,
};
use crate::{
    infra::repositories::content_document_list_repository::ExactWord,
    mcp_types::McpWordCountResponse,
    services::query::execution::verification_support::has_numeric_boundaries,
};

pub(super) const WORD_COUNT_INSTRUCTIONS: &str = "wordCounts contains exact whole-word observations, not passages. totalOccurrences is the exact occurrence count; matchingDocuments is the exact number of distinct documents with at least one occurrence across the same complete authorized scan, even when the breakdown is truncated. In wordCountClaims copy the exact occurrence assertion from the unit with its stated occurrences, scope, evidenceId and documentIndex (null for a total, otherwise its zero-based document row). Use `<label>: <n> occurrences of <word> (<scope>)`, or `<label>: <n> вхождений слова <word> (<scope>)`. In wordDocumentCountClaims copy an exact document-metric assertion from the unit with its stated matchingDocuments, scope and evidenceId. Use `<label>: <n> documents with <word> (<scope>)`, or `<label>: <n> документов со словом <word> (<scope>)`. For a total use Total/Итого and library/библиотека or authorized documents/доступные документы. For an occurrence breakdown row use its document title, a label from the heading read at the beginning of that revision, or Document/Документ, and scope `document: <title or ID>` (RU `документ:`); this document scope applies only to an occurrence assertion about one document, while document-metric assertions accept only the total library or authorized-documents scopes. A title identifies a document only when titleUniqueInScope is true; a UUID always identifies by ID. Do not interpret bare numbers, message counts or unrelated facts as word counts. Do not verify an occurrence assertion with matchingDocuments or a document assertion with totalOccurrences. Other facts require passages. Do not infer a per-document zero or sum a truncated breakdown. A zero total proves absence of the word only in that scope. assertsDocumentAbsence concerns document text, not the count.";

pub(super) fn project(observation: &McpWordCountResponse) -> Option<SemanticWordCount> {
    if observation.evidence_offset != 0 {
        return None;
    }
    let witness = observation.witness.as_ref()?;
    let total = observation.exact_total()?;
    let matching_documents = observation.exact_matching_documents()?;
    let mut count = SemanticWordCount {
        evidence_id: String::new(),
        library_id: witness.library_id,
        library: observation.library.clone(),
        word: observation.word.clone(),
        total,
        matching_documents: Some(matching_documents),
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

/// A merged breakdown is bounded by the verifier's byte budget, not by a transport page.
pub(super) fn breakdown_bytes(documents: &[WordCountDocument]) -> usize {
    serde_json::to_vec(documents).map_or(usize::MAX, |bytes| bytes.len())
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
        && breakdown_bytes(&count.documents) <= super::MAX_EVIDENCE_UTF8_BYTES
        && count.documents.len() as u64 <= count.countable_documents
        && count.documents.windows(2).all(|pair| pair[0].document_id < pair[1].document_id)
        && sum.is_some_and(|sum| {
            let shown = count.documents.len() as u64;
            // Absent matching_documents is legacy evidence: keep its old
            // validation and never infer a document metric from it.
            let matching_valid = count.matching_documents.is_none_or(|matching| {
                matching <= count.total
                    && matching <= count.countable_documents
                    && if count.evidence_truncated {
                        shown < matching
                            && count
                                .total
                                .checked_sub(sum)
                                .is_some_and(|omitted| omitted >= matching - shown)
                    } else {
                        matching == shown
                    }
            });
            let evidence_valid = if count.evidence_truncated {
                sum < count.total && shown < count.countable_documents
            } else {
                sum == count.total
            };
            matching_valid && evidence_valid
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
                "matchingDocuments": count.matching_documents,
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
    let claim_count = verdict.word_count_claims.len() + verdict.word_document_count_claims.len();
    if claim_count == 0 {
        return Ok(());
    }
    if claim_count + verdict.evidence.len() > MAX_LINKS_PER_UNIT {
        return Err(SemanticValidationError::AssessmentTooLarge);
    }
    let mut seen = BTreeSet::new();
    let mut seen_document_metrics = BTreeSet::new();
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
    for claim in &verdict.word_document_count_claims {
        if !seen_document_metrics.insert((&claim.evidence_id, document_scope_rank(claim.scope))) {
            return Err(SemanticValidationError::DuplicateEvidence);
        }
        let count = prepared
            .word_counts
            .iter()
            .find(|count| count.evidence_id == claim.evidence_id)
            .ok_or(SemanticValidationError::InvalidEvidenceLink)?;
        match (claim.scope, count.document_grants_only) {
            (DocumentScope::Library, false) | (DocumentScope::AuthorizedDocuments, true) => {}
            _ => return Err(SemanticValidationError::InvalidEvidenceLink),
        }
        let exact = count.matching_documents.ok_or(SemanticValidationError::InvalidEvidenceLink)?;
        contradicts |= claim.matching_documents != exact;
        let span = assertion_span(text, &claim.assertion)
            .ok_or(SemanticValidationError::InvalidEvidenceLink)?;
        if !is_exact_document_count_field(claim, count) {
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

fn document_scope_rank(scope: DocumentScope) -> u8 {
    match scope {
        DocumentScope::Library => 0,
        DocumentScope::AuthorizedDocuments => 1,
    }
}

const MAX_ASSERTION_BYTES: usize = 512;

fn assertion_span(text: &str, assertion: &str) -> Option<std::ops::Range<usize>> {
    if assertion.trim().is_empty() || assertion.len() > MAX_ASSERTION_BYTES {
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

const OCCURRENCE_METRICS: &[&str] = &[
    "occurrence of ",
    "occurrences of ",
    "вхождение слова ",
    "вхождения слова ",
    "вхождений слова ",
];

const DOCUMENT_METRICS: &[&str] = &[
    "document with ",
    "documents with ",
    "document containing ",
    "documents containing ",
    "document mentioning ",
    "documents mentioning ",
    "документ со словом ",
    "документа со словом ",
    "документов со словом ",
    "документ с словом ",
    "документа с словом ",
    "документов с словом ",
];

fn split_count_assertion<'a>(
    assertion: &'a str,
    metrics: &[&str],
) -> Option<(&'a str, u64, &'a str, &'a str)> {
    let assertion = assertion.trim();
    let text = assertion
        .strip_prefix(['-', '+', '*'])
        .filter(|rest| rest.starts_with([' ', '\t']))
        .unwrap_or(assertion);
    let text = strip_marks(text.trim_end_matches('.'));
    // A caption can contain colons, but only its first part can contain
    // numbers. Stop at the first numeric field; the scope is matched in full.
    let (index, _) = text.match_indices(':').find(|(i, _)| {
        text[i + 1..].split(':').next().is_some_and(|field| field.contains(char::is_numeric))
    })?;
    let label = strip_marks(&text[..index]);
    let (number, metric) = text[index + 1..].trim_start().split_once(char::is_whitespace)?;
    let number = strip_marks(number).parse::<u64>().ok()?;
    let body = metrics.iter().find_map(|prefix| metric.trim_start().strip_prefix(*prefix))?;
    let (subject, scope) = body.split_once('(')?;
    Some((label, number, strip_marks(subject), scope.strip_suffix(')')?.trim()))
}

fn parse_count_assertion(assertion: &str) -> Option<(&str, u64, &str, &str)> {
    split_count_assertion(assertion, OCCURRENCE_METRICS)
}

fn parse_document_count_assertion(assertion: &str) -> Option<(&str, u64, &str, &str)> {
    split_count_assertion(assertion, DOCUMENT_METRICS)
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
    if label.split(':').map(strip_marks).any(|part| {
        part.is_empty()
            || total_label_matches(part)
            || scope_label_matches(
                part,
                &["library", "библиотека", "authorized documents", "доступные документы"],
            )
    }) {
        return false;
    }
    if scope_label_matches(label, &["document", "документ"]) {
        return true;
    }
    // Only a dot within a name can cross a sentence boundary. A matching
    // heading does not make a separate sentence evidence for a count.
    if label.contains(['!', '?', '\n', '\r'])
        || label.match_indices('.').any(|(i, _)| {
            !label[i + 1..].starts_with(char::is_alphanumeric)
                || (i > 0 && !label[..i].ends_with(char::is_alphanumeric))
        })
    {
        return false;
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

fn document_scope_value(scope: &str) -> Option<&str> {
    let (kind, value) = scope.split_once(':')?;
    scope_label_matches(kind, &["document", "документ"]).then(|| strip_marks(value))
}

fn identifies_document(document: &WordCountDocument, value: &str) -> bool {
    match Uuid::parse_str(value) {
        Ok(id) => id == document.document_id,
        Err(_) => {
            document.title_unique_in_scope && document.document_title.as_deref() == Some(value)
        }
    }
}

pub(super) fn is_document_count_line(
    line: &str,
    counts: &[SemanticWordCount],
    sources: &[SemanticSourceEntry],
) -> bool {
    let line = line.trim();
    if line.len() > MAX_ASSERTION_BYTES {
        return false;
    }
    let Some((label, _, subject, scope)) = parse_count_assertion(line) else { return false };
    let Some(value) = document_scope_value(scope) else { return false };
    counts.iter().any(|count| {
        count.documents.iter().any(|document| {
            identifies_document(document, value) && document_label_matches(document, label, sources)
        }) && counted_word_matches(count, subject)
    })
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
                && document_scope_value(scope)
                    .is_some_and(|value| identifies_document(document, value))
        }
        _ => false,
    }
}

fn is_exact_document_count_field(
    claim: &SemanticWordDocumentCountClaim,
    count: &SemanticWordCount,
) -> bool {
    let Some((label, number, subject, scope)) = parse_document_count_assertion(&claim.assertion)
    else {
        return false;
    };
    if number != claim.matching_documents || !counted_word_matches(count, subject) {
        return false;
    }
    total_label_matches(label)
        && match claim.scope {
            DocumentScope::Library => scope_label_matches(scope, &["library", "библиотека"]),
            DocumentScope::AuthorizedDocuments => {
                scope_label_matches(scope, &["authorized documents", "доступные документы"])
            }
        }
}

fn is_document_identifier(
    report: &SemanticVerificationReport,
    claim: &SemanticWordCountClaim,
    literal: &str,
) -> bool {
    let (Scope::Document, Some(index)) = (claim.scope, claim.document_index) else { return false };
    let Some((_, _, _, scope)) = parse_count_assertion(&claim.assertion) else { return false };
    document_scope_value(scope) == Some(literal)
        && report
            .word_counts
            .iter()
            .find(|count| count.evidence_id == claim.evidence_id)
            .and_then(|count| count.documents.get(index))
            .is_some_and(|document| identifies_document(document, literal))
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
    if literal.is_empty() {
        return false;
    }
    let number = literal.parse::<u64>().ok();
    let mut found = false;
    let supported = answer.match_indices(literal).all(|(start, _)| {
        // A digit inside another value or identifier in a checked row is not
        // a separate claim. It cannot prove the requested number either.
        let embedded =
            number.is_some() && !has_numeric_boundaries(answer, start, start + literal.len());
        found |= !embedded;
        let span_contains =
            |unit: &ironrag_contracts::assistant::semantic_verification::SemanticAnswerUnit,
             assertion: &str| {
                assertion_span(&unit.text, assertion).is_some_and(|span| {
                    unit.span.start + span.start <= start
                        && start + literal.len() <= unit.span.start + span.end
                })
            };
        let word_matches = |evidence_id: &str| {
            report.word_counts.iter().any(|count| {
                count.evidence_id == evidence_id && counted_word_matches(count, literal)
            })
        };
        report.answer_units.iter().zip(&assessment.units).any(|(unit, verdict)| {
            unit.span.start <= start
                && start + literal.len() <= unit.span.end
                && verdict.support == SemanticClaimSupport::Supported
                && (verdict.word_count_claims.iter().any(|claim| {
                    span_contains(unit, &claim.assertion)
                        && (embedded
                            || number == Some(claim.occurrences)
                            || is_document_identifier(report, claim, literal)
                            || word_matches(&claim.evidence_id))
                }) || verdict.word_document_count_claims.iter().any(|claim| {
                    span_contains(unit, &claim.assertion)
                        && (embedded
                            || number == Some(claim.matching_documents)
                            || word_matches(&claim.evidence_id))
                }))
        })
    });
    found && supported
}

pub(crate) fn has_checked_counts(report: &SemanticVerificationReport) -> bool {
    matches!(&report.outcome, SemanticVerificationOutcome::Completed { assessment }
        if assessment.units.iter().any(|unit| unit.support == SemanticClaimSupport::Supported
            && (!unit.word_count_claims.is_empty()
                || !unit.word_document_count_claims.is_empty())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use uuid::Uuid;

    use crate::mcp_types::McpWordCountWitness;
    use crate::services::query::execution::semantic_verification::{
        SemanticOutputStatus, StructuredSemanticOutput, attach_semantic_verification,
        persisted_semantic_verification, response_json_schema,
    };

    fn observation(total: u64, positive_counts: &[u64], truncated: bool) -> McpWordCountResponse {
        McpWordCountResponse {
            library: "qa/counts".into(),
            word: "Zevrin".into(),
            complete: true,
            total: Some(total),
            matching_documents: Some(if truncated { 2 } else { positive_counts.len() as u64 }),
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
            evidence_offset: 0,
            continuation_token: None,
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

    #[test]
    fn count_breakdowns_and_passages_share_one_utf8_limit() {
        let mut other = observation(2, &[2], false);
        other.word = "sample".into();
        other.witness.as_mut().unwrap().word = other.word.clone();
        other.evidence[0].document_title = Some("ё".repeat(12));
        let counts = [project(&observation(3, &[2, 1], false)).unwrap(), project(&other).unwrap()];
        let bytes = counts.iter().map(|count| breakdown_bytes(&count.documents)).sum::<usize>();
        let remaining = super::super::MAX_EVIDENCE_UTF8_BYTES - bytes;
        assert!(preparation::validate_evidence_bytes([remaining].into_iter(), &counts).is_ok());
        assert!(matches!(
            preparation::validate_evidence_bytes([remaining, 1].into_iter(), &counts),
            Err(preparation::SemanticPreparationError::EvidenceTooLarge(_))
        ));
    }

    #[test]
    fn only_a_bounded_prefix_can_certify_a_multi_page_breakdown() {
        let mut combined = observation(202, &[2; 101], false);
        combined.countable_documents = 101;
        let count = project(&combined).unwrap();
        assert_eq!(count.documents.len(), 101);
        assert!(!count.evidence_truncated);
        let answer = "Document: 2 occurrences of Zevrin (document: QA document 101)";
        let prepared = prepare_count(answer, &combined);
        let check = |index| {
            parse(&prepared, vec![("supported", claims(&prepared, &[(Some(index), 2, answer)]))])
        };
        assert!(check(100).is_ok());
        assert!(check(99).is_err());
        combined.evidence_offset = 1;
        assert!(project(&combined).is_none());
        combined.evidence_offset = 0;
        combined.evidence[0].document_title =
            Some("x".repeat(super::super::MAX_EVIDENCE_UTF8_BYTES));
        assert!(project(&combined).is_none());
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
                "wordDocumentCountClaims": [],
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

    fn document_claims(prepared: &PreparedSemanticVerification, values: &[(u64, &str)]) -> Value {
        json!(
            values
                .iter()
                .map(|(matching_documents, assertion)| json!({
                    "evidenceId": prepared.word_counts[0].evidence_id,
                    "matchingDocuments": matching_documents,
                    "assertion": assertion,
                    "scope": if prepared.word_counts[0].document_grants_only {
                        "authorized_documents"
                    } else {
                        "library"
                    },
                }))
                .collect::<Vec<_>>()
        )
    }

    fn parse_document_claims(
        prepared: &PreparedSemanticVerification,
        support: &str,
        occurrence_claims: Value,
        document_claims: Value,
    ) -> Result<SemanticVerificationReport, SemanticValidationError> {
        let body = json!({
            "protocolVersion": 1,
            "questionSha256": prepared.question_sha256(),
            "checkedAnswerSha256": prepared.answer_sha256(),
            "evidenceManifestSha256": prepared.manifest_sha256(),
            "units": prepared.units().iter().map(|unit| json!({
                "unitId": unit.unit_id,
                "support": support,
                "assertsDocumentAbsence": false,
                "evidence": [],
                "mustPreservePassages": [],
                "wordCountClaims": occurrence_claims.clone(),
                "wordDocumentCountClaims": document_claims.clone(),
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

    fn assert_visible_count(
        prepared: &PreparedSemanticVerification,
        report: &SemanticVerificationReport,
        answer: &str,
    ) {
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

        let mut formal = verify_answer_with_checked_evidence(
            AnswerVerificationRequest {
                question: &prepared.question,
                answer,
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
            Some(report),
        );
        apply_semantic_report(&mut formal, report.clone());
        let visible = finalize_answer_visibility(
            VerificationLevel::Moderate,
            formal.state,
            &formal.warnings,
            QueryLanguage::Ru,
            answer,
            AnswerVisibilityKind::FactualCandidate,
        );
        assert_eq!(
            visible.disposition,
            QueryAnswerDisposition::FactualReady,
            "{:?}",
            formal.warnings
        );
        assert_eq!(visible.visible_answer, answer);
    }

    #[test]
    fn complete_count_and_breakdown_have_no_fabricated_quote() {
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
        assert_visible_count(&prepared, &report, &answer);
        let stored = attach_semantic_verification(json!({}), Some(&report)).unwrap();
        assert_eq!(persisted_semantic_verification(&stored).unwrap(), Some(report));
        let mut wrong_total = stored.clone();
        wrong_total["semanticVerification"]["wordCounts"][0]["total"] = json!(4);
        assert!(persisted_semantic_verification(&wrong_total).is_err());
        let mut wrong_matching = stored;
        wrong_matching["semanticVerification"]["wordCounts"][0]["matchingDocuments"] = json!(3);
        assert!(persisted_semantic_verification(&wrong_matching).is_err());
    }

    #[test]
    fn document_metric_is_verified_separately_from_occurrences_and_messages() {
        let count = observation(7, &[3, 4], false);
        let correct = "Total: 2 documents with Zevrin (library)";
        let prepared = prepare_count(correct, &count);
        assert_eq!(prepared.request_json()["wordCounts"][0]["matchingDocuments"], json!(2));
        let schema = response_json_schema(&prepared);
        let item = &schema["properties"]["units"]["items"];
        assert!(item["properties"]["wordDocumentCountClaims"].is_object());
        assert_eq!(
            item["properties"]["wordDocumentCountClaims"]["items"]["properties"]["scope"]["enum"],
            json!(["library", "authorized_documents"])
        );
        assert!(
            item["required"]
                .as_array()
                .is_some_and(|required| required.contains(&json!("wordDocumentCountClaims")))
        );
        assert!(
            serde_json::from_value::<SemanticWordDocumentCountClaim>(json!({
                "evidenceId": "wc_legacy",
                "matchingDocuments": 2,
                "assertion": correct,
                "scope": "document"
            }))
            .is_err(),
            "a document-metric claim accepted the per-document occurrence scope"
        );
        let mut disallowed_scope = document_claims(&prepared, &[(2, correct)]);
        disallowed_scope[0]["scope"] = json!("document");
        assert!(
            parse_document_claims(&prepared, "supported", json!([]), disallowed_scope).is_err()
        );
        let report = parse_document_claims(
            &prepared,
            "supported",
            json!([]),
            document_claims(&prepared, &[(2, correct)]),
        )
        .unwrap();
        assert!(has_checked_counts(&report));
        assert!(supports_literal(&report, correct, "2"));
        assert!(supports_literal(&report, correct, "Zevrin"));
        assert_eq!(
            parse_document_claims(
                &prepared,
                "supported",
                json!([]),
                document_claims(&prepared, &[(7, correct)]),
            )
            .unwrap_err(),
            SemanticValidationError::InvalidEvidenceLink
        );
        assert!(
            parse(&prepared, vec![("supported", claims(&prepared, &[(None, 2, correct)]))])
                .is_err(),
            "a document-metric assertion was accepted as an occurrence assertion"
        );
        let occurrence = "Total: 7 occurrences of Zevrin (library)";
        let occurrence_prepared = prepare_count(occurrence, &count);
        assert!(
            parse_document_claims(
                &occurrence_prepared,
                "supported",
                json!([]),
                document_claims(&occurrence_prepared, &[(2, occurrence)]),
            )
            .is_err(),
            "an occurrence assertion was accepted as a document-metric assertion"
        );
        for phrase in [
            "Total: 2 documents containing Zevrin (library)",
            "Total: 2 documents mentioning Zevrin (library)",
            "Итого: 2 документа со словом Zevrin (библиотека)",
        ] {
            let prepared = prepare_count(phrase, &count);
            assert!(
                parse_document_claims(
                    &prepared,
                    "supported",
                    json!([]),
                    document_claims(&prepared, &[(2, phrase)]),
                )
                .is_ok(),
                "rejected a document-metric assertion: {phrase}"
            );
        }
        let messages = "Total: 2 messages with Zevrin (library)";
        let prepared = prepare_count(messages, &count);
        assert!(
            parse_document_claims(
                &prepared,
                "supported",
                json!([]),
                document_claims(&prepared, &[(2, messages)]),
            )
            .is_err(),
            "a message count was accepted as a document-metric assertion"
        );
        let mut narrowed = count;
        narrowed.document_grants_only = true;
        let authorized = "Total: 2 documents with Zevrin (authorized documents)";
        let prepared = prepare_count(authorized, &narrowed);
        let scoped = document_claims(&prepared, &[(2, authorized)]);
        assert!(parse_document_claims(&prepared, "supported", json!([]), scoped.clone()).is_ok());
        let mut broad = scoped;
        broad[0]["scope"] = json!("library");
        assert!(parse_document_claims(&prepared, "supported", json!([]), broad).is_err());
    }

    #[test]
    fn truncated_breakdown_preserves_matching_document_metric() {
        let truncated = observation(7, &[3], true);
        assert_eq!(project(&truncated).unwrap().matching_documents, Some(2));
        let correct = "Total: 2 documents with Zevrin (library)";
        let prepared = prepare_count(correct, &truncated);
        assert!(
            parse_document_claims(
                &prepared,
                "supported",
                json!([]),
                document_claims(&prepared, &[(2, correct)]),
            )
            .is_ok()
        );
        assert!(
            parse_document_claims(
                &prepared,
                "supported",
                json!([]),
                document_claims(&prepared, &[(1, correct)]),
            )
            .is_err()
        );
    }

    #[test]
    fn truncated_document_metric_requires_an_occurrence_per_hidden_document() {
        let mut boundary = observation(201, &[2; 100], true);
        boundary.countable_documents = 101;
        boundary.matching_documents = Some(101);
        assert!(project(&boundary).is_some());
        for matching in [102, 150] {
            let mut impossible = boundary.clone();
            impossible.countable_documents = matching;
            impossible.matching_documents = Some(matching);
            assert!(
                project(&impossible).is_none(),
                "accepted {matching} matching documents when only one occurrence remained hidden"
            );
        }
    }

    #[test]
    fn legacy_count_evidence_without_matching_documents_stays_readable() {
        let mut legacy = project(&observation(7, &[3, 4], false)).unwrap();
        legacy.matching_documents = None;
        legacy.evidence_id = count_id(&legacy).unwrap();
        assert!(valid(&legacy));
        let encoded = serde_json::to_value(&legacy).unwrap();
        assert!(encoded.get("matchingDocuments").is_none());
        let document_answer = "Total: 2 documents with Zevrin (library)";
        let prepared = preparation::prepare_with_word_counts(
            "How many whole-word occurrences of Zevrin are in my library?",
            document_answer,
            Vec::new(),
            vec![legacy.clone()],
        )
        .unwrap();
        assert!(
            parse_document_claims(
                &prepared,
                "supported",
                json!([]),
                document_claims(&prepared, &[(2, document_answer)]),
            )
            .is_err(),
            "legacy evidence without matchingDocuments proved a document metric"
        );
        let occurrence = "Total: 7 occurrences of Zevrin (library)";
        let prepared = preparation::prepare_with_word_counts(
            "How many whole-word occurrences of Zevrin are in my library?",
            occurrence,
            Vec::new(),
            vec![legacy],
        )
        .unwrap();
        let report =
            parse(&prepared, vec![("supported", claims(&prepared, &[(None, 7, occurrence)]))])
                .unwrap();
        let stored = attach_semantic_verification(json!({}), Some(&report)).unwrap();
        assert_eq!(persisted_semantic_verification(&stored).unwrap(), Some(report));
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
        let zero_documents = "Total: 0 documents with Zevrin (library)";
        let prepared = prepare_count(zero_documents, &zero);
        assert!(
            parse_document_claims(
                &prepared,
                "supported",
                json!([]),
                document_claims(&prepared, &[(0, zero_documents)]),
            )
            .is_ok()
        );
        let incomplete =
            McpWordCountResponse { complete: false, incomplete_documents: 1, ..zero.clone() };
        assert!(incomplete.exact_matching_documents().is_none());
        assert!(project(&incomplete).is_none());
        let contradictory_incomplete =
            McpWordCountResponse { matching_documents: Some(0), ..incomplete };
        assert!(contradictory_incomplete.exact_matching_documents().is_none());
        assert!(project(&contradictory_incomplete).is_none());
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
    fn a_count_assertion_binds_a_quoted_title_only_inside_its_document_row() {
        let count = observation(3, &[3], false);
        let answer = "`QA document 1`: 3 occurrences of Zevrin (document: `QA document 1`)";
        let prepared = prepare_count(answer, &count);
        let output = claims(&prepared, &[(Some(0), 3, answer)]);
        let report = parse(&prepared, vec![("supported", output)]).unwrap();
        assert!(supports_literal(&report, answer, "QA document 1"));
        assert!(!supports_literal(&report, answer, "document 1"));
        assert!(!supports_literal(&report, answer, "1"));

        let mixed = format!("{answer}\n`QA document 1` was approved.");
        let prepared = prepare_count(&mixed, &count);
        let output = claims(&prepared, &[(Some(0), 3, answer)]);
        let report =
            parse(&prepared, vec![("supported", output), ("insufficient_evidence", json!([]))])
                .unwrap();
        assert!(!supports_literal(&report, &mixed, "QA document 1"));
    }

    #[test]
    fn a_count_assertion_keeps_the_file_name_in_one_unit() {
        let mut count = observation(3, &[3], false);
        count.evidence[0].document_title = Some("notes.md".into());
        let total = "Total: 3 occurrences of Zevrin (library)";
        let row = "`notes.md`: 3 occurrences of Zevrin (document: `notes.md`)";
        let answer = format!("{total}\r\n\n  {row}.");
        let prepared = prepare_count(&answer, &count);
        assert_eq!(prepared.units().len(), 2);
        let report = parse(
            &prepared,
            vec![
                ("supported", claims(&prepared, &[(None, 3, total)])),
                ("supported", claims(&prepared, &[(Some(0), 3, row)])),
            ],
        )
        .unwrap();
        assert_visible_count(&prepared, &report, &answer);
        let stored = attach_semantic_verification(json!({}), Some(&report)).unwrap();
        assert_eq!(persisted_semantic_verification(&stored).unwrap(), Some(report));

        let extra = prepare_count(&format!("{row}. Another claim."), &count);
        assert_eq!(extra.units().last().unwrap().text, "Another claim.");
        count.evidence[0].title_unique_in_scope = false;
        assert!(prepare_count(row, &count).units().len() > 1);
    }

    #[test]
    fn a_markdown_list_keeps_each_count_bound_to_its_own_file() {
        let mut count = observation(7, &[3, 4], false);
        count.evidence[0].document_title = Some("notes.md".into());
        count.evidence[1].document_title = Some("minutes.md".into());
        let first = "`notes.md`: 3 occurrences of Zevrin (document: `notes.md`)";
        let second = "+ minutes.md: 4 occurrences of Zevrin (document: minutes.md)";
        let answer = format!("- {first}\n{second}");
        let prepared = prepare_count(&answer, &count);
        assert_eq!(prepared.units().len(), 2);
        let report = parse(
            &prepared,
            vec![
                ("supported", claims(&prepared, &[(Some(0), 3, first)])),
                ("supported", claims(&prepared, &[(Some(1), 4, second)])),
            ],
        )
        .unwrap();
        assert_visible_count(&prepared, &report, &answer);
        let stored = attach_semantic_verification(json!({}), Some(&report)).unwrap();
        assert_eq!(persisted_semantic_verification(&stored).unwrap(), Some(report));
        for prefix in ["-", "+", "- 99 documents: "] {
            let invalid = format!("{prefix}{first}");
            assert!(!is_document_count_line(&invalid, &prepared.word_counts, &[]));
        }
    }

    #[test]
    fn a_quoted_count_is_not_a_digit_in_another_count_or_identifier() {
        let mut count = observation(26, &[8, 18], false);
        count.evidence[0].document_title = Some("notes.md".into());
        count.evidence[1].document_title = Some("k8s.md".into());
        let total = "Total: `26` occurrences of Zevrin (library)";
        let first = "notes.md: `8` occurrences of Zevrin (document: notes.md)";
        let second = "k8s.md: `18` occurrences of Zevrin (document: k8s.md)";
        let answer = format!("{total}\n{first}\n{second}");
        let prepared = prepare_count(&answer, &count);
        let report = parse(
            &prepared,
            vec![
                ("supported", claims(&prepared, &[(None, 26, total)])),
                ("supported", claims(&prepared, &[(Some(0), 8, first)])),
                ("supported", claims(&prepared, &[(Some(1), 18, second)])),
            ],
        )
        .unwrap();
        assert!(!supports_literal(&report, &answer, "1"));
        assert!(!supports_literal(&report, &answer, "6"));
        assert_visible_count(&prepared, &report, &answer);
    }

    #[test]
    fn a_count_assertion_distinguishes_the_metric_from_a_document_title() {
        let mut count = observation(3, &[3], false);
        for title in ["Смена: отчёт", "2025 Notes", "2025 Notes.md"] {
            count.evidence[0].document_title = Some(title.into());
            for mark in ["", "`"] {
                let name = format!("{mark}{title}{mark}");
                let answer = format!("{name}: 3 вхождения слова Zevrin (документ: {name})");
                let prepared = prepare_count(&answer, &count);
                let output = claims(&prepared, &[(Some(0), 3, &answer)]);
                let report = parse(&prepared, vec![("supported", output)]).unwrap();
                assert_visible_count(&prepared, &report, &answer);
                let repeated = format!("{answer}; {answer}");
                let prepared = prepare_count(&repeated, &count);
                let output = claims(&prepared, &[(Some(0), 3, &repeated)]);
                assert!(parse(&prepared, vec![("supported", output)]).is_err());
            }
        }
    }

    #[test]
    fn a_count_label_cannot_absorb_a_separate_assertion_from_a_heading() {
        let mut count = observation(3, &[3], false);
        count.evidence[0].document_title = Some("notes.md".into());
        let accepted = |label: &str| {
            let text = format!("# {label}\n");
            let source = preparation::AuthorizedSemanticSource {
                document_id: count.evidence[0].document_id,
                document_revision_id: count.evidence[0].revision_id,
                locator: SemanticSourceLocator::DocumentSlice { start: 0, end: text.len() },
                text,
                complete_document: None,
            };
            let answer = format!("{label}: 3 occurrences of Zevrin (document: notes.md)");
            let prepared = preparation::prepare_with_word_counts(
                "How many occurrences of Zevrin?",
                &answer,
                vec![source],
                vec![project(&count).unwrap()],
            )
            .unwrap();
            let output = claims(&prepared, &[(Some(0), 3, &answer)]);
            parse(&prepared, vec![("supported", output)]).is_ok()
        };
        assert!(accepted("Shift: Notes"));
        for label in [
            "Approved. Notes",
            "Total: 99 documents with Zevrin (library)",
            "Total: 99 Documents with Zevrin (library)",
            "Итого: 99 сообщений со словом Zevrin (библиотека)",
            "Total: 1,000 documents with Zevrin (library)",
            "Total: ≥99 documents with Zevrin (library)",
            "Estimate: at least 99 messages",
            "Итого: сто документов",
            "Shift: Total: one hundred documents",
        ] {
            assert!(!accepted(label), "{label}");
        }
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
