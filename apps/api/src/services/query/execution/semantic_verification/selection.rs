//! One bounded evidence selection shared by generation and verification.
//!
//! Generation and the semantic verifier must judge the same sources. The
//! retrieval/assembly owners admit sources through [`EvidenceBudget`] so the
//! generator prompt and the verifier consume the same bounded identities and
//! byte-bounded text. The verifier re-measures the selected set; a set that
//! still exceeds a bound is a typed refusal, never a silent truncation.

use std::collections::{BTreeSet, HashMap, HashSet};

use uuid::Uuid;

use crate::domains::query::QueryVerificationWarning;
use crate::domains::query_ir::QueryIR;
use crate::infra::knowledge_rows::{
    KnowledgeChunkRow, KnowledgeDocumentRow, KnowledgeStructuredBlockRow,
};
use crate::services::query::assistant_grounding::{
    AdmittedAgentSource, AssistantGroundingDocumentReference, AssistantGroundingEvidence,
};

use super::super::chunk_support::{bounded_evidence_text, chunk_answer_source_text};
use super::super::types::{AuthoritativeAnswerEvidence, RuntimeMatchedChunk};
use super::{
    MAX_EVIDENCE_UTF8_BYTES, MAX_SOURCE_ENTRIES, SemanticPreparationBound,
    SemanticPreparationError, preparation_limit,
};

/// Counts and bytes of the evidence a generation step selected.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct SelectedEvidenceMeasurement {
    pub(crate) source_entries: usize,
    pub(crate) evidence_utf8_bytes: usize,
}

/// Canonical selection: distinct chunk and segment identities plus their
/// measurement. The verifier loads exactly these identities.
#[derive(Debug, Clone)]
pub(crate) struct SelectedEvidence {
    pub(crate) chunk_ids: BTreeSet<Uuid>,
    pub(crate) block_ids: BTreeSet<Uuid>,
    pub(crate) measurement: SelectedEvidenceMeasurement,
}

/// One admission decision. Duplicates must not be charged twice, and a source
/// that does not fit is skipped without consuming budget for a later one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EvidenceAdmission {
    Retained,
    Duplicate,
    OverBudget,
}

/// Running distinct-set budget used at the context/evidence assembly owner.
#[derive(Debug, Clone, Default)]
pub(crate) struct EvidenceBudget {
    chunk_ids: HashSet<Uuid>,
    block_ids: HashSet<Uuid>,
    document_reference_ids: HashSet<(Uuid, Uuid, usize, usize)>,
    source_entries: usize,
    evidence_utf8_bytes: usize,
}

