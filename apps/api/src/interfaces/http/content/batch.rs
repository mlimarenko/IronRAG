use std::sync::Arc;
use std::time::Duration;

use axum::{Json, extract::State, http::StatusCode};
use futures::stream::StreamExt;
use serde::{Deserialize, Serialize};
use tracing::{Instrument, Span, error, info, warn};
use uuid::Uuid;

use crate::{
    app::state::AppState,
    domains::{
        content::EnrichmentScope,
        ops::{ASYNC_OP_STATUS_FAILED, ASYNC_OP_STATUS_READY, DocumentBatchKind},
    },
    infra::repositories::{
        admission_repository::AdmissionSource, content_document_head_repository,
        content_document_repository, content_mutation_repository, ingest_repository,
        ops_repository,
    },
    interfaces::http::{
        auth::AuthContext,
        authorization::{
            AuthorizedContentDocument, POLICY_DOCUMENTS_WRITE, load_content_document_and_authorize,
        },
        router_support::ApiError,
    },
    services::{
        content::service::{
            AdmitMutationCommand, ContentMutationAdmission, PersistedRevisionSourceGuard,
            RevisionAdmission,
        },
        ops::service::CreateAsyncOperationCommand,
    },
    shared::cancellation::{DetachedFinalizerGuard, spawn_detached_awaited},
};

use super::types::{build_reprocess_revision_metadata, build_web_refetch_revision_metadata};

mod delete;
mod reprocess;

use delete::execute_batch_delete;
use reprocess::execute_batch_reprocess;

/// Request size limit, independent of how many jobs run at once.
pub(super) const BATCH_MAX_DOCUMENT_IDS: usize = 100_000;

const BATCH_REPROCESS_DEFAULT_PARALLELISM: usize = 4;

/// Default concurrency for child mutations inside a batch delete.
/// Keep this lower than the foreground pool size because each delete
/// briefly holds a document advisory lock and performs follow-up cleanup.
const BATCH_DELETE_DEFAULT_PARALLELISM: usize = 4;

/// Default total wall-clock budget for a batch rerun. The parent
/// `ops_async_operation` is force-failed with `batch_timeout` when exceeded.
const BATCH_REPROCESS_DEFAULT_TIMEOUT_SECS: u64 = 60 * 60;

