use time::SignedDuration;

use crate::domains::{
    content::{ContentDocumentPipelineJob, ContentMutation},
    runtime_ingestion::{RuntimeDocumentActivityStatus, RuntimeIngestionStatus},
};

#[derive(Debug, Clone)]
pub struct IngestActivityService {
    freshness_window: SignedDuration,
    stalled_after: SignedDuration,
}

impl Default for IngestActivityService {
    fn default() -> Self {
        Self::new(45, 180)
    }
}

impl IngestActivityService {
    #[must_use]
    pub fn new(freshness_seconds: u64, stalled_after_seconds: u64) -> Self {
        Self {
            freshness_window: SignedDuration::seconds(
                i64::try_from(freshness_seconds).unwrap_or(45),
            ),
            stalled_after: SignedDuration::seconds(
                i64::try_from(stalled_after_seconds).unwrap_or(180),
            ),
        }
    }

    #[must_use]
    pub fn is_activity_fresh(
        &self,
        last_activity_at: Option<ironrag_contracts::Timestamp>,
        now: ironrag_contracts::Timestamp,
    ) -> bool {
        last_activity_at.is_some_and(|value| now - value <= self.freshness_window)
    }

    #[must_use]
    pub fn derive_status(
        &self,
        run_status: RuntimeIngestionStatus,
        claimed_at: Option<ironrag_contracts::Timestamp>,
        last_activity_at: Option<ironrag_contracts::Timestamp>,
        _latest_error: Option<&str>,
        now: ironrag_contracts::Timestamp,
    ) -> RuntimeDocumentActivityStatus {
        match run_status {
            RuntimeIngestionStatus::Ready => RuntimeDocumentActivityStatus::Ready,
            RuntimeIngestionStatus::Failed => RuntimeDocumentActivityStatus::Failed,
            RuntimeIngestionStatus::Queued => {
                derive_queued_status(claimed_at, now, self.stalled_after)
            }
            RuntimeIngestionStatus::Processing => {
                if self.is_activity_fresh(last_activity_at, now) {
                    RuntimeDocumentActivityStatus::Active
                } else {
                    RuntimeDocumentActivityStatus::Stalled
                }
            }
        }
    }

    #[must_use]
    pub fn stalled_reason(
        &self,
        run_status: RuntimeIngestionStatus,
        claimed_at: Option<ironrag_contracts::Timestamp>,
        last_activity_at: Option<ironrag_contracts::Timestamp>,
        latest_error: Option<&str>,
        now: ironrag_contracts::Timestamp,
    ) -> Option<String> {
        match run_status {
            RuntimeIngestionStatus::Queued => {
                let status = derive_queued_status(claimed_at, now, self.stalled_after);
                if status != RuntimeDocumentActivityStatus::Stalled {
                    return None;
                }
            }
            RuntimeIngestionStatus::Processing => {
                if self.is_activity_fresh(last_activity_at, now) {
                    return None;
                }
            }
            RuntimeIngestionStatus::Ready | RuntimeIngestionStatus::Failed => return None,
        }
        if let Some(message) = latest_error.filter(|message| !message.trim().is_empty()) {
            return Some(message.trim().to_string());
        }
        let idle_since = match run_status {
            RuntimeIngestionStatus::Queued => claimed_at,
            RuntimeIngestionStatus::Processing => last_activity_at,
            RuntimeIngestionStatus::Ready | RuntimeIngestionStatus::Failed => None,
        };
        idle_since.map(|value| {
            let idle = now - value;
            if idle >= self.stalled_after {
                match run_status {
                    RuntimeIngestionStatus::Queued => {
                        format!(
                            "claimed but no visible activity followed for {}s",
                            idle.whole_seconds()
                        )
                    }
                    RuntimeIngestionStatus::Processing => {
                        format!("no visible activity for {}s", idle.whole_seconds())
                    }
                    RuntimeIngestionStatus::Ready | RuntimeIngestionStatus::Failed => {
                        "activity freshness window elapsed".to_string()
                    }
                }
            } else {
                "activity freshness window elapsed".to_string()
            }
        })
    }

    #[must_use]
    pub fn derive_document_activity(
        &self,
        latest_mutation: Option<&ContentMutation>,
        latest_job: Option<&ContentDocumentPipelineJob>,
        text_ready: bool,
        graph_ready: bool,
        now: ironrag_contracts::Timestamp,
    ) -> RuntimeDocumentActivityStatus {
        if document_head_has_no_recorded_work(latest_mutation, latest_job, text_ready, graph_ready)
        {
            return RuntimeDocumentActivityStatus::Stalled;
        }
        let signal = document_activity_signal(latest_mutation, latest_job, text_ready, graph_ready);
        self.derive_status(
            signal.run_status,
            signal.claimed_at,
            signal.last_activity_at,
            signal.latest_error,
            now,
        )
    }

