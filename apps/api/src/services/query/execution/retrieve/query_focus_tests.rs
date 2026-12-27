use super::test_prelude::*;
use crate::domains::query_ir::{EvidenceNeed, TemporalConstraint};

#[test]
fn temporal_prefixes_cross_the_utc_year_and_stop_at_the_exclusive_end() {
    use super::query_focus::temporal_bound_prefixes;

    let start = "2026-01-01T01:00:00+02:00".parse().unwrap();
    let end = "2026-03-01T00:00:00Z".parse().unwrap();
    assert_eq!(
        temporal_bound_prefixes(start, Some(end)),
        ["2025-12", "2026-01", "2026-02", "2025-12-31"]
    );
    let far = "2099-12-31T23:59:59Z".parse().unwrap();
    assert_eq!(
        temporal_bound_prefixes(start, Some(far)),
        ["2025", "2025-12", "2026-01", "2026-02", "2026-03", "2026-04", "2026-05", "2026-06"]
    );
}

#[test]
fn typed_evidence_need_puts_temporal_anchor_ahead_of_document_focus_compounds() {
    let mut ir = QueryIR::test_with_act_scope(QueryAct::ConfigureHow, QueryScope::SingleDocument);
    ir.document_focus = Some(DocumentHint { hint: "Needle Manual".to_string() });
    ir.target_entities =
        vec![EntityMention { label: "connector".to_string(), role: EntityRole::Subject }];
    ir.temporal_constraints = vec![TemporalConstraint {
        surface: "2026-03-27".to_string(),
        start: Some("2026-03-27T00:00:00Z".to_string()),
        end: Some("2026-03-28T00:00:00Z".to_string()),
    }];
    ir.evidence_need = EvidenceNeed::Completion;

    let focus_queries = query_ir_lexical_focus_queries(&ir);

    assert!(focus_queries.len() <= 6);
    assert_eq!(focus_queries.first().map(String::as_str), Some("2026-03-27"));
    let compound_position = focus_queries
        .iter()
        .position(|query| query == "Needle Manual connector")
        .expect("document-focus compound must stay inside the bounded budget");
    assert!(compound_position > 0);
}

#[test]
fn untyped_evidence_need_keeps_document_focus_order() {
    let mut ir = QueryIR::test_with_act_scope(QueryAct::ConfigureHow, QueryScope::SingleDocument);
    ir.document_focus = Some(DocumentHint { hint: "Needle Manual".to_string() });
    ir.target_entities =
        vec![EntityMention { label: "connector".to_string(), role: EntityRole::Subject }];
    ir.temporal_constraints = vec![TemporalConstraint {
        surface: "2026-03-27".to_string(),
        start: Some("2026-03-27T00:00:00Z".to_string()),
        end: Some("2026-03-28T00:00:00Z".to_string()),
    }];
    ir.evidence_need = EvidenceNeed::None;

    let focus_queries = query_ir_lexical_focus_queries(&ir);

    assert_ne!(focus_queries.first().map(String::as_str), Some("2026-03-27"));
    let compound_position = focus_queries
        .iter()
        .position(|query| query == "Needle Manual connector")
        .expect("document-focus compound must be generated");
    let temporal_position = focus_queries
        .iter()
        .position(|query| query == "2026-03-27")
        .expect("temporal anchor stays inside the bounded budget");
    assert!(compound_position < temporal_position);
}

#[test]
fn query_ir_focus_ignores_weak_document_focus_when_typed_focus_exists() {
    let mut ir = release_query_ir(None, Some("Needle Server"));
    ir.document_focus = Some(DocumentHint { hint: "Neighbor Document".to_string() });

    let focus_queries = query_ir_lexical_focus_queries(&ir);
    let search_queries = query_ir_focus_search_queries(
        "broad question mentioning Neighbor Document",
        &focus_queries,
    );

    assert!(focus_queries.contains(&"Needle Server".to_string()));
    assert!(!focus_queries.contains(&"Neighbor Document".to_string()));
    assert_eq!(search_queries, vec!["Needle Server".to_string()]);
}

#[test]
fn configure_focus_queries_do_not_inject_low_idf_configuration_markers() {
    let mut ir = release_query_ir(None, None);
    ir.act = QueryAct::ConfigureHow;
    ir.scope = QueryScope::SingleDocument;
    ir.document_focus = Some(DocumentHint { hint: "Payment Gateway".to_string() });
    ir.target_types = vec![crate::domains::query_ir::QueryTargetKind::Procedure];
    ir.target_entities =
        vec![EntityMention { label: "settlement connector".to_string(), role: EntityRole::Object }];

    let focus_queries = query_ir_lexical_focus_queries(&ir);

    assert!(focus_queries.contains(&"settlement connector".to_string()));
    assert!(focus_queries.contains(&"Payment Gateway".to_string()));
    assert!(!focus_queries.contains(&"http".to_string()));
    assert!(!focus_queries.contains(&"settlement connector http".to_string()));
    assert!(!focus_queries.contains(&"settlement connector .conf".to_string()));
}

#[test]
fn lexical_queries_preserve_ambiguous_alphanumeric_prefixes() {
    let plan = build_query_plan("Q16. Which ports should a terminal use?", None, None, None);
    let queries =
        build_lexical_queries("Q16. Which ports should a terminal use?", &plan, &[], None);

    assert_eq!(
        queries.first().map(String::as_str),
        Some("Q16. Which ports should a terminal use?")
    );
    assert!(queries.iter().any(|query| query.split_whitespace().any(|term| term == "Q16.")));
    assert!(plan.keywords.contains(&"q16".to_string()));
}

#[test]
fn entity_bio_filter_keeps_authoritative_graph_evidence_without_label_substring() {
    let evidence = runtime_chunk("configuration facts only", entity_bio_chunk_score(0));
    let lexical_false_positive = runtime_chunk("forest inventory", entity_bio_chunk_score(1));
    let retained = retain_entity_bio_candidates(
        vec![evidence.clone(), lexical_false_positive],
        &HashSet::from([evidence.chunk_id]),
        &["foster".to_string()],
    );

    assert_eq!(retained.len(), 1);
    assert_eq!(retained[0].chunk_id, evidence.chunk_id);
}

#[test]
fn entity_bio_filter_still_rejects_lexical_false_positive_without_label() {
    let lexical_false_positive = runtime_chunk("forest inventory", entity_bio_chunk_score(0));
    let retained = retain_entity_bio_candidates(
        vec![lexical_false_positive],
        &HashSet::new(),
        &["foster".to_string()],
    );

    assert!(retained.is_empty());
}

#[test]
fn document_identity_scores_stay_above_identity_floor_and_preserve_order() {
    let first = document_identity_chunk_score(0, 0);
    let second = document_identity_chunk_score(0, 1);
    let next_document = document_identity_chunk_score(1, 0);

    assert!(first >= DOCUMENT_IDENTITY_SCORE_FLOOR);
    assert!(first > second);
    assert!(second > next_document);
}
