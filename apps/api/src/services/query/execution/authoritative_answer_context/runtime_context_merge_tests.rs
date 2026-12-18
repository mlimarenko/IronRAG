use super::super::types::{
    sample_chunk_row, sample_structured_block_row, sample_technical_fact_row,
};
use super::source_coverage::{
    query_ir_requests_setup_source_coverage, source_coverage_document_limit,
};
use super::*;

#[test]
fn prepared_fact_focus_requires_one_document_and_an_unambiguous_hint() {
    let doc = Uuid::now_v7();
    let other = Uuid::now_v7();
    let labels = [(doc, "settings.toml"), (other, "services.toml")];
    let mut ir = QueryIR::test_with_act_scope(QueryAct::RetrieveValue, QueryScope::SingleDocument);
    ir.document_focus =
        Some(crate::domains::query_ir::DocumentHint { hint: "settings.toml".into() });
    assert_eq!(query_ir_focus_document_id(&ir, labels), Some(doc));
    assert_eq!(
        query_ir_focus_document_id(&ir, [(doc, "settings.toml"), (other, "settings.toml")]),
        None
    );
    ir.scope = QueryScope::MultiDocument;
    assert_eq!(query_ir_focus_document_id(&ir, labels), None);
}

#[test]
fn dated_answers_only_use_blocks_and_facts_supported_by_the_selected_events() {
    let doc = Uuid::now_v7();
    let revision = Uuid::now_v7();
    let mut event = sample_chunk_row(Uuid::now_v7(), doc, revision);
    let mut block = sample_structured_block_row(Uuid::now_v7(), doc, revision);
    block.workspace_id = event.workspace_id;
    block.library_id = event.library_id;
    event.support_block_ids = vec![block.block_id];
    let mut other = block.clone();
    other.block_id = Uuid::now_v7();
    let mut direct = sample_technical_fact_row(Uuid::now_v7(), doc, revision);
    direct.workspace_id = event.workspace_id;
    direct.library_id = event.library_id;
    direct.support_chunk_ids = vec![event.chunk_id];
    let mut indirect = direct.clone();
    indirect.fact_id = Uuid::now_v7();
    indirect.support_chunk_ids.clear();
    indirect.support_block_ids = vec![block.block_id];
    let mut unrelated = indirect.clone();
    unrelated.support_block_ids = vec![other.block_id];
    let mut outside = indirect.clone();
    outside.support_chunk_ids = vec![Uuid::now_v7()];
    let mut stale = direct.clone();
    stale.revision_id = Uuid::now_v7();
    let mut blocks = vec![block.clone(), other];
    let mut facts = vec![direct.clone(), indirect.clone(), unrelated, outside, stale];
    answer_context::retain_event_support(&[event], &mut blocks, &mut facts);
    assert_eq!(blocks.iter().map(|row| row.block_id).collect::<Vec<_>>(), [block.block_id]);
    assert_eq!(
        facts.iter().map(|row| row.fact_id).collect::<Vec<_>>(),
        [direct.fact_id, indirect.fact_id]
    );
}

#[test]
fn published_parameters_require_an_exact_key_in_their_own_readable_block() {
    let doc = Uuid::now_v7();
    let revision = Uuid::now_v7();
    let mut block = sample_structured_block_row(Uuid::now_v7(), doc, revision);
    block.block_kind = "list_item".into();
    block.normalized_text =
        "- Response format: XML\n- `pageSize`: 12\n- `pageToken`: x\n- --page-size: 20".into();
    let parameter = |key: &str| {
        let mut fact = sample_technical_fact_row(Uuid::now_v7(), doc, revision);
        fact.workspace_id = block.workspace_id;
        fact.library_id = block.library_id;
        fact.fact_kind = "parameter_name".into();
        fact.normalized_value_exact = key.into();
        fact.display_value = key.into();
        fact.support_block_ids = vec![block.block_id];
        fact
    };
    let mut facts = vec![parameter("Response"), parameter("pageSize"), parameter("pageToken")];
    facts.extend([parameter("--page-size"), parameter("page-size")]);
    let mut missing = parameter("pageSize");
    missing.support_block_ids.clear();
    let mut foreign = parameter("pageSize");
    foreign.document_id = Uuid::now_v7();
    let mut stale = parameter("pageSize");
    stale.revision_id = Uuid::now_v7();
    let mut unrelated = parameter("pageSize");
    unrelated.support_block_ids = vec![Uuid::now_v7()];
    let mut renamed = parameter("pageSize");
    renamed.display_value = "Response".into();
    facts.extend([
        missing,
        foreign,
        stale,
        unrelated,
        renamed,
        sample_technical_fact_row(Uuid::now_v7(), doc, revision),
    ]);
    answer_context::retain_supported_block_facts(&mut facts, &[block]);
    assert_eq!(
        facts.iter().map(|fact| fact.display_value.as_str()).collect::<Vec<_>>(),
        ["pageSize", "pageToken", "--page-size", "/health"]
    );
}