pub(super) fn ensure_batch_document_id_limit(document_count: usize) -> Result<(), ApiError> {
    if document_count == 0 {
        return Err(ApiError::BadRequest("documentIds must not be empty".to_string()));
    }
    if document_count > BATCH_MAX_DOCUMENT_IDS {
        return Err(ApiError::BadRequest(format!(
            "batch size exceeds maximum of {BATCH_MAX_DOCUMENT_IDS} document ids"
        )));
    }
    Ok(())
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct BatchDeleteRequest {
    pub document_ids: Vec<Uuid>,
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct BatchCancelRequest {
    pub document_ids: Vec<Uuid>,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct BatchCancelResponse {
    pub cancelled_count: usize,
    pub failed_count: usize,
    pub results: Vec<BatchCancelResult>,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct BatchCancelResult {
    pub document_id: Uuid,
    pub jobs_cancelled: u64,
    pub success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct BatchReprocessRequest {
    pub document_ids: Vec<Uuid>,
}

/// Identity and bounds of one detached batch document fan-out.
pub struct BatchDocumentOperation {
    pub parent_id: Uuid,
    pub workspace_id: Uuid,
    pub library_id: Uuid,
    pub principal_id: Uuid,
    pub document_ids: Vec<Uuid>,
    pub parallelism: usize,
}

/// A `202` acknowledges the batch, not its completion. Poll
/// `GET /v1/ops/operations/{batchOperationId}` for progress and final status.
#[derive(Debug, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct BatchDocumentOperationAcceptedResponse {
    pub batch_operation_id: Uuid,
    pub total: usize,
    pub library_id: Uuid,
    pub workspace_id: Uuid,
}

#[tracing::instrument(
    level = "info",
    name = "http.batch_delete_documents",
    skip_all,
    fields(document_count = request.document_ids.len(), batch_operation_id)
)]
/// Delete documents in a batch.
///
/// Send 1 to 100,000 document IDs from one library. A `202` accepts the
/// request. Use `batchOperationId` to check progress and final status.
#[utoipa::path(
    post,
    path = "/v1/content/documents/batch-delete",
    tag = "content",
    operation_id = "batchDeleteContentDocuments",
    request_body = BatchDeleteRequest,
    responses(
        (status = 202, description = "Batch deletion accepted", body = BatchDocumentOperationAcceptedResponse),
        (status = 401, description = "Caller is not authenticated"),
        (status = 403, description = "Caller is not authorized"),
    ),
)]
pub async fn batch_delete_documents(
    auth: AuthContext,
    State(state): State<AppState>,
    Json(request): Json<BatchDeleteRequest>,
) -> Result<(StatusCode, Json<BatchDocumentOperationAcceptedResponse>), ApiError> {
    let span = tracing::Span::current();
    ensure_batch_document_id_limit(request.document_ids.len())?;

    let document_ids = request.document_ids;
    let (workspace_id, library_id) =
        resolve_single_library_for_documents(&auth, &state, &document_ids).await?;

    let total = document_ids.len();
    let parent_operation = state
        .application_services
        .ops
        .create_document_batch_parent(
            &state,
            workspace_id,
            library_id,
            auth.principal_id,
            total,
            DocumentBatchKind::Delete,
        )
        .await?;
    let parent_id = parent_operation.id;
    span.record("batch_operation_id", parent_id.to_string().as_str());

    let principal_id = auth.principal_id;
    let state_for_task = state.clone();
    let parallelism = batch_delete_parallelism();

    spawn_batch_delete_worker(
        state_for_task,
        BatchDocumentOperation {
            parent_id,
            workspace_id,
            library_id,
            principal_id,
            document_ids,
            parallelism,
        },
    );

    Ok((
        StatusCode::ACCEPTED,
        Json(BatchDocumentOperationAcceptedResponse {
            batch_operation_id: parent_id,
            total,
            library_id,
            workspace_id,
        }),
    ))
}

