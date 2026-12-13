use super::{
    ProviderUsageSemantics, configured_provider_usage_semantics, derived_cost_coverage,
    execution_cost_has_observation, execution_cost_rollup_error_is_retryable, measured_scope_cost,
    normalize_token_usage, parse_service_tier_multipliers, provider_usage_semantics_for_payload,
    service_tier_multiplier,
};
use crate::domains::ai::ModelPricing;
use crate::domains::{billing::CostCoverageStatus, provider_profiles::ProviderUsagePolicy};
use crate::interfaces::http::router_support::ApiError;
use rust_decimal::Decimal;

fn quantity_for(usage: &super::NormalizedTokenUsage, usage_kind: &str) -> Option<Decimal> {
    usage
        .rows(uuid::Uuid::nil())
        .into_iter()
        .find(|row| row.usage_kind == usage_kind)
        .map(|row| row.quantity)
}

fn billing_unit_for<'a>(
    usage: &'a super::NormalizedTokenUsage,
    usage_kind: &str,
) -> Option<&'a str> {
    usage
        .rows(uuid::Uuid::nil())
        .into_iter()
        .find(|row| row.usage_kind == usage_kind)
        .map(|row| row.billing_unit)
}

#[test]
fn cached_subset_is_subtracted_from_total_input_before_pricing() {
    let usage = normalize_token_usage(
        &serde_json::json!({
            "prompt_tokens": 1000,
            "completion_tokens": 100,
            "prompt_tokens_details": {"cached_tokens": 400}
        }),
        ProviderUsageSemantics::CachedSubsetOfInput,
    );

    assert_eq!(quantity_for(&usage, "prompt_tokens"), Some(Decimal::from(600)));
    assert_eq!(quantity_for(&usage, "cached_input_tokens"), Some(Decimal::from(400)));
    assert_eq!(quantity_for(&usage, "completion_tokens"), Some(Decimal::from(100)));
    assert_eq!(usage.context_input_tokens, Some(Decimal::from(1000)));
    assert!(!usage.cached_input_was_clamped);
}

#[test]
fn disjoint_cache_read_and_creation_counters_are_preserved() {
    let usage = normalize_token_usage(
        &serde_json::json!({
            "input_tokens": 600,
            "output_tokens": 100,
            "cache_creation_input_tokens": 200,
            "cache_read_input_tokens": 400
        }),
        ProviderUsageSemantics::DisjointCacheCounters,
    );

    assert_eq!(quantity_for(&usage, "prompt_tokens"), Some(Decimal::from(600)));
    assert_eq!(quantity_for(&usage, "cache_creation_input_tokens"), Some(Decimal::from(200)));
    assert_eq!(
        billing_unit_for(&usage, "cache_creation_input_tokens"),
        Some("per_1m_cache_write_input_tokens")
    );
    assert_eq!(quantity_for(&usage, "cached_input_tokens"), Some(Decimal::from(400)));
    assert_eq!(quantity_for(&usage, "completion_tokens"), Some(Decimal::from(100)));
    assert_eq!(usage.context_input_tokens, Some(Decimal::from(1200)));
}

#[test]
fn nested_writes_are_not_billed_again_as_ordinary_input() {
    for (details, kind) in [
        (serde_json::json!({"cache_write_tokens": 40}), "cache_creation_input_tokens"),
        (
            serde_json::json!({
                "cache_write_tokens": 40,
                "cache_write_tokens_details": {"ttl_30m_tokens": 15, "ttl_12h_tokens": 20}
            }),
            "cache_write_unknown_ttl_tokens",
        ),
    ] {
        let usage = normalize_token_usage(
            &serde_json::json!({"input_tokens": 100, "input_tokens_details": details}),
            ProviderUsageSemantics::CachedSubsetOfInput,
        );
        assert_eq!(quantity_for(&usage, "prompt_tokens"), Some(Decimal::from(60)));
        assert_eq!(quantity_for(&usage, kind), Some(Decimal::from(40)));
        assert_eq!(usage.rows(uuid::Uuid::nil()).len(), 2);
    }
}

