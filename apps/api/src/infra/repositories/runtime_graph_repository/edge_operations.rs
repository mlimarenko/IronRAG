use sqlx::{Executor, PgPool, Postgres};
use uuid::Uuid;

use super::query_fragments::{runtime_graph_edge_columns, runtime_graph_rows_by_identity_keys};
use super::types::{RuntimeGraphEdgeAdjacencyRow, RuntimeGraphEdgeRow};

/// Upserts one active runtime graph edge.
///
/// # Errors
/// Returns any `SQLx` error raised while inserting or updating the graph edge.
pub async fn upsert_runtime_graph_edge(
    pool: &PgPool,
    input: RuntimeGraphEdgeInput<'_>,
) -> Result<RuntimeGraphEdgeRow, sqlx::Error> {
    bulk_upsert_runtime_graph_edges_with_executor(pool, vec![input])
        .await?
        .pop()
        .ok_or(sqlx::Error::RowNotFound)
}

/// Values required to upsert one active runtime graph edge.
///
/// The named payload keeps the edge's two endpoint ids and its identity fields
/// from being passed positionally next to the projection and support counters.
pub struct RuntimeGraphEdgeInput<'a> {
    pub library_id: Uuid,
    pub from_node_id: Uuid,
    pub to_node_id: Uuid,
    pub relation_type: &'a str,
    pub identity_key: &'a str,
    pub summary: Option<&'a str>,
    pub weight: Option<f64>,
    pub support_count: i32,
    pub metadata_json: serde_json::Value,
    pub projection_version: i64,
}

/// The caller folds repeated keys before the write: PostgreSQL cannot update
/// the same row twice in one statement. Match returned edges by key, not order.
pub(crate) async fn bulk_upsert_runtime_graph_edges_with_executor<'e, E>(
    executor: E,
    inputs: Vec<RuntimeGraphEdgeInput<'_>>,
) -> Result<Vec<RuntimeGraphEdgeRow>, sqlx::Error>
where
    E: Executor<'e, Database = Postgres>,
{
    let Some(first) = inputs.first() else {
        return Ok(Vec::new());
    };
    let library_id = first.library_id;
    let projection_version = first.projection_version;
    if inputs
        .iter()
        .any(|row| row.library_id != library_id || row.projection_version != projection_version)
    {
        return Err(sqlx::Error::InvalidArgument("mixed graph edge scopes".into()));
    }
    let ids: Vec<_> = (0..inputs.len()).map(|_| Uuid::now_v7()).collect();
    let from_node_ids: Vec<_> = inputs.iter().map(|row| row.from_node_id).collect();
    let to_node_ids: Vec<_> = inputs.iter().map(|row| row.to_node_id).collect();
    let relation_types: Vec<_> = inputs.iter().map(|row| row.relation_type).collect();
    let identity_keys: Vec<_> = inputs.iter().map(|row| row.identity_key).collect();
    let summaries: Vec<_> = inputs.iter().map(|row| row.summary).collect();
    let weights: Vec<_> = inputs.iter().map(|row| row.weight).collect();
    let supports: Vec<_> = inputs.iter().map(|row| row.support_count).collect();
    let metadata: Vec<_> = inputs.into_iter().map(|row| row.metadata_json).collect();

    sqlx::query_as::<_, RuntimeGraphEdgeRow>(concat!(
        "insert into runtime_graph_edge (
            id, library_id, from_node_id, to_node_id, relation_type, \u{63}anonical_key, summary,
            weight, support_count, metadata_json, projection_version
         )
         select
            t.id, $1::uuid, t.from_node_id, t.to_node_id, t.relation_type, t.\u{63}anonical_key,
            t.summary, t.weight, t.support_count, t.metadata_json, $2::bigint
         from unnest(
            $3::uuid[], $4::uuid[], $5::uuid[], $6::text[], $7::text[], $8::text[],
            $9::double precision[], $10::int[], $11::jsonb[]
         ) as t(id, from_node_id, to_node_id, relation_type, \u{63}anonical_key, summary, weight,
            support_count, metadata_json)
         on conflict (library_id, \u{63}anonical_key, projection_version) do update
         set from_node_id = excluded.from_node_id,
             to_node_id = excluded.to_node_id,
             relation_type = excluded.relation_type,
             summary = excluded.summary,
             weight = excluded.weight,
             support_count = excluded.support_count,
             metadata_json = excluded.metadata_json,
             updated_at = now()
         returning ",
        runtime_graph_edge_columns!()
    ))
    .bind(library_id)
    .bind(projection_version)
    .bind(&ids)
    .bind(&from_node_ids)
    .bind(&to_node_ids)
    .bind(&relation_types)
    .bind(&identity_keys)
    .bind(&summaries)
    .bind(&weights)
    .bind(&supports)
    .bind(&metadata)
    .fetch_all(executor)
    .await
}

