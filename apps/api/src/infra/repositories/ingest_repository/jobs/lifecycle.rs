use super::*;
use crate::domains::{ingest::IngestJob, ops::OpsAsyncOperationStatus};

fn job_operation_status(job_kind: &str, queue_state: &str) -> Option<OpsAsyncOperationStatus> {
    // The run, not the discovery job, owns the web import's outcome.
    if job_kind == "web_discovery" {
        return None;
    }
    Some(match queue_state {
        "completed" => OpsAsyncOperationStatus::Ready,
        "failed" => OpsAsyncOperationStatus::Failed,
        "queued" | "paused" => OpsAsyncOperationStatus::Accepted,
        _ => OpsAsyncOperationStatus::Processing,
    })
}

pub(in super::super) async fn sync_job_operation(
    tx: &mut sqlx::Transaction<'_, Postgres>,
    job: &IngestJobRow,
    failure_code: Option<&str>,
) -> Result<(), sqlx::Error> {
    let (Some(id), Some(status)) =
        (job.async_operation_id, job_operation_status(&job.job_kind, &job.queue_state))
    else {
        return Ok(());
    };
    let updated = sqlx::query(
        "update ops_async_operation
         set status = $4::ops_async_operation_status,
             completed_at = $5,
             failure_code = $6,
             failure_disposition = case when $4 = 'failed' then failure_disposition end
         where id = $1 and workspace_id = $2 and library_id = $3
           and subject_kind <> 'content_web_ingest_run'
           and status in ('accepted', 'processing')",
    )
    .bind(id)
    .bind(job.workspace_id)
    .bind(job.library_id)
    .bind(status.as_str())
    .bind(job.completed_at)
    .bind(failure_code.filter(|_| status == OpsAsyncOperationStatus::Failed))
    .execute(&mut **tx)
    .await?;
    if updated.rows_affected() == 0 {
        // A reconciler can finish the operation before the queue retires its job.
        let terminal = sqlx::query_scalar::<_, bool>(
            "select exists(select 1 from ops_async_operation
             where id = $1 and workspace_id = $2 and library_id = $3
               and status not in ('accepted', 'processing'))",
        )
        .bind(id)
        .bind(job.workspace_id)
        .bind(job.library_id)
        .fetch_one(&mut **tx)
        .await?;
        if !terminal {
            return Err(sqlx::Error::Protocol("job operation identity changed".into()));
        }
    }
    Ok(())
}

pub async fn pause_ingest_job(postgres: &PgPool, job_id: Uuid) -> Result<Option<()>, sqlx::Error> {
    let Some(mut tx) = begin_job_control(postgres, job_id).await? else {
        return Ok(None);
    };
    let job = sqlx::query_as::<_, IngestJobRow>(sqlx::AssertSqlSafe(format!(
        "update ingest_job
         set queue_state = 'paused'::ingest_queue_state,
             available_at = now(),
             queue_leased_at = null,
             queue_lease_token = null,
             queue_lease_owner = null
         where id = $1
           and queue_state in ('queued', 'leased')
           and completed_at is null
         returning {INGEST_JOB_COLUMNS}",
    )))
    .bind(job_id)
    .fetch_optional(&mut *tx)
    .await?;
    finish_queue_change(tx, job).await.map(|row| row.map(drop))
}

pub async fn resume_ingest_job(postgres: &PgPool, job_id: Uuid) -> Result<Option<()>, sqlx::Error> {
    let Some(mut tx) = begin_job_control(postgres, job_id).await? else {
        return Ok(None);
    };
    let job = sqlx::query_as::<_, IngestJobRow>(sqlx::AssertSqlSafe(format!(
        "update ingest_job
         set queue_state = 'queued'::ingest_queue_state,
             available_at = now(),
             completed_at = null,
             queue_leased_at = null,
             queue_lease_token = null,
             queue_lease_owner = null
         where id = $1
           and queue_state = 'paused'
           and completed_at is null
           and not exists (
               select 1
               from ingest_attempt a
               where a.job_id = ingest_job.id
                 and a.attempt_state in ('leased', 'running')
            )
         returning {INGEST_JOB_COLUMNS}",
    )))
    .bind(job_id)
    .fetch_optional(&mut *tx)
    .await?;
    finish_queue_change(tx, job).await.map(|row| row.map(drop))
}

