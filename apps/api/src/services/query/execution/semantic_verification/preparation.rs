use std::collections::HashSet;

use ironrag_contracts::assistant::semantic_verification::{
    SEMANTIC_VERIFICATION_PROTOCOL_VERSION, SemanticAnswerUnit, SemanticByteSpan,
    SemanticEvidenceScope, SemanticFailureCode, SemanticNotRunReason, SemanticPreparationBound,
    SemanticPreparationLimit, SemanticSourceEntry, SemanticSourceLocator,
    SemanticVerificationOutcome, SemanticVerificationReport, SemanticWordCount,
};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::{
    MAX_ANSWER_UNITS, MAX_ANSWER_UTF8_BYTES, MAX_CAVEAT_UTF8_BYTES, MAX_EVIDENCE_PASSAGES,
    MAX_EVIDENCE_UTF8_BYTES, MAX_QUESTION_UTF8_BYTES, MAX_SOURCE_ENTRIES,
    PreparedSemanticVerification, SemanticClarification,
};

const PASSAGE_WINDOW_UTF8_BYTES: usize = 512;

/// Server-generated opaque handle for one exact contiguous UTF-8 span of an
/// authorized source. Only the handle and its exact text cross the provider
/// boundary; the model never supplies a quote, offset or identity.
#[derive(Debug, Clone)]
pub(crate) struct PreparedPassage {
    pub(crate) handle: String,
    pub(crate) source_id: String,
    pub(crate) span: SemanticByteSpan,
}

/// Authoritative complete-text identity from the upstream evidence owner.
/// A proof must refer to the canonical entire revision, not a selected excerpt.
#[derive(Debug, Clone)]
pub(crate) struct CompleteDocumentProof {
    pub(crate) canonical_text_sha256: String,
    pub(crate) canonical_utf8_bytes: usize,
}

/// The caller has already authorized this exact revision and extracted canonical
/// source text. This value grants no permission and strips no metadata wrappers:
/// callers must not pass metadata, tool envelopes or secrets as `text`.
#[derive(Debug, Clone)]
pub(crate) struct AuthorizedSemanticSource {
    pub(crate) document_id: Uuid,
    pub(crate) document_revision_id: Uuid,
    pub(crate) locator: SemanticSourceLocator,
    pub(crate) text: String,
    pub(crate) complete_document: Option<CompleteDocumentProof>,
}

/// Configured limit for a bound. Kept beside the constants so a persisted
/// measurement can be validated against the exact current limit.
pub(crate) fn configured_preparation_limit(bound: SemanticPreparationBound) -> u64 {
    match bound {
        SemanticPreparationBound::AnswerUtf8Bytes => MAX_ANSWER_UTF8_BYTES as u64,
        SemanticPreparationBound::QuestionUtf8Bytes => MAX_QUESTION_UTF8_BYTES as u64,
        SemanticPreparationBound::AnswerUnits => MAX_ANSWER_UNITS as u64,
        SemanticPreparationBound::SourceEntries => MAX_SOURCE_ENTRIES as u64,
        SemanticPreparationBound::EvidenceUtf8Bytes => MAX_EVIDENCE_UTF8_BYTES as u64,
    }
}

