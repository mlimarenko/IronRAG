use anyhow::Context as _;
use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

use crate::{domains::ingest::IngestJob, shared::web::ingest::WebRunState};

#[derive(Debug, Clone, FromRow)]
pub struct WebIngestRunRow {
    pub id: Uuid,
    pub mutation_id: Uuid,
    pub async_operation_id: Option<Uuid>,
    pub workspace_id: Uuid,
    pub library_id: Uuid,
    pub mode: String,
    pub seed_url: String,
    pub normalized_seed_url: String,
    pub boundary_policy: String,
    pub max_depth: i32,
    pub max_pages: i32,
    pub crawl_allow_patterns: Value,
    pub crawl_block_patterns: Value,
    pub materialization_allow_patterns: Value,
    pub materialization_block_patterns: Value,
    pub run_state: String,
    pub requested_by_principal_id: Option<Uuid>,
    pub requested_at: DateTime<Utc>,
    pub completed_at: Option<DateTime<Utc>>,
    pub failure_code: Option<String>,
    pub cancel_requested_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone)]
pub struct NewWebIngestRun<'a> {
    pub id: Uuid,
    pub mutation_id: Uuid,
    pub async_operation_id: Option<Uuid>,
    pub workspace_id: Uuid,
    pub library_id: Uuid,
    pub mode: &'a str,
    pub seed_url: &'a str,
    pub normalized_seed_url: &'a str,
    pub boundary_policy: &'a str,
    pub max_depth: i32,
    pub max_pages: i32,
    pub crawl_allow_patterns: Value,
    pub crawl_block_patterns: Value,
    pub materialization_allow_patterns: Value,
    pub materialization_block_patterns: Value,
    pub run_state: &'a str,
    pub requested_by_principal_id: Option<Uuid>,
    pub requested_at: Option<DateTime<Utc>>,
    pub completed_at: Option<DateTime<Utc>>,
    pub failure_code: Option<&'a str>,
    pub cancel_requested_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, FromRow)]
pub struct WebRunCountsRow {
    pub discovered: i64,
    pub eligible: i64,
    pub processed: i64,
    pub queued: i64,
    pub processing: i64,
    pub duplicates: i64,
    pub excluded: i64,
    pub blocked: i64,
    pub failed: i64,
    pub canceled: i64,
    pub last_activity_at: Option<DateTime<Utc>>,
}

/// Result of reconciling one materialized web page against the exact content
/// mutation item created for that page. The repository never infers success
/// from another item in the same web-run mutation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettleWebIngestMutationItemOutcome {
    /// The content job settled before the page row persisted its immutable
    /// `mutation_item_id` link. The page-linking path must call settlement
    /// again after writing the link.
    AwaitingLink { mutation_item_id: Uuid },
    /// The page is linked, but its child content job has not reached a terminal
    /// item state yet.
    AwaitingItem { page_id: Uuid, run_id: Uuid },
    /// The exact page now reflects the terminal child outcome. `run_completed`
    /// is true only when this same transaction also completed the web run, its
    /// aggregate mutation, and its run-level async operation.
    Settled {
        page_id: Uuid,
        run_id: Uuid,
        candidate_state: String,
        run_state: String,
        run_completed: bool,
    },
}

#[derive(Debug, Clone, FromRow)]
struct WebSettlementRunRow {
    id: Uuid,
    mutation_id: Uuid,
    async_operation_id: Option<Uuid>,
    workspace_id: Uuid,
    library_id: Uuid,
    mode: String,
    run_state: String,
    cancel_requested_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, FromRow)]
struct WebSettlementPageRow {
    id: Uuid,
    run_id: Uuid,
    document_id: Option<Uuid>,
    result_revision_id: Option<Uuid>,
    candidate_state: String,
}

pub async fn create_web_ingest_run(
    postgres: &PgPool,
    input: &NewWebIngestRun<'_>,
) -> Result<WebIngestRunRow, sqlx::Error> {
    sqlx::query_as::<_, WebIngestRunRow>(
        "insert into content_web_ingest_run (
            id,
            mutation_id,
            async_operation_id,
            workspace_id,
            library_id,
            mode,
            seed_url,
            normalized_seed_url,
            boundary_policy,
            max_depth,
            max_pages,
            crawl_allow_patterns,
            crawl_block_patterns,
            materialization_allow_patterns,
            materialization_block_patterns,
            run_state,
            requested_by_principal_id,
            requested_at,
            completed_at,
            failure_code,
            cancel_requested_at
        )
        values (
            $1,
            $2,
            $3,
            $4,
            $5,
            $6::web_ingest_mode,
            $7,
            $8,
            $9::web_boundary_policy,
            $10,
            $11,
            $12,
            $13,
            $14,
            $15,
            $16::web_run_state,
            $17,
            coalesce($18, now()),
            $19,
            $20,
            $21
        )
        returning
            id,
            mutation_id,
            async_operation_id,
            workspace_id,
            library_id,
            mode::text as mode,
            seed_url,
            normalized_seed_url,
            boundary_policy::text as boundary_policy,
            max_depth,
            max_pages,
            crawl_allow_patterns,
            crawl_block_patterns,
            materialization_allow_patterns,
            materialization_block_patterns,
            run_state::text as run_state,
            requested_by_principal_id,
            requested_at,
            completed_at,
            failure_code,
            cancel_requested_at",
    )
    .bind(input.id)
    .bind(input.mutation_id)
    .bind(input.async_operation_id)
    .bind(input.workspace_id)
    .bind(input.library_id)
    .bind(input.mode)
    .bind(input.seed_url)
    .bind(input.normalized_seed_url)
    .bind(input.boundary_policy)
    .bind(input.max_depth)
    .bind(input.max_pages)
    .bind(&input.crawl_allow_patterns)
    .bind(&input.crawl_block_patterns)
    .bind(&input.materialization_allow_patterns)
    .bind(&input.materialization_block_patterns)
    .bind(input.run_state)
    .bind(input.requested_by_principal_id)
    .bind(input.requested_at)
    .bind(input.completed_at)
    .bind(input.failure_code)
    .bind(input.cancel_requested_at)
    .fetch_one(postgres)
    .await
}

