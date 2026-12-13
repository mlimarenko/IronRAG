use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, HeaderValue, header},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    app::state::AppState,
    domains::{
        content::EnrichmentScope,
        ingest,
        knowledge::{KnowledgeLibraryGeneration, KnowledgeLibrarySummary},
        ops::{
            ASYNC_OP_STATUS_FAILED, ASYNC_OP_STATUS_READY, OpsAsyncOperation,
            OpsAsyncOperationProgress, OpsLibraryState, OpsLibraryWarning,
        },
    },
    infra::repositories::{
        admission_repository, content_mutation_repository, ingest_repository, ops_repository,
    },
    interfaces::http::{
        auth::AuthContext,
        authorization::{
            POLICY_LIBRARY_WRITE, POLICY_OPERATION_READ, POLICY_USAGE_READ,
            authorize_benchmark_witness, authorize_library_permission,
            load_async_operation_and_authorize, load_library_and_authorize,
        },
        benchmark_witness::{self, BenchmarkWitnessResponse},
        ingestion::{
            IngestJobResponse, IngestQueueQuery, IngestQueueResponse, list_ingest_queue,
            map_job_handle,
        },
        router_support::ApiError,
    },
    shared::cancellation::{DetachedFinalizerGuard, spawn_detached_awaited},
};
use ironrag_contracts::{
    diagnostics::{MessageLevel, OperatorWarning},
    documents::{
        DashboardAttentionItem, DashboardSurface, DocumentSummary, WebIngestRunState,
        WebIngestRunSummary, WebRunCounts,
    },
    graph::{
        GraphConvergenceStatus, GraphGenerationSummary, GraphReadinessSummary, GraphStatus,
        GraphSurface,
    },
};

#[derive(Debug, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct OpsLibraryStateSummaryResponse {
    pub library_id: Uuid,
    pub queue_depth: i64,
    pub running_attempts: i64,
    pub readable_document_count: i64,
    pub failed_document_count: i64,
    pub degraded_state: String,
    pub latest_knowledge_generation_id: Option<Uuid>,
    pub knowledge_generation_state: Option<String>,
    pub last_recomputed_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct OpsLibraryWarningResponse {
    pub id: Uuid,
    pub library_id: Uuid,
    pub warning_kind: String,
    pub severity: String,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub resolved_at: Option<chrono::DateTime<chrono::Utc>>,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgeGenerationResponse {
    pub id: Uuid,
    pub library_id: Uuid,
    pub generation_kind: String,
    pub generation_state: String,
    pub source_revision_id: Option<Uuid>,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub completed_at: Option<chrono::DateTime<chrono::Utc>>,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct OpsLibraryStateResponse {
    pub state: OpsLibraryStateSummaryResponse,
    pub knowledge_generations: Vec<KnowledgeGenerationResponse>,
    pub warnings: Vec<OpsLibraryWarningResponse>,
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct MoveIngestQueueJobRequest {
    pub direction: IngestQueueMoveDirection,
}

#[derive(Debug, Clone, Copy, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum IngestQueueMoveDirection {
    Up,
    Down,
    Top,
    Bottom,
}

#[derive(Debug, Clone, Copy, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum IngestQueueBulkAction {
    RetryRequeue,
    Pause,
    Resume,
    Cancel,
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct BulkIngestQueueActionRequest {
    pub action: IngestQueueBulkAction,
    pub job_ids: Vec<Uuid>,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum IngestQueueBulkResultStatus {
    Applied,
    Skipped,
    Failed,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct IngestQueueBulkResultItem {
    pub job_id: Uuid,
    pub status: IngestQueueBulkResultStatus,
    pub reason_code: Option<String>,
    pub message: Option<String>,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct BulkIngestQueueActionResponse {
    pub queue: IngestQueueResponse,
    pub results: Vec<IngestQueueBulkResultItem>,
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/ops/benchmark-witness", get(get_benchmark_witness))
        .route("/ops/operations/{operation_id}", get(get_async_operation))
        .route("/ops/libraries/{library_id}", get(get_library_state))
        .route("/ops/libraries/{library_id}/dashboard", get(get_library_dashboard))
        .route("/ops/ingest-queue/bulk", post(bulk_ingest_queue_action))
        .route("/ops/ingest-queue/jobs/{job_id}/move", post(move_ingest_queue_job))
        .route("/ops/ingest-queue/jobs/{job_id}/execute", post(execute_ingest_queue_job))
        .route("/ops/ingest-queue/jobs/{job_id}/retry", post(retry_ingest_queue_job))
        .route("/ops/ingest-queue/jobs/{job_id}/pause", post(pause_ingest_queue_job))
        .route("/ops/ingest-queue/jobs/{job_id}/resume", post(resume_ingest_queue_job))
        .route("/ops/ingest-queue/jobs/{job_id}/cancel", post(cancel_ingest_queue_job))
}

#[utoipa::path(
    get,
    path = "/v1/ops/benchmark-witness",
    tag = "ops",
    operation_id = "getBenchmarkWitness",
    responses(
        (status = 200, description = "Typed non-secret process witness", body = BenchmarkWitnessResponse),
        (status = 401, description = "Caller is not authenticated"),
        (status = 403, description = "Caller is not a system-admin browser session"),
        (status = 503, description = "A valid process witness is absent or latched invalid"),
    ),
)]
pub(crate) async fn get_benchmark_witness(
    auth: AuthContext,
    State(state): State<AppState>,
) -> Result<(HeaderMap, Json<BenchmarkWitnessResponse>), ApiError> {
    authorize_benchmark_witness(&auth)?;
    let response = benchmark_witness::snapshot(&state)?;
    let mut headers = HeaderMap::new();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok((headers, Json(response)))
}

/// Operation status and progress of admitted children. With no children,
/// all `progress` counts are zero.
#[derive(Debug, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct AsyncOperationDetailResponse {
    #[serde(flatten)]
    operation: OpsAsyncOperation,
    progress: OpsAsyncOperationProgress,
    /// Recorded admission of a `replace` content mutation. Absent when the
    /// stored identity does not prove one.
    #[serde(skip_serializing_if = "Option::is_none")]
    revision_admission: Option<RevisionAdmissionResponse>,
}

/// The plan and fingerprint recorded on a `replace` content mutation.
#[derive(Debug, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct RevisionAdmissionResponse {
    /// The stored non-empty fingerprint, after proving it is the digest of the
    /// stored identity.
    pub request_fingerprint: String,
    /// `null` exactly when `enrichmentScope` is absent from the stored
    /// identity; otherwise `full` or `text_and_embedding`.
    #[schema(required = true)]
    pub enrichment_scope: Option<EnrichmentScope>,
}

/// The mutation id this operation can prove a revision admission for, or
/// `None` for every other operation kind (which must not pay an extra read).
fn revision_admission_subject(operation: &OpsAsyncOperation) -> Option<Uuid> {
    if operation.operation_kind != "content_mutation"
        || operation.subject_kind.as_deref() != Some("content_mutation")
    {
        return None;
    }
    operation.subject_id
}

fn revision_admission_from_identity(
    operation: &OpsAsyncOperation,
    evidence: content_mutation_repository::ContentMutationAdmissionIdentityRow,
) -> Option<RevisionAdmissionResponse> {
    let library_id = operation.library_id?;
    let verified = admission_repository::verified_revision_admission(
        evidence.request_identity.as_ref(),
        evidence.request_fingerprint.as_deref(),
        operation.workspace_id,
        library_id,
    )?;
    Some(RevisionAdmissionResponse {
        request_fingerprint: verified.request_fingerprint,
        enrichment_scope: verified.enrichment_scope,
    })
}

async fn load_revision_admission(
    state: &AppState,
    operation: &OpsAsyncOperation,
) -> Option<RevisionAdmissionResponse> {
    let subject_id = revision_admission_subject(operation)?;
    let library_id = operation.library_id?;
    let evidence = match content_mutation_repository::get_admission_identity(
        &state.persistence.postgres,
        subject_id,
        operation.workspace_id,
        library_id,
    )
    .await
    {
        Ok(Some(evidence)) => evidence,
        Ok(None) => return None,
        Err(error) => {
            tracing::warn!(
                operation_id = %operation.id,
                mutation_id = %subject_id,
                error = %error,
                "could not read the stored revision admission for the operation; omitting it"
            );
            return None;
        }
    };
    revision_admission_from_identity(operation, evidence)
}

/// Get the status of an asynchronous operation.
///
/// For a batch, check the parent status. Child counts only cover work
/// admitted so far and can change while the batch is running.
#[utoipa::path(
    get,
    path = "/v1/ops/operations/{operationId}",
    tag = "ops",
    operation_id = "getAsyncOperation",
    params(("operationId" = uuid::Uuid, Path, description = "Async operation identifier")),
    responses(
        (status = 200, description = "Async operation detail with aggregated child progress", body = AsyncOperationDetailResponse),
        (status = 401, description = "Caller is not authenticated"),
        (status = 403, description = "Caller is not authorized for the operation"),
        (status = 404, description = "Operation not found"),
    ),
)]
#[tracing::instrument(
    level = "info",
    name = "http.get_async_operation",
    skip_all,
    fields(operation_id = %operation_id)
)]
pub async fn get_async_operation(
    auth: AuthContext,
    State(state): State<AppState>,
    Path(operation_id): Path<Uuid>,
) -> Result<Json<AsyncOperationDetailResponse>, ApiError> {
    // Finished children do not prove that the parent has stopped admitting work.
    let operation =
        load_async_operation_and_authorize(&auth, &state, operation_id, POLICY_OPERATION_READ)
            .await?;
    let progress =
        state.application_services.ops.get_async_operation_progress(&state, operation_id).await?;
    let revision_admission = load_revision_admission(&state, &operation).await;
    Ok(Json(AsyncOperationDetailResponse { operation, progress, revision_admission }))
}

