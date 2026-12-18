use super::*;
use crate::services::query::assistant_prompt::render_single_shot;
use crate::services::query::execution::{
    AuthoritativeAnswerEvidence, RetrievalBundle, render_primary_chunk_section,
    retrieve::truncate_bundle_with_semantic_chunk_ranks,
    semantic_verification::{EvidenceBudget, measure_selected_evidence, retain_bounded_chunks},
};

#[test]
fn comparison_keeps_both_identifiers_in_the_named_source_under_pressure() {
    use crate::domains::query_ir::{ComparisonSpec, DocumentHint};

    let mut ir = source_context_ir(QueryAct::Compare, QueryScope::SingleDocument);
    ir.target_types = vec![QueryTargetKind::Procedure, QueryTargetKind::Attribute];
    ir.comparison = Some(ComparisonSpec {
        a: Some("begin_batch".into()),
        b: Some("finish_batch".into()),
        dimension: "return types".into(),
    });
    let name = "batch.rs";
    ir.document_focus = Some(DocumentHint { hint: name.into() });
    ir.literal_constraints.push(LiteralSpan { text: name.into(), kind: LiteralKind::Path });
    let (doc, rev) = (Uuid::now_v7(), Uuid::now_v7());
    let mut record = document_row(doc, rev);
    record.file_name = Some(name.into());
    let title = "Batch operations";
    record.title = Some(title.into());
    let other = Uuid::now_v7();
    let mut decoy = document_row(other, rev);
    decoy.file_name = Some("other.rs".into());
    decoy.title = Some(name.into());
    let documents = HashMap::from([(doc, record), (other, decoy)]);
    let mut chunks = (0..15)
        .map(|index| RuntimeMatchedChunk {
            document_label: title.into(),
            source_text: format!(
                "fn begin_batch_old() {{}}\nfn finish_batch() {{}}\n{}",
                "x".repeat(1800)
            ),
            ..runtime_chunk(doc, rev, index)
        })
        .collect::<Vec<_>>();
    let pair = RuntimeMatchedChunk {
        document_label: title.into(),
        chunk_kind: Some("endpoint_block".into()),
        source_text: "fn begin_batch() -> bool;\nfn finish_batch() -> usize;".into(),
        score: Some(0.0),
        ..runtime_chunk(doc, rev, 30)
    };
    for rejected in [
        RuntimeMatchedChunk { revision_id: Uuid::now_v7(), ..pair.clone() },
        RuntimeMatchedChunk { document_id: other, document_label: name.into(), ..pair.clone() },
        RuntimeMatchedChunk { chunk_kind: Some("source_profile".into()), ..pair.clone() },
        RuntimeMatchedChunk {
            source_text: "Compare begin_batch and finish_batch?".into(),
            ..pair.clone()
        },
    ] {
        assert!(evidence_anchor_ranks(&ir, &[rejected], &documents, &[]).is_empty());
    }
    chunks.push(pair.clone());
    assert_eq!(evidence_anchor_ranks(&ir, &chunks, &documents, &[]), [15]);
    let mut broad = ir.clone();
    broad.scope = QueryScope::MultiDocument;
    assert!(evidence_anchor_ranks(&broad, &chunks, &documents, &[]).is_empty());
    let mut bundle = RetrievalBundle { chunks, entities: vec![], relationships: vec![] };
    truncate_bundle_with_semantic_chunk_ranks(
        &mut bundle,
        14,
        Some(&ir),
        &Default::default(),
        &Default::default(),
        &documents,
        &[],
    );
    assert_eq!(bundle.chunks.len(), 14);
    let retention =
        retain_bounded_chunks(&mut bundle.chunks, &mut EvidenceBudget::new(), &ir, &documents, &[]);
    assert!(retention.is_truncated());
    assert!(bundle.chunks.iter().any(|chunk| chunk.chunk_id == pair.chunk_id));
    let prompt = render_primary_chunk_section(
        "In batch.rs compare the return types of begin_batch and finish_batch.",
        &ir,
        &bundle.chunks,
        false,
    );
    assert!(prompt.contains("begin_batch() -> bool") && prompt.contains("finish_batch() -> usize"));
}

#[test]
fn concept_lists_reserve_subject_sections_under_code_pressure() {
    use crate::domains::query_ir::{EntityMention, EntityRole};

    let question = "Какие ограничения есть у Atlas?";
    let mut ir = source_context_ir(QueryAct::Enumerate, QueryScope::SingleDocument);
    ir.target_types = vec![QueryTargetKind::Concept];
    ir.target_entities = vec![EntityMention { role: EntityRole::Subject, label: "Atlas".into() }];
    let script = document_row(Uuid::now_v7(), Uuid::now_v7());
    let guide = document_row(Uuid::now_v7(), Uuid::now_v7());
    let mut chunks = (0..11)
        .map(|index| {
            let mut chunk = companion_chunk(
                script.document_id,
                script.readable_revision_id.unwrap(),
                index,
                "code_block",
                40.0,
            );
            chunk.source_text =
                format!("# Atlas options\n- archive\n- output\n{}", "x".repeat(2150));
            chunk
        })
        .collect::<Vec<_>>();
    for (index, text) in [
        "# AtlasPlus\n- Old\n- Unrelated",
        "# Atlas\n- Only one example",
        "# Atlas features\n- Search\n- Export",
        "## Atlas boundaries\n- No remote storage\n- No automatic retries",
    ]
    .into_iter()
    .enumerate()
    {
        let mut chunk = companion_chunk(
            guide.document_id,
            guide.readable_revision_id.unwrap(),
            index as i32,
            "heading",
            0.1,
        );
        chunk.source_text = text.into();
        chunks.push(chunk);
    }
    let mut stale = chunks.last().unwrap().clone();
    stale.revision_id = Uuid::now_v7();
    stale.chunk_id = Uuid::now_v7();
    chunks.insert(0, stale);
    let documents = HashMap::from([(script.document_id, script), (guide.document_id, guide)]);
    assert_eq!(evidence_anchor_ranks(&ir, &chunks, &documents, &[]), [1, 14, 15]);
    let mut technical = ir.clone();
    technical.target_types.push(QueryTargetKind::Parameter);
    assert!(evidence_anchor_ranks(&technical, &chunks, &documents, &[]).is_empty());
    chunks.remove(0);
    let mut budget = EvidenceBudget::new();
    let retention = retain_bounded_chunks(&mut chunks, &mut budget, &ir, &documents, &[]);
    assert!(retention.is_truncated());
    let prompt = render_primary_chunk_section(question, &ir, &chunks, false);
    assert!(prompt.contains("No remote storage"));
    assert!(prompt.contains("No automatic retries"));
}