#[test]
fn no_cache_usage_preserves_the_full_input_quantity() {
    let usage = normalize_token_usage(
        &serde_json::json!({"input_tokens": 750, "output_tokens": 25}),
        ProviderUsageSemantics::CachedSubsetOfInput,
    );

    assert_eq!(quantity_for(&usage, "prompt_tokens"), Some(Decimal::from(750)));
    assert_eq!(quantity_for(&usage, "cached_input_tokens"), None);
    assert_eq!(usage.context_input_tokens, Some(Decimal::from(750)));
}

#[test]
fn overreported_cached_subset_is_clamped_to_total_input() {
    let usage = normalize_token_usage(
        &serde_json::json!({
            "input_tokens": 100,
            "input_tokens_details": {"cached_tokens": 250}
        }),
        ProviderUsageSemantics::CachedSubsetOfInput,
    );

    assert_eq!(quantity_for(&usage, "prompt_tokens"), Some(Decimal::ZERO));
    assert_eq!(quantity_for(&usage, "cached_input_tokens"), Some(Decimal::from(100)));
    assert_eq!(usage.context_input_tokens, Some(Decimal::from(100)));
    assert!(usage.cached_input_was_clamped);
}

#[test]
fn explicitly_observed_zero_counters_remain_known_in_each_usage_policy() {
    for (semantics, payload, row_count) in [
        (
            ProviderUsageSemantics::CachedSubsetOfInput,
            serde_json::json!({"prompt_tokens":0,"completion_tokens":"0","prompt_tokens_details":{"cached_tokens":0}}),
            3,
        ),
        (
            ProviderUsageSemantics::AutoDetect,
            serde_json::json!({"input_tokens":"0","output_tokens":0,"input_tokens_details":{"cached_tokens":"0"}}),
            3,
        ),
        (
            ProviderUsageSemantics::DisjointCacheCounters,
            serde_json::json!({"input_tokens":0,"output_tokens":0,"cache_read_input_tokens":0,"cache_creation_input_tokens":"0"}),
            4,
        ),
    ] {
        let usage = normalize_token_usage(&payload, semantics);
        assert_eq!(quantity_for(&usage, "prompt_tokens"), Some(Decimal::ZERO));
        assert_eq!(quantity_for(&usage, "completion_tokens"), Some(Decimal::ZERO));
        assert_eq!(quantity_for(&usage, "cached_input_tokens"), Some(Decimal::ZERO));
        assert_eq!(usage.context_input_tokens, Some(Decimal::ZERO));
        assert_eq!(usage.rows(uuid::Uuid::nil()).len(), row_count);
    }
}

#[test]
fn absent_or_invalid_usage_is_not_synthesized_as_zero() {
    for semantics in [
        ProviderUsageSemantics::AutoDetect,
        ProviderUsageSemantics::CachedSubsetOfInput,
        ProviderUsageSemantics::DisjointCacheCounters,
    ] {
        for payload in [
            serde_json::json!({}),
            serde_json::json!({"input_tokens":null,"output_tokens":null}),
            serde_json::json!({"input_tokens":-1,"output_tokens":"-2"}),
            serde_json::json!({"input_tokens":0.5,"output_tokens":"invalid"}),
            serde_json::json!({"input_tokens":false,"output_tokens":[]}),
        ] {
            let usage = normalize_token_usage(&payload, semantics);
            assert!(usage.rows(uuid::Uuid::nil()).is_empty());
            assert_eq!(usage.context_input_tokens, None);
        }
    }
}