impl EvidenceBudget {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Rebuilds the budget from chunks already admitted by an earlier owner.
    pub(crate) fn from_chunks<'a>(
        chunks: impl IntoIterator<Item = &'a RuntimeMatchedChunk>,
    ) -> Self {
        let mut budget = Self::new();
        for chunk in chunks {
            budget.admit_chunk_unchecked(chunk.chunk_id, chunk_evidence_bytes(chunk));
        }
        budget
    }

    /// Rebuilds the budget from an already admitted typed agent manifest.
    pub(crate) fn from_agent_sources(sources: &[AdmittedAgentSource]) -> Self {
        let mut budget = Self::new();
        for source in sources {
            budget
                .admit_chunk_unchecked(source.chunk_id, agent_source_evidence_bytes(&source.text));
        }
        budget
    }

    pub(crate) fn measurement(&self) -> SelectedEvidenceMeasurement {
        SelectedEvidenceMeasurement {
            source_entries: self.source_entries,
            evidence_utf8_bytes: self.evidence_utf8_bytes,
        }
    }

    pub(crate) fn try_admit_chunk(
        &mut self,
        chunk_id: Uuid,
        text_bytes: usize,
    ) -> EvidenceAdmission {
        if self.chunk_ids.contains(&chunk_id) {
            return EvidenceAdmission::Duplicate;
        }
        if !self.fits(text_bytes) {
            return EvidenceAdmission::OverBudget;
        }
        self.admit_chunk_unchecked(chunk_id, text_bytes);
        EvidenceAdmission::Retained
    }

    pub(crate) fn try_admit_block(
        &mut self,
        block_id: Uuid,
        text_bytes: usize,
    ) -> EvidenceAdmission {
        if self.block_ids.contains(&block_id) {
            return EvidenceAdmission::Duplicate;
        }
        if !self.fits(text_bytes) {
            return EvidenceAdmission::OverBudget;
        }
        self.admit_block_unchecked(block_id, text_bytes);
        EvidenceAdmission::Retained
    }

    /// Continuations enlarge an existing entry; a replay never reaches admission.
    pub(crate) fn try_admit_count_breakdown(
        &mut self,
        documents: &[ironrag_contracts::assistant::semantic_verification::WordCountDocument],
        prior_len: Option<usize>,
    ) -> bool {
        let bytes = super::word_count::breakdown_bytes(documents);
        if let Some(len) = prior_len {
            let previous = super::word_count::breakdown_bytes(&documents[..len]);
            let next = self.evidence_utf8_bytes.saturating_add(bytes.saturating_sub(previous));
            if next > MAX_EVIDENCE_UTF8_BYTES {
                return false;
            }
            self.evidence_utf8_bytes = next;
        } else {
            if !self.fits(bytes) {
                return false;
            }
            self.charge(bytes);
        }
        true
    }

    pub(crate) fn try_admit_document_reference(
        &mut self,
        reference: &AssistantGroundingDocumentReference,
    ) -> EvidenceAdmission {
        let revision_id = reference.revision_id.unwrap_or_else(Uuid::nil);
        let key = (
            reference.document_id,
            revision_id,
            reference.slice_start_offset,
            reference.slice_end_offset,
        );
        if self.document_reference_ids.contains(&key) {
            return EvidenceAdmission::Duplicate;
        }
        let text_bytes = document_reference_evidence_bytes(reference);
        if !self.fits(text_bytes) {
            return EvidenceAdmission::OverBudget;
        }
        self.admit_document_reference_unchecked(
            reference.document_id,
            revision_id,
            reference.slice_start_offset,
            reference.slice_end_offset,
            text_bytes,
        );
        EvidenceAdmission::Retained
    }

    pub(crate) fn promote_exact_reference(
        &mut self,
        reference: &AssistantGroundingDocumentReference,
    ) {
        let Some(window) = reference.exact_chunk_window else {
            return;
        };
        let key = (
            reference.document_id,
            window.revision_id,
            reference.slice_start_offset,
            reference.slice_end_offset,
        );
        if self.document_reference_ids.remove(&key) && !self.chunk_ids.insert(window.chunk_id) {
            self.source_entries -= 1;
            self.evidence_utf8_bytes -= document_reference_evidence_bytes(reference);
        }
    }

    fn admit_chunk_unchecked(&mut self, chunk_id: Uuid, text_bytes: usize) {
        if self.chunk_ids.insert(chunk_id) {
            self.charge(text_bytes);
        }
    }

    fn admit_block_unchecked(&mut self, block_id: Uuid, text_bytes: usize) {
        if self.block_ids.insert(block_id) {
            self.charge(text_bytes);
        }
    }

    fn admit_document_reference_unchecked(
        &mut self,
        document_id: Uuid,
        revision_id: Uuid,
        start: usize,
        end: usize,
        text_bytes: usize,
    ) {
        if self.document_reference_ids.insert((document_id, revision_id, start, end)) {
            self.charge(text_bytes);
        }
    }

    fn fits(&self, text_bytes: usize) -> bool {
        self.source_entries < MAX_SOURCE_ENTRIES
            && self.evidence_utf8_bytes.saturating_add(text_bytes) <= MAX_EVIDENCE_UTF8_BYTES
    }

    fn charge(&mut self, text_bytes: usize) {
        self.source_entries = self.source_entries.saturating_add(1);
        self.evidence_utf8_bytes = self.evidence_utf8_bytes.saturating_add(text_bytes);
    }
}

/// What a retention pass dropped, so callers can tell duplicates from real
/// coverage loss and never silently claim full coverage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct BoundedEvidenceRetention {
    pub(crate) duplicates: usize,
    pub(crate) over_budget: usize,
    pub(crate) measurement: SelectedEvidenceMeasurement,
}

impl BoundedEvidenceRetention {
    pub(crate) fn is_truncated(self) -> bool {
        self.over_budget > 0
    }
}

/// Anchors compete for the same bytes and entries as ranked chunks.
/// Admission priority changes membership under pressure, never the returned rank order.
pub(crate) fn retain_bounded_chunks(
    chunks: &mut Vec<RuntimeMatchedChunk>,
    budget: &mut EvidenceBudget,
    query_ir: &QueryIR,
    document_index: &HashMap<Uuid, KnowledgeDocumentRow>,
    graph_lines: &[&super::super::SelectedGraphContextLine],
) -> BoundedEvidenceRetention {
    let anchors = super::super::source_context::evidence_anchor_ranks(
        query_ir,
        chunks,
        document_index,
        graph_lines,
    );
    retain_with_anchors(chunks, budget, anchors, |budget, chunk| {
        budget.try_admit_chunk(chunk.chunk_id, chunk_evidence_bytes(chunk))
    })
}