#[test]
fn subject_lists_cannot_replace_the_best_answer_to_a_concept_question() {
    use crate::domains::query_ir::{EntityMention, EntityRole};

    let mut ir = source_context_ir(QueryAct::Enumerate, QueryScope::SingleDocument);
    ir.target_types = vec![QueryTargetKind::Concept];
    ir.target_entities = vec![EntityMention { role: EntityRole::Subject, label: "Atlas".into() }];
    ir.retrieval_query = Some("What limitations apply to Atlas?".into());
    let doc = document_row(Uuid::now_v7(), Uuid::now_v7());
    let chunks = [
        ("paragraph", "Atlas limitations: no remote storage.", 8.0),
        ("paragraph", "Atlas cannot retry automatically.", 9.0),
        ("heading", "# Atlas features\n- Search\n- Export", 0.2),
        ("heading", "# Atlas examples\n- East\n- West", 0.1),
    ]
    .map(|(kind, text, score)| {
        let mut chunk =
            companion_chunk(doc.document_id, doc.readable_revision_id.unwrap(), 1, kind, score);
        chunk.source_text = text.into();
        chunk
    });
    let documents = HashMap::from([(doc.document_id, doc)]);
    for best in &chunks[..2] {
        let mut bundle =
            RetrievalBundle { chunks: chunks.to_vec(), entities: vec![], relationships: vec![] };
        truncate_bundle_with_semantic_chunk_ranks(
            &mut bundle,
            2,
            Some(&ir),
            &Default::default(),
            &HashMap::from([(best.chunk_id, 0)]),
            &documents,
            &[],
        );
        assert_eq!(bundle.chunks.len(), 2);
        assert_eq!(bundle.chunks[0].chunk_id, best.chunk_id);
    }
}

#[test]
fn value_lookup_preserves_the_graph_passage_linking_both_entities() {
    use crate::domains::query_ir::{EntityMention, EntityRole};
    use crate::services::query::execution::RuntimeChunkScoreKind;
    let doc = document_row(Uuid::now_v7(), Uuid::now_v7());
    let rev = doc.readable_revision_id.unwrap();
    let mut ir = source_context_ir(QueryAct::RetrieveValue, QueryScope::SingleDocument);
    ir.target_entities = vec![
        EntityMention { label: "North station".into(), role: EntityRole::Subject },
        EntityMention { label: "Green line".into(), role: EntityRole::Object },
    ];
    let mut chunks = (0..12)
        .map(|i| {
            let mut chunk = runtime_chunk(doc.document_id, rev, i);
            chunk.source_text = format!("North station | {}", "x".repeat(2184));
            chunk.excerpt = chunk.source_text.clone();
            chunk.score_kind = if i == 0 {
                RuntimeChunkScoreKind::GraphEvidence
            } else {
                RuntimeChunkScoreKind::SourceContext
            };
            chunk.score = Some(25.0);
            chunk
        })
        .collect::<Vec<_>>();
    let mut link = runtime_chunk(doc.document_id, rev, 13);
    link.source_text = "The Green line does not stop at North station.".into();
    link.excerpt = link.source_text.clone();
    link.score_kind = RuntimeChunkScoreKind::GraphEvidence;
    chunks.push(link.clone());
    let documents = HashMap::from([(doc.document_id, doc)]);
    let retention =
        retain_bounded_chunks(&mut chunks, &mut EvidenceBudget::new(), &ir, &documents, &[]);
    assert!(retention.is_truncated());
    assert!(chunks.iter().any(|chunk| chunk.chunk_id == link.chunk_id));
    let mut bundle = RetrievalBundle { chunks, entities: vec![], relationships: vec![] };
    truncate_bundle_with_semantic_chunk_ranks(
        &mut bundle,
        3,
        Some(&ir),
        &Default::default(),
        &Default::default(),
        &documents,
        &[],
    );
    assert_eq!(bundle.chunks.len(), 3);
    let selected =
        measure_selected_evidence(&bundle.chunks, &empty_evidence(), &Default::default()).unwrap();
    assert!(selected.chunk_ids.contains(&link.chunk_id));
    let prompt = render_primary_chunk_section(
        "Does the Green line stop at North station?",
        &ir,
        &bundle.chunks,
        false,
    );
    assert!(prompt.contains(&link.source_text));
}

#[test]
fn value_lookup_reserves_only_the_current_chunk_behind_a_graph_claim() {
    use crate::services::query::execution::SelectedGraphContextLine;
    let doc = document_row(Uuid::now_v7(), Uuid::now_v7());
    let rev = doc.readable_revision_id.unwrap();
    let ir = source_context_ir(QueryAct::RetrieveValue, QueryScope::SingleDocument);
    let mut chunks = (0..15)
        .map(|i| {
            let mut chunk = runtime_chunk(doc.document_id, rev, i);
            chunk.source_text = format!("{i} {}", "x".repeat(2100));
            chunk.excerpt = chunk.source_text.clone();
            chunk.score = Some(25.0);
            chunk
        })
        .collect::<Vec<_>>();
    let mut source = runtime_chunk(doc.document_id, rev, 16);
    source.source_text = "The maximum is 82.".into();
    source.excerpt = source.source_text.clone();
    source.score = Some(0.01);
    let line = |document_id, revision_id, id| {
        SelectedGraphContextLine::passage(
            "[graph-evidence source=\"event-stream.jsonl\"]\nsummary".into(),
            "summary".into(),
            document_id,
            revision_id,
            id,
        )
    };
    let mut lines = vec![
        line(doc.document_id, Uuid::now_v7(), Some(source.chunk_id)),
        line(Uuid::now_v7(), rev, Some(source.chunk_id)),
        line(doc.document_id, rev, None),
        line(doc.document_id, rev, Some(Uuid::now_v7())),
    ];
    chunks.push(source.clone());
    let documents = HashMap::from([(doc.document_id, doc)]);
    use crate::services::query::execution::authoritative_answer_context::graph_anchor_candidates;
    let anchors = graph_anchor_candidates("What is the maximum?", &ir, &chunks, &lines);
    assert!(evidence_anchor_ranks(&ir, &chunks, &documents, &anchors).is_empty());
    lines.push(line(source.document_id, rev, Some(source.chunk_id)));
    let lines = graph_anchor_candidates("What is the maximum?", &ir, &chunks, &lines);
    assert_eq!(evidence_anchor_ranks(&ir, &chunks, &documents, &lines), vec![15]);
    let retention =
        retain_bounded_chunks(&mut chunks, &mut EvidenceBudget::new(), &ir, &documents, &lines);
    assert!(retention.is_truncated());
    let mut bundle = RetrievalBundle { chunks, entities: vec![], relationships: vec![] };
    truncate_bundle_with_semantic_chunk_ranks(
        &mut bundle,
        3,
        Some(&ir),
        &Default::default(),
        &Default::default(),
        &documents,
        &lines,
    );
    assert_eq!(bundle.chunks.len(), 3);
    assert!(
        bundle
            .chunks
            .iter()
            .any(|c| c.chunk_id == source.chunk_id && c.source_text == source.source_text)
    );
}

