use std::collections::BTreeSet;

use crate::{
    domains::query_ir::{EntityRole, LiteralSpan},
    services::query::text_match::normalized_alnum_tokens,
};

use super::{
    HashMap, HashSet, KnowledgeChunkRow, KnowledgeDocumentRow, QueryAct, QueryIR, QueryScope,
    QueryTargetKind, RuntimeMatchedChunk, Uuid, classify_query_ir_intents,
    current_document_revision_id, is_source_profile_runtime_chunk,
    loading::{
        query_ir_requests_focused_configuration_source_context, requests_error_code_source_context,
        requests_structured_inventory_profile_context, requests_table_row_source_context,
        requests_transport_source_context,
    },
    question_asks_table_aggregation, score_value,
    selection::runtime_chunk_has_explicit_structured_literal_surface,
    types::{
        SOURCE_CONTEXT_ANCHOR_LIMIT_PER_DOCUMENT, SOURCE_CONTEXT_DEFAULT_NEIGHBOR_BACKWARD,
        SOURCE_CONTEXT_DEFAULT_NEIGHBOR_FORWARD, SOURCE_CONTEXT_DOCUMENT_HEAD_CHUNK_INDEX,
        SOURCE_CONTEXT_DOCUMENT_LIMIT, SOURCE_CONTEXT_FALLBACK_DOCUMENT_LIMIT,
        SOURCE_CONTEXT_GRAPH_EVIDENCE_BONUS, SOURCE_CONTEXT_OVERVIEW_OPENING_LIMIT,
        SOURCE_CONTEXT_PROCEDURAL_NEIGHBOR_BACKWARD, SourceContextAnchor, SourceContextCandidate,
        SourceContextNeighborSpan,
    },
};

#[cfg(test)]
pub(super) fn collect_source_context_candidates(
    chunks: &[RuntimeMatchedChunk],
) -> Vec<SourceContextCandidate> {
    collect_source_context_candidates_with_limit(chunks, SOURCE_CONTEXT_DOCUMENT_LIMIT, 0)
}

pub(super) fn collect_source_context_candidates_with_limit(
    chunks: &[RuntimeMatchedChunk],
    document_limit: usize,
    source_profile_document_limit: usize,
) -> Vec<SourceContextCandidate> {
    let mut ordered_document_ids = Vec::<Uuid>::new();
    let mut candidates = HashMap::<Uuid, SourceContextCandidate>::new();
    let mut anchor_ranks = HashMap::<Uuid, HashMap<i32, SourceContextAnchor>>::new();
    for (rank, chunk) in chunks.iter().enumerate() {
        if is_source_profile_runtime_chunk(chunk) {
            continue;
        }
        let score = score_value(chunk.score);
        let entry = candidates.entry(chunk.document_id).or_insert_with(|| {
            ordered_document_ids.push(chunk.document_id);
            SourceContextCandidate {
                document_id: chunk.document_id,
                revision_id: chunk.revision_id,
                first_rank: rank,
                best_score: f32::MIN,
                anchors: Vec::new(),
            }
        });
        if score > entry.best_score {
            entry.best_score = score;
            entry.revision_id = chunk.revision_id;
        }
        anchor_ranks
            .entry(chunk.document_id)
            .or_default()
            .entry(chunk.chunk_index)
            .and_modify(|existing| {
                if source_context_anchor_is_better(score, rank, existing) {
                    *existing = SourceContextAnchor {
                        chunk_index: chunk.chunk_index,
                        score,
                        first_rank: rank,
                    };
                }
            })
            .or_insert(SourceContextAnchor {
                chunk_index: chunk.chunk_index,
                score,
                first_rank: rank,
            });
    }

    let mut selected = ordered_document_ids
        .into_iter()
        .filter_map(|document_id| {
            let mut candidate = candidates.remove(&document_id)?;
            let mut anchors = anchor_ranks.remove(&document_id)?.into_values().collect::<Vec<_>>();
            anchors.sort_by(|left, right| {
                right
                    .score
                    .total_cmp(&left.score)
                    .then_with(|| left.first_rank.cmp(&right.first_rank))
                    .then_with(|| left.chunk_index.cmp(&right.chunk_index))
            });
            anchors.truncate(SOURCE_CONTEXT_ANCHOR_LIMIT_PER_DOCUMENT);
            candidate.anchors = anchors;
            (!candidate.anchors.is_empty()).then_some(candidate)
        })
        .collect::<Vec<_>>();
    selected.sort_by(|left, right| {
        left.first_rank
            .cmp(&right.first_rank)
            .then_with(|| left.document_id.cmp(&right.document_id))
    });
    selected.truncate(document_limit);
    let source_profile_candidates =
        collect_source_profile_context_candidates(chunks, &selected, source_profile_document_limit);
    merge_source_profile_candidates(
        &mut selected,
        source_profile_candidates,
        source_profile_document_limit,
    );
    selected
}

