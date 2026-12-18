//! Global vector inventory and the latest successful cleanup across libraries.
use sqlx::PgPool;

use crate::{
    infra::postgres::pg_search_store::read_vector_inventory,
    services::maintenance::{
        lease::MaintenanceClass,
        vector_lifecycle_metrics::{
            GcBacklogObservation, GcErrorCode, InventorySnapshot, LifecycleCategory,
            PhysicalShardObservation, VectorInventoryObservation, VectorKind,
        },
    },
};

/// Probe the whole installation once and build the bounded global inventory
/// snapshot.
///
/// # Errors
/// Returns a [`GcErrorCode`] from the contract's bounded `error.code` domain;
/// the underlying error is logged here, never emitted as a label.
pub(crate) async fn sample_global_inventory(
    pool: &PgPool,
) -> Result<InventorySnapshot, GcErrorCode> {
    let inventory = read_vector_inventory(pool, None).await.map_err(|error| {
        tracing::warn!(?error, "vector-lifecycle inventory probe failed; sample skipped");
        GcErrorCode::CatalogLookup
    })?;

    let gc_last_success_unix_seconds =
        read_gc_last_success_unix_seconds(pool).await.map_err(|error| {
            tracing::warn!(?error, "vector-lifecycle last-success read failed; sample omitted");
            GcErrorCode::Postgres
        })?;

    let vector_inventory = inventory
        .lifecycle_rows
        .into_iter()
        .map(|row| VectorInventoryObservation {
            vector_kind: VectorKind::Chunk,
            dimensions: u32::try_from(row.dimensions).unwrap_or(u32::MAX),
            lifecycle_category: LifecycleCategory::from_tag(row.lifecycle_category),
            vector_rows: u64::try_from(row.vector_rows).unwrap_or(0),
            logical_embedding_value_bytes: u64::try_from(row.logical_embedding_value_bytes)
                .unwrap_or(0),
        })
        .collect();
    let physical_shards = inventory
        .physical_shards
        .into_iter()
        .map(|shard| PhysicalShardObservation {
            vector_kind: if shard.vector_kind == "entity" {
                VectorKind::Entity
            } else {
                VectorKind::Chunk
            },
            dimensions: u32::try_from(shard.dimensions).unwrap_or(u32::MAX),
            physical_shard_bytes: u64::try_from(shard.physical_shard_bytes).unwrap_or(0),
        })
        .collect();

    Ok(InventorySnapshot {
        sampled_at_unix_seconds: unix_now_seconds(),
        vector_inventory,
        physical_shards,
        backlog: Some(GcBacklogObservation {
            vectors: u64::try_from(inventory.backlog_vectors).unwrap_or(0),
            oldest_age_seconds: inventory.backlog_oldest_age_seconds,
        }),
        gc_last_success_unix_seconds,
    })
}

/// `last_completed_at` also advances on deferral, even before the first success.
async fn read_gc_last_success_unix_seconds(pool: &PgPool) -> Result<Option<f64>, sqlx::Error> {
    sqlx::query_scalar(
        "select extract(epoch from max(last_success_at))::double precision
         from maintenance_job_run
         where class = $1
           and scope_kind = 'library'",
    )
    .bind(MaintenanceClass::GcSupersededVectors.as_str())
    .fetch_one(pool)
    .await
}

fn unix_now_seconds() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |elapsed| elapsed.as_secs_f64())
}
