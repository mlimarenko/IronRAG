use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use crate::domains::{content::EnrichmentScope, ingest::INGEST_STAGE_EMBED_CHUNK};
use crate::infra::repositories::content_document_head_repository::{
    publication_item_is_visible, selected_document_revision_join,
};
use crate::shared::provider_http::DispatchCaller;

use super::super::jobs::lock_job_parent_library;
use super::super::publication::prepared_revision_problem;
use super::rows::{IngestAttemptRow, NewIngestAttempt, insert_ingest_attempt_in_transaction};

/// What happened when a claimed queue job tried to open its attempt.
#[derive(Debug)]
pub enum QueueLeaseOutcome {
    /// The attempt owns the work. Published text keeps its `ready` receipt.
    Leased(Box<IngestAttemptRow>),
    /// The lease changed or another attempt already owns it.
    LeaseMoved,
    /// The linked operation cannot authorize another attempt.
    Retired,
}

/// Whether the operation linked to a job can still accept a new attempt.
enum LinkedAsyncOperation {
    /// No linked operation, or one that is still `accepted` / `processing`.
    Open,
    /// The text was published by this job before enrichment was interrupted.
    Enrichment,
    Terminal,
}

#[derive(sqlx::FromRow)]
struct PublishedEnrichment {
    workspace_id: Uuid,
    library_id: Uuid,
    document_id: Uuid,
    revision_id: Uuid,
    item_id: Uuid,
    mutation_id: Uuid,
    requested_by_principal_id: Option<Uuid>,
    request_identity: serde_json::Value,
}

/// The head names the original publisher even after several interrupted attempts.
/// Only that publisher may still be working on an open aggregate.
async fn lock_published_enrichment(
    transaction: &mut Transaction<'_, Postgres>,
    job_id: Uuid,
    sending_attempt: Option<Uuid>,
) -> Result<Option<PublishedEnrichment>, sqlx::Error> {
    let target = sqlx::query_as::<_, PublishedEnrichment>(concat!(
        "select j.workspace_id, j.library_id, i.document_id, i.result_revision_id as revision_id,
                i.id as item_id, m.id as mutation_id, m.requested_by_principal_id, m.request_identity
         from ingest_job j
         join ops_async_operation o on o.id = j.async_operation_id
           and o.operation_kind = 'content_mutation' and o.subject_kind = 'content_mutation'
           and o.subject_id = j.mutation_id and o.workspace_id = j.workspace_id and o.library_id = j.library_id
         join content_mutation m on m.id = j.mutation_id
           and m.workspace_id = j.workspace_id and m.library_id = j.library_id
           and m.requested_by_principal_id is not distinct from o.requested_by_principal_id
         join content_mutation_item i on i.id = j.mutation_item_id and i.mutation_id = m.id
           and i.document_id = j.knowledge_document_id and i.result_revision_id = j.knowledge_revision_id
         join content_document d on d.id = i.document_id
         join content_document_head h on h.document_id = d.id
           and h.latest_mutation_id = m.id and h.active_revision_id = i.result_revision_id
         join ingest_attempt publisher on publisher.id = h.latest_successful_attempt_id
           and publisher.job_id = j.id and (publisher.id = $2 or publisher.retryable)
         ",
        selected_document_revision_join!("revision_id, vector_state, vector_ready_at"),
        " where j.id = $1 and j.job_kind = 'content_mutation'
           and d.library_id = j.library_id and d.workspace_id = j.workspace_id
           and current_revision.revision_id = i.result_revision_id
           and current_revision.vector_state in ('accepted', 'processing', 'failed')
           and current_revision.vector_ready_at is null
           and ((o.status = 'ready' and o.completed_at is not null
                 and m.mutation_state = 'applied' and m.completed_at is not null)
             or (publisher.id = $2 and o.status = 'processing' and o.completed_at is null
                 and m.mutation_state in ('accepted', 'running') and m.completed_at is null))
         for share of d, h, m, i, o"
    ))
    .bind(job_id)
    .bind(sending_attempt)
    .fetch_optional(&mut **transaction)
    .await?;
    let Some(target) = target else { return Ok(None) };
    let visible = publication_item_is_visible(
        transaction,
        target.document_id,
        target.revision_id,
        target.item_id,
    )
    .await?;
    Ok(visible.then_some(target))
}

async fn can_resume_enrichment(
    transaction: &mut Transaction<'_, Postgres>,
    job_id: Uuid,
) -> Result<bool, sqlx::Error> {
    let retryable = sqlx::query_scalar::<_, bool>(
        "select retryable and finished_at is not null and attempt_state in ('failed','abandoned')
         from ingest_attempt where job_id = $1 order by attempt_number desc limit 1",
    )
    .bind(job_id)
    .fetch_optional(&mut **transaction)
    .await?;
    if retryable != Some(true) {
        return Ok(false);
    }
    let Some(PublishedEnrichment { workspace_id, library_id, document_id, revision_id, .. }) =
        lock_published_enrichment(transaction, job_id, None).await?
    else {
        return Ok(false);
    };
    if let Some(problem) =
        prepared_revision_problem(transaction, workspace_id, library_id, document_id, revision_id)
            .await?
    {
        tracing::warn!(%job_id, %revision_id, problem, "cannot resume enrichment");
        return Ok(false);
    }
    Ok(true)
}

