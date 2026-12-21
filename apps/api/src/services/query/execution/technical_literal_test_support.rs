use uuid::Uuid;

use crate::domains::query_ir::{QueryAct, QueryIR, QueryLanguage, QueryScope};

use super::types::{RuntimeChunkScoreKind, RuntimeMatchedChunk};

pub(super) fn chunk(
    document_id: Uuid,
    label: &str,
    index: i32,
    source_text: &str,
) -> RuntimeMatchedChunk {
    RuntimeMatchedChunk {
        chunk_id: Uuid::now_v7(),
        document_id,
        revision_id: Uuid::now_v7(),
        chunk_index: index,
        chunk_kind: Some("text".to_string()),
        document_label: label.to_string(),
        excerpt: source_text.to_string(),
        score_kind: RuntimeChunkScoreKind::Relevance,
        score: Some(1.0),
        source_text: source_text.to_string(),
    }
}

pub(super) fn test_query_ir() -> QueryIR {
    QueryIR {
        act: QueryAct::ConfigureHow,
        scope: QueryScope::SingleDocument,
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
        confidence: 1.0,
    }
}