pub async fn get_web_ingest_run_by_id(
    postgres: &PgPool,
    run_id: Uuid,
) -> Result<Option<WebIngestRunRow>, sqlx::Error> {
    sqlx::query_as::<_, WebIngestRunRow>(
        "select
            id,
            mutation_id,
            async_operation_id,
            workspace_id,
            library_id,
            mode::text as mode,
            seed_url,
            normalized_seed_url,
            boundary_policy::text as boundary_policy,
            max_depth,
            max_pages,
            crawl_allow_patterns,
            crawl_block_patterns,
            materialization_allow_patterns,
            materialization_block_patterns,
            run_state::text as run_state,
            requested_by_principal_id,
            requested_at,
            completed_at,
            failure_code,
            cancel_requested_at
         from content_web_ingest_run
         where id = $1",
    )
    .bind(run_id)
    .fetch_optional(postgres)
    .await
}

pub async fn get_web_ingest_run_by_mutation_id(
    postgres: &PgPool,
    mutation_id: Uuid,
) -> Result<Option<WebIngestRunRow>, sqlx::Error> {
    sqlx::query_as::<_, WebIngestRunRow>(
        "select
            id,
            mutation_id,
            async_operation_id,
            workspace_id,
            library_id,
            mode::text as mode,
            seed_url,
            normalized_seed_url,
            boundary_policy::text as boundary_policy,
            max_depth,
            max_pages,
            crawl_allow_patterns,
            crawl_block_patterns,
            materialization_allow_patterns,
            materialization_block_patterns,
            run_state::text as run_state,
            requested_by_principal_id,
            requested_at,
            completed_at,
            failure_code,
            cancel_requested_at
         from content_web_ingest_run
         where mutation_id = $1",
    )
    .bind(mutation_id)
    .fetch_optional(postgres)
    .await
}

pub async fn list_web_ingest_runs(
    postgres: &PgPool,
    library_id: Uuid,
    limit: i64,
) -> Result<Vec<WebIngestRunRow>, sqlx::Error> {
    sqlx::query_as::<_, WebIngestRunRow>(
        "select
            id,
            mutation_id,
            async_operation_id,
            workspace_id,
            library_id,
            mode::text as mode,
            seed_url,
            normalized_seed_url,
            boundary_policy::text as boundary_policy,
            max_depth,
            max_pages,
            crawl_allow_patterns,
            crawl_block_patterns,
            materialization_allow_patterns,
            materialization_block_patterns,
            run_state::text as run_state,
            requested_by_principal_id,
            requested_at,
            completed_at,
            failure_code,
            cancel_requested_at
         from content_web_ingest_run
         where library_id = $1
         order by requested_at desc, id desc
         limit $2",
    )
    .bind(library_id)
    .bind(limit)
    .fetch_all(postgres)
    .await
}

#[derive(Debug, Clone, FromRow)]
pub struct WebRunCountsByRunRow {
    pub run_id: Uuid,
    #[sqlx(flatten)]
    pub counts: WebRunCountsRow,
}

