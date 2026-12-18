use super::test_prelude::*;

pub(super) fn runtime_chunk(label: &str, score: f32) -> RuntimeMatchedChunk {
    RuntimeMatchedChunk {
        chunk_id: Uuid::now_v7(),
        revision_id: Uuid::now_v7(),
        chunk_index: 0,
        chunk_kind: None,
        document_id: Uuid::now_v7(),
        document_label: label.to_string(),
        excerpt: label.to_string(),
        score_kind: crate::services::query::execution::RuntimeChunkScoreKind::Relevance,
        score: Some(score),
        source_text: label.to_string(),
    }
}

pub(super) fn runtime_chunk_for_document(
    document_id: Uuid,
    label: &str,
    score: f32,
) -> RuntimeMatchedChunk {
    RuntimeMatchedChunk { document_id, ..runtime_chunk(label, score) }
}

pub(super) fn latest_version_identity_chunk(
    document_id: Uuid,
    requested_count: usize,
    document_rank: usize,
    chunk_rank: usize,
) -> RuntimeMatchedChunk {
    let score = latest_version_chunk_score(
        DOCUMENT_IDENTITY_SCORE_FLOOR,
        requested_count,
        document_rank,
        chunk_rank,
    );
    RuntimeMatchedChunk {
        chunk_id: Uuid::now_v7(),
        revision_id: Uuid::now_v7(),
        chunk_index: chunk_rank as i32,
        chunk_kind: Some("paragraph".to_string()),
        document_id,
        document_label: format!("Release {document_rank}"),
        excerpt: format!("release {document_rank} chunk {chunk_rank}"),
        score_kind: RuntimeChunkScoreKind::LatestVersion,
        score: Some(score),
        source_text: format!("release {document_rank} chunk {chunk_rank}"),
    }
}

#[test]
fn companion_scope_and_diversity_keep_direct_lookup_without_expanding_explicit_scope() {
    let direct = document_row("spec.json", "Specification");
    let other = Uuid::now_v7();
    let id = direct.document_id;
    let revision_id = direct.readable_revision_id.unwrap();
    let documents = HashMap::from([(id, direct)]);
    let mut ir = QueryIR::test_with_act_scope(QueryAct::RetrieveValue, QueryScope::SingleDocument);
    ir.target_types = vec![QueryTargetKind::Document, QueryTargetKind::Url];
    ir.document_focus = Some(DocumentHint { hint: "Specification of Transit Service".into() });
    ir.target_entities =
        vec![EntityMention { role: EntityRole::Subject, label: "Transit Service".into() }];
    let mut chunks = vec![runtime_chunk_for_document(other, "Transit office", 99.0)];
    for text in ["heading", "summary", r#"{"title":"Transit Service","version":"4"}"#] {
        chunks
            .push(RuntimeMatchedChunk { revision_id, ..runtime_chunk_for_document(id, text, 1.0) });
    }
    let exact = chunks.last().unwrap().chunk_id;
    let select = |targeted, latest, protected| {
        super::retrieval_execution::diversify_and_scope_chunks(
            chunks.clone(),
            2,
            protected,
            &targeted,
            &latest,
            Some(&ir),
            &documents,
        )
    };
    let scoped = BTreeSet::from([other]);
    let empty = BTreeSet::new();
    for protected in [empty.clone(), scoped.clone()] {
        let selected = select(empty.clone(), empty.clone(), protected);
        assert_eq!(selected.len(), 3);
        assert_eq!(selected[0].chunk_id, exact);
        assert!(selected.iter().any(|chunk| chunk.document_id == other));
    }
    for (targeted, latest) in [(scoped.clone(), empty.clone()), (empty, scoped.clone())] {
        let selected = select(targeted, latest, scoped.clone());
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].document_id, other);
    }
}