pub async fn retry_or_requeue_ingest_job(
    postgres: &PgPool,
    job_id: Uuid,
    stale_threshold: time::SignedDuration,
    available_at: Timestamp,
) -> Result<Option<IngestJobRow>, sqlx::Error> {
    let stale_seconds = stale_threshold.whole_seconds().max(1);
    let Some(mut tx) = begin_job_control(postgres, job_id).await? else {
        return Ok(None);
    };

    let row = sqlx::query_as::<_, IngestJobRow>(sqlx::AssertSqlSafe(format!(
        "update ingest_job j
         set queue_state = 'queued'::ingest_queue_state,
             available_at = $3,
             completed_at = null,
             queue_leased_at = null,
             queue_lease_token = null,
             queue_lease_owner = null
         where j.id = $1
           and j.completed_at is null
           and (j.queue_state in ('queued', 'paused') or
                (j.queue_state = 'leased' and coalesce(j.queue_leased_at, j.queued_at)
                    < now() - make_interval(secs => $2::double precision)))
           and not exists (
               select 1 from ingest_attempt a
               where a.job_id = j.id and a.attempt_state in ('leased', 'running')
           )
         returning
            {INGEST_JOB_COLUMNS}",
    )))
    .bind(job_id)
    .bind(stale_seconds as f64)
    .bind(available_at)
    .fetch_optional(&mut *tx)
    .await?;
    finish_queue_change(tx, row).await
}

async fn finish_queue_change(
    mut tx: sqlx::Transaction<'_, Postgres>,
    job: Option<IngestJobRow>,
) -> Result<Option<IngestJobRow>, sqlx::Error> {
    if let Some(row) = &job {
        sync_job_operation(&mut tx, row, None).await?;
    }
    tx.commit().await?;
    Ok(job)
}

/// An error can reach the dispatcher after an operator or a different lease took over.
pub async fn fail_claimed_ingest_job(
    postgres: &PgPool,
    job_id: Uuid,
    worker_id: &str,
    lease_token: &str,
    failure_code: &str,
) -> Result<bool, sqlx::Error> {
    let Some(mut tx) = begin_job_control(postgres, job_id).await? else {
        return Ok(false);
    };
    let job = sqlx::query_as::<_, IngestJobRow>(sqlx::AssertSqlSafe(format!(
        "update ingest_job
         set queue_state = 'failed', completed_at = now(),
             queue_leased_at = null, queue_lease_owner = null, queue_lease_token = null
         where id = $1 and queue_state = 'leased' and completed_at is null
           and queue_lease_owner = $2 and queue_lease_token = $3
           and not (job_kind = 'content_mutation' and mutation_item_id is not null)
           and not exists (
               select 1 from ingest_attempt a where a.job_id = ingest_job.id
                 and a.attempt_state in ('leased', 'running')
           )
         returning {INGEST_JOB_COLUMNS}",
    )))
    .bind(job_id)
    .bind(worker_id)
    .bind(lease_token)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(job) = job else {
        return Ok(false);
    };
    sync_job_operation(&mut tx, &job, Some(failure_code)).await?;
    tx.commit().await?;
    Ok(true)
}

pub async fn cancel_ingest_job(postgres: &PgPool, job: &IngestJob) -> anyhow::Result<u64> {
    let Some(mut tx) = begin_job_control(postgres, job.id).await? else {
        return Ok(0);
    };
    let authorized = sqlx::query_scalar::<_, bool>(
        "select workspace_id = $2 and library_id = $3 and job_kind = $4::ingest_job_kind
             and async_operation_id is not distinct from $5 and mutation_id is not distinct from $6
         from ingest_job where id = $1",
    )
    .bind(job.id)
    .bind(job.workspace_id)
    .bind(job.library_id)
    .bind(&job.job_kind)
    .bind(job.async_operation_id)
    .bind(job.mutation_id)
    .fetch_one(&mut *tx)
    .await?;
    if !authorized {
        return Ok(0);
    }
    let affected = cancel_queue_jobs(&mut tx, &[job.id]).await?;
    if affected > 0
        && matches!(job.job_kind.as_str(), "web_discovery" | "web_materialize_page")
        && !super::super::web_runs::cancel_web_job(&mut tx, job).await?
    {
        tx.rollback().await?;
        return Ok(0);
    }
    tx.commit().await?;
    Ok(affected)
}

