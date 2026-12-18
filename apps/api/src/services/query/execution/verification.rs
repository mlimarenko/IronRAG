use std::collections::{HashMap, HashSet};

use anyhow::Context;
use ironrag_contracts::assistant::semantic_verification::{
    SemanticClaimSupport, SemanticVerificationOutcome, SemanticVerificationReport,
};
use uuid::Uuid;

use crate::{
    app::state::AppState,
    domains::query::{
        QueryAnswerDisposition, QueryClarification, QueryVerificationState,
        QueryVerificationWarning,
    },
    infra::repositories::query_repository,
    services::query::{
        assistant_grounding::AssistantGroundingEvidence,
        completion_policy::AnswerCompletionContract, planner::QueryIntentProfile,
    },
    shared::text_tokens::literal_wildcard_prefixes,
};

use crate::infra::knowledge_plane::BundleStateUpdate;

use super::retrieve::{explicit_calendar_dates, text_satisfies_evidence_need};

use super::{
    answer_kind::AnswerKind,
    types::{AuthoritativeAnswerEvidence, RuntimeAnswerVerification, RuntimeMatchedChunk},
    verification_claims::{
        extract_answer_literals, extract_formal_exact_claims, is_exact_numeric_literal,
        normalize_boundary_verification_text, normalize_verification_literal,
        source_address_literal,
    },
    verification_support::{
        ExactRelationships, answer_is_verbatim_supported_by_corpus,
        build_boundary_verification_corpus, build_exact_relationship_verification_corpus,
        build_verification_corpus, conflicting_fact_group_count,
        exact_numeric_literal_is_supported_by_corpus, formal_exact_claim_is_supported_by_corpus,
        formatted_address, has_authoritative_grounding_evidence,
        literal_is_supported_by_evidence_corpus, literal_is_user_supplied_wildcard_scope,
    },
};

/// Inputs for verifying a generated answer against authoritative evidence.
pub(crate) struct AnswerVerificationRequest<'a> {
    pub(crate) question: &'a str,
    pub(crate) answer: &'a str,
    pub(crate) intent_profile: &'a QueryIntentProfile,
    pub(crate) evidence: &'a AuthoritativeAnswerEvidence,
    pub(crate) chunks: &'a [RuntimeMatchedChunk],
    pub(crate) assistant_grounding: &'a AssistantGroundingEvidence,
}

pub(crate) fn verify_answer_against_authoritative_evidence(
    request: AnswerVerificationRequest<'_>,
) -> RuntimeAnswerVerification {
    verify_answer_with_checked_evidence(request, None)
}

pub(super) fn reconcile_checked_evidence(
    request: AnswerVerificationRequest<'_>,
    verification: &mut RuntimeAnswerVerification,
    report: &SemanticVerificationReport,
) {
    let possible_source_address =
        matches!(&report.outcome, SemanticVerificationOutcome::Completed { .. })
            && verification
                .unsupported_literals
                .iter()
                .any(|literal| source_address_literal(literal).is_some());
    if report.word_counts.is_empty() && !possible_source_address {
        return;
    }

    let mut refreshed = verify_answer_with_checked_evidence(request, Some(report));
    let checked_counts = super::semantic_verification::has_checked_counts(report);
    for warning in &verification.warnings {
        // Only these checks consume the new typed evidence. Coverage and other
        // warnings added after the initial verifier remain in force.
        if matches!(
            warning.code.as_str(),
            "unsupported_literal" | "unsupported_\u{63}anonical_claim"
        ) || (checked_counts && warning.code == "no_\u{63}anonical_evidence")
        {
            continue;
        }
        if !refreshed.warnings.contains(warning) {
            refreshed.warnings.push(warning.clone());
        }
    }
    if matches!(
        verification.state,
        QueryVerificationState::Failed | QueryVerificationState::Conflicting
    ) {
        refreshed.state = verification.state;
    }
    *verification = refreshed;
}

