use chrono::{DateTime, Utc};
use sqlx::{Executor, FromRow, PgConnection, PgPool, Postgres};
use uuid::Uuid;

use super::content_document_list_repository::{
    CURRENT_DOCUMENT_REVISION_JOIN_SQL, DERIVED_STATUS_CASE_SQL, LATEST_DOCUMENT_INGEST_JOB_SQL,
};
use crate::domains::ops::DocumentBatchKind;

#[derive(Debug, Clone, FromRow)]
pub struct OpsAsyncOperationRow {
    pub id: Uuid,
    pub workspace_id: Uuid,
    pub library_id: Option<Uuid>,
    pub operation_kind: String,
    pub surface_kind: String,
    pub status: String,
    pub subject_kind: String,
    pub subject_id: Option<Uuid>,
    pub parent_async_operation_id: Option<Uuid>,
    pub created_at: DateTime<Utc>,
    pub completed_at: Option<DateTime<Utc>>,
    pub failure_code: Option<String>,
    /// Server-authoritative terminal disposition, written only by the ingest
    /// failure finalisation. `None` for older rows, unsettled rows, and every
    /// operation kind whose failure path is out of scope.
    pub failure_disposition: Option<String>,
    /// Per-kind operation payload. Batch reprocess records the accepted
    /// selection here before the worker starts so recovery can verify it.
    pub result_json: Option<serde_json::Value>,
}

/// Aggregated child-operation progress for a parent `ops_async_operation`.
///
/// Populated via a single grouped count query over `parent_async_operation_id`
/// — the primary progress source for every batch-ops endpoint.
#[derive(Debug, Clone, FromRow)]
pub struct OpsAsyncOperationProgressRow {
    pub total: i64,
    pub completed: i64,
    pub failed: i64,
    pub in_flight: i64,
}

#[derive(Debug, Clone)]
pub struct NewOpsAsyncOperation<'a> {
    pub workspace_id: Uuid,
    pub library_id: Option<Uuid>,
    pub operation_kind: &'a str,
    pub surface_kind: &'a str,
    pub requested_by_principal_id: Option<Uuid>,
    pub status: &'a str,
    pub subject_kind: &'a str,
    pub subject_id: Option<Uuid>,
    pub parent_async_operation_id: Option<Uuid>,
    pub completed_at: Option<DateTime<Utc>>,
    pub failure_code: Option<&'a str>,
}

#[derive(Debug, Clone)]
pub struct UpdateOpsAsyncOperation<'a> {
    pub status: &'a str,
    pub completed_at: Option<DateTime<Utc>>,
    pub failure_code: Option<&'a str>,
}

#[derive(Debug, Clone, FromRow)]
pub struct OpsLibraryFactsRow {
    pub library_id: Uuid,
    pub queue_depth: i64,
    pub running_attempts: i64,
    pub degraded_state: String,
    pub last_recomputed_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct OpsLibraryWarningRow {
    pub id: Uuid,
    pub library_id: Uuid,
    pub warning_kind: String,
    pub severity: String,
    pub created_at: DateTime<Utc>,
    pub resolved_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, FromRow)]
pub struct OpsLibraryFailureRow {
    pub created_at: DateTime<Utc>,
    pub failure_code: Option<String>,
}

pub async fn get_async_operation_by_id(
    postgres: &PgPool,
    operation_id: Uuid,
) -> Result<Option<OpsAsyncOperationRow>, sqlx::Error> {
    sqlx::query_as::<_, OpsAsyncOperationRow>(
        "select
            id,
            workspace_id,
            library_id,
            operation_kind,
            surface_kind::text as surface_kind,
            status::text as status,
            subject_kind,
            subject_id,
            parent_async_operation_id,
            created_at,
            completed_at,
            failure_code,
            failure_disposition,
            result_json
         from ops_async_operation
         where id = $1",
    )
    .bind(operation_id)
    .fetch_optional(postgres)
    .await
}