pub(in super::super) async fn cancel_queue_jobs(
    tx: &mut sqlx::Transaction<'_, Postgres>,
    job_ids: &[Uuid],
) -> Result<u64, sqlx::Error> {
    let (affected, canceled_attempt_ids) = sqlx::query_as::<_, (i64, Vec<Uuid>)>(
        "with job_canceled as (
             update ingest_job
             set queue_state = 'canceled',
                 completed_at = now(),
                 queue_leased_at = null,
                 queue_lease_token = null,
                 queue_lease_owner = null
             where id = any($1) and queue_state in ('queued', 'leased', 'paused')
               and completed_at is null
             returning id
         ),
         attempts_canceled AS (
             UPDATE ingest_attempt
             SET attempt_state = 'canceled',
                 failure_class = 'ingest_queue',
                 failure_code = 'canceled_by_operator',
                 failure_message = 'Processing was canceled from the administration queue',
                 finished_at = now()
             WHERE job_id IN (SELECT id FROM job_canceled)
               AND attempt_state IN ('leased', 'running')
             returning id
         )
         select
             (select count(*)::bigint from job_canceled),
             coalesce((select array_agg(id) from attempts_canceled), '{}'::uuid[])",
    )
    .bind(job_ids)
    .fetch_one(&mut **tx)
    .await?;

    // The attempt rows are already canceled; close the graph-extraction runtime
    // rows they activated in the same transaction.
    for attempt_id in canceled_attempt_ids {
        crate::infra::repositories::runtime_graph_repository::terminalize_runtime_rows_for_attempt(
            tx,
            attempt_id,
            "canceled",
            "canceled",
            "canceled_by_operator",
        )
        .await?;
    }

    u64::try_from(affected)
        .map_err(|_| sqlx::Error::Protocol("negative canceled ingest job count".to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovery_leaves_the_operation_to_the_run_on_every_queue_transition() {
        for (queue, status) in [
            ("queued", OpsAsyncOperationStatus::Accepted),
            ("paused", OpsAsyncOperationStatus::Accepted),
            ("completed", OpsAsyncOperationStatus::Ready),
            ("failed", OpsAsyncOperationStatus::Failed),
        ] {
            assert_eq!(job_operation_status("web_discovery", queue), None);
            for kind in ["content_mutation", "graph_refresh", "web_materialize_page"] {
                assert_eq!(job_operation_status(kind, queue), Some(status), "{kind}: {queue}");
            }
        }
    }
}

/// Outcome of one stale-lease recovery sweep, split by what it did to each row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StaleIngestLeaseRecovery {
    /// Jobs pushed back to `queued` for another worker.
    pub requeued: u64,
    /// Orphaned leased attempts failed without requeuing their non-leased jobs.
    pub orphaned: u64,
}

