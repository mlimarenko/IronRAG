use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use serde::Deserialize;
use uuid::Uuid;

use crate::{
    app::state::AppState,
    domains::ingest::{WebDiscoveredPage, WebIngestRun, WebIngestRunReceipt, WebIngestRunSummary},
    interfaces::http::{
        auth::AuthContext,
        authorization::{POLICY_LIBRARY_READ, POLICY_LIBRARY_WRITE, load_library_and_authorize},
        router_support::{ApiError, ApiErrorBody},
    },
    services::ingest::web::CreateWebIngestRunCommand,
    shared::web::ingest::{WebBoundaryPolicy, WebIngestMode, WebIngestUrlFilter},
};

#[derive(Debug, Deserialize, utoipa::ToSchema, utoipa::IntoParams)]
#[serde(rename_all = "camelCase")]
#[into_params(parameter_in = Query)]
pub struct ListWebIngestRunsQuery {
    /// Required. Omission returns HTTP 400.
    pub library_id: Option<Uuid>,
    /// Number of recent runs, newest first. Defaults to 50, clamped to 1–200.
    pub limit: Option<i64>,
}

const DEFAULT_WEB_RUNS_LIMIT: i64 = 50;
const MAX_WEB_RUNS_LIMIT: i64 = 200;

#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct CreateWebIngestRunRequest {
    pub library_id: Uuid,
    pub seed_url: String,
    pub mode: WebIngestMode,
    pub boundary_policy: Option<WebBoundaryPolicy>,
    pub max_depth: Option<i32>,
    pub max_pages: Option<i32>,
    pub crawl_filter: WebIngestUrlFilter,
    pub materialization_filter: WebIngestUrlFilter,
    pub idempotency_key: Option<String>,
}

#[tracing::instrument(
    level = "info",
    name = "http.create_web_ingest_run",
    skip_all,
    fields(library_id = %request.library_id)
)]
/// Start a web ingest run.
///
/// Requires library write permission and returns a receipt when the run is accepted for processing.
#[utoipa::path(
    post,
    path = "/v1/content/web-runs",
    tag = "content",
    operation_id = "createContentWebIngestRun",
    request_body = CreateWebIngestRunRequest,
    responses(
        (status = 202, description = "Web ingest run accepted", body = WebIngestRunReceipt),
        (status = 400, description = "Invalid seed URL, crawl settings or filters"),
        (status = 401, description = "Caller is not authenticated"),
        (status = 403, description = "Caller is not authorized for the library"),
        (status = 404, description = "Library not found"),
        (status = 409, description = "Archived library or idempotency key used for a different request", body = ApiErrorBody, content_type = "application/problem+json"),
        (status = 503, description = "database_contention: retry the same request and idempotency key after a delay", body = ApiErrorBody, content_type = "application/problem+json"),
    ),
)]
pub async fn create_web_ingest_run(
    auth: AuthContext,
    State(state): State<AppState>,
    Json(request): Json<CreateWebIngestRunRequest>,
) -> Result<(StatusCode, Json<WebIngestRunReceipt>), ApiError> {
    let library =
        load_library_and_authorize(&auth, &state, request.library_id, POLICY_LIBRARY_WRITE).await?;
    let run = state
        .application_services
        .web_ingest
        .create_run(
            &state,
            CreateWebIngestRunCommand {
                workspace_id: library.workspace_id,
                library_id: library.id,
                seed_url: request.seed_url,
                mode: request.mode.as_str().to_string(),
                boundary_policy: request
                    .boundary_policy
                    .map(|boundary_policy| boundary_policy.as_str().to_string()),
                max_depth: request.max_depth,
                max_pages: request.max_pages,
                crawl_filter: request.crawl_filter,
                materialization_filter: request.materialization_filter,
                requested_by_principal_id: Some(auth.principal_id),
                request_surface: "rest".to_string(),
                idempotency_key: request.idempotency_key,
            },
        )
        .await?;
    Ok((
        StatusCode::ACCEPTED,
        Json(WebIngestRunReceipt {
            run_id: run.run_id,
            library_id: run.library_id,
            mode: run.mode,
            run_state: run.run_state,
            async_operation_id: run.async_operation_id,
            counts: run.counts,
            failure_code: run.failure_code,
            cancel_requested_at: run.cancel_requested_at,
        }),
    ))
}

