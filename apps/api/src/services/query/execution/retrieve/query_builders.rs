use super::{
    BTreeSet, EvidenceNeed, LiteralKind, MAX_GRAPH_EVIDENCE_DB_TEXT_QUERIES, QueryIR,
    RuntimeMatchedChunk, RuntimeQueryPlan, SETUP_FOCUS_DOCUMENT_CHUNK_CAP, Uuid, repositories,
    request_safe_query, strip_leading_question_marker, technical_literal_focus_keyword_segments,
};
use std::collections::VecDeque;

/// Hard cap on the number of lexical searches dispatched per query. Every
/// additional query is a full `search_chunks` round-trip; with a ~500 ms p50 per query and a
/// 1000+ document corpus, a 10-query fan-out added 5–8 s of
/// retrieval latency even when every query returned zero hits.
/// Eight is the empirical sweet spot: enough to carry multiple focus
/// segments through the lexical path when vector search might miss, while
/// the bounded four-wide fan-out keeps wall-clock inside the coordinator's
/// budget without allowing one turn to monopolize the pool. Anything above 8 returned diminishing
/// recall for order-of-magnitude more latency.
pub(super) const MAX_LEXICAL_QUERIES: usize = 8;
pub(super) const MAX_CONCURRENT_LEXICAL_QUERIES: usize = 4;
pub(super) const MAX_GRAPH_EVIDENCE_TEXT_QUERIES: usize = 8;

/// Maximum number of chunks from a single document the retriever is
/// allowed to surface in its final hit list. Two chunks (typically one
/// for context + one for the actual answer) gives the answer model
/// enough signal while preserving top-k diversity. Higher caps let a
/// single over-tokenised document drown out every other candidate.
pub(super) const MAX_CHUNKS_PER_DOCUMENT: usize = 2;

/// Caps the number of chunks from any single `document_id` in a
/// retrieval result. Preserves the input order (which reflects the
/// caller's merged score ranking): walks the list, admits each chunk
/// only if its document has fewer than `max_per_doc` chunks already
/// admitted. Keeps all single-document results if one only has < N
/// chunks (no silent drop of legitimate results).
///
/// When the compiled IR carries a typed `evidence_need`, the candidates of
/// each document are first reordered inside that document's own slots so
/// chunks carrying the requested structural evidence are admitted first. The
/// per-document cap, the setup-focus budget and cross-document order are
/// unchanged.
pub(super) fn diversify_chunks_by_document(
    chunks: Vec<RuntimeMatchedChunk>,
    max_per_doc: usize,
    setup_focus_document_ids: &BTreeSet<Uuid>,
    query_ir: Option<&QueryIR>,
) -> Vec<RuntimeMatchedChunk> {
    if max_per_doc == 0 {
        return chunks;
    }
    let chunks = order_chunks_by_document_evidence_need(chunks, query_ir);
    let mut counts: std::collections::HashMap<Uuid, usize> =
        std::collections::HashMap::with_capacity(chunks.len());
    let mut out = Vec::with_capacity(chunks.len());
    let mut setup_focus_count = 0usize;
    for chunk in chunks {
        let setup_focus_document = setup_focus_document_ids.contains(&chunk.document_id);
        let document_cap = if setup_focus_document {
            SETUP_FOCUS_DOCUMENT_CHUNK_CAP.max(max_per_doc)
        } else {
            max_per_doc
        };
        if setup_focus_document && setup_focus_count >= SETUP_FOCUS_DOCUMENT_CHUNK_CAP {
            continue;
        }
        let count = counts.entry(chunk.document_id).or_insert(0);
        if *count >= document_cap {
            continue;
        }
        *count += 1;
        if setup_focus_document {
            setup_focus_count = setup_focus_count.saturating_add(1);
        }
        out.push(chunk);
    }
    out
}

/// ISO-8601 calendar dates (`YYYY-MM-DD`, including the date part of an
/// RFC3339 timestamp) present in `text`, in source order.
///
/// Structural only: a shape check plus calendar validity. No natural-language
/// date vocabulary is recognised at this layer.
pub(crate) fn explicit_calendar_dates(text: &str) -> Vec<chrono::NaiveDate> {
    let bytes = text.as_bytes();
    let mut dates = Vec::new();
    let mut index = 0;
    while index + 10 <= bytes.len() {
        if let Some(date) = calendar_date_at(bytes, index) {
            dates.push(date);
            index += 10;
        } else {
            index += 1;
        }
    }
    dates
}