pub(super) fn verify_answer_with_checked_evidence(
    request: AnswerVerificationRequest<'_>,
    report: Option<&SemanticVerificationReport>,
) -> RuntimeAnswerVerification {
    let AnswerVerificationRequest {
        question,
        answer,
        intent_profile,
        evidence,
        chunks,
        assistant_grounding,
    } = request;
    if let Some(early_result) = early_verification_result(
        answer,
        evidence,
        chunks,
        assistant_grounding,
        report.is_some_and(super::semantic_verification::word_count::has_checked_counts),
    ) {
        return early_result;
    }

    let (inline_literals, fenced_line_literals) = extract_answer_literals(answer);
    let corpora = VerificationCorpora::new(
        evidence,
        chunks,
        assistant_grounding,
        answer,
        report,
        &fenced_line_literals,
    );
    let question_wildcard_prefixes = literal_wildcard_prefixes(question, 2);
    let formal_exact_claims = if intent_profile.exact_literal_technical {
        extract_formal_exact_claims(answer)
    } else {
        Vec::new()
    };
    let mut result = VerificationResult::default();
    verify_formal_exact_claims(&formal_exact_claims, &corpora, &mut result);
    verify_formatted_literals(
        inline_literals.iter().chain(fenced_line_literals.iter()),
        &question_wildcard_prefixes,
        &corpora,
        &mut result,
    );

    let has_conflicting_evidence = append_conflict_warning(
        intent_profile.exact_literal_technical,
        evidence,
        &mut result.warnings,
    );
    let answer_is_verbatim_grounded =
        answer_is_verbatim_supported_by_corpus(answer, &corpora.boundary);
    let has_intent_mismatch = append_intent_warning(answer, intent_profile, &mut result.warnings);
    let has_evidence_need_mismatch =
        append_evidence_need_warning(intent_profile, chunks, &mut result.warnings);
    let has_variant_coverage_mismatch =
        append_variant_warning(answer, intent_profile, evidence, chunks, &mut result.warnings);
    let has_unsupported_literals =
        result.warnings.iter().any(|warning| warning.code == "unsupported_literal");
    let has_unsupported_evidence_claim =
        result.warnings.iter().any(|warning| warning.code == "unsupported_\u{63}anonical_claim");
    let signals = VerificationSignals {
        has_unsupported_literals,
        has_unsupported_evidence_claim,
        has_conflicting_evidence,
        answer_is_verbatim_grounded,
        has_intent_mismatch,
        has_evidence_need_mismatch,
        has_variant_coverage_mismatch,
        verified_literal_count: result.verified_literal_count,
    };
    append_semantic_verification_warning(&signals, &mut result.warnings);
    let state = final_verification_state(&signals);
    RuntimeAnswerVerification {
        semantic_verification: None,
        state,
        warnings: result.warnings,
        unsupported_literals: result.unsupported_literals,
    }
}

struct VerificationCorpora<'a> {
    grounding: Vec<String>,
    boundary: Vec<String>,
    relationships: ExactRelationships<'a>,
    source_addresses: HashSet<(Uuid, Uuid)>,
    answer: &'a str,
    count_report: Option<&'a SemanticVerificationReport>,
}

impl<'a> VerificationCorpora<'a> {
    fn new(
        evidence: &'a AuthoritativeAnswerEvidence,
        chunks: &'a [RuntimeMatchedChunk],
        assistant_grounding: &'a AssistantGroundingEvidence,
        answer: &'a str,
        report: Option<&'a SemanticVerificationReport>,
        fenced_line_literals: &[String],
    ) -> Self {
        Self {
            grounding: build_verification_corpus(evidence, chunks, assistant_grounding),
            boundary: build_boundary_verification_corpus(evidence, chunks, assistant_grounding),
            relationships: build_exact_relationship_verification_corpus(
                evidence,
                chunks,
                assistant_grounding,
            ),
            source_addresses: selected_source_addresses(
                assistant_grounding,
                report,
                answer,
                fenced_line_literals,
            ),
            answer,
            count_report: report,
        }
    }

    fn computed_literal_is_supported(&self, literal: &str) -> bool {
        self.count_report.is_some_and(|report| {
            super::semantic_verification::word_count::supports_literal(report, self.answer, literal)
        })
    }
}

fn selected_source_addresses(
    grounding: &AssistantGroundingEvidence,
    report: Option<&SemanticVerificationReport>,
    answer: &str,
    fenced_line_literals: &[String],
) -> HashSet<(Uuid, Uuid)> {
    let mut addresses: HashSet<_> = grounding
        .document_references
        .iter()
        .filter(|reference| !reference.excerpt.trim().is_empty())
        .filter_map(|reference| {
            reference.revision_id.map(|revision| (reference.document_id, revision))
        })
        .collect();
    if let Some(report) = report {
        addresses.extend(checked_source_addresses(report, answer, fenced_line_literals));
    }
    for address in fenced_line_literals.iter().filter_map(|literal| source_address_literal(literal))
    {
        addresses.remove(&address);
    }
    addresses
}