pub async fn get_provisioning_deletion_operation(
    postgres: &PgPool,
    operation_id: Uuid,
    requested_by_principal_id: Uuid,
) -> Result<Option<OpsAsyncOperationRow>, sqlx::Error> {
    sqlx::query_as::<_, OpsAsyncOperationRow>(
        "select
            id, workspace_id, library_id, operation_kind, surface_kind::text as surface_kind,
            status::text as status, subject_kind, subject_id, parent_async_operation_id,
            created_at, completed_at, failure_code, failure_disposition, result_json
         from ops_async_operation
         where id = $1
           and requested_by_principal_id = $2
           and operation_kind in ('delete_workspace', 'delete_library')
           and surface_kind = 'rest'",
    )
    .bind(operation_id)
    .bind(requested_by_principal_id)
    .fetch_optional(postgres)
    .await
}

pub async fn list_async_operations_by_ids(
    postgres: &PgPool,
    operation_ids: &[Uuid],
) -> Result<Vec<OpsAsyncOperationRow>, sqlx::Error> {
    if operation_ids.is_empty() {
        return Ok(Vec::new());
    }

    sqlx::query_as::<_, OpsAsyncOperationRow>(
        "select
            id,
            workspace_id,
            library_id,
            operation_kind,
            surface_kind::text as surface_kind,
            status::text as status,
            subject_kind,
            subject_id,
            parent_async_operation_id,
            created_at,
            completed_at,
            failure_code,
            failure_disposition,
            result_json
         from ops_async_operation
         where id = any($1)",
    )
    .bind(operation_ids)
    .fetch_all(postgres)
    .await
}

pub async fn get_latest_async_operation_by_subject(
    postgres: &PgPool,
    subject_kind: &str,
    subject_id: Uuid,
) -> Result<Option<OpsAsyncOperationRow>, sqlx::Error> {
    get_latest_async_operation_by_subject_on(postgres, subject_kind, subject_id).await
}

pub async fn get_latest_async_operation_by_subject_with_transaction(
    transaction: &mut PgConnection,
    subject_kind: &str,
    subject_id: Uuid,
) -> Result<Option<OpsAsyncOperationRow>, sqlx::Error> {
    get_latest_async_operation_by_subject_on(&mut *transaction, subject_kind, subject_id).await
}

/// Actor, subject and resource scope of an existing provisioning deletion.
pub struct ProvisioningDeletionReplayQuery<'a> {
    pub actor_principal_id: Uuid,
    pub operation_kind: &'a str,
    pub subject_kind: &'a str,
    pub subject_id: Uuid,
    pub workspace_id: Uuid,
    pub library_id: Option<Uuid>,
}

pub async fn get_provisioning_deletion_replay_with_transaction(
    transaction: &mut PgConnection,
    input: ProvisioningDeletionReplayQuery<'_>,
) -> Result<Option<OpsAsyncOperationRow>, sqlx::Error> {
    let ProvisioningDeletionReplayQuery {
        actor_principal_id,
        operation_kind,
        subject_kind,
        subject_id,
        workspace_id,
        library_id,
    } = input;
    sqlx::query_as::<_, OpsAsyncOperationRow>(
        "select
            id, workspace_id, library_id, operation_kind, surface_kind::text as surface_kind,
            status::text as status, subject_kind,
            subject_id, parent_async_operation_id, created_at,
            completed_at, failure_code, failure_disposition, result_json
         from ops_async_operation
         where requested_by_principal_id = $1
           and operation_kind = $2
           and subject_kind = $3
           and subject_id = $4
           and workspace_id = $5
           and (
             ($6::uuid is null and library_id is null)
             or ($6::uuid is not null and (library_id = $6 or library_id is null))
           )
         order by created_at desc, id desc
         limit 1
         for update",
    )
    .bind(actor_principal_id)
    .bind(operation_kind)
    .bind(subject_kind)
    .bind(subject_id)
    .bind(workspace_id)
    .bind(library_id)
    .fetch_optional(&mut *transaction)
    .await
    .map(|operation| {
        operation.filter(|operation| {
            matches!(operation.status.as_str(), "accepted" | "processing" | "ready")
        })
    })
}