/// Batched version of [`get_web_run_counts`] — returns one row per
/// requested `run_id` in a single indexed aggregation. Callers that
/// render a list of runs MUST use this helper; the per-id variant in a
/// loop is an N+1 hazard that on reference-sized libraries pushes the
/// web-runs endpoint past the browser timeout.
pub async fn list_web_run_counts_by_run_ids(
    postgres: &PgPool,
    run_ids: &[Uuid],
) -> Result<Vec<WebRunCountsByRunRow>, sqlx::Error> {
    if run_ids.is_empty() {
        return Ok(Vec::new());
    }
    sqlx::query_as::<_, WebRunCountsByRunRow>(
        "select
            run_id,
            count(*)::bigint as discovered,
            count(*) filter (
                where candidate_state in (
                    'eligible', 'queued', 'processing', 'materialized', 'processed', 'failed', 'canceled'
                )
            )::bigint as eligible,
            count(*) filter (where candidate_state = 'processed')::bigint as processed,
            count(*) filter (where candidate_state = 'queued')::bigint as queued,
            count(*) filter (where candidate_state in ('processing', 'materialized'))::bigint as processing,
            count(*) filter (where candidate_state = 'duplicate')::bigint as duplicates,
            count(*) filter (where candidate_state = 'excluded')::bigint as excluded,
            count(*) filter (where candidate_state = 'blocked')::bigint as blocked,
            count(*) filter (where candidate_state = 'failed')::bigint as failed,
            count(*) filter (where candidate_state = 'canceled')::bigint as canceled,
            max(updated_at) as last_activity_at
         from content_web_discovered_page
         where run_id = any($1)
         group by run_id",
    )
    .bind(run_ids)
    .fetch_all(postgres)
    .await
}

pub async fn advance_web_ingest_run(
    postgres: &PgPool,
    run_id: Uuid,
    next: WebRunState,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "with advanced as (
             update content_web_ingest_run
             set run_state = $2::web_run_state
             where id = $1 and cancel_requested_at is null
               and ((run_state = 'accepted' and $2::web_run_state in ('discovering', 'processing'))
                 or (run_state = 'discovering' and $2::web_run_state = 'processing'))
             returning id, async_operation_id, workspace_id, library_id
         )
         update ops_async_operation o set status = 'processing'
         from advanced r
         where o.id = r.async_operation_id and o.subject_id = r.id
           and o.workspace_id = r.workspace_id and o.library_id = r.library_id
           and o.subject_kind = 'content_web_ingest_run' and o.status = 'accepted'",
    )
    .bind(run_id)
    .bind(next.as_str())
    .execute(postgres)
    .await?;
    Ok(())
}

pub async fn request_web_run_cancellation(
    postgres: &PgPool,
    run_id: Uuid,
    requested_at: DateTime<Utc>,
) -> anyhow::Result<()> {
    let mut tx = postgres.begin().await?;
    let mutation_id = sqlx::query_scalar(
        "select r.mutation_id from catalog_library l
         join content_web_ingest_run r on r.library_id = l.id and r.workspace_id = l.workspace_id
         where r.id = $1 for no key update of l",
    )
    .bind(run_id)
    .fetch_one(&mut *tx)
    .await?;
    let mutation = lock_web_mutation(&mut tx, mutation_id).await?;
    let run = lock_web_settlement_run(&mut tx, run_id, mutation_id, &mutation).await?;
    if terminal_mutation_state(&run.run_state)?.is_some() {
        return Ok(());
    }
    cancel_web_work(&mut tx, run, WebCancellation::Run, requested_at).await?;
    tx.commit().await?;
    Ok(())
}

enum WebCancellation {
    Run,
    Discovery,
    Page { id: Uuid, job_id: Uuid },
}

/// A discovery job owns unqueued candidates, not the work already handed to page jobs.
pub(super) async fn cancel_web_job(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    job: &IngestJob,
) -> anyhow::Result<bool> {
    let subject = sqlx::query_as::<_, (Uuid, Uuid, Option<Uuid>)>(
        "select r.id, r.mutation_id, p.id from ops_async_operation o
         left join content_web_discovered_page p
           on o.subject_kind = 'content_web_discovered_page' and p.id = o.subject_id
         join content_web_ingest_run r on r.workspace_id = o.workspace_id and r.library_id = o.library_id
          and (($4 = 'web_discovery' and o.subject_kind = 'content_web_ingest_run'
                and o.subject_id = r.id and o.id = r.async_operation_id and r.mutation_id = $5)
            or ($4 = 'web_materialize_page' and r.mode = 'recursive_crawl' and p.run_id = r.id))
         where o.id = $1 and o.workspace_id = $2 and o.library_id = $3",
    )
    .bind(job.async_operation_id)
    .bind(job.workspace_id)
    .bind(job.library_id)
    .bind(&job.job_kind)
    .bind(job.mutation_id)
    .fetch_optional(&mut **tx)
    .await?;
    let Some((run_id, mutation_id, page_id)) = subject else {
        return Ok(false);
    };
    let mutation = lock_web_mutation(tx, mutation_id).await?;
    let run = lock_web_settlement_run(tx, run_id, mutation_id, &mutation).await?;
    // A partial discovery failure can leave a live page job. Its cancellation
    // must not change the recorded outcome of the run.
    if page_id.is_none() && terminal_mutation_state(&run.run_state)?.is_some() {
        return Ok(false);
    }
    let scope = match page_id {
        Some(id) => WebCancellation::Page { id, job_id: job.id },
        // A filtered seed can still yield links. Only processing runs can
        // have handed pages to other jobs.
        None if run.mode == "recursive_crawl" && run.run_state == "discovering" => {
            WebCancellation::Run
        }
        None => WebCancellation::Discovery,
    };
    cancel_web_work(tx, run, scope, Utc::now()).await
}

