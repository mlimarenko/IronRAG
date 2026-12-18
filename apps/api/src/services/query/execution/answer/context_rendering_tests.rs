use super::test_support::*;
use super::*;
use crate::domains::query_ir::{EntityMention, LiteralSpan};

fn code_chunks(label: &str) -> impl Fn(i32, &str) -> RuntimeMatchedChunk + '_ {
    let document = Uuid::now_v7();
    let revision = Uuid::now_v7();
    move |index, text| {
        let mut chunk = evidence_chunk(index, Some("code_block"), text);
        chunk.document_id = document;
        chunk.revision_id = revision;
        chunk.document_label = label.into();
        chunk
    }
}

#[test]
fn named_member_keeps_its_inputs_and_results_instead_of_sibling_returns() {
    let mut ir = QueryIR::test_with_act_scope(QueryAct::Describe, QueryScope::SingleDocument);
    ir.target_entities = vec![
        EntityMention { label: "orders resolver".into(), role: EntityRole::Subject },
        EntityMention { label: "offset".into(), role: EntityRole::Object },
        EntityMention { label: "hasMore".into(), role: EntityRole::Object },
        EntityMention { label: "hasPrior".into(), role: EntityRole::Object },
    ];
    ir.literal_constraints = vec![
        LiteralSpan { text: "api.ts".into(), kind: LiteralKind::Path },
        LiteralSpan { text: "hasMore".into(), kind: LiteralKind::Identifier },
        LiteralSpan { text: "hasPrior".into(), kind: LiteralKind::Identifier },
    ];
    let code = code_chunks("api.ts");
    let chunks = [
        code(
            9,
            "return { hasMore: page.hasMore, hasPrior: page.hasPrior, offset: page.offset };\n},",
        ),
        code(
            2,
            "users: async () => {\nreturn { hasMore: user.hasMore, hasPrior: user.hasPrior, offset: user.offset };\n},",
        ),
        code(
            5,
            "orders: async (page: number) => {\nconst offset = page * 10;\nconst total = await count();",
        ),
        code(6, "return { hasMore: offset + 10 < total, hasPrior: offset > 0 };\n},"),
    ];
    let render = |chunks: &[_]| {
        render_primary_chunk_section(
            "In api.ts how does the orders resolver compute offset, hasMore and hasPrior?",
            &ir,
            chunks,
            false,
        )
    };
    let section = render(&chunks);
    assert!(
        section.contains("offset = page * 10") && section.contains("offset + 10 < total"),
        "{section}"
    );
    assert_eq!(section.matches("[EVIDENCE_CHUNK ").count(), 2);
    let mut unrelated = chunks;
    unrelated[3].revision_id = Uuid::now_v7();
    assert!(!render(&unrelated).contains("offset = page * 10"));
    unrelated[3] = code(6, "return {};\n},\nitems: () => ({hasMore: false, hasPrior: false}),");
    assert!(!render(&unrelated).contains("offset = page * 10"));
}

#[test]
fn named_function_needs_a_matching_continuation_not_just_an_adjacent_chunk() {
    let mut ir = QueryIR::test_with_act_scope(QueryAct::RetrieveValue, QueryScope::SingleDocument);
    ir.target_entities = vec![
        EntityMention { label: "loadBatch".into(), role: EntityRole::Subject },
        EntityMention { label: "retry delay".into(), role: EntityRole::Object },
    ];
    ir.literal_constraints = vec![
        LiteralSpan { text: "client.txt".into(), kind: LiteralKind::Path },
        LiteralSpan { text: "loadBatch".into(), kind: LiteralKind::Identifier },
    ];
    let code = code_chunks("client.txt");
    let mut chunks = [
        code(9, "const result = loadBatch();"),
        code(2, "function loadBatch<T>() {\nconst retry = 2;"),
        code(3, "const wait = 100 * retry;"),
        code(4, "return wait;\n}"),
    ];
    let render = |chunks: &[_]| {
        render_primary_chunk_section(
            "In client.txt what is the retry delay for loadBatch?",
            &ir,
            chunks,
            false,
        )
    };
    let section = render(&chunks);
    assert!(section.contains("function loadBatch") && section.contains("100 * retry"));
    assert!(!section.contains("const result") && !section.contains("return wait;"));
    chunks[2] = code(3, "const wait = 500;");
    assert!(render(&chunks).contains("const result"));
}