#[test]
fn graph_anchor_skips_foreign_and_non_rendered_claims_in_a_focused_lookup() {
    use crate::domains::query_ir::DocumentHint;
    use crate::services::query::execution::{
        SelectedGraphContextLine, authoritative_answer_context::graph_anchor_candidates,
    };
    let mut ir = source_context_ir(QueryAct::RetrieveValue, QueryScope::SingleDocument);
    ir.document_focus = Some(DocumentHint { hint: "Summit".into() });
    let a = document_row(Uuid::now_v7(), Uuid::now_v7());
    let b = document_row(Uuid::now_v7(), Uuid::now_v7());
    let mut foreign = runtime_chunk(b.document_id, b.readable_revision_id.unwrap(), 0);
    foreign.document_label = "Valley.md".into();
    let mut hidden = runtime_chunk(a.document_id, a.readable_revision_id.unwrap(), 1);
    hidden.document_label = "Summit.md".into();
    let mut visible = hidden.clone();
    visible.chunk_id = Uuid::now_v7();
    let claim = |text: &str, chunk: &RuntimeMatchedChunk| {
        SelectedGraphContextLine::passage(
            text.into(),
            text.into(),
            chunk.document_id,
            chunk.revision_id,
            Some(chunk.chunk_id),
        )
    };
    let lines = [
        claim("Valley", &foreign),
        claim("Summit mentioned in Valley", &foreign),
        claim("Other context", &hidden),
        claim("Summit limit", &visible),
    ];
    let chunks = [foreign, hidden, visible];
    let docs = HashMap::from([(a.document_id, a), (b.document_id, b)]);
    let anchors = graph_anchor_candidates("What is the Summit limit?", &ir, &chunks, &lines);
    assert_eq!(anchors, vec![&lines[3]]);
    assert_eq!(evidence_anchor_ranks(&ir, &chunks, &docs, &anchors), vec![2]);
    let prompt = crate::services::query::execution::authoritative_answer_context::build_authoritative_answer_context(
        "What is the Summit limit?", &ir, None, &empty_evidence(), &chunks, &lines,
    );
    assert!(prompt.contains("Summit limit"));
    assert!(!prompt.contains("Summit mentioned in Valley"));
    assert!(!prompt.contains("Other context"));
}

fn empty_evidence() -> AuthoritativeAnswerEvidence {
    AuthoritativeAnswerEvidence {
        bundle: None,
        chunk_rows: vec![],
        structured_blocks: vec![],
        technical_facts: vec![],
    }
}

#[test]
fn section_modifier_cannot_pin_a_partial_filename_during_value_lookup() {
    use crate::domains::query_ir::{DocumentHint, EntityMention, EntityRole};
    use crate::services::query::execution::{
        authoritative_answer_context::build_authoritative_answer_context,
        consolidation::{decide_focus, prune_non_topical_document_tail},
        document_target::resolve_scoped_target_document_ids,
    };

    let question = "Which methods appear in the guide under Node.js Transit Models?";
    let mut ir = source_context_ir(QueryAct::RetrieveValue, QueryScope::SingleDocument);
    ir.target_types =
        vec![QueryTargetKind::Item, QueryTargetKind::Concept, QueryTargetKind::Document];
    ir.document_focus = Some(DocumentHint { hint: "node.js transit models".into() });
    ir.target_entities = vec![
        EntityMention { label: "guide".into(), role: EntityRole::Subject },
        EntityMention { label: "Node.js Transit Models".into(), role: EntityRole::Modifier },
        EntityMention { label: "methods".into(), role: EntityRole::Object },
    ];
    let mut documents = HashMap::new();
    let mut make_chunk = |name: &str, text: &str, score| {
        let id = Uuid::now_v7();
        let rev = Uuid::now_v7();
        let mut doc = document_row(id, rev);
        doc.file_name = Some(name.into());
        doc.title = None;
        doc.external_key = name.into();
        documents.insert(id, doc);
        let mut chunk = companion_chunk(id, rev, 0, "metadata_block", score);
        chunk.document_label = name.into();
        chunk.source_text = text.into();
        chunk
    };
    let chunks = vec![
        make_chunk("nested_models.md", "Nested models for structured data.", 10.0),
        make_chunk("transit_models.md", "Transit models for exports.", 8.0),
        make_chunk("handbook.md", "Node.js Transit Models: rail and bus.", 0.1),
        make_chunk("methods.md", "Request methods for the transport API.", 9.0),
        make_chunk("node.js.md", "Runtime prerequisites.", 8.0),
        make_chunk("routes.yaml", "Route definitions.", 7.0),
    ];
    let other_id = chunks[0].document_id;
    let targets = |q| resolve_scoped_target_document_ids(q, Some(&ir), &documents);
    assert_eq!(targets("In nested_models.md, which methods are used?"), [other_id].into());
    assert_eq!(targets("Which methods are in Nested Models?"), [other_id].into());
    assert_eq!(targets("Which methods are in «Transit Models»?"), [chunks[1].document_id].into());
    assert_eq!(targets("What does «Methods» say?"), [chunks[3].document_id].into());
    assert_eq!(targets("What does methods.md say?"), [chunks[3].document_id].into());
    assert_eq!(targets("What does node.js.md say?"), [chunks[4].document_id].into());
    assert_eq!(targets("What does routes.yaml say?"), [chunks[5].document_id].into());
    assert!(targets(question).is_empty());
    let mut bundle = RetrievalBundle { chunks, entities: vec![], relationships: vec![] };
    assert!(decide_focus(&bundle, &ir, question, 8).is_none());
    prune_non_topical_document_tail(&mut bundle, question, Some(&ir), &documents, false);
    assert_eq!(evidence_anchor_ranks(&ir, &bundle.chunks, &documents, &[]), [2]);
    let prompt = build_authoritative_answer_context(
        question,
        &ir,
        None,
        &empty_evidence(),
        &bundle.chunks,
        &[],
    );
    assert!(prompt.contains("rail and bus"));
}

#[test]
fn value_lookup_keeps_the_subject_and_requested_details_in_one_primary_passage() {
    use crate::domains::query_ir::{DocumentHint, EntityMention, EntityRole};

    let doc = document_row(Uuid::now_v7(), Uuid::now_v7());
    let rev = doc.readable_revision_id.unwrap();
    let mut ir = source_context_ir(QueryAct::RetrieveValue, QueryScope::SingleDocument);
    ir.target_types = vec![QueryTargetKind::Version, QueryTargetKind::State];
    ir.target_entities = vec![
        EntityMention { label: "Atlas Streams API".into(), role: EntityRole::Subject },
        EntityMention { label: "local state".into(), role: EntityRole::Object },
    ];
    let question = "Which version introduced the Atlas Streams API and how is local state stored?";
    ir.retrieval_query = Some(question.into());
    let mut chunks = (0..12)
        .map(|index| {
            let mut chunk = companion_chunk(doc.document_id, rev, index, "heading", 20.0);
            chunk.document_label = "Atlas Streams API".into();
            chunk.excerpt = question.into();
            chunk.source_text =
                format!("Streams API local state version {index}. {}", "x".repeat(2100));
            chunk
        })
        .collect::<Vec<_>>();
    chunks[0].source_text = "Atlas Streams API: version history.".into();
    chunks[1].source_text = "Atlas Streams APIs: local state and version.".into();
    let mut primary = companion_chunk(doc.document_id, rev, 12, "heading", 0.1);
    primary.source_text =
        "Atlas interfaces\n**Streams API**: introduced in version 4. Local state uses files."
            .into();
    let documents = HashMap::from([(doc.document_id, doc)]);
    assert!(evidence_anchor_ranks(&ir, &chunks, &documents, &[]).is_empty());
    chunks.push(primary.clone());
    assert_eq!(evidence_anchor_ranks(&ir, &chunks, &documents, &[]), [12]);
    let mut stale = primary.clone();
    stale.revision_id = Uuid::now_v7();
    assert!(evidence_anchor_ranks(&ir, &[stale], &documents, &[]).is_empty());
    let mut graph = primary.clone();
    graph.chunk_id = Uuid::now_v7();
    graph.score_kind = crate::services::query::execution::RuntimeChunkScoreKind::GraphEvidence;
    graph.source_text = "Atlas Streams API uses local state.".into();
    assert_eq!(evidence_anchor_ranks(&ir, &[primary.clone(), graph], &documents, &[]), [1]);
    let mut focused = ir.clone();
    focused.document_focus = Some(DocumentHint { hint: "Other document".into() });
    assert!(evidence_anchor_ranks(&focused, &chunks, &documents, &[]).is_empty());
    let mut constrained = ir.clone();
    constrained.literal_constraints =
        vec![LiteralSpan { kind: LiteralKind::Identifier, text: "OtherAPI".into() }];
    assert!(evidence_anchor_ranks(&constrained, &chunks, &documents, &[]).is_empty());
    let mut ambiguous = ir.clone();
    ambiguous.target_entities[1].role = EntityRole::Subject;
    assert!(evidence_anchor_ranks(&ambiguous, &chunks, &documents, &[]).is_empty());
    retain_bounded_chunks(&mut chunks, &mut EvidenceBudget::new(), &ir, &documents, &[]);
    let mut bundle = RetrievalBundle { chunks, entities: vec![], relationships: vec![] };
    truncate_bundle_with_semantic_chunk_ranks(
        &mut bundle,
        3,
        Some(&ir),
        &Default::default(),
        &Default::default(),
        &documents,
        &[],
    );
    assert_eq!(bundle.chunks.len(), 3);
    assert!(bundle.chunks.iter().any(|chunk| chunk.chunk_id == primary.chunk_id));
    let prompt = render_primary_chunk_section(question, &ir, &bundle.chunks, false);
    assert!(prompt.contains("Local state uses files."));
}

