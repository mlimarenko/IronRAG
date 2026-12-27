use super::*;
use crate::infra::repositories::admission_repository::WebPageAdmission;

impl WebIngestService {
    pub async fn execute_recursive_discovery_job(
        &self,
        state: &AppState,
        run_id: Uuid,
    ) -> Result<(), ApiError> {
        let run = self.get_run_row(state, run_id).await?;
        if web_run_is_terminal(&run.run_state) {
            return Ok(());
        }
        if run.cancel_requested_at.is_some() {
            return self.cancel_and_settle_recursive_run(state, run.id).await;
        }
        let seed_candidate = load_run_seed_candidate(state, &run).await?;
        if run.mode == WebIngestMode::SinglePage.as_str() {
            let _ = self.execute_single_page_run(state, run, seed_candidate).await?;
            return Ok(());
        }
        let latest_run =
            Box::pin(self.resolve_recursive_discovery_phase(state, run_id, run, seed_candidate))
                .await?;
        if web_run_is_terminal(&latest_run.run_state) {
            return Ok(());
        }
        if latest_run.cancel_requested_at.is_some() {
            return self.cancel_and_settle_recursive_run(state, latest_run.id).await;
        }
        let eligible_pages = self.load_eligible_pages_for_run(state, latest_run.id).await?;
        if eligible_pages.is_empty() {
            self.finish_run(state, latest_run.id, None).await?;
            return Ok(());
        }

        self.queue_recursive_processing_run(state, run_id, latest_run, &eligible_pages).await
    }

    /// Move a non-terminal refetch into discovery when needed, run scope
    /// discovery, and return the refreshed run row.
    async fn resolve_recursive_discovery_phase(
        &self,
        state: &AppState,
        run_id: Uuid,
        run: WebIngestRunRow,
        seed_candidate: WebDiscoveredPageRow,
    ) -> Result<WebIngestRunRow, ApiError> {
        if run.run_state == WebRunState::Processing.as_str() {
            return Ok(run);
        }
        let discovering_row = if run.run_state == WebRunState::Discovering.as_str() {
            run
        } else {
            self.transition_run_state(state, run_id, WebRunState::Discovering).await?
        };
        if discovering_row.run_state != WebRunState::Discovering.as_str()
            || discovering_row.cancel_requested_at.is_some()
        {
            return Ok(discovering_row);
        }
        telemetry::web_run_event(
            "discovery_started",
            discovering_row.id,
            discovering_row.library_id,
            &discovering_row.mode,
            &discovering_row.run_state,
            &discovering_row.seed_url,
        );
        let _eligible_pages =
            self.discover_recursive_scope(state, &discovering_row, seed_candidate).await?;
        match self.get_run_row(state, run_id).await {
            Ok(run) => Ok(run),
            Err(error) => {
                log_recursive_run_refresh_failure(run_id, &error);
                Err(error)
            }
        }
    }

    /// Transition into processing and queue one worker job per eligible page.
    async fn queue_recursive_processing_run(
        &self,
        state: &AppState,
        run_id: Uuid,
        latest_run: WebIngestRunRow,
        eligible_pages: &[WebDiscoveredPageRow],
    ) -> Result<(), ApiError> {
        let processing_row =
            match self.transition_run_state(state, latest_run.id, WebRunState::Processing).await {
                Ok(run) => run,
                Err(error) => {
                    log_recursive_transition_failure(run_id, &error);
                    return Err(error);
                }
            };
        if web_run_is_terminal(&processing_row.run_state) {
            return Ok(());
        }
        if processing_row.cancel_requested_at.is_some() {
            return self.cancel_and_settle_recursive_run(state, run_id).await;
        }
        telemetry::web_run_event(
            "processing_started",
            processing_row.id,
            processing_row.library_id,
            &processing_row.mode,
            &processing_row.run_state,
            &processing_row.seed_url,
        );
        for page in eligible_pages {
            match admission_repository::queue_web_discovered_page(
                &state.persistence.postgres,
                &processing_row,
                page.id,
            )
            .await
            .map_err(|error| ApiError::internal_with_log(error, "queue recursive web page"))?
            {
                WebPageAdmission::RunClosed => break,
                WebPageAdmission::AlreadyHandled => continue,
                WebPageAdmission::Queued => {
                    telemetry::web_candidate_event(telemetry::WebCandidateEvent {
                        event: "candidate_queued",
                        run_id,
                        candidate_id: page.id,
                        candidate_state: WebCandidateState::Queued.as_str(),
                        normalized_url: &page.normalized_url,
                        depth: page.depth,
                        classification_reason: page.classification_reason.as_deref(),
                        host_classification: Some(page.host_classification.as_str()),
                    })
                }
            }
        }
        self.finish_run(state, processing_row.id, None).await?;
        Ok(())
    }