async fn get_latest_async_operation_by_subject_on<'e, E>(
    executor: E,
    subject_kind: &str,
    subject_id: Uuid,
) -> Result<Option<OpsAsyncOperationRow>, sqlx::Error>
where
    E: Executor<'e, Database = Postgres>,
{
    sqlx::query_as::<_, OpsAsyncOperationRow>(
        "select
            id,
            workspace_id,
            library_id,
            operation_kind,
            surface_kind::text as surface_kind,
            status::text as status,
            subject_kind,
            subject_id,
            parent_async_operation_id,
            created_at,
            completed_at,
            failure_code,
            failure_disposition,
            result_json
         from ops_async_operation
         where subject_kind = $1
           and subject_id = $2
         order by created_at desc, id desc
         limit 1",
    )
    .bind(subject_kind)
    .bind(subject_id)
    .fetch_optional(executor)
    .await
}

pub async fn create_async_operation(
    postgres: &PgPool,
    input: &NewOpsAsyncOperation<'_>,
) -> Result<OpsAsyncOperationRow, sqlx::Error> {
    create_async_operation_on(postgres, input, None).await
}

pub(crate) async fn create_document_batch_parent(
    postgres: &PgPool,
    workspace_id: Uuid,
    library_id: Uuid,
    principal_id: Uuid,
    expected_children: usize,
    kind: DocumentBatchKind,
) -> Result<OpsAsyncOperationRow, sqlx::Error> {
    let mut receipt = serde_json::json!({ "expectedChildren": expected_children });
    let operation_kind = match kind {
        DocumentBatchKind::Delete => "batch_delete_documents",
        DocumentBatchKind::Reprocess { timeout } => {
            receipt["timeoutSeconds"] = timeout.as_secs().into();
            "batch_reprocess_documents"
        }
    };
    create_async_operation_on(
        postgres,
        &NewOpsAsyncOperation {
            workspace_id,
            library_id: Some(library_id),
            operation_kind,
            surface_kind: "rest",
            requested_by_principal_id: Some(principal_id),
            status: "processing",
            subject_kind: "library",
            subject_id: Some(library_id),
            parent_async_operation_id: None,
            completed_at: None,
            failure_code: None,
        },
        Some(&receipt),
    )
    .await
}

pub async fn create_async_operation_with_transaction(
    transaction: &mut PgConnection,
    input: &NewOpsAsyncOperation<'_>,
) -> Result<OpsAsyncOperationRow, sqlx::Error> {
    create_async_operation_on(&mut *transaction, input, None).await
}

async fn create_async_operation_on<'e, E>(
    executor: E,
    input: &NewOpsAsyncOperation<'_>,
    result: Option<&serde_json::Value>,
) -> Result<OpsAsyncOperationRow, sqlx::Error>
where
    E: Executor<'e, Database = Postgres>,
{
    sqlx::query_as::<_, OpsAsyncOperationRow>(
        "insert into ops_async_operation (
            id,
            workspace_id,
            library_id,
            operation_kind,
            surface_kind,
            requested_by_principal_id,
            status,
            subject_kind,
            subject_id,
            parent_async_operation_id,
            created_at,
            completed_at,
            failure_code,
            result_json
        )
        select $1, $2, $3, $4, $5::surface_kind, $6, $7::ops_async_operation_status,
               $8, $9, $10, now(), $11, $12, $13
         where $10::uuid is null or exists (
             select 1 from ops_async_operation
              where id = $10
                and (operation_kind <> 'batch_reprocess_documents'
                     or status in ('accepted', 'processing'))
              for share
         )
        returning
            id,
            workspace_id,
            library_id,
            operation_kind,
            surface_kind::text as surface_kind,
            status::text as status,
            subject_kind,
            subject_id,
            parent_async_operation_id,
            created_at,
            completed_at,
            failure_code,
            failure_disposition,
            result_json",
    )
    .bind(Uuid::now_v7())
    .bind(input.workspace_id)
    .bind(input.library_id)
    .bind(input.operation_kind)
    .bind(input.surface_kind)
    .bind(input.requested_by_principal_id)
    .bind(input.status)
    .bind(input.subject_kind)
    .bind(input.subject_id)
    .bind(input.parent_async_operation_id)
    .bind(input.completed_at)
    .bind(input.failure_code)
    .bind(result)
    .fetch_one(executor)
    .await
}

