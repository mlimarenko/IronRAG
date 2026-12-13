//! Administration list contracts consumed by the web console.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::ai::AiBindingPurpose;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
/// How much of the library's usage has a confirmed price.
pub enum AdminLibraryCostCoverage {
    /// Every provider call is priced.
    Complete,
    /// Confirmed charges give a positive lower bound.
    Partial,
    /// Some costs are unresolved and no positive amount is confirmed.
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
/// Workspace that owns the library.
pub struct AdminLibraryWorkspaceSummary {
    /// Workspace identifier.
    pub id: Uuid,
    /// Stable workspace slug.
    pub slug: String,
    /// Human-readable workspace name.
    pub display_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
/// Model bindings needed to ingest documents.
pub struct AdminLibraryIngestionReadiness {
    /// Whether every ingestion binding required by the library is available.
    pub ready: bool,
    /// Required ingestion bindings that are not available.
    pub missing_binding_purposes: Vec<AiBindingPurpose>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
/// Recorded provider calls and confirmed charges.
pub struct AdminLibraryCostSummary {
    /// Unrounded decimal string, or `null` when coverage is `unknown`.
    pub total_cost: Option<String>,
    /// Currency code, or `null` if there is no confirmed amount.
    pub currency_code: Option<String>,
    /// Documents with recorded usage, including those since deleted.
    pub document_count: i64,
    /// Completed calls, including ones with incomplete charges.
    pub provider_call_count: i64,
    /// Calls with incomplete charges or usage, including unresolved attempts.
    pub unpriced_provider_call_count: i64,
    /// Whether the reported total covers all provider calls.
    pub cost_coverage: AdminLibraryCostCoverage,
}

/// The library list displays and filters by the rounded `amount` and
/// `currencyCode`. Use `costSummary.totalCost` for the unrounded amount.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct AdminLibraryCostValue {
    /// Rounded amount as a decimal string.
    pub amount: String,
    /// ISO 4217 currency code.
    pub currency_code: String,
    /// Whether the amount covers all provider calls.
    pub coverage: AdminLibraryCostCoverage,
    /// Calls with incomplete charges or usage, including unresolved attempts.
    pub unpriced_call_count: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
/// Library status, current document count and recorded usage.
pub struct AdminLibraryListItem {
    /// Library identifier.
    pub id: Uuid,
    /// Stable library slug.
    pub slug: String,
    /// Human-readable library name.
    pub display_name: String,
    /// Current library lifecycle state.
    pub lifecycle_state: String,
    /// Whether MCP answers include the document hint configured by operators.
    pub include_document_hint_in_mcp_answers: bool,
    /// Owning workspace identity.
    pub workspace: AdminLibraryWorkspaceSummary,
    /// Ingestion readiness shown by the list and filters.
    pub ingestion_readiness: AdminLibraryIngestionReadiness,
    /// Current, non-deleted documents in all processing states, including those without usage.
    pub document_count: i64,
    /// Ingest jobs in the `queued` state.
    pub queued_job_count: i64,
    /// `null` if totals are out of date, currencies differ or no calls were recorded.
    pub cost_summary: Option<AdminLibraryCostSummary>,
    /// Rounded cost for display and filtering. Omitted when no amount is available.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost_value: Option<AdminLibraryCostValue>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
/// Counts used by the administration library summary and filters.
pub struct AdminLibraryFacets {
    /// Distinct workspaces represented by the filtered result.
    pub workspace_count: i64,
    /// Filtered libraries ready for ingestion.
    pub ready_count: i64,
    /// Filtered libraries in the active lifecycle state.
    pub active_count: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
/// One page of libraries with totals for all matching libraries.
pub struct AdminLibraryPageResponse {
    /// Rows in the requested page.
    pub items: Vec<AdminLibraryListItem>,
    /// Number of rows matching the server-side filters over the whole dataset.
    pub total_count: i64,
    /// Counts for the current server-side filter set.
    pub facets: AdminLibraryFacets,
    /// Usage across all matching libraries, not just this page.
    pub aggregate_cost_summary: Option<AdminLibraryCostSummary>,
}

/// Column names for sorting, filtering and listing filter values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AdminLibraryFacetColumn {
    /// Library display name.
    Library,
    /// Owning workspace display name.
    Workspace,
    /// Current, non-deleted documents.
    Documents,
    /// Queued ingest jobs.
    Queue,
    /// Billed cost total.
    Cost,
    /// Billed provider calls.
    Calls,
    /// Ingestion readiness.
    Readiness,
    /// Library lifecycle state.
    Lifecycle,
}

/// Multi-value filters for each library grid column.
///
/// An absent key, `null` or `[]` leaves a column unrestricted. A `null` element
/// selects unavailable values. Values within a column use OR; columns use AND.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AdminLibraryColumnFilters {
    /// Library display names.
    pub library: Option<Vec<Option<String>>>,
    /// Workspace display names.
    pub workspace: Option<Vec<Option<String>>>,
    /// Current document counts. An empty library has zero documents.
    pub documents: Option<Vec<Option<i64>>>,
    /// Queued ingest job counts.
    pub queue: Option<Vec<Option<i64>>>,
    /// Billed cost values as `{amount, currencyCode, coverage, unpricedCallCount}`.
    pub cost: Option<Vec<Option<AdminLibraryCostValue>>>,
    /// Completed provider calls. Use `[null]` to select unavailable counts.
    pub calls: Option<Vec<Option<i64>>>,
    /// Ingestion readiness booleans.
    pub readiness: Option<Vec<Option<bool>>>,
    /// Lifecycle state values.
    pub lifecycle: Option<Vec<Option<String>>>,
}

/// Constraints derived from one displayed cost search term. Fields are AND
/// within one term; several terms are OR. No amount changes currency.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AdminLibraryCostSearch {
    /// Exact rounded display amount, when the term names one.
    pub amount: Option<String>,
    /// Displayed ISO currency code, when present in the term.
    pub currency_code: Option<String>,
    /// Billing coverage indicated by the displayed label.
    pub coverage: Option<AdminLibraryCostCoverage>,
    /// Unpriced call count indicated by the displayed label.
    pub unpriced_call_count: Option<i64>,
}

/// Numeric values and localized labels that match a library search term.
/// A row matches if it satisfies the literal search or any supplied hint.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AdminLibrarySearchHints {
    /// Exact values the documents, queue and calls columns display.
    pub numbers: Option<Vec<i64>>,
    /// Displayed cost constraints, preserving currency and partial-cost metadata.
    pub costs: Option<Vec<AdminLibraryCostSearch>>,
    /// The term names the unavailable / unknown label the blocked columns show.
    pub unavailable: Option<bool>,
    /// Readiness booleans whose localized label matches the term.
    pub readiness: Option<Vec<bool>>,
    /// Lifecycle values whose localized label matches the term.
    pub lifecycle: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
/// One distinct value and its row count. A missing value has only `count`.
pub struct AdminLibraryFacetValue {
    /// Matching libraries after excluding this column's filter.
    pub count: i64,
    /// A text value (library, workspace, lifecycle).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// An integer value (documents, queue, calls).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub number: Option<i64>,
    /// The cost column's canonical rounded display amount, as source text.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decimal: Option<String>,
    /// The readiness boolean.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub flag: Option<bool>,
    /// The cost amount's single ISO currency code.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub currency_code: Option<String>,
    /// The cost amount's billing coverage.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub coverage: Option<AdminLibraryCostCoverage>,
    /// Unpriced provider calls in the displayed cost value.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unpriced_call_count: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
/// One bounded, self-excluding page of distinct values for a facet column.
pub struct AdminLibraryFacetsResponse {
    /// The column whose values this page describes.
    pub column: AdminLibraryFacetColumn,
    /// Distinct values ordered ascending with the NULL bucket last.
    pub values: Vec<AdminLibraryFacetValue>,
    /// `null` when the last page has been reached.
    pub next_cursor: Option<String>,
}
