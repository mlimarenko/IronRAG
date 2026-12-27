use super::*;

/// Background executor for the batch rerun. Drives children through
/// `reprocess_single_document`, tracks counts, and settles the parent
/// `ops_async_operation` at the end with either `ready` (all children
/// succeeded) or `failed` (at least one child failed). A whole-batch
/// timeout is enforced via `tokio::time::timeout`; on timeout the parent
/// is marked failed with `batch_timeout`.
pub(super) async fn execute_batch_reprocess(
    state: AppState,
    operation: BatchDocumentOperation,
    timeout: Duration,
) -> bool {
    let total = operation.document_ids.len();
    let expected_children = i64::try_from(total).expect("batch selection exceeds i64");
    log_batch_reprocess_started(&operation, total);
    let parent_id = operation.parent_id;
    let state = Arc::new(state);

    let worker = async {
        let failure_count = run_batch_reprocess_children(state.clone(), operation).await;
        log_batch_reprocess_admit_completed(parent_id, failure_count, total);
        settle_parent_when_children_terminal(&state, parent_id, expected_children).await
    };

    match tokio::time::timeout(timeout, worker).await {
        Ok(settled) => settled,
        Err(_) => {
            log_batch_reprocess_timeout(parent_id, timeout);
            settle_batch_parent(&state, parent_id, "batch_timeout").await
        }
    }
}

fn log_batch_reprocess_started(operation: &BatchDocumentOperation, total: usize) {
    info!(
        parent_id = %operation.parent_id,
        library_id = %operation.library_id,
        workspace_id = %operation.workspace_id,
        total,
        parallelism = operation.parallelism,
        "batch reprocess started"
    );
}

fn log_batch_reprocess_timeout(parent_id: Uuid, timeout: Duration) {
    warn!(
        %parent_id,
        timeout_secs = timeout.as_secs(),
        "batch reprocess exceeded wall-clock budget; marking parent failed"
    );
}

fn log_batch_reprocess_admit_completed(parent_id: Uuid, failure_count: usize, total: usize) {
    info!(%parent_id, failures = failure_count, total, "batch reprocess admit phase completed");
}

/// Settle only after all selected children have been durably recorded and finished.
async fn settle_parent_when_children_terminal(
    state: &AppState,
    parent_id: Uuid,
    expected_children: i64,
) -> bool {
    // 30 min cap: matches the worst observed reference-scale batch rerun
    // wall time (9929 docs × graph rebuild). Past this window the
    // aggregate polling itself is the bigger cost; fall through.
    const SETTLE_BUDGET: Duration = Duration::from_mins(30);
    const POLL_INTERVAL: Duration = Duration::from_secs(5);

    let deadline = tokio::time::Instant::now() + SETTLE_BUDGET;
    loop {
        let Some(progress) = load_batch_parent_progress(state, parent_id).await else {
            return false;
        };
        if progress.total != expected_children || progress.in_flight == 0 {
            return settle_batch_parent(state, parent_id, "children_unconfirmed").await;
        }
        if tokio::time::Instant::now() >= deadline {
            warn!(
                %parent_id,
                total = progress.total,
                in_flight = progress.in_flight,
                "batch parent settle budget exhausted"
            );
            return settle_batch_parent(state, parent_id, "batch_timeout").await;
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
}

async fn load_batch_parent_progress(
    state: &AppState,
    parent_id: Uuid,
) -> Option<crate::domains::ops::OpsAsyncOperationProgress> {
    match state.application_services.ops.get_async_operation_progress(state, parent_id).await {
        Ok(progress) => Some(progress),
        Err(error) => {
            error!(
                %parent_id,
                error = %error,
                "failed to read batch parent progress — leaving parent row unsettled"
            );
            None
        }
    }
}

async fn settle_batch_parent(
    state: &AppState,
    parent_id: Uuid,
    fallback_failure_code: &str,
) -> bool {
    match state
        .application_services
        .ops
        .settle_fan_out_parent_from_children(
            state,
            parent_id,
            crate::services::ops::service::FanOutParentSettle {
                fallback_failure_code: Some(fallback_failure_code),
                childless_status: None,
                detail: None,
                guard: ops_repository::FanOutSettleGuard::InFlight,
            },
        )
        .await
    {
        Ok(Some(settled)) => {
            log_batch_parent_settled(parent_id, settled.status.as_str());
            true
        }
        Ok(None) => false,
        Err(error) => {
            log_batch_parent_settle_failed(parent_id, &error);
            false
        }
    }
}

fn log_batch_parent_settled(parent_id: Uuid, status: &str) {
    info!(
        %parent_id,
        status = %status,
        "batch parent settled on children terminal"
    );
}

fn log_batch_parent_settle_failed(parent_id: Uuid, error: &impl std::fmt::Display) {
    error!(%parent_id, error = %error, "failed to settle batch parent on children terminal");
}

/// Runs the child mutations in bounded parallel and returns the failure count.
/// Successes and failures are both tracked via child `ops_async_operation`
/// rows created by `admit_mutation`; this function is only responsible for
/// driving the fan-out and surfacing an overall failure tally so the parent
/// can settle.
async fn run_batch_reprocess_children(
    state: Arc<AppState>,
    operation: BatchDocumentOperation,
) -> usize {
    use futures::stream;

    let parent_id = operation.parent_id;
    let principal_id = operation.principal_id;
    let workspace_id = operation.workspace_id;
    let library_id = operation.library_id;
    let parallelism = operation.parallelism.max(1);
    let failure_count = stream::iter(operation.document_ids)
        .map(|document_id| {
            let state = state.clone();
            async move {
                match reprocess_single_document(
                    &state,
                    Some(parent_id),
                    principal_id,
                    None,
                    document_id,
                )
                .await
                {
                    Ok(_) => 0usize,
                    Err(error) => {
                        error!(%parent_id, %document_id, error = %error, "batch child rerun failed");
                        let failure_code = match &error {
                            ApiError::ServiceUnavailable { kind: "source_unavailable", .. }
                            | ApiError::VisibilityIntentRequired(_)
                            | ApiError::VisibilityIntentSuperseded(_)
                            | ApiError::VisibilityBindingConflict(_)
                            | ApiError::ConflictingMutation(_)
                            | ApiError::StaleRevision(_) => error.kind(),
                            _ => "admission_refused",
                        };
                        if let Err(record_error) = state.application_services.ops.create_async_operation(
                            &state,
                            CreateAsyncOperationCommand {
                                workspace_id,
                                library_id: Some(library_id),
                                operation_kind: "content_mutation".to_owned(),
                                surface_kind: "rest".to_owned(),
                                requested_by_principal_id: Some(principal_id),
                                status: "failed".to_owned(),
                                subject_kind: "document".to_owned(),
                                subject_id: Some(document_id),
                                parent_async_operation_id: Some(parent_id),
                                completed_at: Some(ironrag_contracts::Timestamp::now()),
                                failure_code: Some(failure_code.to_owned()),
                            },
                        ).await {
                            error!(%parent_id, %document_id, error = %record_error, "failed to record batch admission refusal");
                        }
                        1usize
                    }
                }
            }
        })
        .buffer_unordered(parallelism)
        .collect::<Vec<usize>>()
        .await;
    failure_count.into_iter().sum()
}