pub async fn get_async_operation_progress(
    postgres: &PgPool,
    parent_id: Uuid,
) -> Result<OpsAsyncOperationProgressRow, sqlx::Error> {
    sqlx::query_as::<_, OpsAsyncOperationProgressRow>(
        "select
            count(*)::bigint as total,
            count(*) filter (where status = 'ready')::bigint as completed,
            count(*) filter (where failed)::bigint as failed,
            count(*) filter (where status in ('accepted', 'processing'))::bigint as in_flight
         from (
             select status, status in ('failed', 'canceled', 'superseded') as failed
             from ops_async_operation
             where parent_async_operation_id = $1
         ) children",
    )
    .bind(parent_id)
    .fetch_one(postgres)
    .await
}

/// Conditions checked in the same statement that settles the parent.
#[derive(Debug, Clone, Copy)]
pub enum FanOutSettleGuard {
    /// The live worker or its abort handler owns the outcome.
    InFlight,
    /// Operator repair must not race a worker still admitting children.
    Stranded,
    /// A parent already terminal `failed` whose recorded outcome contradicts
    /// its persisted children (every child `ready`). The settle re-derives the
    /// terminal state from the children, so a genuine failure — one whose
    /// children really failed — is never reopened.
    ContradictedFailure,
}

impl FanOutSettleGuard {
    pub(crate) const fn predicate(self) -> &'static str {
        match self {
            Self::InFlight => "parent.status in ('accepted', 'processing')",
            Self::Stranded => {
                "parent.parent_async_operation_id is null
                 and parent.subject_kind = 'library'
                 and parent.operation_kind in ('batch_delete_documents', 'batch_reprocess_documents')
                 and parent.status in ('accepted', 'processing')
                 and derived.in_flight = 0
                 and (
                     (derived.total > 0 and (
                         parent.result_json->'expectedChildren' = to_jsonb(derived.total)
                         or (parent.operation_kind = 'batch_delete_documents'
                             and parent.result_json->'expectedChildren' is null)
                         or (parent.operation_kind = 'batch_reprocess_documents'
                             and parent.result_json->'timeoutSeconds' is null)
                     ))
                     or (parent.operation_kind = 'batch_reprocess_documents'
                         and jsonb_typeof(parent.result_json->'timeoutSeconds') = 'number'
                         and parent.result_json->'timeoutSeconds' > '0'::jsonb
                         and parent.result_json->'timeoutSeconds' <=
                             to_jsonb(extract(epoch from now() - parent.created_at))
                     )
                 )"
            }
            Self::ContradictedFailure => {
                "parent.parent_async_operation_id is null
                 and parent.subject_kind = 'library'
                 and parent.operation_kind = 'batch_delete_documents'
                 and parent.status = 'failed'
                 and parent.failure_code in ('graph_projection_failed', 'graph_cleanup_failed')
                 and derived.all_ready
                 and (parent.result_json->'expectedChildren' is null
                      or parent.result_json->'expectedChildren' = to_jsonb(derived.total))"
            }
        }
    }
}