#[test]
fn published_slash_paths_require_an_address_not_just_a_comment_marker() {
    let doc = Uuid::now_v7();
    let revision = Uuid::now_v7();
    let mut block = sample_structured_block_row(Uuid::now_v7(), doc, revision);
    block.block_kind = "endpoint_block".into();
    block.normalized_text =
        "/// GET /ready\nGET //\n// Only the author can delete\n// Get the current state at /orders\nGET /orders/{id}".into();
    let mut facts = [
        ("endpoint_path", "///"),
        ("endpoint_path", "/ready"),
        ("endpoint_path", "/orders"),
        ("endpoint_path", "/orders/{id"),
        ("endpoint_path", "/orders/{id}"),
        ("endpoint_path", "//"),
        ("http_method", "GET"),
        ("http_method", "DELETE"),
    ]
    .map(|(kind, value)| {
        let mut fact = sample_technical_fact_row(Uuid::now_v7(), doc, revision);
        fact.workspace_id = block.workspace_id;
        fact.library_id = block.library_id;
        fact.fact_kind = kind.into();
        fact.normalized_value_exact = value.into();
        fact.display_value = value.into();
        fact.support_block_ids = vec![block.block_id];
        if kind == "endpoint_path" {
            fact.qualifiers_json = serde_json::json!([{"key":"method", "value":"GET"}]);
        }
        fact
    })
    .to_vec();
    answer_context::retain_supported_block_facts(&mut facts, &[block]);
    assert_eq!(
        facts.iter().map(|f| f.display_value.as_str()).collect::<Vec<_>>(),
        ["/ready", "/orders", "/orders/{id}", "//", "GET"]
    );
    assert_eq!(facts[0].qualifiers_json[0]["value"], "GET");
    assert_eq!(facts[1].qualifiers_json, serde_json::json!([]));
    assert_eq!(facts[2].qualifiers_json[0]["value"], "GET");
}

#[test]
fn published_protocols_require_values_not_resource_labels() {
    let doc = Uuid::now_v7();
    let revision = Uuid::now_v7();
    let mut block = sample_structured_block_row(Uuid::now_v7(), doc, revision);
    block.block_kind = "paragraph".into();
    block.text = "resource \"listener\" \"tcp\" {\nprotocol = \"UDP\"\n}".into();
    block.normalized_text = block.text.clone();
    let mut facts = ["tcp", "udp"]
        .map(|value| {
            let mut fact = sample_technical_fact_row(Uuid::now_v7(), doc, revision);
            fact.workspace_id = block.workspace_id;
            fact.library_id = block.library_id;
            fact.fact_kind = "protocol".into();
            fact.normalized_value_exact = value.into();
            fact.display_value = value.into();
            fact.support_block_ids = vec![block.block_id];
            fact
        })
        .to_vec();
    answer_context::retain_supported_block_facts(&mut facts, &[block]);
    assert_eq!(facts.len(), 1);
    assert_eq!(facts[0].display_value, "udp");
}

#[test]
fn authoritative_evidence_scope_requires_exact_current_readable_prepared_revision() {
    let sql = CURRENT_READABLE_PREPARED_SCOPES_SQL;

    for predicate in [
        "d.document_id = sr.document_id",
        "d.workspace_id = sr.workspace_id",
        "d.library_id = sr.library_id",
        "d.readable_revision_id = sr.revision_id",
        "d.document_state = 'active'",
        "d.deleted_at is null",
        "sr.revision_id = any($1::uuid[])",
        "sr.preparation_state = 'prepared'",
    ] {
        assert!(sql.contains(predicate), "missing evidence scope predicate: {predicate}");
    }
    assert!(!sql.contains("preparation_state = 'preparing'"));
}

#[test]
fn broad_procedure_requests_five_source_documents() {
    let query_ir = QueryIR {
        act: QueryAct::ConfigureHow,
        scope: QueryScope::SingleDocument,
        language: crate::domains::query_ir::QueryLanguage::Auto,
        target_types: vec![
            QueryTargetKind::ConfigurationFile,
            QueryTargetKind::ConfigKey,
            QueryTargetKind::Procedure,
        ],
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
        confidence: 0.95,
    };

    assert!(query_ir_requests_setup_source_coverage(&query_ir));
    assert_eq!(source_coverage_document_limit(&query_ir), 5);
}

#[test]
fn merge_runtime_context_chunks_keeps_focused_document_refs() {
    let document_id = Uuid::now_v7();
    let revision_id = Uuid::now_v7();
    let chunk_id = Uuid::now_v7();
    let runtime_chunk = RuntimeMatchedChunk {
        chunk_id,
        document_id,
        revision_id,
        chunk_index: 0,
        chunk_kind: Some("code_block".to_string()),
        document_label: "focused.yaml".to_string(),
        excerpt: "focused evidence".to_string(),
        score_kind: RuntimeChunkScoreKind::FocusedDocument,
        score: Some(10.0),
        source_text: "focused evidence".to_string(),
    };

    let mut chunks = Vec::new();
    merge_runtime_context_chunks(&mut chunks, &[runtime_chunk]);

    assert_eq!(chunks.len(), 1);
    assert_eq!(chunks[0].chunk_id, chunk_id);
    assert_eq!(chunks[0].score_kind, RuntimeChunkScoreKind::FocusedDocument);
}