pub(crate) async fn list_runtime_graph_edges_by_identity_keys_with_executor<'e, E>(
    executor: E,
    library_id: Uuid,
    identity_keys: &[&str],
    projection_version: i64,
) -> Result<Vec<RuntimeGraphEdgeRow>, sqlx::Error>
where
    E: Executor<'e, Database = Postgres>,
{
    if identity_keys.is_empty() {
        return Ok(Vec::new());
    }
    sqlx::query_as::<_, RuntimeGraphEdgeRow>(runtime_graph_rows_by_identity_keys!(
        "runtime_graph_edge",
        runtime_graph_edge_columns!()
    ))
    .bind(library_id)
    .bind(projection_version)
    .bind(identity_keys)
    .fetch_all(executor)
    .await
}

/// Loads one active runtime graph edge by id.
///
/// # Errors
/// Returns any `SQLx` error raised while querying the graph edge.
pub async fn get_runtime_graph_edge_by_id(
    pool: &PgPool,
    library_id: Uuid,
    id: Uuid,
) -> Result<Option<RuntimeGraphEdgeRow>, sqlx::Error> {
    sqlx::query_as::<_, RuntimeGraphEdgeRow>(concat!(
        "select ",
        runtime_graph_edge_columns!(),
        "
         from runtime_graph_edge
         where library_id = $1 and id = $2"
    ))
    .bind(library_id)
    .bind(id)
    .fetch_optional(pool)
    .await
}

/// Lists active runtime graph edges for one projection version.
///
/// # Errors
/// Returns any `SQLx` error raised while querying the graph edges.
pub async fn list_runtime_graph_edges_by_library(
    pool: &PgPool,
    library_id: Uuid,
    projection_version: i64,
) -> Result<Vec<RuntimeGraphEdgeRow>, sqlx::Error> {
    sqlx::query_as::<_, RuntimeGraphEdgeRow>(concat!(
        "select ",
        runtime_graph_edge_columns!(),
        "
         from runtime_graph_edge
         where library_id = $1 and projection_version = $2
         order by relation_type asc, created_at asc, id asc"
    ))
    .bind(library_id)
    .bind(projection_version)
    .fetch_all(pool)
    .await
}

/// Lists `(from, to, support_count)` triples for every edge — the lean
/// projection consumed by community detection / label propagation. Skips
/// heavy text columns (`summary`, `relation_type`, `identity_key`,
/// `metadata_json`) and `ORDER BY` because label propagation produces its
/// own deterministic node ordering. Cuts the in-RAM Vec from KB-scale edge
/// payloads to the adjacency fields required by the algorithm.
///
/// # Errors
/// Returns any `SQLx` error raised while querying edges.
#[tracing::instrument(skip(pool), fields(library_id = %library_id, projection_version))]
pub async fn list_runtime_graph_edges_adjacency_by_library(
    pool: &PgPool,
    library_id: Uuid,
    projection_version: i64,
) -> Result<Vec<RuntimeGraphEdgeAdjacencyRow>, sqlx::Error> {
    sqlx::query_as::<_, RuntimeGraphEdgeAdjacencyRow>(
        "select from_node_id, to_node_id, support_count
         from runtime_graph_edge
         where library_id = $1 and projection_version = $2",
    )
    .bind(library_id)
    .bind(projection_version)
    .fetch_all(pool)
    .await
}