pub(super) fn collect_source_profile_context_candidates(
    chunks: &[RuntimeMatchedChunk],
    existing_candidates: &[SourceContextCandidate],
    limit: usize,
) -> Vec<SourceContextCandidate> {
    if limit == 0 {
        return Vec::new();
    }
    let mut existing_document_ids =
        existing_candidates.iter().map(|candidate| candidate.document_id).collect::<HashSet<_>>();
    let mut by_document = HashMap::<Uuid, SourceContextCandidate>::new();
    let mut ordered_document_ids = Vec::<Uuid>::new();
    for (rank, chunk) in chunks.iter().enumerate() {
        if !is_source_profile_runtime_chunk(chunk)
            || existing_document_ids.contains(&chunk.document_id)
        {
            continue;
        }
        let score = score_value(chunk.score);
        let entry = by_document.entry(chunk.document_id).or_insert_with(|| {
            ordered_document_ids.push(chunk.document_id);
            SourceContextCandidate {
                document_id: chunk.document_id,
                revision_id: chunk.revision_id,
                first_rank: rank,
                best_score: score,
                anchors: Vec::new(),
            }
        });
        if source_context_anchor_is_better(
            score,
            rank,
            &SourceContextAnchor {
                chunk_index: entry
                    .anchors
                    .first()
                    .map(|anchor| anchor.chunk_index)
                    .unwrap_or(i32::MAX),
                score: entry.best_score,
                first_rank: entry.first_rank,
            },
        ) {
            entry.revision_id = chunk.revision_id;
            entry.first_rank = rank.min(entry.first_rank);
            entry.best_score = score;
            entry.anchors = vec![SourceContextAnchor {
                chunk_index: chunk.chunk_index,
                score,
                first_rank: rank,
            }];
        } else if entry.anchors.is_empty() {
            entry.anchors.push(SourceContextAnchor {
                chunk_index: chunk.chunk_index,
                score,
                first_rank: rank,
            });
        }
    }
    let mut selected = Vec::new();
    for document_id in ordered_document_ids {
        if selected.len() >= limit {
            break;
        }
        let Some(candidate) = by_document.remove(&document_id) else {
            continue;
        };
        if candidate.anchors.is_empty() || !existing_document_ids.insert(candidate.document_id) {
            continue;
        }
        selected.push(candidate);
    }
    selected
}

pub(super) fn merge_source_profile_candidates(
    candidates: &mut Vec<SourceContextCandidate>,
    source_profile_candidates: Vec<SourceContextCandidate>,
    limit: usize,
) {
    if limit == 0 || source_profile_candidates.is_empty() {
        return;
    }
    let mut existing_document_ids =
        candidates.iter().map(|candidate| candidate.document_id).collect::<HashSet<_>>();
    for candidate in source_profile_candidates.into_iter().take(limit) {
        if existing_document_ids.insert(candidate.document_id) {
            candidates.push(candidate);
        }
    }
}