#[test]
fn code_lookup_keeps_the_admitted_continuation_of_a_split_definition() {
    let mut ir = QueryIR::test_with_act_scope(QueryAct::RetrieveValue, QueryScope::SingleDocument);
    ir.target_entities =
        vec![EntityMention { label: "build_report".into(), role: EntityRole::Subject }];
    ir.literal_constraints =
        vec![LiteralSpan { text: "build_report".into(), kind: LiteralKind::Identifier }];
    let code = code_chunks("report.py");
    let anchor = code(
        5,
        "async def build_report(\n\nsource: str,\n\nseparator: str = \")\",\n\n) -> dict:\n\n\"\"\"Collect report fields.",
    );
    let call = code(12, "value = await build_report(\n\nsource,\n\n)");
    let mut other = code(6, "return unrelated_revision");
    other.revision_id = Uuid::now_v7();
    let mut chunks =
        vec![call, anchor.clone(), other, code(13, "after_call()"), code(7, "after_gap()")];
    let render = |chunks: &[_]| {
        render_primary_chunk_section("Which fields does build_report return?", &ir, chunks, false)
    };
    let before = render(&chunks);
    assert!(before.contains("async def build_report"));
    assert!(!before.contains("unrelated_revision") && !before.contains("after_gap"));
    chunks.push(code(6, "\"\"\"\n\nreturn {\"count\": count, \"elapsed\": elapsed}"));
    let section = render(&chunks);
    assert!(section.contains("async def build_report"));
    assert!(section.contains("\"count\": count") && section.contains("\"elapsed\": elapsed"));
    assert!(!section.contains("unrelated_revision") && !section.contains("after_call"));
    assert_eq!(section.matches("[EVIDENCE_CHUNK ").count(), 2);
    let mut named = ir.clone();
    named
        .literal_constraints
        .push(LiteralSpan { text: "report.py".into(), kind: LiteralKind::Path });
    let named_section = render_primary_chunk_section(
        "In report.py which fields does build_report return?",
        &named,
        &chunks,
        false,
    );
    assert!(named_section.contains("\"elapsed\": elapsed"));
    assert!(!named_section.contains("value = await build_report"));

    chunks[1].source_text.push_str("\"\"\"\n\nreturn {}");
    chunks[1].excerpt = chunks[1].source_text.clone();
    let complete = render(&chunks);
    assert!(complete.contains("value = await build_report"));
    assert!(!complete.contains("\"elapsed\": elapsed"));
}

#[test]
fn render_primary_chunk_section_surfaces_setup_install_anchor_in_full() {
    let mut anchor = evidence_chunk(
        1,
        Some("paragraph"),
        "Module configuration\nsample-runner --install sample-link\nSettings are defined in the file /opt/alpha/connector/connector.conf",
    );
    anchor.document_label = "Sample Subject admin guide".to_string();
    anchor.score = Some(1.0);
    let mut dense_filler = evidence_chunk(
        2,
        Some("paragraph"),
        "Parameters: staticWidgetId credentialToken connectorPrimaryId currency widgetLifetime",
    );
    dense_filler.document_label = "Sample Subject admin guide".to_string();
    dense_filler.score = Some(9_999.0);
    let chunks = vec![dense_filler, anchor];

    let section = render_primary_chunk_section(
        "how to install and configure Sample Subject",
        &configure_how_focus_ir("Sample Subject"),
        &chunks,
        false,
    );

    assert!(section.contains("Setup install anchor"), "anchor section must be rendered");
    assert!(
        section.contains("sample-runner --install sample-link"),
        "install command must be present verbatim"
    );
}

#[test]
fn render_primary_chunk_section_skips_anchor_without_document_focus() {
    let mut anchor = evidence_chunk(
        1,
        Some("paragraph"),
        "sample-runner --install sample-link\nfile /opt/alpha/connector/connector.conf",
    );
    anchor.document_label = "Sample Subject admin guide".to_string();
    let chunks = vec![anchor];
    let mut query_ir = configure_how_focus_ir("Sample Subject");
    query_ir.document_focus = None;

    let section = render_primary_chunk_section(
        "how to install and configure Sample Subject",
        &query_ir,
        &chunks,
        false,
    );

    assert!(!section.contains("Setup install anchor"));
}