    async fn cancel_and_settle_recursive_run(
        &self,
        state: &AppState,
        run_id: Uuid,
    ) -> Result<(), ApiError> {
        self.mark_pending_pages_canceled(state, run_id).await?;
        self.finish_run(state, run_id, None).await?;
        Ok(())
    }

    pub async fn execute_recursive_page_job(
        &self,
        state: &AppState,
        candidate_id: Uuid,
    ) -> Result<(), ApiError> {
        let candidate = load_web_discovered_page(state, candidate_id).await?;
        let run = self.get_run_row(state, candidate.run_id).await?;

        if candidate.candidate_state == WebCandidateState::Materialized.as_str() {
            let mutation_item_id = materialized_mutation_item_id(&candidate)?;
            let _ =
                self.settle_materialized_page_for_mutation_item(state, mutation_item_id).await?;
            return Ok(());
        }

        if recursive_candidate_is_terminal(&candidate.candidate_state) {
            self.finish_run(state, run.id, None).await?;
            return Ok(());
        }

        if run.cancel_requested_at.is_some() || run.run_state == WebRunState::Canceled.as_str() {
            let _ = self.cancel_page_candidate(state, &candidate).await?;
            self.finish_run(state, run.id, None).await?;
            return Ok(());
        }

        let processing_page = mark_candidate_processing(state, &candidate).await?;
        if processing_page.candidate_state != WebCandidateState::Processing.as_str() {
            // A concurrent handler advanced the page past processing; settle
            // its materialized item, if any, and let the run finalize.
            if processing_page.candidate_state == WebCandidateState::Materialized.as_str() {
                let mutation_item_id = materialized_mutation_item_id(&processing_page)?;
                let _ = self
                    .settle_materialized_page_for_mutation_item(state, mutation_item_id)
                    .await?;
            }
            self.finish_run(state, run.id, None).await?;
            return Ok(());
        }
        let resource = match self.load_candidate_snapshot_resource(state, &processing_page).await {
            Ok(resource) => resource,
            Err(failure) => {
                let _ = self.mark_recursive_page_failed(state, &processing_page, failure).await?;
                return Ok(());
            }
        };

        match single_page::materialize_snapshot_resource(state, &run, &processing_page, &resource)
            .await
        {
            Ok(item_id) => {
                self.settle_materialized_page_for_mutation_item(state, item_id).await?;
            }
            Err(failure) => {
                self.mark_recursive_page_failed(state, &processing_page, failure).await?;
            }
        }
        Ok(())
    }

    pub async fn fail_recursive_discovery_job(
        &self,
        state: &AppState,
        run_id: Uuid,
        _failure_code: &str,
    ) -> Result<(), ApiError> {
        let run = self
            .finish_run(state, run_id, Some(WebRunFailureCode::WebDiscoveryFailed.as_str()))
            .await?;
        if !web_run_is_terminal(&run.run_state) {
            self.reconcile_terminal_materialized_pages(state, run_id).await?;
        }
        Ok(())
    }

    pub async fn fail_recursive_page_job(
        &self,
        state: &AppState,
        candidate_id: Uuid,
        failure_code: &str,
    ) -> Result<(), ApiError> {
        let candidate = load_web_discovered_page(state, candidate_id).await?;
        let failure = WebRunFailure {
            failure_code: failure_code.to_string(),
            candidate_reason: None,
            final_url: candidate.final_url.clone().or_else(|| candidate.preferred_url.clone()),
            content_type: candidate.content_type.clone(),
            http_status: candidate.http_status,
        };
        let _ = self.mark_recursive_page_failed(state, &candidate, failure).await?;
        Ok(())
    }
}