pub(super) fn merge_graph_evidence_source_context_candidates(
    candidates: Vec<SourceContextCandidate>,
    graph_evidence_source_document_ids: &[Uuid],
    document_index: &HashMap<Uuid, KnowledgeDocumentRow>,
    chunks: &[RuntimeMatchedChunk],
) -> Vec<SourceContextCandidate> {
    if graph_evidence_source_document_ids.is_empty() {
        return candidates;
    }

    let global_best_score = chunks.iter().map(|chunk| score_value(chunk.score)).fold(0.0, f32::max);
    let mut by_document = candidates
        .iter()
        .cloned()
        .map(|candidate| (candidate.document_id, candidate))
        .collect::<HashMap<_, _>>();
    let mut seen_graph_document_ids = std::collections::BTreeSet::new();
    let mut promoted_document_ids = std::collections::BTreeSet::new();
    let mut merged = Vec::new();

    for (rank, document_id) in graph_evidence_source_document_ids.iter().enumerate() {
        if !seen_graph_document_ids.insert(*document_id) {
            continue;
        }
        let Some(document) = document_index.get(document_id) else {
            continue;
        };
        if !document.is_query_readable() {
            continue;
        }
        let Some(revision_id) = current_document_revision_id(document) else {
            continue;
        };
        let graph_score =
            global_best_score + SOURCE_CONTEXT_GRAPH_EVIDENCE_BONUS - rank as f32 * 0.01;
        promoted_document_ids.insert(*document_id);
        if let Some(mut candidate) = by_document.remove(document_id) {
            candidate.first_rank = rank.min(candidate.first_rank);
            candidate.revision_id = revision_id;
            candidate.best_score = candidate.best_score.max(graph_score);
            merged.push(candidate);
        } else {
            merged.push(SourceContextCandidate {
                document_id: *document_id,
                revision_id,
                first_rank: rank,
                best_score: graph_score,
                anchors: Vec::new(),
            });
        }
    }

    for candidate in candidates {
        if !promoted_document_ids.contains(&candidate.document_id) {
            merged.push(candidate);
        }
    }
    merged.truncate(SOURCE_CONTEXT_DOCUMENT_LIMIT);
    merged
}

pub(super) fn seed_document_head_source_context_anchors(candidates: &mut [SourceContextCandidate]) {
    for (rank, candidate) in candidates.iter_mut().enumerate() {
        push_unique_source_context_anchor(
            &mut candidate.anchors,
            SourceContextAnchor {
                chunk_index: SOURCE_CONTEXT_DOCUMENT_HEAD_CHUNK_INDEX,
                score: candidate.best_score,
                first_rank: candidate.first_rank.min(rank),
            },
        );
    }
}

fn primary_evidence_chunk(
    chunk: &RuntimeMatchedChunk,
    document_index: &HashMap<Uuid, KnowledgeDocumentRow>,
) -> bool {
    document_index.get(&chunk.document_id).is_some_and(|doc| {
        super::super::chunk_support::document_has_exact_readable_revision(doc, chunk.revision_id)
            && !crate::domains::content::role_is_attached_context(&doc.document_role)
            && !chunk.source_text.trim().is_empty()
    })
}

pub(crate) enum EvidenceLookup<'a> {
    Exact { title: Option<&'a str>, literals: &'a [LiteralSpan] },
    Comparison { filename: &'a str, operands: [&'a str; 2] },
    Subject { terms: BTreeSet<String>, details: BTreeSet<String>, query: &'a str, compound: bool },
}

