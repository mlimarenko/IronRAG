use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::domains::agent_runtime::RuntimeTaskKind;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PricingBillingUnit {
    Per1MInputTokens,
    Per1MCachedInputTokens,
    #[serde(rename = "per_1m_cache_write_input_tokens")]
    Per1MCacheWriteInputTokens,
    Per1MOutputTokens,
    Per1MTokens,
    FixedPerCall,
}

impl PricingBillingUnit {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Per1MInputTokens => "per_1m_input_tokens",
            Self::Per1MCachedInputTokens => "per_1m_cached_input_tokens",
            Self::Per1MCacheWriteInputTokens => "per_1m_cache_write_input_tokens",
            Self::Per1MOutputTokens => "per_1m_output_tokens",
            Self::Per1MTokens => "per_1m_tokens",
            Self::FixedPerCall => "fixed_per_call",
        }
    }
}

/// `complete` includes every call and can be zero. `partial` is a positive
/// lower bound. With `unknown`, the amount and currency are `null`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CostCoverageStatus {
    /// Every provider call in scope is priced. The total is the full cost.
    Complete,
    /// The confirmed part of the cost is positive but incomplete.
    Partial,
    /// Unresolved calls remain and no positive amount is confirmed.
    Unknown,
}

impl CostCoverageStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Complete => "complete",
            Self::Partial => "partial",
            Self::Unknown => "unknown",
        }
    }
}

/// `reconciling` withholds costs until recalculation finishes. `current`
/// includes all recorded calls, even if some have no confirmed price.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CostRollupFreshness {
    /// Every committed provider call in scope is folded into the rollup.
    Current,
    /// At least one owning execution's rollup lags a committed provider call,
    /// so the reported cost aggregate would be stale if served.
    Reconciling,
}

impl CostRollupFreshness {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Current => "current",
            Self::Reconciling => "reconciling",
        }
    }

    /// Derives freshness from the owning scope's rollup-health probe.
    #[must_use]
    pub const fn from_rollup_dirty(rollup_dirty: bool) -> Self {
        if rollup_dirty { Self::Reconciling } else { Self::Current }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum BillingExecutionOwnerKind {
    QueryExecution,
    GraphExtractionAttempt,
    IngestAttempt,
    McpDocumentRead,
    KnowledgeSearch,
}

pub const MCP_SOURCE_IMAGE_DESCRIPTION_CALL_KIND: &str = "mcp_source_image_description";
pub(crate) const KNOWLEDGE_SEARCH_EMBEDDING_CALL_KIND: &str = "knowledge_search_embedding";

impl BillingExecutionOwnerKind {
    /// Exact `billing_owning_execution_kind` Postgres enum key. Also
    /// used as the wire string for `executionKind` HTTP path segments (kept
    /// in sync with the `#[serde(rename_all = "snake_case")]` above, which
    /// axum's `Path` extractor uses directly to parse this type from a
    /// single path segment).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::QueryExecution => "query_execution",
            Self::GraphExtractionAttempt => "graph_extraction_attempt",
            Self::IngestAttempt => "ingest_attempt",
            Self::McpDocumentRead => "mcp_document_read",
            Self::KnowledgeSearch => "knowledge_search",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct BillingProviderCall {
    pub id: Uuid,
    pub workspace_id: Uuid,
    pub library_id: Uuid,
    pub binding_id: Option<Uuid>,
    pub owning_execution_kind: BillingExecutionOwnerKind,
    pub owning_execution_id: Uuid,
    pub runtime_execution_id: Option<Uuid>,
    pub runtime_task_kind: Option<RuntimeTaskKind>,
    pub provider_catalog_id: Uuid,
    pub model_catalog_id: Uuid,
    pub call_kind: String,
    pub call_state: String,
    pub started_at: DateTime<Utc>,
    pub completed_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct BillingCharge {
    pub id: Uuid,
    pub usage_id: Uuid,
    pub currency_code: String,
    pub unit_price: Decimal,
    pub total_price: Decimal,
    pub priced_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct BillingExecutionRef {
    pub owning_execution_kind: BillingExecutionOwnerKind,
    pub owning_execution_id: Uuid,
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct BillingExecutionCost {
    pub id: Uuid,
    pub workspace_id: Uuid,
    pub library_id: Uuid,
    pub owning_execution_kind: BillingExecutionOwnerKind,
    pub owning_execution_id: Uuid,
    /// Confirmed cost or a positive lower bound. Unknown cost has no amount or currency.
    pub total_cost: Option<Decimal>,
    pub currency_code: Option<String>,
    pub provider_call_count: i32,
    pub unpriced_provider_call_count: i32,
    pub cost_coverage: CostCoverageStatus,
    pub updated_at: DateTime<Utc>,
}

#[cfg(test)]
mod cost_rollup_freshness_tests {
    use super::CostRollupFreshness;

    #[test]
    fn freshness_is_independent_of_pricing_coverage() {
        // A clean generation is `current` no matter what the coverage says; a
        // dirty one is `reconciling` and withholds its cost fields.
        assert_eq!(CostRollupFreshness::from_rollup_dirty(false), CostRollupFreshness::Current);
        assert_eq!(CostRollupFreshness::from_rollup_dirty(true), CostRollupFreshness::Reconciling);
        assert_eq!(CostRollupFreshness::Current.as_str(), "current");
        assert_eq!(CostRollupFreshness::Reconciling.as_str(), "reconciling");
    }
}