/// Citation IDs come from typed, revalidated provenance, not from source
/// text. Admit a pair only in a supported unit that cites that exact source.
/// A separate occurrence outside such a unit still needs ordinary evidence.
fn checked_source_addresses(
    report: &SemanticVerificationReport,
    answer: &str,
    fenced_line_literals: &[String],
) -> HashSet<(Uuid, Uuid)> {
    let SemanticVerificationOutcome::Completed { assessment } = &report.outcome else {
        return HashSet::new();
    };
    if report.checked_answer_sha256 != super::semantic_verification::answer_hash(answer)
        || report.answer_units.len() != assessment.units.len()
    {
        return HashSet::new();
    }

    let sources: HashMap<_, _> =
        report.sources.iter().map(|source| (source.source_id.as_str(), source)).collect();
    let mut admitted = HashSet::new();
    // Units may split a fence across sentence or block boundaries. Only the
    // whole-answer lexer can reliably exclude these code occurrences.
    let mut rejected: HashSet<_> =
        fenced_line_literals.iter().filter_map(|literal| source_address_literal(literal)).collect();
    for (unit, verdict) in report.answer_units.iter().zip(&assessment.units) {
        if unit.unit_id != verdict.unit_id
            || answer.get(unit.span.start..unit.span.end) != Some(unit.text.as_str())
        {
            return HashSet::new();
        }
        let (inline, _) = extract_answer_literals(&unit.text);
        let inline: HashSet<_> =
            inline.iter().filter_map(|literal| source_address_literal(literal)).collect();
        let mut cited = HashSet::new();
        if verdict.support == SemanticClaimSupport::Supported {
            for link in &verdict.evidence {
                let Some(source) = sources.get(link.source_id.as_str()) else {
                    return HashSet::new();
                };
                let address = (source.document_id, source.document_revision_id);
                if inline.contains(&address) {
                    cited.insert(address);
                }
            }
        }
        rejected.extend(inline.difference(&cited).copied());
        admitted.extend(cited);
    }
    admitted.retain(|literal| !rejected.contains(literal));
    admitted
}

#[derive(Default)]
struct VerificationResult {
    warnings: Vec<QueryVerificationWarning>,
    unsupported_literals: Vec<String>,
    seen_literals: HashSet<String>,
    verified_literal_count: usize,
}

fn verification_warning(code: &str, message: String) -> QueryVerificationWarning {
    QueryVerificationWarning {
        code: code.to_string(),
        message,
        related_segment_id: None,
        related_fact_id: None,
    }
}

fn early_verification_result(
    answer: &str,
    evidence: &AuthoritativeAnswerEvidence,
    chunks: &[RuntimeMatchedChunk],
    assistant_grounding: &AssistantGroundingEvidence,
    has_checked_counts: bool,
) -> Option<RuntimeAnswerVerification> {
    let (state, code, message) = if answer.trim().is_empty() {
        (QueryVerificationState::Failed, "empty_answer", "Answer generation returned empty output.")
    } else if !has_checked_counts
        && !has_authoritative_grounding_evidence(evidence, chunks, assistant_grounding)
    {
        (
            QueryVerificationState::InsufficientEvidence,
            "no_\u{63}anonical_evidence",
            "Answer verification requires selected authoritative evidence.",
        )
    } else {
        return None;
    };
    Some(RuntimeAnswerVerification {
        semantic_verification: None,
        state,
        warnings: vec![verification_warning(code, message.to_string())],
        unsupported_literals: Vec::new(),
    })
}

fn verify_formal_exact_claims(
    claims: &[super::verification_claims::FormalExactClaim],
    corpora: &VerificationCorpora<'_>,
    result: &mut VerificationResult,
) {
    for claim in claims {
        let literal = claim.literal();
        let normalized_literal = normalize_verification_literal(literal);
        if normalized_literal.is_empty() || !result.seen_literals.insert(normalized_literal) {
            continue;
        }
        if formal_exact_claim_is_supported_by_corpus(claim, &corpora.boundary)
            || corpora.computed_literal_is_supported(literal)
        {
            result.verified_literal_count += 1;
        } else {
            result.unsupported_literals.push(literal.to_string());
            result.warnings.push(verification_warning(
                "unsupported_\u{63}anonical_claim",
                format!("Formal exact claim `{literal}` is not grounded in selected evidence."),
            ));
        }
    }
}

fn verify_formatted_literals<'a>(
    literals: impl Iterator<Item = &'a String>,
    question_wildcard_prefixes: &[String],
    corpora: &VerificationCorpora<'_>,
    result: &mut VerificationResult,
) {
    for literal in literals {
        let address = formatted_address(literal);
        let normalized_literal = match &address {
            Some(value) => value.to_string(),
            None => normalize_boundary_verification_text(literal),
        };
        if normalized_literal.is_empty()
            || !result.seen_literals.insert(normalized_literal)
            || literal_is_user_supplied_wildcard_scope(literal, question_wildcard_prefixes)
        {
            continue;
        }
        let supported = if let Some(address) = address {
            corpora.relationships.supports_address(&address)
        } else if is_exact_numeric_literal(literal) {
            exact_numeric_literal_is_supported_by_corpus(literal, &corpora.boundary)
        } else {
            literal_is_supported_by_evidence_corpus(
                literal,
                &corpora.boundary,
                &corpora.grounding,
                &corpora.relationships,
            )
        };
        if source_address_literal(literal)
            .is_some_and(|address| corpora.source_addresses.contains(&address))
        {
            // An address identifies selected evidence; it does not support a claim.
            continue;
        }
        if supported || corpora.computed_literal_is_supported(literal) {
            result.verified_literal_count += 1;
        } else {
            result.unsupported_literals.push(literal.clone());
            result.warnings.push(verification_warning(
                "unsupported_literal",
                format!("Literal `{literal}` is not grounded in selected evidence."),
            ));
        }
    }
}