impl<'a> EvidenceLookup<'a> {
    pub(crate) fn from_ir(ir: &'a QueryIR) -> Option<Self> {
        if ir.scope != QueryScope::SingleDocument || ir.source_slice.is_some() || ir.is_follow_up()
        {
            return None;
        }
        if ir.act == QueryAct::Compare {
            let filename = super::super::document_target::explicit_focus_filename(ir)?;
            let comparison = ir.comparison.as_ref()?;
            let a = comparison.a.as_deref()?.trim();
            let b = comparison.b.as_deref()?.trim();
            let operands = [a, b];
            return (ir.temporal_constraints.is_empty()
                && a != b
                && operands.iter().all(|name| {
                    name.chars().any(char::is_alphabetic)
                        && crate::domains::query_ir::literal_text_is_identifier_shaped(name)
                }))
            .then_some(Self::Comparison { filename, operands });
        }
        if ir.act != QueryAct::RetrieveValue {
            return None;
        }
        if ir.document_focus.is_some() || !ir.literal_constraints.is_empty() {
            let title = super::super::document_target::focused_document_phrase(ir);
            return (title.is_some() || (ir.document_focus.is_none() && has_joint_literals(ir)))
                .then_some(Self::Exact { title, literals: &ir.literal_constraints });
        }
        let intents = classify_query_ir_intents(ir);
        if ir.targets(QueryTargetKind::Document)
            || !ir.temporal_constraints.is_empty()
            || intents.is_empty()
        {
            return None;
        }
        let mut subjects =
            ir.target_entities.iter().filter(|entity| entity.role == EntityRole::Subject);
        let label = &subjects.next()?.label;
        if subjects.next().is_some()
            || !label.chars().all(|c| c.is_alphanumeric() || c.is_whitespace())
        {
            return None;
        }
        let terms = normalized_alnum_tokens(label, 1);
        let query = ir.retrieval_query.as_deref()?;
        let mut details = normalized_alnum_tokens(query, 4);
        details.retain(|term| !terms.contains(term));
        (terms.len() >= 2 && details.len() >= 2).then_some(Self::Subject {
            terms,
            details,
            query,
            compound: intents.len() > 1,
        })
    }

    pub(crate) fn matches_passage(
        &self,
        chunk: &RuntimeMatchedChunk,
        documents: &HashMap<Uuid, KnowledgeDocumentRow>,
    ) -> bool {
        if let Self::Comparison { filename, .. } = self
            && documents.get(&chunk.document_id).and_then(|doc| doc.file_name.as_deref())
                != Some(*filename)
        {
            return false;
        }
        self.score_within_document(chunk) > 0
    }

    pub(crate) fn score_within_document(&self, chunk: &RuntimeMatchedChunk) -> usize {
        use super::super::technical_answer_identity::{
            contains_exact_identifier, has_complete_token_or_structural_match,
        };
        let text = &chunk.source_text;
        match self {
            Self::Comparison { operands, .. } => usize::from(
                !is_source_profile_runtime_chunk(chunk)
                    && !text.trim_end().ends_with('?')
                    && operands.iter().all(|name| contains_exact_identifier(text, name)),
            ),
            Self::Exact { title, literals } => usize::from(
                !is_source_profile_runtime_chunk(chunk)
                    && title.is_none_or(|name| has_complete_token_or_structural_match(text, name))
                    && literals
                        .iter()
                        .all(|literal| contains_exact_literal(text, literal.text.trim())),
            ),
            Self::Subject { .. } => self.matched_details(chunk).map_or(0, |hits| hits.len()),
        }
    }

    fn matched_details(&self, chunk: &RuntimeMatchedChunk) -> Option<BTreeSet<&str>> {
        let Self::Subject { terms, details, query, .. } = self else { return None };
        let text = &chunk.source_text;
        if is_source_profile_runtime_chunk(chunk)
            || text.trim_end().ends_with('?')
            || ends_with_query(text, query)
        {
            return None;
        }
        let tokens = normalized_alnum_tokens(text, 1);
        if !terms.is_subset(&tokens) {
            return None;
        }
        let hits = details
            .iter()
            .filter(|t| tokens.contains(*t))
            .map(String::as_str)
            .collect::<BTreeSet<_>>();
        (hits.len() >= 2).then_some(hits)
    }

    pub(crate) fn ranks(
        &self,
        chunks: &[RuntimeMatchedChunk],
        documents: &HashMap<Uuid, KnowledgeDocumentRow>,
    ) -> Vec<usize> {
        use std::cmp::Reverse;

        let mut primary =
            chunks.iter().enumerate().filter(|(_, c)| primary_evidence_chunk(c, documents));
        let Self::Subject { compound, .. } = self else {
            return primary
                .find_map(|(i, c)| self.matches_passage(c, documents).then_some(i))
                .into_iter()
                .collect();
        };
        let matches = primary
            .filter_map(|(i, c)| self.matched_details(c).map(|hits| (i, hits)))
            .collect::<Vec<_>>();
        let Some((best, covered)) =
            matches.iter().max_by_key(|(i, hits)| (hits.len(), Reverse(*i)))
        else {
            return Vec::new();
        };
        let mut ranks = vec![*best];
        // A second technical intent can need a different passage. A paraphrase
        // with no additional query terms must not take another reserved slot.
        if *compound
            && let Some((_, _, Reverse(other))) = matches
                .iter()
                .filter_map(|(i, hits)| {
                    let extra = hits.difference(covered).count();
                    (extra > 0).then_some((extra, hits.len(), Reverse(*i)))
                })
                .max()
        {
            ranks.push(other);
        }
        ranks
    }
}

