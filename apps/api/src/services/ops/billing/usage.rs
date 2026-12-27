use std::collections::BTreeMap;

use super::*;
use crate::domains::{ai::ModelPricing, provider_profiles::CatalogCacheWriteMultipliers};

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub(super) enum ProviderUsageSemantics {
    AutoDetect,
    CachedSubsetOfInput,
    DisjointCacheCounters,
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub(super) struct NormalizedTokenUsage {
    pub(super) ordinary_input_tokens: Option<Decimal>,
    pub(super) output_tokens: Option<Decimal>,
    pub(super) cached_input_tokens: Option<Decimal>,
    writes: CacheWrites,
    /// Total request input used only to select a context-size price tier.
    pub(super) context_input_tokens: Option<Decimal>,
    pub(super) cached_input_was_clamped: bool,
}

const WRITE_12H: &str = "cache_write_12h_tokens";
const WRITE_UNKNOWN: &str = "cache_write_unknown_ttl_tokens";

#[derive(Debug, Default, Clone, Eq, PartialEq)]
struct CacheWrites {
    standard: Option<Decimal>,
    extended: Option<Decimal>,
    unresolved: Option<Decimal>,
}

impl CacheWrites {
    /// Responses reports writes inside total input, disjoint from cache hits.
    /// The two TTLs partition the write total; never add all three counters.
    fn from_details(details: &Value) -> Self {
        let total = parse_usage_quantity(details, &["cache_write_tokens"]);
        let Some(split) = details.get("cache_write_tokens_details").filter(|v| !v.is_null()) else {
            return Self { standard: total, ..Self::default() };
        };
        let standard = parse_usage_quantity(split, &["ttl_30m_tokens"]);
        let extended = parse_usage_quantity(split, &["ttl_12h_tokens"]);
        let sum = sum_observed_quantities([standard, extended]);
        if total.is_some() && total != sum {
            return Self { unresolved: total, ..Self::default() };
        }
        Self { standard, extended, unresolved: None }
    }

    fn total(&self) -> Option<Decimal> {
        sum_observed_quantities([self.standard, self.extended, self.unresolved])
    }
}

impl NormalizedTokenUsage {
    pub(super) fn rows(
        &self,
        provider_call_id: Uuid,
    ) -> Vec<billing_repository::NewBillingUsage<'static>> {
        use PricingBillingUnit::*;
        let observed_at = ironrag_contracts::Timestamp::now();
        [
            ("prompt_tokens", Per1MInputTokens, self.ordinary_input_tokens),
            ("cache_creation_input_tokens", Per1MCacheWriteInputTokens, self.writes.standard),
            (WRITE_12H, Per1MCacheWriteInputTokens, self.writes.extended),
            (WRITE_UNKNOWN, Per1MCacheWriteInputTokens, self.writes.unresolved),
            ("completion_tokens", Per1MOutputTokens, self.output_tokens),
            ("cached_input_tokens", Per1MCachedInputTokens, self.cached_input_tokens),
        ]
        .into_iter()
        .filter_map(|(usage_kind, unit, quantity)| {
            Some(billing_repository::NewBillingUsage {
                provider_call_id,
                usage_kind,
                billing_unit: unit.as_str(),
                quantity: quantity?,
                observed_at: Some(observed_at),
            })
        })
        .collect()
    }
}

pub(super) fn usage_rate(
    pricing: &ModelPricing,
    usage: &billing_repository::BillingUsageRow,
    input: Option<i32>,
    write_multipliers: Option<&CatalogCacheWriteMultipliers>,
) -> Option<Decimal> {
    if usage.usage_kind == WRITE_UNKNOWN {
        return None;
    }
    let mut rate = pricing.unit_price(&usage.billing_unit, input)?;
    if usage.billing_unit == PricingBillingUnit::Per1MCacheWriteInputTokens.as_str()
        && let Some(multipliers) = write_multipliers
    {
        if let Some(tier) = &pricing.long_context
            && input? > tier.threshold_tokens
        {
            rate = rate.checked_mul(multipliers.long_context)?;
        }
        if usage.usage_kind == WRITE_12H {
            rate = rate.checked_mul(multipliers.ttl_12h)?;
        }
    }
    Some(rate)
}

pub(super) fn parse_provider_usage_policy(
    value: Option<&Value>,
) -> Result<ProviderUsagePolicy, serde_json::Error> {
    match value {
        Some(value) => serde_json::from_value(value.clone()),
        None => Ok(ProviderUsagePolicy::default()),
    }
}

/// Typed price multipliers the provider profile declares per actual
/// `service_tier`. Absent means the provider publishes no tiered pricing, and
/// every call prices at 1.
pub(super) fn parse_service_tier_multipliers(
    value: Option<&Value>,
) -> Result<BTreeMap<String, Decimal>, serde_json::Error> {
    match value {
        Some(value) => serde_json::from_value(value.clone()),
        None => Ok(BTreeMap::new()),
    }
}

/// Multiplier the catalog declares for the service tier the provider actually
/// served, read from the call's usage payload. An absent, unknown or standard
/// tier prices at 1 — the full rate.
pub(super) fn service_tier_multiplier(
    usage_json: &Value,
    multipliers: &BTreeMap<String, Decimal>,
) -> Decimal {
    usage_json
        .get("service_tier")
        .and_then(Value::as_str)
        .and_then(|tier| multipliers.get(tier))
        .copied()
        .unwrap_or(Decimal::ONE)
}