#[tracing::instrument(
    level = "info",
    name = "http.batch_cancel_documents",
    skip_all,
    fields(document_count = request.document_ids.len(), cancelled_count, failed_count)
)]
/// Cancel document processing in a batch.
///
/// Send 1 to 100,000 document IDs. Check `success` and `jobsCancelled`
/// for each document.
#[utoipa::path(
    post,
    path = "/v1/content/documents/batch-cancel",
    tag = "content",
    operation_id = "batchCancelContentDocuments",
    request_body = BatchCancelRequest,
    responses(
        (status = 200, description = "Batch cancel result", body = BatchCancelResponse),
        (status = 401, description = "Caller is not authenticated"),
        (status = 403, description = "Caller is not authorized"),
    ),
)]
pub async fn batch_cancel_documents(
    auth: AuthContext,
    State(state): State<AppState>,
    Json(request): Json<BatchCancelRequest>,
) -> Result<Json<BatchCancelResponse>, ApiError> {
    let span = tracing::Span::current();
    ensure_batch_document_id_limit(request.document_ids.len())?;

    // IRG-203 SITE-4: the cancel fan-out mutates one document at a time. Run in
    // the caller future, an abort mid-fan-out cancelled some documents and
    // silently dropped the rest. Detach it; awaiting the handle keeps the reply
    // shape, while an abort detaches so every selected document is cancelled.
    //
    // The detached task owns a parent `ops_async_operation`: it creates it
    // before the fan-out and finalizes it (`ready`/`failed`) when the fan-out
    // returns, so an abort cannot leave untracked in-flight work. The row is
    // created inside the detached task, not by the caller — a row created by
    // the caller and then stranded by a caller abort would be the very class
    // bug this fixes. Its scope comes from the first selected document the
    // caller is authorized to write; a selection where no document authorizes
    // mutates nothing, so it creates no parent. The response shape is
    // deliberately unchanged: the operation is a tracking parent.
    const BATCH_CONCURRENCY: usize = 8;
    let auth_for_task = auth.clone();
    let state_for_task = state.clone();
    let document_ids = request.document_ids;

    let results: Vec<BatchCancelResult> = spawn_detached_awaited(
        Box::pin(async move {
            let parent_id = match first_authorized_document_scope(
                &auth_for_task,
                &state_for_task,
                &document_ids,
            )
            .await
            {
                Some((workspace_id, library_id)) => {
                    match state_for_task
                        .application_services
                        .ops
                        .create_library_fan_out_operation(
                            &state_for_task,
                            workspace_id,
                            library_id,
                            Some(auth_for_task.principal_id),
                            "batch_cancel_documents",
                        )
                        .await
                    {
                        Ok(operation) => Some(operation.id),
                        Err(error) => {
                            tracing::error!(
                                error = %error,
                                "failed to create batch cancel parent operation"
                            );
                            None
                        }
                    }
                }
                None => None,
            };
            // The abort guard is the abnormal-exit finalizer for the parent the
            // detached task created; a caller abort detaches the task, and a
            // runtime abort during shutdown drops it before the normal settle.
            let mut finalizer =
                parent_id.map(|parent_id| fan_out_parent_abort_guard(&state_for_task, parent_id));

            let results: Vec<BatchCancelResult> = futures::stream::iter(document_ids)
                .map(|document_id| {
                    let auth = &auth_for_task;
                    let state = &state_for_task;
                    async move {
                        let result = cancel_document_jobs(auth, state, document_id).await;
                        // One-shot probe: the first completion consumes it, so
                        // this pauses after the first cancel only. Compiled out
                        // of production builds.
                        #[cfg(feature = "test-support")]
                        {
                            crate::shared::cancellation::one_shot_pause_probe::pause()
                                .await;
                        }
                        result
                    }
                })
                .buffer_unordered(BATCH_CONCURRENCY)
                .collect()
                .await;

            if let Some(parent_id) = parent_id {
                let failed_count = results.iter().filter(|row| !row.success).count();
                // The cancel fan-out cancels ingest jobs, not child
                // `ops_async_operation` rows, so there is nothing to aggregate:
                // the observed fan-out outcome is the aggregate's input
                // (`childless_status`). The settle still owns the write.
                let (childless_status, fallback_failure_code) =
                    batch_cancel_parent_terminal(failed_count, results.len());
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
                    Ok(_) => {
                        if let Some(finalizer) = finalizer.as_mut() {
                            finalizer.disarm();
                        }
                    }
                    Err(error) => error!(
                        %parent_id,
                        error = %error,
                        "failed to settle batch cancel parent operation; the abort guard will mark it failed"
                    ),
                }
            }

            results
        }),
        span.clone(),
    )
    .await
    .map_err(|join_error| {
        tracing::error!(error = %join_error, "detached batch cancel task did not join");
        ApiError::internal_with_log(join_error, "detached batch cancel task join failed")
    })?;

    let cancelled_count = results.iter().filter(|row| row.success).count();
    let failed_count = results.len() - cancelled_count;

    span.record("cancelled_count", cancelled_count);
    span.record("failed_count", failed_count);
    Ok(Json(BatchCancelResponse { cancelled_count, failed_count, results }))
}

/// Resolves the workspace/library a batch-cancel parent operation is scoped to
/// from the first selected document the caller is authorized to write.
///
/// Returns `None` when no selected document authorizes: the fan-out then
/// mutates nothing, so there is no in-flight work to track and no parent row
/// to create.
async fn first_authorized_document_scope(
    auth: &AuthContext,
    state: &AppState,
    document_ids: &[Uuid],
) -> Option<(Uuid, Uuid)> {
    for document_id in document_ids {
        if let Ok(document) =
            load_content_document_and_authorize(auth, state, *document_id, POLICY_DOCUMENTS_WRITE)
                .await
        {
            return Some((document.workspace_id, document.library_id));
        }
    }
    None
}

/// Terminal `(status, failure_code)` for a batch-cancel tracking parent: ready
/// only when no selected document failed; a partial cancel is not a success.
fn batch_cancel_parent_terminal(
    failed_count: usize,
    total: usize,
) -> (&'static str, Option<String>) {
    if failed_count == 0 {
        (ASYNC_OP_STATUS_READY, None)
    } else {
        (ASYNC_OP_STATUS_FAILED, Some(format!("batch_cancel_failed:{failed_count}/{total}")))
    }
}

