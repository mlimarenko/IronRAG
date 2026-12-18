use super::*;

#[test]
fn probe_hits_respect_the_exclusive_event_endpoint_before_truncation() {
    use crate::domains::query_ir::TemporalConstraint;

    let mut ir = sample_ir_with_act(QueryAct::Compare, 0.8, None);
    ir.temporal_constraints.push(TemporalConstraint {
        surface: "2026-03".into(),
        start: Some("2026-03-01T00:00:00Z".into()),
        end: None,
    });
    let probe = |ir: &QueryIR| context_probes::probe_query(Uuid::nil(), ir, "OrderState", 1);
    let partial = probe(&ir);
    assert_eq!((partial.temporal_start, partial.temporal_end), (None, None));

    ir.temporal_constraints[0].end = Some("2026-04-01T00:00:00Z".into());
    let march = probe(&ir);
    assert_eq!(march.temporal_start, ir.resolved_temporal_bounds().0);
    assert_eq!(march.temporal_end, Some("2026-03-31T23:59:59.999999Z".parse().unwrap()));

    ir.temporal_constraints[0].end = Some("2026-04-01T00:00:00.0000001Z".into());
    assert_eq!(probe(&ir).temporal_end, Some("2026-04-01T00:00:00Z".parse().unwrap()));
}

#[test]
fn technical_focus_probe_terms_prefer_structural_identifiers() {
    let mut ir = sample_ir_with_act(QueryAct::Describe, 0.8, None);
    ir.target_entities = vec![
        EntityMention { label: "OrderStateMachine".to_string(), role: EntityRole::Subject },
        EntityMention { label: "TransitionHooks".to_string(), role: EntityRole::Object },
    ];
    ir.literal_constraints =
        vec![LiteralSpan { text: "APP_DATABASE_URL".to_string(), kind: LiteralKind::Identifier }];

    let terms = super::collect_technical_focus_probe_terms(&ir);

    assert!(terms.iter().any(|term| term == "APP_DATABASE_URL"));
    assert!(terms.iter().any(|term| term == "OrderStateMachine"));
    assert!(terms.iter().any(|term| term == "TransitionHooks"));
    assert!(!terms.iter().any(|term| term == "SAMPLE_LIMIT"));
    assert!(terms.len() <= super::TECHNICAL_FOCUS_PROBE_TERM_LIMIT);
}

#[test]
fn technical_focus_probe_terms_ignore_untyped_raw_question_anchors() {
    let mut ir = sample_ir_with_act(QueryAct::Describe, 0.8, None);
    ir.target_entities.clear();

    let terms = super::collect_technical_focus_probe_terms(&ir);

    assert!(terms.is_empty());
}

#[test]
fn technical_focus_literal_inventory_preserves_exact_identifiers() {
    let mut seen = std::collections::HashSet::new();
    let focus =
        vec!["error".to_string(), "sample".to_string(), "cpu".to_string(), "circuit".to_string()];

    let literals = super::extract_focus_aligned_structural_literals(
        "pub enum OrderError { InvalidTransition } class CircuitBreaker: pass SAMPLE_LIMIT_REQUESTS aws_cloudwatch_metric_alarm.cpu",
        &focus,
        &mut seen,
        8,
    );

    assert!(literals.iter().any(|literal| literal == "OrderError"));
    assert!(literals.iter().any(|literal| literal == "CircuitBreaker"));
    assert!(literals.iter().any(|literal| literal == "SAMPLE_LIMIT_REQUESTS"));
    assert!(literals.iter().any(|literal| literal == "aws_cloudwatch_metric_alarm.cpu"));
}

#[test]
fn focus_inventory_only_deduplicates_rendered_literals_in_the_same_source() {
    let mut first = test_support::procedure_chunk("Routes", "API_LIMIT api_limit API_LIMIT");
    first.excerpt = "API_LIM...".into();
    let other = test_support::procedure_chunk("Routes", "API_LIMIT");
    let mut revision = other.clone();
    revision.revision_id = Uuid::new_v4();
    let context = context_probes::render_technical_focus_literal_inventory(
        &[first.clone(), first, other, revision],
        &["limit".into(), "api_lim".into()],
    );
    assert_eq!(context.matches("`API_LIMIT`").count(), 3, "{context}");
    assert_eq!(context.matches("`api_limit`").count(), 1, "{context}");
    assert!(!context.contains("API_LIM."), "{context}");
    assert!(!context.contains("`API_LIM`"), "{context}");
}

#[test]
fn structural_literal_camel_case_detection_requires_lower_to_upper_transition() {
    assert!(super::token_has_internal_uppercase("sampleValue"));
    assert!(!super::token_has_internal_uppercase("SAMPLE"));
    assert!(!super::token_has_internal_uppercase("Title"));
}