// A prefixed FAQ heading may repeat every query term without adding an answer.
fn ends_with_query(text: &str, query: &str) -> bool {
    fn words(text: &str) -> impl Iterator<Item = &str> {
        text.rsplit(|c: char| !c.is_alphanumeric()).filter(|word| !word.is_empty())
    }
    let mut passage = words(text);
    words(query).all(|word| {
        passage.next().is_some_and(|candidate| {
            candidate
                .chars()
                .flat_map(char::to_lowercase)
                .eq(word.chars().flat_map(char::to_lowercase))
        })
    })
}

fn has_joint_literals(ir: &QueryIR) -> bool {
    use crate::domains::query_ir::{LiteralKind, literal_kind_has_exact_technical_shape};
    let [first, _, ..] = &ir.literal_constraints[..] else { return false };
    let first = first.text.trim();
    let mut distinct = false;
    ir.literal_constraints.iter().all(|literal| {
        let text = literal.text.trim();
        distinct |= text != first;
        !text.is_empty()
            && matches!(
                literal.kind,
                LiteralKind::Identifier | LiteralKind::Path | LiteralKind::Url
            )
            && literal_kind_has_exact_technical_shape(literal.kind, text)
    }) && distinct
}

fn contains_exact_literal(source: &str, text: &str) -> bool {
    let continues = |c: char| c.is_alphanumeric() || "_-./".contains(c);
    !text.is_empty()
        && source.match_indices(text).any(|(start, _)| {
            !source[..start].chars().next_back().is_some_and(continues)
                && !source[start + text.len()..].chars().next().is_some_and(continues)
        })
}

fn links_query_entities(ir: &QueryIR, chunk: &RuntimeMatchedChunk) -> bool {
    use super::super::{
        RuntimeChunkScoreKind, technical_answer_identity::has_complete_token_or_structural_match,
    };
    chunk.score_kind == RuntimeChunkScoreKind::GraphEvidence
        && [EntityRole::Subject, EntityRole::Object].into_iter().all(|role| {
            ir.target_entities.iter().any(|entity| {
                entity.role == role
                    && has_complete_token_or_structural_match(&chunk.source_text, &entity.label)
            })
        })
}

fn concept_list_ranks(
    ir: &QueryIR,
    chunks: &[RuntimeMatchedChunk],
    documents: &HashMap<Uuid, KnowledgeDocumentRow>,
) -> Vec<usize> {
    use super::super::{
        source_excerpt::line_has_list_marker_surface,
        technical_answer_identity::has_complete_token_or_structural_match,
    };
    let mut subjects =
        ir.target_entities.iter().filter(|entity| entity.role == EntityRole::Subject);
    let Some(subject) = subjects.next() else { return Vec::new() };
    if subjects.next().is_some() {
        return Vec::new();
    }
    let details = ir
        .target_entities
        .iter()
        .filter(|entity| entity.role == EntityRole::Object)
        .flat_map(|entity| normalized_alnum_tokens(&entity.label, 3))
        .collect::<BTreeSet<_>>();
    let mut matches = chunks
        .iter()
        .enumerate()
        .filter_map(|(rank, chunk)| {
            if chunk.chunk_kind.as_deref() != Some(super::types::HEADING_CHUNK_KIND)
                || !primary_evidence_chunk(chunk, documents)
            {
                return None;
            }
            let (heading, body) = chunk.source_text.trim().split_once('\n')?;
            if !has_complete_token_or_structural_match(heading, &subject.label)
                || body.lines().filter(|line| line_has_list_marker_surface(line)).nth(1).is_none()
            {
                return None;
            }
            let tokens = normalized_alnum_tokens(&chunk.source_text, 3);
            Some((std::cmp::Reverse(tokens.intersection(&details).count()), rank))
        })
        .collect::<Vec<_>>();
    if matches.is_empty() {
        return Vec::new();
    }
    matches.sort_unstable();
    // The subject alone does not establish which aspect the question asks about.
    // Admit the leading primary hit before spending bytes on matching lists.
    let first = chunks.iter().position(|chunk| {
        !is_source_profile_runtime_chunk(chunk) && primary_evidence_chunk(chunk, documents)
    });
    first
        .into_iter()
        .chain(
            matches
                .into_iter()
                .take(SOURCE_CONTEXT_ANCHOR_LIMIT_PER_DOCUMENT)
                .map(|(_, i)| i)
                .filter(|&i| Some(i) != first),
        )
        .collect()
}