#[test]
fn render_primary_chunk_section_surfaces_setup_anchor_for_typed_setup_ir() {
    let mut anchor = evidence_chunk(
        1,
        Some("paragraph"),
        "Module configuration\nsample-runner --install sample-link\nSettings are defined in the file /opt/alpha/connector/connector.conf",
    );
    anchor.document_label = "Sample Subject admin guide".to_string();
    anchor.score = Some(1.0);
    let mut query_ir = configure_how_focus_ir("Sample Subject");
    query_ir.act = QueryAct::ConfigureHow;
    query_ir.confidence = 0.25;
    query_ir.target_types = vec![QueryTargetKind::ConfigurationFile, QueryTargetKind::ConfigKey];
    query_ir.target_entities = vec![crate::domains::query_ir::EntityMention {
        label: "Sample Subject".to_string(),
        role: crate::domains::query_ir::EntityRole::Subject,
    }];
    query_ir.document_focus = None;

    let section =
        render_primary_chunk_section("configure Sample Subject", &query_ir, &[anchor], false);

    assert!(section.contains("Setup install anchor"), "typed setup anchor must be rendered");
    assert!(
        section.contains("sample-runner --install sample-link"),
        "install command must remain in the prompt context"
    );
}

#[test]
fn render_primary_chunk_section_does_not_infer_setup_anchor_for_empty_ir() {
    let mut anchor = evidence_chunk(
        1,
        Some("paragraph"),
        "sample-runner --install sample-link\nfile /opt/alpha/connector/connector.conf",
    );
    anchor.document_label = "Sample Subject admin guide".to_string();
    let mut query_ir = configure_how_focus_ir("Sample Subject");
    query_ir.act = QueryAct::Describe;
    query_ir.target_types.clear();
    query_ir.target_entities.clear();
    query_ir.document_focus = None;
    query_ir.confidence = 0.2;

    let section =
        render_primary_chunk_section("configure Sample Subject", &query_ir, &[anchor], false);

    assert!(!section.contains("Setup install anchor"));
}

#[test]
fn render_primary_chunk_section_expands_typed_short_technical_rows() {
    let document_id = Uuid::now_v7();
    let revision_id = Uuid::now_v7();
    let mut query_ir = configure_how_focus_ir("Subject Alpha setup");
    query_ir.act = QueryAct::ConfigureHow;
    query_ir.confidence = 0.25;
    query_ir.target_types = vec![QueryTargetKind::ConfigurationFile, QueryTargetKind::ConfigKey];
    query_ir.target_entities = vec![crate::domains::query_ir::EntityMention {
        label: "QX".to_string(),
        role: crate::domains::query_ir::EntityRole::Subject,
    }];
    query_ir.document_focus = None;

    let mut chunks = vec![
        source_context_chunk(document_id, revision_id, 1, "QX alphaFlag = true"),
        source_context_chunk(document_id, revision_id, 2, "QX betaFlag = true"),
        source_context_chunk(document_id, revision_id, 3, "QX gammaFlag = true"),
        source_context_chunk(document_id, revision_id, 4, "QX deltaFlag = true"),
        source_context_chunk(document_id, revision_id, 5, "QX epsilonFlag = true"),
        source_context_chunk(document_id, revision_id, 6, "QX zetaFlag = true"),
        source_context_chunk(document_id, revision_id, 7, "QX etaFlag = true"),
        source_context_chunk(document_id, revision_id, 8, "QX thetaFlag = true"),
        source_context_chunk(document_id, revision_id, 9, "QX iotaFlag = true"),
        source_context_chunk(document_id, revision_id, 10, "QX kappaFlag = true"),
        source_context_chunk(document_id, revision_id, 11, "QX lambdaFlag = true"),
        source_context_chunk(document_id, revision_id, 12, "QX visibleMode = true"),
    ];
    for (rank, chunk) in chunks.iter_mut().enumerate() {
        chunk.document_label = "Subject Alpha setup".to_string();
        chunk.score = Some(100.0 - rank as f32);
    }

    let section = render_primary_chunk_section("QX settings", &query_ir, &chunks, false);

    assert!(
        section.contains("visibleMode"),
        "typed short-token structured rows below the old per-document cap must remain visible"
    );
}