async fn cancel_web_work(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    mut run: WebSettlementRunRow,
    scope: WebCancellation,
    at: DateTime<Utc>,
) -> anyhow::Result<bool> {
    if matches!(scope, WebCancellation::Run) && run.cancel_requested_at.is_none() {
        sqlx::query("update content_web_ingest_run set cancel_requested_at = $2 where id = $1")
            .bind(run.id)
            .bind(at)
            .execute(&mut **tx)
            .await?;
        run.cancel_requested_at = Some(at);
    }
    let page_id = match scope {
        WebCancellation::Page { id, .. } => Some(id),
        _ => None,
    };
    let pages = sqlx::query_scalar::<_, Uuid>(
        "update content_web_discovered_page
         set candidate_state = 'canceled', classification_reason = 'cancel_requested', updated_at = $2
         where run_id = $1 and mutation_item_id is null
           and candidate_state in ('discovered', 'eligible', 'queued', 'processing')
           and ($3::uuid is null or (id = $3 and candidate_state in ('queued', 'processing')))
           and (not $4 or candidate_state in ('discovered', 'eligible')
                or ($5 and candidate_state = 'processing'))
         returning id",
    )
    .bind(run.id)
    .bind(at)
    .bind(page_id)
    .bind(matches!(scope, WebCancellation::Discovery))
    .bind(run.mode == "single_page")
    .fetch_all(&mut **tx)
    .await?;
    if pages.is_empty() && !matches!(scope, WebCancellation::Run) {
        return Ok(false);
    }
    let jobs = match scope {
        WebCancellation::Run => {
            let ids = sqlx::query_scalar::<_, Uuid>(
                "select j.id from ingest_job j join ops_async_operation o on o.id = j.async_operation_id
                 where j.workspace_id = $1 and j.library_id = $2
                   and o.workspace_id = j.workspace_id and o.library_id = j.library_id
                   and j.queue_state in ('queued', 'leased', 'paused') and j.completed_at is null
                   and ((j.job_kind = 'web_discovery' and j.mutation_id = $3 and o.id = $4
                         and o.subject_kind = 'content_web_ingest_run' and o.subject_id = $5)
                     or (j.job_kind = 'web_materialize_page'
                         and o.subject_kind = 'content_web_discovered_page' and o.subject_id = any($6)))
                 order by j.id for update of j",
            )
            .bind(run.workspace_id)
            .bind(run.library_id)
            .bind(run.mutation_id)
            .bind(run.async_operation_id)
            .bind(run.id)
            .bind(&pages)
            .fetch_all(&mut **tx)
            .await?;
            super::jobs::cancel_queue_jobs(tx, &ids).await?;
            ids
        }
        WebCancellation::Discovery => Vec::new(),
        WebCancellation::Page { job_id, .. } => vec![job_id],
    };
    if !jobs.is_empty() {
        sqlx::query(
            "update ops_async_operation o set status = 'canceled', completed_at = $1
             from ingest_job j where j.id = any($2) and j.async_operation_id = o.id
               and j.job_kind = 'web_materialize_page' and j.queue_state = 'canceled'
               and o.workspace_id = j.workspace_id and o.library_id = j.library_id
               and o.subject_kind = 'content_web_discovered_page' and o.subject_id = any($3)
               and o.status in ('accepted', 'processing')",
        )
        .bind(at)
        .bind(&jobs)
        .bind(&pages)
        .execute(&mut **tx)
        .await?;
    }
    if terminal_mutation_state(&run.run_state)?.is_none()
        && !web_run_has_unsettled_pages(tx, &run).await?
    {
        complete_terminal_web_run(tx, &run, at, None).await?;
    }
    Ok(true)
}

pub async fn get_web_run_counts<'e>(
    postgres: impl sqlx::Executor<'e, Database = sqlx::Postgres>,
    run_id: Uuid,
) -> Result<WebRunCountsRow, sqlx::Error> {
    sqlx::query_as::<_, WebRunCountsRow>(
        "select
            count(*)::bigint as discovered,
            count(*) filter (
                where candidate_state in (
                    'eligible', 'queued', 'processing', 'materialized', 'processed', 'failed', 'canceled'
                )
            )::bigint as eligible,
            count(*) filter (where candidate_state = 'processed')::bigint as processed,
            count(*) filter (where candidate_state = 'queued')::bigint as queued,
            count(*) filter (where candidate_state in ('processing', 'materialized'))::bigint as processing,
            count(*) filter (where candidate_state = 'duplicate')::bigint as duplicates,
            count(*) filter (where candidate_state = 'excluded')::bigint as excluded,
            count(*) filter (where candidate_state = 'blocked')::bigint as blocked,
            count(*) filter (where candidate_state = 'failed')::bigint as failed,
            count(*) filter (where candidate_state = 'canceled')::bigint as canceled,
            max(updated_at) as last_activity_at
         from content_web_discovered_page
         where run_id = $1",
    )
    .bind(run_id)
    .fetch_one(postgres)
    .await
}