/// Keep the same primary passages through byte admission and final top-k selection.
pub(crate) fn evidence_anchor_ranks(
    query_ir: &QueryIR,
    chunks: &[RuntimeMatchedChunk],
    document_index: &HashMap<Uuid, KnowledgeDocumentRow>,
    graph_lines: &[&super::super::SelectedGraphContextLine],
) -> Vec<usize> {
    if query_ir.act == QueryAct::Compare
        && let Some(lookup) = EvidenceLookup::from_ir(query_ir)
    {
        return lookup.ranks(chunks, document_index);
    }
    if query_ir.is_concept_enumeration()
        && query_ir.scope == QueryScope::SingleDocument
        && query_ir.document_focus.is_none()
        && query_ir.source_slice.is_none()
        && query_ir.temporal_constraints.is_empty()
        && query_ir.comparison.is_none()
        && !query_ir.is_follow_up()
    {
        return concept_list_ranks(query_ir, chunks, document_index);
    }
    if query_ir.act == QueryAct::RetrieveValue && query_ir.source_slice.is_none() {
        let exact_row = chunks.iter().position(|chunk| {
            super::super::table_row_identity::matches_row_identifier(query_ir, chunk)
                && primary_evidence_chunk(chunk, document_index)
        });
        let lookup = EvidenceLookup::from_ir(query_ir);
        let direct = exact_row.or_else(|| {
            lookup
                .as_ref()
                .filter(|key| matches!(key, EvidenceLookup::Exact { .. }))
                .and_then(|key| key.ranks(chunks, document_index).first().copied())
        });
        let anchor = direct.or_else(|| {
            chunks.iter().position(|chunk| {
                links_query_entities(query_ir, chunk)
                    && primary_evidence_chunk(chunk, document_index)
            })
        });
        if let Some(rank) = anchor {
            return vec![rank];
        }
        // Reserve the canonical source of the leading graph claim, never its summary.
        if let Some(rank) = graph_lines.iter().find_map(|line| {
            chunks.iter().position(|chunk| {
                line.originates_from(chunk) && primary_evidence_chunk(chunk, document_index)
            })
        }) {
            return vec![rank];
        }
        if let Some(key @ EvidenceLookup::Subject { .. }) = lookup {
            return key.ranks(chunks, document_index);
        }
    }
    if !query_ir.requests_document_overview_evidence() {
        return Vec::new();
    }
    let document_limit = if query_ir.is_multi_document() && query_ir.document_focus.is_none() {
        SOURCE_CONTEXT_DOCUMENT_LIMIT
    } else {
        1
    };
    let mut seen = HashSet::new();
    let mut anchors = Vec::new();
    for (rank, chunk) in chunks.iter().enumerate() {
        if seen.contains(&chunk.document_id) || is_source_profile_runtime_chunk(chunk) {
            continue;
        }
        if !primary_evidence_chunk(chunk, document_index) {
            continue;
        }
        seen.insert(chunk.document_id);
        anchors.push(rank);
        if let Some(openings) = document_overview_openings(chunk, chunks) {
            for opening_rank in std::iter::once(openings.primary).chain(openings.reading_order) {
                if opening_rank != rank && !anchors.contains(&opening_rank) {
                    anchors.push(opening_rank);
                }
            }
        }
        if seen.len() == document_limit {
            break;
        }
    }
    anchors
}