/// Pre-resolved edge row for staged whole-library graph rebuild bulk inserts.
///
/// Endpoints (`from_node_id`, `to_node_id`) reference the UUIDs already
/// assigned by the in-memory staging buffer, so edges insert in batches
/// without `ON CONFLICT` or `RETURNING`.
#[derive(Debug, Clone)]
pub struct RuntimeGraphStagedEdgeInsert {
    pub id: Uuid,
    pub from_node_id: Uuid,
    pub to_node_id: Uuid,
    pub relation_type: String,
    pub identity_key: String,
    pub summary: Option<String>,
    pub weight: Option<f64>,
    pub support_count: i32,
    pub metadata_json: serde_json::Value,
}

/// Inserts pre-deduplicated staged edges into a fresh projection version.
///
/// Callers must pass unique `identity_key` values for `(library_id,
/// projection_version)` after flushing the referenced endpoint nodes.
///
/// # Errors
/// Returns any `SQLx` error raised while inserting the staged graph edges.
pub async fn bulk_insert_runtime_graph_edges_with_ids_with_executor<'e, E>(
    executor: E,
    library_id: Uuid,
    projection_version: i64,
    inputs: &[RuntimeGraphStagedEdgeInsert],
) -> Result<u64, sqlx::Error>
where
    E: Executor<'e, Database = Postgres>,
{
    if inputs.is_empty() {
        return Ok(0);
    }
    let ids: Vec<Uuid> = inputs.iter().map(|i| i.id).collect();
    let from_node_ids: Vec<Uuid> = inputs.iter().map(|i| i.from_node_id).collect();
    let to_node_ids: Vec<Uuid> = inputs.iter().map(|i| i.to_node_id).collect();
    let relation_types: Vec<&str> = inputs.iter().map(|i| i.relation_type.as_str()).collect();
    let identity_keys: Vec<&str> = inputs.iter().map(|i| i.identity_key.as_str()).collect();
    let summaries: Vec<Option<&str>> = inputs.iter().map(|i| i.summary.as_deref()).collect();
    let weights: Vec<Option<f64>> = inputs.iter().map(|i| i.weight).collect();
    let supports: Vec<i32> = inputs.iter().map(|i| i.support_count).collect();
    let metadatas: Vec<serde_json::Value> =
        inputs.iter().map(|i| i.metadata_json.clone()).collect();

    let result = sqlx::query(
        "insert into runtime_graph_edge (
            id, library_id, from_node_id, to_node_id, relation_type, \u{63}anonical_key, summary,
            weight, support_count, metadata_json, projection_version
         )
         select
            t.id, $1::uuid, t.from_node_id, t.to_node_id, t.relation_type, t.\u{63}anonical_key,
            t.summary, t.weight, t.support_count, t.metadata_json, $2::bigint
         from unnest(
            $3::uuid[], $4::uuid[], $5::uuid[], $6::text[], $7::text[], $8::text[],
            $9::double precision[], $10::int[], $11::jsonb[]
         ) as t(
            id, from_node_id, to_node_id, relation_type, \u{63}anonical_key, summary, weight,
            support_count, metadata_json
         )",
    )
    .bind(library_id)
    .bind(projection_version)
    .bind(&ids)
    .bind(&from_node_ids)
    .bind(&to_node_ids)
    .bind(&relation_types)
    .bind(&identity_keys)
    .bind(&summaries)
    .bind(&weights)
    .bind(&supports)
    .bind(&metadatas)
    .execute(executor)
    .await?;

    Ok(result.rows_affected())
}
