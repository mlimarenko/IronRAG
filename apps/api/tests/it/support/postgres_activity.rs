use std::time::Duration;

use anyhow::{Context, Result};
use sqlx::{Connection, PgConnection, PgPool};

const BACKEND_LOCK_WAIT_TIMEOUT: Duration = Duration::from_secs(5);

pub(crate) async fn single_connection_pool(pool: &PgPool) -> Result<PgPool, sqlx::Error> {
    sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(BACKEND_LOCK_WAIT_TIMEOUT)
        .connect_with((*pool.connect_options()).clone())
        .await
}

pub(crate) async fn wait_for_blocked_query(
    pool: &PgPool,
    blocker: i32,
    query_fragment: &str,
) -> Result<i32> {
    // The reader, importer, staged file and admission can hold all four pool slots.
    let mut observer = PgConnection::connect_with(&pool.connect_options()).await?;
    tokio::time::timeout(BACKEND_LOCK_WAIT_TIMEOUT, async {
        loop {
            if let Some(pid) = sqlx::query_scalar::<_, i32>(
                "select pid from pg_stat_activity where datname = current_database()
                 and $1 = any(pg_blocking_pids(pid)) and position($2 in query) > 0",
            )
            .bind(blocker)
            .bind(query_fragment)
            .fetch_optional(&mut observer)
            .await?
            {
                return Ok(pid);
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .with_context(|| format!("no query containing {query_fragment:?} blocked behind {blocker}"))?
}

pub(crate) async fn wait_for_backend_lock(
    pool: &PgPool,
    pid: i32,
    query_fragment: &str,
) -> Result<()> {
    tokio::time::timeout(BACKEND_LOCK_WAIT_TIMEOUT, async {
        loop {
            let activity = sqlx::query_as::<_, (Option<String>, String)>(
                "select wait_event_type, query
                 from pg_stat_activity
                 where pid = $1",
            )
            .bind(pid)
            .fetch_optional(pool)
            .await?;
            if activity.as_ref().is_some_and(|(wait_event_type, query)| {
                wait_event_type.as_deref() == Some("Lock") && query.contains(query_fragment)
            }) {
                return Ok::<_, sqlx::Error>(());
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .with_context(|| {
        format!("backend {pid} did not block in expected query fragment {query_fragment:?}")
    })??;
    Ok(())
}