fn append_conflict_warning(
    checks_exact_literals: bool,
    evidence: &AuthoritativeAnswerEvidence,
    warnings: &mut Vec<QueryVerificationWarning>,
) -> bool {
    let conflict_count =
        if checks_exact_literals { conflicting_fact_group_count(evidence) } else { 0 };
    if conflict_count > 0 {
        warnings.push(verification_warning(
            "conflicting_evidence",
            format!(
                "Selected evidence contains {conflict_count} conflicting technical fact group(s)."
            ),
        ));
    }
    conflict_count > 0
}

fn append_intent_warning(
    answer: &str,
    intent_profile: &QueryIntentProfile,
    warnings: &mut Vec<QueryVerificationWarning>,
) -> bool {
    let has_mismatch =
        !AnswerCompletionContract::from_query_act(intent_profile.act).evaluate(answer).complete;
    if has_mismatch {
        warnings.push(verification_warning(
            "intent_mismatch",
            "Answer structure does not satisfy the compiled query act.".to_string(),
        ));
    }
    has_mismatch
}

fn append_variant_warning(
    answer: &str,
    intent_profile: &QueryIntentProfile,
    evidence: &AuthoritativeAnswerEvidence,
    chunks: &[RuntimeMatchedChunk],
    warnings: &mut Vec<QueryVerificationWarning>,
) -> bool {
    let represented_document_count = chunks
        .iter()
        .map(|chunk| chunk.document_id)
        .chain(evidence.structured_blocks.iter().map(|block| block.document_id))
        .chain(evidence.technical_facts.iter().map(|fact| fact.document_id))
        .collect::<HashSet<_>>()
        .len();
    let has_mismatch = intent_profile.broad_procedure_variant_coverage
        && represented_document_count >= 2
        && !answer_mentions_multiple_document_variants(answer, chunks, evidence);
    if has_mismatch {
        warnings.push(verification_warning(
            "variant_coverage_incomplete",
            "Answer does not cover multiple grounded procedure variants.".to_string(),
        ));
    }
    has_mismatch
}

/// Typed evidence-need check over the admitted chunks. `true` when the
/// compiled need is typed and no admitted chunk carries the structural
/// evidence it asks for; that warning blocks a factual answer at every level.
fn append_evidence_need_warning(
    intent_profile: &QueryIntentProfile,
    chunks: &[RuntimeMatchedChunk],
    warnings: &mut Vec<QueryVerificationWarning>,
) -> bool {
    let evidence_need = intent_profile.evidence_need;
    if !evidence_need.is_typed() {
        return false;
    }
    let evidence_need_met = chunks
        .iter()
        .any(|chunk| text_satisfies_evidence_need(evidence_need, &[], &chunk.source_text));
    let requires_semantic_confirmation = matches!(
        evidence_need,
        crate::domains::query_ir::EvidenceNeed::Completion
            | crate::domains::query_ir::EvidenceNeed::CurrentState
    );
    if !evidence_need_met {
        warnings.push(verification_warning(
            "evidence_need_unmet",
            format!(
                "Selected evidence does not satisfy the compiled evidence need `{}`.",
                evidence_need.as_str()
            ),
        ));
    } else if requires_semantic_confirmation {
        warnings.push(verification_warning(
            "semantic_evidence_need_unverified",
            format!(
                "A calendar date alone does not confirm `{}` without semantic verification.",
                evidence_need.as_str()
            ),
        ));
    }
    append_evidence_temporal_ambiguity_warning(chunks, warnings);
    tracing::info!(
        target: "ironrag::query_verify",
        stage = "verification.evidence_need",
        evidence_need = evidence_need.as_str(),
        evidence_need_met,
        requires_semantic_confirmation,
        "typed evidence need assessed"
    );
    !evidence_need_met || requires_semantic_confirmation
}