/// Opening passages of one document, chosen from the head window.
///
/// The primary opening follows the head/first-substantive policy: a body chunk
/// wins over a bare heading, then the lowest source index. Callers with one
/// free prompt slot take [`primary`](Self::primary). Callers placing two slots
/// follow [`reading_order`](Self::reading_order), which is sorted by source
/// `chunk_index` rather than by retrieval position.
#[derive(Debug, Clone)]
pub(crate) struct DocumentOverviewOpenings {
    pub(crate) primary: usize,
    pub(crate) reading_order: Vec<usize>,
}

/// Opening passages of one document: the head section plus the next distinct
/// section when the opening spans more than one structural block.
///
/// A definition and the acceptance criteria that follow it are separate
/// sections even when both chunks report the same dominant kind, so source
/// order, exact revision and distinct visible text decide instead of a
/// per-kind assumption. Empty profile chunks and duplicate text cannot fill a
/// second slot; the limit stays structural rather than corpus-specific.
pub(crate) fn document_overview_openings(
    representative: &RuntimeMatchedChunk,
    chunks: &[RuntimeMatchedChunk],
) -> Option<DocumentOverviewOpenings> {
    let (head, end) = super::source_anchor_window(
        SOURCE_CONTEXT_DOCUMENT_HEAD_CHUNK_INDEX,
        0,
        SOURCE_CONTEXT_DEFAULT_NEIGHBOR_FORWARD,
    );
    let mut candidates = chunks
        .iter()
        .enumerate()
        .filter(|(_, candidate)| {
            candidate.document_id == representative.document_id
                && candidate.revision_id == representative.revision_id
                && (head..=end).contains(&candidate.chunk_index)
                && !is_source_profile_runtime_chunk(candidate)
                && !candidate.source_text.trim().is_empty()
        })
        .collect::<Vec<_>>();
    candidates.sort_by_key(|(_, chunk)| {
        (chunk.chunk_kind.as_deref() == Some(super::types::HEADING_CHUNK_KIND), chunk.chunk_index)
    });
    let mut selected = Vec::<usize>::with_capacity(SOURCE_CONTEXT_OVERVIEW_OPENING_LIMIT);
    for (rank, chunk) in candidates {
        if selected.len() >= SOURCE_CONTEXT_OVERVIEW_OPENING_LIMIT {
            break;
        }
        let text = chunk.source_text.trim();
        if selected.iter().any(|chosen| chunks[*chosen].source_text.trim() == text) {
            continue;
        }
        selected.push(rank);
    }
    let primary = *selected.first()?;
    let mut reading_order = selected;
    reading_order.sort_by_key(|rank| chunks[*rank].chunk_index);
    Some(DocumentOverviewOpenings { primary, reading_order })
}

pub(super) fn unique_candidate_revision_ids(candidates: &[SourceContextCandidate]) -> Vec<Uuid> {
    let mut seen = HashSet::new();
    candidates
        .iter()
        .filter_map(|candidate| seen.insert(candidate.revision_id).then_some(candidate.revision_id))
        .collect()
}

pub(super) fn chunks_by_revision(
    rows: Vec<KnowledgeChunkRow>,
) -> HashMap<Uuid, Vec<KnowledgeChunkRow>> {
    let mut grouped = HashMap::<Uuid, Vec<KnowledgeChunkRow>>::new();
    for row in rows {
        grouped.entry(row.revision_id).or_default().push(row);
    }
    grouped
}

pub(super) fn source_context_anchor_is_better(
    score: f32,
    rank: usize,
    existing: &SourceContextAnchor,
) -> bool {
    score > existing.score || (score == existing.score && rank < existing.first_rank)
}