#[test]
fn comparison_prioritizes_a_joint_hit_without_extending_the_document_scope() {
    use crate::domains::query_ir::{ComparisonSpec, LiteralKind, LiteralSpan};

    let name = "queue.py";
    let mut ir = QueryIR::test_with_act_scope(QueryAct::Compare, QueryScope::SingleDocument);
    ir.document_focus = Some(DocumentHint { hint: name.into() });
    ir.literal_constraints.push(LiteralSpan { text: name.into(), kind: LiteralKind::Path });
    ir.comparison = Some(ComparisonSpec {
        a: Some("put_one".into()),
        b: Some("put_all".into()),
        dimension: "parameters".into(),
    });
    let doc = document_row(name, name);
    let id = doc.document_id;
    let revision_id = doc.readable_revision_id.unwrap();
    let docs = HashMap::from([(id, doc)]);
    let other = runtime_chunk("other.py", 10.0);
    let single = RuntimeMatchedChunk {
        revision_id,
        source_text: "def put_one(x):".into(),
        ..runtime_chunk_for_document(id, name, 5.0)
    };
    let pair = RuntimeMatchedChunk {
        revision_id,
        source_text: "def put_one(x):\ndef put_all(xs):".into(),
        ..runtime_chunk_for_document(id, name, 0.1)
    };
    let select = |target, protected| {
        super::retrieval_execution::diversify_and_scope_chunks(
            vec![other.clone(), single.clone(), pair.clone()],
            1,
            protected,
            &target,
            &BTreeSet::new(),
            Some(&ir),
            &docs,
        )
        .into_iter()
        .map(|chunk| chunk.chunk_id)
        .collect::<Vec<_>>()
    };
    assert_eq!(select(BTreeSet::from([id]), BTreeSet::new()), [pair.chunk_id]);
    let foreign = BTreeSet::from([other.document_id]);
    assert_eq!(select(foreign.clone(), BTreeSet::new()), [other.chunk_id]);
    assert_eq!(select(BTreeSet::new(), foreign), [other.chunk_id]);
}

#[test]
fn a_repeated_question_cannot_displace_the_answer_during_diversification() {
    let doc = document_row("guide.md", "Guide");
    let id = doc.document_id;
    let revision_id = doc.readable_revision_id.unwrap();
    let docs = HashMap::from([(id, doc)]);
    let question = "Which version introduced the Atlas Streams API and how is local state stored?";
    let mut ir = QueryIR::test_with_act_scope(QueryAct::RetrieveValue, QueryScope::SingleDocument);
    ir.target_types = vec![QueryTargetKind::Version, QueryTargetKind::State];
    ir.target_entities =
        vec![EntityMention { role: EntityRole::Subject, label: "Atlas Streams API".into() }];
    ir.retrieval_query = Some(question.into());
    let row = |text: &str| RuntimeMatchedChunk {
        revision_id,
        ..runtime_chunk_for_document(id, text, 1.0)
    };
    let answer =
        row("Atlas interfaces\nStreams API: introduced in version 4. Local state uses files.");
    let plain = question.trim_end_matches('?');
    for heading in [
        question.to_owned(),
        format!("## FAQ\n{question}"),
        plain.to_owned(),
        format!("## FAQ\n{plain}"),
        format!("Atlas: **{}**", plain.to_uppercase()),
    ] {
        let selected = super::retrieval_execution::diversify_and_scope_chunks(
            vec![row("Introduction"), answer.clone(), row(&heading)],
            2,
            BTreeSet::new(),
            &BTreeSet::new(),
            &BTreeSet::new(),
            Some(&ir),
            &docs,
        );
        assert_eq!(selected.len(), 2);
        assert_eq!(selected[0].chunk_id, answer.chunk_id);
    }
}