/// Storage order is not relevance order. Reserve the prompt's matching segments
/// before earlier rows can exhaust the verifier budget for a focused lookup.
pub(crate) fn retain_bounded_blocks(
    blocks: &mut Vec<KnowledgeStructuredBlockRow>,
    budget: &mut EvidenceBudget,
    query_ir: &QueryIR,
    focus: Option<(Uuid, &[RuntimeMatchedChunk])>,
) -> BoundedEvidenceRetention {
    let anchors = if budget.fits(0)
        && (blocks.len() + budget.source_entries > MAX_SOURCE_ENTRIES
            || !budget.fits(blocks.iter().map(block_evidence_bytes).sum()))
    {
        if let Some((document_id, chunks)) = focus {
            let mut revisions = chunks
                .iter()
                .filter(|chunk| chunk.document_id == document_id)
                .map(|chunk| chunk.revision_id);
            if let Some(revision) = revisions.next()
                && revisions.all(|id| id == revision)
            {
                super::super::answer::prepared_segment_anchor_ranks(
                    query_ir,
                    blocks,
                    Some((document_id, revision)),
                )
            } else {
                Vec::new()
            }
        } else {
            super::super::answer::prepared_segment_anchor_ranks(query_ir, blocks, None)
        }
    } else {
        Vec::new()
    };
    retain_with_anchors(blocks, budget, anchors, |budget, block| {
        budget.try_admit_block(block.block_id, block_evidence_bytes(block))
    })
}

fn retain_with_anchors<T>(
    entries: &mut Vec<T>,
    budget: &mut EvidenceBudget,
    anchors: Vec<usize>,
    admit: impl Fn(&mut EvidenceBudget, &T) -> EvidenceAdmission,
) -> BoundedEvidenceRetention {
    let mut reserved = HashSet::new();
    for rank in anchors {
        if admit(budget, &entries[rank]) == EvidenceAdmission::Retained {
            reserved.insert(rank);
        }
    }
    let mut retention = BoundedEvidenceRetention::default();
    let mut kept = Vec::with_capacity(entries.len().min(MAX_SOURCE_ENTRIES));
    for (rank, entry) in entries.drain(..).enumerate() {
        if reserved.contains(&rank) {
            kept.push(entry);
            continue;
        }
        match admit(budget, &entry) {
            EvidenceAdmission::Retained => kept.push(entry),
            EvidenceAdmission::Duplicate => retention.duplicates += 1,
            EvidenceAdmission::OverBudget => retention.over_budget += 1,
        }
    }
    *entries = kept;
    retention.measurement = budget.measurement();
    retention
}

pub(crate) fn document_reference_evidence_bytes(
    reference: &AssistantGroundingDocumentReference,
) -> usize {
    if reference.excerpt.trim().is_empty() { 0 } else { reference.excerpt.len() }
}

pub(crate) fn chunk_evidence_bytes(chunk: &RuntimeMatchedChunk) -> usize {
    bounded_evidence_text(&chunk.source_text).len()
}

pub(crate) fn agent_source_evidence_bytes(text: &str) -> usize {
    bounded_evidence_text(text).len()
}

/// Canonical typed source for one selected chunk row. The text is the same
/// byte-bounded mapping the verifier uses; it is never rendered prose.
pub(crate) fn admitted_source_from_chunk_row(row: &KnowledgeChunkRow) -> AdmittedAgentSource {
    AdmittedAgentSource {
        chunk_id: row.chunk_id,
        document_id: row.document_id,
        document_revision_id: row.revision_id,
        text: chunk_answer_source_text(row),
    }
}

pub(crate) fn block_evidence_bytes(block: &KnowledgeStructuredBlockRow) -> usize {
    bounded_evidence_text(&block.text).len()
}

/// Coverage caveat appended to the generator prompt when the bounded selection
/// dropped authorized sources. It prevents a silent full-coverage claim.
pub(crate) fn bounded_evidence_notice(measurement: SelectedEvidenceMeasurement) -> String {
    format!(
        "EVIDENCE_COVERAGE status=partial recency=uncertified bounded_source_entries={} bounded_utf8_bytes={}",
        measurement.source_entries, measurement.evidence_utf8_bytes
    )
}

pub(crate) const EVIDENCE_SELECTION_BOUNDED: &str = "evidence_selection_bounded";

/// Observable, nonblocking warning for the final verification owner when the
/// bounded selection dropped authorized sources. It never changes support.
pub(crate) fn bounded_selection_warning(
    measurement: SelectedEvidenceMeasurement,
) -> QueryVerificationWarning {
    QueryVerificationWarning {
        code: EVIDENCE_SELECTION_BOUNDED.to_string(),
        message: format!(
            "Source coverage is partial ({} entries, {} UTF-8 bytes selected); the answer must not claim complete corpus coverage.",
            measurement.source_entries, measurement.evidence_utf8_bytes
        ),
        related_segment_id: None,
        related_fact_id: None,
    }
}

