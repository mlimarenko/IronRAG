use super::*;

#[test]
fn companion_prose_conditions_survive_bounded_context_assembly() {
    for (core, before, after) in [
        (
            "Повторный запрос допустим.",
            "Сначала дождитесь результата.",
            "После подтверждения записи повтор запрещён.",
        ),
        (
            "Requests are limited to five per hour.",
            "Obtain approval before starting.",
            "Wait for the next hour before retrying.",
        ),
    ] {
        let document_id = Uuid::now_v7();
        let revision_id = Uuid::now_v7();
        let document_index = HashMap::from([(document_id, document_row(document_id, revision_id))]);
        let mut row = chunk_row(document_id, revision_id, 3, "paragraph", core);
        let chunk_id = row.chunk_id;
        let window = format!("{before} {core} {after}");
        row.window_text = Some(window.clone());

        let mapped = map_companion_chunk(row, 0.6, &document_index, &[]).unwrap();
        let context = crate::services::query::execution::context::assemble_bounded_context(
            &[],
            &[],
            std::slice::from_ref(&mapped),
            2_048,
        );

        assert_eq!(mapped.source_text, core);
        assert_eq!(
            (mapped.chunk_id, mapped.document_id, mapped.revision_id),
            (chunk_id, document_id, revision_id)
        );
        assert_eq!(mapped.chunk_index, 3);
        assert_eq!(mapped.chunk_kind.as_deref(), Some("paragraph"));
        assert_eq!(
            mapped.score_kind,
            crate::services::query::execution::RuntimeChunkScoreKind::SourceContext
        );
        assert_eq!(mapped.score, Some(0.6));
        assert!(context.contains(core), "Missing {core}: {context}");
        for neighbor in [before, after] {
            assert!(!context.contains(neighbor), "Neighbor window leaked ({neighbor}): {context}");
        }
        assert!(context.len() <= 2_048);
    }
}

#[test]
fn companion_admission_charges_the_same_text_as_the_verifier() {
    let document_id = Uuid::now_v7();
    let revision_id = Uuid::now_v7();
    let documents = HashMap::from([(document_id, document_row(document_id, revision_id))]);
    for (kind, content, normalized) in [
        ("code_block", "# time limits\nretry_limit = 5", "time limits\nretry_limit = 5"),
        ("endpoint_block", "#[route]\npath = /api/items", "[route]\npath = /api/items"),
        ("table_row", "items | GET | /api/items", "name: items | method: GET | path: /api/items"),
    ] {
        let mut row = chunk_row(document_id, revision_id, 2, kind, content);
        row.normalized_text = normalized.into();
        let expected = super::super::super::chunk_support::chunk_answer_source_text(&row);
        let companion = map_companion_chunk(row, 1.0, &documents, &[]).unwrap();
        assert_eq!(companion.source_text, expected, "{kind}");
    }
}

#[test]
fn structural_source_profile_marker_is_recognized_without_kind() {
    let document_id = Uuid::now_v7();
    let revision_id = Uuid::now_v7();
    let document_index = HashMap::from([(document_id, document_row(document_id, revision_id))]);
    let row =
        chunk_row(document_id, revision_id, 0, "metadata_block", "[source_profile unit_count=3]");

    let mapped = map_companion_chunk(row, 1.0, &document_index, &[]).unwrap();

    assert_eq!(mapped.chunk_kind.as_deref(), Some("source_profile"));
    assert_eq!(mapped.excerpt, "[source_profile unit_count=3]");
}

#[test]
fn map_companion_chunk_preserves_paths_lost_from_window_text() {
    let document_id = Uuid::now_v7();
    let revision_id = Uuid::now_v7();
    let document_index = HashMap::from([(document_id, document_row(document_id, revision_id))]);
    let mut row = chunk_row(
        document_id,
        revision_id,
        1,
        "code_block",
        "sample-install alpha-connector\n\
         sample-configure alpha-connector\n\
         module configuration: /opt/alpha/modules/connector/connector.conf",
    );
    row.window_text = Some(
        "sample-install alpha-connector\n\
         sample-configure alpha-connector\n\
         module configuration:"
            .to_string(),
    );

    let mapped = map_companion_chunk(row, 1.0, &document_index, &[]).unwrap();

    assert!(mapped.source_text.contains("/opt/alpha/modules/connector/connector.conf"));
    assert!(mapped.excerpt.contains("/opt/alpha/modules/connector/connector.conf"));
}