fn terminal_mutation_state(run_state: &str) -> anyhow::Result<Option<&'static str>> {
    match run_state {
        "completed" | "completed_partial" => Ok(Some("applied")),
        "failed" => Ok(Some("failed")),
        "canceled" => Ok(Some("canceled")),
        "processing" | "discovering" | "accepted" => Ok(None),
        other => anyhow::bail!("unsupported web run state {other}"),
    }
}

fn terminal_run_metadata(
    terminal_state: WebRunState,
    mode: &str,
) -> anyhow::Result<(&'static str, &'static str, Option<&'static str>)> {
    use crate::shared::web::ingest::WebRunFailureCode;
    match terminal_state {
        WebRunState::Completed | WebRunState::CompletedPartial => Ok(("applied", "ready", None)),
        WebRunState::Canceled => Ok(("canceled", "canceled", None)),
        WebRunState::Failed => {
            let failure_code = match mode {
                "single_page" => WebRunFailureCode::WebCaptureMaterializationFailed.as_str(),
                "recursive_crawl" => WebRunFailureCode::RecursiveCrawlFailed.as_str(),
                other => anyhow::bail!("unsupported web ingest mode {other}"),
            };
            Ok(("failed", "failed", Some(failure_code)))
        }
        _ => anyhow::bail!(
            "web settlement derived non-terminal run state {}",
            terminal_state.as_str()
        ),
    }
}

/// Settles one web page from the terminal state of its exact content-mutation
/// item and, when it is the final in-flight page, atomically completes the
/// web-run aggregate.
///
/// Lock order starts with `content_mutation` and `content_mutation_item`, which
/// matches content publication. The aggregate mutation lock also
/// serializes sibling page settlement, so two last-page callbacks cannot both
/// observe a stale in-flight count and leave the run stranded.
pub async fn settle_web_ingest_mutation_item(
    postgres: &PgPool,
    mutation_item_id: Uuid,
    settled_at: DateTime<Utc>,
) -> anyhow::Result<SettleWebIngestMutationItemOutcome> {
    let Some(mutation_id) = locate_web_settlement_mutation_item(postgres, mutation_item_id).await?
    else {
        return Ok(SettleWebIngestMutationItemOutcome::AwaitingLink { mutation_item_id });
    };

    let mut transaction = postgres.begin().await.context("begin web-page settlement")?;
    let aggregate =
        lock_web_settlement_aggregate(&mut transaction, mutation_item_id, mutation_id).await?;
    let (mutation, item) = (aggregate.mutation, aggregate.item);

    let Some((page_id, run_id)) =
        lock_web_settlement_page_link(&mut transaction, mutation_item_id).await?
    else {
        transaction.commit().await.context("finish unlinked web-page settlement")?;
        return Ok(SettleWebIngestMutationItemOutcome::AwaitingLink { mutation_item_id });
    };

    let run = lock_web_settlement_run(&mut transaction, run_id, mutation_id, &mutation).await?;
    let page = lock_web_settlement_page_row(&mut transaction, page_id, run_id, &item).await?;

    if item.3 == "pending" {
        transaction.commit().await.context("finish pending web-page settlement")?;
        return Ok(SettleWebIngestMutationItemOutcome::AwaitingItem { page_id, run_id });
    }
    let candidate_state = derive_web_candidate_state(&item.3)?;
    settle_web_page_candidate_state(
        &mut transaction,
        &page,
        &run,
        mutation_item_id,
        settled_at,
        candidate_state,
    )
    .await?;

    if let Some(expected_mutation_state) = terminal_mutation_state(&run.run_state)? {
        anyhow::ensure!(
            mutation.2 == expected_mutation_state,
            "terminal web run and aggregate mutation disagree"
        );
        transaction.commit().await.context("finish idempotent web-page settlement")?;
        return Ok(SettleWebIngestMutationItemOutcome::Settled {
            page_id,
            run_id,
            candidate_state: candidate_state.to_string(),
            run_state: run.run_state,
            run_completed: true,
        });
    }

    if run.run_state != "processing" || web_run_has_unsettled_pages(&mut transaction, &run).await? {
        let current_run_state = run.run_state;
        transaction.commit().await.context("finish partial web-page settlement")?;
        return Ok(SettleWebIngestMutationItemOutcome::Settled {
            page_id,
            run_id,
            candidate_state: candidate_state.to_string(),
            run_state: current_run_state,
            run_completed: false,
        });
    }

    let terminal_run_state =
        complete_terminal_web_run(&mut transaction, &run, settled_at, None).await?;

    transaction.commit().await.context("commit web-page settlement")?;
    Ok(SettleWebIngestMutationItemOutcome::Settled {
        page_id,
        run_id,
        candidate_state: candidate_state.to_string(),
        run_state: terminal_run_state,
        run_completed: true,
    })
}