pub async fn recover_stale_ingest_leases(
    postgres: &PgPool,
    stale_threshold: time::SignedDuration,
) -> Result<StaleIngestLeaseRecovery, sqlx::Error> {
    let stale_seconds = stale_threshold.whole_seconds().max(1);

    // Two classes of stale-lease recovery in one statement:
    //
    //   1. Job and attempt both `leased`: a worker held the lease and
    //      stopped heartbeating (crash mid-stage, runtime starvation,
    //      network partition to Postgres). We mark the attempt
    //      `failed` with `lease_expired`/`stale_heartbeat` AND push
    //      the job back to `queued` so another worker picks it up.
    //
    //   2. Attempt `leased`, but job is queued, paused or terminal: fail
    //      only the stale orphaned attempt, preserving the job and its schedule.
    //      In particular, paused jobs remain paused until explicitly resumed.
    //
    // Recovery marks stale leased attempts with the standard stale-heartbeat
    // failure metadata. Leased jobs are requeued only after the active-attempt
    // guard is rechecked in the same transaction.
    let mut tx = postgres.begin().await?;
    let locked_job_ids = sqlx::query_scalar::<_, Uuid>(
        "with candidate_jobs as (
             select a.job_id
             from ingest_attempt a
             where a.attempt_state = 'leased'
               and a.finished_at is null
               and a.heartbeat_at < now() - make_interval(secs => $1::double precision)
             union
             select j_stale.id
             from ingest_job j_stale
             where j_stale.queue_state = 'leased'
               and coalesce(j_stale.queue_leased_at, j_stale.queued_at)
                   < now() - make_interval(secs => $1::double precision)
         )
         select j.id
         from candidate_jobs c
         join ingest_job j on j.id = c.job_id
         join catalog_library library
           on library.id = j.library_id and library.workspace_id = j.workspace_id
         where j.queue_state in ('leased', 'queued', 'paused', 'completed', 'failed', 'canceled')
         order by library.id, j.id
         for no key update of library
         for update of j",
    )
    .bind(stale_seconds as f64)
    .fetch_all(&mut *tx)
    .await?;

    if locked_job_ids.is_empty() {
        tx.commit().await?;
        return Ok(StaleIngestLeaseRecovery { requeued: 0, orphaned: 0 });
    }

    // Count actual updated rows, not candidates whose heartbeat may have changed.
    let reaped_attempts = sqlx::query_as::<_, (Uuid, bool)>(
        "update ingest_attempt a
         set attempt_state = 'failed',
             failure_class = 'lease_expired',
             failure_code = 'stale_heartbeat',
             failure_message = 'Attempt heartbeat expired before processing finished',
             finished_at = now(),
             retryable = true
         where a.job_id = any($2)
            and a.attempt_state = 'leased'
            and a.finished_at is null
            and a.heartbeat_at < now() - make_interval(secs => $1::double precision)
           and exists (
               select 1
               from ingest_job j
               where j.id = a.job_id
                  and j.queue_state in ('leased', 'queued', 'paused', 'completed', 'failed', 'canceled')
            )
         returning a.id, (select j.queue_state <> 'leased' from ingest_job j where j.id = a.job_id)",
    )
    .bind(stale_seconds as f64)
    .bind(&locked_job_ids)
    .fetch_all(&mut *tx)
    .await?;
    let orphaned = reaped_attempts.iter().filter(|(_, orphan)| *orphan).count() as u64;

    // The reaped attempts are now failed; close the graph-extraction runtime
    // rows they activated in the same transaction.
    for (attempt_id, _) in reaped_attempts {
        crate::infra::repositories::runtime_graph_repository::terminalize_runtime_rows_for_attempt(
            &mut tx,
            attempt_id,
            "failed",
            "failed",
            "stale_heartbeat",
        )
        .await?;
    }

    let result = sqlx::query(
        "update ingest_job j
         set queue_state = 'queued',
             available_at = now(),
             queue_leased_at = null,
             queue_lease_token = null,
             queue_lease_owner = null
         where j.id = any($2)
           and j.queue_state = 'leased'
           and (
               coalesce(j.queue_leased_at, j.queued_at)
                   < now() - make_interval(secs => $1::double precision)
               or exists (
                   select 1
                   from ingest_attempt stale_attempt
                   where stale_attempt.job_id = j.id
                     and stale_attempt.attempt_state = 'failed'
                     and stale_attempt.heartbeat_at
                         < now() - make_interval(secs => $1::double precision)
               )
           )
           and not exists (
               select 1
               from ingest_attempt active_attempt
               where active_attempt.job_id = j.id
                 and active_attempt.attempt_state in ('leased', 'running')
           )",
    )
    .bind(stale_seconds as f64)
    .bind(&locked_job_ids)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(StaleIngestLeaseRecovery { requeued: result.rows_affected(), orphaned })
}