#[test]
fn complementary_hits_survive_diversity_but_not_an_explicit_scope() {
    let first = document_row("system.md", "System");
    let second = document_row("catalog.md", "Catalog");
    let docs = HashMap::from([(first.document_id, first), (second.document_id, second)]);
    let mut ir = QueryIR::test_with_act_scope(QueryAct::RetrieveValue, QueryScope::SingleDocument);
    ir.target_entities =
        vec![EntityMention { role: EntityRole::Subject, label: "Atlas Stream".into() }];
    ir.target_types = vec![QueryTargetKind::Version, QueryTargetKind::ErrorCode];
    ir.retrieval_query =
        Some("Which runtime version and timeout error code does Atlas Stream use?".into());
    let mut docs_iter = docs.values();
    let a = docs_iter.next().unwrap();
    let b = docs_iter.next().unwrap();
    let other = Uuid::now_v7();
    let mut chunks = vec![runtime_chunk_for_document(other, "Other", 2.0)];
    for (doc, text) in [
        (a, "Atlas Stream requires runtime version 3."),
        (b, "Atlas Stream timeout error code 82."),
    ] {
        for line in ["Intro", "Background", text] {
            chunks.push(RuntimeMatchedChunk {
                revision_id: doc.readable_revision_id.unwrap(),
                ..runtime_chunk_for_document(doc.document_id, line, 1.0)
            });
        }
    }
    let select = |target, latest| {
        super::retrieval_execution::diversify_and_scope_chunks(
            chunks.clone(),
            2,
            BTreeSet::from([other]),
            &target,
            &latest,
            Some(&ir),
            &docs,
        )
    };
    let selected = select(BTreeSet::new(), BTreeSet::new());
    assert_eq!(selected.len(), 5);
    assert_eq!(selected[0].chunk_id, chunks[6].chunk_id);
    assert_eq!(selected[1].chunk_id, chunks[3].chunk_id);
    let scope = BTreeSet::from([other]);
    for result in [select(scope.clone(), BTreeSet::new()), select(BTreeSet::new(), scope)] {
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].document_id, other);
    }
}

#[test]
fn latest_version_document_scope_drops_non_release_tail() {
    let release_a = Uuid::now_v7();
    let release_b = Uuid::now_v7();
    let generic = Uuid::now_v7();
    let mut chunks = vec![
        runtime_chunk_for_document(release_a, "Version 9.8.765 Product Notes", 10.0),
        runtime_chunk_for_document(release_b, "Version 9.8.764 Product Notes", 9.0),
        runtime_chunk_for_document(generic, "Operator Workflow Guide", 8.0),
    ];

    retain_scoped_documents(
        &mut chunks,
        &BTreeSet::new(),
        &BTreeSet::from([release_a, release_b]),
        &BTreeSet::new(),
    );

    assert_eq!(chunks.len(), 2);
    assert!(chunks.iter().all(|chunk| chunk.document_id != generic));
}

#[test]
fn latest_version_document_scope_falls_back_when_no_release_documents() {
    let generic = Uuid::now_v7();
    let mut chunks = vec![runtime_chunk_for_document(generic, "Operator Workflow Guide", 8.0)];

    retain_scoped_documents(&mut chunks, &BTreeSet::new(), &BTreeSet::new(), &BTreeSet::new());

    assert_eq!(chunks.len(), 1);
    assert_eq!(chunks[0].document_id, generic);
}

#[test]
fn latest_version_document_scope_unions_with_targeted_documents() {
    let release = Uuid::now_v7();
    let targeted = Uuid::now_v7();
    let generic = Uuid::now_v7();
    let mut chunks = vec![
        runtime_chunk_for_document(release, "Version 9.8.765 Product Notes", 10.0),
        runtime_chunk_for_document(targeted, "Explicitly Targeted Guide", 9.0),
        runtime_chunk_for_document(generic, "Operator Workflow Guide", 8.0),
    ];

    retain_scoped_documents(
        &mut chunks,
        &BTreeSet::from([targeted]),
        &BTreeSet::from([release]),
        &BTreeSet::new(),
    );

    let retained = chunks.iter().map(|chunk| chunk.document_id).collect::<BTreeSet<_>>();
    assert_eq!(retained, BTreeSet::from([release, targeted]));
}

#[test]
fn merge_chunks_preserves_identity_scale_scores() {
    let ordinary = runtime_chunk("ordinary", 10.0);
    let identity = runtime_chunk("identity", DOCUMENT_IDENTITY_SCORE_FLOOR);

    let merged = merge_chunks(vec![ordinary], vec![identity.clone()], 8);

    assert_eq!(merged[0].chunk_id, identity.chunk_id);
    assert_eq!(merged[0].score, Some(DOCUMENT_IDENTITY_SCORE_FLOOR));
}

