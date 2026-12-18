use std::collections::HashSet;

use super::*;
use serde_json::json;

use super::context::build_grouped_reference_candidates;
use super::preflight::{TechnicalLiteralSelection, select_technical_literal_chunks};
use super::retrieve::expanded_candidate_limit;
use super::technical_literals::{TechnicalLiteralIntent, technical_literal_candidate_limit};
use super::types::QueryExecutionEnrichment;
use crate::domains::query_ir::{
    ComparisonSpec, DocumentHint, EntityMention, EntityRole, LiteralKind, LiteralSpan, QueryAct,
    QueryIR, QueryLanguage, QueryScope, QueryTargetKind, TemporalConstraint,
};
use crate::infra::knowledge_rows::{
    KnowledgeChunkRow, KnowledgeEvidenceRow, KnowledgeLibraryGenerationRow,
    KnowledgeStructuredBlockRow, KnowledgeTechnicalFactRow,
};
use crate::services::query::execution::technical_literals::{
    detect_technical_literal_intent_from_query_ir, extract_config_section_literals,
    extract_explicit_path_literals, extract_http_methods, extract_parameter_literals,
    extract_url_literals,
};
use crate::services::query::{
    assistant_grounding::AssistantGroundingEvidence,
    planner::{QueryIntentProfile, RuntimeQueryPlan},
    support::RerankOutcome,
};
use crate::shared::extraction::text_render::repair_technical_layout_noise;

mod answer_pipeline_tests;
mod focused_document_tests;
mod grounded_answer_tests;
mod misc_tests;
mod post_retrieval_selection_tests;
mod preflight_tests;
mod setup_configuration_variant_tests;
mod technical_literal_tests;
mod verification_tests;

fn add_get_endpoint(
    evidence: &mut AuthoritativeAnswerEvidence,
    (document_id, revision_id, label): (Uuid, Uuid, &str),
    index: i32,
    score: f32,
    path: &str,
    text: &str,
) -> RuntimeMatchedChunk {
    let chunk_id = Uuid::now_v7();
    let mut block = sample_structured_block_row(Uuid::now_v7(), document_id, revision_id);
    if let Some(first) = evidence.structured_blocks.first() {
        block.workspace_id = first.workspace_id;
        block.library_id = first.library_id;
    }
    block.ordinal = index;
    block.block_kind = "endpoint_block".into();
    block.text = text.into();
    block.normalized_text = text.into();
    evidence.technical_facts.push(KnowledgeTechnicalFactRow {
        workspace_id: block.workspace_id,
        library_id: block.library_id,
        normalized_value_text: path.into(),
        normalized_value_exact: path.into(),
        normalized_value_json: json!(path),
        display_value: path.into(),
        qualifiers_json: json!([{ "key": "method", "value": "GET" }]),
        support_block_ids: vec![block.block_id],
        support_chunk_ids: vec![chunk_id],
        ..sample_technical_fact_row(Uuid::now_v7(), document_id, revision_id)
    });
    evidence.structured_blocks.push(block);
    RuntimeMatchedChunk {
        chunk_id,
        revision_id,
        chunk_index: index,
        chunk_kind: Some("endpoint_block".into()),
        document_id,
        document_label: label.into(),
        excerpt: focused_excerpt_for(text, &[], 25),
        score_kind: RuntimeChunkScoreKind::Relevance,
        score: Some(score),
        source_text: text.into(),
    }
}

/// Descriptive/lenient QueryIR for test callsites that don't care about
/// IR-driven filtering.
fn generic_query_ir() -> QueryIR {
    QueryIR {
        act: QueryAct::Describe,
        scope: QueryScope::MultiDocument,
        language: QueryLanguage::Auto,
        target_types: Vec::new(),
        target_entities: Vec::new(),
        literal_constraints: Vec::new(),
        temporal_constraints: Vec::new(),
        comparison: None,
        document_focus: None,
        conversation_refs: Vec::new(),
        needs_clarification: None,
        source_slice: None,
        evidence_need: Default::default(),
        retrieval_query: None,
        confidence: 0.0,
    }
}

fn query_ir_with_scope_and_target_types<const N: usize>(
    scope: QueryScope,
    target_types: [&str; N],
) -> QueryIR {
    QueryIR {
        scope,
        target_types: target_types
            .into_iter()
            .map(|value| {
                QueryTargetKind::from_wire(value).expect("test target kind must use the wire enum")
            })
            .collect(),
        ..generic_query_ir()
    }
}

fn query_ir_with_act_scope_and_target_types<const N: usize>(
    act: QueryAct,
    scope: QueryScope,
    target_types: [&str; N],
) -> QueryIR {
    QueryIR { act, ..query_ir_with_scope_and_target_types(scope, target_types) }
}

fn query_ir_with_act_scope_literals_and_target_types<const L: usize, const T: usize>(
    act: QueryAct,
    scope: QueryScope,
    phrases: [&str; L],
    target_types: [&str; T],
) -> QueryIR {
    QueryIR { act, ..query_ir_with_scope_literals_and_target_types(scope, phrases, target_types) }
}

fn query_ir_with_literals_and_target_types<const L: usize, const T: usize>(
    phrases: [&str; L],
    target_types: [&str; T],
) -> QueryIR {
    query_ir_with_scope_literals_and_target_types(QueryScope::SingleDocument, phrases, target_types)
}

fn query_ir_with_scope_literals_and_target_types<const L: usize, const T: usize>(
    scope: QueryScope,
    phrases: [&str; L],
    target_types: [&str; T],
) -> QueryIR {
    QueryIR {
        literal_constraints: phrases
            .into_iter()
            .map(|phrase| LiteralSpan { text: phrase.to_string(), kind: LiteralKind::Other })
            .collect(),
        target_types: target_types
            .into_iter()
            .map(|value| {
                QueryTargetKind::from_wire(value).expect("test target kind must use the wire enum")
            })
            .collect(),
        scope,
        ..generic_query_ir()
    }
}