/// Settle a batch from its persisted children. A counted batch needs the
/// entire selection to succeed. Use `fallback_failure_code` only if no worker
/// can finish it. `childless_status` is for batches that do not create children.
/// Background graph failures belong in `detail`, not in the deletion outcome.
pub async fn settle_fan_out_operation_from_children(
    postgres: &PgPool,
    parent_id: Uuid,
    fallback_failure_code: Option<&str>,
    childless_status: Option<&str>,
    detail: Option<&serde_json::Value>,
    guard: FanOutSettleGuard,
) -> Result<Option<OpsAsyncOperationRow>, sqlx::Error> {
    // Admission holds FOR SHARE until commit. Count in a separate statement:
    // the snapshot taken before waiting for that lock cannot see the new child.
    let mut tx = postgres.begin_with("begin isolation level read committed").await?;
    sqlx::query("select id from ops_async_operation where id = $1 for no key update")
        .bind(parent_id)
        .execute(&mut *tx)
        .await?;
    let sql = format!(
        "with children as (
             select count(*)::bigint as total,
                    bool_and(status = 'ready') as all_ready,
                    count(*) filter (where status in ('accepted', 'processing'))::bigint as in_flight,
                    count(*) filter (where status in ('failed', 'canceled', 'superseded'))::bigint as failed,
                    case when min(failure_code) filter (where status in ('failed', 'canceled', 'superseded')) = max(failure_code) filter (where status in ('failed', 'canceled', 'superseded'))
                              and not bool_or(status in ('failed', 'canceled', 'superseded') and failure_code is null)
                         then min(failure_code) filter (where status in ('failed', 'canceled', 'superseded')) end as common_failure_code
               from ops_async_operation
              where parent_async_operation_id = $1
         ),
          outcomes as (
              select children.*, parent.operation_kind = 'batch_reprocess_documents' as reprocess,
                     children.total > 0 and children.in_flight = 0 and (
                         (parent.operation_kind <> 'batch_reprocess_documents'
                          and parent.result_json->'expectedChildren' is null)
                         or to_jsonb(children.total) = parent.result_json->'expectedChildren'
                     ) as fully_settled
                from children join ops_async_operation parent on parent.id = $1
          ),
          derived as (
              select total, in_flight, all_ready,
                  case
                      when fully_settled then case when failed > 0 then 'failed' else 'ready' end
                      when $2::text is not null then 'failed'
                      when total = 0 and not reprocess then $3::text
                      else null
                  end as status,
                  case
                      when fully_settled then case when failed > 0 then coalesce(
                          case when reprocess then nullif(common_failure_code, 'admission_refused') end,
                          format('children_failed:%s/%s', failed, total)
                      ) end
                      else $2::text
                  end as failure_code
                from outcomes
         )
         update ops_async_operation parent
            set status = derived.status::ops_async_operation_status,
                completed_at = now(),
                failure_code = derived.failure_code,
                failure_disposition = case
                    when derived.status = 'failed' then parent.failure_disposition
                    else null
                end,
                result_json = case
                    when $4::jsonb is null then parent.result_json
                    else coalesce(parent.result_json, '{{}}'::jsonb) || $4::jsonb
                end
           from derived
          where parent.id = $1
            and {}
            and derived.status is not null
         returning
            parent.id,
            parent.workspace_id,
            parent.library_id,
            parent.operation_kind,
            parent.surface_kind::text as surface_kind,
            parent.status::text as status,
            parent.subject_kind,
            parent.subject_id,
            parent.parent_async_operation_id,
            parent.created_at,
            parent.completed_at,
            parent.failure_code,
            parent.failure_disposition,
            parent.result_json",
        guard.predicate()
    );
    let settled = sqlx::query_as::<_, OpsAsyncOperationRow>(sqlx::AssertSqlSafe(sql))
        .bind(parent_id)
        .bind(fallback_failure_code)
        .bind(childless_status)
        .bind(detail)
        .fetch_optional(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(settled)
}