fn append_evidence_temporal_ambiguity_warning(
    chunks: &[RuntimeMatchedChunk],
    warnings: &mut Vec<QueryVerificationWarning>,
) {
    let mut dates_by_document = HashMap::<Uuid, HashSet<chrono::NaiveDate>>::new();
    for chunk in chunks {
        let mut text = chunk.source_text.as_str();
        if super::source_context::is_source_unit_runtime_chunk(chunk) {
            use crate::shared::extraction::record_jsonl::{
                extract_chunk_temporal_bounds, record_field_pairs, record_unit_parts,
            };
            // A generated UTC header can fall on a different day than its source timestamp.
            if let Some((instant, end)) = extract_chunk_temporal_bounds(text)
                && instant == end
                && record_field_pairs(text).any(|(_, value)| {
                    chrono::DateTime::parse_from_rfc3339(value).is_ok_and(|time| time == instant)
                })
            {
                text = record_unit_parts(text).1;
            }
        }
        for date in explicit_calendar_dates(text) {
            dates_by_document.entry(chunk.document_id).or_default().insert(date);
        }
    }
    let distinct_date_count =
        dates_by_document.values().map(HashSet::len).filter(|count| *count >= 2).max();
    if let Some(distinct_date_count) = distinct_date_count {
        warnings.push(verification_warning(
            "evidence_temporal_ambiguity",
            format!(
                "Admitted evidence for one document carries {distinct_date_count} distinct explicit dates."
            ),
        ));
    }
}

/// Verification signals derived from an answer and its evidence, in the order
/// the semantic-warning and state ladders consume them.
#[derive(Clone, Copy)]
struct VerificationSignals {
    has_unsupported_literals: bool,
    has_unsupported_evidence_claim: bool,
    has_conflicting_evidence: bool,
    answer_is_verbatim_grounded: bool,
    has_intent_mismatch: bool,
    has_evidence_need_mismatch: bool,
    has_variant_coverage_mismatch: bool,
    verified_literal_count: usize,
}

fn append_semantic_verification_warning(
    signals: &VerificationSignals,
    warnings: &mut Vec<QueryVerificationWarning>,
) {
    let VerificationSignals {
        has_unsupported_literals,
        has_unsupported_evidence_claim,
        has_conflicting_evidence,
        answer_is_verbatim_grounded,
        verified_literal_count,
        ..
    } = *signals;
    if has_unsupported_literals
        || has_unsupported_evidence_claim
        || has_conflicting_evidence
        || answer_is_verbatim_grounded
    {
        return;
    }
    let (code, message) = if verified_literal_count > 0 {
        (
            "semantic_verification_partial",
            "Only formal literals were verified; ordinary prose has no typed semantic verification result.",
        )
    } else {
        (
            "semantic_verification_not_run",
            "Ordinary prose has no typed semantic verification result.",
        )
    };
    warnings.push(verification_warning(code, message.to_string()));
}

fn final_verification_state(signals: &VerificationSignals) -> QueryVerificationState {
    let VerificationSignals {
        has_unsupported_literals,
        has_unsupported_evidence_claim,
        has_conflicting_evidence,
        answer_is_verbatim_grounded,
        has_intent_mismatch,
        has_evidence_need_mismatch,
        has_variant_coverage_mismatch,
        verified_literal_count,
    } = *signals;
    if has_unsupported_literals || has_unsupported_evidence_claim {
        QueryVerificationState::InsufficientEvidence
    } else if has_conflicting_evidence {
        QueryVerificationState::Conflicting
    } else if answer_is_verbatim_grounded
        && !has_intent_mismatch
        && !has_evidence_need_mismatch
        && !has_variant_coverage_mismatch
    {
        QueryVerificationState::Verified
    } else if verified_literal_count > 0
        || answer_is_verbatim_grounded
        || has_variant_coverage_mismatch
    {
        QueryVerificationState::PartiallySupported
    } else {
        QueryVerificationState::NotRun
    }
}

fn answer_mentions_multiple_document_variants(
    answer: &str,
    chunks: &[RuntimeMatchedChunk],
    evidence: &AuthoritativeAnswerEvidence,
) -> bool {
    let answer_literals = extract_answer_literals(answer);
    let answer_literal_keys = answer_literals
        .0
        .iter()
        .chain(answer_literals.1.iter())
        .map(|literal| normalize_verification_literal(literal))
        .filter(|literal| !literal.is_empty())
        .collect::<HashSet<_>>();
    let prose_anchors = source_local_prose_anchors(answer);
    let anchors = answer_literal_keys.union(&prose_anchors).cloned().collect::<HashSet<_>>();
    let mut anchor_documents = HashMap::<String, HashSet<Uuid>>::new();
    for chunk in chunks {
        record_source_variant_anchors(
            chunk.document_id,
            &chunk.source_text,
            &anchors,
            &mut anchor_documents,
        );
    }
    for block in &evidence.structured_blocks {
        record_source_variant_anchors(
            block.document_id,
            &format!("{}\n{}", block.text, block.normalized_text),
            &anchors,
            &mut anchor_documents,
        );
    }
    for fact in &evidence.technical_facts {
        record_source_variant_anchors(
            fact.document_id,
            &format!(
                "{}\n{}\n{}",
                fact.normalized_value_exact, fact.normalized_value_text, fact.display_value
            ),
            &anchors,
            &mut anchor_documents,
        );
    }
    anchor_documents
        .values()
        .filter(|document_ids| document_ids.len() == 1)
        .flat_map(HashSet::iter)
        .copied()
        .collect::<HashSet<_>>()
        .len()
        >= 2
}

