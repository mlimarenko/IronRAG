use super::*;

pub(in super::super) async fn load_eligible_pages_for_run(
    _service: &WebIngestService,
    state: &AppState,
    run_id: Uuid,
) -> Result<Vec<WebDiscoveredPageRow>, ApiError> {
    Ok(ingest_repository::list_web_discovered_pages(&state.persistence.postgres, run_id)
        .await
        .map_err(|error| {
            error!(%run_id, db_error = %error, "web ingest failed to load discovered pages for run");
            ApiError::Internal
        })?
        .into_iter()
        .filter(|page| page.candidate_state == WebCandidateState::Eligible.as_str())
        .collect())
}

pub(in super::super) async fn mark_recursive_page_failed(
    service: &WebIngestService,
    state: &AppState,
    page: &WebDiscoveredPageRow,
    failure: WebRunFailure,
) -> Result<WebDiscoveredPageRow, ApiError> {
    let updated = ingest_repository::transition_web_discovered_page(
        &state.persistence.postgres,
        page.id,
        page.candidate_state.as_str(),
        &ingest_repository::TransitionWebDiscoveredPage {
            final_url: failure.final_url.as_deref().or(page.final_url.as_deref()),
            preferred_url: failure.final_url.as_deref().or(page.preferred_url.as_deref()),
            host_classification: Some(page.host_classification.as_str()),
            candidate_state: WebCandidateState::Failed.as_str(),
            classification_reason: failure
                .candidate_reason
                .as_deref()
                .or(page.classification_reason.as_deref()),
            classification_detail: page.classification_detail.as_deref(),
            content_type: failure.content_type.as_deref().or(page.content_type.as_deref()),
            http_status: failure.http_status.or(page.http_status),
            updated_at: Some(ironrag_contracts::Timestamp::now()),
        },
    )
    .await
    .map_err(|e| ApiError::internal_with_log(e, "internal"))?;
    let Some(updated) = updated else {
        let current = super::super::load_web_discovered_page(state, page.id).await?;
        if let Some(item_id) = current.mutation_item_id {
            service.settle_materialized_page_for_mutation_item(state, item_id).await?;
        }
        service.finish_run(state, current.run_id, None).await?;
        return Ok(current);
    };
    telemetry::web_failure_event(telemetry::WebFailureEvent {
        event: "candidate_failed",
        run_id: updated.run_id,
        candidate_id: Some(updated.id),
        failure_code: &failure.failure_code,
        classification_reason: updated.classification_reason.as_deref(),
        final_url: updated.final_url.as_deref(),
        content_type: updated.content_type.as_deref(),
        http_status: updated.http_status,
    });
    service.finish_run(state, updated.run_id, None).await?;
    Ok(updated)
}

pub(in super::super) async fn cancel_page_candidate(
    _service: &WebIngestService,
    state: &AppState,
    page: &WebDiscoveredPageRow,
) -> Result<WebDiscoveredPageRow, ApiError> {
    let updated = ingest_repository::transition_web_discovered_page(
        &state.persistence.postgres,
        page.id,
        page.candidate_state.as_str(),
        &ingest_repository::TransitionWebDiscoveredPage {
            final_url: page.final_url.as_deref(),
            preferred_url: page.preferred_url.as_deref(),
            host_classification: Some(page.host_classification.as_str()),
            candidate_state: WebCandidateState::Canceled.as_str(),
            classification_reason: Some(WebClassificationReason::CancelRequested.as_str()),
            classification_detail: page.classification_detail.as_deref(),
            content_type: page.content_type.as_deref(),
            http_status: page.http_status,
            updated_at: Some(ironrag_contracts::Timestamp::now()),
        },
    )
    .await
    .map_err(|e| ApiError::internal_with_log(e, "internal"))?;
    let Some(updated) = updated else {
        return super::super::load_web_discovered_page(state, page.id).await;
    };
    telemetry::web_candidate_event(telemetry::WebCandidateEvent {
        event: "candidate_canceled",
        run_id: updated.run_id,
        candidate_id: updated.id,
        candidate_state: &updated.candidate_state,
        normalized_url: &updated.normalized_url,
        depth: updated.depth,
        classification_reason: updated.classification_reason.as_deref(),
        host_classification: Some(updated.host_classification.as_str()),
    });
    Ok(updated)
}

pub(in super::super) async fn mark_pending_pages_canceled(
    service: &WebIngestService,
    state: &AppState,
    run_id: Uuid,
) -> Result<(), ApiError> {
    let pages = ingest_repository::list_web_discovered_pages(&state.persistence.postgres, run_id)
        .await
        .map_err(|e| ApiError::internal_with_log(e, "internal"))?;
    for page in pages {
        if matches!(page.candidate_state.as_str(), "discovered" | "eligible" | "queued") {
            let _ = service.cancel_page_candidate(state, &page).await?;
        }
    }
    Ok(())
}
