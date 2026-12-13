use super::*;

/// Create a visibility intent.
///
/// Hides the current revision without starting an ingest job. An exact
/// replay returns the original receipt without changing visibility again.
#[utoipa::path(
    post,
    path = "/v1/content/documents/{documentId}/visibility-intents",
    tag = "content",
    operation_id = "createContentVisibilityIntent",
    params(("documentId" = uuid::Uuid, Path, description = "Document identifier")),
    request_body = ironrag_contracts::documents::CreateVisibilityIntentRequest,
    responses(
        (status = 201, description = "Independent visibility obligation accepted; no ingest job", body = ironrag_contracts::documents::VisibilityIntentReceipt),
        (status = 200, description = "Exact original receipt replayed without recapturing the floor", body = ironrag_contracts::documents::VisibilityIntentReceipt),
        (status = 400, description = "Invalid descriptor or deleted document"),
        (status = 401, description = "Caller is not authenticated"),
        (status = 403, description = "Caller is not authorized for the document"),
        (status = 404, description = "Document not found"),
        (status = 409, description = "Conflicting idempotency key, changed document scope or archived library", body = ApiErrorBody, content_type = "application/problem+json"),
        (status = 503, description = "database_contention: retry the same request and idempotency key after a delay", body = ApiErrorBody, content_type = "application/problem+json"),
    ),
)]
pub async fn create_visibility_intent(
    auth: AuthContext,
    State(state): State<AppState>,
    Path(document_id): Path<Uuid>,
    Json(intent): Json<ironrag_contracts::documents::CreateVisibilityIntentRequest>,
) -> Result<axum::response::Response, ApiError> {
    let document =
        load_content_document_and_authorize(&auth, &state, document_id, POLICY_DOCUMENTS_WRITE)
            .await?;
    let outcome = state
        .application_services
        .content
        .admit_visibility_intent(
            &state,
            crate::infra::repositories::admission_repository::VisibilityAdmissionRequest {
                workspace_id: document.workspace_id,
                library_id: document.library_id,
                document_id,
                requested_by_principal_id: Some(auth.principal_id),
                request_surface: "rest".to_owned(),
                intent,
            },
        )
        .await?;
    let status = match &outcome {
        crate::infra::repositories::admission_repository::AdmissionOutcome::Created(_) => {
            axum::http::StatusCode::CREATED
        }
        crate::infra::repositories::admission_repository::AdmissionOutcome::Replayed(_) => {
            axum::http::StatusCode::OK
        }
    };
    Ok((status, Json(outcome.into_bundle().receipt)).into_response())
}