    #[must_use]
    pub fn document_stalled_reason(
        &self,
        latest_mutation: Option<&ContentMutation>,
        latest_job: Option<&ContentDocumentPipelineJob>,
        text_ready: bool,
        graph_ready: bool,
        now: ironrag_contracts::Timestamp,
    ) -> Option<String> {
        if document_head_has_no_recorded_work(latest_mutation, latest_job, text_ready, graph_ready)
        {
            return Some("admitted without content; no ingest work exists".to_string());
        }
        let signal = document_activity_signal(latest_mutation, latest_job, text_ready, graph_ready);
        self.stalled_reason(
            signal.run_status,
            signal.claimed_at,
            signal.last_activity_at,
            signal.latest_error,
            now,
        )
    }
}

/// True when nothing about this document's pipeline history is knowable: no
/// ingest job, no mutation, and no readable content either way. Distinct from
/// every other shape `document_activity_signal` maps to `Queued` — those
/// always carry a `claimed_at` (from the job or the mutation) that lets
/// `derive_status`'s idle timer age the document into `Stalled` on its own.
/// This one carries neither, so without this check it is `Queued` forever.
///
/// Reached only by documents whose `content_document_head.latest_mutation_id`
/// is unset — every live admission path (`admit_content_with_failpoint` /
/// `promote_pending_head`) has written that column unconditionally since the
/// atomic-admission refactor of 2026-07-15; the six documents this shape was
/// found on all predate it (IRG-107).
fn document_head_has_no_recorded_work(
    latest_mutation: Option<&ContentMutation>,
    latest_job: Option<&ContentDocumentPipelineJob>,
    text_ready: bool,
    graph_ready: bool,
) -> bool {
    latest_mutation.is_none() && latest_job.is_none() && !text_ready && !graph_ready
}

struct DocumentActivitySignal<'a> {
    run_status: RuntimeIngestionStatus,
    claimed_at: Option<ironrag_contracts::Timestamp>,
    last_activity_at: Option<ironrag_contracts::Timestamp>,
    latest_error: Option<&'a str>,
}

fn document_activity_signal<'a>(
    latest_mutation: Option<&'a ContentMutation>,
    latest_job: Option<&'a ContentDocumentPipelineJob>,
    text_ready: bool,
    graph_ready: bool,
) -> DocumentActivitySignal<'a> {
    if let Some(job) = latest_job {
        let run_status = map_job_queue_state(&job.queue_state, text_ready, graph_ready);
        return DocumentActivitySignal {
            run_status,
            claimed_at: job.claimed_at,
            last_activity_at: job.last_activity_at.or(job.completed_at).or(Some(job.queued_at)),
            latest_error: job.failure_code.as_deref(),
        };
    }

    if let Some(mutation) = latest_mutation {
        let run_status = match mutation.mutation_state.as_str() {
            "accepted" | "running" => RuntimeIngestionStatus::Processing,
            "failed" => RuntimeIngestionStatus::Failed,
            "canceled" => ready_ingestion_status(text_ready, graph_ready)
                .unwrap_or(RuntimeIngestionStatus::Failed),
            _ if graph_ready => RuntimeIngestionStatus::Ready,
            _ if text_ready => RuntimeIngestionStatus::Ready,
            _ => RuntimeIngestionStatus::Queued,
        };
        return DocumentActivitySignal {
            run_status,
            claimed_at: Some(mutation.requested_at),
            last_activity_at: mutation.completed_at.or(Some(mutation.requested_at)),
            latest_error: mutation.failure_code.as_deref(),
        };
    }

    DocumentActivitySignal {
        run_status: if graph_ready || text_ready {
            RuntimeIngestionStatus::Ready
        } else {
            RuntimeIngestionStatus::Queued
        },
        claimed_at: None,
        last_activity_at: None,
        latest_error: None,
    }
}

fn map_job_queue_state(
    queue_state: &str,
    text_ready: bool,
    graph_ready: bool,
) -> RuntimeIngestionStatus {
    match queue_state {
        "queued" => RuntimeIngestionStatus::Queued,
        "leased" => RuntimeIngestionStatus::Processing,
        "completed" if graph_ready => RuntimeIngestionStatus::Ready,
        "completed" if text_ready => RuntimeIngestionStatus::Ready,
        "completed" => RuntimeIngestionStatus::Processing,
        "failed" => RuntimeIngestionStatus::Failed,
        "canceled" => ready_ingestion_status(text_ready, graph_ready)
            .unwrap_or(RuntimeIngestionStatus::Failed),
        _ => RuntimeIngestionStatus::Processing,
    }
}

