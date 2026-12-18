use chrono::{DateTime, Utc};
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

#[derive(Debug, Clone, FromRow)]
pub struct WebDiscoveredPageRow {
    pub id: Uuid,
    pub run_id: Uuid,
    pub discovered_url: Option<String>,
    pub normalized_url: String,
    pub final_url: Option<String>,
    #[sqlx(rename = "canonical_url")]
    pub preferred_url: Option<String>,
    pub depth: i32,
    pub referrer_candidate_id: Option<Uuid>,
    pub host_classification: String,
    pub candidate_state: String,
    pub classification_reason: Option<String>,
    pub classification_detail: Option<String>,
    pub content_type: Option<String>,
    pub http_status: Option<i32>,
    pub snapshot_storage_key: Option<String>,
    pub discovered_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub document_id: Option<Uuid>,
    pub result_revision_id: Option<Uuid>,
    pub mutation_item_id: Option<Uuid>,
}

#[derive(Debug, Clone)]
pub struct NewWebDiscoveredPage<'a> {
    pub id: Uuid,
    pub run_id: Uuid,
    pub discovered_url: Option<&'a str>,
    pub normalized_url: &'a str,
    pub final_url: Option<&'a str>,
    pub preferred_url: Option<&'a str>,
    pub depth: i32,
    pub referrer_candidate_id: Option<Uuid>,
    pub host_classification: &'a str,
    pub candidate_state: &'a str,
    pub classification_reason: Option<&'a str>,
    pub classification_detail: Option<&'a str>,
    pub content_type: Option<&'a str>,
    pub http_status: Option<i32>,
    pub snapshot_storage_key: Option<&'a str>,
    pub discovered_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
    pub document_id: Option<Uuid>,
    pub result_revision_id: Option<Uuid>,
    pub mutation_item_id: Option<Uuid>,
}

#[derive(Debug, Clone)]
pub struct TransitionWebDiscoveredPage<'a> {
    pub final_url: Option<&'a str>,
    pub preferred_url: Option<&'a str>,
    pub host_classification: Option<&'a str>,
    pub candidate_state: &'a str,
    pub classification_reason: Option<&'a str>,
    pub classification_detail: Option<&'a str>,
    pub content_type: Option<&'a str>,
    pub http_status: Option<i32>,
    pub updated_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone)]
pub struct AssignWebDiscoveredPage<'a> {
    pub final_url: Option<&'a str>,
    pub preferred_url: Option<&'a str>,
    pub host_classification: Option<&'a str>,
    pub candidate_state: &'a str,
    pub classification_reason: Option<&'a str>,
    pub classification_detail: Option<&'a str>,
    pub content_type: Option<&'a str>,
    pub http_status: Option<i32>,
    pub snapshot_storage_key: &'a str,
    pub document_id: Option<Uuid>,
    pub result_revision_id: Option<Uuid>,
    pub mutation_item_id: Option<Uuid>,
    pub updated_at: Option<DateTime<Utc>>,
}

pub async fn create_web_discovered_page(
    postgres: &PgPool,
    input: &NewWebDiscoveredPage<'_>,
) -> Result<Option<WebDiscoveredPageRow>, sqlx::Error> {
    sqlx::query_as::<_, WebDiscoveredPageRow>(
        "insert into content_web_discovered_page (
            id,
            run_id,
            discovered_url,
            normalized_url,
            final_url,
            canonical_url,
            depth,
            referrer_candidate_id,
            host_classification,
            candidate_state,
            classification_reason,
            classification_detail,
            content_type,
            http_status,
            snapshot_storage_key,
            discovered_at,
            updated_at,
            document_id,
            result_revision_id,
            mutation_item_id
        )
         select
            $1,
            $2,
            $3,
            $4,
            $5,
            $6,
            $7,
            $8,
            $9::web_candidate_host_classification,
            $10::web_candidate_state,
            $11,
            $12,
            $13,
            $14,
            $15,
            coalesce($16, now()),
            coalesce($17, now()),
            $18,
            $19,
            $20
         from content_web_ingest_run
         where id = $2 and cancel_requested_at is null
           and mode = 'recursive_crawl' and run_state = 'discovering'
         for share
         returning
            id,
            run_id,
            discovered_url,
            normalized_url,
            final_url,
            canonical_url,
            depth,
            referrer_candidate_id,
            host_classification::text as host_classification,
            candidate_state::text as candidate_state,
            classification_reason,
            classification_detail,
            content_type,
            http_status,
            snapshot_storage_key,
            discovered_at,
            updated_at,
            document_id,
            result_revision_id,
            mutation_item_id",
    )
    .bind(input.id)
    .bind(input.run_id)
    .bind(input.discovered_url)
    .bind(input.normalized_url)
    .bind(input.final_url)
    .bind(input.preferred_url)
    .bind(input.depth)
    .bind(input.referrer_candidate_id)
    .bind(input.host_classification)
    .bind(input.candidate_state)
    .bind(input.classification_reason)
    .bind(input.classification_detail)
    .bind(input.content_type)
    .bind(input.http_status)
    .bind(input.snapshot_storage_key)
    .bind(input.discovered_at)
    .bind(input.updated_at)
    .bind(input.document_id)
    .bind(input.result_revision_id)
    .bind(input.mutation_item_id)
    .fetch_optional(postgres)
    .await
}

