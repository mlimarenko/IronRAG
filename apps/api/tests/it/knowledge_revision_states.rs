//! PostgreSQL coverage for the clean-v1 baseline knowledge revision states.

use crate::temp_postgres_database::TempPostgresDatabase;

use anyhow::{Context, Result};
use ironrag_backend::app::config::Settings;
use sqlx::postgres::PgPoolOptions;

#[tokio::test]
#[ignore = "requires local postgres service"]
async fn baseline_enforces_authoritative_knowledge_revision_projection_states() -> Result<()> {
    let settings = Settings::from_env().context("load baseline migration settings")?;
    let temp_database =
        TempPostgresDatabase::create_empty(&settings.database_url, "knowledge_revision_states")
            .await?;

    let baseline_pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(&temp_database.database_url)
        .await
        .context("connect baseline migration database")?;
    let result = async {
        sqlx::raw_sql(include_str!("../../migrations/0001_init.sql"))
            .execute(&baseline_pool)
            .await
            .context("apply clean-v1 baseline")?;
        for (text_state, vector_state, graph_state) in [
            ("ready", "ready", "ready"),
            ("accepted", "vector_ready", "ready"),
            ("accepted", "ready", "graph_ready"),
        ] {
            let statement = format!(
                "insert into knowledge_revision (
                    revision_id, workspace_id, library_id, document_id, revision_number,
                    revision_state, revision_kind, mime_type, checksum, byte_size,
                    text_state, vector_state, graph_state, created_at
                 ) values (
                    gen_random_uuid(), gen_random_uuid(), gen_random_uuid(), gen_random_uuid(), 1,
                    'ready', 'upload', 'text/plain', md5(gen_random_uuid()::text), 0,
                    '{text_state}', '{vector_state}', '{graph_state}', now()
                 )"
            );
            let rejected =
                sqlx::query(sqlx::AssertSqlSafe(statement)).execute(&baseline_pool).await;
            assert!(
                rejected.is_err(),
                "baseline must reject non-authoritative projection states: \
                 text={text_state}, vector={vector_state}, graph={graph_state}"
            );
        }
        Ok::<(), anyhow::Error>(())
    }
    .await;

    baseline_pool.close().await;
    temp_database.drop().await?;
    result
}