/// Reads the linked async operation under a row lock so the decision below
/// cannot race a concurrent reconcile.
async fn classify_linked_async_operation(
    transaction: &mut Transaction<'_, Postgres>,
    job_id: Uuid,
) -> Result<LinkedAsyncOperation, sqlx::Error> {
    let status = sqlx::query_scalar::<_, String>(
        // `status` is the `ops_async_operation_status` enum; it has to be cast
        // or the row fails to decode and the lease reports a database error
        // instead of retiring the job.
        "select operation.status::text
         from ingest_job as job
         join ops_async_operation as operation
           on operation.id = job.async_operation_id
          and operation.workspace_id = job.workspace_id
          and operation.library_id = job.library_id
         where job.id = $1
         for update of operation",
    )
    .bind(job_id)
    .fetch_optional(&mut **transaction)
    .await?;
    Ok(match status.as_deref() {
        Some("accepted" | "processing") => LinkedAsyncOperation::Open,
        Some("ready") if can_resume_enrichment(transaction, job_id).await? => {
            LinkedAsyncOperation::Enrichment
        }
        _ => LinkedAsyncOperation::Terminal,
    })
}

/// Otherwise the reaper keeps returning the same job to the front of the
/// library queue, occupying a worker slot on every pass.
async fn retire_job_behind_terminal_operation(
    transaction: &mut Transaction<'_, Postgres>,
    job_id: Uuid,
) -> Result<(), sqlx::Error> {
    let revision_id = sqlx::query_scalar::<_, Option<Uuid>>(
        "update ingest_job
         set queue_state = 'failed',
             completed_at = now(),
             queue_leased_at = null,
             queue_lease_token = null,
             queue_lease_owner = null
          where id = $1
          returning knowledge_revision_id",
    )
    .bind(job_id)
    .fetch_one(&mut **transaction)
    .await?;
    if let Some(revision_id) = revision_id {
        super::super::jobs::reconcile_terminal_failed_preparations_in_transaction(
            transaction,
            Some(revision_id),
            None,
        )
        .await?;
    }
    Ok(())
}

/// Moves the async operation owned by `job_id` into processing inside the
/// same transaction that creates the leased attempt.  Keeping these writes in
/// one commit prevents a durable attempt from being exposed while its
/// operator-facing lifecycle still says `accepted` (or while an operation
/// update failed after the attempt commit).
async fn mark_linked_async_operation_processing(
    transaction: &mut Transaction<'_, Postgres>,
    job_id: Uuid,
) -> Result<(), sqlx::Error> {
    let linked_operation_id = sqlx::query_scalar::<_, Option<Uuid>>(
        "select async_operation_id
         from ingest_job
         where id = $1",
    )
    .bind(job_id)
    .fetch_one(&mut **transaction)
    .await?;
    let Some(operation_id) = linked_operation_id else {
        return Ok(());
    };

    let updated = sqlx::query(
        "update ops_async_operation as operation
         set status = 'processing',
             completed_at = null,
             failure_code = null
         from ingest_job as job
         where operation.id = $1
           and job.id = $2
           and job.async_operation_id = operation.id
           and job.workspace_id = operation.workspace_id
           and job.library_id = operation.library_id
           and operation.status in ('accepted', 'processing')",
    )
    .bind(operation_id)
    .bind(job_id)
    .execute(&mut **transaction)
    .await?;
    if updated.rows_affected() != 1 {
        return Err(sqlx::Error::Protocol(
            "linked ingest async-operation identity changed before attempt lease".to_string(),
        ));
    }
    Ok(())
}

