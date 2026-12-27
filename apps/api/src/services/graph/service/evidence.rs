use anyhow::{Context, Result};
use ironrag_contracts::Timestamp;
use uuid::Uuid;

use crate::{
    app::state::AppState,
    domains::knowledge::{GraphEvidenceLiteralSpan, GraphEvidenceRecord, TypedTechnicalFact},
    infra::knowledge_plane::EvidenceEdgeTargets,
    infra::knowledge_rows::{
        KnowledgeEntityCandidateRow, KnowledgeEntityRow, KnowledgeEvidenceRow,
        KnowledgeRelationCandidateRow, KnowledgeRelationRow, NewKnowledgeEntityCandidate,
        NewKnowledgeEvidence, NewKnowledgeRelationCandidate,
    },
};

use super::{
    GraphRevisionContext, GraphService, ReconciledRelationCandidate, deterministic_evidence_id,
};

#[derive(Debug, Clone, Default)]
pub(super) struct ResolvedGraphEvidenceSupport {
    pub(super) block_id: Option<Uuid>,
    pub(super) fact_id: Option<Uuid>,
    pub(super) literal_spans: Vec<GraphEvidenceLiteralSpan>,
    pub(super) evidence_kind: String,
}

pub(super) trait EntityEvidenceCandidate {
    fn chunk_id(&self) -> Option<Uuid>;
    fn candidate_label(&self) -> &str;
    fn extraction_method(&self) -> &str;
    fn confidence(&self) -> Option<f64>;
}

impl EntityEvidenceCandidate for KnowledgeEntityCandidateRow {
    fn chunk_id(&self) -> Option<Uuid> {
        self.chunk_id
    }

    fn candidate_label(&self) -> &str {
        &self.candidate_label
    }

    fn extraction_method(&self) -> &str {
        &self.extraction_method
    }

    fn confidence(&self) -> Option<f64> {
        self.confidence
    }
}

impl EntityEvidenceCandidate for NewKnowledgeEntityCandidate {
    fn chunk_id(&self) -> Option<Uuid> {
        self.chunk_id
    }

    fn candidate_label(&self) -> &str {
        &self.candidate_label
    }

    fn extraction_method(&self) -> &str {
        &self.extraction_method
    }

    fn confidence(&self) -> Option<f64> {
        self.confidence
    }
}

pub(super) trait RelationEvidenceCandidate {
    fn chunk_id(&self) -> Option<Uuid>;
    fn subject_candidate_key(&self) -> &str;
    fn predicate(&self) -> &str;
    fn object_candidate_key(&self) -> &str;
    fn normalized_assertion(&self) -> &str;
    fn extraction_method(&self) -> &str;
    fn confidence(&self) -> Option<f64>;
}

impl RelationEvidenceCandidate for KnowledgeRelationCandidateRow {
    fn chunk_id(&self) -> Option<Uuid> {
        self.chunk_id
    }

    fn subject_candidate_key(&self) -> &str {
        &self.subject_candidate_key
    }

    fn predicate(&self) -> &str {
        &self.predicate
    }

    fn object_candidate_key(&self) -> &str {
        &self.object_candidate_key
    }

    fn normalized_assertion(&self) -> &str {
        &self.normalized_assertion
    }

    fn extraction_method(&self) -> &str {
        &self.extraction_method
    }

    fn confidence(&self) -> Option<f64> {
        self.confidence
    }
}

impl RelationEvidenceCandidate for NewKnowledgeRelationCandidate {
    fn chunk_id(&self) -> Option<Uuid> {
        self.chunk_id
    }

    fn subject_candidate_key(&self) -> &str {
        &self.subject_candidate_key
    }

    fn predicate(&self) -> &str {
        &self.predicate
    }

    fn object_candidate_key(&self) -> &str {
        &self.object_candidate_key
    }

    fn normalized_assertion(&self) -> &str {
        &self.normalized_assertion
    }

    fn extraction_method(&self) -> &str {
        &self.extraction_method
    }

    fn confidence(&self) -> Option<f64> {
        self.confidence
    }
}

impl RelationEvidenceCandidate for ReconciledRelationCandidate {
    fn chunk_id(&self) -> Option<Uuid> {
        self.row.chunk_id
    }

    fn subject_candidate_key(&self) -> &str {
        &self.subject_candidate_key
    }

    fn predicate(&self) -> &str {
        &self.predicate
    }

    fn object_candidate_key(&self) -> &str {
        &self.object_candidate_key
    }