/// Marks every **non-terminal** ingest job tied to `mutation_id` as failed AND
/// finalizes any attached leased attempts, mirroring the cancel path above.
///
/// Called when a mutation is reconciled as terminally failed. Without it the
/// reconcile terminalized the async operation, the mutation, its items and the
/// revision readiness while leaving the job `queued` — a retryable attempt is
/// enough to produce that shape. The next worker to claim such a job cannot
/// lease an attempt (the lease refuses to drag a terminal operation back to
/// `processing`), the failure is deferred back to lifecycle recovery, and the
/// job returns to the queue at the head of its library. Two of those exhaust
/// `ingestion_max_parallel_jobs_per_library` and nothing else in the library is
/// ever claimed again.
///
/// `failed` rather than `canceled`: the pipeline rejected this work, the
/// operator did not withdraw it, and the dashboard's attention bucket should
/// say so.
pub async fn fail_jobs_for_mutation(
    postgres: &PgPool,
    mutation_id: Uuid,
    failure_code: &str,
    failure_message: &str,
) -> Result<u64, sqlx::Error> {
    let mut transaction = postgres.begin().await?;
    let (affected, revisions) = sqlx::query_as::<_, (i64, Option<Vec<Uuid>>)>(
        "with parent as materialized (
             select l.id from catalog_library l join content_mutation_reference m
               on m.library_id=l.id and m.workspace_id=l.workspace_id
             where m.id=$1 for no key update of l
         ), target_jobs as materialized (
             select j.id from ingest_job j join parent on parent.id=j.library_id
             where j.mutation_id = $1
               and j.queue_state in ('queued', 'leased', 'paused')
             order by j.id
             for update of j
         ),
         jobs_failed as (
             update ingest_job
             set queue_state = 'failed',
                 completed_at = now(),
                 queue_leased_at = null,
                 queue_lease_token = null,
                 queue_lease_owner = null
             where id in (select id from target_jobs)
              returning id, knowledge_revision_id
         ),
         attempts_failed as (
             update ingest_attempt
             set attempt_state = 'failed',
                 failure_class = 'content_mutation',
                 failure_code = $2,
                 failure_message = $3,
                 finished_at = now(),
                 retryable = false
             where job_id in (select id from jobs_failed)
               and attempt_state in ('leased', 'running')
             returning id
         )
          select count(*)::bigint
                 + (select count(*) * 0 from attempts_failed),
                 array_agg(distinct knowledge_revision_id) filter (where knowledge_revision_id is not null)
          from jobs_failed",
    )
    .bind(mutation_id)
    .bind(failure_code)
    .bind(failure_message)
    .fetch_one(&mut *transaction)
    .await?;
    if let Some(revisions) = revisions {
        for revision_id in revisions {
            super::reconcile_terminal_failed_preparations_in_transaction(
                &mut transaction,
                Some(revision_id),
                None,
            )
            .await?;
        }
    }
    transaction.commit().await?;
    u64::try_from(affected)
        .map_err(|_| sqlx::Error::Protocol("negative failed ingest job count".to_string()))
}

/// Terminal disposition applied to the mutations, items, async operations and
/// graph-extraction runtime rows attached to the jobs a document cancellation
/// retires.
///
/// The cancellation itself only knows *that* the document's work is being
/// stopped; the caller knows *why*, and the reason decides the terminal state
/// and failure code every owner row must carry. Without the disposition the
/// `content_mutation` / `content_mutation_item` / `ops_async_operation` rows
/// outlived their canceled jobs forever.
#[derive(Debug, Clone, Copy)]
pub struct CancelDisposition<'a> {
    /// Terminal `content_mutation.mutation_state` (`canceled` or `failed`).
    pub mutation_state: &'a str,
    /// Terminal `content_mutation_item.item_state` (`skipped` or `failed`).
    pub item_state: &'a str,
    /// Terminal `ops_async_operation.status` (`canceled` or `failed`).
    pub operation_status: &'a str,
    /// `failure_code` written to the mutation, its operation and its runtime rows.
    pub failure_code: &'a str,
    /// `failure_message` written to the canceled attempts and pending items.
    pub failure_message: &'a str,
    /// Whether this cancellation also owns the mutation's terminal state.
    /// Only orphan cleanup defers finalization to `reconcile_failed_ingest_mutation`.
    pub finalize_mutation: bool,
}