#[test]
fn map_companion_chunk_keeps_own_structured_literals_without_neighbor_window() {
    let document_id = Uuid::now_v7();
    let revision_id = Uuid::now_v7();
    let document_index = HashMap::from([(document_id, document_row(document_id, revision_id))]);
    let mut row = chunk_row(
        document_id,
        revision_id,
        2,
        "paragraph",
        "[Main]\nalphaMode = strict\nconfiguration path: /etc/sample/service.conf",
    );
    row.window_text = Some(
        "Run the reload command after editing the configuration:\n\
         samplectl reload alpha-plugin --config /etc/sample/service.conf"
            .to_string(),
    );

    let mapped = map_companion_chunk(row, 1.0, &document_index, &[]).unwrap();

    assert!(mapped.source_text.contains("[Main]"));
    assert!(mapped.source_text.contains("alphaMode = strict"));
    assert!(!mapped.source_text.contains("samplectl reload alpha-plugin"));
    assert!(mapped.excerpt.contains("[Main]"));
    assert!(mapped.excerpt.contains("alphaMode = strict"));
    assert!(!mapped.excerpt.contains("samplectl reload alpha-plugin"));
}

#[test]
fn neighbor_companion_does_not_sort_above_anchor() {
    let document_id = Uuid::now_v7();
    let revision_id = Uuid::now_v7();
    let mut chunks = vec![RuntimeMatchedChunk {
        score_kind: crate::services::query::execution::RuntimeChunkScoreKind::Relevance,
        score: Some(42.0),
        ..runtime_chunk(document_id, revision_id, 10)
    }];
    let neighbor = RuntimeMatchedChunk {
        score_kind: crate::services::query::execution::RuntimeChunkScoreKind::Relevance,
        score: Some(source_context_neighbor_score(42.0, 1.0, 11)),
        ..runtime_chunk(document_id, revision_id, 11)
    };

    apply_structured_source_companions(
        &mut chunks,
        vec![StructuredSourceCompanion {
            chunk: neighbor,
            kind: StructuredSourceCompanionKind::Neighbor,
        }],
    );

    assert_eq!(chunks[0].chunk_index, 10);
    assert_eq!(chunks[1].chunk_index, 11);
}

#[test]
fn companions_promote_profile_and_dedupe_neighbor() {
    let document_id = Uuid::now_v7();
    let revision_id = Uuid::now_v7();
    let existing = runtime_chunk(document_id, revision_id, 10);
    let duplicate_neighbor = RuntimeMatchedChunk {
        score_kind: crate::services::query::execution::RuntimeChunkScoreKind::Relevance,
        score: Some(2.0),
        excerpt: "expanded unit 10".to_string(),
        source_text: "expanded unit 10".to_string(),
        ..existing.clone()
    };
    let profile = companion_chunk(document_id, revision_id, 0, "source_profile", 3.0);
    let mut chunks = vec![existing.clone()];

    let diagnostics = apply_structured_source_companions(
        &mut chunks,
        vec![
            StructuredSourceCompanion {
                chunk: profile.clone(),
                kind: StructuredSourceCompanionKind::SourceProfile,
            },
            StructuredSourceCompanion {
                chunk: duplicate_neighbor,
                kind: StructuredSourceCompanionKind::Neighbor,
            },
        ],
    );

    assert_eq!(diagnostics.source_profile_count, 1);
    assert_eq!(diagnostics.neighbor_count, 1);
    assert_eq!(chunks.len(), 2);
    assert_eq!(chunks[0].chunk_kind.as_deref(), Some("source_profile"));
    let expanded = chunks.iter().find(|chunk| chunk.chunk_id == existing.chunk_id).unwrap();
    assert_eq!(expanded.excerpt, "expanded unit 10");
}

