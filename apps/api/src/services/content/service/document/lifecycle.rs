use super::*;

impl ContentService {
    /// The document head's latest mutation while it is still non-terminal
    /// (`accepted`/`running`); `None` when there is no head, no mutation, or the
    /// mutation already reached a terminal state.
    async fn latest_inflight_mutation(
        &self,
        state: &AppState,
        document_id: Uuid,
    ) -> Result<Option<content_mutation_repository::ContentMutationRow>, ApiError> {
        let Some(head) = self.get_document_head(state, document_id).await? else {
            return Ok(None);
        };
        let Some(latest_mutation_id) = head.latest_mutation_id else {
            return Ok(None);
        };
        let Some(latest_mutation) = content_mutation_repository::get_mutation_by_id(
            &state.persistence.postgres,
            latest_mutation_id,
        )
        .await
        .map_err(|e| ApiError::internal_with_log(e, "internal"))?
        else {
            return Ok(None);
        };
        if matches!(latest_mutation.mutation_state.as_str(), "accepted" | "running") {
            Ok(Some(latest_mutation))
        } else {
            Ok(None)
        }
    }

    pub async fn ensure_document_accepts_new_mutation(
        &self,
        state: &AppState,
        document_id: Uuid,
        operation_kind: &str,
    ) -> Result<(), ApiError> {
        let document = content_document_repository::get_document_by_id(
            &state.persistence.postgres,
            document_id,
        )
        .await
        .map_err(|e| ApiError::internal_with_log(e, "internal"))?
        .ok_or_else(|| ApiError::resource_not_found("document", document_id))?;
        if document.document_state == "deleted" || document.deleted_at.is_some() {
            return Err(ApiError::BadRequest(if operation_kind == MUTATION_KIND_DELETE {
                "document is already deleted".to_string()
            } else {
                "deleted documents do not accept new mutations".to_string()
            }));
        }
        let Some(latest_mutation) = self.latest_inflight_mutation(state, document_id).await? else {
            return Ok(());
        };
        // The reconcile returns the state it set when it acted; `None` means it
        // left the mutation alone, and the helper only ever returns an inflight
        // row, so either way an unreconciled row still blocks a new mutation.
        let still_inflight = self
            .reconcile_stale_inflight_mutation_if_terminal(state, &latest_mutation)
            .await?
            .is_none_or(|state| matches!(state.as_str(), "accepted" | "running"));
        if operation_kind != MUTATION_KIND_DELETE && still_inflight {
            return Err(ApiError::ConflictingMutation(
                "document is still processing a previous mutation".to_string(),
            ));
        }
        Ok(())
    }

    async fn reconcile_stale_inflight_mutation_if_terminal(
        &self,
        state: &AppState,
        latest_mutation: &content_mutation_repository::ContentMutationRow,
    ) -> Result<Option<String>, ApiError> {
        let admission = self.get_mutation_admission(state, latest_mutation.id).await?;
        let job_handle = state
            .application_services
            .ingest
            .get_job_handle_by_mutation_id(state, latest_mutation.id)
            .await?;
        let job_failed =
            job_handle.as_ref().is_some_and(|handle| handle.job.queue_state == "failed");
        let attempt_failed = job_handle
            .as_ref()
            .and_then(|handle| handle.latest_attempt.as_ref())
            .is_some_and(|attempt| {
                matches!(attempt.attempt_state.as_str(), "failed" | "abandoned" | "canceled")
            });
        let async_operation_failed = admission.async_operation_id.and_then(|operation_id| {
            job_handle
                .as_ref()
                .and_then(|handle| handle.async_operation.as_ref())
                .filter(|operation| operation.id == operation_id)
                .map(|operation| operation.status.as_str() == ASYNC_OP_STATUS_FAILED)
        }) == Some(true);

        if !(job_failed || attempt_failed || async_operation_failed) {
            return Ok(None);
        }

        let failure_code = job_handle
            .as_ref()
            .and_then(|handle| handle.latest_attempt.as_ref())
            .and_then(|attempt| attempt.failure_code.clone())
            .or_else(|| {
                job_handle
                    .as_ref()
                    .and_then(|handle| handle.async_operation.as_ref())
                    .and_then(|operation| operation.failure_code.clone())
            })
            .unwrap_or_else(|| "\u{63}anonical_pipeline_failed".to_string());
        let failure_message = format!(
            "terminal ingest failure left mutation {} in {}",
            latest_mutation.id, latest_mutation.mutation_state
        );
        let reconciled = self
            .reconcile_failed_ingest_mutation(
                state,
                ReconcileFailedIngestMutationCommand {
                    mutation_id: latest_mutation.id,
                    failure_code,
                    failure_message,
                },
            )
            .await?;
        Ok(Some(reconciled.mutation.mutation_state))
    }
}