impl CancelDisposition<'static> {
    /// Operator requested cancellation over the batch-cancel surface.
    pub const CANCELED_BY_REQUEST: Self = Self {
        mutation_state: "canceled",
        item_state: "skipped",
        operation_status: "canceled",
        failure_code: "canceled_by_request",
        failure_message: "Processing was canceled by request",
        finalize_mutation: true,
    };

    /// The owning document is being deleted, so its work is retired permanently.
    pub const DOCUMENT_DELETED: Self = Self {
        mutation_state: "canceled",
        item_state: "skipped",
        operation_status: "failed",
        failure_code: "document_deleted",
        failure_message: "mutation skipped because document was deleted",
        finalize_mutation: true,
    };

    /// A user retry supersedes the inflight mutation.
    pub const SUPERSEDED_BY_RETRY: Self = Self {
        mutation_state: "failed",
        item_state: "failed",
        operation_status: "failed",
        failure_code: "superseded_by_retry",
        failure_message: "document retry requested by user while previous ingest was still inflight",
        finalize_mutation: true,
    };

    /// An orphan document with no recoverable source is retired.
    pub const UNRECOVERABLE_NO_SOURCE: Self = Self {
        mutation_state: "failed",
        item_state: "failed",
        operation_status: "failed",
        failure_code: "unrecoverable_no_source",
        failure_message: "document has no content_revision rows; nothing to ingest from",
        finalize_mutation: false,
    };
}

/// Marks every **non-terminal** ingest job tied to `document_id` as canceled
/// AND finalizes every owner row of those jobs in one SQL round trip: the
/// attached leased attempts, the `content_mutation` that owns each canceled
/// job (with its pending items and its async operation), and the
/// graph-extraction runtime rows those attempts activated.
///
/// Covers `queued` / `paused` (not currently claimed) and `leased` (a worker
/// currently holds it) jobs. For non-leased rows this is atomically terminal.
/// For leased rows, setting `queue_state='canceled'` is the signal the worker
/// observes on its next heartbeat tick so it can cooperatively drain the
/// current pipeline stage; the attempt-level UPDATE below immediately
/// bookkeeps the attempt as `canceled`, so the stale-lease reaper and the UI
/// activity deriver both see a consistent terminal attempt without waiting for
/// the worker to finish its in-flight LLM call. A subsequent worker-side
/// finalize call becomes a harmless no-op because its WHERE clause filters on
/// `attempt_state='leased'`.
///
/// Terminal states (`completed`, `failed`, already `canceled`) are left alone
/// because nothing useful can be canceled from them.
pub async fn cancel_jobs_for_document(
    postgres: &PgPool,
    document_id: Uuid,
    disposition: CancelDisposition<'_>,
) -> Result<u64, sqlx::Error> {
    cancel_jobs_for_document_with_executor(postgres, document_id, disposition).await
}

pub async fn cancel_jobs_for_document_with_executor<'e, E>(
    executor: E,
    document_id: Uuid,
    disposition: CancelDisposition<'_>,
) -> Result<u64, sqlx::Error>
where
    E: Executor<'e, Database = Postgres>,
{
    cancel_document_jobs(executor, document_id, None, disposition).await
}

#[derive(Clone, Copy)]
pub(in crate::infra::repositories) struct RetryMutationTarget {
    pub workspace_id: Uuid,
    pub library_id: Uuid,
    pub document_id: Uuid,
    pub base_revision_id: Uuid,
    pub mutation_id: Uuid,
}