/// Inspect library readiness.
///
/// Returns the library state, knowledge generations and warnings that
/// explain which parts of the library are available.
#[utoipa::path(
    get,
    path = "/v1/ops/libraries/{libraryId}",
    tag = "ops",
    operation_id = "getLibraryState",
    params(("libraryId" = uuid::Uuid, Path, description = "Library identifier")),
    responses(
        (status = 200, description = "Library state snapshot with knowledge generations and warnings", body = OpsLibraryStateResponse),
        (status = 401, description = "Caller is not authenticated"),
        (status = 403, description = "Caller is not authorized for the library"),
        (status = 404, description = "Library not found"),
    ),
)]
#[tracing::instrument(
    level = "info",
    name = "http.get_library_state",
    skip_all,
    fields(library_id = %library_id)
)]
pub async fn get_library_state(
    auth: AuthContext,
    State(state): State<AppState>,
    Path(library_id): Path<Uuid>,
) -> Result<Json<OpsLibraryStateResponse>, ApiError> {
    let _ = load_library_and_authorize(&auth, &state, library_id, POLICY_USAGE_READ).await?;
    let snapshot_with_warnings = state
        .application_services
        .ops
        .get_library_state_snapshot_with_warnings(&state, library_id)
        .await?;
    let snapshot = snapshot_with_warnings.snapshot;
    Ok(Json(OpsLibraryStateResponse {
        state: map_ops_library_state(&snapshot.state),
        knowledge_generations: snapshot
            .knowledge_generations
            .iter()
            .map(map_knowledge_generation)
            .collect(),
        warnings: snapshot_with_warnings.warnings.iter().map(map_ops_warning).collect(),
    }))
}

async fn authorize_job_write(
    auth: &AuthContext,
    state: &AppState,
    job_id: Uuid,
) -> Result<(), ApiError> {
    let job = state.application_services.ingest.get_job(state, job_id).await?;
    authorize_library_permission(auth, job.workspace_id, job.library_id, POLICY_LIBRARY_WRITE)
}

async fn authorize_queue_action(
    auth: &AuthContext,
    state: &AppState,
    job_id: Uuid,
) -> Result<(), ApiError> {
    // The response includes the queue. Check access before the job changes.
    auth.require_any_scope(POLICY_USAGE_READ)?;
    authorize_job_write(auth, state, job_id).await
}

async fn refreshed_queue(
    auth: AuthContext,
    state: AppState,
) -> Result<Json<IngestQueueResponse>, ApiError> {
    list_ingest_queue(
        auth,
        State(state),
        Query(IngestQueueQuery { workspace_id: None, library_id: None }),
    )
    .await
}