/// Settles an operation and publishes its terminal result in one statement.
///
/// Separate from `update_async_operation` on purpose, and guarded on purpose.
/// The generic update writes `where id = $1` with no status predicate, which is
/// correct for the callers that have it: a batch parent is written more than
/// once as its children settle, and an ingest retry deliberately moves a
/// settled row back to `processing`. A result payload cannot ride on that —
/// the second write of a batch parent would erase the payload the first one
/// published, and a retry would leave the previous run's counters attached to a
/// row that is running again. Restricting the write to a row that has not
/// settled yet makes the result write-once: the first terminal transition wins
/// and later writes match no row, so `None` here means "already settled",
/// never "lost".
///
/// A row that is no longer settling to `failed` carries no terminal proof, so
/// the write clears `failure_disposition` in the same statement. A reopened or
/// re-settled row must not serve the earlier failure's disposition.
pub async fn settle_async_operation_with_result(
    postgres: &PgPool,
    operation_id: Uuid,
    status: &str,
    completed_at: Option<DateTime<Utc>>,
    failure_code: Option<&str>,
    result_json: Option<&serde_json::Value>,
) -> Result<Option<OpsAsyncOperationRow>, sqlx::Error> {
    sqlx::query_as::<_, OpsAsyncOperationRow>(
        "update ops_async_operation
         set status = $2::ops_async_operation_status,
             completed_at = $3,
             failure_code = $4,
             failure_disposition = case
                 when $2::ops_async_operation_status = 'failed' then failure_disposition
                 else null
             end,
             result_json = $5
         where id = $1 and status in ('accepted', 'processing')
         returning
            id,
            workspace_id,
            library_id,
            operation_kind,
            surface_kind::text as surface_kind,
            status::text as status,
            subject_kind,
            subject_id,
            parent_async_operation_id,
            created_at,
            completed_at,
            failure_code,
            failure_disposition,
            result_json",
    )
    .bind(operation_id)
    .bind(status)
    .bind(completed_at)
    .bind(failure_code)
    .bind(result_json)
    .fetch_optional(postgres)
    .await
}

/// Moves an operation to a new status without touching its result payload.
///
/// Used for the batch-parent rewrites and the ingest retry that deliberately
/// reopens a settled row. Only a write that settles to `failed` keeps the
/// stored `failure_disposition`; every other transition clears it, so a row
/// moved to `ready` or back to `processing` cannot keep serving the earlier
/// failure's terminal proof.
pub async fn update_async_operation(
    postgres: &PgPool,
    operation_id: Uuid,
    input: &UpdateOpsAsyncOperation<'_>,
) -> Result<Option<OpsAsyncOperationRow>, sqlx::Error> {
    sqlx::query_as::<_, OpsAsyncOperationRow>(
        "update ops_async_operation
         set status = $2::ops_async_operation_status,
             completed_at = $3,
             failure_code = $4,
             failure_disposition = case
                 when $2::ops_async_operation_status = 'failed' then failure_disposition
                 else null
             end
         where id = $1
         returning
            id,
            workspace_id,
            library_id,
            operation_kind,
            surface_kind::text as surface_kind,
            status::text as status,
            subject_kind,
            subject_id,
            parent_async_operation_id,
            created_at,
            completed_at,
            failure_code,
            failure_disposition,
            result_json",
    )
    .bind(operation_id)
    .bind(input.status)
    .bind(input.completed_at)
    .bind(input.failure_code)
    .fetch_optional(postgres)
    .await
}

pub async fn get_library_facts(
    postgres: &PgPool,
    library_id: Uuid,
) -> Result<Option<OpsLibraryFactsRow>, sqlx::Error> {
    // Queue-health-only aggregate. Document-level counts are NOT part
    // of this row — they live in the metrics returned by
    // `load_library_dashboard_snapshot` as the single source of truth, and
    // `map_library_facts_from_aggregate` combines both aggregates into the
    // service-layer `OpsLibraryState`.
    sqlx::query_as::<_, OpsLibraryFactsRow>(
        "select
            $1 as library_id,
            (
                select count(*)::bigint
                from ingest_job job
                where job.library_id = $1
                  and job.queue_state = 'queued'
            ) as queue_depth,
            (
                select count(*)::bigint
                from ingest_attempt attempt
                join ingest_job job on job.id = attempt.job_id
                where job.library_id = $1
                  and attempt.attempt_state in ('leased', 'running')
            ) as running_attempts,
            'healthy'::text as degraded_state,
            now() as last_recomputed_at",
    )
    .bind(library_id)
    .fetch_optional(postgres)
    .await
}

pub async fn list_library_warnings(
    postgres: &PgPool,
    library_id: Uuid,
) -> Result<Vec<OpsLibraryWarningRow>, sqlx::Error> {
    sqlx::query_as::<_, OpsLibraryWarningRow>(
        "select id, library_id, warning_kind, severity, created_at, resolved_at
         from ops_library_warning
         where library_id = $1
         order by created_at desc, id desc",
    )
    .bind(library_id)
    .fetch_all(postgres)
    .await
}

