use std::collections::{HashMap, HashSet};

use ironrag_contracts::assistant::semantic_verification::SemanticVerificationReport;

use crate::services::query::reference_selection::{
    ClaimReferenceIdentity, ReferenceSelectionCandidate, chunk_group_key, document_group_key,
    entity_group_key, relation_group_key, revision_group_key, segment_group_key,
    select_reference_indices, semantic_evidence_needs,
};

use super::*;

pub(super) use crate::domains::query::VISIBLE_REFERENCE_LIMIT as UI_VISIBLE_REFERENCE_LIMIT;

pub(super) struct UiReferenceProjection {
    chunk_references: Vec<ironrag_contracts::assistant::AssistantChunkReference>,
    prepared_segment_references:
        Vec<ironrag_contracts::assistant::AssistantPreparedSegmentReference>,
    document_window_references: Vec<ironrag_contracts::assistant::AssistantDocumentWindowReference>,
    technical_fact_references: Vec<ironrag_contracts::assistant::AssistantTechnicalFactReference>,
    entity_references: Vec<ironrag_contracts::assistant::AssistantEntityReference>,
    relation_references: Vec<ironrag_contracts::assistant::AssistantRelationReference>,
    summary: ironrag_contracts::assistant::AssistantReferenceSummary,
}

enum UiRankedReference {
    Chunk(ironrag_contracts::assistant::AssistantChunkReference),
    PreparedSegment(ironrag_contracts::assistant::AssistantPreparedSegmentReference),
    DocumentWindow(ironrag_contracts::assistant::AssistantDocumentWindowReference),
    TechnicalFact(ironrag_contracts::assistant::AssistantTechnicalFactReference),
    Entity(ironrag_contracts::assistant::AssistantEntityReference),
    Relation(ironrag_contracts::assistant::AssistantRelationReference),
}

/// The reference arrays of one evidence bundle or execution detail, before the
/// shared UI projection assigns their mixed selection.
pub(super) struct UiReferenceArrays {
    pub(super) chunk_references: Vec<ironrag_contracts::assistant::AssistantChunkReference>,
    pub(super) prepared_segment_references:
        Vec<ironrag_contracts::assistant::AssistantPreparedSegmentReference>,
    pub(super) document_window_references:
        Vec<ironrag_contracts::assistant::AssistantDocumentWindowReference>,
    pub(super) technical_fact_references:
        Vec<ironrag_contracts::assistant::AssistantTechnicalFactReference>,
    pub(super) entity_references: Vec<ironrag_contracts::assistant::AssistantEntityReference>,
    pub(super) relation_references: Vec<ironrag_contracts::assistant::AssistantRelationReference>,
}