pub async fn create_ingest_attempt_for_queue_lease(
    postgres: &PgPool,
    input: &NewIngestAttempt,
    expected_queue_lease_token: &str,
) -> Result<QueueLeaseOutcome, sqlx::Error> {
    let mut tx = postgres.begin().await?;
    let Some(library_id) = lock_job_parent_library(&mut tx, input.job_id).await? else {
        tx.commit().await?;
        return Ok(QueueLeaseOutcome::LeaseMoved);
    };
    let target_job = sqlx::query_scalar::<_, Option<Uuid>>(
        "select async_operation_id
         from ingest_job
         where id = $1
           and library_id = $3
           and queue_state = 'leased'
           and completed_at is null
           and queue_lease_token = $2
           and not exists (
               select 1 from ingest_attempt a
               where a.job_id = ingest_job.id and a.attempt_state in ('leased', 'running')
           )
         for update",
    )
    .bind(input.job_id)
    .bind(expected_queue_lease_token)
    .bind(library_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(operation_id) = target_job else {
        tx.commit().await?;
        return Ok(QueueLeaseOutcome::LeaseMoved);
    };

    let operation = if operation_id.is_some() {
        classify_linked_async_operation(&mut tx, input.job_id).await?
    } else {
        LinkedAsyncOperation::Open
    };
    if matches!(operation, LinkedAsyncOperation::Terminal) {
        retire_job_behind_terminal_operation(&mut tx, input.job_id).await?;
        tx.commit().await?;
        return Ok(QueueLeaseOutcome::Retired);
    }

    let next_attempt_number = sqlx::query_scalar::<_, i32>(
        "select coalesce(max(attempt_number), 0) + 1
         from ingest_attempt
         where job_id = $1",
    )
    .bind(input.job_id)
    .fetch_one(&mut *tx)
    .await?;

    let resumed;
    let input = if matches!(operation, LinkedAsyncOperation::Enrichment) {
        resumed = NewIngestAttempt {
            current_stage: Some(INGEST_STAGE_EMBED_CHUNK.to_owned()),
            ..input.clone()
        };
        &resumed
    } else {
        mark_linked_async_operation_processing(&mut tx, input.job_id).await?;
        input
    };
    let attempt = insert_ingest_attempt_in_transaction(&mut tx, input, next_attempt_number).await?;

    tx.commit().await?;
    Ok(QueueLeaseOutcome::Leased(Box::new(attempt)))
}

/// Atomically claim a freshly admitted inline job and create its corresponding
/// leased attempt. The library -> job -> attempt lock order matches vector
/// write/cleanup fencing, so a retry cannot appear between authority
/// validation and a short vector transaction.
pub async fn create_ingest_attempt_for_inline_lease(
    postgres: &PgPool,
    input: &NewIngestAttempt,
    queue_lease_token: &str,
    queue_lease_owner: &str,
) -> Result<Option<IngestAttemptRow>, sqlx::Error> {
    let mut transaction = postgres.begin().await?;
    let Some(library_id) = lock_job_parent_library(&mut transaction, input.job_id).await? else {
        transaction.commit().await?;
        return Ok(None);
    };
    let target_job = sqlx::query_scalar::<_, Uuid>(
        "select job.id
         from ingest_job job
         where job.id = $1
           and job.library_id = $2
           and job.queue_state = 'queued'
           and not exists (
               select 1
               from ingest_attempt attempt
               where attempt.job_id = job.id
                 and attempt.attempt_state = 'leased'
           )
         for update",
    )
    .bind(input.job_id)
    .bind(library_id)
    .fetch_optional(&mut *transaction)
    .await?;
    if target_job.is_none() {
        transaction.commit().await?;
        return Ok(None);
    }

    sqlx::query(
        "update ingest_job
         set queue_state = 'leased',
             queue_leased_at = now(),
             queue_lease_token = $2,
             queue_lease_owner = $3
         where id = $1",
    )
    .bind(input.job_id)
    .bind(queue_lease_token)
    .bind(queue_lease_owner)
    .execute(&mut *transaction)
    .await?;
    let next_attempt_number = sqlx::query_scalar::<_, i32>(
        "select coalesce(max(attempt_number), 0) + 1
         from ingest_attempt
         where job_id = $1",
    )
    .bind(input.job_id)
    .fetch_one(&mut *transaction)
    .await?;
    let attempt =
        insert_ingest_attempt_in_transaction(&mut transaction, input, next_attempt_number).await?;
    mark_linked_async_operation_processing(&mut transaction, input.job_id).await?;
    transaction.commit().await?;
    Ok(Some(attempt))
}

/// Lock and validate the current authority for an ingest-owned revision
/// mutation. Callers must lock the parent library first; this helper then
/// follows the shared library -> job -> attempt order used by vector writes,
/// readiness, cleanup, and head publication.
pub async fn lock_latest_leased_revision_attempt(
    transaction: &mut Transaction<'_, Postgres>,
    library_id: Uuid,
    attempt_id: Uuid,
    revision_id: Uuid,
) -> Result<bool, sqlx::Error> {
    Ok(lock_latest_lease(transaction, library_id, attempt_id)
        .await?
        .is_some_and(|job| job.knowledge_revision_id == revision_id))
}

#[derive(sqlx::FromRow)]
struct LeasedRevision {
    id: Uuid,
    workspace_id: Uuid,
    knowledge_revision_id: Uuid,
    job_kind: String,
}

async fn lock_latest_lease(
    transaction: &mut Transaction<'_, Postgres>,
    library_id: Uuid,
    attempt_id: Uuid,
) -> Result<Option<LeasedRevision>, sqlx::Error> {
    let job = sqlx::query_as::<_, LeasedRevision>(
        "select job.id, job.workspace_id, job.knowledge_revision_id, job.job_kind::text as job_kind
         from ingest_job job
         where job.library_id = $1
           and job.queue_state = 'leased' and job.completed_at is null
           and job.knowledge_revision_id is not null
           and job.id = (
               select attempt.job_id
               from ingest_attempt attempt
               where attempt.id = $2
           )
         for share",
    )
    .bind(library_id)
    .bind(attempt_id)
    .fetch_optional(&mut **transaction)
    .await?;
    let Some(job) = job else { return Ok(None) };
    let latest_attempt = sqlx::query_scalar::<_, i32>(
        "select attempt.attempt_number
         from ingest_attempt attempt
         where attempt.id = $1
           and attempt.job_id = $2
           and attempt.attempt_state = 'leased' and attempt.finished_at is null
           and not exists (
               select 1
               from ingest_attempt newer
               where newer.job_id = attempt.job_id
                 and newer.attempt_number > attempt.attempt_number
           )
         for share",
    )
    .bind(attempt_id)
    .bind(job.id)
    .fetch_optional(&mut **transaction)
    .await?;
    Ok(latest_attempt.map(|_| job))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EnrichmentSend {
    Embedding,
    Graph,
    /// The classifier bills its extraction record under this runtime execution.
    Extraction(Uuid),
}

/// A visibility intent can hide the text without canceling its job. Serialize
/// each paid send with that decision, not just with heartbeat or lease recovery.
pub(crate) async fn lock_enrichment_send(
    transaction: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    library_id: Uuid,
    owner_id: Uuid,
    caller: DispatchCaller,
    send: EnrichmentSend,
) -> Result<bool, sqlx::Error> {
    let active = sqlx::query_scalar::<_, Uuid>(
        "select id from catalog_library
         where id = $1 and workspace_id = $2 and lifecycle_state = 'active' for share",
    )
    .bind(library_id)
    .bind(workspace_id)
    .fetch_optional(&mut **transaction)
    .await?;
    if active.is_none() {
        return Ok(false);
    }
    let requires_graph = !matches!(send, EnrichmentSend::Embedding);
    let attempt_id = if let EnrichmentSend::Extraction(runtime_id) = send {
        let attempt = sqlx::query_scalar(
            "select a.id from runtime_graph_extraction e
             join ingest_attempt a on a.id = (e.raw_output_json #>> '{lifecycle,activated_by_attempt_id}')::uuid
             join ingest_job j on j.id = a.job_id and j.library_id = e.library_id
               and j.knowledge_document_id = e.document_id
               and j.knowledge_revision_id = (e.raw_output_json #>> '{lifecycle,revision_id}')::uuid
             where e.id = $1 and e.library_id = $2 and e.runtime_execution_id = $3
               and e.status = 'processing' for share of e",
        )
        .bind(owner_id)
        .bind(library_id)
        .bind(runtime_id)
        .fetch_optional(&mut **transaction)
        .await?;
        let Some(id) = attempt else { return Ok(false) };
        id
    } else {
        owner_id
    };
    let Some(job) = lock_latest_lease(transaction, library_id, attempt_id).await? else {
        return Ok(false);
    };
    if job.workspace_id != workspace_id {
        return Ok(false);
    }
    if job.job_kind == "graph_refresh" {
        if !requires_graph || caller != DispatchCaller::Unattributed {
            return Ok(false);
        }
        return sqlx::query_scalar(concat!(
            "select exists (
               select 1 from ingest_job j
               join content_document d on d.id = j.knowledge_document_id
               join content_document_head h on h.document_id = d.id
                 and h.active_revision_id = j.knowledge_revision_id
                 and h.readable_revision_id = j.knowledge_revision_id
               ",
            selected_document_revision_join!("revision_id"),
            " where j.id = $1 and j.mutation_id is null and j.mutation_item_id is null
                 and d.library_id = j.library_id and d.workspace_id = j.workspace_id
                 and current_revision.revision_id = j.knowledge_revision_id
                 and j.async_operation_id is null for share of d, h
             )"
        ))
        .bind(job.id)
        .fetch_one(&mut **transaction)
        .await;
    }
    let Some(target) = lock_published_enrichment(transaction, job.id, Some(attempt_id)).await?
    else {
        return Ok(false);
    };
    if caller
        != DispatchCaller::mutation_origin(target.mutation_id, target.requested_by_principal_id)
    {
        return Ok(false);
    }
    Ok(match EnrichmentScope::from_identity(Some(&target.request_identity)) {
        Ok(EnrichmentScope::Full) => true,
        Ok(EnrichmentScope::TextAndEmbedding) => !requires_graph,
        Err(_) => false,
    })
}