fn record_source_variant_anchors(
    document_id: Uuid,
    source: &str,
    anchors: &HashSet<String>,
    anchor_documents: &mut HashMap<String, HashSet<Uuid>>,
) {
    let normalized = normalize_verification_literal(source);
    for anchor in anchors.iter().filter(|anchor| normalized.contains(*anchor)) {
        anchor_documents.entry(anchor.clone()).or_default().insert(document_id);
    }
}

fn source_local_prose_anchors(answer: &str) -> HashSet<String> {
    answer
        .split(['\n', '.', '!', '?', ';'])
        .map(strip_formal_list_prefix)
        .map(normalize_verification_literal)
        .filter(|anchor| anchor.chars().filter(|ch| ch.is_alphanumeric()).count() >= 24)
        .collect()
}

fn strip_formal_list_prefix(value: &str) -> &str {
    let trimmed = value.trim_start();
    let after_bullet = trimmed
        .strip_prefix('-')
        .or_else(|| trimmed.strip_prefix('*'))
        .map(str::trim_start)
        .unwrap_or(trimmed);
    let digit_count = after_bullet.chars().take_while(char::is_ascii_digit).count();
    if digit_count == 0 {
        return after_bullet;
    }
    after_bullet[digit_count..].trim_start_matches(['.', ')', ':', '-', ' ']).trim_start()
}

/// Inputs for persisting the final answer outcome, including the typed answer
/// kind when the caller knows it. The kind is additive diagnostic metadata:
/// unknown or absent values stay readable through `persisted_query_answer_outcome`.
pub(crate) struct QueryVerificationPersistence<'a> {
    pub(crate) state: &'a AppState,
    pub(crate) execution_id: Uuid,
    pub(crate) verification: &'a RuntimeAnswerVerification,
    pub(crate) answer_disposition: QueryAnswerDisposition,
    pub(crate) clarification: &'a QueryClarification,
    pub(crate) authoritative_evidence: &'a AuthoritativeAnswerEvidence,
    pub(crate) primary_answer_chunks: &'a [RuntimeMatchedChunk],
    pub(crate) assistant_grounding: &'a AssistantGroundingEvidence,
    pub(crate) answer_kind: Option<AnswerKind>,
}

pub(crate) async fn persist_query_verification(
    request: QueryVerificationPersistence<'_>,
) -> anyhow::Result<()> {
    let QueryVerificationPersistence {
        state,
        execution_id,
        verification,
        answer_disposition,
        clarification,
        authoritative_evidence,
        primary_answer_chunks,
        assistant_grounding,
        answer_kind,
    } = request;
    let bundle = state
        .context_store
        .get_bundle_by_query_execution(execution_id)
        .await
        .with_context(|| format!("failed to load context bundle for verification {execution_id}"))?
        .with_context(|| {
            format!("query context bundle is missing while finalizing execution {execution_id}")
        })?;
    let warnings_json = serde_json::to_value(&verification.warnings)
        .context("failed to serialize verification warnings")?;
    let candidate_summary = enrich_query_candidate_summary(
        bundle.candidate_summary.clone(),
        authoritative_evidence,
        primary_answer_chunks,
        assistant_grounding,
    );
    let candidate_summary = attach_query_answer_outcome(
        candidate_summary,
        answer_disposition,
        clarification,
        answer_kind,
    )?;
    let candidate_summary = super::semantic_verification::attach_semantic_verification(
        candidate_summary,
        verification.semantic_verification.as_ref(),
    )?;
    // A child report is readable by its own ID before the parent admits its evidence.
    if let Some(report) = &verification.semantic_verification
        && !report.sources.is_empty()
        && query_repository::is_portal_tool_child(&state.persistence.postgres, execution_id).await?
    {
        let documents = report
            .sources
            .iter()
            .map(|source| (source.document_id, Some(source.document_revision_id)))
            .collect::<Vec<_>>();
        anyhow::ensure!(
            query_repository::record_execution_protected_documents(
                &state.persistence.postgres,
                execution_id,
                bundle.workspace_id,
                bundle.library_id,
                &documents,
            )
            .await?,
            "child report sources are no longer current"
        );
    }
    let assembly_diagnostics = enrich_query_assembly_diagnostics(
        bundle.assembly_diagnostics.clone(),
        verification,
        answer_disposition,
        &candidate_summary,
        assistant_grounding,
    )?;
    let updated_bundle = state
        .context_store
        .update_bundle_state(BundleStateUpdate {
            bundle_id: bundle.bundle_id,
            bundle_state: &bundle.bundle_state,
            selected_fact_ids: &bundle.selected_fact_ids,
            verification_state: verification_state_label(verification.state),
            verification_warnings: warnings_json,
            freshness_snapshot: bundle.freshness_snapshot,
            candidate_summary,
            assembly_diagnostics,
        })
        .await
        .context("failed to persist query verification state")?;
    anyhow::ensure!(
        updated_bundle.is_some(),
        "query context bundle disappeared while persisting final answer outcome"
    );
    Ok(())
}

