use super::*;

fn record_evidence(
    text: &str,
) -> (KnowledgeDocumentRow, KnowledgeStructuredBlockRow, KnowledgeChunkRow) {
    let doc = Uuid::now_v7();
    let rev = Uuid::now_v7();
    let document = document_row(doc, rev);
    let mut block = source_unit_block(doc, rev, 4, text);
    block.span_end = Some(text.chars().count() as i32);
    block.workspace_id = document.workspace_id;
    block.library_id = document.library_id;
    let mut row = chunk_row(doc, rev, 7, SOURCE_UNIT_CHUNK_KIND, text);
    row.workspace_id = document.workspace_id;
    row.library_id = document.library_id;
    row.support_block_ids.push(block.block_id);
    (document, block, row)
}

#[test]
fn sliced_record_keeps_the_same_verbatim_value_as_its_support_chunk() {
    let text =
        "[unit_ordinal=4] fields: jobs.worker.image=registry.example/team/worker:2.1; label=тест";
    let (document, block, row) = record_evidence(text);
    let documents = HashMap::from([(document.document_id, document)]);
    let mapped = map_source_unit_block(block.clone(), Some(&row), 3.0, &documents, &[]).unwrap();
    assert_eq!(mapped.chunk_id, row.chunk_id);
    assert_ne!(mapped.chunk_id, block.block_id);
    assert_eq!(mapped.chunk_index, block.ordinal);
    assert!(is_source_unit_runtime_chunk(&mapped));
    assert_eq!(mapped.source_text, text);
    assert_eq!(mapped.excerpt, text);
    assert!(map_source_unit_block(block, None, 3.0, &documents, &[]).is_none());
}

#[test]
fn ordered_read_rejects_split_unrelated_and_over_budget_records() {
    let text = "[unit_ordinal=4] fields: queue_mode=fast-parallel";
    let (document, mut block, mut row) = record_evidence(text);
    let documents = HashMap::from([(document.document_id, document)]);
    let read = |block, row: &KnowledgeChunkRow| {
        map_source_unit_block(block, Some(row), 3.0, &documents, &[])
    };
    for candidate in ["[unit_ordinal=4] fields: queue_mode=fast", "other record"] {
        row.content_text = candidate.into();
        assert!(read(block.clone(), &row).is_none());
    }
    row.content_text = text.into();
    block.span_end = Some(900);
    assert!(read(block.clone(), &row).is_none());
    block.span_end = None;
    assert!(read(block, &row).is_none());
    let long = format!("{text}{}", "ж".repeat(8_000));
    let (document, block, row) = record_evidence(&long);
    let documents = HashMap::from([(document.document_id, document)]);
    assert!(map_source_unit_block(block, Some(&row), 3.0, &documents, &[]).is_none());
    for body in ["x".repeat(240), "a b ".repeat(2_000)] {
        let truncated = format!("[unit_ordinal=4] fields: payload={body}...; stage=ok");
        let (document, block, row) = record_evidence(&truncated);
        let documents = HashMap::from([(document.document_id, document)]);
        assert!(map_source_unit_block(block, Some(&row), 3.0, &documents, &[]).is_none());
    }
}

#[test]
fn ordered_source_slice_candidate_stays_aligned_with_top_ranked_document() {
    let prose_document_id = Uuid::now_v7();
    let prose_revision_id = Uuid::now_v7();
    let first_record_document_id = Uuid::now_v7();
    let second_record_document_id = Uuid::now_v7();
    let ranked_chunks = vec![
        runtime_chunk(prose_document_id, prose_revision_id, 0),
        runtime_chunk(first_record_document_id, Uuid::now_v7(), 0),
        runtime_chunk(second_record_document_id, Uuid::now_v7(), 0),
    ];
    let candidates = collect_source_context_candidates(&ranked_chunks);

    let selected = top_ranked_source_context_candidate(&ranked_chunks, &candidates)
        .expect("top-ranked candidate");

    assert_eq!(selected.document_id, prose_document_id);
    assert_ne!(selected.document_id, first_record_document_id);
    assert_ne!(selected.document_id, second_record_document_id);
}