async fn load_run_seed_candidate(
    state: &AppState,
    run: &WebIngestRunRow,
) -> Result<WebDiscoveredPageRow, ApiError> {
    ingest_repository::get_web_discovered_page_by_run_and_normalized_url(
        &state.persistence.postgres,
        run.id,
        &run.normalized_seed_url,
    )
    .await
    .map_err(|e| ApiError::internal_with_log(e, "internal"))?
    .ok_or_else(|| ApiError::resource_not_found("web_discovered_page", run.id))
}

fn recursive_candidate_is_terminal(candidate_state: &str) -> bool {
    matches!(
        candidate_state,
        "processed" | "failed" | "canceled" | "blocked" | "excluded" | "duplicate"
    )
}

fn materialized_mutation_item_id(candidate: &WebDiscoveredPageRow) -> Result<Uuid, ApiError> {
    candidate.mutation_item_id.ok_or_else(|| {
        ApiError::internal_with_log(
            anyhow::anyhow!("materialized web page is missing mutation_item_id"),
            "settle materialized recursive-page retry",
        )
    })
}

async fn mark_candidate_processing(
    state: &AppState,
    candidate: &WebDiscoveredPageRow,
) -> Result<WebDiscoveredPageRow, ApiError> {
    let updated = ingest_repository::transition_web_discovered_page(
        &state.persistence.postgres,
        candidate.id,
        candidate.candidate_state.as_str(),
        &ingest_repository::TransitionWebDiscoveredPage {
            final_url: candidate.final_url.as_deref(),
            preferred_url: candidate.preferred_url.as_deref(),
            host_classification: Some(candidate.host_classification.as_str()),
            candidate_state: WebCandidateState::Processing.as_str(),
            classification_reason: candidate.classification_reason.as_deref(),
            classification_detail: candidate.classification_detail.as_deref(),
            content_type: candidate.content_type.as_deref(),
            http_status: candidate.http_status,
            updated_at: Some(ironrag_contracts::Timestamp::now()),
        },
    )
    .await
    .map_err(|e| ApiError::internal_with_log(e, "internal"))?;
    match updated {
        Some(row) => Ok(row),
        // A concurrent handler moved the page on; report its current state.
        None => load_web_discovered_page(state, candidate.id).await,
    }
}

fn log_recursive_run_refresh_failure(run_id: Uuid, error: &ApiError) {
    error!(%run_id, error = %error, "web ingest failed to refresh recursive run after discovery");
}

fn log_recursive_transition_failure(run_id: Uuid, error: &ApiError) {
    error!(%run_id, error = %error, "web ingest failed to transition recursive run into processing");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recursive_run_stops_only_after_a_terminal_outcome() {
        for (state, terminal) in [
            (WebRunState::Accepted, false),
            (WebRunState::Discovering, false),
            (WebRunState::Processing, false),
            (WebRunState::Completed, true),
            (WebRunState::CompletedPartial, true),
            (WebRunState::Failed, true),
            (WebRunState::Canceled, true),
        ] {
            assert_eq!(web_run_is_terminal(state.as_str()), terminal, "{state:?}");
        }
        assert!(!web_run_is_terminal("unknown"));
    }

    #[test]
    fn recursive_candidate_materialization_still_requires_settlement() {
        for (state, terminal) in [
            (WebCandidateState::Discovered, false),
            (WebCandidateState::Eligible, false),
            (WebCandidateState::Queued, false),
            (WebCandidateState::Processing, false),
            (WebCandidateState::Materialized, false),
            (WebCandidateState::Processed, true),
            (WebCandidateState::Failed, true),
            (WebCandidateState::Canceled, true),
            (WebCandidateState::Blocked, true),
            (WebCandidateState::Excluded, true),
            (WebCandidateState::Duplicate, true),
        ] {
            assert_eq!(recursive_candidate_is_terminal(state.as_str()), terminal, "{state:?}");
        }
        assert!(!recursive_candidate_is_terminal("unknown"));
    }
}