    fn normalized_assertion(&self) -> &str {
        &self.normalized_assertion
    }

    fn extraction_method(&self) -> &str {
        &self.row.extraction_method
    }

    fn confidence(&self) -> Option<f64> {
        self.row.confidence
    }
}

/// Evidence-resolution inputs for one entity candidate's upsert.
///
/// Groups the identity key and the supporting chunk/technical-fact slices so
/// the same-typed optional and slice arguments are not passed positionally.
pub(super) struct EntityEvidenceContext<'a> {
    pub(super) identity_key: &'a str,
    pub(super) supporting_chunk: Option<&'a crate::infra::knowledge_rows::KnowledgeChunkRow>,
    pub(super) revision_facts: &'a [TypedTechnicalFact],
}

/// Evidence-resolution inputs for one relation candidate's upsert.
pub(super) struct RelationEvidenceContext<'a> {
    pub(super) supporting_chunk: Option<&'a crate::infra::knowledge_rows::KnowledgeChunkRow>,
    pub(super) revision_facts: &'a [TypedTechnicalFact],
}

impl GraphService {
    pub(super) async fn upsert_current_entity_evidence<C>(
        &self,
        state: &AppState,
        revision: &GraphRevisionContext,
        candidate: &C,
        entity: &KnowledgeEntityRow,
        context: EntityEvidenceContext<'_>,
    ) -> Result<KnowledgeEvidenceRow>
    where
        C: EntityEvidenceCandidate,
    {
        let EntityEvidenceContext { identity_key, supporting_chunk, revision_facts } = context;
        let evidence_id = deterministic_evidence_id(
            revision.library_id,
            revision.revision_id,
            candidate.chunk_id(),
            "entity",
            identity_key,
        );
        let excerpt = candidate.candidate_label().to_string();
        let support = resolve_entity_evidence_support(
            candidate.candidate_label(),
            excerpt.as_str(),
            supporting_chunk,
            revision_facts,
        );
        let evidence = graph_evidence_record(
            evidence_id,
            revision,
            candidate.chunk_id(),
            excerpt,
            candidate.confidence(),
            support,
        );
        let row = persist_graph_evidence(
            state,
            revision,
            candidate.extraction_method(),
            &evidence,
            EvidenceSupportTarget::Entity(entity.entity_id),
            "failed to upsert knowledge entity evidence",
        )
        .await?;
        if let Some(chunk_id) = candidate.chunk_id() {
            self.upsert_chunk_mentions_entity_edge(
                state,
                chunk_id,
                entity.entity_id,
                candidate.confidence(),
                revision.library_id,
            )
            .await?;
        }
        Ok(row)
    }

    pub(super) async fn upsert_current_relation_evidence<C>(
        &self,
        state: &AppState,
        revision: &GraphRevisionContext,
        candidate: &C,
        relation: &KnowledgeRelationRow,
        context: RelationEvidenceContext<'_>,
    ) -> Result<KnowledgeEvidenceRow>
    where
        C: RelationEvidenceCandidate,
    {
        let RelationEvidenceContext { supporting_chunk, revision_facts } = context;
        let evidence_id = deterministic_evidence_id(
            revision.library_id,
            revision.revision_id,
            candidate.chunk_id(),
            "relation",
            candidate.normalized_assertion(),
        );
        let excerpt = format!(
            "{} {} {}",
            candidate.subject_candidate_key(),
            candidate.predicate(),
            candidate.object_candidate_key()
        );
        let support = resolve_relation_evidence_support(
            candidate.subject_candidate_key(),
            candidate.predicate(),
            candidate.object_candidate_key(),
            excerpt.as_str(),
            supporting_chunk,
            revision_facts,
        );
        let evidence = graph_evidence_record(
            evidence_id,
            revision,
            candidate.chunk_id(),
            excerpt,
            candidate.confidence(),
            support,
        );
        let row = persist_graph_evidence(
            state,
            revision,
            candidate.extraction_method(),
            &evidence,
            EvidenceSupportTarget::Relation(relation.relation_id),
            "failed to upsert knowledge relation evidence",
        )
        .await?;
        let subject = self
            .upsert_placeholder_entity_for_key(
                state,
                revision.library_id,
                revision.workspace_id,
                candidate.subject_candidate_key(),
            )
            .await?;
        let object = self
            .upsert_placeholder_entity_for_key(
                state,
                revision.library_id,
                revision.workspace_id,
                candidate.object_candidate_key(),
            )
            .await?;
        self.upsert_relation_edges(state, relation, &subject, &object).await?;
        Ok(row)
    }
}