#[test]
fn inventory_profile_score_can_outrank_generic_context() {
    let document_id = Uuid::now_v7();
    let revision_id = Uuid::now_v7();
    let unrelated_document_id = Uuid::now_v7();
    let mut chunks = vec![
        RuntimeMatchedChunk {
            score_kind: crate::services::query::execution::RuntimeChunkScoreKind::Relevance,
            score: Some(20.0),
            ..runtime_chunk(document_id, revision_id, 12)
        },
        RuntimeMatchedChunk {
            score_kind: crate::services::query::execution::RuntimeChunkScoreKind::Relevance,
            score: Some(22.0),
            ..runtime_chunk(unrelated_document_id, revision_id, 7)
        },
    ];
    let profile = companion_chunk(
        document_id,
        revision_id,
        0,
        "source_profile",
        structured_inventory_source_profile_score(20.0, 0),
    );

    apply_structured_source_companions(
        &mut chunks,
        vec![StructuredSourceCompanion {
            chunk: profile,
            kind: StructuredSourceCompanionKind::SourceProfile,
        }],
    );

    assert_eq!(chunks[0].chunk_kind.as_deref(), Some("source_profile"));
    assert_eq!(chunks[0].document_id, document_id);
}

#[test]
fn inventory_profile_score_caps_artificial_anchor_scores() {
    let capped = structured_inventory_source_profile_score(1_000_000.0, 0);

    assert!(capped < 100.0);
    assert_eq!(
        capped,
        SOURCE_CONTEXT_PROFILE_ANCHOR_SCORE_CAP + SOURCE_CONTEXT_STRUCTURED_PROFILE_SCORE_BONUS
    );
}

#[test]
fn companions_enrich_duplicate_chunks_with_missing_paths() {
    let document_id = Uuid::now_v7();
    let revision_id = Uuid::now_v7();
    let existing = RuntimeMatchedChunk {
        score: Some(20.0),
        source_text: "install alpha-connector and configure the module".to_string(),
        excerpt: "install alpha-connector".to_string(),
        ..runtime_chunk(document_id, revision_id, 10)
    };
    let enriched = RuntimeMatchedChunk {
        score: Some(10.0),
        source_text:
            "install alpha-connector and configure /opt/alpha/modules/connector/connector.conf"
                .to_string(),
        excerpt: "configure /opt/alpha/modules/connector/connector.conf".to_string(),
        ..existing.clone()
    };
    let mut chunks = vec![existing.clone()];

    apply_structured_source_companions(
        &mut chunks,
        vec![StructuredSourceCompanion {
            chunk: enriched,
            kind: StructuredSourceCompanionKind::Neighbor,
        }],
    );

    assert_eq!(chunks.len(), 1);
    assert_eq!(chunks[0].score, Some(20.0));
    assert!(chunks[0].source_text.contains("/opt/alpha/modules/connector/connector.conf"));
    assert!(chunks[0].excerpt.contains("/opt/alpha/modules/connector/connector.conf"));
}

#[test]
fn map_companion_chunk_rejects_stale_and_missing_heads() {
    let document_id = Uuid::now_v7();
    let stale_revision_id = Uuid::now_v7();
    let mut orphan = document_row(document_id, Uuid::now_v7());
    let row = chunk_row(
        document_id,
        stale_revision_id,
        0,
        "source_profile",
        "[source_profile unit_count=3]",
    );

    let current = HashMap::from([(document_id, orphan.clone())]);
    assert!(map_companion_chunk(row.clone(), 1.0, &current, &[]).is_none());
    orphan.active_revision_id = None;
    orphan.readable_revision_id = None;
    assert!(map_companion_chunk(row, 1.0, &HashMap::from([(document_id, orphan)]), &[]).is_none());
}