/// Reorder a queued or paused job.
///
/// Move the job one position `up` or `down`, or send it to the `top`
/// or `bottom` of the queue.
#[utoipa::path(
    post,
    path = "/v1/ops/ingest-queue/jobs/{jobId}/move",
    tag = "ops",
    operation_id = "moveIngestQueueJob",
    params(("jobId" = uuid::Uuid, Path, description = "Queued or paused ingest job identifier")),
    request_body = MoveIngestQueueJobRequest,
    responses(
        (status = 200, description = "Updated active ingest queue", body = IngestQueueResponse),
        (status = 400, description = "Job is not queued/paused or direction is invalid"),
        (status = 401, description = "Authentication, queue read access or library write access is missing"),
        (status = 403, description = "Request policy forbids queue changes"),
        (status = 404, description = "Job not found"),
    ),
)]
#[tracing::instrument(level = "info", name = "http.move_ingest_queue_job", skip_all, fields(job_id = %job_id))]
pub async fn move_ingest_queue_job(
    auth: AuthContext,
    State(state): State<AppState>,
    Path(job_id): Path<Uuid>,
    Json(payload): Json<MoveIngestQueueJobRequest>,
) -> Result<Json<IngestQueueResponse>, ApiError> {
    authorize_queue_action(&auth, &state, job_id).await?;
    let moved = ingest_repository::move_queued_ingest_job(
        &state.persistence.postgres,
        job_id,
        map_move_direction(payload.direction),
    )
    .await
    .map_err(|error| ApiError::internal_with_log(error, "internal"))?;
    if moved.is_none() {
        return Err(ApiError::BadRequest(
            "Only queued or paused jobs can be reordered".to_string(),
        ));
    }
    refreshed_queue(auth, state).await
}

/// Run a specific queued job.
///
/// Returns only this job and its latest attempt. Requires library write
/// access, not queue read access. A worker cannot claim a leased job again.
#[utoipa::path(
    post,
    path = "/v1/ops/ingest-queue/jobs/{jobId}/execute",
    tag = "ops",
    operation_id = "executeIngestQueueJob",
    params(("jobId" = uuid::Uuid, Path, description = "Queued ingest job identifier")),
    responses(
        (status = 200, description = "Executed ingest job with its latest attempt and async operation", body = IngestJobResponse),
        (status = 400, description = "Job is not queued"),
        (status = 401, description = "Authentication or library write access is missing"),
        (status = 403, description = "Request policy forbids job execution"),
        (status = 404, description = "Job not found"),
        (status = 409, description = "Job has no admitted mutation origin or is already leased"),
    ),
)]
#[tracing::instrument(level = "info", name = "http.execute_ingest_queue_job", skip_all, fields(job_id = %job_id))]
pub async fn execute_ingest_queue_job(
    auth: AuthContext,
    State(state): State<AppState>,
    Path(job_id): Path<Uuid>,
) -> Result<Json<IngestJobResponse>, ApiError> {
    authorize_job_write(&auth, &state, job_id).await?;
    state.application_services.ingest.execute_job(&state, job_id, "ops-execute").await?;
    // Execution returns only this job and does not require queue access.
    let handle = state.application_services.ingest.get_job_handle(&state, job_id).await?;
    Ok(Json(map_job_handle(&state, handle).await?))
}

/// Requeue an ingest job.
///
/// A queued or paused job can be retried. A leased job must have a stale
/// lease before it can return to the queue.
#[utoipa::path(
    post,
    path = "/v1/ops/ingest-queue/jobs/{jobId}/retry",
    tag = "ops",
    operation_id = "retryIngestQueueJob",
    params(("jobId" = uuid::Uuid, Path, description = "Queued, paused, or stale leased ingest job identifier")),
    responses(
        (status = 200, description = "Updated active ingest queue", body = IngestQueueResponse),
        (status = 400, description = "Job cannot be requeued from the ingest queue"),
        (status = 401, description = "Authentication, queue read access or library write access is missing"),
        (status = 403, description = "Request policy forbids queue changes"),
        (status = 404, description = "Job not found"),
    ),
)]
#[tracing::instrument(level = "info", name = "http.retry_ingest_queue_job", skip_all, fields(job_id = %job_id))]
pub async fn retry_ingest_queue_job(
    auth: AuthContext,
    State(state): State<AppState>,
    Path(job_id): Path<Uuid>,
) -> Result<Json<IngestQueueResponse>, ApiError> {
    authorize_queue_action(&auth, &state, job_id).await?;
    state.application_services.ingest.retry_job(&state, job_id, None).await?;
    refreshed_queue(auth, state).await
}