fn calendar_date_at(bytes: &[u8], start: usize) -> Option<chrono::NaiveDate> {
    let candidate = bytes.get(start..start + 10)?;
    let shaped = candidate[..4].iter().all(u8::is_ascii_digit)
        && candidate[4] == b'-'
        && candidate[5..7].iter().all(u8::is_ascii_digit)
        && candidate[7] == b'-'
        && candidate[8..10].iter().all(u8::is_ascii_digit);
    let bounded_left =
        start.checked_sub(1).is_none_or(|previous| !bytes[previous].is_ascii_digit());
    let bounded_right = bytes.get(start + 10).is_none_or(|next| !next.is_ascii_digit());
    if !shaped || !bounded_left || !bounded_right {
        return None;
    }
    let digits = |range: std::ops::Range<usize>| -> u32 {
        candidate[range].iter().fold(0, |value, digit| value * 10 + u32::from(digit - b'0'))
    };
    chrono::NaiveDate::from_ymd_opt(i32::try_from(digits(0..4)).ok()?, digits(5..7), digits(8..10))
}

/// `true` when `text` carries a version-shaped token: two or more numeric
/// groups separated by dots (`4.5.1`, `1.2`). Structural only.
pub(crate) fn text_has_version_shaped_token(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if !bytes[index].is_ascii_digit() {
            index += 1;
            continue;
        }
        let mut cursor = index;
        let mut groups = 0usize;
        loop {
            while cursor < bytes.len() && bytes[cursor].is_ascii_digit() {
                cursor += 1;
            }
            groups += 1;
            if cursor + 1 < bytes.len()
                && bytes[cursor] == b'.'
                && bytes[cursor + 1].is_ascii_digit()
            {
                cursor += 1;
            } else {
                break;
            }
        }
        if groups >= 2 {
            return true;
        }
        index = cursor;
    }
    false
}

/// `true` when `text` carries the structural evidence a typed
/// [`EvidenceNeed`] asks for. `version_literals` are the queried version
/// literals; the version shape is accepted when none were compiled.
pub(crate) fn text_satisfies_evidence_need(
    evidence_need: EvidenceNeed,
    version_literals: &[String],
    text: &str,
) -> bool {
    match evidence_need {
        EvidenceNeed::None => true,
        EvidenceNeed::Version => {
            version_literals.iter().any(|literal| text_contains_version_literal(text, literal))
                || text_has_version_shaped_token(text)
        }
        EvidenceNeed::CurrentState | EvidenceNeed::Completion | EvidenceNeed::Date => {
            !explicit_calendar_dates(text).is_empty()
        }
    }
}