/// Admission holds the library, document and head locks and has already
/// ruled out a replay. Retire only the job observed before source preparation.
pub(in crate::infra::repositories) async fn cancel_jobs_for_current_retry(
    transaction: &mut sqlx::Transaction<'_, Postgres>,
    target: RetryMutationTarget,
) -> Result<(), sqlx::Error> {
    let current = sqlx::query_as::<_, (Uuid, Uuid)>(
        "select j.id, j.knowledge_revision_id
           from content_document_head h
           join content_mutation m on m.id = h.latest_mutation_id
           join ingest_job j on j.mutation_id = m.id and j.knowledge_document_id = h.document_id
           join content_mutation_item i on i.id = j.mutation_item_id and i.mutation_id = m.id
                and i.document_id = h.document_id and i.result_revision_id = j.knowledge_revision_id
          where h.document_id = $1
            and h.visibility_intent_id is null
            and m.id = $2 and m.workspace_id = $3 and m.library_id = $4
            and h.readable_revision_id = $5
            and m.mutation_state in ('accepted', 'running')
            and j.job_kind = 'content_mutation' and j.workspace_id = m.workspace_id
            and j.library_id = m.library_id
            and j.queue_state in ('queued', 'leased', 'paused') and j.completed_at is null
            and i.item_state = 'pending'
          for update of j",
    )
    .bind(target.document_id)
    .bind(target.mutation_id)
    .bind(target.workspace_id)
    .bind(target.library_id)
    .bind(target.base_revision_id)
    .fetch_optional(&mut **transaction)
    .await?;
    let Some((job_id, revision_id)) = current else {
        return Ok(());
    };
    cancel_document_jobs(
        &mut **transaction,
        target.document_id,
        Some(job_id),
        CancelDisposition::SUPERSEDED_BY_RETRY,
    )
    .await?;
    #[cfg(feature = "test-support")]
    crate::shared::cancellation::one_shot_pause_probe::pause().await;
    // The background reconciliation skips locked preparations. A retry must
    // either own this row or roll back the cancellation on lock timeout.
    let (extracted, preparing) = sqlx::query_as::<_, (bool, bool)>(
        "select exists (
             select 1 from ingest_stage_event
              where attempt_id = (select id from ingest_attempt where job_id = $1
                                  order by attempt_number desc limit 1)
                and stage_name = 'extract_content' and stage_state = 'completed'
         ), exists (
             select 1 from knowledge_structured_revision
              where revision_id = $2 and preparation_state = 'preparing' for update
         )",
    )
    .bind(job_id)
    .bind(revision_id)
    .fetch_one(&mut **transaction)
    .await?;
    if preparing {
        super::reconcile_terminal_failed_preparations_in_transaction(
            transaction,
            Some(revision_id),
            Some(target.library_id),
        )
        .await?;
    }
    crate::infra::postgres::pg_document_store::PgDocumentStore::fail_superseded_revision(
        transaction,
        target.document_id,
        revision_id,
        extracted,
    )
    .await
}