#[test]
fn known_cached_subsets_preserve_zero_remainders_and_zero_output() {
    for (cached, ordinary) in [(100, 0), (0, 100)] {
        let usage = normalize_token_usage(
            &serde_json::json!({"input_tokens":100,"output_tokens":0,"input_tokens_details":{"cached_tokens":cached}}),
            ProviderUsageSemantics::CachedSubsetOfInput,
        );
        assert_eq!(quantity_for(&usage, "prompt_tokens"), Some(Decimal::from(ordinary)));
        assert_eq!(quantity_for(&usage, "cached_input_tokens"), Some(Decimal::from(cached)));
        assert_eq!(quantity_for(&usage, "completion_tokens"), Some(Decimal::ZERO));
        assert_eq!(usage.context_input_tokens, Some(Decimal::from(100)));
        assert!(!usage.cached_input_was_clamped);
        assert_eq!(usage.rows(uuid::Uuid::nil()).len(), 3);
    }
}

#[test]
fn deepseek_cache_hit_is_the_cached_subset_of_the_reported_prompt_total() {
    let payload = serde_json::json!({
        "prompt_tokens": 1000,
        "completion_tokens": 100,
        "prompt_cache_hit_tokens": 700,
        "prompt_cache_miss_tokens": 300
    });
    let semantics =
        provider_usage_semantics_for_payload(&payload, ProviderUsageSemantics::AutoDetect);
    assert_eq!(semantics, ProviderUsageSemantics::CachedSubsetOfInput);

    let usage = normalize_token_usage(&payload, semantics);
    // The total and the hit counter determine the ordinary part; the miss
    // counter repeats it and must not be added again.
    assert_eq!(quantity_for(&usage, "prompt_tokens"), Some(Decimal::from(300)));
    assert_eq!(quantity_for(&usage, "cached_input_tokens"), Some(Decimal::from(700)));
    assert_eq!(quantity_for(&usage, "completion_tokens"), Some(Decimal::from(100)));
    assert_eq!(usage.context_input_tokens, Some(Decimal::from(1000)));
    assert!(!usage.cached_input_was_clamped);
    assert_eq!(usage.rows(uuid::Uuid::nil()).len(), 3);
}

#[test]
fn deepseek_cache_hit_and_miss_are_disjoint_input_positions_without_a_total() {
    let usage = normalize_token_usage(
        &serde_json::json!({
            "completion_tokens": 50,
            "prompt_cache_hit_tokens": 800,
            "prompt_cache_miss_tokens": 200
        }),
        ProviderUsageSemantics::CachedSubsetOfInput,
    );

    assert_eq!(quantity_for(&usage, "prompt_tokens"), Some(Decimal::from(200)));
    assert_eq!(quantity_for(&usage, "cached_input_tokens"), Some(Decimal::from(800)));
    assert_eq!(quantity_for(&usage, "completion_tokens"), Some(Decimal::from(50)));
    assert_eq!(usage.context_input_tokens, Some(Decimal::from(1000)));
    assert_eq!(usage.rows(uuid::Uuid::nil()).len(), 3);
}

#[test]
fn deepseek_explicit_zero_cache_counters_remain_known_without_a_total() {
    let usage = normalize_token_usage(
        &serde_json::json!({
            "output_tokens": 0,
            "prompt_cache_hit_tokens": 0,
            "prompt_cache_miss_tokens": "0"
        }),
        ProviderUsageSemantics::CachedSubsetOfInput,
    );

    assert_eq!(quantity_for(&usage, "prompt_tokens"), Some(Decimal::ZERO));
    assert_eq!(quantity_for(&usage, "cached_input_tokens"), Some(Decimal::ZERO));
    assert_eq!(quantity_for(&usage, "completion_tokens"), Some(Decimal::ZERO));
    assert_eq!(usage.context_input_tokens, Some(Decimal::ZERO));
    assert_eq!(usage.rows(uuid::Uuid::nil()).len(), 3);
}

