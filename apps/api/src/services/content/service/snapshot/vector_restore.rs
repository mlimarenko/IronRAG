use super::*;

/// Preflight created every declared shard. Retry only the contended batch
/// inside a savepoint; a conflicting logical identity still fails the restore.
pub(super) async fn insert_pg_vector_rows_bulk(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    relation_name: &str,
    rows: Vec<serde_json::Value>,
) -> anyhow::Result<()> {
    let dim = parse_per_dim_vector_collection_dim(relation_name)
        .ok_or_else(|| anyhow!("invalid vector relation `{relation_name}`"))?;
    let count = rows.len();
    let payload = serde_json::Value::Array(rows);
    for attempt in 1..=RESTORE_SAVEPOINT_MAX_ATTEMPTS {
        let mut savepoint = tx.begin().await.context("open vector-shard write savepoint")?;
        match insert_pg_vector_rows_bulk_once(&mut savepoint, relation_name, dim, count, &payload)
            .await
        {
            Ok(()) => {
                savepoint.commit().await.context("release vector-shard write savepoint")?;
                return Ok(());
            }
            Err(error) => {
                // Roll the savepoint back so the outer transaction stays usable,
                // then decide whether the failure is transient.
                savepoint.rollback().await.context("roll back vector-shard write savepoint")?;
                let retryable = error
                    .downcast_ref::<sqlx::Error>()
                    .is_some_and(pg_error_is_retryable_restore_contention);
                if retryable && attempt < RESTORE_SAVEPOINT_MAX_ATTEMPTS {
                    tracing::warn!(
                        relation = %relation_name,
                        attempt,
                        max_attempts = RESTORE_SAVEPOINT_MAX_ATTEMPTS,
                        "vector-shard write hit transient contention; retrying after savepoint rollback",
                    );
                    tokio::time::sleep(RESTORE_SAVEPOINT_BACKOFF_BASE * attempt).await;
                    continue;
                }
                return Err(error);
            }
        }
    }
    unreachable!("vector-shard write retry loop exits via return")
}

const RESTORE_VECTOR_MANIFEST_UPSERT_SQL: &str =
    "RETURNING library_id, dimensions, vector_kind, embedding_model_key
     ), lanes AS MATERIALIZED (
        SELECT DISTINCT library_id, dimensions, vector_kind, embedding_model_key
        FROM inserted
     )
     INSERT INTO knowledge_vector_relation_manifest (
         library_id, dim, vector_kind, embedding_model_key, relation_name,
         is_default, row_count, promoted
     )
     SELECT library_id, dimensions, vector_kind, embedding_model_key,
         $2, true, 0, false
     FROM lanes
     ON CONFLICT (library_id, dim, vector_kind, embedding_model_key)
     DO UPDATE SET relation_name = excluded.relation_name,
                   is_default = true,
                   promoted = false";

/// One attempt of the vector-shard write, executed inside a savepoint by
/// [`insert_pg_vector_rows_bulk`]. Surfaces the raw `sqlx::Error` (wrapped by
/// `anyhow`) so the caller can classify deadlock/contention via
/// [`pg_error_is_retryable_restore_contention`].
pub(super) async fn insert_pg_vector_rows_bulk_once(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    relation_name: &str,
    dim: u64,
    count: usize,
    payload: &serde_json::Value,
) -> anyhow::Result<()> {
    let relation = quote_pg_identifier(relation_name)?;
    let storage = PgVectorStorage::for_dim(dim);
    let cast_type = storage.cast_type();
    if is_per_dim_chunk_vector_collection_name(relation_name) {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "WITH rows AS MATERIALIZED (
                SELECT DISTINCT ON (key)
                    key, vector_id, workspace_id, library_id, chunk_id, revision_id,
                    embedding_model_key, vector_kind, dimensions, embedding,
                    freshness_generation, created_at, occurred_at, occurred_until
                FROM jsonb_to_recordset($1) AS row(
                    key text, vector_id uuid, workspace_id uuid, library_id uuid,
                    chunk_id uuid, revision_id uuid, embedding_model_key text,
                    vector_kind text, dimensions integer, embedding text,
                    freshness_generation bigint, created_at timestamptz,
                    occurred_at timestamptz, occurred_until timestamptz
                )
                ORDER BY key, freshness_generation DESC NULLS LAST, created_at DESC NULLS LAST
             ), inserted AS (
                INSERT INTO {relation} (
                    key, vector_id, workspace_id, library_id, chunk_id, revision_id,
                    embedding_model_key, vector_kind, dimensions, embedding,
                    freshness_generation, created_at, occurred_at, occurred_until
                )
                SELECT key, vector_id, workspace_id, library_id, chunk_id, revision_id,
                    embedding_model_key, vector_kind, dimensions, embedding::{cast_type},
                    freshness_generation, created_at, occurred_at, occurred_until
                FROM rows
                {PG_VECTOR_RESTORE_KEY_REPLAY_CONFLICT}
                {RESTORE_VECTOR_MANIFEST_UPSERT_SQL}
             "
        )))
        .bind(payload)
        .bind(relation_name)
        .execute(&mut **tx)
        .await
        .with_context(|| format!("bulk insert {count} chunk vectors into {relation_name}"))?;
    } else {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "WITH rows AS MATERIALIZED (
                SELECT DISTINCT ON (key)
                    key, vector_id, workspace_id, library_id, entity_id,
                    embedding_model_key, vector_kind, dimensions, embedding,
                    freshness_generation, created_at
                FROM jsonb_to_recordset($1) AS row(
                    key text, vector_id uuid, workspace_id uuid, library_id uuid,
                    entity_id uuid, embedding_model_key text, vector_kind text,
                    dimensions integer, embedding text, freshness_generation bigint,
                    created_at timestamptz
                )
                ORDER BY key, freshness_generation DESC NULLS LAST, created_at DESC NULLS LAST
             ), inserted AS (
                INSERT INTO {relation} (
                    key, vector_id, workspace_id, library_id, entity_id,
                    embedding_model_key, vector_kind, dimensions, embedding,
                    freshness_generation, created_at
                )
                SELECT key, vector_id, workspace_id, library_id, entity_id,
                    embedding_model_key, vector_kind, dimensions, embedding::{cast_type},
                    freshness_generation, created_at
                FROM rows
                {PG_VECTOR_RESTORE_KEY_REPLAY_CONFLICT}
                {RESTORE_VECTOR_MANIFEST_UPSERT_SQL}
             "
        )))
        .bind(payload)
        .bind(relation_name)
        .execute(&mut **tx)
        .await
        .with_context(|| format!("bulk insert {count} entity vectors into {relation_name}"))?;
    }
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE knowledge_vector_relation_manifest m
         SET row_count = (
            SELECT count(*)::bigint
            FROM {relation} v
            WHERE v.library_id = m.library_id
              AND v.dimensions = m.dim
              AND v.vector_kind = m.vector_kind
              AND v.embedding_model_key = m.embedding_model_key
         )
         WHERE m.relation_name = $1"
    )))
    .bind(relation_name)
    .execute(&mut **tx)
    .await
    .with_context(|| format!("refresh vector manifest row counts for {relation_name}"))?;
    Ok(())
}

pub(super) fn checked_vector_dim_i32(dim: u64) -> anyhow::Result<i32> {
    anyhow::ensure!(dim > 0, "vector dimension must be positive");
    i32::try_from(dim).context("vector dimension overflowed i32")
}
