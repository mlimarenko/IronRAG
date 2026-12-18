use sqlx::{Executor, PgPool, Postgres};
use uuid::Uuid;

use super::types::RuntimeGraphFilteredArtifactRow;

/// Values required to persist one filtered runtime graph artifact.
///
/// The named payload keeps callers from passing the optional identifiers
/// (ingestion run, revision, source/target node key, relation type) positionally.
pub struct RuntimeGraphFilteredArtifactInput<'a> {
    pub library_id: Uuid,
    pub ingestion_run_id: Option<Uuid>,
    pub revision_id: Option<Uuid>,
    pub target_kind: &'a str,
    pub candidate_key: &'a str,
    pub source_node_key: Option<&'a str>,
    pub target_node_key: Option<&'a str>,
    pub relation_type: Option<&'a str>,
    pub filter_reason: &'a str,
    pub summary: Option<&'a str>,
    pub metadata_json: serde_json::Value,
}

/// Persists one filtered graph artifact for later diagnostics.
///
/// # Errors
/// Returns any `SQLx` error raised while inserting the filtered artifact row.
pub async fn create_runtime_graph_filtered_artifact(
    pool: &PgPool,
    input: RuntimeGraphFilteredArtifactInput<'_>,
) -> Result<RuntimeGraphFilteredArtifactRow, sqlx::Error> {
    create_runtime_graph_filtered_artifact_with_executor(pool, input).await
}

pub async fn create_runtime_graph_filtered_artifact_with_executor<'e, E>(
    executor: E,
    input: RuntimeGraphFilteredArtifactInput<'_>,
) -> Result<RuntimeGraphFilteredArtifactRow, sqlx::Error>
where
    E: Executor<'e, Database = Postgres>,
{
    sqlx::query_as::<_, RuntimeGraphFilteredArtifactRow>(
        "insert into runtime_graph_filtered_artifact (
            id, library_id, ingestion_run_id, revision_id, target_kind, candidate_key,
            source_node_key, target_node_key, relation_type, filter_reason, summary, metadata_json
         ) values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)
         returning id, library_id, ingestion_run_id, revision_id, target_kind, candidate_key,
            source_node_key, target_node_key, relation_type, filter_reason, summary, metadata_json, created_at",
    )
    .bind(Uuid::now_v7())
    .bind(input.library_id)
    .bind(input.ingestion_run_id)
    .bind(input.revision_id)
    .bind(input.target_kind)
    .bind(input.candidate_key)
    .bind(input.source_node_key)
    .bind(input.target_node_key)
    .bind(input.relation_type)
    .bind(input.filter_reason)
    .bind(input.summary)
    .bind(input.metadata_json)
    .fetch_one(executor)
    .await
}

/// Owned payload for batched `runtime_graph_filtered_artifact` diagnostics.
#[derive(Debug, Clone)]
pub struct RuntimeGraphFilteredArtifactOwnedInput {
    pub ingestion_run_id: Option<Uuid>,
    pub revision_id: Option<Uuid>,
    pub target_kind: String,
    pub candidate_key: String,
    pub source_node_key: Option<String>,
    pub target_node_key: Option<String>,
    pub relation_type: Option<String>,
    pub filter_reason: String,
    pub summary: Option<String>,
    pub metadata_json: serde_json::Value,
}

/// Bulk-inserts filtered graph artifacts for one library without `RETURNING`.
///
/// # Errors
/// Returns any `SQLx` error raised while inserting the batch of filtered artifacts.
pub async fn bulk_create_runtime_graph_filtered_artifacts_with_executor<'e, E>(
    executor: E,
    library_id: Uuid,
    inputs: &[RuntimeGraphFilteredArtifactOwnedInput],
) -> Result<u64, sqlx::Error>
where
    E: Executor<'e, Database = Postgres>,
{
    if inputs.is_empty() {
        return Ok(0);
    }
    let ids: Vec<Uuid> = (0..inputs.len()).map(|_| Uuid::now_v7()).collect();
    let ingestion_run_ids: Vec<Option<Uuid>> = inputs.iter().map(|i| i.ingestion_run_id).collect();
    let revision_ids: Vec<Option<Uuid>> = inputs.iter().map(|i| i.revision_id).collect();
    let target_kinds: Vec<&str> = inputs.iter().map(|i| i.target_kind.as_str()).collect();
    let candidate_keys: Vec<&str> = inputs.iter().map(|i| i.candidate_key.as_str()).collect();
    let source_node_keys: Vec<Option<&str>> =
        inputs.iter().map(|i| i.source_node_key.as_deref()).collect();
    let target_node_keys: Vec<Option<&str>> =
        inputs.iter().map(|i| i.target_node_key.as_deref()).collect();
    let relation_types: Vec<Option<&str>> =
        inputs.iter().map(|i| i.relation_type.as_deref()).collect();
    let filter_reasons: Vec<&str> = inputs.iter().map(|i| i.filter_reason.as_str()).collect();
    let summaries: Vec<Option<&str>> = inputs.iter().map(|i| i.summary.as_deref()).collect();
    let metadatas: Vec<serde_json::Value> =
        inputs.iter().map(|i| i.metadata_json.clone()).collect();

    let result = sqlx::query(
        "insert into runtime_graph_filtered_artifact (
            id, library_id, ingestion_run_id, revision_id, target_kind, candidate_key,
            source_node_key, target_node_key, relation_type, filter_reason, summary, metadata_json
         )
         select
            t.id, $1::uuid, t.ingestion_run_id, t.revision_id, t.target_kind, t.candidate_key,
            t.source_node_key, t.target_node_key, t.relation_type, t.filter_reason, t.summary,
            t.metadata_json
         from unnest(
            $2::uuid[], $3::uuid[], $4::uuid[], $5::text[], $6::text[], $7::text[],
            $8::text[], $9::text[], $10::text[], $11::text[], $12::jsonb[]
         ) as t(
            id, ingestion_run_id, revision_id, target_kind, candidate_key, source_node_key,
            target_node_key, relation_type, filter_reason, summary, metadata_json
         )",
    )
    .bind(library_id)
    .bind(&ids)
    .bind(&ingestion_run_ids)
    .bind(&revision_ids)
    .bind(&target_kinds)
    .bind(&candidate_keys)
    .bind(&source_node_keys)
    .bind(&target_node_keys)
    .bind(&relation_types)
    .bind(&filter_reasons)
    .bind(&summaries)
    .bind(&metadatas)
    .execute(executor)
    .await?;

    Ok(result.rows_affected())
}