async fn cancel_document_jobs<'e, E>(
    executor: E,
    document_id: Uuid,
    job_id: Option<Uuid>,
    disposition: CancelDisposition<'_>,
) -> Result<u64, sqlx::Error>
where
    E: Executor<'e, Database = Postgres>,
{
    let affected = sqlx::query_scalar::<_, i64>(
        "with parent as materialized (
             select l.id from catalog_library l join content_document d
               on d.library_id=l.id and d.workspace_id=l.workspace_id
             where d.id=$1 for no key update of l
         ), target_jobs as materialized (
             SELECT j.id FROM ingest_job j join parent on parent.id=j.library_id
             WHERE j.mutation_id IN (
                 SELECT m.id FROM content_mutation m
                 JOIN content_mutation_item mi ON mi.mutation_id = m.id
                  WHERE mi.document_id = $1
              )
              AND ($8::uuid IS NULL OR j.id = $8)
             AND j.queue_state IN ('queued', 'leased', 'paused')
             AND j.completed_at IS NULL
             order by j.id
             for update of j
         ),
         jobs_canceled as (
             update ingest_job
             set queue_state = 'canceled',
                 completed_at = now(),
                 queue_leased_at = null,
                 queue_lease_token = null,
                 queue_lease_owner = null
             where id in (select id from target_jobs)
             returning id, mutation_id
         ),
         attempts_canceled AS (
             UPDATE ingest_attempt
             SET attempt_state = 'canceled',
                 failure_class = 'content_mutation',
                 failure_code = $2,
                 failure_message = $3,
                 finished_at = now()
             WHERE job_id IN (SELECT id FROM jobs_canceled)
               AND attempt_state IN ('leased', 'running')
             returning id
         ),
         runtime_extractions AS (
             UPDATE runtime_graph_extraction
             SET status = 'canceled',
                 error_message = coalesce(error_message, $2)
             WHERE status = 'processing'
               AND raw_output_json->'lifecycle'->>'activated_by_attempt_id'
                   IN (SELECT id::text FROM attempts_canceled)
             returning runtime_execution_id
         ),
         runtime_executions AS (
             UPDATE runtime_execution
             SET lifecycle_state = 'canceled',
                 active_stage = null,
                 failure_code = $2,
                 completed_at = now()
             WHERE id IN (SELECT runtime_execution_id FROM runtime_extractions)
               AND lifecycle_state IN ('accepted', 'running')
             returning id
         ),
         mutations_finalized AS (
             UPDATE content_mutation
             SET mutation_state = $4::content_mutation_state,
                 completed_at = now(),
                 failure_code = $2
             WHERE $7
               AND id IN (
                   SELECT DISTINCT mutation_id FROM jobs_canceled
                   WHERE mutation_id IS NOT NULL
               )
               AND mutation_state IN ('accepted', 'running')
               AND NOT EXISTS (
                   SELECT 1 FROM ingest_job remaining
                   WHERE remaining.mutation_id = content_mutation.id
                     AND remaining.queue_state IN ('queued', 'leased', 'paused')
                     AND remaining.completed_at IS NULL
                     AND remaining.id NOT IN (SELECT id FROM jobs_canceled)
               )
               AND NOT EXISTS (
                   SELECT 1 FROM content_mutation_item sibling
                   WHERE sibling.mutation_id = content_mutation.id
                     AND sibling.document_id <> $1
               )
             returning id
         ),
         items_finalized AS (
             UPDATE content_mutation_item
             SET item_state = $5::content_mutation_item_state,
                 message = $3
             WHERE mutation_id IN (SELECT id FROM mutations_finalized)
               AND item_state = 'pending'
             returning id
         ),
         document_items_skipped AS (
             UPDATE content_mutation_item
             SET item_state = 'skipped',
                 message = $3
             WHERE $7
               AND document_id = $1
               AND item_state = 'pending'
               AND mutation_id IN (
                   SELECT DISTINCT mutation_id FROM jobs_canceled
                   WHERE mutation_id IS NOT NULL
               )
               AND mutation_id NOT IN (SELECT id FROM mutations_finalized)
             returning id
         ),
         operations_finalized AS (
             UPDATE ops_async_operation
             SET status = $6::ops_async_operation_status,
                 completed_at = now(),
                 failure_code = $2
             WHERE subject_kind = 'content_mutation'
               AND subject_id IN (SELECT id FROM mutations_finalized)
               AND status IN ('accepted', 'processing')
             returning id
         )
         select count(*)::bigint
                + (select count(*) * 0 from attempts_canceled)
                + (select count(*) * 0 from runtime_executions)
                + (select count(*) * 0 from mutations_finalized)
                + (select count(*) * 0 from items_finalized)
                + (select count(*) * 0 from document_items_skipped)
                + (select count(*) * 0 from operations_finalized)
         from jobs_canceled",
    )
    .bind(document_id)
    .bind(disposition.failure_code)
    .bind(disposition.failure_message)
    .bind(disposition.mutation_state)
    .bind(disposition.item_state)
    .bind(disposition.operation_status)
    .bind(disposition.finalize_mutation)
    .bind(job_id)
    .fetch_one(executor)
    .await?;
    u64::try_from(affected)
        .map_err(|_| sqlx::Error::Protocol("negative canceled ingest job count".to_string()))
}