const ANSWER_DISPOSITION_SUMMARY_KEY: &str = "answerDisposition";
const ANSWER_CLARIFICATION_SUMMARY_KEY: &str = "answerClarification";
const ANSWER_KIND_SUMMARY_KEY: &str = "answerKind";

pub(crate) fn attach_query_answer_outcome(
    mut candidate_summary: serde_json::Value,
    answer_disposition: QueryAnswerDisposition,
    clarification: &QueryClarification,
    answer_kind: Option<AnswerKind>,
) -> anyhow::Result<serde_json::Value> {
    anyhow::ensure!(
        matches!(answer_disposition, QueryAnswerDisposition::Clarification)
            == clarification.required,
        "answer disposition and typed clarification metadata disagree"
    );
    let Some(object) = candidate_summary.as_object_mut() else {
        anyhow::bail!("query candidate summary is not a JSON object");
    };
    object.insert(
        ANSWER_DISPOSITION_SUMMARY_KEY.to_string(),
        serde_json::Value::String(answer_disposition.storage_label().to_string()),
    );
    if let Some(answer_kind) = answer_kind {
        object.insert(
            ANSWER_KIND_SUMMARY_KEY.to_string(),
            serde_json::Value::String(answer_kind.as_str().to_string()),
        );
    } else {
        object.remove(ANSWER_KIND_SUMMARY_KEY);
    }
    if clarification.required {
        object.insert(
            ANSWER_CLARIFICATION_SUMMARY_KEY.to_string(),
            serde_json::to_value(clarification)
                .context("failed to serialize typed query clarification")?,
        );
    } else {
        object.remove(ANSWER_CLARIFICATION_SUMMARY_KEY);
    }
    Ok(candidate_summary)
}

/// Whether the persisted outcome marks the visible body as the product's own
/// deterministic statement rather than a corpus-grounded claim. Read-side
/// consumers hide retrieval references for such an execution.
pub(crate) fn persisted_answer_is_system_statement(candidate_summary: &serde_json::Value) -> bool {
    candidate_summary.get(ANSWER_KIND_SUMMARY_KEY).and_then(serde_json::Value::as_str)
        == Some(AnswerKind::MissingExplicitDocument.as_str())
}

pub(crate) fn persisted_query_answer_outcome(
    candidate_summary: &serde_json::Value,
) -> anyhow::Result<(QueryAnswerDisposition, QueryClarification)> {
    let summary = candidate_summary
        .as_object()
        .context("persisted query candidate summary must be a JSON object")?;
    let disposition_value = summary
        .get(ANSWER_DISPOSITION_SUMMARY_KEY)
        .map(|value| value.as_str().context("persisted answer disposition must be a string"))
        .transpose()?;
    let disposition = match disposition_value {
        Some("factual_ready") => QueryAnswerDisposition::FactualReady,
        Some("safe_fallback") => QueryAnswerDisposition::SafeFallback,
        Some("clarification") => QueryAnswerDisposition::Clarification,
        // Persisted history must outlive individual enum variants. Unknown
        // values carry no current control semantics, so fail closed to the
        // neutral disposition instead of making the execution unreadable.
        Some("non_terminal") | Some(_) | None => QueryAnswerDisposition::NonTerminal,
    };
    if !matches!(disposition, QueryAnswerDisposition::Clarification) {
        anyhow::ensure!(
            !summary.contains_key(ANSWER_CLARIFICATION_SUMMARY_KEY),
            "persisted non-clarification disposition carries contradictory typed metadata"
        );
        return Ok((disposition, QueryClarification::default()));
    }
    let clarification = summary
        .get(ANSWER_CLARIFICATION_SUMMARY_KEY)
        .cloned()
        .context("persisted clarification disposition is missing typed metadata")
        .and_then(|value| {
            serde_json::from_value::<QueryClarification>(value)
                .context("failed to decode persisted typed clarification")
        })?;
    anyhow::ensure!(
        clarification.required,
        "persisted clarification disposition has required=false"
    );
    Ok((disposition, clarification))
}

fn verification_state_label(state: QueryVerificationState) -> &'static str {
    match state {
        QueryVerificationState::Verified => "verified",
        QueryVerificationState::PartiallySupported => "partially_supported",
        QueryVerificationState::Conflicting => "conflicting_evidence",
        QueryVerificationState::InsufficientEvidence => "insufficient_evidence",
        QueryVerificationState::Failed => "failed",
        QueryVerificationState::NotRun => "not_run",
    }
}