#[test]
fn compound_value_lookup_preserves_complementary_passages_under_both_limits() {
    use crate::domains::query_ir::{EntityMention, EntityRole};
    use crate::services::query::execution::RuntimeChunkScoreKind;

    let question = "Which error code does Atlas Stream return for a timeout, and what runtime version is required?";
    let mut ir = source_context_ir(QueryAct::RetrieveValue, QueryScope::SingleDocument);
    ir.target_entities =
        vec![EntityMention { label: "Atlas Stream".into(), role: EntityRole::Subject }];
    ir.target_types = vec![QueryTargetKind::ErrorCode, QueryTargetKind::Version];
    ir.retrieval_query = Some(question.into());
    let mut documents = HashMap::new();
    let mut passage = |text: &str, score| {
        let doc = Uuid::now_v7();
        let rev = Uuid::now_v7();
        documents.insert(doc, document_row(doc, rev));
        let mut chunk = companion_chunk(doc, rev, 1, "paragraph", score);
        chunk.source_text = text.to_owned();
        chunk.excerpt = text.to_owned();
        chunk
    };
    let mut chunks = (0..12).map(|_| passage(&"x".repeat(2150), 10.0)).collect::<Vec<_>>();
    chunks[0].score_kind = RuntimeChunkScoreKind::GraphEvidence;
    chunks[1].score_kind = RuntimeChunkScoreKind::ContentAnchor;
    let code = passage("Atlas Stream: timeout error code 83.", 0.3);
    let duplicate = passage("Timeout error code for Atlas Stream: 83.", 0.2);
    let version = passage("Atlas Stream uses runtime version 5.", 0.1);
    chunks.extend([code.clone(), duplicate, version.clone()]);
    assert_eq!(evidence_anchor_ranks(&ir, &chunks, &documents, &[]), [12, 14]);
    let mut single = ir.clone();
    single.target_types.pop();
    assert_eq!(evidence_anchor_ranks(&single, &chunks, &documents, &[]), [12]);
    let mut redundant = chunks.clone();
    redundant.pop();
    assert_eq!(evidence_anchor_ranks(&ir, &redundant, &documents, &[]), [12]);

    let retention =
        retain_bounded_chunks(&mut chunks, &mut EvidenceBudget::new(), &ir, &documents, &[]);
    assert!(retention.is_truncated());
    let mut scoped =
        RetrievalBundle { chunks: chunks.clone(), entities: vec![], relationships: vec![] };
    for chunk in &mut scoped.chunks {
        chunk.score_kind = RuntimeChunkScoreKind::SourceContext;
    }
    let mut technical = ir.clone();
    technical.target_types[1] = QueryTargetKind::Parameter;
    scoped.chunks[0].source_text = "Atlas timeout: RETRY_LIMIT=5 /etc/atlas/runtime.conf".into();
    for (query, ordinary) in [(&ir, 0), (&technical, 0), (&technical, 6)] {
        let mut input = scoped.clone();
        for chunk in input.chunks.iter_mut().skip(1).take(ordinary) {
            chunk.score_kind = RuntimeChunkScoreKind::Relevance;
        }
        truncate_bundle_with_semantic_chunk_ranks(
            &mut input,
            8,
            Some(query),
            &Default::default(),
            &Default::default(),
            &documents,
            &[],
        );
        assert_eq!(input.chunks.len(), ordinary + 2);
        assert_eq!(
            input
                .chunks
                .iter()
                .filter(|c| c.score_kind == RuntimeChunkScoreKind::SourceContext)
                .count(),
            2
        );
        assert!(input.chunks.iter().any(|c| c.chunk_id == code.chunk_id));
        assert!(input.chunks.iter().any(|c| c.chunk_id == version.chunk_id));
    }
    let protected = [chunks[0].chunk_id, chunks[1].chunk_id, code.chunk_id, version.chunk_id];
    let mut bundle = RetrievalBundle { chunks, entities: vec![], relationships: vec![] };
    truncate_bundle_with_semantic_chunk_ranks(
        &mut bundle,
        4,
        Some(&ir),
        &Default::default(),
        &Default::default(),
        &documents,
        &[],
    );
    assert_eq!(bundle.chunks.len(), 4);
    for id in protected {
        assert!(bundle.chunks.iter().any(|chunk| chunk.chunk_id == id));
    }
    let prompt = render_primary_chunk_section(question, &ir, &bundle.chunks, false);
    assert!(prompt.contains("error code 83"));
    assert!(prompt.contains("runtime version 5"));
}