/// Cancels every ingest job attached to one document, authorizing the caller
/// first. Extracted from the fan-out so both the detached task and any future
/// caller share one implementation.
async fn cancel_document_jobs(
    auth: &AuthContext,
    state: &AppState,
    document_id: Uuid,
) -> BatchCancelResult {
    match load_content_document_and_authorize(auth, state, document_id, POLICY_DOCUMENTS_WRITE)
        .await
    {
        Ok(_) => match ingest_repository::cancel_jobs_for_document(
            &state.persistence.postgres,
            document_id,
            ingest_repository::CancelDisposition::CANCELED_BY_REQUEST,
        )
        .await
        {
            Ok(jobs_cancelled) => {
                BatchCancelResult { document_id, jobs_cancelled, success: true, error: None }
            }
            Err(error) => BatchCancelResult {
                document_id,
                jobs_cancelled: 0,
                success: false,
                error: Some(error.to_string()),
            },
        },
        Err(error) => BatchCancelResult {
            document_id,
            jobs_cancelled: 0,
            success: false,
            error: Some(error.to_string()),
        },
    }
}

/// Reprocess documents in a batch.
///
/// Send 1 to 100,000 document IDs from one library. Poll the batch operation
/// for the final status. The default reprocessing timeout is one hour.
#[tracing::instrument(
    level = "info",
    name = "http.batch_reprocess_documents",
    skip_all,
    fields(document_count = request.document_ids.len(), batch_operation_id)
)]
#[utoipa::path(
    post,
    path = "/v1/content/documents/batch-reprocess",
    tag = "content",
    operation_id = "batchReprocessContentDocuments",
    request_body = BatchReprocessRequest,
    responses(
        (status = 202, description = "Batch reprocess accepted", body = BatchDocumentOperationAcceptedResponse),
        (status = 401, description = "Caller is not authenticated"),
        (status = 403, description = "Caller is not authorized"),
    ),
)]
pub async fn batch_reprocess_documents(
    auth: AuthContext,
    State(state): State<AppState>,
    Json(request): Json<BatchReprocessRequest>,
) -> Result<(StatusCode, Json<BatchDocumentOperationAcceptedResponse>), ApiError> {
    ensure_batch_document_id_limit(request.document_ids.len())?;
    let span = Span::current();

    // Resolve and authorize the library. A batch rerun targets ONE library;
    // heterogeneous batches are rejected upfront so the parent async_op
    // can be scoped to a single library/workspace. Per-document authorization
    // is still repeated inside the spawned task for defense-in-depth.
    let document_ids = request.document_ids;
    let (workspace_id, library_id) =
        resolve_single_library_for_documents(&auth, &state, &document_ids).await?;

    let total = document_ids.len();
    let timeout = batch_reprocess_timeout();
    let parent_operation = state
        .application_services
        .ops
        .create_document_batch_parent(
            &state,
            workspace_id,
            library_id,
            auth.principal_id,
            total,
            DocumentBatchKind::Reprocess { timeout },
        )
        .await?;
    let parent_id = parent_operation.id;
    span.record("batch_operation_id", parent_id.to_string().as_str());

    let principal_id = auth.principal_id;
    let state_for_task = state.clone();
    let parallelism = batch_reprocess_parallelism();

    spawn_batch_reprocess_worker(
        state_for_task,
        BatchDocumentOperation {
            parent_id,
            workspace_id,
            library_id,
            principal_id,
            document_ids,
            parallelism,
        },
        timeout,
    );

    Ok((
        StatusCode::ACCEPTED,
        Json(BatchDocumentOperationAcceptedResponse {
            batch_operation_id: parent_id,
            total,
            library_id,
            workspace_id,
        }),
    ))
}

