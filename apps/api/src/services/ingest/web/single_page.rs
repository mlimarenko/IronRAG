use uuid::Uuid;

use super::{
    ApiError, AppState, FetchedWebResource, SourceWrite, WebCandidateState,
    WebClassificationReason, WebDiscoveredPageRow, WebIngestMode, WebIngestRunRow,
    WebIngestService, WebRunFailure, WebRunFailureCode, WebRunState, extraction_title,
    fallback_title_from_url, ingest_repository, is_direct_image_web_resource, parse_run_url_filter,
    resolved_web_mime_type, source_file_name_from_url, telemetry,
};
use crate::infra::repositories::{
    admission_repository::{
        self, WebCaptureMaterializationAdmissionBundle, WebCaptureMaterializationAdmissionRequest,
    },
    content_mutation_repository,
};
use crate::shared::web::ingest::classify_web_materialization_filter_exclusion;

pub(super) async fn execute_single_page_run(
    service: &WebIngestService,
    state: &AppState,
    row: WebIngestRunRow,
    seed_candidate: WebDiscoveredPageRow,
) -> Result<WebIngestRunRow, ApiError> {
    if seed_candidate.mutation_item_id.is_some() {
        return settle_materialized_single_page(service, state, row, &seed_candidate).await;
    }
    let processing_row =
        service.transition_run_state(state, row.id, WebRunState::Processing).await?;
    if super::web_run_is_terminal(&processing_row.run_state) {
        return Ok(processing_row);
    }
    if processing_row.cancel_requested_at.is_some() {
        service.cancel_page_candidate(state, &seed_candidate).await?;
        return service.finish_run(state, row.id, None).await;
    }
    telemetry::web_run_event(
        "single_page_started",
        processing_row.id,
        processing_row.library_id,
        &processing_row.mode,
        &processing_row.run_state,
        &processing_row.seed_url,
    );

    let seed_candidate = match ingest_repository::transition_web_discovered_page(
        &state.persistence.postgres,
        seed_candidate.id,
        seed_candidate.candidate_state.as_str(),
        &ingest_repository::TransitionWebDiscoveredPage {
            final_url: None,
            preferred_url: Some(processing_row.normalized_seed_url.as_str()),
            host_classification: None,
            candidate_state: WebCandidateState::Processing.as_str(),
            classification_reason: Some(WebClassificationReason::SeedAccepted.as_str()),
            classification_detail: None,
            content_type: None,
            http_status: None,
            updated_at: Some(ironrag_contracts::Timestamp::now()),
        },
    )
    .await
    .map_err(|e| ApiError::internal_with_log(e, "internal"))?
    {
        Some(row) => row,
        None => {
            let current = super::load_web_discovered_page(state, seed_candidate.id).await?;
            return settle_materialized_single_page(service, state, processing_row, &current).await;
        }
    };
    telemetry::web_candidate_event(telemetry::WebCandidateEvent {
        event: "candidate_processing",
        run_id: processing_row.id,
        candidate_id: seed_candidate.id,
        candidate_state: WebCandidateState::Processing.as_str(),
        normalized_url: &processing_row.normalized_seed_url,
        depth: 0,
        classification_reason: Some(WebClassificationReason::SeedAccepted.as_str()),
        host_classification: None,
    });

    let resource = match fetch_web_resource(service, &processing_row.seed_url).await {
        Ok(resource) => resource,
        Err(failure) => {
            return fail_single_page_run(
                service,
                state,
                processing_row,
                seed_candidate.id,
                failure,
            )
            .await;
        }
    };
    let materialization_filter = parse_run_url_filter(
        processing_row.materialization_allow_patterns.clone(),
        processing_row.materialization_block_patterns.clone(),
    )?;
    if let Some(filter_exclusion) =
        classify_web_materialization_filter_exclusion(&resource.final_url, &materialization_filter)
    {
        return exclude_single_page_by_url_filter(
            service,
            state,
            processing_row,
            seed_candidate.id,
            &resource,
            &filter_exclusion.detail,
        )
        .await;
    }
    let item_id =
        match materialize_snapshot_resource(state, &processing_row, &seed_candidate, &resource)
            .await
        {
            Ok(item_id) => item_id,
            Err(failure) => {
                return fail_single_page_run(
                    service,
                    state,
                    processing_row,
                    seed_candidate.id,
                    failure,
                )
                .await;
            }
        };
    service.settle_materialized_page_for_mutation_item(state, item_id).await?;
    service.get_run_row(state, processing_row.id).await
}