pub async fn list_web_discovered_pages(
    postgres: &PgPool,
    run_id: Uuid,
) -> Result<Vec<WebDiscoveredPageRow>, sqlx::Error> {
    sqlx::query_as::<_, WebDiscoveredPageRow>(
        "select
            id,
            run_id,
            discovered_url,
            normalized_url,
            final_url,
            canonical_url,
            depth,
            referrer_candidate_id,
            host_classification::text as host_classification,
            candidate_state::text as candidate_state,
            classification_reason,
            classification_detail,
            content_type,
            http_status,
            snapshot_storage_key,
            discovered_at,
            updated_at,
            document_id,
            result_revision_id,
            mutation_item_id
         from content_web_discovered_page
         where run_id = $1
         order by depth asc, discovered_at asc, id asc",
    )
    .bind(run_id)
    .fetch_all(postgres)
    .await
}

/// Returns only exact mutation-item links whose child content job is already
/// terminal while the page is still waiting in `materialized`. This is the
/// bounded recovery path for a process crash between child publication and the
/// post-publication web callback.
pub async fn list_terminal_materialized_web_page_item_ids(
    postgres: &PgPool,
    run_id: Uuid,
) -> Result<Vec<Uuid>, sqlx::Error> {
    sqlx::query_scalar::<_, Uuid>(
        "select page.mutation_item_id
         from content_web_discovered_page page
         join content_mutation_item item
           on item.id = page.mutation_item_id
         where page.run_id = $1
           and page.candidate_state = 'materialized'
           and item.item_state in ('applied', 'failed', 'skipped')
         order by page.id",
    )
    .bind(run_id)
    .fetch_all(postgres)
    .await
}

pub async fn get_web_discovered_page_by_result_revision_id(
    postgres: &PgPool,
    result_revision_id: Uuid,
) -> Result<Option<WebDiscoveredPageRow>, sqlx::Error> {
    sqlx::query_as::<_, WebDiscoveredPageRow>(
        "select
            id,
            run_id,
            discovered_url,
            normalized_url,
            final_url,
            canonical_url,
            depth,
            referrer_candidate_id,
            host_classification::text as host_classification,
            candidate_state::text as candidate_state,
            classification_reason,
            classification_detail,
            content_type,
            http_status,
            snapshot_storage_key,
            discovered_at,
            updated_at,
            document_id,
            result_revision_id,
            mutation_item_id
         from content_web_discovered_page
         where result_revision_id = $1
         order by updated_at desc, discovered_at desc, id desc
         limit 1",
    )
    .bind(result_revision_id)
    .fetch_optional(postgres)
    .await
}

pub async fn list_web_discovered_pages_by_result_revision_ids(
    postgres: &PgPool,
    result_revision_ids: &[Uuid],
) -> Result<Vec<WebDiscoveredPageRow>, sqlx::Error> {
    if result_revision_ids.is_empty() {
        return Ok(Vec::new());
    }

    sqlx::query_as::<_, WebDiscoveredPageRow>(
        "select distinct on (result_revision_id)
            id,
            run_id,
            discovered_url,
            normalized_url,
            final_url,
            canonical_url,
            depth,
            referrer_candidate_id,
            host_classification::text as host_classification,
            candidate_state::text as candidate_state,
            classification_reason,
            classification_detail,
            content_type,
            http_status,
            snapshot_storage_key,
            discovered_at,
            updated_at,
            document_id,
            result_revision_id,
            mutation_item_id
         from content_web_discovered_page
         where result_revision_id = any($1)
         order by result_revision_id, updated_at desc, discovered_at desc, id desc",
    )
    .bind(result_revision_ids)
    .fetch_all(postgres)
    .await
}

pub async fn get_web_discovered_page_by_id(
    postgres: &PgPool,
    candidate_id: Uuid,
) -> Result<Option<WebDiscoveredPageRow>, sqlx::Error> {
    sqlx::query_as::<_, WebDiscoveredPageRow>(
        "select
            id,
            run_id,
            discovered_url,
            normalized_url,
            final_url,
            canonical_url,
            depth,
            referrer_candidate_id,
            host_classification::text as host_classification,
            candidate_state::text as candidate_state,
            classification_reason,
            classification_detail,
            content_type,
            http_status,
            snapshot_storage_key,
            discovered_at,
            updated_at,
            document_id,
            result_revision_id,
            mutation_item_id
         from content_web_discovered_page
         where id = $1",
    )
    .bind(candidate_id)
    .fetch_optional(postgres)
    .await
}