/// Locates the mutation item's single web-page link without locking, then reads
/// its aggregate mutation id. Returns `None` when the page has not linked the
/// exact mutation item yet, which the caller reports as `AwaitingLink`.
async fn locate_web_settlement_mutation_item(
    postgres: &PgPool,
    mutation_item_id: Uuid,
) -> anyhow::Result<Option<Uuid>> {
    let initial_page_links = sqlx::query_scalar::<_, Uuid>(
        "select id
         from content_web_discovered_page
         where mutation_item_id = $1",
    )
    .bind(mutation_item_id)
    .fetch_all(postgres)
    .await
    .context("locate web-page mutation-item link")?;
    if initial_page_links.is_empty() {
        return Ok(None);
    }
    anyhow::ensure!(
        initial_page_links.len() == 1,
        "web mutation item is linked to {} pages instead of exactly one",
        initial_page_links.len()
    );
    let mutation_id = sqlx::query_scalar::<_, Uuid>(
        "select r.mutation_id
         from content_web_discovered_page p
         join content_web_ingest_run r on r.id = p.run_id
         where p.mutation_item_id = $1",
    )
    .bind(mutation_item_id)
    .fetch_optional(postgres)
    .await
    .context("load web settlement mutation-item identity")?
    .context("web settlement mutation item disappeared")?;
    Ok(Some(mutation_id))
}

/// Maps a terminal mutation-item state to the web candidate state it settles
/// into. Any other state is a caller defect.
fn derive_web_candidate_state(item_state: &str) -> anyhow::Result<&'static str> {
    match item_state {
        "applied" => Ok("processed"),
        "skipped" => Ok("duplicate"),
        "failed" => Ok("failed"),
        other => anyhow::bail!("unsupported terminal web mutation-item state {other}"),
    }
}

async fn web_run_has_unsettled_pages(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    run: &WebSettlementRunRow,
) -> anyhow::Result<bool> {
    sqlx::query_scalar(
        "select exists(select 1
         from content_web_discovered_page
         where run_id = $1
           and candidate_state in ('discovered', 'eligible', 'queued', 'processing', 'materialized'))",
    )
    .bind(run.id)
    .fetch_one(&mut **transaction)
    .await
    .context("check for unsettled web pages")
}

/// The aggregate mutation and the exact mutation item locked for settlement.
struct WebSettlementAggregate {
    mutation: (Uuid, Uuid, String),
    item: (Uuid, Option<Uuid>, Option<Uuid>, String),
}

/// Locks the aggregate and exact item, then proves either the no-payload skip
/// belongs to that aggregate or the payload child links to its exact operation.
async fn lock_web_settlement_aggregate(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    mutation_item_id: Uuid,
    mutation_id: Uuid,
) -> anyhow::Result<WebSettlementAggregate> {
    let mutation = lock_web_mutation(transaction, mutation_id).await?;
    let item = sqlx::query_as::<_, (Uuid, Option<Uuid>, Option<Uuid>, String)>(
        "select mutation_id, document_id, result_revision_id, item_state::text
         from content_mutation_item
         where id = $1
         for update",
    )
    .bind(mutation_item_id)
    .fetch_optional(&mut **transaction)
    .await
    .context("lock exact web-page mutation item")?
    .context("web settlement mutation item disappeared while locking")?;
    let owns_item: bool = sqlx::query_scalar(
        "select exists (
           select 1 from content_mutation_item i
           join content_mutation child on child.id = i.mutation_id
           join content_web_ingest_run r on r.mutation_id = $2
           where i.id = $1 and child.workspace_id = r.workspace_id
             and child.library_id = r.library_id and child.operation_kind = 'web_capture'
             and ( (i.mutation_id = r.mutation_id and i.item_state = 'skipped'
                    and i.result_revision_id is null)
               or (i.mutation_id <> r.mutation_id and i.result_revision_id is not null
                   and exists (select 1 from ops_async_operation o
                     where o.subject_kind = 'content_mutation' and o.subject_id = child.id
                       and o.workspace_id = r.workspace_id and o.library_id = r.library_id
                       and o.parent_async_operation_id = r.async_operation_id)) )
         )",
    )
    .bind(mutation_item_id)
    .bind(mutation_id)
    .fetch_one(&mut **transaction)
    .await
    .context("validate exact web child/aggregate ownership")?;
    anyhow::ensure!(owns_item, "web settlement mutation-item identity changed");
    Ok(WebSettlementAggregate { mutation, item })
}

/// Locks the exact page link for the mutation item. Returns `None` when no page
/// is linked (the caller commits the unlinked no-op).
async fn lock_web_settlement_page_link(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    mutation_item_id: Uuid,
) -> anyhow::Result<Option<(Uuid, Uuid)>> {
    let page_links = sqlx::query_as::<_, (Uuid, Uuid)>(
        "select id, run_id
         from content_web_discovered_page
         where mutation_item_id = $1",
    )
    .bind(mutation_item_id)
    .fetch_all(&mut **transaction)
    .await
    .context("locate exact web page for mutation item")?;
    if page_links.is_empty() {
        return Ok(None);
    }
    anyhow::ensure!(
        page_links.len() == 1,
        "web mutation item is linked to {} pages instead of exactly one",
        page_links.len()
    );
    Ok(Some(page_links[0]))
}