#[test]
fn value_lookup_keeps_joint_literal_evidence_ahead_of_dense_partial_matches() {
    let doc = document_row(Uuid::now_v7(), Uuid::now_v7());
    let revision = doc.readable_revision_id.unwrap();
    let mut ir = source_context_ir(QueryAct::RetrieveValue, QueryScope::SingleDocument);
    ir.literal_constraints = vec![
        LiteralSpan { kind: LiteralKind::Identifier, text: "QuotaExceeded".into() },
        LiteralSpan { kind: LiteralKind::Path, text: "/api/export".into() },
    ];
    ir.retrieval_query = Some("QuotaExceeded /api/export code".into());
    let mut chunks = (0..15)
        .map(|index| {
            let mut chunk = companion_chunk(doc.document_id, revision, index, "code_block", 25.0);
            chunk.source_text = format!(
                "QuotaExceededV2 /api/export/csv CODE=23 LOG_PATH=/var/log/trace\n{}",
                "x".repeat(2200)
            );
            chunk.excerpt = "QuotaExceeded /api/export".into();
            chunk
        })
        .collect::<Vec<_>>();
    let mut exact = runtime_chunk(doc.document_id, revision, 16);
    exact.chunk_kind = Some("endpoint_block".into());
    exact.source_text = "POST `/api/export` raises QuotaExceeded (429)".into();
    exact.excerpt = exact.source_text.clone();
    let mut attached = document_row(Uuid::now_v7(), revision);
    attached.document_role = crate::domains::content::DOCUMENT_ROLE_ATTACHED_CONTEXT.into();
    let attached_id = attached.document_id;
    let documents = HashMap::from([(doc.document_id, doc), (attached_id, attached)]);
    for rejected in [
        RuntimeMatchedChunk { revision_id: Uuid::now_v7(), ..exact.clone() },
        RuntimeMatchedChunk { document_id: Uuid::now_v7(), ..exact.clone() },
        RuntimeMatchedChunk { document_id: attached_id, ..exact.clone() },
        RuntimeMatchedChunk { chunk_kind: Some("source_profile".into()), ..exact.clone() },
        RuntimeMatchedChunk {
            source_text: "QuotaExceeded /api/export/csv".into(),
            ..exact.clone()
        },
        RuntimeMatchedChunk { source_text: "QuotaExceeded_v2 /api/export".into(), ..exact.clone() },
        RuntimeMatchedChunk {
            document_label: exact.source_text.clone(),
            source_text: "QuotaExceeded".into(),
            ..exact.clone()
        },
    ] {
        assert!(evidence_anchor_ranks(&ir, &[rejected], &documents, &[]).is_empty());
    }
    assert!(evidence_anchor_ranks(&ir, &chunks, &documents, &[]).is_empty());
    chunks.push(exact.clone());
    let retention =
        retain_bounded_chunks(&mut chunks, &mut EvidenceBudget::new(), &ir, &documents, &[]);
    assert!(retention.is_truncated());
    assert!(chunks.iter().any(|chunk| chunk.chunk_id == exact.chunk_id));
    for chunk in chunks.iter_mut().filter(|c| c.chunk_id != exact.chunk_id) {
        chunk.score_kind = crate::services::query::execution::RuntimeChunkScoreKind::ContentAnchor;
    }
    let mut bundle = RetrievalBundle { chunks, entities: vec![], relationships: vec![] };
    truncate_bundle_with_semantic_chunk_ranks(
        &mut bundle,
        3,
        Some(&ir),
        &Default::default(),
        &Default::default(),
        &documents,
        &[],
    );
    assert_eq!(bundle.chunks.len(), 3);
    assert!(bundle.chunks.iter().any(|chunk| chunk.chunk_id == exact.chunk_id));
    let prompt = render_primary_chunk_section("Which status?", &ir, &bundle.chunks, false);
    assert!(prompt.contains(&exact.source_text));
}

#[test]
fn value_lookup_keeps_the_exact_row_through_byte_and_chunk_limits() {
    let doc = document_row(Uuid::from_u128(10), Uuid::from_u128(11));
    let mut ir = source_context_ir(QueryAct::RetrieveValue, QueryScope::SingleDocument);
    ir.literal_constraints
        .push(LiteralSpan { kind: LiteralKind::Identifier, text: "AX-027".into() });
    let mut chunks = (0..20)
        .map(|i| {
            let mut chunk = companion_chunk(
                doc.document_id,
                doc.readable_revision_id.unwrap(),
                i,
                "table_row",
                25.0,
            );
            chunk.source_text = format!("AX-0270 | {}", "x".repeat(2190));
            chunk.excerpt = chunk.source_text.clone();
            chunk.score_kind =
                crate::services::query::execution::RuntimeChunkScoreKind::SourceContext;
            chunk
        })
        .collect::<Vec<_>>();
    let mut row = runtime_chunk(doc.document_id, doc.readable_revision_id.unwrap(), 21);
    row.chunk_kind = Some("table_row".into());
    row.source_text = "AX-027 | limit: 125".into();
    row.excerpt = row.source_text.clone();
    chunks.push(row.clone());
    let documents = HashMap::from([(doc.document_id, doc)]);
    let retention =
        retain_bounded_chunks(&mut chunks, &mut EvidenceBudget::new(), &ir, &documents, &[]);
    assert!(retention.is_truncated());
    assert!(chunks.iter().any(|c| c.chunk_id == row.chunk_id));
    let mut bundle = RetrievalBundle { chunks, entities: vec![], relationships: vec![] };
    truncate_bundle_with_semantic_chunk_ranks(
        &mut bundle,
        3,
        Some(&ir),
        &Default::default(),
        &Default::default(),
        &documents,
        &[],
    );
    assert_eq!(bundle.chunks.len(), 3);
    assert!(bundle.chunks.iter().any(|c| c.chunk_id == row.chunk_id));
    let prompt =
        render_primary_chunk_section("What is the limit for AX-027?", &ir, &bundle.chunks, false);
    assert!(prompt.contains("AX-027 | limit: 125"));
}

#[test]
fn overview_budget_keeps_the_definition_peer_and_ranked_update() {
    let record = document_row(Uuid::from_u128(10), Uuid::from_u128(11));
    let peer = document_row(Uuid::from_u128(81), Uuid::from_u128(82));
    let passage = |doc: &KnowledgeDocumentRow, ordinal, text: String| RuntimeMatchedChunk {
        source_text: text.clone(),
        excerpt: text,
        chunk_kind: Some("paragraph".into()),
        ..runtime_chunk(doc.document_id, doc.readable_revision_id.unwrap(), ordinal)
    };
    let update = "Release check is still pending. ".repeat(166);
    let mut chunks =
        (20..40).map(|rank| passage(&record, rank, update.clone())).collect::<Vec<_>>();
    let mut definition = passage(&record, 1, "Purpose: support independent review. ".repeat(40));
    definition.score = Some(-2.0);
    let handoff = passage(&peer, 80, "The archived plan used a manual handoff. ".repeat(40));
    let ranked_update = chunks[0].clone();
    chunks.extend([definition.clone(), handoff.clone()]);
    let documents = HashMap::from([(record.document_id, record), (peer.document_id, peer)]);
    let mut ir = source_context_ir(QueryAct::Describe, QueryScope::MultiDocument);
    ir.literal_constraints.push(LiteralSpan { kind: LiteralKind::Version, text: "v2".into() });
    let mut lookup_ir = ir.clone();
    lookup_ir.act = QueryAct::RetrieveValue;
    let mut lookup = chunks.clone();
    retain_bounded_chunks(&mut lookup, &mut EvidenceBudget::new(), &lookup_ir, &documents, &[]);
    assert!(
        lookup
            .iter()
            .all(|chunk| chunk.document_id == ranked_update.document_id && chunk.chunk_index >= 20)
    );

    let retention =
        retain_bounded_chunks(&mut chunks, &mut EvidenceBudget::new(), &ir, &documents, &[]);
    assert!(retention.is_truncated());
    for required in [&ranked_update, &definition, &handoff] {
        assert!(chunks.iter().any(|source| source.chunk_id == required.chunk_id
            && source.source_text == required.source_text));
    }
    assert_eq!(chunks[0].chunk_id, ranked_update.chunk_id);
    let evidence = empty_evidence();
    let checked = measure_selected_evidence(&chunks, &evidence, &Default::default())
        .expect("admitted evidence fits");
    assert_eq!(checked.measurement, retention.measurement);
    let mut bundle = RetrievalBundle { chunks, entities: vec![], relationships: vec![] };
    truncate_bundle_with_semantic_chunk_ranks(
        &mut bundle,
        3,
        Some(&ir),
        &Default::default(),
        &Default::default(),
        &documents,
        &[],
    );
    assert_eq!(bundle.chunks.len(), 3);
    let prompt = render_primary_chunk_section(
        "Describe release v2 and the older plan.",
        &ir,
        &bundle.chunks,
        false,
    );
    for excerpt in ["independent review", "manual handoff", "still pending"] {
        assert!(prompt.contains(excerpt), "{prompt}");
    }
}