/// Builds the contract measurement for a bound that refused preparation. The
/// configured limit always comes from the canonical constant for that bound.
pub(crate) fn preparation_limit(
    bound: SemanticPreparationBound,
    actual: usize,
) -> SemanticPreparationLimit {
    SemanticPreparationLimit {
        bound,
        actual: u64::try_from(actual).unwrap_or(u64::MAX),
        limit: configured_preparation_limit(bound),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(crate) enum SemanticPreparationError {
    #[error("no nonempty answer is available")]
    EmptyAnswer,
    #[error("no authorized source text is available")]
    NoEvidence,
    #[error("answer exceeds the UTF-8 byte limit ({0:?})")]
    AnswerTooLarge(SemanticPreparationLimit),
    #[error("question exceeds the UTF-8 byte limit ({0:?})")]
    QuestionTooLarge(SemanticPreparationLimit),
    #[error("answer exceeds the exhaustive unit limit ({0:?})")]
    TooManyUnits(SemanticPreparationLimit),
    #[error("source entry count exceeds its limit ({0:?})")]
    TooManySources(SemanticPreparationLimit),
    #[error("source text exceeds the aggregate UTF-8 byte limit ({0:?})")]
    EvidenceTooLarge(SemanticPreparationLimit),
    #[error("source text, identity or locator is invalid")]
    InvalidSource,
    #[error("complete document proof does not match the canonical text and locator")]
    InvalidCompleteDocumentProof,
    #[error("duplicate source entry")]
    DuplicateSource,
    #[error("clarification input is invalid")]
    InvalidClarification,
}

impl SemanticPreparationError {
    pub(crate) fn limit_measurement(self) -> Option<SemanticPreparationLimit> {
        match self {
            Self::AnswerTooLarge(measurement)
            | Self::QuestionTooLarge(measurement)
            | Self::TooManyUnits(measurement)
            | Self::TooManySources(measurement)
            | Self::EvidenceTooLarge(measurement) => Some(measurement),
            Self::EmptyAnswer
            | Self::NoEvidence
            | Self::InvalidSource
            | Self::InvalidCompleteDocumentProof
            | Self::DuplicateSource
            | Self::InvalidClarification => None,
        }
    }
}

pub(super) fn sha256(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn framed_hash(fields: &[&[u8]]) -> String {
    let mut hash = Sha256::new();
    for field in fields {
        hash.update((field.len() as u64).to_be_bytes());
        hash.update(field);
    }
    hex::encode(hash.finalize())
}

// The byte encoding is explicit and independent of JSON object ordering.
pub(super) fn source_identity_hash(
    source: &AuthorizedSemanticSource,
    scope: SemanticEvidenceScope,
) -> String {
    let (kind, locator) = match &source.locator {
        SemanticSourceLocator::Chunk { chunk_id } => {
            (b"chunk".as_slice(), chunk_id.as_bytes().to_vec())
        }
        SemanticSourceLocator::Segment { segment_id } => {
            (b"segment".as_slice(), segment_id.as_bytes().to_vec())
        }
        SemanticSourceLocator::DocumentSlice { start, end } => {
            let mut bytes = (*start as u64).to_be_bytes().to_vec();
            bytes.extend_from_slice(&(*end as u64).to_be_bytes());
            (b"document_slice".as_slice(), bytes)
        }
    };
    framed_hash(&[
        b"ironrag-semantic-source",
        &SEMANTIC_VERIFICATION_PROTOCOL_VERSION.to_be_bytes(),
        source.document_id.as_bytes(),
        source.document_revision_id.as_bytes(),
        kind,
        &locator,
        match scope {
            SemanticEvidenceScope::SelectedExcerpt => b"selected_excerpt",
            SemanticEvidenceScope::CompleteDocument => b"complete_document",
        },
        source.text.as_bytes(),
    ])
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) fn prepare(
    question: &str,
    answer: &str,
    authorized_sources: Vec<AuthorizedSemanticSource>,
) -> Result<PreparedSemanticVerification, SemanticPreparationError> {
    prepare_with_clarifications(question, answer, authorized_sources, Vec::new())
}

pub(crate) fn prepare_with_clarifications(
    question: &str,
    answer: &str,
    authorized_sources: Vec<AuthorizedSemanticSource>,
    clarifications: Vec<SemanticClarification>,
) -> Result<PreparedSemanticVerification, SemanticPreparationError> {
    prepare_with_word_counts_and_clarifications(
        question,
        answer,
        authorized_sources,
        Vec::new(),
        clarifications,
    )
}

#[cfg(test)]
pub(super) fn prepare_with_word_counts(
    question: &str,
    answer: &str,
    authorized_sources: Vec<AuthorizedSemanticSource>,
    word_counts: Vec<SemanticWordCount>,
) -> Result<PreparedSemanticVerification, SemanticPreparationError> {
    prepare_with_word_counts_and_clarifications(
        question,
        answer,
        authorized_sources,
        word_counts,
        Vec::new(),
    )
}

/// Prepare every nonempty line/block of the exact answer. Blank separators are
/// retained in adjacent spans, so units concatenate to the original bytes with
/// no uncovered assertion or normalization. Oversized input is refused, not cut.
pub(super) fn prepare_with_word_counts_and_clarifications(
    question: &str,
    answer: &str,
    authorized_sources: Vec<AuthorizedSemanticSource>,
    mut word_counts: Vec<SemanticWordCount>,
    clarifications: Vec<SemanticClarification>,
) -> Result<PreparedSemanticVerification, SemanticPreparationError> {
    validate_clarifications(&clarifications)?;
    if answer.len() > MAX_ANSWER_UTF8_BYTES {
        return Err(SemanticPreparationError::AnswerTooLarge(preparation_limit(
            SemanticPreparationBound::AnswerUtf8Bytes,
            answer.len(),
        )));
    }
    if question.len() > MAX_QUESTION_UTF8_BYTES {
        return Err(SemanticPreparationError::QuestionTooLarge(preparation_limit(
            SemanticPreparationBound::QuestionUtf8Bytes,
            question.len(),
        )));
    }
    if answer.trim().is_empty() {
        return Err(SemanticPreparationError::EmptyAnswer);
    }
    if authorized_sources.is_empty() && word_counts.is_empty() {
        return Err(SemanticPreparationError::NoEvidence);
    }
    let entries = authorized_sources.len() + word_counts.len();
    if entries > MAX_SOURCE_ENTRIES {
        return Err(SemanticPreparationError::TooManySources(preparation_limit(
            SemanticPreparationBound::SourceEntries,
            entries,
        )));
    }
    let answer_sha256 = sha256(answer.as_bytes());
    validate_evidence_bytes(
        authorized_sources
            .iter()
            .filter(|source| !source.text.trim().is_empty())
            .map(|source| source.text.len()),
        &word_counts,
    )?;
    let sources = prepare_sources(authorized_sources)?;
    if sources.is_empty() && word_counts.is_empty() {
        return Err(SemanticPreparationError::NoEvidence);
    }
    word_counts.sort_unstable_by(|a, b| a.evidence_id.cmp(&b.evidence_id));
    if word_counts.windows(2).any(|pair| pair[0].evidence_id == pair[1].evidence_id) {
        return Err(SemanticPreparationError::DuplicateSource);
    }
    let units = prepare_units(answer, &answer_sha256, &word_counts, &sources)?;
    let manifest_sha256 = manifest_sha256(&sources, &word_counts);
    let passages = prepare_passages(&sources);
    Ok(PreparedSemanticVerification {
        question: question.to_owned(),
        question_sha256: sha256(question.as_bytes()),
        answer_sha256,
        manifest_sha256,
        units,
        sources,
        word_counts,
        clarifications,
        passages,
    })
}

fn validate_clarifications(
    clarifications: &[SemanticClarification],
) -> Result<(), SemanticPreparationError> {
    let mut clarification_ids = HashSet::new();
    let mut candidate_ids = HashSet::new();
    for clarification in clarifications {
        if clarification.clarification_id.is_empty()
            || !clarification_ids.insert(clarification.clarification_id.as_str())
            || clarification.question.len() > MAX_QUESTION_UTF8_BYTES
        {
            return Err(SemanticPreparationError::InvalidClarification);
        }
        for candidate in &clarification.candidates {
            if candidate.candidate_id.is_empty()
                || !candidate_ids.insert(candidate.candidate_id.as_str())
                || candidate.label.len() > MAX_CAVEAT_UTF8_BYTES
            {
                return Err(SemanticPreparationError::InvalidClarification);
            }
        }
    }
    Ok(())
}

pub(super) fn manifest_sha256(
    sources: &[SemanticSourceEntry],
    word_counts: &[SemanticWordCount],
) -> String {
    let mut fields = vec![b"ironrag-semantic-manifest".as_slice()];
    for source in sources {
        fields.push(source.source_id.as_bytes());
    }
    fields.extend(word_counts.iter().map(|count| count.evidence_id.as_bytes()));
    framed_hash(&fields)
}

/// Record a refusal to prepare, not a judgment of omitted or invalid evidence.
/// Only hashes of the raw question/answer are retained. The empty canonical
/// manifest and empty units explicitly state that no semantic request existed.
pub(crate) fn preparation_failure_report(
    question: &str,
    answer: &str,
    error: SemanticPreparationError,
    elapsed_ms: u64,
) -> SemanticVerificationReport {
    let outcome = match error {
        SemanticPreparationError::EmptyAnswer => {
            SemanticVerificationOutcome::NotRun { reason: SemanticNotRunReason::EmptyAnswer }
        }
        SemanticPreparationError::NoEvidence => {
            SemanticVerificationOutcome::NotRun { reason: SemanticNotRunReason::NoEvidence }
        }
        SemanticPreparationError::AnswerTooLarge(_)
        | SemanticPreparationError::QuestionTooLarge(_)
        | SemanticPreparationError::TooManyUnits(_)
        | SemanticPreparationError::TooManySources(_)
        | SemanticPreparationError::EvidenceTooLarge(_) => {
            SemanticVerificationOutcome::NotRun { reason: SemanticNotRunReason::InputLimitExceeded }
        }
        SemanticPreparationError::InvalidSource
        | SemanticPreparationError::InvalidCompleteDocumentProof
        | SemanticPreparationError::DuplicateSource
        | SemanticPreparationError::InvalidClarification => {
            SemanticVerificationOutcome::Failed { code: SemanticFailureCode::InvalidProvenance }
        }
    };
    SemanticVerificationReport {
        protocol_version: SEMANTIC_VERIFICATION_PROTOCOL_VERSION,
        question_sha256: sha256(question.as_bytes()),
        checked_answer_sha256: sha256(answer.as_bytes()),
        visible_answer_sha256: None,
        evidence_manifest_sha256: manifest_sha256(&[], &[]),
        answer_units: Vec::new(),
        sources: Vec::new(),
        word_counts: Vec::new(),
        elapsed_ms,
        provider_call_id: None,
        preparation_limit: error.limit_measurement(),
        required_verbatim: Vec::new(),
        outcome,
    }
}

fn sentence_spans(answer: &str) -> Vec<SemanticByteSpan> {
    let mut spans: Vec<SemanticByteSpan> = Vec::new();
    let mut start = 0usize;
    let mut cursor = 0usize;
    while cursor < answer.len() {
        let ch = answer[cursor..].chars().next().expect("cursor is a char boundary");
        // A dot between digits is a decimal separator, not the end of the
        // assertion: splitting "28.6 s" would create an orphan "6 s" unit
        // that cannot carry the evidence of the sentence it came from.
        let decimal_point = ch == '.'
            && answer[..cursor].chars().next_back().is_some_and(|before| before.is_ascii_digit())
            && answer[cursor + 1..].chars().next().is_some_and(|after| after.is_ascii_digit());
        let boundary = matches!(ch, '!' | '?') || ch == '\n' || (ch == '.' && !decimal_point);
        if !boundary {
            cursor += ch.len_utf8();
            continue;
        }
        let mut end = cursor + ch.len_utf8();
        if ch != '\n' {
            while let Some(next) = answer[end..].chars().next() {
                if matches!(next, '”' | '’' | '"' | '\'' | ')' | ']' | '}' | '»') {
                    end += next.len_utf8();
                } else {
                    break;
                }
            }
        }
        while end < answer.len() {
            let next = answer[end..].chars().next().expect("end is a char boundary");
            if next.is_whitespace() {
                end += next.len_utf8();
            } else {
                break;
            }
        }
        // A leading whitespace-only run belongs to the first real sentence,
        // not to a unit of its own.
        if !answer[start..end].trim().is_empty() {
            spans.push(SemanticByteSpan { start, end });
            start = end;
        }
        cursor = end;
    }
    if start < answer.len() {
        if let Some(last) = spans.last_mut() {
            if answer[start..].trim().is_empty() {
                last.end = answer.len();
            } else {
                spans.push(SemanticByteSpan { start, end: answer.len() });
            }
        } else {
            spans.push(SemanticByteSpan { start, end: answer.len() });
        }
    }
    spans
}

fn is_citation_only_span(text: &str) -> bool {
    let trimmed = text.trim();
    let inner = trimmed
        .strip_prefix('(')
        .and_then(|value| value.strip_suffix(')'))
        .map(str::trim)
        .unwrap_or(trimmed);
    let inner = inner
        .strip_prefix('`')
        .and_then(|value| value.strip_suffix('`'))
        .map(str::trim)
        .unwrap_or(inner);
    inner.split_once('@').is_some_and(|(document, revision)| {
        Uuid::parse_str(document).is_ok() && Uuid::parse_str(revision).is_ok()
    })
}

fn merge_trailing_citation_units(answer: &str, spans: &mut Vec<SemanticByteSpan>) {
    let mut merged: Vec<SemanticByteSpan> = Vec::with_capacity(spans.len());
    for span in spans.drain(..) {
        if is_citation_only_span(&answer[span.start..span.end]) {
            if let Some(previous) = merged.last_mut() {
                previous.end = span.end;
                continue;
            }
        }
        merged.push(span);
    }
    *spans = merged;
}

/// Previous paragraph/line grouping, used when a long answer would exceed the
/// unit cap. It is contiguous and exhaustive like the sentence pass.
fn line_spans(answer: &str) -> Vec<SemanticByteSpan> {
    let mut spans: Vec<SemanticByteSpan> = Vec::new();
    let mut offset = 0usize;
    let mut start = 0usize;
    let mut pending_nonempty = false;
    for line in answer.split_inclusive('\n') {
        if !line.trim().is_empty() {
            if pending_nonempty {
                spans.push(SemanticByteSpan { start, end: offset });
                start = offset;
            }
            pending_nonempty = true;
        }
        offset += line.len();
    }
    spans.push(SemanticByteSpan { start, end: answer.len() });
    spans
}

pub(super) fn prepare_units(
    answer: &str,
    answer_sha256: &str,
    word_counts: &[SemanticWordCount],
    sources: &[SemanticSourceEntry],
) -> Result<Vec<SemanticAnswerUnit>, SemanticPreparationError> {
    let mut spans = sentence_spans(answer);
    merge_trailing_citation_units(answer, &mut spans);
    if spans.len() > MAX_ANSWER_UNITS {
        spans = line_spans(answer);
    } else if !word_counts.is_empty() && spans.len() > 1 {
        // A typed claim must fit in one unit even when its filename contains
        // sentence punctuation. Never join across rows or include adjacent prose.
        let rows: Vec<_> = line_spans(answer)
            .into_iter()
            .filter(|row| {
                super::word_count::is_document_count_line(
                    &answer[row.start..row.end],
                    word_counts,
                    sources,
                )
            })
            .collect();
        spans.dedup_by(|next, previous| {
            if rows.iter().any(|row| row.start <= previous.start && next.start < row.end) {
                previous.end = next.end;
                return true;
            }
            false
        });
    }
    if spans.len() > MAX_ANSWER_UNITS {
        return Err(SemanticPreparationError::TooManyUnits(preparation_limit(
            SemanticPreparationBound::AnswerUnits,
            spans.len(),
        )));
    }
    Ok(spans
        .into_iter()
        .map(|span| SemanticAnswerUnit {
            unit_id: format!(
                "u_{}",
                framed_hash(&[
                    b"ironrag-semantic-unit",
                    answer_sha256.as_bytes(),
                    &(span.start as u64).to_be_bytes(),
                    &(span.end as u64).to_be_bytes()
                ])
            ),
            text: answer[span.start..span.end].to_owned(),
            span,
        })
        .collect())
}

pub(super) fn validate_evidence_bytes(
    source_sizes: impl Iterator<Item = usize>,
    word_counts: &[SemanticWordCount],
) -> Result<(), SemanticPreparationError> {
    let bytes = source_sizes
        .chain(word_counts.iter().map(|count| super::word_count::breakdown_bytes(&count.documents)))
        .fold(0, usize::saturating_add);
    if bytes > MAX_EVIDENCE_UTF8_BYTES {
        return Err(SemanticPreparationError::EvidenceTooLarge(preparation_limit(
            SemanticPreparationBound::EvidenceUtf8Bytes,
            bytes,
        )));
    }
    Ok(())
}

fn prepare_sources(
    authorized_sources: Vec<AuthorizedSemanticSource>,
) -> Result<Vec<SemanticSourceEntry>, SemanticPreparationError> {
    let mut sources = Vec::with_capacity(authorized_sources.len());
    let mut seen = HashSet::new();
    for source in authorized_sources {
        // An empty selected source carries no evidence. Dropping it is not a
        // provenance failure; a set with no usable source becomes NoEvidence.
        if source.text.trim().is_empty() {
            continue;
        }
        let entry = prepare_source(source)?;
        if !seen.insert(entry.source_id.clone()) {
            return Err(SemanticPreparationError::DuplicateSource);
        }
        sources.push(entry);
    }
    sources.sort_by(|a, b| a.source_id.cmp(&b.source_id));
    Ok(sources)
}

// Passage boundaries do not affect answer-unit IDs. Citations bind exact byte spans.
fn evidence_sentence_spans(text: &str) -> Vec<SemanticByteSpan> {
    let mut spans = sentence_spans(text);
    spans.dedup_by(|next, previous| {
        let left = &text[previous.start..previous.end];
        let right = &text[next.start..next.end];
        let inside_token = left.ends_with(['.', '?'])
            && right.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_');
        let line_prefix = text[..previous.start].trim_end_matches([' ', '\t']);
        let numbered_step = (line_prefix.is_empty() || line_prefix.ends_with('\n'))
            && left
                .trim_start()
                .trim_end_matches([' ', '\t'])
                .strip_suffix('.')
                .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()));
        if inside_token || numbered_step {
            previous.end = next.end;
            return true;
        }
        false
    });
    spans
}

/// Partition every authorized source into bounded, exhaustive, non-overlapping
/// passage spans. Sentence boundaries are preferred; coarser generic boundaries
/// keep the total handle count bounded. Concatenated passages reproduce every
/// source byte exactly once, so the provider never sees duplicated or missing text.
pub(crate) fn prepare_passages(sources: &[SemanticSourceEntry]) -> Vec<PreparedPassage> {
    let levels: [fn(&str) -> Vec<SemanticByteSpan>; 3] =
        [evidence_sentence_spans, line_spans, window_spans];
    let mut selected = Vec::new();
    for level in levels {
        selected = sources.iter().map(|source| level(&source.text)).collect();
        if selected.iter().map(Vec::len).sum::<usize>() <= MAX_EVIDENCE_PASSAGES {
            break;
        }
    }
    let mut passages = Vec::new();
    for (source, spans) in sources.iter().zip(selected) {
        for span in spans {
            let handle = format!("p_{}", passages.len() + 1);
            passages.push(PreparedPassage { handle, source_id: source.source_id.clone(), span });
        }
    }
    passages
}

/// Last-resort generic partition: fixed-size windows cut only at UTF-8
/// character boundaries, so an oversized or unbounded sentence still yields
/// exact contiguous spans instead of one unsplittable passage.
fn window_spans(text: &str) -> Vec<SemanticByteSpan> {
    let mut spans = Vec::new();
    let mut start = 0usize;
    while start < text.len() {
        let mut end = (start + PASSAGE_WINDOW_UTF8_BYTES).min(text.len());
        while end < text.len() && !text.is_char_boundary(end) {
            end -= 1;
        }
        if end == start {
            end =
                text[start..].chars().next().map(|ch| start + ch.len_utf8()).unwrap_or(text.len());
        }
        spans.push(SemanticByteSpan { start, end });
        start = end;
    }
    spans
}

fn prepare_source(
    source: AuthorizedSemanticSource,
) -> Result<SemanticSourceEntry, SemanticPreparationError> {
    if source.text.trim().is_empty()
        || source.document_id.is_nil()
        || source.document_revision_id.is_nil()
    {
        return Err(SemanticPreparationError::InvalidSource);
    }
    match &source.locator {
        SemanticSourceLocator::Chunk { chunk_id } if chunk_id.is_nil() => {
            return Err(SemanticPreparationError::InvalidSource);
        }
        SemanticSourceLocator::Segment { segment_id } if segment_id.is_nil() => {
            return Err(SemanticPreparationError::InvalidSource);
        }
        SemanticSourceLocator::DocumentSlice { start, end }
            if end.checked_sub(*start) != Some(source.text.len()) =>
        {
            return Err(SemanticPreparationError::InvalidSource);
        }
        _ => {}
    }
    let text_sha256 = sha256(source.text.as_bytes());
    let scope = if let Some(proof) = &source.complete_document {
        if proof.canonical_text_sha256 != text_sha256
            || proof.canonical_utf8_bytes != source.text.len()
            || source.locator
                != (SemanticSourceLocator::DocumentSlice { start: 0, end: source.text.len() })
        {
            return Err(SemanticPreparationError::InvalidCompleteDocumentProof);
        }
        SemanticEvidenceScope::CompleteDocument
    } else {
        SemanticEvidenceScope::SelectedExcerpt
    };
    let source_id = format!("s_{}", source_identity_hash(&source, scope));
    Ok(SemanticSourceEntry {
        source_id,
        document_id: source.document_id,
        document_revision_id: source.document_revision_id,
        locator: source.locator,
        scope,
        text_sha256,
        text: source.text,
    })
}