const fn ready_ingestion_status(
    text_ready: bool,
    graph_ready: bool,
) -> Option<RuntimeIngestionStatus> {
    if graph_ready || text_ready { Some(RuntimeIngestionStatus::Ready) } else { None }
}

fn derive_queued_status(
    claimed_at: Option<ironrag_contracts::Timestamp>,
    now: ironrag_contracts::Timestamp,
    stalled_after: SignedDuration,
) -> RuntimeDocumentActivityStatus {
    if claimed_at.is_some_and(|value| now - value >= stalled_after) {
        RuntimeDocumentActivityStatus::Stalled
    } else {
        RuntimeDocumentActivityStatus::Queued
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domains::content::{ContentDocumentPipelineJob, ContentMutation};
    use uuid::Uuid;

    #[test]
    fn processing_with_fresh_activity_is_active() {
        let service = IngestActivityService::new(45, 180);
        let now = ironrag_contracts::Timestamp::now();

        assert_eq!(
            service.derive_status(
                RuntimeIngestionStatus::Processing,
                None,
                Some(now - SignedDuration::seconds(10)),
                None,
                now,
            ),
            RuntimeDocumentActivityStatus::Active
        );
    }

    #[test]
    fn queued_status_is_not_inferred_from_untyped_error_text() {
        let service = IngestActivityService::default();
        let now = ironrag_contracts::Timestamp::now();

        assert_eq!(
            service.derive_status(
                RuntimeIngestionStatus::Queued,
                Some(now - SignedDuration::seconds(15)),
                None,
                Some("worker heartbeat stalled before completion; requeued for retry"),
                now,
            ),
            RuntimeDocumentActivityStatus::Queued
        );
    }

    #[test]
    fn stale_processing_status_is_not_inferred_from_untyped_error_text() {
        let service = IngestActivityService::default();
        let now = ironrag_contracts::Timestamp::now();

        assert_eq!(
            service.derive_status(
                RuntimeIngestionStatus::Processing,
                None,
                Some(now - SignedDuration::seconds(300)),
                Some("blocked while waiting; requeue for retry"),
                now,
            ),
            RuntimeDocumentActivityStatus::Stalled
        );
    }

    #[test]
    fn queued_without_claim_stays_queued_even_when_old() {
        let service = IngestActivityService::new(45, 180);
        let now = ironrag_contracts::Timestamp::now();

        assert_eq!(
            service.derive_status(
                RuntimeIngestionStatus::Queued,
                None,
                Some(now - SignedDuration::seconds(300)),
                None,
                now,
            ),
            RuntimeDocumentActivityStatus::Queued
        );
        assert_eq!(
            service.stalled_reason(
                RuntimeIngestionStatus::Queued,
                None,
                Some(now - SignedDuration::seconds(300)),
                None,
                now,
            ),
            None
        );
    }

    #[test]
    fn queued_with_stale_claim_becomes_stalled() {
        let service = IngestActivityService::new(45, 180);
        let now = ironrag_contracts::Timestamp::now();

        assert_eq!(
            service.derive_status(
                RuntimeIngestionStatus::Queued,
                Some(now - SignedDuration::seconds(300)),
                None,
                None,
                now,
            ),
            RuntimeDocumentActivityStatus::Stalled
        );
        assert_eq!(
            service.stalled_reason(
                RuntimeIngestionStatus::Queued,
                Some(now - SignedDuration::seconds(300)),
                None,
                None,
                now,
            ),
            Some("claimed but no visible activity followed for 300s".to_string())
        );
    }

    #[test]
    fn leased_document_job_with_stale_heartbeat_becomes_stalled() {
        let service = IngestActivityService::new(45, 180);
        let now = ironrag_contracts::Timestamp::now();
        let job = ContentDocumentPipelineJob {
            id: Uuid::now_v7(),
            workspace_id: Uuid::now_v7(),
            library_id: Uuid::now_v7(),
            mutation_id: Some(Uuid::now_v7()),
            async_operation_id: None,
            job_kind: "content_mutation".to_string(),
            queue_state: "leased".to_string(),
            queued_at: now - SignedDuration::seconds(600),
            available_at: now - SignedDuration::seconds(600),
            completed_at: None,
            claimed_at: Some(now - SignedDuration::seconds(300)),
            last_activity_at: Some(now - SignedDuration::seconds(300)),
            current_stage: Some("extract_content".to_string()),
            failure_code: None,
            retryable: false,
        };

        assert_eq!(
            service.derive_document_activity(None, Some(&job), false, false, now),
            RuntimeDocumentActivityStatus::Stalled
        );
        assert_eq!(
            service.document_stalled_reason(None, Some(&job), false, false, now),
            Some("no visible activity for 300s".to_string())
        );
    }

    fn mutation_fixture(
        operation_kind: &str,
        mutation_state: &str,
        requested_secs_ago: i64,
        completed_secs_ago: i64,
        now: ironrag_contracts::Timestamp,
    ) -> ContentMutation {
        ContentMutation {
            id: Uuid::now_v7(),
            workspace_id: Uuid::now_v7(),
            library_id: Uuid::now_v7(),
            operation_kind: operation_kind.to_string(),
            mutation_state: mutation_state.to_string(),
            requested_at: now - SignedDuration::seconds(requested_secs_ago),
            completed_at: Some(now - SignedDuration::seconds(completed_secs_ago)),
            requested_by_principal_id: None,
            request_surface: "test".to_string(),
            idempotency_key: None,
            source_identity: None,
            failure_code: None,
            conflict_code: None,
        }
    }

    #[test]
    fn applied_document_mutation_without_job_is_ready_when_text_is_readable() {
        let service = IngestActivityService::default();
        let now = ironrag_contracts::Timestamp::now();
        let mutation = mutation_fixture("web_capture", "applied", 10, 5, now);

        assert_eq!(
            service.derive_document_activity(Some(&mutation), None, true, false, now),
            RuntimeDocumentActivityStatus::Ready
        );
        assert_eq!(service.document_stalled_reason(Some(&mutation), None, true, false, now), None);
    }

    #[test]
    fn canceled_job_is_ready_when_text_is_already_readable() {
        let service = IngestActivityService::default();
        let now = ironrag_contracts::Timestamp::now();
        let job = ContentDocumentPipelineJob {
            id: Uuid::now_v7(),
            workspace_id: Uuid::now_v7(),
            library_id: Uuid::now_v7(),
            mutation_id: Some(Uuid::now_v7()),
            async_operation_id: None,
            job_kind: "content_mutation".to_string(),
            queue_state: "canceled".to_string(),
            queued_at: now - SignedDuration::seconds(600),
            available_at: now - SignedDuration::seconds(600),
            completed_at: Some(now - SignedDuration::seconds(300)),
            claimed_at: Some(now - SignedDuration::seconds(500)),
            last_activity_at: Some(now - SignedDuration::seconds(400)),
            current_stage: Some("extract_content".to_string()),
            failure_code: None,
            retryable: false,
        };

        assert_eq!(
            service.derive_document_activity(None, Some(&job), true, false, now),
            RuntimeDocumentActivityStatus::Ready
        );
        assert_eq!(service.document_stalled_reason(None, Some(&job), true, false, now), None);
    }

    #[test]
    fn canceled_mutation_is_ready_when_text_is_already_readable() {
        let service = IngestActivityService::default();
        let now = ironrag_contracts::Timestamp::now();
        let mutation = mutation_fixture("upload", "canceled", 600, 300, now);

        assert_eq!(
            service.derive_document_activity(Some(&mutation), None, true, false, now),
            RuntimeDocumentActivityStatus::Ready
        );
        assert_eq!(service.document_stalled_reason(Some(&mutation), None, true, false, now), None);
    }

    #[test]
    fn canceled_job_without_readable_artifact_is_failed() {
        let service = IngestActivityService::default();
        let now = ironrag_contracts::Timestamp::now();
        let job = ContentDocumentPipelineJob {
            id: Uuid::now_v7(),
            workspace_id: Uuid::now_v7(),
            library_id: Uuid::now_v7(),
            mutation_id: Some(Uuid::now_v7()),
            async_operation_id: None,
            job_kind: "content_mutation".to_string(),
            queue_state: "canceled".to_string(),
            queued_at: now - SignedDuration::seconds(600),
            available_at: now - SignedDuration::seconds(600),
            completed_at: Some(now - SignedDuration::seconds(300)),
            claimed_at: Some(now - SignedDuration::seconds(500)),
            last_activity_at: Some(now - SignedDuration::seconds(400)),
            current_stage: Some("extract_content".to_string()),
            failure_code: None,
            retryable: false,
        };

        assert_eq!(
            service.derive_document_activity(None, Some(&job), false, false, now),
            RuntimeDocumentActivityStatus::Failed
        );
    }

    #[test]
    fn document_with_no_mutation_no_job_and_no_readable_content_is_stalled() {
        let service = IngestActivityService::default();
        let now = ironrag_contracts::Timestamp::now();

        assert_eq!(
            service.derive_document_activity(None, None, false, false, now),
            RuntimeDocumentActivityStatus::Stalled
        );
        assert_eq!(
            service.document_stalled_reason(None, None, false, false, now),
            Some("admitted without content; no ingest work exists".to_string())
        );
    }
}