fn text_contains_version_literal(text: &str, literal: &str) -> bool {
    let literal = literal.trim();
    !literal.is_empty() && text.contains(literal)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct EvidenceOrderKey {
    rank: u8,
    date: Option<chrono::NaiveDate>,
}

fn evidence_order_key(
    evidence_need: EvidenceNeed,
    version_literals: &[String],
    text: &str,
) -> EvidenceOrderKey {
    match evidence_need {
        EvidenceNeed::Version => {
            let rank = if version_literals
                .iter()
                .any(|literal| text_contains_version_literal(text, literal))
            {
                0
            } else if text_has_version_shaped_token(text) {
                1
            } else {
                2
            };
            EvidenceOrderKey { rank, date: None }
        }
        EvidenceNeed::CurrentState | EvidenceNeed::Completion | EvidenceNeed::Date => {
            let date = explicit_calendar_dates(text).into_iter().max();
            EvidenceOrderKey { rank: if date.is_some() { 0 } else { 2 }, date }
        }
        EvidenceNeed::None => EvidenceOrderKey { rank: 0, date: None },
    }
}

fn compare_evidence_order_keys(
    evidence_need: EvidenceNeed,
    left: &EvidenceOrderKey,
    right: &EvidenceOrderKey,
) -> std::cmp::Ordering {
    left.rank.cmp(&right.rank).then_with(|| {
        if matches!(evidence_need, EvidenceNeed::CurrentState | EvidenceNeed::Completion) {
            // Prefer the later explicit date when a document has several.
            right.date.cmp(&left.date)
        } else {
            std::cmp::Ordering::Equal
        }
    })
}

/// Reorders candidates inside each document group so the structural evidence
/// outranks plain score order, keeping every document's original slots and the
/// merged order of equally ranked chunks.
fn order_chunks_by_document_evidence_need(
    chunks: Vec<RuntimeMatchedChunk>,
    query_ir: Option<&QueryIR>,
) -> Vec<RuntimeMatchedChunk> {
    let Some(query_ir) = query_ir else {
        return chunks;
    };
    let evidence_need = query_ir.evidence_need;
    if !evidence_need.is_typed() {
        return chunks;
    }
    let version_literals = query_ir
        .literal_constraints
        .iter()
        .filter(|literal| literal.kind == LiteralKind::Version)
        .map(|literal| literal.text.clone())
        .collect::<Vec<_>>();

    let mut document_slots = Vec::with_capacity(chunks.len());
    let mut per_document = std::collections::HashMap::<Uuid, VecDeque<RuntimeMatchedChunk>>::new();
    for chunk in chunks {
        document_slots.push(chunk.document_id);
        per_document.entry(chunk.document_id).or_default().push_back(chunk);
    }
    for document_chunks in per_document.values_mut() {
        let mut listed = document_chunks.drain(..).collect::<Vec<_>>();
        order_document_chunks(&mut listed, evidence_need, &version_literals);
        document_chunks.extend(listed);
    }
    document_slots
        .into_iter()
        .filter_map(|document_id| per_document.get_mut(&document_id).and_then(VecDeque::pop_front))
        .collect()
}

/// Stable per-document ordering: evidence-carrying chunks first, then the
/// caller's merged order. Never derives order from `chunk_index`, and leaves
/// the order untouched when no candidate carries the requested evidence.
fn order_document_chunks(
    chunks: &mut Vec<RuntimeMatchedChunk>,
    evidence_need: EvidenceNeed,
    version_literals: &[String],
) {
    if chunks.len() < 2
        || !chunks.iter().any(|chunk| {
            text_satisfies_evidence_need(evidence_need, version_literals, &chunk.source_text)
        })
    {
        return;
    }
    let mut keyed = chunks
        .drain(..)
        .map(|chunk| {
            let key = evidence_order_key(evidence_need, version_literals, &chunk.source_text);
            (key, chunk)
        })
        .collect::<Vec<_>>();
    keyed.sort_by(|(left, _), (right, _)| compare_evidence_order_keys(evidence_need, left, right));
    chunks.extend(keyed.into_iter().map(|(_, chunk)| chunk));
}

pub(crate) fn build_lexical_queries(
    question: &str,
    plan: &RuntimeQueryPlan,
    query_ir_focus_queries: &[String],
    query_ir: Option<&QueryIR>,
) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut queries = Vec::new();

    let mut push_query = |value: String, queries: &mut Vec<String>| {
        if queries.len() >= MAX_LEXICAL_QUERIES {
            return;
        }
        let normalized = value.trim().to_string();
        if normalized.is_empty() || !seen.insert(normalized.clone()) {
            return;
        }
        queries.push(normalized);
    };

    // Priority 1 — the raw user question. The full-text analyzer already
    // splits it into relevant tokens; this is the
    // highest-signal query and must always go first.
    let retrieval_question = strip_leading_question_marker(question);
    push_query(retrieval_question.to_string(), &mut queries);

    // Priority 2 — IR focus spans. The compiler has already isolated
    // the entities and literals the user cares about, so these short
    // queries rescue rare exact tokens that a broad sentence-level BM25
    // query can drown in common words.
    for focus in query_ir_focus_queries {
        push_query(focus.clone(), &mut queries);
    }

    // Priority 3 — the plan's combined hi + lo keyword phrase.
    push_query(request_safe_query(plan), &mut queries);

    // Priority 4 — for exact-literal technical queries (port numbers,
    // error codes, config keys), push focus segments for narrow recall.
    // The focus-keyword helper is still useful when the compiler did
    // not emit typed literal constraints: it degrades to structural
    // token segments without hard-coded vocabulary.
    if plan.intent_profile.exact_literal_technical {
        for segment in technical_literal_focus_keyword_segments(retrieval_question, query_ir) {
            push_query(segment.join(" "), &mut queries);
        }
    }

    // Priority 5 — plan-derived keyword variants. Hi/lo splits first
    // (they collapse the user's question to normalized nouns),
    // then individual keywords for narrow-tail recall on corpora
    // where the vector space is sparse.
    if !plan.high_level_keywords.is_empty() {
        push_query(plan.high_level_keywords.join(" "), &mut queries);
    }
    if !plan.low_level_keywords.is_empty() {
        push_query(plan.low_level_keywords.join(" "), &mut queries);
    }
    if plan.keywords.len() > 1 {
        push_query(plan.keywords.join(" "), &mut queries);
    }
    for keyword in plan.keywords.iter().take(MAX_LEXICAL_QUERIES) {
        push_query(keyword.clone(), &mut queries);
    }

    queries
}