#[test]
fn entity_bio_chunks_use_explicit_merge_lane_priority() {
    let ordinary = runtime_chunk("ordinary", 10_000.0);
    let entity_bio = runtime_chunk("entity bio", entity_bio_chunk_score(0));

    let merged = merge_entity_bio_chunks(vec![ordinary], vec![entity_bio.clone()], 8);

    assert_eq!(merged[0].chunk_id, entity_bio.chunk_id);
    assert_eq!(merged[0].score, Some(entity_bio_chunk_score(0)));
    assert!(entity_bio_chunk_score(0) < DOCUMENT_IDENTITY_SCORE_FLOOR);
}

#[test]
fn entity_bio_uses_every_typed_nonempty_entity_without_casing_routing() {
    let query_ir = target_entities_query_ir(&["Alpha Node", "lowercase node", "节点"]);

    let labels = entity_bio_target_mentions(&query_ir)
        .into_iter()
        .map(|mention| mention.label.as_str())
        .collect::<Vec<_>>();

    assert_eq!(labels, ["Alpha Node", "lowercase node", "节点"]);
}

#[test]
fn graph_evidence_chunks_use_explicit_merge_lane_priority() {
    let ordinary = runtime_chunk("ordinary", 10_000.0);
    let graph_evidence = runtime_chunk("graph evidence", graph_evidence_chunk_score(0));

    let merged = merge_graph_evidence_chunks(vec![ordinary], vec![graph_evidence.clone()], 8);

    assert_eq!(merged[0].chunk_id, graph_evidence.chunk_id);
    assert_eq!(merged[0].score, Some(graph_evidence_chunk_score(0)));
}

#[test]
fn graph_evidence_promotes_for_structural_relationship_ir() {
    let mut query_ir = target_entities_query_ir(&["Alpha Node", "Beta Endpoint"]);
    query_ir.target_types = vec![crate::domains::query_ir::QueryTargetKind::Relationship];

    assert!(query_ir_promotes_graph_evidence(&query_ir));
}

#[test]
fn graph_evidence_promotes_for_relation_like_event_ir() {
    let query_ir = target_entities_query_ir(&["Beacon Node", "Harbor Delta"]);

    assert!(query_ir_promotes_graph_evidence(&query_ir));
}

#[test]
fn graph_evidence_promotes_for_artifact_selection_ir() {
    let mut query_ir = target_entities_query_ir(&["Router Hub"]);
    query_ir.target_types = vec![crate::domains::query_ir::QueryTargetKind::Artifact];

    assert!(query_ir_promotes_graph_evidence(&query_ir));
}

#[test]
fn graph_evidence_does_not_promote_for_single_document_concept_ir() {
    let mut query_ir = target_entities_query_ir(&["Transition Hooks"]);
    query_ir.act = QueryAct::Describe;
    query_ir.target_types = vec![crate::domains::query_ir::QueryTargetKind::Concept];

    assert!(!query_ir_promotes_graph_evidence(&query_ir));
}

#[test]
fn graph_evidence_promotes_for_fact_value_ir() {
    let mut query_ir = target_entities_query_ir(&["Transition Hooks"]);
    query_ir.act = QueryAct::RetrieveValue;
    query_ir.target_types = vec![crate::domains::query_ir::QueryTargetKind::Concept];

    assert!(query_ir_promotes_graph_evidence(&query_ir));
}

#[test]
fn graph_evidence_promotes_for_fact_inventory_ir() {
    let mut query_ir = target_entities_query_ir(&["Transition Hooks"]);
    query_ir.act = QueryAct::Enumerate;
    query_ir.target_types = vec![crate::domains::query_ir::QueryTargetKind::Concept];

    assert!(query_ir_promotes_graph_evidence(&query_ir));
}

#[test]
fn graph_evidence_does_not_promote_for_exact_technical_ir() {
    let mut query_ir = target_entities_query_ir(&["Alpha Node", "Beta Endpoint"]);
    query_ir.target_types = vec![crate::domains::query_ir::QueryTargetKind::Relationship];
    query_ir.literal_constraints =
        vec![LiteralSpan { text: "/v1/alpha".to_string(), kind: LiteralKind::Path }];

    assert!(!query_ir_promotes_graph_evidence(&query_ir));
}