#[test]
fn deepseek_cache_miss_alone_is_ordinary_input_without_an_invented_cache_counter() {
    let usage = normalize_token_usage(
        &serde_json::json!({"prompt_cache_miss_tokens": 250, "completion_tokens": 10}),
        ProviderUsageSemantics::CachedSubsetOfInput,
    );

    assert_eq!(quantity_for(&usage, "prompt_tokens"), Some(Decimal::from(250)));
    assert_eq!(quantity_for(&usage, "cached_input_tokens"), None);
    assert_eq!(quantity_for(&usage, "completion_tokens"), Some(Decimal::from(10)));
    assert_eq!(usage.context_input_tokens, Some(Decimal::from(250)));
    assert_eq!(usage.rows(uuid::Uuid::nil()).len(), 2);
}

#[test]
fn typed_policy_and_formal_payload_shape_select_usage_semantics() {
    assert_eq!(
        configured_provider_usage_semantics(ProviderUsagePolicy::DisjointCacheCounters),
        ProviderUsageSemantics::DisjointCacheCounters
    );
    assert_eq!(
        configured_provider_usage_semantics(ProviderUsagePolicy::CachedSubsetOfInput),
        ProviderUsageSemantics::CachedSubsetOfInput
    );
    assert_eq!(
        provider_usage_semantics_for_payload(
            &serde_json::json!({"prompt_tokens_details": {"cached_tokens": 1}}),
            ProviderUsageSemantics::AutoDetect,
        ),
        ProviderUsageSemantics::CachedSubsetOfInput
    );
    assert_eq!(
        provider_usage_semantics_for_payload(
            &serde_json::json!({"cache_read_input_tokens": 1}),
            ProviderUsageSemantics::AutoDetect,
        ),
        ProviderUsageSemantics::DisjointCacheCounters
    );
}

#[test]
fn provider_identity_does_not_select_usage_math() {
    assert_eq!(
        configured_provider_usage_semantics(ProviderUsagePolicy::AutoDetect),
        ProviderUsageSemantics::AutoDetect
    );
}

fn usd_pricing(input_price: i64, output_price: i64) -> ModelPricing {
    ModelPricing {
        currency_code: "USD".to_string(),
        input_price_per_1m: Decimal::from(input_price),
        cached_input_price_per_1m: Some(Decimal::from(1)),
        cache_write_input_price_per_1m: Some(Decimal::from(3)),
        output_price_per_1m: Decimal::from(output_price),
        long_context: None,
    }
}

#[test]
fn the_actual_service_tier_scales_the_billed_unit_price() {
    let pricing = usd_pricing(2, 10);
    let multipliers = parse_service_tier_multipliers(Some(&serde_json::json!({
        "flex": "0.5",
        "priority": "2"
    })))
    .expect("service tier multipliers should parse");

    let rate = pricing.unit_price("per_1m_input_tokens", None).expect("input rate");
    let standard = rate * service_tier_multiplier(&serde_json::json!({}), &multipliers);
    let default = rate
        * service_tier_multiplier(&serde_json::json!({"service_tier": "default"}), &multipliers);
    let flex =
        rate * service_tier_multiplier(&serde_json::json!({"service_tier": "flex"}), &multipliers);
    let priority = rate
        * service_tier_multiplier(&serde_json::json!({"service_tier": "priority"}), &multipliers);

    assert_eq!(standard, Decimal::from(2));
    assert_eq!(default, Decimal::from(2), "the standard tier keeps the full rate");
    assert_eq!(flex, Decimal::from(1), "flex bills at half the standard rate");
    assert_eq!(priority, Decimal::from(4), "priority bills at double the standard rate");
}

#[test]
fn an_unknown_service_tier_on_a_profile_without_multipliers_prices_at_the_full_rate() {
    let pricing = usd_pricing(2, 10);
    let multipliers =
        parse_service_tier_multipliers(None).expect("absent multipliers should default to empty");

    let price = pricing.unit_price("per_1m_output_tokens", None).expect("output rate")
        * service_tier_multiplier(&serde_json::json!({"service_tier": "flex"}), &multipliers);

    assert_eq!(price, Decimal::from(10));
}