/// Locks the exact web ingest run and proves it still belongs to the mutation's
/// workspace/library and the settled mutation id.
async fn lock_web_settlement_run(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    run_id: Uuid,
    mutation_id: Uuid,
    mutation: &(Uuid, Uuid, String),
) -> anyhow::Result<WebSettlementRunRow> {
    let run = sqlx::query_as::<_, WebSettlementRunRow>(
        "select
            id,
            mutation_id,
            async_operation_id,
            workspace_id,
            library_id,
            mode::text as mode,
            run_state::text as run_state,
            cancel_requested_at
         from content_web_ingest_run
         where id = $1
         for update",
    )
    .bind(run_id)
    .fetch_optional(&mut **transaction)
    .await
    .context("lock exact web ingest run for page settlement")?
    .context("web ingest run disappeared during page settlement")?;
    anyhow::ensure!(run.id == run_id, "web settlement run identity changed");
    anyhow::ensure!(run.mutation_id == mutation_id, "web page belongs to another mutation");
    anyhow::ensure!(run.workspace_id == mutation.0, "web settlement workspace mismatch");
    anyhow::ensure!(run.library_id == mutation.1, "web settlement library mismatch");
    Ok(run)
}

/// Locks the exact materialized web page and proves its document and result
/// revision still match the terminal mutation item.
async fn lock_web_settlement_page_row(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    page_id: Uuid,
    run_id: Uuid,
    item: &(Uuid, Option<Uuid>, Option<Uuid>, String),
) -> anyhow::Result<WebSettlementPageRow> {
    let page = sqlx::query_as::<_, WebSettlementPageRow>(
        "select
            id,
            run_id,
            document_id,
            result_revision_id,
            candidate_state::text as candidate_state
         from content_web_discovered_page
         where id = $1
         for update",
    )
    .bind(page_id)
    .fetch_optional(&mut **transaction)
    .await
    .context("lock exact materialized web page")?
    .context("materialized web page disappeared during settlement")?;
    anyhow::ensure!(page.id == page_id, "web settlement page identity changed");
    anyhow::ensure!(page.run_id == run_id, "web settlement page moved to another run");
    anyhow::ensure!(page.document_id == item.1, "web settlement item document mismatch");
    anyhow::ensure!(
        page.result_revision_id == item.2,
        "web settlement item result revision mismatch"
    );
    Ok(page)
}

/// Reconciles the materialized page's candidate state with the terminal item
/// outcome. A page already in the target state is left untouched; otherwise it
/// is CAS-updated from `materialized`.
async fn settle_web_page_candidate_state(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    page: &WebSettlementPageRow,
    run: &WebSettlementRunRow,
    mutation_item_id: Uuid,
    settled_at: DateTime<Utc>,
    candidate_state: &str,
) -> anyhow::Result<()> {
    anyhow::ensure!(
        page.candidate_state == "materialized" || page.candidate_state == candidate_state,
        "web page has incompatible state {} for terminal item state {}",
        page.candidate_state,
        candidate_state
    );
    if page.candidate_state == candidate_state {
        return Ok(());
    }
    let page_update = sqlx::query(
        "update content_web_discovered_page
         set candidate_state = $2::web_candidate_state,
             updated_at = $3
         where id = $1
           and run_id = $4
           and mutation_item_id = $5
           and candidate_state = 'materialized'",
    )
    .bind(page.id)
    .bind(candidate_state)
    .bind(settled_at)
    .bind(run.id)
    .bind(mutation_item_id)
    .execute(&mut **transaction)
    .await
    .context("settle exact materialized web page")?;
    anyhow::ensure!(page_update.rows_affected() == 1, "web page settlement authority changed");
    Ok(())
}

async fn lock_web_mutation(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    mutation_id: Uuid,
) -> anyhow::Result<(Uuid, Uuid, String)> {
    sqlx::query_as(
        "select workspace_id, library_id, mutation_state::text
         from content_mutation where id = $1 and operation_kind = 'web_capture' for update",
    )
    .bind(mutation_id)
    .fetch_one(&mut **transaction)
    .await
    .context("lock web-run aggregate mutation")
}

async fn discovery_handed_off(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    run: &WebSettlementRunRow,
) -> Result<bool, sqlx::Error> {
    if run.mode == "single_page" {
        return sqlx::query_scalar(
            "select exists(select 1 from content_web_discovered_page
                           where run_id = $1 and mutation_item_id is not null)",
        )
        .bind(run.id)
        .fetch_one(&mut **tx)
        .await;
    }
    if run.run_state != "processing" {
        return Ok(false);
    }
    // A real failure halfway through queueing leaves at least one eligible page.
    sqlx::query_scalar(
        "select not exists (
             select 1 from content_web_discovered_page
             where run_id=$1 and candidate_state in ('discovered', 'eligible')
         ) and exists (
             select 1 from content_web_discovered_page p
             join ops_async_operation o on o.subject_kind='content_web_discovered_page'
                 and o.subject_id=p.id and o.workspace_id=$2 and o.library_id=$3
             join ingest_job j on j.async_operation_id=o.id and j.job_kind='web_materialize_page'
                 and j.workspace_id=o.workspace_id and j.library_id=o.library_id
             where p.run_id=$1
         )",
    )
    .bind(run.id)
    .bind(run.workspace_id)
    .bind(run.library_id)
    .fetch_one(&mut **tx)
    .await
}