/// Apply one queue action to multiple jobs.
///
/// Inspect `results` for each job: a successful response can include
/// skipped or failed actions alongside applied changes.
#[utoipa::path(
    post,
    path = "/v1/ops/ingest-queue/bulk",
    tag = "ops",
    operation_id = "bulkIngestQueueAction",
    request_body = BulkIngestQueueActionRequest,
    responses(
        (status = 200, description = "Bulk action result and refreshed active ingest queue", body = BulkIngestQueueActionResponse),
        (status = 401, description = "Authentication or queue read access is missing"),
    ),
)]
#[tracing::instrument(level = "info", name = "http.bulk_ingest_queue_action", skip_all, fields(action = ?payload.action, selected = payload.job_ids.len()))]
pub async fn bulk_ingest_queue_action(
    auth: AuthContext,
    State(state): State<AppState>,
    Json(payload): Json<BulkIngestQueueActionRequest>,
) -> Result<Json<BulkIngestQueueActionResponse>, ApiError> {
    auth.require_any_scope(POLICY_USAGE_READ)?;
    // IRG-203 SITE-4: the sequential fan-out mutates one job at a time. Run in
    // the caller future, an abort mid-loop applied some jobs and silently
    // dropped the rest. Detach the whole loop + refreshed list; awaiting the
    // handle keeps the reply shape, while an abort detaches so every selected
    // job is still applied.
    //
    // The detached task owns a parent `ops_async_operation`: it creates it
    // before the fan-out and finalizes it (`ready`/`failed`) when the fan-out
    // returns, so an abort cannot leave untracked in-flight work. The row is
    // created inside the detached task, not by the caller — a row created by
    // the caller and then stranded by a caller abort would be the very class
    // bug this fixes. Its scope comes from the first selected job that loads;
    // a selection with no loadable job mutates nothing, so it creates no
    // parent. The response shape is deliberately unchanged: the operation is a
    // tracking parent, not a new contract.
    let span = tracing::Span::current();
    let auth_for_task = auth.clone();
    let state_for_task = state.clone();
    let action = payload.action;
    let job_ids = payload.job_ids;

    let response = spawn_detached_awaited(
        Box::pin(async move {
            let parent_id = match first_loadable_job_scope(&state_for_task, &job_ids).await {
                Some((workspace_id, library_id)) => {
                    match state_for_task
                        .application_services
                        .ops
                        .create_library_fan_out_operation(
                            &state_for_task,
                            workspace_id,
                            library_id,
                            Some(auth_for_task.principal_id),
                            "bulk_ingest_queue_action",
                        )
                        .await
                    {
                        Ok(operation) => Some(operation.id),
                        Err(error) => {
                            tracing::error!(
                                error = %error,
                                "failed to create bulk ingest queue action parent operation"
                            );
                            None
                        }
                    }
                }
                None => None,
            };
            let mut finalizer = DetachedFinalizerGuard::new({
                let state = state_for_task.clone();
                move || {
                    let Some(parent_id) = parent_id else {
                        return;
                    };
                    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
                        tracing::warn!(
                            %parent_id,
                            "bulk ingest queue action aborted with no runtime to finalize its parent operation"
                        );
                        return;
                    };
                    runtime.spawn(async move {
                        if let Err(error) = state
                            .application_services
                            .ops
                            .settle_fan_out_parent_from_children(
                                &state,
                                parent_id,
                                crate::services::ops::service::FanOutParentSettle {
                                    fallback_failure_code: Some("bulk_action_aborted"),
                                    childless_status: None,
                                    detail: None,
                                    guard: ops_repository::FanOutSettleGuard::InFlight,
                                },
                            )
                            .await
                        {
                            tracing::error!(
                                %parent_id,
                                error = %error,
                                "abort guard failed to fail bulk ingest queue action parent operation"
                            );
                        }
                    });
                }
            });

            let response = async {
                let mut results = Vec::with_capacity(job_ids.len());
                for job_id in job_ids {
                    let result =
                        apply_bulk_queue_action(&auth_for_task, &state_for_task, action, job_id)
                            .await;
                    results.push(result);
                    // One-shot probe: the first item consumes it, so this pauses
                    // after the first application only. Compiled out of production.
                    #[cfg(feature = "test-support")]
                    {
                        crate::shared::cancellation::one_shot_pause_probe::pause().await;
                    }
                }
                let queue = refreshed_queue(auth_for_task, state_for_task.clone()).await?.0;
                Ok::<_, ApiError>(BulkIngestQueueActionResponse { queue, results })
            }
            .await;

            if let Some(parent_id) = parent_id {
                let failed_items = response.as_ref().map_or(0, |body| {
                    body.results
                        .iter()
                        .filter(|item| matches!(item.status, IngestQueueBulkResultStatus::Failed))
                        .count()
                });
                let (childless_status, fallback_failure_code) =
                    bulk_parent_terminal(response.is_err(), failed_items);
                match state_for_task
                    .application_services
                    .ops
                    .settle_fan_out_parent_from_children(
                        &state_for_task,
                        parent_id,
                        crate::services::ops::service::FanOutParentSettle {
                            fallback_failure_code: fallback_failure_code.as_deref(),
                            childless_status: Some(childless_status),
                            detail: None,
                            guard: ops_repository::FanOutSettleGuard::InFlight,
                        },
                    )
                    .await
                {
                    Ok(_) => finalizer.disarm(),
                    Err(error) => tracing::error!(
                        %parent_id,
                        error = %error,
                        "failed to settle bulk ingest queue action parent operation; the abort guard will mark it failed"
                    ),
                }
            }

            response
        }),
        span,
    )
    .await
    .map_err(|join_error| {
        tracing::error!(
            error = %join_error,
            "detached bulk ingest queue action task did not join"
        );
        ApiError::internal_with_log(
            join_error,
            "detached bulk ingest queue action task join failed",
        )
    })??;
    Ok(Json(response))
}

/// Resolves the workspace/library a bulk queue action's parent operation is
/// scoped to from the first selected job that loads.
///
/// Returns `None` only when no selected job can be loaded at all: the fan-out
/// then mutates nothing, so there is no in-flight work to track and no parent
/// row to create.
async fn first_loadable_job_scope(state: &AppState, job_ids: &[Uuid]) -> Option<(Uuid, Uuid)> {
    for job_id in job_ids {
        if let Ok(job) = state.application_services.ingest.get_job(state, *job_id).await {
            return Some((job.workspace_id, job.library_id));
        }
    }
    None
}

/// Terminal `(status, failure_code)` for a bulk fan-out's tracking parent.
///
/// The parent must never claim `ready` when the fan-out itself errored or any
/// selected job failed: per-item outcomes live in the response body, but the
/// operation row is what direct SQL and metrics readers see.
fn bulk_parent_terminal(
    internal_error: bool,
    failed_items: usize,
) -> (&'static str, Option<String>) {
    if internal_error {
        (ASYNC_OP_STATUS_FAILED, Some("bulk_action_failed".to_string()))
    } else if failed_items > 0 {
        (ASYNC_OP_STATUS_FAILED, Some("bulk_action_partial_failure".to_string()))
    } else {
        (ASYNC_OP_STATUS_READY, None)
    }
}

