use chrono::{DateTime, Utc};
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
pub(crate) fn retry_backoff_after_attempt(attempt_number: i32) -> chrono::Duration {
    let exponent = attempt_number.saturating_sub(1).clamp(0, 16) as u32;
    let scaled = INGEST_RETRY_BACKOFF_BASE_SECONDS
        .saturating_mul(1_i64.checked_shl(exponent).unwrap_or(i64::MAX));
    chrono::Duration::seconds(scaled.min(INGEST_RETRY_BACKOFF_MAX_SECONDS))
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

/// Requeue delay for a failed attempt. An operational deferral (a provider
/// rate-limit cooldown or an advertised `Retry-After`) is a floor, never a
/// ceiling: the job is parked until the provider is expected to serve it again,
/// even when that is longer than the ordinary exponential backoff.
#[must_use]
pub(crate) fn retry_backoff_with_deferral(
    attempt_number: i32,
    operational_defer: Option<chrono::Duration>,
) -> chrono::Duration {
    let backoff = retry_backoff_after_attempt(attempt_number);
    operational_defer.map_or(backoff, |defer| backoff.max(defer))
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
    pub queued_at: DateTime<Utc>,
    pub available_at: DateTime<Utc>,
    pub completed_at: Option<DateTime<Utc>>,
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
    pub started_at: DateTime<Utc>,
    pub heartbeat_at: Option<DateTime<Utc>>,
    pub finished_at: Option<DateTime<Utc>>,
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
    pub recorded_at: DateTime<Utc>,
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
    pub cancel_requested_at: Option<DateTime<Utc>>,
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
    pub last_activity_at: Option<DateTime<Utc>>,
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
    pub requested_at: DateTime<Utc>,
    pub completed_at: Option<DateTime<Utc>>,
    #[schema(value_type = Option<WebRunFailureCode>)]
    pub failure_code: Option<String>,
    pub cancel_requested_at: Option<DateTime<Utc>>,
    pub counts: WebRunCounts,
    pub last_activity_at: Option<DateTime<Utc>>,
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
    pub discovered_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub document_id: Option<Uuid>,
    pub result_revision_id: Option<Uuid>,
    pub mutation_item_id: Option<Uuid>,
}