#[test]
fn render_primary_chunk_section_keeps_late_setup_code_blocks() {
    let document_id = Uuid::now_v7();
    let revision_id = Uuid::now_v7();
    let mut query_ir = configure_how_focus_ir("Subject Alpha setup");
    query_ir.act = QueryAct::ConfigureHow;
    query_ir.confidence = 0.25;
    query_ir.target_types = vec![QueryTargetKind::ConfigurationFile, QueryTargetKind::ConfigKey];
    query_ir.target_entities = vec![crate::domains::query_ir::EntityMention {
        label: "QX".to_string(),
        role: crate::domains::query_ir::EntityRole::Subject,
    }];
    query_ir.document_focus = None;

    let mut chunks = (1..=21)
        .map(|index| {
            source_context_chunk(
                document_id,
                revision_id,
                index,
                &format!("QX tableFlag{index} | boolean | true"),
            )
        })
        .collect::<Vec<_>>();
    let mut late_example =
        source_context_chunk(document_id, revision_id, 22, "[UI.Component]\nvisibleMode = true");
    late_example.chunk_kind = Some("code_block".to_string());
    chunks.push(late_example);

    let section = render_primary_chunk_section("QX settings", &query_ir, &chunks, false);

    assert!(
        section.contains("visibleMode = true"),
        "late code-block assignments retained by source-context retrieval must also be rendered for the answer model"
    );
}

#[test]
fn render_primary_chunk_section_keeps_late_structured_literals_in_plain_chunks() {
    let mut chunk = evidence_chunk(
        1,
        Some("paragraph"),
        &format!(
            "{}\nlateStructuralKey = enabled\n/opt/sample/late.conf",
            (0..80)
                .map(|index| format!(
                    "background narrative line {index} about ordinary setup context"
                ))
                .collect::<Vec<_>>()
                .join("\n")
        ),
    );
    chunk.document_label = "Sample Subject guide".to_string();
    chunk.score = Some(1.0);

    let section = render_primary_chunk_section(
        "how to configure Sample Subject",
        &configure_how_focus_ir("Sample Subject"),
        &[chunk],
        false,
    );

    assert!(section.contains("lateStructuralKey = enabled"), "{section}");
    assert!(section.contains("/opt/sample/late.conf"), "{section}");
}

#[test]
fn render_primary_chunk_section_keeps_late_salient_source_lines_in_plain_chunks() {
    let mut chunk = evidence_chunk(
        1,
        Some("paragraph"),
        &format!(
            "{}\n2026-02-03: Theta marker changed from state K to state L.",
            (0..80)
                .map(|index| format!("background narrative line {index} about ordinary context"))
                .collect::<Vec<_>>()
                .join("\n")
        ),
    );
    chunk.document_label = "Sample Subject notes".to_string();
    chunk.score = Some(1.0);
    let mut query_ir = configure_how_focus_ir("Sample Subject");
    query_ir.act = QueryAct::Describe;

    let section = render_primary_chunk_section(
        "describe recent entries for Sample Subject",
        &query_ir,
        &[chunk],
        false,
    );

    assert!(section.contains("Theta marker changed from state K to state L"), "{section}");
}

#[test]
fn configure_answers_keep_more_than_two_source_context_rows_per_document() {
    let document_id = Uuid::now_v7();
    let revision_id = Uuid::now_v7();
    let chunks = vec![
        source_context_chunk(
            document_id,
            revision_id,
            1,
            "Install package alpha-connector and edit /opt/alpha/connector.conf.",
        ),
        source_context_chunk(document_id, revision_id, 2, "| apiUrl | string | Service URL |"),
        source_context_chunk(
            document_id,
            revision_id,
            3,
            "| retryTimeout | integer | Response timeout | Default 10 |",
        ),
        source_context_chunk(
            document_id,
            revision_id,
            4,
            "| partnerId | string | Registered partner identifier |",
        ),
        source_context_chunk(
            document_id,
            revision_id,
            5,
            "| credentialToken | string | Shared authorization secret |",
        ),
    ];

    let section = render_primary_chunk_section(
        "How do I configure Subject Alpha parameters?",
        &configure_how_ir(),
        &chunks,
        false,
    );

    assert!(section.contains("apiUrl"));
    assert!(section.contains("retryTimeout"));
    assert!(section.contains("partnerId"));
    assert!(section.contains("credentialToken"));
}