/// Assemble an evidence record from already-resolved support. Both the entity
/// and relation upserts share this exact field layout; the only per-kind
/// difference is how `support` was resolved, which stays at the call site.
fn graph_evidence_record(
    evidence_id: Uuid,
    revision: &GraphRevisionContext,
    chunk_id: Option<Uuid>,
    quote_text: String,
    confidence: Option<f64>,
    support: ResolvedGraphEvidenceSupport,
) -> GraphEvidenceRecord {
    GraphEvidenceRecord {
        evidence_id,
        library_id: revision.library_id,
        revision_id: revision.revision_id,
        chunk_id,
        block_id: support.block_id,
        fact_id: support.fact_id,
        quote_text,
        literal_spans: support.literal_spans,
        confidence,
        evidence_kind: support.evidence_kind,
        created_at: Timestamp::now(),
    }
}

/// Persist an evidence record with its revision, library and supporting
/// entity/relation edges. `supporting_fact_id` is taken from the record so the
/// edge always points at the fact the record captured.
enum EvidenceSupportTarget {
    Entity(Uuid),
    Relation(Uuid),
}

async fn persist_graph_evidence(
    state: &AppState,
    revision: &GraphRevisionContext,
    extraction_method: &str,
    evidence: &GraphEvidenceRecord,
    target: EvidenceSupportTarget,
    failure_context: &'static str,
) -> Result<KnowledgeEvidenceRow> {
    let (supporting_entity_id, supporting_relation_id) = match target {
        EvidenceSupportTarget::Entity(entity_id) => (Some(entity_id), None),
        EvidenceSupportTarget::Relation(relation_id) => (None, Some(relation_id)),
    };
    state
        .graph_store
        .upsert_evidence_with_edges(
            &graph_evidence_record_to_new_evidence(
                revision.workspace_id,
                revision.document_id,
                revision.revision_number,
                extraction_method,
                evidence,
            ),
            EvidenceEdgeTargets {
                source_revision_id: Some(revision.revision_id),
                supporting_entity_id,
                supporting_relation_id,
                supporting_fact_id: evidence.fact_id,
                library_id: revision.library_id,
            },
        )
        .await
        .context(failure_context)
}

fn graph_evidence_record_to_new_evidence(
    workspace_id: Uuid,
    document_id: Uuid,
    freshness_generation: i64,
    extraction_method: &str,
    record: &GraphEvidenceRecord,
) -> NewKnowledgeEvidence {
    let span_start = record.literal_spans.iter().map(|span| span.start_offset).min();
    let span_end = record.literal_spans.iter().map(|span| span.end_offset).max();
    NewKnowledgeEvidence {
        evidence_id: record.evidence_id,
        workspace_id,
        library_id: record.library_id,
        document_id,
        revision_id: record.revision_id,
        chunk_id: record.chunk_id,
        block_id: record.block_id,
        fact_id: record.fact_id,
        span_start,
        span_end,
        quote_text: record.quote_text.clone(),
        literal_spans_json: serde_json::to_value(&record.literal_spans)
            .unwrap_or_else(|_| serde_json::json!([])),
        evidence_kind: record.evidence_kind.clone(),
        extraction_method: extraction_method.to_string(),
        confidence: record.confidence,
        evidence_state: "active".to_string(),
        freshness_generation,
        created_at: Some(record.created_at),
        updated_at: Some(Timestamp::now()),
    }
}

pub(super) fn resolve_entity_evidence_support(
    candidate_label: &str,
    quote_text: &str,
    supporting_chunk: Option<&crate::infra::knowledge_rows::KnowledgeChunkRow>,
    revision_facts: &[TypedTechnicalFact],
) -> ResolvedGraphEvidenceSupport {
    let fact = revision_facts
        .iter()
        .filter(|fact| fact_supports_chunk(fact, supporting_chunk))
        .find(|fact| technical_fact_matches_literals(fact, &[candidate_label]));
    let block_id = fact
        .and_then(|fact| fact.support_block_ids.first().copied())
        .or_else(|| supporting_chunk.and_then(|chunk| chunk.support_block_ids.first().copied()));
    ResolvedGraphEvidenceSupport {
        block_id,
        fact_id: fact.map(|fact| fact.fact_id),
        literal_spans: literal_spans_for_quote(quote_text, &[candidate_label]),
        evidence_kind: if fact.is_some() {
            "entity_fact_support".to_string()
        } else if block_id.is_some() {
            "entity_block_support".to_string()
        } else {
            "entity_candidate".to_string()
        },
    }
}