/// Measures the exact generation evidence without reading anything new.
///
/// Duplicate identities are charged once. The text of every chunk is produced
/// by the same byte-bounded mapping the generator and verifier use. Structured
/// blocks are bounded to the same per-source unit. Reaching the source-entry or
/// aggregate byte bound is a typed refusal, never a silent truncation.
pub(crate) fn measure_selected_evidence(
    chunks: &[RuntimeMatchedChunk],
    evidence: &AuthoritativeAnswerEvidence,
    grounding: &AssistantGroundingEvidence,
) -> Result<SelectedEvidence, SemanticPreparationError> {
    let mut chunk_ids = BTreeSet::new();
    let mut block_ids = BTreeSet::new();
    let mut budget = EvidenceBudget::new();
    let rows = evidence.chunk_rows.iter().map(|row| (row.chunk_id, row)).collect::<HashMap<_, _>>();
    for chunk in chunks {
        if !chunk_ids.insert(chunk.chunk_id) {
            continue;
        }
        let bytes = match rows.get(&chunk.chunk_id) {
            Some(row) => chunk_answer_source_text(row).len(),
            None => chunk_evidence_bytes(chunk),
        };
        budget.admit_chunk_unchecked(chunk.chunk_id, bytes);
    }
    for block in &evidence.structured_blocks {
        if !block_ids.insert(block.block_id) {
            continue;
        }
        budget.admit_block_unchecked(block.block_id, block_evidence_bytes(block));
    }
    for reference in &grounding.document_references {
        if reference.exact_chunk_window.is_some_and(|window| chunk_ids.contains(&window.chunk_id)) {
            continue;
        }
        let revision_id = reference.revision_id.unwrap_or_else(Uuid::nil);
        let text_bytes =
            if reference.excerpt.trim().is_empty() { 0 } else { reference.excerpt.len() };
        budget.admit_document_reference_unchecked(
            reference.document_id,
            revision_id,
            reference.slice_start_offset,
            reference.slice_end_offset,
            text_bytes,
        );
    }

    for count in &grounding.word_counts {
        budget.charge(super::word_count::breakdown_bytes(&count.evidence));
    }
    let measurement = budget.measurement();
    if measurement.source_entries > MAX_SOURCE_ENTRIES {
        return Err(SemanticPreparationError::TooManySources(preparation_limit(
            SemanticPreparationBound::SourceEntries,
            measurement.source_entries,
        )));
    }
    if measurement.evidence_utf8_bytes > MAX_EVIDENCE_UTF8_BYTES {
        return Err(SemanticPreparationError::EvidenceTooLarge(preparation_limit(
            SemanticPreparationBound::EvidenceUtf8Bytes,
            measurement.evidence_utf8_bytes,
        )));
    }

    Ok(SelectedEvidence { chunk_ids, block_ids, measurement })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domains::query_ir::{EntityMention, EntityRole, QueryAct, QueryScope};
    use crate::services::query::execution::chunk_support::MAX_EVIDENCE_SOURCE_UTF8_BYTES;
    use crate::services::query::execution::types::RuntimeChunkScoreKind;

    fn chunk(rank: u128, text: &str) -> RuntimeMatchedChunk {
        RuntimeMatchedChunk {
            chunk_id: Uuid::from_u128(rank),
            document_id: Uuid::from_u128(10),
            revision_id: Uuid::from_u128(11),
            chunk_index: rank as i32,
            chunk_kind: Some("paragraph".to_string()),
            document_label: "doc".to_string(),
            excerpt: text.to_string(),
            score_kind: RuntimeChunkScoreKind::Relevance,
            score: Some(1.0),
            source_text: text.to_string(),
        }
    }

    fn empty_evidence() -> AuthoritativeAnswerEvidence {
        AuthoritativeAnswerEvidence {
            bundle: None,
            chunk_rows: Vec::new(),
            structured_blocks: Vec::new(),
            technical_facts: Vec::new(),
        }
    }

    fn block(rank: u128, text: &str) -> KnowledgeStructuredBlockRow {
        let now = ironrag_contracts::Timestamp::now();
        KnowledgeStructuredBlockRow {
            block_id: Uuid::from_u128(rank),
            workspace_id: Uuid::from_u128(20),
            library_id: Uuid::from_u128(21),
            document_id: Uuid::from_u128(22),
            revision_id: Uuid::from_u128(23),
            ordinal: rank as i32,
            block_kind: "table_row".to_string(),
            text: text.to_string(),
            normalized_text: text.to_string(),
            heading_trail: Vec::new(),
            section_path: Vec::new(),
            page_number: None,
            span_start: None,
            span_end: None,
            parent_block_id: None,
            table_coordinates_json: None,
            code_language: None,
            created_at: now,
            updated_at: now,
        }
    }

    #[test]
    fn multiple_sources_fit_and_report_exact_measurement() {
        let chunks =
            vec![chunk(1, "Alpha source."), chunk(2, "Bravo source."), chunk(3, "Charlie.")];
        let selected = measure_selected_evidence(
            &chunks,
            &empty_evidence(),
            &AssistantGroundingEvidence::default(),
        )
        .expect("three small sources fit");
        assert_eq!(selected.measurement.source_entries, 3);
        let expected = "Alpha source.".len() + "Bravo source.".len() + "Charlie.".len();
        assert_eq!(selected.measurement.evidence_utf8_bytes, expected);
        assert_eq!(selected.chunk_ids.len(), 3);
    }

    #[test]
    fn admitted_manifest_and_verifier_measure_the_same_identity_set() {
        let sources = vec![
            AdmittedAgentSource {
                chunk_id: Uuid::from_u128(1),
                document_id: Uuid::from_u128(10),
                document_revision_id: Uuid::from_u128(11),
                text: "alpha".to_string(),
            },
            AdmittedAgentSource {
                chunk_id: Uuid::from_u128(2),
                document_id: Uuid::from_u128(10),
                document_revision_id: Uuid::from_u128(11),
                text: "beta".to_string(),
            },
        ];
        let chunks = vec![chunk(1, "alpha"), chunk(2, "beta")];
        let manifest_budget = EvidenceBudget::from_agent_sources(&sources);
        let selected = measure_selected_evidence(
            &chunks,
            &empty_evidence(),
            &AssistantGroundingEvidence::default(),
        )
        .expect("admitted manifest fits");
        assert_eq!(
            selected.chunk_ids,
            sources.iter().map(|source| source.chunk_id).collect::<BTreeSet<_>>()
        );
        assert_eq!(selected.measurement, manifest_budget.measurement());
    }

    #[test]
    fn duplicate_chunk_identity_is_charged_once() {
        let chunks = vec![chunk(1, "Repeated source."), chunk(1, "Repeated source.")];
        let selected = measure_selected_evidence(
            &chunks,
            &empty_evidence(),
            &AssistantGroundingEvidence::default(),
        )
        .expect("duplicate identity fits");
        assert_eq!(selected.measurement.source_entries, 1);
        assert_eq!(selected.measurement.evidence_utf8_bytes, "Repeated source.".len());
        assert_eq!(selected.chunk_ids.len(), 1);
    }

    #[test]
    fn exact_document_window_and_selected_chunk_are_measured_once() {
        let window = crate::mcp_types::McpExactChunkWindow {
            workspace_id: Uuid::from_u128(20),
            library_id: Uuid::from_u128(21),
            document_id: Uuid::from_u128(10),
            revision_id: Uuid::from_u128(11),
            chunk_id: Uuid::from_u128(1),
            start_offset: 0,
            end_offset: 5,
        };
        let grounding = AssistantGroundingEvidence {
            document_references: vec![AssistantGroundingDocumentReference {
                exact_chunk_window: Some(window),
                document_id: window.document_id,
                revision_id: Some(window.revision_id),
                document_title: "doc".into(),
                source_uri: None,
                source_access: None,
                slice_start_offset: 0,
                slice_end_offset: 5,
                excerpt: "alpha".into(),
                rank: 1,
            }],
            ..Default::default()
        };
        let selected =
            measure_selected_evidence(&[chunk(1, "alpha")], &empty_evidence(), &grounding).unwrap();
        assert_eq!(selected.measurement.source_entries, 1);
        assert_eq!(selected.measurement.evidence_utf8_bytes, 5);
        assert_eq!(selected.chunk_ids, BTreeSet::from([window.chunk_id]));
    }

    #[test]
    fn duplicate_block_identity_is_charged_once() {
        let mut evidence = empty_evidence();
        evidence.structured_blocks =
            vec![block(1, "Repeated segment."), block(1, "Repeated segment.")];
        let selected =
            measure_selected_evidence(&[], &evidence, &AssistantGroundingEvidence::default())
                .expect("duplicate segment fits");
        assert_eq!(selected.measurement.source_entries, 1);
        assert_eq!(selected.measurement.evidence_utf8_bytes, "Repeated segment.".len());
        assert_eq!(selected.block_ids.len(), 1);
    }

    #[test]
    fn too_many_sources_are_a_typed_entry_refusal() {
        let chunks = (0..=MAX_SOURCE_ENTRIES as u128)
            .map(|i| chunk(i + 1, &format!("s{i}")))
            .collect::<Vec<_>>();
        let error = measure_selected_evidence(
            &chunks,
            &empty_evidence(),
            &AssistantGroundingEvidence::default(),
        )
        .expect_err("source entries over the cap must refuse");
        let measurement = error.limit_measurement().expect("typed limit");
        assert_eq!(measurement.bound, SemanticPreparationBound::SourceEntries);
        assert_eq!(measurement.actual, (MAX_SOURCE_ENTRIES + 1) as u64);
        assert_eq!(measurement.limit, MAX_SOURCE_ENTRIES as u64);
    }

    #[test]
    fn one_long_russian_source_is_bounded_below_the_aggregate() {
        let russian = "Привет, мир! ".repeat(2_000);
        assert!(russian.len() > MAX_EVIDENCE_UTF8_BYTES);
        let chunks = vec![chunk(1, &russian)];
        let selected = measure_selected_evidence(
            &chunks,
            &empty_evidence(),
            &AssistantGroundingEvidence::default(),
        )
        .expect("a single source is byte-bounded below the aggregate");
        assert_eq!(selected.measurement.source_entries, 1);
        assert!(selected.measurement.evidence_utf8_bytes <= MAX_EVIDENCE_SOURCE_UTF8_BYTES);
        assert!(selected.measurement.evidence_utf8_bytes <= MAX_EVIDENCE_UTF8_BYTES);
    }

    #[test]
    fn multiple_bounded_sources_still_refuse_when_the_aggregate_is_exceeded() {
        let text = "я".repeat(MAX_EVIDENCE_SOURCE_UTF8_BYTES / 2 - 1);
        let chunks = vec![chunk(1, &text), chunk(2, &text)];
        let error = measure_selected_evidence(
            &chunks,
            &empty_evidence(),
            &AssistantGroundingEvidence::default(),
        )
        .expect_err("two near-cap sources exceed the aggregate byte bound");
        let measurement = error.limit_measurement().expect("typed limit");
        assert_eq!(measurement.bound, SemanticPreparationBound::EvidenceUtf8Bytes);
        assert!(measurement.actual > measurement.limit);
    }

    #[test]
    fn retain_bounded_chunks_keeps_rank_order_and_charges_distinct_identity_once() {
        let mut chunks = vec![
            chunk(1, "rank-1"),
            chunk(1, "rank-1-duplicate"),
            chunk(2, "rank-2"),
            chunk(3, "rank-3"),
        ];
        let mut budget = EvidenceBudget::new();
        let ir = QueryIR::test_with_act_scope(QueryAct::RetrieveValue, QueryScope::SingleDocument);
        let retention = retain_bounded_chunks(&mut chunks, &mut budget, &ir, &HashMap::new(), &[]);
        assert_eq!(
            chunks.iter().map(|chunk| chunk.chunk_id).collect::<Vec<_>>(),
            vec![Uuid::from_u128(1), Uuid::from_u128(2), Uuid::from_u128(3),]
        );
        assert_eq!(retention.duplicates, 1);
        assert!(!retention.is_truncated());
        assert_eq!(retention.measurement.source_entries, 3);
        assert_eq!(retention.measurement.evidence_utf8_bytes, 6 + 6 + 6);
    }

    #[test]
    fn retain_bounded_chunks_stops_before_the_aggregate_and_skips_only_non_fitting_sources() {
        let large = "a".repeat(MAX_EVIDENCE_SOURCE_UTF8_BYTES);
        let mut chunks = vec![
            chunk(1, &large),
            chunk(2, &"b".repeat(MAX_EVIDENCE_SOURCE_UTF8_BYTES)),
            chunk(3, "small"),
        ];
        let mut budget = EvidenceBudget::new();
        let ir = QueryIR::test_with_act_scope(QueryAct::RetrieveValue, QueryScope::SingleDocument);
        let retention = retain_bounded_chunks(&mut chunks, &mut budget, &ir, &HashMap::new(), &[]);
        // First source fits the per-source cap; second would exceed the
        // aggregate and is skipped; the later small source still fits.
        assert_eq!(
            chunks.iter().map(|chunk| chunk.chunk_id).collect::<Vec<_>>(),
            vec![Uuid::from_u128(1), Uuid::from_u128(3),]
        );
        assert_eq!(retention.over_budget, 1);
        assert!(retention.is_truncated());
        assert!(retention.measurement.evidence_utf8_bytes <= MAX_EVIDENCE_UTF8_BYTES);
    }

    #[test]
    fn retain_bounded_blocks_measures_distinct_segments() {
        let mut blocks = vec![block(1, "segment-a"), block(1, "segment-a"), block(2, "segment-b")];
        let mut budget = EvidenceBudget::new();
        let ir = QueryIR::test_with_act_scope(QueryAct::RetrieveValue, QueryScope::SingleDocument);
        let retention = retain_bounded_blocks(&mut blocks, &mut budget, &ir, None);
        assert_eq!(blocks.len(), 2);
        assert_eq!(retention.duplicates, 1);
        assert_eq!(retention.measurement.source_entries, 2);
        assert_eq!(
            retention.measurement.evidence_utf8_bytes,
            "segment-a".len() + "segment-b".len()
        );
    }

    #[test]
    fn focused_segment_survives_the_entry_limit_in_source_order() {
        let mut ir =
            QueryIR::test_with_act_scope(QueryAct::RetrieveValue, QueryScope::SingleDocument);
        ir.target_entities
            .push(EntityMention { label: "check_capacity".into(), role: EntityRole::Subject });
        let question = "Which status does check_capacity report?";
        let mut blocks = (1..=MAX_SOURCE_ENTRIES as u128)
            .map(|id| {
                let mut segment = block(id, "check_capacity_old");
                segment.heading_trail.push("check_capacity".into());
                segment
            })
            .collect::<Vec<_>>();
        let target = MAX_SOURCE_ENTRIES as u128 + 1;
        blocks.push(block(target, "check_capacity: ready"));
        let mut budget = EvidenceBudget::new();
        let retention = retain_bounded_blocks(&mut blocks, &mut budget, &ir, None);
        assert_eq!(retention.over_budget, 1);
        assert_eq!(retention.measurement.source_entries, MAX_SOURCE_ENTRIES);
        assert_eq!(blocks.last().unwrap().ordinal, target as i32);
        let prompt = super::super::super::answer::render_prepared_segment_section(
            question,
            Some(&ir),
            &blocks,
            false,
        );
        assert!(prompt.contains("check_capacity: ready"));
    }

    #[test]
    fn renderer_focus_reserves_only_matching_revision_segments_in_mixed_evidence() {
        use super::super::super::authoritative_answer_context::{
            build_authoritative_answer_context_for_focus, focus_document_id,
        };
        use crate::domains::query_ir::{DocumentHint, LiteralKind, LiteralSpan};

        let question = "In guide.md, find token in the Settings table.";
        let mut ir =
            QueryIR::test_with_act_scope(QueryAct::RetrieveValue, QueryScope::SingleDocument);
        ir.document_focus = Some(DocumentHint { hint: "guide.md".into() });
        ir.literal_constraints
            .push(LiteralSpan { text: "token".into(), kind: LiteralKind::Identifier });
        let chunks = (1..=26)
            .map(|id| {
                let mut item = chunk(id, "ordinary chunk");
                item.document_label = "guide.md".into();
                item
            })
            .collect::<Vec<_>>();
        let focus = focus_document_id(question, &ir, &chunks);
        assert_eq!(focus, Some(Uuid::from_u128(10)));
        let target = 80;
        let blocks = (1..=88)
            .map(|id| {
                let mut item =
                    block(id, if id == target { "token = enabled" } else { "ordinary row" });
                if id % 5 != 0 {
                    item.document_id = Uuid::from_u128(10);
                    item.revision_id = Uuid::from_u128(11);
                } else {
                    item.text = "token = foreign".into();
                    item.normalized_text = item.text.clone();
                }
                item
            })
            .collect::<Vec<_>>();
        // The target must belong to the renderer's document.
        let mut blocks = blocks;
        blocks[(target - 1) as usize].document_id = Uuid::from_u128(10);
        blocks[(target - 1) as usize].revision_id = Uuid::from_u128(11);
        blocks[(target - 1) as usize].text = "token = enabled".into();
        blocks[(target - 1) as usize].normalized_text = "token = enabled".into();
        let select = |ir: &QueryIR,
                      chunks: &[RuntimeMatchedChunk],
                      focus: Option<Uuid>,
                      rows: &[KnowledgeStructuredBlockRow]| {
            let mut rows = rows.to_vec();
            let mut budget = EvidenceBudget::from_chunks(chunks);
            retain_bounded_blocks(&mut rows, &mut budget, ir, focus.map(|id| (id, chunks)));
            rows
        };
        let selected = select(&ir, &chunks, focus, &blocks);
        assert!(selected.iter().any(|b| b.block_id == Uuid::from_u128(target)));
        assert!(selected.iter().any(|b| b.block_id == Uuid::from_u128(5)));
        assert!(selected.windows(2).all(|pair| pair[0].ordinal < pair[1].ordinal));
        let mut evidence = empty_evidence();
        evidence.structured_blocks = selected;
        let rendered = build_authoritative_answer_context_for_focus(
            question,
            &ir,
            None,
            &evidence,
            &chunks,
            &[],
            focus,
        );
        assert!(rendered.contains("token = enabled"));
        assert!(!rendered.contains("token = foreign"));

        let contains_target = |rows: Vec<KnowledgeStructuredBlockRow>| {
            rows.iter().any(|b| b.block_id == Uuid::from_u128(target))
        };
        assert!(!contains_target(select(&ir, &chunks, None, &blocks)));
        let mut other_revision = chunks.clone();
        other_revision[0].revision_id = Uuid::from_u128(99);
        assert!(!contains_target(select(&ir, &other_revision, focus, &blocks)));
        let mut stale = blocks.clone();
        stale[0].revision_id = Uuid::from_u128(99);
        assert!(!contains_target(select(&ir, &chunks, focus, &stale)));
        let mut other_act = ir.clone();
        other_act.act = QueryAct::Describe;
        assert!(!contains_target(select(&other_act, &chunks, focus, &blocks)));
    }

    #[test]
    fn focused_segment_respects_the_byte_limit_and_does_not_reorder_a_slice() {
        use crate::domains::query_ir::{SourceSliceDirection, SourceSliceFilter, SourceSliceSpec};

        let mut ir =
            QueryIR::test_with_act_scope(QueryAct::RetrieveValue, QueryScope::SingleDocument);
        let target = "лимит: 10";
        ir.target_entities
            .push(EntityMention { label: "лимит".into(), role: EntityRole::Subject });
        let mut initial = EvidenceBudget::new();
        initial.try_admit_chunk(Uuid::from_u128(1), MAX_EVIDENCE_SOURCE_UTF8_BYTES);
        initial.try_admit_chunk(
            Uuid::from_u128(2),
            MAX_EVIDENCE_UTF8_BYTES - MAX_EVIDENCE_SOURCE_UTF8_BYTES - target.len(),
        );
        let select = |ir: &QueryIR| {
            let mut blocks =
                vec![block(1, "other"), block(2, "лимит: too large"), block(3, target)];
            let result = retain_bounded_blocks(&mut blocks, &mut initial.clone(), ir, None);
            assert_eq!(result.over_budget, 2);
            assert_eq!(blocks.len(), 1);
            (blocks[0].ordinal, result.measurement.evidence_utf8_bytes)
        };
        assert_eq!(select(&ir), (3, MAX_EVIDENCE_UTF8_BYTES));
        ir.source_slice = Some(SourceSliceSpec {
            direction: SourceSliceDirection::Head,
            count: Some(1),
            filter: SourceSliceFilter::None,
        });
        assert_eq!(select(&ir).0, 1);
    }

    #[test]
    fn identifier_priority_does_not_cross_revision_or_visible_text_boundaries() {
        use super::super::super::answer::prepared_segment_anchor_ranks;
        use crate::domains::query_ir::{LiteralKind, LiteralSpan};

        let mut ir =
            QueryIR::test_with_act_scope(QueryAct::RetrieveValue, QueryScope::SingleDocument);
        ir.literal_constraints
            .push(LiteralSpan { text: "pool_size".into(), kind: LiteralKind::Identifier });
        let prefix = " ".repeat(MAX_EVIDENCE_SOURCE_UTF8_BYTES);
        let mut blocks = [block(1, &format!("{prefix}pool_size")), block(2, "pool_size = 8")];
        assert_eq!(prepared_segment_anchor_ranks(&ir, &blocks, None), [1]);
        blocks[1].revision_id = Uuid::now_v7();
        assert!(prepared_segment_anchor_ranks(&ir, &blocks, None).is_empty());
    }

    #[test]
    fn structured_segments_are_counted_and_byte_bounded() {
        let russian = "я".repeat(MAX_EVIDENCE_SOURCE_UTF8_BYTES);
        let mut evidence = empty_evidence();
        evidence.structured_blocks = vec![block(1, &russian)];
        let selected =
            measure_selected_evidence(&[], &evidence, &AssistantGroundingEvidence::default())
                .expect("one bounded segment fits");
        assert_eq!(selected.measurement.source_entries, 1);
        assert_eq!(selected.measurement.evidence_utf8_bytes, MAX_EVIDENCE_SOURCE_UTF8_BYTES);
        assert_eq!(selected.block_ids.len(), 1);
    }

    #[test]
    fn structured_segments_cannot_bypass_the_aggregate() {
        let text = "я".repeat(MAX_EVIDENCE_SOURCE_UTF8_BYTES);
        let mut evidence = empty_evidence();
        evidence.structured_blocks = vec![block(1, &text), block(2, &text)];
        let error =
            measure_selected_evidence(&[], &evidence, &AssistantGroundingEvidence::default())
                .expect_err("two near-cap segments exceed the aggregate byte bound");
        let measurement = error.limit_measurement().expect("typed limit");
        assert_eq!(measurement.bound, SemanticPreparationBound::EvidenceUtf8Bytes);
        assert_eq!(measurement.actual, (MAX_EVIDENCE_SOURCE_UTF8_BYTES * 2) as u64);
        assert_eq!(measurement.limit, MAX_EVIDENCE_UTF8_BYTES as u64);
    }
}