#[test]
fn tight_overview_budget_keeps_the_multi_section_opening_and_marks_the_sample_limit() {
    let record = document_row(Uuid::from_u128(10), Uuid::from_u128(11));
    let document_id = record.document_id;
    let revision_id = record.readable_revision_id.unwrap();
    let documents = HashMap::from([(document_id, record)]);
    let passage = |index: i32, kind: &str, text: String, score: f32| RuntimeMatchedChunk {
        source_text: text.clone(),
        excerpt: text,
        chunk_kind: Some(kind.into()),
        score: Some(score),
        ..runtime_chunk(document_id, revision_id, index)
    };
    let definition = "Definition: one supported system without an active legacy path. ".repeat(12);
    let acceptance =
        "Acceptance: install through the UI, negative permission checks, exact build checks. "
            .repeat(12);
    let progress =
        "2026-11-13 progress: the migration is still pending on this record. ".repeat(10);
    let mut chunks = vec![
        passage(0, "heading", definition.clone(), 0.1),
        passage(1, "heading", acceptance.clone(), 0.2),
    ];
    chunks.extend((2..96).map(|index| {
        passage(
            index,
            "heading",
            format!("{progress}record {index}"),
            1.0 + f32::from(index as u16) * 0.001,
        )
    }));

    let ir = source_context_ir(QueryAct::Describe, QueryScope::SingleDocument);
    let mut retained = chunks.clone();
    let retention =
        retain_bounded_chunks(&mut retained, &mut EvidenceBudget::new(), &ir, &documents, &[]);
    assert!(retention.is_truncated(), "the stored revision exceeds one bounded evidence budget");
    for opening in [0, 1] {
        assert!(
            retained.iter().any(|chunk| chunk.chunk_index == opening),
            "opening section {opening} must survive the evidence budget"
        );
    }

    let mut bundle = RetrievalBundle { chunks, entities: vec![], relationships: vec![] };
    truncate_bundle_with_semantic_chunk_ranks(
        &mut bundle,
        4,
        Some(&ir),
        &Default::default(),
        &Default::default(),
        &documents,
        &[],
    );
    assert_eq!(bundle.chunks.len(), 4);
    for opening in [0, 1] {
        assert!(
            bundle.chunks.iter().any(|chunk| chunk.chunk_index == opening),
            "opening section {opening} must survive a tight top-K through redundant slots"
        );
    }

    retain_bounded_chunks(&mut bundle.chunks, &mut EvidenceBudget::new(), &ir, &documents, &[]);
    for opening in [0, 1] {
        assert!(
            bundle.chunks.iter().any(|chunk| chunk.chunk_index == opening),
            "opening section {opening} must survive admission of the truncated bundle"
        );
    }

    let context = render_primary_chunk_section(
        "Describe the supported system and how acceptance is proven.",
        &ir,
        &bundle.chunks,
        false,
    );
    for excerpt in ["one supported system", "negative permission checks", "still pending"] {
        assert!(context.contains(excerpt), "{context}");
    }
    assert!(context.contains("coverage=sampled; recency=uncertified"), "{context}");
    assert!(context.contains("completeness=uncertified"), "{context}");

    let system_prompt = render_single_shot(QueryLanguage::Ru);
    assert!(system_prompt.contains("recency=uncertified"), "{system_prompt}");
    assert!(system_prompt.contains("historical evidence for its own date"), "{system_prompt}");

    // The per-document render cap still spends spare slots on both opening
    // sections when the admitted set is larger than the sample.
    let render_budget_context = render_primary_chunk_section(
        "Describe the recorded progress on the migration.",
        &ir,
        &retained,
        false,
    );
    assert!(render_budget_context.contains("one supported system"), "{render_budget_context}");
    assert!(
        render_budget_context.contains("negative permission checks"),
        "{render_budget_context}"
    );
    assert!(render_budget_context.contains("still pending"), "{render_budget_context}");

    // A two-slot render sample still spends its spare slot on the primary
    // opening instead of replacing the document's sole best match.
    let render_ir = source_context_ir(QueryAct::Compare, QueryScope::SingleDocument);
    let narrow_context = render_primary_chunk_section(
        "Compare the recorded progress on the migration.",
        &render_ir,
        &retained,
        false,
    );
    assert!(narrow_context.contains("one supported system"), "{narrow_context}");
    assert!(narrow_context.contains("still pending"), "{narrow_context}");
    assert!(narrow_context.contains("coverage=sampled; recency=uncertified"), "{narrow_context}");
}

#[test]
fn single_opening_slot_keeps_the_head_policy_over_reverse_ranked_adjacent() {
    let record = document_row(Uuid::from_u128(10), Uuid::from_u128(11));
    let document_id = record.document_id;
    let revision_id = record.readable_revision_id.unwrap();
    let passage = |index: i32, text: &str, score: f32| RuntimeMatchedChunk {
        source_text: text.to_string(),
        excerpt: text.to_string(),
        chunk_kind: Some("paragraph".into()),
        score: Some(score),
        ..runtime_chunk(document_id, revision_id, index)
    };
    let head = "Definition: one supported system without an active legacy path.";
    let adjacent = "Acceptance: negative permission checks and exact build checks.";
    // Retrieval position ranks the adjacent chunk above the source head.
    let chunks = vec![
        passage(2, "Progress update on the migration.", 10.0),
        passage(3, "Second progress update on the migration.", 9.0),
        passage(1, adjacent, 0.4),
        passage(0, head, 0.5),
    ];
    let openings =
        document_overview_openings(&chunks[0], &chunks).expect("head window has two openings");
    assert_eq!(chunks[openings.primary].chunk_index, 0);
    assert_eq!(
        openings.reading_order.iter().map(|rank| chunks[*rank].chunk_index).collect::<Vec<_>>(),
        vec![0, 1]
    );

    let ir = source_context_ir(QueryAct::Compare, QueryScope::SingleDocument);
    let context =
        render_primary_chunk_section("Describe the deployment windows.", &ir, &chunks, false);
    assert!(context.contains(head), "{context}");
    assert!(!context.contains(adjacent), "{context}");

    let mut protected = chunks.clone();
    protected[1].score_kind =
        crate::services::query::execution::RuntimeChunkScoreKind::DocumentIdentity;
    let context =
        render_primary_chunk_section("Describe the deployment windows.", &ir, &protected, false);
    assert!(context.contains(&protected[1].source_text), "{context}");
    assert!(!context.contains(head), "{context}");

    // A bare heading at the nominal head does not win a single slot over the
    // adjacent body chunk, while two slots keep source reading order.
    let heading = RuntimeMatchedChunk {
        chunk_kind: Some("heading".into()),
        source_text: "Section title".into(),
        excerpt: "Section title".into(),
        ..runtime_chunk(document_id, revision_id, 0)
    };
    let body = RuntimeMatchedChunk {
        chunk_kind: Some("paragraph".into()),
        source_text: "Substantive opening body.".into(),
        excerpt: "Substantive opening body.".into(),
        ..runtime_chunk(document_id, revision_id, 1)
    };
    let heading_body = [body, heading];
    let openings =
        document_overview_openings(&heading_body[0], &heading_body).expect("heading and body");
    assert_eq!(heading_body[openings.primary].chunk_index, 1);
    assert_eq!(
        openings
            .reading_order
            .iter()
            .map(|rank| heading_body[*rank].chunk_index)
            .collect::<Vec<_>>(),
        vec![0, 1]
    );
}