#[tracing::instrument(
    level = "info",
    name = "http.list_web_ingest_runs",
    skip_all,
    fields(library_id = ?query.library_id, item_count)
)]
/// List web ingest runs.
///
/// Specify a library; the caller needs library read permission.
#[utoipa::path(
    get,
    path = "/v1/content/web-runs",
    tag = "content",
    operation_id = "listContentWebIngestRuns",
    params(ListWebIngestRunsQuery),
    responses(
        (status = 200, description = "Web ingest runs visible to the caller", body = [WebIngestRunSummary]),
        (status = 401, description = "Caller is not authenticated"),
        (status = 403, description = "Caller is not authorized"),
    ),
)]
pub async fn list_web_ingest_runs(
    auth: AuthContext,
    State(state): State<AppState>,
    Query(query): Query<ListWebIngestRunsQuery>,
) -> Result<Json<Vec<WebIngestRunSummary>>, ApiError> {
    let span = tracing::Span::current();
    let library_id = query
        .library_id
        .ok_or_else(|| ApiError::BadRequest("libraryId is required".to_string()))?;
    let library =
        load_library_and_authorize(&auth, &state, library_id, POLICY_LIBRARY_READ).await?;
    let limit = query.limit.unwrap_or(DEFAULT_WEB_RUNS_LIMIT).clamp(1, MAX_WEB_RUNS_LIMIT);
    let runs = state.application_services.web_ingest.list_runs(&state, library.id, limit).await?;
    span.record("item_count", runs.len());
    Ok(Json(runs))
}

#[tracing::instrument(
    level = "info",
    name = "http.get_web_ingest_run",
    skip_all,
    fields(run_id = %run_id)
)]
/// Get a web ingest run.
///
/// Returns the crawl settings, state, page counts and last activity.
/// Requires read access to the library.
#[utoipa::path(
    get,
    path = "/v1/content/web-runs/{runId}",
    tag = "content",
    operation_id = "getContentWebIngestRun",
    params(("runId" = uuid::Uuid, Path, description = "Web ingest run identifier")),
    responses(
        (status = 200, description = "Web ingest run detail", body = WebIngestRun),
        (status = 401, description = "Caller is not authenticated"),
        (status = 403, description = "Caller is not authorized for the run"),
        (status = 404, description = "Run not found"),
    ),
)]
pub async fn get_web_ingest_run(
    auth: AuthContext,
    State(state): State<AppState>,
    Path(run_id): Path<Uuid>,
) -> Result<Json<WebIngestRun>, ApiError> {
    let run = state.application_services.web_ingest.get_run(&state, run_id).await?;
    let _library =
        load_library_and_authorize(&auth, &state, run.library_id, POLICY_LIBRARY_READ).await?;
    Ok(Json(run))
}

#[tracing::instrument(
    level = "info",
    name = "http.list_web_ingest_run_pages",
    skip_all,
    fields(run_id = %run_id, item_count)
)]
/// List pages discovered by a web ingest run.
///
/// Check each page's `candidateState` and `classificationReason` to see
/// why it was included or skipped. Requires read access to the library.
#[utoipa::path(
    get,
    path = "/v1/content/web-runs/{runId}/pages",
    tag = "content",
    operation_id = "listContentWebIngestRunPages",
    params(("runId" = uuid::Uuid, Path, description = "Web ingest run identifier")),
    responses(
        (status = 200, description = "Pages discovered by the web ingest run", body = [WebDiscoveredPage]),
        (status = 401, description = "Caller is not authenticated"),
        (status = 403, description = "Caller is not authorized for the run"),
        (status = 404, description = "Run not found"),
    ),
)]
pub async fn list_web_ingest_run_pages(
    auth: AuthContext,
    State(state): State<AppState>,
    Path(run_id): Path<Uuid>,
) -> Result<Json<Vec<WebDiscoveredPage>>, ApiError> {
    let span = tracing::Span::current();
    let run = state.application_services.web_ingest.get_run(&state, run_id).await?;
    let _library =
        load_library_and_authorize(&auth, &state, run.library_id, POLICY_LIBRARY_READ).await?;
    let pages = state.application_services.web_ingest.list_pages(&state, run_id).await?;
    span.record("item_count", pages.len());
    Ok(Json(pages))
}

#[tracing::instrument(
    level = "info",
    name = "http.cancel_web_ingest_run",
    skip_all,
    fields(run_id = %run_id)
)]
/// Cancel a web ingest run.
///
/// Requires library write permission and returns a receipt when cancellation is accepted.
#[utoipa::path(
    post,
    path = "/v1/content/web-runs/{runId}/cancel",
    tag = "content",
    operation_id = "cancelContentWebIngestRun",
    params(("runId" = uuid::Uuid, Path, description = "Web ingest run identifier")),
    responses(
        (status = 202, description = "Run cancellation accepted", body = WebIngestRunReceipt),
        (status = 401, description = "Caller is not authenticated"),
        (status = 403, description = "Caller is not authorized for the run"),
        (status = 404, description = "Run not found"),
    ),
)]
pub async fn cancel_web_ingest_run(
    auth: AuthContext,
    State(state): State<AppState>,
    Path(run_id): Path<Uuid>,
) -> Result<(StatusCode, Json<WebIngestRunReceipt>), ApiError> {
    let run = state.application_services.web_ingest.get_run(&state, run_id).await?;
    let _library =
        load_library_and_authorize(&auth, &state, run.library_id, POLICY_LIBRARY_WRITE).await?;
    let receipt = state.application_services.web_ingest.cancel_run(&state, run_id).await?;
    Ok((StatusCode::ACCEPTED, Json(receipt)))
}