pub async fn get_web_discovered_page_by_run_and_normalized_url(
    postgres: &PgPool,
    run_id: Uuid,
    normalized_url: &str,
) -> Result<Option<WebDiscoveredPageRow>, sqlx::Error> {
    sqlx::query_as::<_, WebDiscoveredPageRow>(
        "select
            id,
            run_id,
            discovered_url,
            normalized_url,
            final_url,
            canonical_url,
            depth,
            referrer_candidate_id,
            host_classification::text as host_classification,
            candidate_state::text as candidate_state,
            classification_reason,
            classification_detail,
            content_type,
            http_status,
            snapshot_storage_key,
            discovered_at,
            updated_at,
            document_id,
            result_revision_id,
            mutation_item_id
         from content_web_discovered_page
         where run_id = $1
           and normalized_url = $2
         limit 1",
    )
    .bind(run_id)
    .bind(normalized_url)
    .fetch_optional(postgres)
    .await
}

/// A state change must never copy ownership from a stale discovery result.
pub async fn transition_web_discovered_page<'e>(
    postgres: impl sqlx::Executor<'e, Database = sqlx::Postgres>,
    candidate_id: Uuid,
    expected_candidate_state: &str,
    input: &TransitionWebDiscoveredPage<'_>,
) -> Result<Option<WebDiscoveredPageRow>, sqlx::Error> {
    sqlx::query_as::<_, WebDiscoveredPageRow>(
        "update content_web_discovered_page
         set final_url = $2,
             canonical_url = $3,
             host_classification = coalesce($4::web_candidate_host_classification, host_classification),
             candidate_state = $5::web_candidate_state,
             classification_reason = $6,
             classification_detail = $7,
             content_type = $8,
             http_status = $9,
             updated_at = coalesce($10, now())
         where id = $1
           and candidate_state = $11::web_candidate_state
           and candidate_state in ('discovered', 'eligible', 'queued', 'processing')
           and mutation_item_id is null
         returning
            id,
            run_id,
            discovered_url,
            normalized_url,
            final_url,
            canonical_url,
            depth,
            referrer_candidate_id,
            host_classification::text as host_classification,
            candidate_state::text as candidate_state,
            classification_reason,
            classification_detail,
            content_type,
            http_status,
            snapshot_storage_key,
            discovered_at,
            updated_at,
            document_id,
            result_revision_id,
            mutation_item_id",
    )
    .bind(candidate_id)
    .bind(input.final_url)
    .bind(input.preferred_url)
    .bind(input.host_classification)
    .bind(input.candidate_state)
    .bind(input.classification_reason)
    .bind(input.classification_detail)
    .bind(input.content_type)
    .bind(input.http_status)
    .bind(input.updated_at)
    .bind(expected_candidate_state)
    .fetch_optional(postgres)
    .await
}

/// Discovery registers a key once. Materialization may only link that same key.
pub async fn assign_web_discovered_page<'e>(
    postgres: impl sqlx::Executor<'e, Database = sqlx::Postgres>,
    candidate_id: Uuid,
    expected_candidate_state: &str,
    expected_snapshot_storage_key: Option<&str>,
    input: &AssignWebDiscoveredPage<'_>,
) -> Result<Option<WebDiscoveredPageRow>, sqlx::Error> {
    sqlx::query_as::<_, WebDiscoveredPageRow>(
        "update content_web_discovered_page
         set final_url = $2,
             canonical_url = $3,
             host_classification = coalesce($4::web_candidate_host_classification, host_classification),
             candidate_state = $5::web_candidate_state,
             classification_reason = $6,
             classification_detail = $7,
             content_type = $8,
             http_status = $9,
             snapshot_storage_key = $10,
             document_id = $11,
             result_revision_id = $12,
             mutation_item_id = $13,
             updated_at = coalesce($14, now())
         where id = $1
           and candidate_state = $15::web_candidate_state
           and candidate_state in ('discovered', 'eligible', 'processing')
           and snapshot_storage_key is not distinct from $16
           and (snapshot_storage_key is null or snapshot_storage_key = $10)
           and mutation_item_id is null
         returning
            id,
            run_id,
            discovered_url,
            normalized_url,
            final_url,
            canonical_url,
            depth,
            referrer_candidate_id,
            host_classification::text as host_classification,
            candidate_state::text as candidate_state,
            classification_reason,
            classification_detail,
            content_type,
            http_status,
            snapshot_storage_key,
            discovered_at,
            updated_at,
            document_id,
            result_revision_id,
            mutation_item_id",
    )
    .bind(candidate_id)
    .bind(input.final_url)
    .bind(input.preferred_url)
    .bind(input.host_classification)
    .bind(input.candidate_state)
    .bind(input.classification_reason)
    .bind(input.classification_detail)
    .bind(input.content_type)
    .bind(input.http_status)
    .bind(input.snapshot_storage_key)
    .bind(input.document_id)
    .bind(input.result_revision_id)
    .bind(input.mutation_item_id)
    .bind(input.updated_at)
    .bind(expected_candidate_state)
    .bind(expected_snapshot_storage_key)
    .fetch_optional(postgres)
    .await
}