/// Spawns the batch-delete worker with the abnormal-exit finalizer armed.
///
/// The worker is fully detached — the handler returns `202` without awaiting
/// it — and it is the only writer of its parent's terminal state. If the task is
/// dropped before that write, [`fan_out_parent_abort_guard`] owns it. The worker
/// disarms the guard by returning `true` once the parent has settled.
fn spawn_batch_delete_worker(
    state: AppState,
    operation: BatchDocumentOperation,
) -> tokio::task::JoinHandle<()> {
    let total = operation.document_ids.len();
    let parent_id = operation.parent_id;
    let parallelism = operation.parallelism;
    tokio::spawn(
        async move {
            let mut finalizer = fan_out_parent_abort_guard(&state, operation.parent_id);
            if execute_batch_delete(state, operation).await {
                finalizer.disarm();
            }
        }
        .instrument(tracing::info_span!(
            "batch_delete_documents.worker",
            batch_operation_id = %parent_id,
            total,
            parallelism
        )),
    )
}

/// Test seam: spawns the batch-delete worker exactly as the handler does and
/// returns its `JoinHandle`, so a test can abort the detached task and prove the
/// abnormal-exit guard settles the parent instead of stranding it.
#[cfg(feature = "test-support")]
pub fn spawn_batch_delete_worker_for_test(
    state: AppState,
    operation: BatchDocumentOperation,
) -> tokio::task::JoinHandle<()> {
    spawn_batch_delete_worker(state, operation)
}

/// Spawns the batch-reprocess worker with the abnormal-exit finalizer armed.
///
/// Same contract as [`spawn_batch_delete_worker`]: the worker settles its own
/// parent and disarms the guard; an aborted worker leaves the guard to derive
/// or force the terminal state.
fn spawn_batch_reprocess_worker(
    state: AppState,
    operation: BatchDocumentOperation,
    timeout: Duration,
) -> tokio::task::JoinHandle<()> {
    let total = operation.document_ids.len();
    let parent_id = operation.parent_id;
    let parallelism = operation.parallelism;
    tokio::spawn(
        async move {
            let mut finalizer = fan_out_parent_abort_guard(&state, operation.parent_id);
            if execute_batch_reprocess(state, operation, timeout).await {
                finalizer.disarm();
            }
        }
        .instrument(tracing::info_span!(
            "batch_reprocess_documents.worker",
            batch_operation_id = %parent_id,
            total,
            parallelism
        )),
    )
}

/// Abnormal-exit finalizer for a detached fan-out worker.
///
/// A batch worker is the only writer of its parent's terminal state, and no
/// other pass settles a `library`-subject fan-out parent
/// (`cancel_jobs_for_document` finalizes only `content_mutation` subjects). If
/// the task is dropped before it settles — the runtime aborting it on shutdown,
/// or a panic — the parent would stay `processing` forever. The guard settles
/// it through the shared aggregate: derived when the persisted children are all
/// terminal, otherwise force-failed with `batch_worker_aborted` so a poller
/// never sees a hung operation.
fn fan_out_parent_abort_guard(
    state: &AppState,
    parent_id: Uuid,
) -> DetachedFinalizerGuard<impl FnOnce() + Send + 'static> {
    let state = state.clone();
    DetachedFinalizerGuard::new(move || {
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            warn!(
                %parent_id,
                "fan-out worker aborted with no runtime to finalize its parent operation"
            );
            return;
        };
        runtime.spawn(async move {
            match state
                .application_services
                .ops
                .settle_fan_out_parent_from_children(
                    &state,
                    parent_id,
                    crate::services::ops::service::FanOutParentSettle {
                        fallback_failure_code: Some("batch_worker_aborted"),
                        childless_status: None,
                        detail: None,
                        guard: ops_repository::FanOutSettleGuard::InFlight,
                    },
                )
                .await
            {
                Ok(Some(settled)) => info!(
                    %parent_id,
                    status = %settled.status.as_str(),
                    "aborted fan-out parent settled"
                ),
                Ok(None) => {}
                Err(error) => error!(
                    %parent_id,
                    error = %error,
                    "abort guard failed to settle fan-out parent operation"
                ),
            }
        });
    })
}

fn batch_delete_parallelism() -> usize {
    std::env::var("IRONRAG_BATCH_DELETE_PARALLELISM")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(BATCH_DELETE_DEFAULT_PARALLELISM)
}