async fn apply_bulk_queue_action(
    auth: &AuthContext,
    state: &AppState,
    action: IngestQueueBulkAction,
    job_id: Uuid,
) -> IngestQueueBulkResultItem {
    let job = match state.application_services.ingest.get_job(state, job_id).await {
        Ok(job) => job,
        Err(ApiError::NotFound(_)) => {
            return bulk_result(
                job_id,
                IngestQueueBulkResultStatus::Failed,
                Some("not_found"),
                Some("Job was not found".to_string()),
            );
        }
        Err(error) => {
            return bulk_result(
                job_id,
                IngestQueueBulkResultStatus::Failed,
                Some("load_failed"),
                Some(error.to_string()),
            );
        }
    };

    if authorize_library_permission(auth, job.workspace_id, job.library_id, POLICY_LIBRARY_WRITE)
        .is_err()
    {
        return bulk_result(
            job_id,
            IngestQueueBulkResultStatus::Failed,
            Some("forbidden"),
            Some("Caller cannot mutate this job's library".to_string()),
        );
    }

    let action_result = match action {
        IngestQueueBulkAction::RetryRequeue => {
            state.application_services.ingest.retry_job(state, job_id, None).await.map(|_| ())
        }
        IngestQueueBulkAction::Pause => {
            state.application_services.ingest.pause_job(state, job_id).await
        }
        IngestQueueBulkAction::Resume => {
            state.application_services.ingest.resume_job(state, job_id).await
        }
        IngestQueueBulkAction::Cancel => {
            state.application_services.ingest.cancel_job(state, job_id).await
        }
    };

    match action_result {
        Ok(()) => bulk_result(job_id, IngestQueueBulkResultStatus::Applied, None, None),
        Err(ApiError::BadRequest(message) | ApiError::Conflict(message)) => bulk_result(
            job_id,
            IngestQueueBulkResultStatus::Skipped,
            Some(ineligible_reason_code(action, job.queue_state.as_str())),
            Some(message),
        ),
        Err(error) => bulk_result(
            job_id,
            IngestQueueBulkResultStatus::Failed,
            Some("mutation_failed"),
            Some(error.to_string()),
        ),
    }
}

fn bulk_result(
    job_id: Uuid,
    status: IngestQueueBulkResultStatus,
    reason_code: Option<&str>,
    message: Option<String>,
) -> IngestQueueBulkResultItem {
    IngestQueueBulkResultItem {
        job_id,
        status,
        reason_code: reason_code.map(str::to_string),
        message,
    }
}

fn ineligible_reason_code(action: IngestQueueBulkAction, queue_state: &str) -> &'static str {
    match (action, queue_state) {
        (_, "completed") => "terminal_completed",
        (_, "canceled") => "terminal_canceled",
        (IngestQueueBulkAction::RetryRequeue, "failed") => "terminal_failed",
        (IngestQueueBulkAction::RetryRequeue, "leased") => "lease_not_stale",
        (IngestQueueBulkAction::Pause, _) => "not_pausable",
        (IngestQueueBulkAction::Resume, _) => "not_resumable",
        (IngestQueueBulkAction::Cancel, _) => "not_cancelable",
        _ => "not_eligible",
    }
}

/// Pause an ingest job.
///
/// Only queued or running jobs can be paused. The response includes the
/// refreshed queue.
#[utoipa::path(
    post,
    path = "/v1/ops/ingest-queue/jobs/{jobId}/pause",
    tag = "ops",
    operation_id = "pauseIngestQueueJob",
    params(("jobId" = uuid::Uuid, Path, description = "Queued or running ingest job identifier")),
    responses(
        (status = 200, description = "Updated active ingest queue", body = IngestQueueResponse),
        (status = 400, description = "Job is not queued or running"),
        (status = 401, description = "Authentication, queue read access or library write access is missing"),
        (status = 403, description = "Request policy forbids queue changes"),
        (status = 404, description = "Job not found"),
    ),
)]
#[tracing::instrument(level = "info", name = "http.pause_ingest_queue_job", skip_all, fields(job_id = %job_id))]
pub async fn pause_ingest_queue_job(
    auth: AuthContext,
    State(state): State<AppState>,
    Path(job_id): Path<Uuid>,
) -> Result<Json<IngestQueueResponse>, ApiError> {
    authorize_queue_action(&auth, &state, job_id).await?;
    state.application_services.ingest.pause_job(&state, job_id).await?;
    refreshed_queue(auth, state).await
}

/// Resume a paused ingest job.
///
/// Returns the job to the queue for a worker to pick up. It does not
/// wait for processing to finish.
#[utoipa::path(
    post,
    path = "/v1/ops/ingest-queue/jobs/{jobId}/resume",
    tag = "ops",
    operation_id = "resumeIngestQueueJob",
    params(("jobId" = uuid::Uuid, Path, description = "Paused ingest job identifier")),
    responses(
        (status = 200, description = "Updated active ingest queue", body = IngestQueueResponse),
        (status = 400, description = "Job is not paused"),
        (status = 401, description = "Authentication, queue read access or library write access is missing"),
        (status = 403, description = "Request policy forbids queue changes"),
        (status = 404, description = "Job not found"),
    ),
)]
#[tracing::instrument(level = "info", name = "http.resume_ingest_queue_job", skip_all, fields(job_id = %job_id))]
pub async fn resume_ingest_queue_job(
    auth: AuthContext,
    State(state): State<AppState>,
    Path(job_id): Path<Uuid>,
) -> Result<Json<IngestQueueResponse>, ApiError> {
    authorize_queue_action(&auth, &state, job_id).await?;
    state.application_services.ingest.resume_job(&state, job_id).await?;
    refreshed_queue(auth, state).await
}

/// Cancel an active ingest job.
///
/// The response contains the refreshed queue. Jobs that have already
/// reached a terminal state cannot be canceled.
#[utoipa::path(
    post,
    path = "/v1/ops/ingest-queue/jobs/{jobId}/cancel",
    tag = "ops",
    operation_id = "cancelIngestQueueJob",
    params(("jobId" = uuid::Uuid, Path, description = "Active ingest job identifier")),
    responses(
        (status = 200, description = "Updated active ingest queue", body = IngestQueueResponse),
        (status = 400, description = "Job is already terminal"),
        (status = 401, description = "Authentication, queue read access or library write access is missing"),
        (status = 403, description = "Request policy forbids queue changes"),
        (status = 404, description = "Job not found"),
    ),
)]
#[tracing::instrument(level = "info", name = "http.cancel_ingest_queue_job", skip_all, fields(job_id = %job_id))]
pub async fn cancel_ingest_queue_job(
    auth: AuthContext,
    State(state): State<AppState>,
    Path(job_id): Path<Uuid>,
) -> Result<Json<IngestQueueResponse>, ApiError> {
    authorize_queue_action(&auth, &state, job_id).await?;
    state.application_services.ingest.cancel_job(&state, job_id).await?;
    refreshed_queue(auth, state).await
}