pub(super) fn project_ui_reference_arrays(
    arrays: UiReferenceArrays,
    total_count_hint: Option<usize>,
    semantic_verification: Option<&SemanticVerificationReport>,
) -> UiReferenceProjection {
    let UiReferenceArrays {
        chunk_references,
        prepared_segment_references,
        document_window_references,
        technical_fact_references,
        entity_references,
        relation_references,
    } = arrays;
    let cited_segments: HashSet<Uuid> = semantic_verification
        .map(|report| {
            report
                .sources
                .iter()
                .filter_map(|source| match source.locator {
                    ironrag_contracts::assistant::semantic_verification::SemanticSourceLocator::Segment {
                        segment_id,
                    } => Some(segment_id),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default();
    let mut deduplicated_segments = Vec::with_capacity(prepared_segment_references.len());
    let mut seen_segment_signatures = HashSet::new();
    for reference in prepared_segment_references {
        if cited_segments.contains(&reference.segment_id)
            || seen_segment_signatures.insert((
                reference.revision_id,
                reference.rank,
                reference.block_kind.clone(),
                reference.heading_trail.clone(),
                reference.section_path.clone(),
            ))
        {
            deduplicated_segments.push(reference);
        }
    }
    let prepared_segment_references = deduplicated_segments;
    let visible_count = chunk_references
        .len()
        .saturating_add(prepared_segment_references.len())
        .saturating_add(document_window_references.len())
        .saturating_add(technical_fact_references.len())
        .saturating_add(entity_references.len())
        .saturating_add(relation_references.len());
    let total_count = total_count_hint.unwrap_or(visible_count).max(visible_count);
    let mut references = Vec::with_capacity(visible_count);
    let mut candidates = Vec::with_capacity(visible_count);
    let mut identities = HashMap::new();

    for reference in chunk_references {
        let index = references.len();
        identities.insert(ClaimReferenceIdentity::Chunk(reference.chunk_id), index);
        candidates.push(ReferenceSelectionCandidate {
            rank: reference.rank.unwrap_or(i32::MAX),
            kind_order: 0,
            group: reference
                .document_id
                .map(document_group_key)
                .unwrap_or_else(|| chunk_group_key(reference.chunk_id)),
            document_backed: true,
        });
        references.push(Some(UiRankedReference::Chunk(reference)));
    }
    for reference in prepared_segment_references {
        let index = references.len();
        identities.insert(ClaimReferenceIdentity::Segment(reference.segment_id), index);
        candidates.push(ReferenceSelectionCandidate {
            rank: reference.rank,
            kind_order: 1,
            group: reference
                .document_id
                .map(document_group_key)
                .unwrap_or_else(|| segment_group_key(reference.segment_id)),
            document_backed: true,
        });
        references.push(Some(UiRankedReference::PreparedSegment(reference)));
    }
    for reference in document_window_references {
        if let Some(source_id) = &reference.semantic_source_id {
            identities.insert(
                ClaimReferenceIdentity::DocumentWindow(source_id.clone()),
                references.len(),
            );
        }
        candidates.push(ReferenceSelectionCandidate {
            rank: reference.rank,
            kind_order: 1,
            group: document_group_key(reference.document_id),
            document_backed: true,
        });
        references.push(Some(UiRankedReference::DocumentWindow(reference)));
    }
    for reference in technical_fact_references {
        candidates.push(ReferenceSelectionCandidate {
            rank: reference.rank,
            kind_order: 2,
            group: revision_group_key(reference.revision_id),
            document_backed: false,
        });
        references.push(Some(UiRankedReference::TechnicalFact(reference)));
    }
    for reference in entity_references {
        candidates.push(ReferenceSelectionCandidate {
            rank: reference.rank,
            kind_order: 3,
            group: entity_group_key(reference.node_id),
            document_backed: false,
        });
        references.push(Some(UiRankedReference::Entity(reference)));
    }
    for reference in relation_references {
        candidates.push(ReferenceSelectionCandidate {
            rank: reference.rank,
            kind_order: 4,
            group: relation_group_key(reference.edge_id),
            document_backed: false,
        });
        references.push(Some(UiRankedReference::Relation(reference)));
    }

    // A report-only slice stays in the report. Only hydrated windows with a
    // matching source identity participate in the ranked references.
    let claim_units =
        semantic_verification.map(|report| ui_claim_units(report, &identities)).unwrap_or_default();
    let selection = select_reference_indices(&candidates, &claim_units, UI_VISIBLE_REFERENCE_LIMIT);
    let returned_count = selection.indices.len();
    let mut projected = UiReferenceProjection {
        chunk_references: Vec::new(),
        prepared_segment_references: Vec::new(),
        document_window_references: Vec::new(),
        technical_fact_references: Vec::new(),
        entity_references: Vec::new(),
        relation_references: Vec::new(),
        summary: ironrag_contracts::assistant::AssistantReferenceSummary {
            total_count,
            returned_count,
            truncated: total_count > returned_count,
        },
    };
    for index in selection.indices {
        let Some(reference) = references[index].take() else {
            continue;
        };
        match reference {
            UiRankedReference::Chunk(reference) => projected.chunk_references.push(reference),
            UiRankedReference::PreparedSegment(reference) => {
                projected.prepared_segment_references.push(reference);
            }
            UiRankedReference::DocumentWindow(reference) => {
                projected.document_window_references.push(reference);
            }
            UiRankedReference::TechnicalFact(reference) => {
                projected.technical_fact_references.push(reference);
            }
            UiRankedReference::Entity(reference) => projected.entity_references.push(reference),
            UiRankedReference::Relation(reference) => projected.relation_references.push(reference),
        }
    }
    projected
}

fn ui_claim_units(
    report: &SemanticVerificationReport,
    identities: &HashMap<ClaimReferenceIdentity, usize>,
) -> Vec<Vec<usize>> {
    let sources = report
        .sources
        .iter()
        .map(|source| (source.source_id.as_str(), source))
        .collect::<HashMap<_, _>>();
    semantic_evidence_needs(report)
        .map(|(_, evidence_links)| {
            let mut indices = Vec::new();
            for evidence in evidence_links {
                let Some(source) = sources.get(evidence.source_id.as_str()).copied() else {
                    continue;
                };
                let index = identities.get(&ClaimReferenceIdentity::from(source)).copied();
                if let Some(index) = index
                    && !indices.contains(&index)
                {
                    indices.push(index);
                }
            }
            indices
        })
        .collect()
}

pub(super) fn project_ui_evidence_bundle(
    evidence: ironrag_contracts::assistant::AssistantEvidenceBundle,
) -> ironrag_contracts::assistant::AssistantEvidenceBundle {
    let ironrag_contracts::assistant::AssistantEvidenceBundle {
        chunk_references,
        prepared_segment_references,
        document_window_references,
        technical_fact_references,
        entity_references,
        relation_references,
        reference_summary,
        verification_state,
        verification_warnings,
        semantic_verification,
        answer_disposition,
        clarification,
        runtime_summary,
        runtime_stage_summaries,
    } = evidence;
    let projection = project_ui_reference_arrays(
        UiReferenceArrays {
            chunk_references,
            prepared_segment_references,
            document_window_references,
            technical_fact_references,
            entity_references,
            relation_references,
        },
        reference_summary.map(|summary| summary.total_count),
        semantic_verification.as_ref(),
    );
    ironrag_contracts::assistant::AssistantEvidenceBundle {
        chunk_references: projection.chunk_references,
        prepared_segment_references: projection.prepared_segment_references,
        document_window_references: projection.document_window_references,
        technical_fact_references: projection.technical_fact_references,
        entity_references: projection.entity_references,
        relation_references: projection.relation_references,
        reference_summary: Some(projection.summary),
        verification_state,
        verification_warnings,
        semantic_verification,
        answer_disposition,
        clarification,
        runtime_summary,
        runtime_stage_summaries,
    }
}

pub(super) fn project_ui_execution_detail(
    detail: ironrag_contracts::assistant::AssistantExecutionDetail,
) -> ironrag_contracts::assistant::AssistantExecutionDetail {
    let ironrag_contracts::assistant::AssistantExecutionDetail {
        context_bundle_id,
        execution,
        runtime_summary,
        runtime_stage_summaries,
        request_turn,
        response_turn,
        chunk_references,
        prepared_segment_references,
        document_window_references,
        technical_fact_references,
        entity_references,
        relation_references,
        reference_summary,
        verification_state,
        verification_warnings,
        semantic_verification,
        answer_disposition,
        clarification,
    } = detail;
    let projection = project_ui_reference_arrays(
        UiReferenceArrays {
            chunk_references,
            prepared_segment_references,
            document_window_references,
            technical_fact_references,
            entity_references,
            relation_references,
        },
        reference_summary.map(|summary| summary.total_count),
        semantic_verification.as_ref(),
    );
    ironrag_contracts::assistant::AssistantExecutionDetail {
        context_bundle_id,
        execution,
        runtime_summary,
        runtime_stage_summaries,
        request_turn,
        response_turn,
        chunk_references: projection.chunk_references,
        prepared_segment_references: projection.prepared_segment_references,
        document_window_references: projection.document_window_references,
        technical_fact_references: projection.technical_fact_references,
        entity_references: projection.entity_references,
        relation_references: projection.relation_references,
        reference_summary: Some(projection.summary),
        verification_state,
        verification_warnings,
        semantic_verification,
        answer_disposition,
        clarification,
    }
}