pub(super) fn push_unique_source_context_anchor(
    anchors: &mut Vec<SourceContextAnchor>,
    anchor: SourceContextAnchor,
) {
    if let Some(existing) =
        anchors.iter_mut().find(|existing| existing.chunk_index == anchor.chunk_index)
    {
        if source_context_anchor_is_better(anchor.score, anchor.first_rank, existing) {
            *existing = anchor;
        }
    } else {
        anchors.push(anchor);
    }
}

#[cfg(test)]
pub(super) fn source_context_neighbor_span(
    query_ir: Option<&QueryIR>,
) -> SourceContextNeighborSpan {
    source_context_neighbor_span_for_request(query_ir, false)
}

pub(super) fn source_context_neighbor_span_for_request(
    query_ir: Option<&QueryIR>,
    fallback_structured_context_requested: bool,
) -> SourceContextNeighborSpan {
    let mut span = SourceContextNeighborSpan {
        backward: SOURCE_CONTEXT_DEFAULT_NEIGHBOR_BACKWARD,
        forward: SOURCE_CONTEXT_DEFAULT_NEIGHBOR_FORWARD,
    };
    if fallback_structured_context_requested
        || query_ir.is_some_and(requests_expanded_source_context)
    {
        span.backward = SOURCE_CONTEXT_PROCEDURAL_NEIGHBOR_BACKWARD;
    }
    span
}

pub(super) fn requests_expanded_source_context(query_ir: &QueryIR) -> bool {
    requests_procedural_source_context(query_ir)
        || requests_error_code_source_context(query_ir)
        || requests_transport_source_context(query_ir)
        || requests_table_row_source_context(query_ir)
}

pub(super) fn requests_procedural_source_context(query_ir: &QueryIR) -> bool {
    matches!(query_ir.scope, QueryScope::SingleDocument)
        && query_ir.source_slice.is_none()
        && (matches!(query_ir.act, QueryAct::ConfigureHow)
            || query_ir_requests_focused_configuration_source_context(query_ir))
}

pub(super) fn requests_fallback_structured_source_context(
    query_ir: Option<&QueryIR>,
    chunks: &[RuntimeMatchedChunk],
) -> bool {
    let Some(query_ir) = query_ir else {
        return false;
    };
    query_ir.confidence <= 0.3
        && matches!(query_ir.scope, QueryScope::SingleDocument)
        && matches!(query_ir.act, QueryAct::Describe | QueryAct::ConfigureHow)
        && query_ir.source_slice.is_none()
        && query_ir.document_focus.is_none()
        && query_ir.target_types.is_empty()
        && query_ir.literal_constraints.is_empty()
        && chunks
            .iter()
            .filter(|chunk| !is_source_profile_runtime_chunk(chunk))
            .any(runtime_chunk_has_explicit_structured_literal_surface)
}

pub(super) fn requests_fallback_structured_search_source_context(query_ir: &QueryIR) -> bool {
    query_ir.source_slice.is_none()
        && query_ir.literal_constraints.is_empty()
        && (requests_expanded_source_context(query_ir)
            || requests_structured_inventory_profile_context(query_ir))
}

pub(super) fn requests_structured_source_unit_inventory_context(query_ir: &QueryIR) -> bool {
    query_ir.source_slice.is_none()
        && matches!(query_ir.scope, QueryScope::SingleDocument)
        && matches!(
            query_ir.act,
            QueryAct::Compare | QueryAct::Describe | QueryAct::Enumerate | QueryAct::RetrieveValue
        )
        && !question_asks_table_aggregation("", Some(query_ir))
}

pub(super) fn source_context_candidate_document_limit(
    fallback_structured_candidate_expansion: bool,
) -> usize {
    if fallback_structured_candidate_expansion {
        SOURCE_CONTEXT_FALLBACK_DOCUMENT_LIMIT
    } else {
        SOURCE_CONTEXT_DOCUMENT_LIMIT
    }
}

pub(super) fn source_context_candidate_document_limit_for_request(
    fallback_structured_candidate_expansion: bool,
    table_row_context_requested: bool,
) -> usize {
    if table_row_context_requested {
        SOURCE_CONTEXT_FALLBACK_DOCUMENT_LIMIT
    } else {
        source_context_candidate_document_limit(fallback_structured_candidate_expansion)
    }
}