/// Unique chunk identities backing the final answer. The composed agent path
/// clears `chunk_rows` because bundle rows are not generator evidence, so the
/// admitted primary chunks carry its reference count; the ordinary path counts
/// a chunk present in both inputs once.
pub(crate) fn canonical_chunk_reference_count(
    evidence: &AuthoritativeAnswerEvidence,
    primary_answer_chunks: &[RuntimeMatchedChunk],
) -> usize {
    let mut chunk_ids =
        HashSet::with_capacity(evidence.chunk_rows.len() + primary_answer_chunks.len());
    chunk_ids.extend(evidence.chunk_rows.iter().map(|row| row.chunk_id));
    chunk_ids.extend(primary_answer_chunks.iter().map(|chunk| chunk.chunk_id));
    chunk_ids.len()
}

pub(crate) fn enrich_query_candidate_summary(
    candidate_summary: serde_json::Value,
    authoritative_evidence: &AuthoritativeAnswerEvidence,
    primary_answer_chunks: &[RuntimeMatchedChunk],
    assistant_grounding: &AssistantGroundingEvidence,
) -> serde_json::Value {
    let mut summary = candidate_summary;
    let Some(object) = summary.as_object_mut() else {
        return summary;
    };
    object.insert(
        "finalPreparedSegmentReferences".to_string(),
        serde_json::json!(authoritative_evidence.structured_blocks.len()),
    );
    object.insert(
        "finalTechnicalFactReferences".to_string(),
        serde_json::json!(authoritative_evidence.technical_facts.len()),
    );
    object.insert(
        "finalChunkReferences".to_string(),
        serde_json::json!(canonical_chunk_reference_count(
            authoritative_evidence,
            primary_answer_chunks,
        )),
    );
    object.insert(
        "finalAssistantDocumentReferences".to_string(),
        serde_json::json!(assistant_grounding.document_references.len()),
    );
    summary
}

pub(crate) fn enrich_query_assembly_diagnostics(
    assembly_diagnostics: serde_json::Value,
    verification: &RuntimeAnswerVerification,
    answer_disposition: QueryAnswerDisposition,
    candidate_summary: &serde_json::Value,
    assistant_grounding: &AssistantGroundingEvidence,
) -> anyhow::Result<serde_json::Value> {
    let mut diagnostics = assembly_diagnostics;
    anyhow::ensure!(
        assistant_grounding.document_references.is_empty() || diagnostics.is_object(),
        "selected assistant document references require object diagnostics"
    );
    let warnings = serde_json::to_value(&verification.warnings)
        .context("failed to serialize verification warnings for assembly diagnostics")?;
    let Some(object) = diagnostics.as_object_mut() else {
        return Ok(diagnostics);
    };
    object.insert(
        "verificationState".to_string(),
        serde_json::Value::String(verification_state_label(verification.state).to_string()),
    );
    object.insert("verificationWarnings".to_string(), warnings);
    object.insert(
        ANSWER_DISPOSITION_SUMMARY_KEY.to_string(),
        serde_json::Value::String(answer_disposition.storage_label().to_string()),
    );
    object.insert(
        "graphParticipation".to_string(),
        serde_json::json!({
            "entityReferenceCount": json_count(candidate_summary, "finalEntityReferences"),
            "relationReferenceCount": json_count(candidate_summary, "finalRelationReferences"),
            "graphBacked": json_count(candidate_summary, "finalEntityReferences") > 0
                || json_count(candidate_summary, "finalRelationReferences") > 0,
        }),
    );
    object.insert(
        "structuredEvidence".to_string(),
        serde_json::json!({
            "preparedSegmentReferenceCount": json_count(candidate_summary, "finalPreparedSegmentReferences"),
            "technicalFactReferenceCount": json_count(candidate_summary, "finalTechnicalFactReferences"),
            "chunkReferenceCount": json_count(candidate_summary, "finalChunkReferences"),
            "assistantDocumentReferenceCount": json_count(candidate_summary, "finalAssistantDocumentReferences"),
        }),
    );
    if !assistant_grounding.document_references.is_empty() {
        object.insert(
            "assistantGrounding".to_string(),
            serde_json::json!({
                "documentReferenceCount": assistant_grounding.document_references.len(),
                "documentReferences": assistant_grounding.document_references,
            }),
        );
    }
    Ok(diagnostics)
}

fn json_count(value: &serde_json::Value, key: &str) -> usize {
    value
        .get(key)
        .and_then(serde_json::Value::as_u64)
        .and_then(|count| usize::try_from(count).ok())
        .unwrap_or_default()
}