/// Get the library dashboard.
///
/// Returns document status counts, graph coverage, recent documents,
/// web import summaries and items that need attention.
#[utoipa::path(
    get,
    path = "/v1/ops/libraries/{libraryId}/dashboard",
    tag = "ops",
    operation_id = "getLibraryDashboard",
    params(("libraryId" = uuid::Uuid, Path, description = "Library identifier")),
    responses(
        (status = 200, description = "Library dashboard surface (aggregated document metrics, attention items, recent documents, graph, web run summaries)", body = DashboardSurface),
        (status = 401, description = "Caller is not authenticated"),
        (status = 403, description = "Caller is not authorized for the library"),
        (status = 404, description = "Library not found"),
    ),
)]
#[tracing::instrument(
    level = "info",
    name = "http.get_library_dashboard",
    skip_all,
    fields(library_id = %library_id, elapsed_ms)
)]
pub async fn get_library_dashboard(
    auth: AuthContext,
    State(state): State<AppState>,
    Path(library_id): Path<Uuid>,
) -> Result<Json<DashboardSurface>, ApiError> {
    let started_at = std::time::Instant::now();
    let span = tracing::Span::current();
    let _ = load_library_and_authorize(&auth, &state, library_id, POLICY_USAGE_READ).await?;

    // Bounded fetch — no more `list_documents` enumeration.
    // Top 6 recent entries for the "Recent documents" strip + the
    // aggregate status counts for the dashboard tiles. The old path
    // spent ~7.5 s on a 5k-doc library because it enumerated every
    // document through the 6-call prefetch pipeline for stats that
    // are a single `COUNT(*) FILTER (...)` away.
    let recent_page_command = crate::services::content::service::ListDocumentsPageCommand {
        library_id,
        include_deleted: false,
        cursor: None,
        limit: 6,
        search: None,
        normalized_search: None,
        search_statuses: Vec::new(),
        filters: Default::default(),
        search_ranges: Default::default(),
        snapshot_at: chrono::Utc::now(),
        sort: crate::infra::repositories::content_document_list_repository::DocumentListSortColumn::CreatedAt,
        sort_desc: true,
        status_filter: Vec::new(),
        id_filter: None,
        include_status_counts: false,
    };
    let (recent_page, recent_web_runs, dashboard_snapshot, mut knowledge_generations) = tokio::try_join!(
        state.application_services.content.list_documents_page(&state, recent_page_command),
        state.application_services.web_ingest.list_runs(&state, library_id, 6),
        async {
            crate::infra::repositories::content_document_list_repository::load_library_dashboard_snapshot(
                &state.persistence.postgres,
                library_id,
            )
            .await
            .map_err(|e| ApiError::internal_with_log(e, "internal"))
        },
        state.application_services.knowledge.list_library_generations(&state, library_id),
    )?;
    knowledge_generations.sort_by(|left, right| {
        right.created_at.cmp(&left.created_at).then_with(|| right.id.cmp(&left.id))
    });
    let knowledge_summary =
        crate::services::knowledge::service::build_library_summary_from_dashboard_snapshot(
            library_id,
            &dashboard_snapshot,
            knowledge_generations.first().cloned(),
        );
    let ops_snapshot_with_warnings = state
        .application_services
        .ops
        .get_library_state_snapshot_with_warnings_from_dashboard_snapshot(
            &state,
            library_id,
            &dashboard_snapshot,
            knowledge_generations,
        )
        .await?;
    let ops_warnings = ops_snapshot_with_warnings.warnings;
    let ops_snapshot = ops_snapshot_with_warnings.snapshot;

    let recent_documents: Vec<DocumentSummary> =
        recent_page.items.into_iter().map(map_list_entry_to_dashboard_summary).collect();
    let warnings = map_operator_warnings(&ops_warnings, &ops_snapshot.state);
    let graph = map_graph_surface(&knowledge_summary, &ops_snapshot.state, warnings.first());
    let attention = build_attention_items_bounded(
        &ops_snapshot.state,
        &ops_warnings,
        &graph,
        &recent_documents,
    );
    span.record("elapsed_ms", started_at.elapsed().as_millis() as u64);

    Ok(Json(DashboardSurface {
        document_metrics: dashboard_snapshot.metrics,
        recent_documents,
        recent_web_runs: recent_web_runs.into_iter().map(map_web_run_summary).collect(),
        graph,
        attention,
        warnings,
    }))
}

/// Builds a `DocumentSummary` for the dashboard "Recent documents" strip
/// from a slim `ContentDocumentListEntry`. Fields that require a per-document
/// knowledge revision fetch are omitted — the dashboard surface does not
/// display them on this card.
fn map_list_entry_to_dashboard_summary(
    entry: crate::services::content::service::ContentDocumentListEntry,
) -> DocumentSummary {
    DocumentSummary {
        id: entry.id,
        workspace_id: Some(entry.workspace_id),
        library_id: Some(entry.library_id),
        file_name: entry.file_name,
        file_type: entry.file_type,
        file_size: entry.file_size,
        uploaded_at: entry.uploaded_at,
        status: entry.status,
        readiness: entry.readiness,
        stage_label: entry.stage,
        progress_percent: entry.progress_percent,
        cost_usd: None,
        failure_message: entry.failure_message.or(entry.failure_code),
        can_retry: entry.retryable,
        prepared_segment_count: None,
        technical_fact_count: None,
        source_format: None,
    }
}

fn build_attention_items_bounded(
    ops_state: &OpsLibraryState,
    warnings: &[OpsLibraryWarning],
    graph: &GraphSurface,
    recent_documents: &[DocumentSummary],
) -> Vec<DashboardAttentionItem> {
    let mut attention = Vec::new();
    let graph_coverage_gap_count = usize::try_from(graph.graph_sparse_document_count).unwrap_or(0);

    if ops_state.failed_document_count > 0 {
        attention.push(DashboardAttentionItem {
            code: "failed_documents".to_string(),
            title: "Failed documents need review".to_string(),
            detail: format!(
                "Open the {} failed documents, review each error, and retry processing or replace the source file.",
                ops_state.failed_document_count
            ),
            route_path: "/documents?status=failed".to_string(),
            level: MessageLevel::Error,
        });
    }

    if graph_coverage_gap_count > 0 {
        attention.push(DashboardAttentionItem {
            code: "graph_coverage_gap".to_string(),
            title: "Graph coverage remains partial".to_string(),
            detail: format!(
                "{graph_coverage_gap_count} ready documents are missing graph coverage. Open them and reprocess the affected files."
            ),
            route_path: "/documents?status=graphgap".to_string(),
            level: MessageLevel::Warning,
        });
    }

    if let Some(document) = recent_documents.iter().find(|document| document.can_retry) {
        attention.push(DashboardAttentionItem {
            code: "retryable_document".to_string(),
            title: "A document can be retried".to_string(),
            detail: "Open this document and retry its processing.".to_string(),
            route_path: format!("/documents?documentId={}", document.id),
            level: MessageLevel::Warning,
        });
    }

    attention.extend(warnings.iter().map(map_attention_item));
    attention.sort_by(|left, right| {
        attention_priority(right.level)
            .cmp(&attention_priority(left.level))
            .then_with(|| left.code.cmp(&right.code))
    });
    attention.dedup_by(|left, right| left.code == right.code);
    attention.truncate(6);
    attention
}