#[test]
fn structured_source_unit_evidence_uses_extended_context() {
    let late_marker = "late-marker-structural-unit";
    let source_text = format!("[unit_id=a] {} {late_marker}", "content ".repeat(120));
    let chunk = evidence_chunk(7, Some(super::super::SOURCE_UNIT_CHUNK_KIND), &source_text);

    let lines = render_evidence_chunk_lines(&[&chunk], &[], "sampled");

    assert_eq!(lines.len(), 1);
    assert!(lines[0].contains("scope=source_unit"));
    assert!(lines[0].contains(late_marker));
}

#[test]
fn both_answer_contexts_keep_adjacent_entries_when_the_whole_chunk_fits() {
    use crate::services::query::execution::context::assemble_bounded_context;

    let entries = "Color matching – suggest the nearest shade\nPattern recognition";
    let text = format!("Source: https://example.org/catalog\n\n{entries}\n\nNotes: see appendix");
    let mut chunk = evidence_chunk(2, Some("paragraph"), &text);
    chunk.score_kind = RuntimeChunkScoreKind::SourceContext;
    chunk.excerpt = "Color matching".into();
    let chunks = [chunk];
    let initial = assemble_bounded_context(&[], &[], &chunks, 4_000);
    let primary = render_primary_chunk_section(
        "What comes after color matching?",
        &QueryIR::test_with_act_scope(QueryAct::RetrieveValue, QueryScope::SingleDocument),
        &chunks,
        false,
    );
    assert!(initial.contains(&text) && primary.contains(&text), "{initial}\n{primary}");
}

#[test]
fn ordinary_evidence_chunks_remain_excerpt_bounded() {
    let late_marker = "late ordinary evidence marker";
    let source_text = format!("{} {late_marker}", "content ".repeat(120));
    let chunk = evidence_chunk(7, None, &source_text);

    let lines = render_evidence_chunk_lines(&[&chunk], &[], "sampled");

    assert_eq!(lines.len(), 1);
    assert!(lines[0].contains("scope=excerpt"));
    assert!(!lines[0].contains(late_marker));
}

#[test]
fn compare_context_reserves_a_structural_declaration_for_each_named_document() {
    let first_document_id = Uuid::now_v7();
    let second_document_id = Uuid::now_v7();
    let mut chunks = Vec::new();
    for (document_id, label, declaration) in [
        (
            first_document_id,
            "alpha_state_engine.rs",
            "enum AlphaFault {\n    InvalidTransition,\n}",
        ),
        (second_document_id, "beta_data_flow.py", "class BetaFault(Exception):\n    pass"),
    ] {
        for index in 0..2 {
            let mut filler = evidence_chunk(
                index,
                Some("paragraph"),
                "error handling patterns types comparison_timeout = 30 comparison_retries = 4",
            );
            filler.document_id = document_id;
            filler.document_label = label.to_string();
            filler.score = Some(100.0 - index as f32);
            chunks.push(filler);
        }
        let mut declaration_chunk = evidence_chunk(3, Some("code_block"), declaration);
        declaration_chunk.document_id = document_id;
        declaration_chunk.document_label = label.to_string();
        declaration_chunk.score = Some(1.0);
        chunks.push(declaration_chunk);
    }
    let mut query_ir = configure_how_ir();
    query_ir.act = QueryAct::Compare;
    query_ir.scope = QueryScope::MultiDocument;
    query_ir.target_entities = vec![
        crate::domains::query_ir::EntityMention {
            label: "Alpha State Engine".to_string(),
            role: crate::domains::query_ir::EntityRole::Subject,
        },
        crate::domains::query_ir::EntityMention {
            label: "Beta Data Flow".to_string(),
            role: crate::domains::query_ir::EntityRole::Object,
        },
    ];
    query_ir.comparison = Some(crate::domains::query_ir::ComparisonSpec {
        a: Some("Alpha State Engine".to_string()),
        b: Some("Beta Data Flow".to_string()),
        dimension: "error types".to_string(),
    });

    let section = render_primary_chunk_section(
        "Compare Alpha State Engine and Beta Data Flow error types.",
        &query_ir,
        &chunks,
        false,
    );

    assert!(section.contains("enum AlphaFault"), "{section}");
    assert!(section.contains("class BetaFault"), "{section}");
}