#[test]
fn opening_sample_keeps_selected_head_and_fills_the_missing_adjacent() {
    let record = document_row(Uuid::from_u128(10), Uuid::from_u128(11));
    let document_id = record.document_id;
    let revision_id = record.readable_revision_id.unwrap();
    let passage = |index: i32, text: &str, score: f32| RuntimeMatchedChunk {
        source_text: text.to_string(),
        excerpt: text.to_string(),
        chunk_kind: Some("paragraph".into()),
        score: Some(score),
        ..runtime_chunk(document_id, revision_id, index)
    };
    let head = "Head definition: one supported system without an active legacy path.";
    let adjacent = "Adjacent acceptance: negative permission checks and exact build checks.";
    let mut chunks = vec![
        passage(0, head, 9.0),
        passage(1, adjacent, 0.0),
        passage(2, "Progress update on the migration.", 10.0),
    ];
    chunks.extend((3..=24).map(|index| passage(index, "Progress update on the migration.", 1.0)));

    let ir = source_context_ir(QueryAct::Describe, QueryScope::SingleDocument);
    let context =
        render_primary_chunk_section("Describe the deployment windows.", &ir, &chunks, false);
    assert!(context.contains(head), "{context}");
    assert!(context.contains(adjacent), "{context}");
    assert!(context.contains("Progress update"), "{context}");
}

#[test]
fn version_qualified_describe_overview_uses_an_unused_total_slot_for_the_adjacent_opening() {
    let primary = document_row(Uuid::from_u128(10), Uuid::from_u128(11));
    let peer_a = document_row(Uuid::from_u128(20), Uuid::from_u128(21));
    let peer_b = document_row(Uuid::from_u128(30), Uuid::from_u128(31));
    let passage =
        |document: &KnowledgeDocumentRow, index: i32, text: &str, score: f32| RuntimeMatchedChunk {
            source_text: text.to_string(),
            excerpt: text.to_string(),
            chunk_kind: Some("paragraph".into()),
            score: Some(score),
            ..runtime_chunk(document.document_id, document.readable_revision_id.unwrap(), index)
        };
    let head = "Definition: one supported system without an active legacy path.";
    let adjacent = "Acceptance: negative permission checks and exact build checks.";
    let chunks = vec![
        passage(&primary, 20, "Progress update on the migration.", 10.0),
        passage(&primary, 0, head, 9.0),
        passage(&primary, 1, adjacent, 8.0),
        passage(&peer_a, 0, "Unrelated peer alpha note.", 7.0),
        passage(&peer_b, 0, "Unrelated peer beta note.", 6.0),
    ];
    let mut ir = source_context_ir(QueryAct::Describe, QueryScope::MultiDocument);
    ir.literal_constraints.push(LiteralSpan { kind: LiteralKind::Version, text: "v2".into() });
    assert!(
        !ir.requests_source_coverage_context(),
        "a Version literal keeps the narrow two-chunk-per-document render cap"
    );
    assert!(ir.requests_document_overview_evidence());

    let context = render_primary_chunk_section(
        "Describe the deployment windows for v2.",
        &ir,
        &chunks,
        false,
    );

    assert!(context.contains(head), "{context}");
    assert!(context.contains(adjacent), "{context}");
    assert!(context.contains("Progress update"), "{context}");
    assert!(context.contains("Unrelated peer alpha note."), "{context}");
    assert!(context.contains("Unrelated peer beta note."), "{context}");
    assert_eq!(context.matches("- [EVIDENCE_CHUNK ").count(), 5, "{context}");
}

#[test]
fn short_updates_do_not_evict_the_opening_at_either_count_limit() {
    let doc = document_row(Uuid::from_u128(10), Uuid::from_u128(11));
    let document_id = doc.document_id;
    let revision_id = doc.readable_revision_id.unwrap();
    let documents = HashMap::from([(document_id, doc)]);
    let ir = source_context_ir(QueryAct::Compare, QueryScope::MultiDocument);
    let mut chunks: Vec<_> =
        (20..60).map(|i| companion_chunk(document_id, revision_id, i, "paragraph", 1.0)).collect();
    let mut opening = companion_chunk(document_id, revision_id, 0, "paragraph", 0.0);
    opening.source_text = "A load rating is a design limit, not a measured load.".into();
    opening.excerpt.clone_from(&opening.source_text);
    chunks.push(opening.clone());
    let selection =
        retain_bounded_chunks(&mut chunks, &mut EvidenceBudget::new(), &ir, &documents, &[]);
    assert!(!selection.is_truncated(), "the byte and entry budgets fit before top-K");
    let mut bundle = RetrievalBundle { entities: vec![], relationships: vec![], chunks };
    truncate_bundle_with_semantic_chunk_ranks(
        &mut bundle,
        30,
        Some(&ir),
        &Default::default(),
        &Default::default(),
        &documents,
        &[],
    );
    assert_eq!(bundle.chunks.len(), 30);
    assert!(bundle.chunks.iter().any(|chunk| chunk.chunk_id == opening.chunk_id));
    let prompt =
        render_primary_chunk_section("Compare paragraph updates.", &ir, &bundle.chunks, false);
    assert!(prompt.contains(&opening.source_text), "{prompt}");
    assert!(prompt.contains("paragraph 20"), "{prompt}");
    assert_eq!(prompt.matches("- [EVIDENCE_CHUNK ").count(), 2, "{prompt}");
}

#[test]
fn candidate_revision_ids_keep_first_seen_order_and_drop_duplicates() {
    let revision_a = Uuid::from_u128(1);
    let revision_b = Uuid::from_u128(2);
    let document_a = Uuid::from_u128(10);
    let document_b = Uuid::from_u128(11);
    let document_c = Uuid::from_u128(12);
    let candidates = vec![
        SourceContextCandidate {
            document_id: document_a,
            revision_id: revision_a,
            first_rank: 0,
            best_score: 1.0,
            anchors: Vec::new(),
        },
        SourceContextCandidate {
            document_id: document_b,
            revision_id: revision_b,
            first_rank: 1,
            best_score: 0.9,
            anchors: Vec::new(),
        },
        SourceContextCandidate {
            document_id: document_c,
            revision_id: revision_a,
            first_rank: 2,
            best_score: 0.8,
            anchors: Vec::new(),
        },
    ];

    assert_eq!(unique_candidate_revision_ids(&candidates), vec![revision_a, revision_b]);
}