/// Append text or replace the document source.
///
/// Use the operation URL in `Location` to check processing status.
#[tracing::instrument(level = "info", name = "http.create_revision", skip_all, fields(document_id = %document_id))]
#[utoipa::path(
    post,
    path = "/v1/content/documents/{documentId}/revisions",
    tag = "content",
    operation_id = "createContentRevision",
    params(("documentId" = uuid::Uuid, Path, description = "Document identifier")),
    request_body(
        content(
            (CreateRevisionRequest = "application/json"),
            (CreateRevisionMultipartRequest = "multipart/form-data"),
        ),
        description = "Append or replace text with JSON. To replace a file, use multipart/form-data.",
    ),
    responses(
        (status = 202, description = "Revision admitted for async processing", body = ContentMutationDetailResponse),
        (status = 400, description = "Invalid request payload"),
        (status = 401, description = "Caller is not authenticated"),
        (status = 403, description = "Caller is not authorized for the document"),
        (status = 404, description = "Document or base revision not found"),
        (status = 409, description = "Conflicting mutation, idempotency key, base revision, visibility intent or archived library. Check code before retrying.", body = ApiErrorBody, content_type = "application/problem+json"),
        (status = 415, description = "Content-Type is neither application/json nor multipart/form-data"),
        (status = 503, description = "database_contention: retry the same request and idempotency key after a delay", body = ApiErrorBody, content_type = "application/problem+json"),
    ),
)]
pub async fn create_revision(
    auth: AuthContext,
    State(state): State<AppState>,
    Path(document_id): Path<Uuid>,
    headers: axum::http::HeaderMap,
    request: axum::extract::Request,
) -> Result<axum::response::Response, ApiError> {
    let document =
        load_content_document_and_authorize(&auth, &state, document_id, POLICY_DOCUMENTS_WRITE)
            .await?;
    let content_type = headers
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();

    let admission = if content_type.starts_with("multipart/form-data") {
        let multipart = Multipart::from_request(request, &state)
            .await
            .map_err(|error| ApiError::BadRequest(format!("invalid multipart body: {error}")))?;
        let payload = parse_replace_multipart(&state, multipart).await?;
        state
            .application_services
            .content
            .replace_inline_mutation(
                &state,
                ReplaceInlineMutationCommand {
                    workspace_id: document.workspace_id,
                    library_id: document.library_id,
                    document_id,
                    base_revision_id: None,
                    idempotency_key: payload.idempotency_key,
                    requested_by_principal_id: Some(auth.principal_id),
                    request_surface: "rest".to_string(),
                    source_identity: None,
                    visibility_intent_id: payload.visibility_intent_id,
                    pending_intent_operation_id: payload.pending_intent_operation_id,
                    file_name: payload.file_name,
                    title: payload.title,
                    language_code: payload.language_code,
                    source_uri: payload.source_uri,
                    document_hint: payload.document_hint,
                    mime_type: payload.mime_type,
                    file_bytes: payload.file_bytes,
                    enrichment_scope: payload.enrichment_scope,
                },
            )
            .await?
    } else if content_type.starts_with("application/json") {
        const MAX_JSON_BODY_BYTES: usize = 25 * 1024 * 1024;
        let bytes = axum::body::to_bytes(request.into_body(), MAX_JSON_BODY_BYTES).await.map_err(
            |error| ApiError::BadRequest(format!("failed to read request body: {error}")),
        )?;
        let body: serde_json::Value = serde_json::from_slice(&bytes)
            .map_err(|error| ApiError::BadRequest(format!("invalid JSON body: {error}")))?;
        if body["mode"] == "append"
            && [
                "markdown",
                "fileName",
                "mimeType",
                "title",
                "languageCode",
                "sourceUri",
                "documentHint",
                "visibilityIntentId",
            ]
            .iter()
            .any(|field| body.get(field).is_some())
        {
            return Err(ApiError::BadRequest(
                "append does not accept replacement metadata or visibility binding".to_owned(),
            ));
        }
        let payload: CreateRevisionRequest = serde_json::from_value(body)
            .map_err(|error| ApiError::BadRequest(format!("invalid JSON body: {error}")))?;
        match payload.mode {
            types::RevisionMode::Append => {
                if payload.visibility_intent_id.is_some() {
                    return Err(ApiError::VisibilityBindingConflict(
                        "visibility binding is only valid for complete replacement".to_owned(),
                    ));
                }
                ensure_append_has_no_enrichment_scope(payload.enrichment_scope)?;
                let appended_text = payload.appended_text.ok_or_else(|| {
                    ApiError::BadRequest("appendedText is required when mode is append".to_string())
                })?;
                state
                    .application_services
                    .content
                    .append_inline_mutation(
                        &state,
                        AppendInlineMutationCommand {
                            base_revision_id: payload.base_revision_id.ok_or_else(|| {
                                ApiError::BadRequest(
                                    "baseRevisionId is required when mode is append".to_owned(),
                                )
                            })?,
                            workspace_id: document.workspace_id,
                            library_id: document.library_id,
                            document_id,
                            idempotency_key: payload.idempotency_key,
                            requested_by_principal_id: Some(auth.principal_id),
                            request_surface: "rest".to_string(),
                            source_identity: None,
                            appended_text,
                        },
                    )
                    .await?
            }
            types::RevisionMode::Replace => {
                let markdown = payload.markdown.ok_or_else(|| {
                    ApiError::BadRequest("markdown is required when mode is replace".to_string())
                })?;
                state
                    .application_services
                    .content
                    .replace_inline_mutation(
                        &state,
                        ReplaceInlineMutationCommand {
                            workspace_id: document.workspace_id,
                            library_id: document.library_id,
                            document_id,
                            base_revision_id: payload.base_revision_id,
                            idempotency_key: payload.idempotency_key,
                            requested_by_principal_id: Some(auth.principal_id),
                            request_surface: "rest".to_string(),
                            source_identity: None,
                            visibility_intent_id: payload.visibility_intent_id,
                            pending_intent_operation_id: None,
                            file_name: payload.file_name.ok_or_else(|| {
                                ApiError::BadRequest(
                                    "fileName is required for replacement".to_owned(),
                                )
                            })?,
                            mime_type: payload.mime_type,
                            title: payload.title,
                            language_code: payload.language_code,
                            source_uri: payload.source_uri,
                            document_hint: payload.document_hint,
                            file_bytes: markdown.into_bytes(),
                            enrichment_scope: payload.enrichment_scope,
                        },
                    )
                    .await?
            }
        }
    } else {
        return Err(ApiError::unsupported_media_type(format!(
            "Content-Type must be application/json or multipart/form-data, got `{content_type}`"
        )));
    };

    let body = map_mutation_admission(admission);
    let async_operation_id = body.async_operation_id;
    let mut response = (axum::http::StatusCode::ACCEPTED, Json(body)).into_response();
    if let Some(operation_id) = async_operation_id {
        let location = format!("/v1/ops/operations/{operation_id}");
        if let Ok(value) = axum::http::HeaderValue::from_str(&location) {
            response.headers_mut().insert(axum::http::header::LOCATION, value);
        }
    }
    Ok(response)
}