/// When the oldest claimable job in this library was queued, or `None` when
/// nothing is waiting.
///
/// This is the only signal that separates "documents are being ingested" from
/// "documents are stuck in the queue". It is read inside the dashboard
/// snapshot's repeatable-read transaction (`load_library_dashboard_snapshot`)
/// so a coverage notice cannot combine it with counts observed at a different
/// MVCC instant.
pub async fn oldest_available_queued_job_at_with_executor<'e, E>(
    executor: E,
    library_id: Uuid,
) -> Result<Option<DateTime<Utc>>, sqlx::Error>
where
    E: Executor<'e, Database = Postgres>,
{
    sqlx::query_scalar::<_, Option<DateTime<Utc>>>(
        "select min(queued_at)
         from ingest_job
         where library_id = $1
           and queue_state = 'queued'
           and available_at <= now()",
    )
    .bind(library_id)
    .fetch_one(executor)
    .await
}

/// Recent failed ingest attempts that still need an operator: an attempt failed
/// and its document is still derived `failed` on the documents screen.
///
/// The notice routes to `/documents?status=failed`, so it may fire only while
/// that bucket is non-empty. A failure that a later queued/leased/completed
/// retry supersedes, a background refresh over a still-readable revision, and a
/// failure whose document link is gone all leave the document out of the failed
/// bucket; announcing them sent the operator to an empty list. The derived-status
/// rule is the same `DERIVED_STATUS_CASE_SQL` the list and the metrics use, so
/// the notice and the screen cannot disagree.
pub async fn list_recent_failed_ingest_attempts(
    postgres: &PgPool,
    library_id: Uuid,
    limit: i64,
) -> Result<Vec<OpsLibraryFailureRow>, sqlx::Error> {
    let sql = format!(
        "select
            coalesce(attempt.finished_at, attempt.heartbeat_at, attempt.started_at) as created_at,
            attempt.failure_code
         from ingest_attempt attempt
         join ingest_job job on job.id = attempt.job_id
         join content_document d
             on d.id = job.knowledge_document_id
            and d.document_state = 'active'
            and d.deleted_at is null
          {CURRENT_DOCUMENT_REVISION_JOIN_SQL}
          left join content_document_head h on h.document_id = d.id
         left join content_mutation m on m.id = h.latest_mutation_id
         left join lateral (
             {LATEST_DOCUMENT_INGEST_JOB_SQL}
         ) ij on true
         where job.library_id = $1
           and job.queue_state = 'failed'
           and attempt.attempt_state = 'failed'
           and ({DERIVED_STATUS_CASE_SQL}) = 'failed'
         order by coalesce(attempt.finished_at, attempt.heartbeat_at, attempt.started_at) desc, attempt.id desc
         limit $2"
    );
    sqlx::query_as::<_, OpsLibraryFailureRow>(sqlx::AssertSqlSafe(&*sql))
        .bind(library_id)
        .bind(limit)
        .fetch_all(postgres)
        .await
}

pub async fn list_recent_bundle_assembly_failures(
    postgres: &PgPool,
    library_id: Uuid,
    limit: i64,
) -> Result<Vec<OpsLibraryFailureRow>, sqlx::Error> {
    sqlx::query_as::<_, OpsLibraryFailureRow>(
        "select
            runtime.completed_at as created_at,
            coalesce(runtime.failure_code, execution.failure_code) as failure_code
         from query_execution execution
         join runtime_execution runtime
           on runtime.id = execution.runtime_execution_id
          and runtime.owner_kind = 'query_execution'
          and runtime.owner_id = execution.id
         where execution.library_id = $1
           and runtime.lifecycle_state = 'failed'
           and runtime.completed_at is not null
           and coalesce(runtime.failure_code, execution.failure_code) is not null
           and coalesce(runtime.failure_code, execution.failure_code) ilike '%context bundle%'
         order by runtime.completed_at desc, runtime.id desc
         limit $2",
    )
    .bind(library_id)
    .bind(limit)
    .fetch_all(postgres)
    .await
}