pub(crate) fn build_graph_evidence_text_queries(
    question: &str,
    plan: &RuntimeQueryPlan,
    query_ir_focus_queries: &[String],
    query_ir: Option<&QueryIR>,
) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut queries = Vec::new();

    let mut push_query = |value: String, queries: &mut Vec<String>| {
        if queries.len() >= MAX_GRAPH_EVIDENCE_TEXT_QUERIES {
            return;
        }
        let normalized = value.split_whitespace().collect::<Vec<_>>().join(" ");
        if normalized.is_empty() || !seen.insert(normalized.to_lowercase()) {
            return;
        }
        queries.push(normalized);
    };

    // Graph evidence text lookup is backed by Postgres full-text/trigram
    // indexes over the activated evidence table. Keep the first compiler
    // focus spans ahead of the broad prose question, but keep the raw
    // question inside the bounded DB-facing budget as the primary recall
    // fallback when the compiler produced narrow focus spans.
    for focus in query_ir_focus_queries.iter().take(3) {
        push_query(focus.clone(), &mut queries);
    }
    let retrieval_question = strip_leading_question_marker(question);
    push_query(retrieval_question.to_string(), &mut queries);
    for focus in query_ir_focus_queries.iter().skip(3) {
        push_query(focus.clone(), &mut queries);
    }

    if plan.intent_profile.exact_literal_technical {
        for segment in technical_literal_focus_keyword_segments(retrieval_question, query_ir) {
            push_query(segment.join(" "), &mut queries);
        }
    }

    push_query(request_safe_query(plan), &mut queries);
    if !plan.high_level_keywords.is_empty() {
        push_query(plan.high_level_keywords.join(" "), &mut queries);
    }
    if !plan.low_level_keywords.is_empty() {
        push_query(plan.low_level_keywords.join(" "), &mut queries);
    }
    if plan.keywords.len() > 1 {
        push_query(plan.keywords.join(" "), &mut queries);
    }
    queries
}

pub(crate) fn graph_evidence_db_text_queries(
    text_queries: &[String],
    query_ir: Option<&QueryIR>,
) -> Vec<repositories::RuntimeGraphEvidenceSearchQuery> {
    let literal_or_formal_keys = query_ir
        .into_iter()
        .flat_map(|query_ir| {
            query_ir
                .literal_constraints
                .iter()
                .map(|literal| literal.text.as_str())
                .chain(query_ir.target_entities.iter().map(|entity| entity.label.as_str()))
                .chain(query_ir.document_focus.iter().map(|focus| focus.hint.as_str()))
        })
        .map(|query| query.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase())
        .collect::<BTreeSet<_>>();

    text_queries
        .iter()
        .take(MAX_GRAPH_EVIDENCE_DB_TEXT_QUERIES)
        .map(|query| {
            let normalized = query.split_whitespace().collect::<Vec<_>>().join(" ");
            if literal_or_formal_keys.contains(&normalized.to_lowercase()) {
                repositories::RuntimeGraphEvidenceSearchQuery::LiteralOrFormal(normalized)
            } else {
                repositories::RuntimeGraphEvidenceSearchQuery::Lexical(normalized)
            }
        })
        .collect()
}