async fn settle_materialized_single_page(
    service: &WebIngestService,
    state: &AppState,
    row: WebIngestRunRow,
    seed_candidate: &WebDiscoveredPageRow,
) -> Result<WebIngestRunRow, ApiError> {
    if let Some(item_id) = seed_candidate.mutation_item_id {
        service.settle_materialized_page_for_mutation_item(state, item_id).await?;
    } else if seed_candidate.candidate_state == WebCandidateState::Materialized.as_str() {
        return Err(ApiError::Internal);
    } else {
        return service.finish_run(state, row.id, None).await;
    }
    service.get_run_row(state, row.id).await
}

/// Persist a materialization-filter exclusion for the single page and settle
/// the run. A single page has no descendants, so this completes immediately.
async fn exclude_single_page_by_url_filter(
    service: &WebIngestService,
    state: &AppState,
    processing_row: WebIngestRunRow,
    seed_candidate_id: Uuid,
    resource: &FetchedWebResource,
    exclusion_detail: &str,
) -> Result<WebIngestRunRow, ApiError> {
    let excluded = ingest_repository::transition_web_discovered_page(
        &state.persistence.postgres,
        seed_candidate_id,
        WebCandidateState::Processing.as_str(),
        &ingest_repository::TransitionWebDiscoveredPage {
            final_url: Some(resource.final_url.as_str()),
            preferred_url: Some(resource.final_url.as_str()),
            host_classification: None,
            candidate_state: WebCandidateState::Excluded.as_str(),
            classification_reason: Some(WebClassificationReason::UrlFilter.as_str()),
            classification_detail: Some(exclusion_detail),
            content_type: resource.content_type.as_deref(),
            http_status: Some(resource.http_status),
            updated_at: Some(ironrag_contracts::Timestamp::now()),
        },
    )
    .await
    .map_err(|e| ApiError::internal_with_log(e, "internal"))?;
    if excluded.is_none() {
        let current = super::load_web_discovered_page(state, seed_candidate_id).await?;
        return settle_materialized_single_page(service, state, processing_row, &current).await;
    }
    telemetry::web_candidate_event(telemetry::WebCandidateEvent {
        event: "candidate_excluded_url_filter",
        run_id: processing_row.id,
        candidate_id: seed_candidate_id,
        candidate_state: WebCandidateState::Excluded.as_str(),
        normalized_url: &resource.final_url,
        depth: 0,
        classification_reason: Some(WebClassificationReason::UrlFilter.as_str()),
        host_classification: Some(exclusion_detail),
    });
    service.finish_run(state, processing_row.id, None).await
}

pub(super) async fn fetch_web_resource(
    service: &WebIngestService,
    seed_url: &str,
) -> Result<FetchedWebResource, WebRunFailure> {
    let response =
        service.fetch_http_response(seed_url).await.map_err(WebRunFailure::from_fetch_error)?;
    let http_status = i32::from(response.status().as_u16());
    let final_url =
        crate::shared::web::url_identity::normalize_absolute_url(response.url().as_str())
            .map_err(|_| WebRunFailure::invalid_url())?;
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_ascii_lowercase);

    if !response.status().is_success() {
        return Err(WebRunFailure::inaccessible_with_response(
            Some(final_url),
            content_type,
            Some(http_status),
        ));
    }

    let payload_bytes = crate::shared::outbound_http::read_response_bytes_with_limit(
        response,
        super::MAX_WEB_FETCH_BODY_BYTES,
    )
    .await
    .map_err(|_| {
        WebRunFailure::inaccessible_with_response(
            Some(final_url.clone()),
            content_type.clone(),
            Some(http_status),
        )
    })?;

    Ok(FetchedWebResource { final_url, content_type, http_status, payload_bytes })
}

pub(super) async fn load_candidate_snapshot_resource(
    _service: &WebIngestService,
    state: &AppState,
    candidate: &WebDiscoveredPageRow,
) -> Result<FetchedWebResource, WebRunFailure> {
    let storage_key = candidate
        .snapshot_storage_key
        .as_deref()
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| {
            WebRunFailure::internal(
                WebRunFailureCode::WebSnapshotMissing.as_str(),
                candidate.final_url.clone().or_else(|| candidate.preferred_url.clone()),
                candidate.content_type.clone(),
                candidate.http_status,
            )
        })?;
    let final_url =
        candidate.final_url.as_ref().or(candidate.preferred_url.as_ref()).cloned().ok_or_else(
            || {
                WebRunFailure::internal(
                    WebRunFailureCode::WebSnapshotMissingFinalUrl.as_str(),
                    None,
                    candidate.content_type.clone(),
                    candidate.http_status,
                )
            },
        )?;
    let payload_bytes =
        state.content_storage.read_revision_source(storage_key).await.map_err(|_| {
            WebRunFailure::internal(
                WebRunFailureCode::WebSnapshotUnavailable.as_str(),
                Some(final_url.clone()),
                candidate.content_type.clone(),
                candidate.http_status,
            )
        })?;

    Ok(FetchedWebResource {
        final_url,
        content_type: candidate.content_type.clone(),
        http_status: candidate.http_status.unwrap_or(200),
        payload_bytes,
    })
}