fn map_ops_library_state(state: &OpsLibraryState) -> OpsLibraryStateSummaryResponse {
    OpsLibraryStateSummaryResponse {
        library_id: state.library_id,
        queue_depth: state.queue_depth,
        running_attempts: state.running_attempts,
        readable_document_count: state.readable_document_count,
        failed_document_count: state.failed_document_count,
        degraded_state: state.degraded_state.clone(),
        latest_knowledge_generation_id: state.latest_knowledge_generation_id,
        knowledge_generation_state: state.knowledge_generation_state.clone(),
        last_recomputed_at: state.last_recomputed_at,
    }
}

fn map_knowledge_generation(
    generation: &KnowledgeLibraryGeneration,
) -> KnowledgeGenerationResponse {
    KnowledgeGenerationResponse {
        id: generation.id,
        library_id: generation.library_id,
        generation_kind: generation.generation_kind.clone(),
        generation_state: generation.generation_state.clone(),
        source_revision_id: generation.source_revision_id,
        created_at: generation.created_at,
        completed_at: generation.completed_at,
    }
}

fn map_ops_warning(warning: &OpsLibraryWarning) -> OpsLibraryWarningResponse {
    OpsLibraryWarningResponse {
        id: warning.id,
        library_id: warning.library_id,
        warning_kind: warning.warning_kind.clone(),
        severity: warning.severity.clone(),
        created_at: warning.created_at,
        resolved_at: warning.resolved_at,
    }
}

fn map_attention_item(warning: &OpsLibraryWarning) -> DashboardAttentionItem {
    let (title, detail, route_path) = match warning.warning_kind.as_str() {
        // The affected revisions are `ready` by derived status — that is the
        // whole complaint: they are offered as searchable and hold no chunk
        // vectors. So the destination cannot be a status: `vectorgap` is the
        // documents-screen bucket that resolves to exactly this set, the same
        // list the count above is taken from. On a 2200-document library the
        // ready list held the answer and buried it.
        "vector_index_gap" => (
            "Ready documents are missing their vectors",
            "Open the documents whose vectors are missing and reprocess them.",
            "/documents?status=vectorgap",
        ),
        // The same permanent hole in the graph plane: ready documents the active
        // projection does not cover. `graphgap` resolves to exactly that set —
        // the same documents the `graphSparse` counter counts — matching the
        // dashboard attention item this warning is deduped against by code. The
        // ready list was a superset, so it buried the answer among documents
        // that were already covered.
        "graph_coverage_gap" => (
            "Graph coverage remains partial",
            "Open the documents missing graph coverage and reprocess them.",
            "/documents?status=graphgap",
        ),
        "queue_not_progressing" => (
            "Ingest queue is not progressing",
            "Open the ingest queue and resume, retry, or cancel the jobs that are blocking progress.",
            "/admin/queue",
        ),
        "failed_rebuilds" => (
            "Recent rebuild failed",
            "Open failed documents, review the processing error, and retry or replace the affected file.",
            "/documents?status=failed",
        ),
        "bundle_assembly_failures" => (
            "Context bundle assembly failed",
            "Open the Assistant and retry the failed question. If it fails again, review the library AI configuration.",
            "/assistant",
        ),
        _ => (
            "Operator warning",
            "Open the document list and review the library for failed or stalled processing.",
            "/documents",
        ),
    };

    DashboardAttentionItem {
        code: warning.warning_kind.clone(),
        title: title.to_string(),
        detail: detail.to_string(),
        route_path: route_path.to_string(),
        level: severity_level(&warning.severity),
    }
}

fn map_operator_warnings(
    warnings: &[OpsLibraryWarning],
    ops_state: &OpsLibraryState,
) -> Vec<OperatorWarning> {
    let mut mapped = warnings
        .iter()
        .map(|warning| OperatorWarning {
            code: warning.warning_kind.clone(),
            level: severity_level(&warning.severity),
            title: humanize_warning_kind(&warning.warning_kind),
            detail: format!(
                "Library {} reported {} at {}.",
                warning.library_id,
                warning.warning_kind.replace('_', " "),
                warning.created_at.to_rfc3339()
            ),
        })
        .collect::<Vec<_>>();

    if ops_state.degraded_state != "healthy" {
        mapped.insert(
            0,
            OperatorWarning {
                code: format!("library_{}", ops_state.degraded_state),
                level: if matches!(
                    ops_state.degraded_state.as_str(),
                    "degraded" | "processing" | "rebuilding"
                ) {
                    MessageLevel::Warning
                } else {
                    MessageLevel::Error
                },
                title: humanize_warning_kind(&format!("library_{}", ops_state.degraded_state)),
                detail: format!(
                    "Queue depth: {}. Running attempts: {}. Failed documents: {}.",
                    ops_state.queue_depth,
                    ops_state.running_attempts,
                    ops_state.failed_document_count
                ),
            },
        );
    }

    mapped
}