pub(super) const fn configured_provider_usage_semantics(
    policy: ProviderUsagePolicy,
) -> ProviderUsageSemantics {
    match policy {
        ProviderUsagePolicy::AutoDetect => ProviderUsageSemantics::AutoDetect,
        ProviderUsagePolicy::CachedSubsetOfInput => ProviderUsageSemantics::CachedSubsetOfInput,
        ProviderUsagePolicy::DisjointCacheCounters => ProviderUsageSemantics::DisjointCacheCounters,
    }
}

pub(super) fn provider_usage_semantics_for_payload(
    usage_json: &Value,
    configured: ProviderUsageSemantics,
) -> ProviderUsageSemantics {
    if configured != ProviderUsageSemantics::AutoDetect {
        return configured;
    }

    // Formal disjoint-cache counters are a protocol-level signal.
    if usage_json.get("cache_creation_input_tokens").is_some()
        || usage_json.get("cache_read_input_tokens").is_some()
    {
        return ProviderUsageSemantics::DisjointCacheCounters;
    }
    ProviderUsageSemantics::CachedSubsetOfInput
}

pub(super) fn normalize_token_usage(
    usage_json: &Value,
    semantics: ProviderUsageSemantics,
) -> NormalizedTokenUsage {
    let output_tokens = parse_usage_quantity(usage_json, &["completion_tokens", "output_tokens"]);
    match semantics {
        ProviderUsageSemantics::DisjointCacheCounters => {
            let base_input_tokens =
                parse_usage_quantity(usage_json, &["input_tokens", "prompt_tokens"]);
            let cache_creation_tokens =
                parse_usage_quantity(usage_json, &["cache_creation_input_tokens"]);
            let ordinary_input_tokens = base_input_tokens;
            let cached_input_tokens = parse_usage_quantity(
                usage_json,
                &["cache_read_input_tokens", "cached_input_tokens", "input_cached_tokens"],
            );
            let context_input_tokens = sum_observed_quantities([
                ordinary_input_tokens,
                cache_creation_tokens,
                cached_input_tokens,
            ]);
            NormalizedTokenUsage {
                ordinary_input_tokens,
                output_tokens,
                cached_input_tokens,
                writes: CacheWrites { standard: cache_creation_tokens, ..Default::default() },
                context_input_tokens,
                cached_input_was_clamped: false,
            }
        }
        ProviderUsageSemantics::CachedSubsetOfInput | ProviderUsageSemantics::AutoDetect => {
            let total_input_tokens =
                parse_usage_quantity(usage_json, &["prompt_tokens", "input_tokens"]);
            let reported_cached_input_tokens = parse_subset_cached_input_quantity(usage_json);
            // DeepSeek's miss count is already included in the prompt total.
            let reported_uncached_input_tokens =
                parse_usage_quantity(usage_json, &["prompt_cache_miss_tokens"]);
            let (mut ordinary_input_tokens, cached_input_tokens, mut cached_input_was_clamped) =
                match (total_input_tokens, reported_cached_input_tokens) {
                    (Some(total), Some(cached)) => {
                        let effective_cached = if cached > total { total } else { cached };
                        (Some(total - effective_cached), Some(effective_cached), cached > total)
                    }
                    (Some(total), None) => (Some(total), None, false),
                    (None, cached) => (reported_uncached_input_tokens, cached, false),
                };
            let mut writes = usage_json
                .get("input_tokens_details")
                .or_else(|| usage_json.get("prompt_tokens_details"))
                .map(CacheWrites::from_details)
                .unwrap_or_default();
            if total_input_tokens.is_some()
                && let (Some(remaining), Some(written)) = (ordinary_input_tokens, writes.total())
            {
                if written > remaining {
                    cached_input_was_clamped = true;
                    writes = CacheWrites { unresolved: Some(remaining), ..Default::default() };
                }
                ordinary_input_tokens = Some(remaining - written.min(remaining));
            }
            let context_input_tokens = total_input_tokens.or_else(|| {
                sum_observed_quantities([
                    ordinary_input_tokens,
                    cached_input_tokens,
                    writes.total(),
                ])
            });
            NormalizedTokenUsage {
                ordinary_input_tokens,
                output_tokens,
                cached_input_tokens,
                writes,
                context_input_tokens,
                cached_input_was_clamped,
            }
        }
    }
}

pub(super) fn parse_usage_quantity(usage_json: &Value, keys: &[&str]) -> Option<Decimal> {
    keys.iter().filter_map(|key| usage_json.get(*key)).find_map(|value| {
        let quantity = match value {
            Value::Number(number) => {
                number.as_i64().map(Decimal::from).or_else(|| number.as_u64().map(Decimal::from))
            }
            Value::String(text) => text.parse::<i64>().ok().map(Decimal::from),
            _ => None,
        };
        quantity.filter(|quantity| *quantity >= Decimal::ZERO)
    })
}

pub(super) fn parse_subset_cached_input_quantity(usage_json: &Value) -> Option<Decimal> {
    usage_json
        .get("prompt_tokens_details")
        .and_then(|details| parse_usage_quantity(details, &["cached_tokens"]))
        .or_else(|| {
            usage_json
                .get("input_tokens_details")
                .and_then(|details| parse_usage_quantity(details, &["cached_tokens"]))
        })
        .or_else(|| {
            parse_usage_quantity(
                usage_json,
                &["cached_input_tokens", "input_cached_tokens", "prompt_cache_hit_tokens"],
            )
        })
}

pub(super) fn sum_observed_quantities<const N: usize>(
    values: [Option<Decimal>; N],
) -> Option<Decimal> {
    // None means no observed counter; an explicitly reported zero stays known.
    values.into_iter().flatten().reduce(|left, right| left + right)
}

pub(super) fn decimal_to_i32(value: Decimal) -> Option<i32> {
    value.round().to_i32()
}