#[test]
fn profile_only_candidates_are_appended_under_separate_limit() {
    let profile_document_id = Uuid::from_u128(99);
    let profile_revision_id = Uuid::from_u128(199);
    let mut chunks = (0..4)
        .map(|index| {
            runtime_chunk(
                Uuid::from_u128(10 + u128::from(index as u32)),
                Uuid::from_u128(110 + u128::from(index as u32)),
                index,
            )
        })
        .collect::<Vec<_>>();
    chunks.push(companion_chunk(
        profile_document_id,
        profile_revision_id,
        0,
        "source_profile",
        12.0,
    ));

    let narrow = collect_source_context_candidates_with_limit(&chunks, 3, 0);
    assert_eq!(narrow.len(), 3);
    assert!(
        narrow.iter().all(|candidate| candidate.document_id != profile_document_id),
        "profile-only document must not appear when profile anchors are disabled"
    );

    let expanded = collect_source_context_candidates_with_limit(&chunks, 3, 2);
    assert_eq!(expanded.len(), 4);
    let profile_candidate = expanded
        .iter()
        .find(|candidate| candidate.document_id == profile_document_id)
        .expect("profile-only document appended");
    assert_eq!(profile_candidate.revision_id, profile_revision_id);
    assert_eq!(profile_candidate.anchors.len(), 1);
    assert_eq!(profile_candidate.anchors[0].chunk_index, 0);
}
#[test]
fn collect_candidates_limits_documents_and_anchors() {
    let revision_id = Uuid::now_v7();
    let docs = [Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7()];
    let chunks = docs
        .iter()
        .flat_map(|document_id| {
            [
                runtime_chunk(*document_id, revision_id, 4),
                runtime_chunk(*document_id, revision_id, 5),
                runtime_chunk(*document_id, revision_id, 6),
            ]
        })
        .collect::<Vec<_>>();

    let candidates = collect_source_context_candidates(&chunks);

    assert_eq!(candidates.len(), SOURCE_CONTEXT_DOCUMENT_LIMIT);
    assert!(
        candidates.iter().all(|candidate| {
            candidate.anchors.len() == SOURCE_CONTEXT_ANCHOR_LIMIT_PER_DOCUMENT
        })
    );
    assert_eq!(candidates[0].document_id, docs[0]);
}

#[test]
fn graph_evidence_documents_prepend_source_context_candidates() {
    let graph_document_id = Uuid::now_v7();
    let graph_revision_id = Uuid::now_v7();
    let generic_document_id = Uuid::now_v7();
    let generic_revision_id = Uuid::now_v7();
    let document_index = HashMap::from([
        (graph_document_id, document_row(graph_document_id, graph_revision_id)),
        (generic_document_id, document_row(generic_document_id, generic_revision_id)),
    ]);
    let generic_chunk = RuntimeMatchedChunk {
        score: Some(4.0),
        ..runtime_chunk(generic_document_id, generic_revision_id, 7)
    };
    let candidates = collect_source_context_candidates(std::slice::from_ref(&generic_chunk));

    let merged = merge_graph_evidence_source_context_candidates(
        candidates,
        &[graph_document_id],
        &document_index,
        &[generic_chunk],
    );

    assert_eq!(merged.len(), 2);
    assert_eq!(merged[0].document_id, graph_document_id);
    assert_eq!(merged[0].revision_id, graph_revision_id);
    assert!(merged[0].anchors.is_empty());
    assert_eq!(merged[1].document_id, generic_document_id);
}

#[test]
fn graph_evidence_documents_promote_existing_candidate_without_losing_anchors() {
    let graph_document_id = Uuid::now_v7();
    let graph_revision_id = Uuid::now_v7();
    let other_document_id = Uuid::now_v7();
    let other_revision_id = Uuid::now_v7();
    let document_index = HashMap::from([
        (graph_document_id, document_row(graph_document_id, graph_revision_id)),
        (other_document_id, document_row(other_document_id, other_revision_id)),
    ]);
    let graph_chunk = RuntimeMatchedChunk {
        score: Some(1.0),
        ..runtime_chunk(graph_document_id, graph_revision_id, 3)
    };
    let other_chunk = RuntimeMatchedChunk {
        score: Some(5.0),
        ..runtime_chunk(other_document_id, other_revision_id, 4)
    };
    let candidates = collect_source_context_candidates(&[other_chunk.clone(), graph_chunk.clone()]);

    let merged = merge_graph_evidence_source_context_candidates(
        candidates,
        &[graph_document_id],
        &document_index,
        &[other_chunk, graph_chunk],
    );

    assert_eq!(merged[0].document_id, graph_document_id);
    assert_eq!(merged[0].anchors.len(), 1);
    assert_eq!(merged[0].anchors[0].chunk_index, 3);
    assert!(merged[0].best_score > 5.0);
}

#[test]
fn procedural_head_anchor_reaches_initial_setup_chunk() {
    let document_id = Uuid::now_v7();
    let revision_id = Uuid::now_v7();
    let late_detail_chunk =
        RuntimeMatchedChunk { score: Some(7.0), ..runtime_chunk(document_id, revision_id, 22) };
    let mut candidates =
        collect_source_context_candidates(std::slice::from_ref(&late_detail_chunk));
    seed_document_head_source_context_anchors(&mut candidates);
    let span = SourceContextNeighborSpan {
        backward: SOURCE_CONTEXT_PROCEDURAL_NEIGHBOR_BACKWARD,
        forward: SOURCE_CONTEXT_DEFAULT_NEIGHBOR_FORWARD,
    };

    assert_eq!(candidates.len(), 1);
    assert!(
        candidates[0]
            .anchors
            .iter()
            .any(|anchor| anchor.chunk_index == SOURCE_CONTEXT_DOCUMENT_HEAD_CHUNK_INDEX)
    );
    assert!(source_context_neighbor_windows(&candidates[0].anchors, span).contains(
        &source_anchor_window(
            SOURCE_CONTEXT_DOCUMENT_HEAD_CHUNK_INDEX,
            SOURCE_CONTEXT_PROCEDURAL_NEIGHBOR_BACKWARD,
            SOURCE_CONTEXT_DEFAULT_NEIGHBOR_FORWARD,
        )
    ));
    assert!(
        source_context_best_neighbor_score(&candidates[0].anchors, 1, span).is_some(),
        "procedural source context must keep the document's setup block reachable"
    );
}

#[test]
fn collect_candidates_ranks_anchors_by_score_before_ordinal() {
    let document_id = Uuid::now_v7();
    let revision_id = Uuid::now_v7();
    let low_ordinal_low_score = runtime_chunk(document_id, revision_id, 1);
    let high_ordinal_high_score =
        RuntimeMatchedChunk { score: Some(8.0), ..runtime_chunk(document_id, revision_id, 50) };
    let next_best =
        RuntimeMatchedChunk { score: Some(7.0), ..runtime_chunk(document_id, revision_id, 2) };

    let candidates = collect_source_context_candidates(&[
        low_ordinal_low_score,
        high_ordinal_high_score,
        next_best,
    ]);

    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].anchors[0].chunk_index, 50);
    assert_eq!(candidates[0].anchors[1].chunk_index, 2);
}

#[test]
fn source_profile_does_not_drive_candidate_score_or_anchors() {
    let document_id = Uuid::now_v7();
    let revision_id = Uuid::now_v7();
    let profile = companion_chunk(document_id, revision_id, 0, "source_profile", 100.0);
    let content =
        RuntimeMatchedChunk { score: Some(3.0), ..runtime_chunk(document_id, revision_id, 8) };

    let candidates = collect_source_context_candidates(&[profile, content]);

    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].best_score, 3.0);
    assert_eq!(candidates[0].anchors.len(), 1);
    assert_eq!(candidates[0].anchors[0].chunk_index, 8);
}