#[tracing::instrument(
    level = "info",
    name = "http.list_revisions",
    skip_all,
    fields(document_id = %document_id, item_count)
)]
/// List document revisions.
///
/// Returns the current published revision, or the newest admitted revision if none is published, when available for inspection.
#[utoipa::path(
    get,
    path = "/v1/content/documents/{documentId}/revisions",
    tag = "content",
    operation_id = "listContentRevisions",
    params(("documentId" = uuid::Uuid, Path, description = "Document identifier")),
    responses(
        (status = 200, description = "Current published revision, or the newest admitted revision for a document that has not been published", body = [ContentRevision]),
        (status = 401, description = "Caller is not authenticated"),
        (status = 403, description = "Caller is not authorized for the document"),
    ),
)]
pub async fn list_revisions(
    auth: AuthContext,
    State(state): State<AppState>,
    Path(document_id): Path<Uuid>,
) -> Result<Json<Vec<ContentRevision>>, ApiError> {
    let span = tracing::Span::current();
    let document =
        load_content_document_and_authorize(&auth, &state, document_id, POLICY_DOCUMENTS_READ)
            .await?;
    let revisions: Vec<_> = if let Some(snapshot) =
        load_inspection_snapshot(&state, &document).await?
        && let Some(revision) =
            state.application_services.content.get_inspection_revision(&state, &snapshot).await?
        && inspection_snapshot_is_current(&state, &snapshot).await?
    {
        vec![revision]
    } else {
        Vec::new()
    };
    span.record("item_count", revisions.len());
    Ok(Json(revisions))
}

// POST/GET /content/mutations (+ /{mutationId}) were removed here — a
// duplicate write/read surface superseded by the typed create/revisions
// endpoints above and by GET/QUERY /v1/audit/events for the admission
// trail. Keeping both would have violated "one write model per resource".

#[tracing::instrument(
    level = "info",
    name = "http.reprocess_document",
    skip_all,
    fields(document_id = %document_id)
)]
/// Reprocess a document.
///
/// Returns a mutation describing the reprocess; archived libraries and conflicting mutations are rejected.
#[utoipa::path(
    post,
    path = "/v1/content/documents/{documentId}/reprocess",
    tag = "content",
    operation_id = "reprocessContentDocument",
    params(("documentId" = uuid::Uuid, Path, description = "Document identifier")),
    request_body = ReprocessDocumentRequest,
    responses(
        (status = 200, description = "Mutation describing the reprocess", body = ContentMutationDetailResponse),
        (status = 400, description = "Invalid source metadata or rejected web source"),
        (status = 401, description = "Caller is not authenticated"),
        (status = 403, description = "Caller is not authorized for the document"),
        (status = 404, description = "Document not found"),
        (status = 409, description = "Conflicting mutation, idempotency key, base revision, visibility intent or archived library. Check code before retrying.", body = ApiErrorBody, content_type = "application/problem+json"),
        (status = 503, description = "For source_unavailable, restore or resync the source. For web_source_unavailable, database_contention or document_projection_converging, retry later with the same key.", body = ApiErrorBody, content_type = "application/problem+json"),
    ),
)]
pub async fn reprocess_document(
    auth: AuthContext,
    State(state): State<AppState>,
    Path(document_id): Path<Uuid>,
    Json(payload): Json<ReprocessDocumentRequest>,
) -> Result<Json<ContentMutationDetailResponse>, ApiError> {
    let _ = load_content_document_and_authorize(&auth, &state, document_id, POLICY_DOCUMENTS_WRITE)
        .await?;
    let admission = self::batch::reprocess_single_document(
        &state,
        None,
        auth.principal_id,
        payload.idempotency_key,
        document_id,
    )
    .await?;
    Ok(Json(map_mutation_admission(admission)))
}

/// Append materializes in the request and its inline executor runs the summary
/// and graph stages unconditionally, so a bounded plan cannot be honoured
/// there. Refusing the request keeps the promised plan honest instead of
/// recording one plan and paying for another.
fn ensure_append_has_no_enrichment_scope(
    scope: Option<crate::domains::content::EnrichmentScope>,
) -> Result<(), ApiError> {
    match scope {
        None => Ok(()),
        Some(_) => Err(ApiError::BadRequest(
            "enrichmentScope is not supported for mode=append; use mode=replace for a bounded plan"
                .to_string(),
        )),
    }
}

#[cfg(test)]
mod append_scope_tests {
    use crate::domains::content::EnrichmentScope;
    use crate::interfaces::http::router_support::ApiError;

    use super::ensure_append_has_no_enrichment_scope;

    #[test]
    fn append_refuses_a_bounded_plan_instead_of_recording_an_unhonoured_one() {
        assert!(ensure_append_has_no_enrichment_scope(None).is_ok());
        let refused =
            ensure_append_has_no_enrichment_scope(Some(EnrichmentScope::TextAndEmbedding))
                .expect_err("append must refuse a bounded plan");
        assert!(matches!(refused, ApiError::BadRequest(_)));
        assert!(refused.to_string().contains("mode=append"));
    }
}