pub(super) async fn materialize_snapshot_resource(
    state: &AppState,
    run: &WebIngestRunRow,
    page: &WebDiscoveredPageRow,
    resource: &FetchedWebResource,
) -> Result<Uuid, WebRunFailure> {
    if is_direct_image_web_resource(&resource.final_url, resource.content_type.as_deref()) {
        return Err(WebRunFailure::unsupported_content(
            Some(resource.final_url.clone()),
            resource.content_type.clone(),
            Some(resource.http_status),
        ));
    }

    let file_name =
        source_file_name_from_url(&resource.final_url, resource.content_type.as_deref());
    let extraction_plan = super::support::inspect_web_resource(
        &file_name,
        resource.content_type.as_deref(),
        &resource.payload_bytes,
    )
    .await
    .map_err(|rejection| {
        WebRunFailure::from_extraction_rejection(
            &rejection,
            Some(resource.final_url.clone()),
            resource.content_type.clone(),
            Some(resource.http_status),
        )
    })?;

    let checksum = resource.checksum();
    let content_type = resolved_web_mime_type(resource.content_type.as_deref(), &extraction_plan);
    let failure = |code: WebRunFailureCode| {
        WebRunFailure::internal(
            code.as_str(),
            Some(resource.final_url.clone()),
            resource.content_type.clone(),
            Some(resource.http_status),
        )
    };
    // Discovery already owns recursive snapshots. A single page has no owner
    // until the page link commits, and a duplicate never gets a new revision.
    let (storage_key, mut staged) = if run.mode == WebIngestMode::SinglePage.as_str() {
        let (key, guard) = resource
            .stage_snapshot(state, run.workspace_id, run.library_id, &checksum, SourceWrite::Worker)
            .await
            .map_err(|_| failure(WebRunFailureCode::WebSnapshotPersistFailed))?;
        (key, Some(guard))
    } else {
        let key = page
            .snapshot_storage_key
            .clone()
            .ok_or_else(|| failure(WebRunFailureCode::WebSnapshotMissing))?;
        (key, None)
    };
    let request = WebCaptureMaterializationAdmissionRequest {
        workspace_id: run.workspace_id,
        library_id: run.library_id,
        mutation_id: run.mutation_id,
        requested_by_principal_id: run.requested_by_principal_id,
        final_url: resource.final_url.clone(),
        replacement: ironrag_contracts::documents::ReplacementIdentity {
            file_name,
            checksum,
            mime_type: content_type,
            byte_size: i64::try_from(resource.payload_bytes.len()).unwrap_or(i64::MAX),
            title: extraction_title(&extraction_plan.source_map)
                .or_else(|| fallback_title_from_url(&resource.final_url)),
            language_code: None,
            source_uri: Some(resource.final_url.clone()),
            document_hint: None,
        },
        storage_key,
        priority: 100,
        admitted_html: super::support::admitted_html_unit(extraction_plan),
    };
    let committed = commit_page_capture(state, page, &request, resource.http_status, staged.as_mut())
        .await
        .map_err(|error| {
            tracing::error!(run_id = %run.id, candidate_id = %page.id, ?error, "web capture materialization failed");
            failure(WebRunFailureCode::WebCaptureMaterializationFailed)
        })?;
    let Some(item_id) = committed else {
        // An armed guard checks committed references before reclaiming this key.
        let current = super::load_web_discovered_page(state, page.id)
            .await
            .map_err(|_| failure(WebRunFailureCode::WebCaptureMaterializationFailed))?;
        return current
            .mutation_item_id
            .ok_or_else(|| failure(WebRunFailureCode::WebCaptureMaterializationFailed));
    };
    if let Some(mut guard) = staged {
        guard.disarm();
    }
    Ok(item_id)
}