fn batch_reprocess_parallelism() -> usize {
    std::env::var("IRONRAG_BATCH_REPROCESS_PARALLELISM")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(BATCH_REPROCESS_DEFAULT_PARALLELISM)
}

fn batch_reprocess_timeout() -> Duration {
    let secs = std::env::var("IRONRAG_BATCH_REPROCESS_TIMEOUT_SECS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(BATCH_REPROCESS_DEFAULT_TIMEOUT_SECS);
    Duration::from_secs(secs)
}

/// Loads the persisted document rows for the request and asserts that all
/// of them belong to the same library (and, therefore, the same workspace).
/// Callers expect a `BadRequest` when this invariant is violated so the UI
/// can surface a clear message instead of a silent per-doc failure fan-out.
async fn resolve_single_library_for_documents(
    auth: &AuthContext,
    state: &AppState,
    document_ids: &[Uuid],
) -> Result<(Uuid, Uuid), ApiError> {
    // Per-document auth + existence check via the shared authorizer. The
    // cost is bounded: this runs on the foreground path once per batch and
    // each call is a small indexed lookup, not a full pipeline.
    let mut library_id: Option<Uuid> = None;
    let mut workspace_id: Option<Uuid> = None;
    for document_id in document_ids {
        let document: AuthorizedContentDocument =
            load_content_document_and_authorize(auth, state, *document_id, POLICY_DOCUMENTS_WRITE)
                .await?;
        match (library_id, workspace_id) {
            (None, _) => {
                library_id = Some(document.library_id);
                workspace_id = Some(document.workspace_id);
            }
            (Some(expected_library), Some(expected_workspace))
                if expected_library == document.library_id
                    && expected_workspace == document.workspace_id => {}
            _ => {
                return Err(ApiError::BadRequest(
                    "batch operation requires every document to belong to the same library"
                        .to_string(),
                ));
            }
        }
    }
    match (library_id, workspace_id) {
        (Some(library_id), Some(workspace_id)) => Ok((workspace_id, library_id)),
        _ => Err(ApiError::BadRequest("documentIds must not be empty".to_string())),
    }
}

struct ReprocessAdmissionContext {
    parent_id: Option<Uuid>,
    principal_id: Uuid,
    idempotency_key: Option<String>,
}

impl ReprocessAdmissionContext {
    fn into_command(
        self,
        document: &content_document_repository::ContentDocumentRow,
        revision: RevisionAdmission,
        enrichment_scope: Option<EnrichmentScope>,
    ) -> AdmitMutationCommand {
        let operation_kind =
            if revision.visibility_intent_id.is_some() { "replace" } else { "reprocess" };
        AdmitMutationCommand {
            workspace_id: document.workspace_id,
            library_id: document.library_id,
            document_id: document.id,
            operation_kind: operation_kind.to_owned(),
            idempotency_key: self.idempotency_key,
            requested_by_principal_id: Some(self.principal_id),
            request_surface: "rest".to_owned(),
            source_identity: None,
            revision: Some(revision),
            parent_async_operation_id: self.parent_id,
            enrichment_scope,
        }
    }
}

async fn load_visibility_intent_replacement(
    state: &AppState,
    intent_id: Uuid,
) -> Result<ironrag_contracts::documents::ReplacementIdentity, ApiError> {
    let item = content_mutation_repository::get_mutation_item_by_id(
        &state.persistence.postgres,
        intent_id,
    )
    .await
    .map_err(|error| ApiError::internal_with_log(error, "visibility intent item lookup failed"))?
    .ok_or_else(|| {
        ApiError::VisibilityBindingConflict(
            "visibility intent no longer names an admission item".to_owned(),
        )
    })?;
    let request_identity = sqlx::query_scalar::<_, serde_json::Value>(
        "select request_identity from content_mutation where id = $1",
    )
    .bind(item.mutation_id)
    .fetch_optional(&state.persistence.postgres)
    .await
    .map_err(|error| {
        ApiError::internal_with_log(error, "visibility intent identity lookup failed")
    })?
    .ok_or_else(|| {
        ApiError::VisibilityBindingConflict(
            "visibility intent admission record is missing".to_owned(),
        )
    })?;
    let replacement = request_identity.get("replacement").cloned().ok_or_else(|| {
        ApiError::VisibilityBindingConflict(
            "visibility intent has no immutable replacement identity".to_owned(),
        )
    })?;
    serde_json::from_value(replacement).map_err(|error| {
        ApiError::internal_with_log(error, "visibility intent replacement identity is malformed")
    })
}

async fn bind_reprocess_visibility(
    state: &AppState,
    intent_id: Uuid,
    expected: ironrag_contracts::documents::ReplacementIdentity,
    metadata: &mut RevisionAdmission,
) -> Result<(), ApiError> {
    let matches = if metadata.base_revision_id.is_some() {
        metadata
            .replacement
            .clone()
            .normalize()
            .map_err(|error| ApiError::BadRequest(error.to_string()))?
            == expected
    } else {
        // A suppressed revision can have derived display metadata. The
        // already-recorded intent supplies the descriptor for matching bytes.
        metadata.replacement.checksum == expected.checksum
            && metadata.replacement.byte_size == expected.byte_size
    };
    if !matches {
        return Err(ApiError::VisibilityBindingConflict(
            "stored source does not match the visibility intent".to_owned(),
        ));
    }
    let storage_key = metadata.storage_key.as_deref().ok_or_else(reprocess_source_unavailable)?;
    state
        .content_storage
        .read_verified_revision_source(storage_key, &expected.checksum, expected.byte_size)
        .await
        .map_err(|_| reprocess_source_unavailable())?;
    metadata.replacement = expected;
    metadata.visibility_intent_id = Some(intent_id);
    Ok(())
}

fn reprocess_source_unavailable() -> ApiError {
    ApiError::service_unavailable(
        "stored source unavailable; connector resync required",
        "source_unavailable",
    )
}

async fn admit_stored_reprocess(
    state: &AppState,
    command: AdmitMutationCommand,
    staged_blob_guard: Option<PersistedRevisionSourceGuard>,
    observed_retry: Option<Uuid>,
) -> Result<ContentMutationAdmission, ApiError> {
    let source = observed_retry.map_or(AdmissionSource::Direct, |observed_mutation_id| {
        AdmissionSource::Retry { observed_mutation_id }
    });
    state
        .application_services
        .content
        .admit_revision_mutation(state, command, source, staged_blob_guard)
        .await
}

/// Reprocess the readable revision or an existing stored source. Only batch
/// children have a parent operation.
pub async fn reprocess_single_document(
    state: &AppState,
    parent_id: Option<Uuid>,
    principal_id: Uuid,
    idempotency_key: Option<String>,
    document_id: Uuid,
) -> Result<ContentMutationAdmission, ApiError> {
    let admission = ReprocessAdmissionContext { parent_id, principal_id, idempotency_key };
    let document =
        content_document_repository::get_document_by_id(&state.persistence.postgres, document_id)
            .await
            .map_err(|e| ApiError::internal_with_log(e, "internal"))?
            .ok_or_else(|| ApiError::resource_not_found("document", document_id))?;
    // A previously-tombstoned document (manual delete or a row left behind by
    // an earlier batch) still has a `content_document` row in Postgres but
    // `document_state='deleted'`. From the retry path's
    // POV there is nothing to do — skip silently (no child mutation, no
    // failure) so stale selections from the UI do not generate noise.
    if document.document_state == "deleted" || document.deleted_at.is_some() {
        return Err(ApiError::resource_not_found("document", document_id));
    }

    let active_revision =
        state.application_services.content.get_current_revision(state, document_id).await?;
    let head = content_document_head_repository::get_document_head(
        &state.persistence.postgres,
        document_id,
    )
    .await
    .map_err(|error| ApiError::internal_with_log(error, "internal"))?
    .ok_or_else(|| {
        ApiError::internal_with_log(
            format!("document {document_id} has no content head"),
            "content admission head integrity failure",
        )
    })?;
    // Load the immutable descriptor before staging can reserve the last pool slot.
    // Admission rechecks the intent and base under the document lock.
    let binding = if let Some(intent_id) = head.visibility_intent_id {
        match active_revision.as_ref() {
            None if admission.parent_id.is_none() => {
                return Err(ApiError::VisibilityIntentRequired(format!(
                    "document {document_id} requires a visibility intent"
                )));
            }
            Some(active)
                if head.active_revision_id != Some(active.id)
                    || head.readable_revision_id != Some(active.id) =>
            {
                return Err(ApiError::VisibilityIntentSuperseded(
                    "the published revision changed before retry admission".to_owned(),
                ));
            }
            _ => {}
        }
        Some((intent_id, load_visibility_intent_replacement(state, intent_id).await?))
    } else {
        None
    };
    let Some(active_revision) = active_revision else {
        for revision in
            state.application_services.content.list_revisions(state, document_id).await?
        {
            let Some(resolved) = state
                .application_services
                .content
                .resolve_reprocess_revision_source(state, &revision)
                .await?
            else {
                continue;
            };
            let mut metadata = build_reprocess_revision_metadata(&revision, resolved.source);
            if let Some((intent_id, expected)) = binding {
                bind_reprocess_visibility(state, intent_id, expected, &mut metadata).await?;
            }
            // Publish the permitted text and vectors first. Graph repair can
            // enrich the readable revision without holding this worker slot.
            let command = admission.into_command(
                &document,
                metadata,
                Some(EnrichmentScope::TextAndEmbedding),
            );
            return admit_stored_reprocess(state, command, resolved.guard, None).await;
        }
        return Err(reprocess_source_unavailable());
    };

    // Unprotected web retries fetch the current page. A protected retry
    // processes the approved bytes; changing content needs a new intent.
    let staged_blob_guard: Option<PersistedRevisionSourceGuard>;
    let mut reprocess_metadata = if active_revision.content_source_kind == "web_page"
        && binding.is_none()
    {
        let source_uri = active_revision.source_uri.as_deref().ok_or_else(|| {
            ApiError::BadRequest("web-captured document has no source_uri to re-fetch".to_string())
        })?;
        let (refetched, refetched_guard) = state
            .application_services
            .web_ingest
            .refetch_document_source(state, document.workspace_id, document.library_id, source_uri)
            .await?;
        staged_blob_guard = Some(refetched_guard);
        build_web_refetch_revision_metadata(&active_revision, refetched)
    } else {
        let resolved = state
            .application_services
            .content
            .resolve_reprocess_revision_source(state, &active_revision)
            .await?;
        let resolved = resolved.ok_or_else(reprocess_source_unavailable)?;
        staged_blob_guard = resolved.guard;
        build_reprocess_revision_metadata(&active_revision, resolved.source)
    };
    reprocess_metadata.base_revision_id = Some(active_revision.id);
    if let Some((intent_id, expected)) = binding {
        bind_reprocess_visibility(state, intent_id, expected, &mut reprocess_metadata).await?;
        // Admission checks the current intent and base together. Do not cancel
        // a connector replacement that arrived while preparing this retry.
        let command = admission.into_command(&document, reprocess_metadata, None);
        return admit_stored_reprocess(state, command, staged_blob_guard, None).await;
    }

    let command = admission.into_command(&document, reprocess_metadata, None);
    let Some(mutation_id) = head.latest_mutation_id else {
        return admit_stored_reprocess(state, command, staged_blob_guard, None).await;
    };
    // A disconnected caller must not interrupt a requested replacement.
    let state = state.clone();
    spawn_detached_awaited(
        async move {
            admit_stored_reprocess(&state, command, staged_blob_guard, Some(mutation_id)).await
        },
        tracing::Span::current(),
    )
    .await
    .map_err(|error| ApiError::internal_with_log(error, "detached reprocess task failed"))?
}

#[cfg(test)]
mod cancellation_tests {
    use super::*;

    #[test]
    fn batch_cancel_parent_terminal_is_ready_only_when_every_document_succeeds() {
        assert_eq!(batch_cancel_parent_terminal(0, 3), (ASYNC_OP_STATUS_READY, None));
        assert_eq!(
            batch_cancel_parent_terminal(1, 3),
            (ASYNC_OP_STATUS_FAILED, Some("batch_cancel_failed:1/3".to_string()))
        );
    }
}