/// Discovery and child settlement lock the same mutation before the run.
pub async fn finalize_web_ingest_run(
    postgres: &PgPool,
    observed: &WebIngestRunRow,
    settled_at: DateTime<Utc>,
    failure_code: Option<&str>,
) -> anyhow::Result<bool> {
    let mut tx = postgres.begin().await?;
    let mutation = lock_web_mutation(&mut tx, observed.mutation_id).await?;
    let run =
        lock_web_settlement_run(&mut tx, observed.id, observed.mutation_id, &mutation).await?;
    if terminal_mutation_state(&run.run_state)?.is_some() {
        return Ok(false);
    }
    let failure_code = if failure_code.is_some() && discovery_handed_off(&mut tx, &run).await? {
        None
    } else {
        failure_code
    };
    if failure_code.is_none() && web_run_has_unsettled_pages(&mut tx, &run).await? {
        return Ok(false);
    }
    complete_terminal_web_run(&mut tx, &run, settled_at, failure_code).await?;
    tx.commit().await?;
    Ok(true)
}

async fn complete_terminal_web_run(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    run: &WebSettlementRunRow,
    settled_at: DateTime<Utc>,
    failure: Option<&str>,
) -> anyhow::Result<String> {
    let terminal_state = if run.cancel_requested_at.is_some() {
        WebRunState::Canceled
    } else if failure.is_some() {
        WebRunState::Failed
    } else {
        let counts = get_web_run_counts(&mut **transaction, run.id).await?;
        crate::shared::web::ingest::derive_terminal_run_state(
            &crate::shared::web::ingest::WebRunCounts {
                discovered: counts.discovered,
                eligible: counts.eligible,
                processed: counts.processed,
                queued: counts.queued,
                processing: counts.processing,
                duplicates: counts.duplicates,
                excluded: counts.excluded,
                blocked: counts.blocked,
                failed: counts.failed,
                canceled: counts.canceled,
            },
        )
    };
    let terminal_run_state = terminal_state.as_str();
    let (mutation_state, async_status, default_failure) =
        terminal_run_metadata(terminal_state, &run.mode)?;
    let failure_code = default_failure.map(|default| failure.unwrap_or(default));

    let run_update = sqlx::query(
        "update content_web_ingest_run
         set run_state = $2::web_run_state,
             completed_at = $3,
             failure_code = $4
         where id = $1
           and mutation_id = $5
           and workspace_id = $6
           and library_id = $7
           and run_state = $8::web_run_state",
    )
    .bind(run.id)
    .bind(terminal_run_state)
    .bind(settled_at)
    .bind(failure_code)
    .bind(run.mutation_id)
    .bind(run.workspace_id)
    .bind(run.library_id)
    .bind(&run.run_state)
    .execute(&mut **transaction)
    .await
    .context("complete exact web ingest run")?;
    anyhow::ensure!(run_update.rows_affected() == 1, "web-run settlement authority changed");

    let mutation_update = sqlx::query(
        "update content_mutation
         set mutation_state = $2::content_mutation_state,
             completed_at = $3,
             failure_code = $4,
             conflict_code = null
         where id = $1
           and workspace_id = $5
           and library_id = $6
           and mutation_state in ('accepted', 'running')",
    )
    .bind(run.mutation_id)
    .bind(mutation_state)
    .bind(settled_at)
    .bind(failure_code)
    .bind(run.workspace_id)
    .bind(run.library_id)
    .execute(&mut **transaction)
    .await
    .context("complete web-run aggregate mutation")?;
    anyhow::ensure!(
        mutation_update.rows_affected() == 1,
        "web-run aggregate mutation settlement authority changed"
    );

    let Some(async_operation_id) = run.async_operation_id else {
        return Ok(terminal_run_state.to_string());
    };
    let operation_update = sqlx::query(
        "update ops_async_operation
             set status = $2::ops_async_operation_status,
                 completed_at = $3,
                 failure_code = $4
             where id = $1
               and workspace_id = $5
               and library_id = $6
               and subject_kind = 'content_web_ingest_run'
               and subject_id = $7
               and status in ('accepted', 'processing')",
    )
    .bind(async_operation_id)
    .bind(async_status)
    .bind(settled_at)
    .bind(failure_code)
    .bind(run.workspace_id)
    .bind(run.library_id)
    .bind(run.id)
    .execute(&mut **transaction)
    .await
    .context("complete web-run async operation")?;
    anyhow::ensure!(
        operation_update.rows_affected() == 1,
        "web-run async operation settlement authority changed"
    );
    Ok(terminal_run_state.to_string())
}