fn map_graph_surface(
    summary: &KnowledgeLibrarySummary,
    ops_state: &OpsLibraryState,
    first_warning: Option<&OperatorWarning>,
) -> GraphSurface {
    let status = summary.graph_status;

    let convergence_status = match status {
        GraphStatus::Ready => Some(GraphConvergenceStatus::Current),
        GraphStatus::Partial | GraphStatus::Building | GraphStatus::Rebuilding => {
            Some(GraphConvergenceStatus::Partial)
        }
        GraphStatus::Failed | GraphStatus::Stale => Some(GraphConvergenceStatus::Degraded),
        GraphStatus::Empty => None,
    };

    GraphSurface {
        library_id: summary.library_id,
        status,
        convergence_status,
        warning: first_warning.map(|warning| warning.detail.clone()),
        node_count: saturating_i32_from_i64(summary.node_count),
        relation_count: saturating_i32_from_i64(summary.edge_count),
        edge_count: saturating_i32_from_i64(summary.edge_count),
        graph_ready_document_count: saturating_i32_from_i64(summary.graph_ready_document_count),
        graph_sparse_document_count: saturating_i32_from_i64(summary.graph_sparse_document_count),
        typed_fact_document_count: saturating_i32_from_i64(summary.typed_fact_document_count),
        updated_at: Some(summary.updated_at),
        nodes: Vec::new(),
        edges: Vec::new(),
        readiness_summary: Some(GraphReadinessSummary {
            library_id: summary.library_id,
            document_counts_by_status: summary
                .document_counts_by_status
                .iter()
                .map(|(key, value)| (key.clone(), *value))
                .collect(),
            graph_ready_document_count: summary.graph_ready_document_count,
            graph_sparse_document_count: summary.graph_sparse_document_count,
            typed_fact_document_count: summary.typed_fact_document_count,
            latest_generation: summary.latest_generation.as_ref().map(|generation| {
                GraphGenerationSummary {
                    generation_id: Some(generation.id),
                    active_graph_generation: 1,
                    degraded_state: Some(ops_state.degraded_state.clone()),
                    updated_at: generation.completed_at.or(Some(generation.created_at)),
                }
            }),
            updated_at: Some(summary.updated_at),
        }),
    }
}

fn map_web_run_summary(summary: ingest::WebIngestRunSummary) -> WebIngestRunSummary {
    WebIngestRunSummary {
        run_id: summary.run_id,
        library_id: summary.library_id,
        mode: summary.mode,
        boundary_policy: summary.boundary_policy,
        max_depth: summary.max_depth,
        max_pages: summary.max_pages,
        crawl_filter: map_contract_web_url_filter(summary.crawl_filter),
        materialization_filter: map_contract_web_url_filter(summary.materialization_filter),
        run_state: map_web_run_state(&summary.run_state),
        seed_url: summary.seed_url,
        counts: WebRunCounts {
            discovered: saturating_i32_from_i64(summary.counts.discovered),
            eligible: saturating_i32_from_i64(summary.counts.eligible),
            processed: saturating_i32_from_i64(summary.counts.processed),
            queued: saturating_i32_from_i64(summary.counts.queued),
            processing: saturating_i32_from_i64(summary.counts.processing),
            duplicates: saturating_i32_from_i64(summary.counts.duplicates),
            excluded: saturating_i32_from_i64(summary.counts.excluded),
            blocked: saturating_i32_from_i64(summary.counts.blocked),
            failed: saturating_i32_from_i64(summary.counts.failed),
            canceled: saturating_i32_from_i64(summary.counts.canceled),
        },
        last_activity_at: summary.last_activity_at,
    }
}

fn map_contract_web_url_filter(
    filter: crate::shared::web::ingest::WebIngestUrlFilter,
) -> ironrag_contracts::documents::WebIngestUrlFilter {
    ironrag_contracts::documents::WebIngestUrlFilter {
        allow_patterns: filter.allow_patterns.into_iter().map(map_contract_web_pattern).collect(),
        block_patterns: filter.block_patterns.into_iter().map(map_contract_web_pattern).collect(),
    }
}

fn map_contract_web_pattern(
    pattern: crate::shared::web::ingest::WebIngestPattern,
) -> ironrag_contracts::documents::WebIngestPattern {
    ironrag_contracts::documents::WebIngestPattern {
        kind: pattern.kind,
        value: pattern.value,
        source: pattern.source,
    }
}

const fn map_move_direction(
    direction: IngestQueueMoveDirection,
) -> ingest_repository::QueueMoveDirection {
    match direction {
        IngestQueueMoveDirection::Up => ingest_repository::QueueMoveDirection::Up,
        IngestQueueMoveDirection::Down => ingest_repository::QueueMoveDirection::Down,
        IngestQueueMoveDirection::Top => ingest_repository::QueueMoveDirection::Top,
        IngestQueueMoveDirection::Bottom => ingest_repository::QueueMoveDirection::Bottom,
    }
}

fn severity_level(value: &str) -> MessageLevel {
    match value {
        "error" => MessageLevel::Error,
        "warning" => MessageLevel::Warning,
        _ => MessageLevel::Info,
    }
}

fn map_web_run_state(value: &str) -> WebIngestRunState {
    match value {
        "accepted" => WebIngestRunState::Accepted,
        "discovering" => WebIngestRunState::Discovering,
        "completed" => WebIngestRunState::Completed,
        "completed_partial" => WebIngestRunState::CompletedPartial,
        "failed" => WebIngestRunState::Failed,
        "canceled" => WebIngestRunState::Canceled,
        _ => WebIngestRunState::Processing,
    }
}

fn humanize_warning_kind(value: &str) -> String {
    value
        .split('_')
        .filter(|segment| !segment.is_empty())
        .map(|segment| {
            let mut chars = segment.chars();
            chars.next().map_or_else(String::new, |first| {
                format!("{}{}", first.to_ascii_uppercase(), chars.as_str())
            })
        })
        .collect::<Vec<_>>()
        .join(" ")
}

const fn attention_priority(level: MessageLevel) -> u8 {
    match level {
        MessageLevel::Error => 3,
        MessageLevel::Warning => 2,
        MessageLevel::Info => 1,
    }
}

fn saturating_i32_from_i64(value: i64) -> i32 {
    i32::try_from(value).unwrap_or_else(|_| if value.is_negative() { i32::MIN } else { i32::MAX })
}

#[cfg(test)]
#[path = "ops_tests.rs"]
mod tests;

#[cfg(test)]
mod cancellation_tests {
    use super::*;

    #[test]
    fn bulk_parent_terminal_fails_on_internal_error_or_any_failed_item() {
        assert_eq!(bulk_parent_terminal(false, 0), (ASYNC_OP_STATUS_READY, None));
        assert_eq!(
            bulk_parent_terminal(false, 2),
            (ASYNC_OP_STATUS_FAILED, Some("bulk_action_partial_failure".to_string()))
        );
        assert_eq!(
            bulk_parent_terminal(true, 0),
            (ASYNC_OP_STATUS_FAILED, Some("bulk_action_failed".to_string()))
        );
    }
}