fn resolve_relation_evidence_support(
    subject: &str,
    predicate: &str,
    object: &str,
    quote_text: &str,
    supporting_chunk: Option<&crate::infra::knowledge_rows::KnowledgeChunkRow>,
    revision_facts: &[TypedTechnicalFact],
) -> ResolvedGraphEvidenceSupport {
    let fact = revision_facts
        .iter()
        .filter(|fact| fact_supports_chunk(fact, supporting_chunk))
        .find(|fact| technical_fact_matches_relation(fact, subject, predicate, object));
    let block_id = fact
        .and_then(|fact| fact.support_block_ids.first().copied())
        .or_else(|| supporting_chunk.and_then(|chunk| chunk.support_block_ids.first().copied()));
    ResolvedGraphEvidenceSupport {
        block_id,
        fact_id: fact.map(|fact| fact.fact_id),
        literal_spans: literal_spans_for_quote(quote_text, &[subject, predicate, object]),
        evidence_kind: if fact.is_some() {
            "relation_fact_support".to_string()
        } else if block_id.is_some() {
            "relation_block_support".to_string()
        } else {
            "relation_candidate".to_string()
        },
    }
}

fn fact_supports_chunk(
    fact: &TypedTechnicalFact,
    supporting_chunk: Option<&crate::infra::knowledge_rows::KnowledgeChunkRow>,
) -> bool {
    let Some(chunk) = supporting_chunk else {
        return true;
    };
    fact.support_chunk_ids.contains(&chunk.chunk_id)
        || fact.support_block_ids.iter().any(|block_id| chunk.support_block_ids.contains(block_id))
}

fn technical_fact_matches_literals(fact: &TypedTechnicalFact, literals: &[&str]) -> bool {
    let haystack = technical_fact_match_haystack(fact);
    literals
        .iter()
        .map(|literal| normalize_evidence_literal(literal))
        .filter(|literal| !literal.is_empty())
        .all(|literal| haystack.contains(&literal))
}

fn technical_fact_matches_relation(
    fact: &TypedTechnicalFact,
    subject: &str,
    predicate: &str,
    object: &str,
) -> bool {
    let haystack = technical_fact_match_haystack(fact);
    let needles = [subject, predicate, object]
        .into_iter()
        .map(normalize_evidence_literal)
        .filter(|literal| !literal.is_empty())
        .collect::<Vec<_>>();
    if needles.is_empty() {
        return false;
    }
    let matched = needles.iter().filter(|literal| haystack.contains(literal.as_str())).count();
    matched >= needles.len().min(2)
}

fn technical_fact_match_haystack(fact: &TypedTechnicalFact) -> String {
    let mut parts = Vec::<String>::new();
    parts.push(normalize_evidence_literal(&fact.display_value));
    parts.push(normalize_evidence_literal(&fact.normalized_value.normalized_string()));
    for qualifier in &fact.qualifiers {
        parts.push(normalize_evidence_literal(&qualifier.key));
        parts.push(normalize_evidence_literal(&qualifier.value));
    }
    parts.retain(|part| !part.is_empty());
    parts.join(" ")
}

fn literal_spans_for_quote(quote_text: &str, literals: &[&str]) -> Vec<GraphEvidenceLiteralSpan> {
    let mut spans = Vec::<GraphEvidenceLiteralSpan>::new();
    for literal in literals {
        let trimmed = literal.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(start_offset) = quote_text.find(trimmed) {
            let end_offset = start_offset.saturating_add(trimmed.len());
            spans.push(GraphEvidenceLiteralSpan {
                start_offset: i32::try_from(start_offset).unwrap_or(i32::MAX),
                end_offset: i32::try_from(end_offset).unwrap_or(i32::MAX),
                literal: trimmed.to_string(),
            });
        }
    }
    spans
}

pub(super) fn relation_fields_are_semantically_empty(
    subject: &str,
    predicate: &str,
    object: &str,
) -> bool {
    [
        normalize_evidence_literal(subject),
        normalize_evidence_literal(predicate),
        normalize_evidence_literal(object),
    ]
    .into_iter()
    .any(|value| value.is_empty())
}

pub(super) fn normalize_evidence_literal(value: &str) -> String {
    value
        .trim()
        .chars()
        .filter(|ch| !ch.is_whitespace() && !matches!(ch, '"' | '\'' | '`'))
        .flat_map(char::to_lowercase)
        .collect()
}