#[test]
fn derived_rollup_retries_only_transient_internal_failures() {
    assert!(execution_cost_rollup_error_is_retryable(&ApiError::Internal));
    assert!(!execution_cost_rollup_error_is_retryable(&ApiError::Conflict(
        "multiple currencies".to_string(),
    )));
}

#[test]
fn a_stored_row_without_calls_is_not_a_measured_free_scope() {
    assert_eq!(
        measured_scope_cost(true, Decimal::ZERO, Some("USD"), 0, 0),
        (None, None, None),
        "a stored derived row is not evidence that a price was observed"
    );
}

#[test]
fn an_unpriced_scope_is_unknown_and_never_a_free_zero() {
    assert_eq!(
        measured_scope_cost(true, Decimal::ZERO, Some("USD"), 0, 3),
        (None, None, Some(CostCoverageStatus::Unknown)),
    );
}

#[test]
fn a_charge_observed_next_to_an_unresolved_reservation_is_partial() {
    let charged = Decimal::from_str_exact("0.5000").expect("valid decimal");

    assert_eq!(
        measured_scope_cost(true, charged, Some("EUR"), 1, 2),
        (Some(charged), Some("EUR".to_string()), Some(CostCoverageStatus::Partial)),
        "an observed charge keeps the total visible and makes the scope partial, not unknown"
    );
    // 1 completed (priced) call + 1 reservation that never completed.
    let charged = Decimal::from_str_exact("0.4000").expect("valid decimal");
    assert_eq!(
        measured_scope_cost(true, charged, Some("USD"), 1, 1),
        (Some(charged), Some("USD".to_string()), Some(CostCoverageStatus::Partial)),
        "the unpriced count is not comparable with the completed count as a denominator"
    );
}

#[test]
fn a_priced_zero_next_to_an_unresolved_reservation_has_no_provable_price() {
    // The rollup does not store the priced count, so a zero total plus an
    // unresolved observation cannot prove that a call was priced at zero.
    assert_eq!(
        measured_scope_cost(true, Decimal::ZERO, Some("USD"), 1, 1),
        (None, None, Some(CostCoverageStatus::Unknown)),
    );
}

#[test]
fn a_fully_priced_scope_reports_its_genuine_zero() {
    assert_eq!(
        measured_scope_cost(true, Decimal::ZERO, Some("USD"), 2, 0),
        (Some(Decimal::ZERO), Some("USD".to_string()), Some(CostCoverageStatus::Complete)),
    );
}

#[test]
fn a_partially_priced_scope_reports_its_lower_bound() {
    let charged = Decimal::from_str_exact("0.2500").expect("valid decimal");

    assert_eq!(
        measured_scope_cost(true, charged, Some("USD"), 3, 1),
        (Some(charged), Some("USD".to_string()), Some(CostCoverageStatus::Partial)),
    );
    assert_eq!(
        measured_scope_cost(true, Decimal::ZERO, Some("USD"), 3, 1),
        (None, None, Some(CostCoverageStatus::Unknown)),
        "a zero total cannot prove a priced call from rollup counts alone"
    );
}

#[test]
fn derived_rollup_coverage_uses_observed_charges_not_a_settled_denominator() {
    assert_eq!(derived_cost_coverage(0, Decimal::ZERO), CostCoverageStatus::Complete);
    assert_eq!(
        derived_cost_coverage(1, Decimal::from_str_exact("0.4000").expect("valid decimal")),
        CostCoverageStatus::Partial
    );
    assert_eq!(derived_cost_coverage(1, Decimal::ZERO), CostCoverageStatus::Unknown);
}

#[test]
fn an_execution_cost_without_any_call_observation_is_not_evidence() {
    assert!(
        !execution_cost_has_observation(0, 0),
        "a derived cost with no settled and no unpriced call records no observation"
    );
    assert!(execution_cost_has_observation(1, 0));
    assert!(execution_cost_has_observation(0, 1));
}
