use ironrag_contracts::Timestamp;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::shared::web::ingest::{WebClassificationReason, WebIngestUrlFilter, WebRunFailureCode};

pub const INGEST_STAGE_EMBED_CHUNK: &str = "embed_chunk";

/// Maximum number of attempts for one ingest job before a requested
/// retry is promoted to a terminal failure.
pub(crate) const MAX_INGEST_ATTEMPTS: i32 = 5;
const INGEST_RETRY_BACKOFF_BASE_SECONDS: i64 = 15;
const INGEST_RETRY_BACKOFF_MAX_SECONDS: i64 = 600;

/// Exponential retry delay for a 1-based attempt number, bounded so corrupted
/// counters cannot defer a job indefinitely.
pub(crate) fn retry_backoff_after_attempt(attempt_number: i32) -> time::SignedDuration {
    let exponent = attempt_number.saturating_sub(1).clamp(0, 16) as u32;
    let scaled = INGEST_RETRY_BACKOFF_BASE_SECONDS
        .saturating_mul(1_i64.checked_shl(exponent).unwrap_or(i64::MAX));
    time::SignedDuration::seconds(scaled.min(INGEST_RETRY_BACKOFF_MAX_SECONDS))
}

#[must_use]
pub(crate) fn is_retry_budget_exhausted(
    attempt_state: &str,
    retryable: bool,
    attempt_number: i32,
    operationally_deferred: bool,
) -> bool {
    attempt_state == "failed"
        && retryable
        && !operationally_deferred
        && attempt_number >= MAX_INGEST_ATTEMPTS
}

/// Honor the longer of the ordinary backoff and the provider's `Retry-After`.
/// An unrepresentable cooldown defers the job for one day without burning its retry budget.
#[must_use]
pub(crate) fn retry_available_at(
    failed_at: Timestamp,
    attempt_number: i32,
    operational_defer: Option<time::SignedDuration>,
) -> Timestamp {
    let backoff = retry_backoff_after_attempt(attempt_number);
    let delay = operational_defer.map_or(backoff, |defer| backoff.max(defer));
    failed_at
        .checked_add(delay)
        .or_else(|| failed_at.checked_add(time::SignedDuration::days(1)))
        .unwrap_or(Timestamp::MAX)
}

#[must_use]
pub(crate) fn next_job_queue_state_after_finalize(
    attempt_state: &str,
    effective_retryable: bool,
) -> &str {
    match attempt_state {
        "succeeded" => "completed",
        "failed" if effective_retryable => "queued",
        "failed" | "abandoned" | "canceled" => "failed",
        other => other,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct IngestJob {
    pub id: Uuid,
    pub workspace_id: Uuid,
    pub library_id: Uuid,
    pub mutation_id: Option<Uuid>,
    pub connector_id: Option<Uuid>,
    pub async_operation_id: Option<Uuid>,
    pub knowledge_document_id: Option<Uuid>,
    pub knowledge_revision_id: Option<Uuid>,
    pub job_kind: String,
    pub queue_state: String,
    pub priority: i32,
    pub dedupe_key: Option<String>,
    pub queued_at: Timestamp,
    pub available_at: Timestamp,
    pub completed_at: Option<Timestamp>,
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct IngestAttempt {
    pub id: Uuid,
    pub job_id: Uuid,
    pub attempt_number: i32,
    pub worker_principal_id: Option<Uuid>,
    pub lease_token: Option<String>,
    pub knowledge_generation_id: Option<Uuid>,
    pub attempt_state: String,
    pub current_stage: Option<String>,
    pub started_at: Timestamp,
    pub heartbeat_at: Option<Timestamp>,
    pub finished_at: Option<Timestamp>,
    pub failure_class: Option<String>,
    pub failure_code: Option<String>,
    pub failure_message: Option<String>,
    pub progress_percent: i32,
    pub retryable: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct IngestStageEvent {
    pub id: Uuid,
    pub attempt_id: Uuid,
    pub stage_name: String,
    pub stage_state: String,
    pub ordinal: i32,
    pub message: Option<String>,
    pub details_json: serde_json::Value,
    pub recorded_at: Timestamp,
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct WebIngestRunReceipt {
    pub run_id: Uuid,
    pub library_id: Uuid,
    pub mode: String,
    pub run_state: String,
    pub async_operation_id: Option<Uuid>,
    pub counts: WebRunCounts,
    #[schema(value_type = Option<WebRunFailureCode>)]
    pub failure_code: Option<String>,
    pub cancel_requested_at: Option<Timestamp>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct WebRunCounts {
    pub discovered: i64,
    pub eligible: i64,
    pub processed: i64,
    pub queued: i64,
    pub processing: i64,
    pub duplicates: i64,
    pub excluded: i64,
    pub blocked: i64,
    pub failed: i64,
    pub canceled: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct WebIngestRunSummary {
    pub run_id: Uuid,
    pub library_id: Uuid,
    pub mode: String,
    pub boundary_policy: String,
    pub max_depth: i32,
    pub max_pages: i32,
    pub crawl_filter: WebIngestUrlFilter,
    pub materialization_filter: WebIngestUrlFilter,
    pub run_state: String,
    pub seed_url: String,
    pub counts: WebRunCounts,
    pub last_activity_at: Option<Timestamp>,
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct WebIngestRun {
    pub run_id: Uuid,
    pub mutation_id: Uuid,
    pub async_operation_id: Option<Uuid>,
    pub workspace_id: Uuid,
    pub library_id: Uuid,
    pub mode: String,
    pub seed_url: String,
    pub normalized_seed_url: String,
    pub boundary_policy: String,
    pub max_depth: i32,
    pub max_pages: i32,
    pub crawl_filter: WebIngestUrlFilter,
    pub materialization_filter: WebIngestUrlFilter,
    pub run_state: String,
    pub requested_by_principal_id: Option<Uuid>,
    pub requested_at: Timestamp,
    pub completed_at: Option<Timestamp>,
    #[schema(value_type = Option<WebRunFailureCode>)]
    pub failure_code: Option<String>,
    pub cancel_requested_at: Option<Timestamp>,
    pub counts: WebRunCounts,
    pub last_activity_at: Option<Timestamp>,
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct WebDiscoveredPage {
    pub candidate_id: Uuid,
    pub run_id: Uuid,
    pub discovered_url: Option<String>,
    pub normalized_url: String,
    pub final_url: Option<String>,
    #[serde(rename = "canonicalUrl")]
    pub preferred_url: Option<String>,
    pub depth: i32,
    pub referrer_candidate_id: Option<Uuid>,
    pub host_classification: String,
    pub candidate_state: String,
    #[schema(value_type = Option<WebClassificationReason>)]
    pub classification_reason: Option<String>,
    pub classification_detail: Option<String>,
    pub content_type: Option<String>,
    pub http_status: Option<i32>,
    pub discovered_at: Timestamp,
    pub updated_at: Timestamp,
    pub document_id: Option<Uuid>,
    pub result_revision_id: Option<Uuid>,
    pub mutation_item_id: Option<Uuid>,
}