async fn commit_page_capture(
    state: &AppState,
    page: &WebDiscoveredPageRow,
    request: &WebCaptureMaterializationAdmissionRequest,
    http_status: i32,
    staged: Option<&mut super::PersistedRevisionSourceGuard>,
) -> anyhow::Result<Option<Uuid>> {
    let mut tx = match staged {
        Some(guard) => guard.take_transaction(
            request.workspace_id,
            request.library_id,
            &request.storage_key,
        )?,
        None => {
            content_mutation_repository::begin_source_write(
                &state.persistence.postgres,
                request.workspace_id,
                request.library_id,
                &request.storage_key,
                SourceWrite::Worker,
            )
            .await?
        }
    };
    let admission =
        admission_repository::admit_web_capture_in_transaction(&mut tx, request, None).await?;
    let (document_id, revision_id, item_id, reason, event) = match admission.into_bundle() {
        WebCaptureMaterializationAdmissionBundle::Ingested(bundle) => (
            bundle.document.id,
            Some(bundle.revision.ok_or(ApiError::Internal)?.id),
            bundle.item.ok_or(ApiError::Internal)?.id,
            page.classification_reason.as_deref(),
            "candidate_materialized",
        ),
        WebCaptureMaterializationAdmissionBundle::DuplicateContent {
            existing_document_id,
            item,
        } => (
            existing_document_id,
            None,
            item.id,
            Some(WebClassificationReason::DuplicateContent.as_str()),
            "candidate_materialized_duplicate",
        ),
    };
    let assigned = ingest_repository::assign_web_discovered_page(
        &mut *tx,
        page.id,
        page.candidate_state.as_str(),
        page.snapshot_storage_key.as_deref(),
        &ingest_repository::AssignWebDiscoveredPage {
            final_url: Some(&request.final_url),
            preferred_url: Some(&request.final_url),
            host_classification: None,
            candidate_state: WebCandidateState::Materialized.as_str(),
            classification_reason: reason,
            classification_detail: page.classification_detail.as_deref(),
            content_type: Some(&request.replacement.mime_type),
            http_status: Some(http_status),
            snapshot_storage_key: &request.storage_key,
            document_id: Some(document_id),
            result_revision_id: revision_id,
            mutation_item_id: Some(item_id),
            updated_at: Some(ironrag_contracts::Timestamp::now()),
        },
    )
    .await?;
    let Some(updated) = assigned else {
        tx.rollback().await?;
        return Ok(None);
    };
    anyhow::ensure!(
        updated.run_id == page.run_id
            && updated.snapshot_storage_key.as_deref() == Some(request.storage_key.as_str())
            && updated.mutation_item_id == Some(item_id),
        "snapshot owner changed"
    );
    tx.commit().await?;
    #[cfg(feature = "test-support")]
    if super::LOST_WEB_CAPTURE_ACK.try_with(|ack| ack.set(item_id).is_ok()).unwrap_or(false) {
        anyhow::bail!("web capture commit acknowledgement lost");
    }
    telemetry::web_candidate_event(telemetry::WebCandidateEvent {
        event,
        run_id: updated.run_id,
        candidate_id: updated.id,
        candidate_state: &updated.candidate_state,
        normalized_url: &request.final_url,
        depth: updated.depth,
        classification_reason: reason,
        host_classification: Some(&updated.host_classification),
    });
    Ok(Some(item_id))
}

async fn fail_single_page_run(
    service: &WebIngestService,
    state: &AppState,
    row: WebIngestRunRow,
    candidate_id: Uuid,
    failure: WebRunFailure,
) -> Result<WebIngestRunRow, ApiError> {
    let transitioned = ingest_repository::transition_web_discovered_page(
        &state.persistence.postgres,
        candidate_id,
        WebCandidateState::Processing.as_str(),
        &ingest_repository::TransitionWebDiscoveredPage {
            final_url: failure.final_url.as_deref(),
            preferred_url: failure.final_url.as_deref(),
            host_classification: None,
            candidate_state: WebCandidateState::Failed.as_str(),
            classification_reason: failure.candidate_reason.as_deref(),
            classification_detail: None,
            content_type: failure.content_type.as_deref(),
            http_status: failure.http_status,
            updated_at: Some(ironrag_contracts::Timestamp::now()),
        },
    )
    .await
    .map_err(|e| ApiError::internal_with_log(e, "internal"))?;
    if transitioned.is_none() {
        // COMMIT may have succeeded even though the client never received its reply.
        let current = super::load_web_discovered_page(state, candidate_id).await?;
        return settle_materialized_single_page(service, state, row, &current).await;
    }

    let failed_row = service.finish_run(state, row.id, Some(&failure.failure_code)).await?;
    telemetry::web_failure_event(telemetry::WebFailureEvent {
        event: "single_page_failed",
        run_id: row.id,
        candidate_id: Some(candidate_id),
        failure_code: &failure.failure_code,
        classification_reason: failure.candidate_reason.as_deref(),
        final_url: failure.final_url.as_deref(),
        content_type: failure.content_type.as_deref(),
        http_status: failure.http_status,
    });

    Ok(failed_row)
}
