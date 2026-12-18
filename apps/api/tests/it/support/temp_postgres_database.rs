use anyhow::{Context, Result};
use sqlx::{Connection, PgConnection, PgPool, postgres::PgPoolOptions};
use uuid::Uuid;

use super::database_url::database_url_with_name;
use crate::infra::persistence::run_postgres_migrations;

pub(crate) struct TempPostgresDatabase {
    name: String,
    admin_url: String,
    pub(crate) database_url: String,
    cleaned: bool,
}

impl TempPostgresDatabase {
    pub(crate) const DEFAULT_POOL_LIMIT: u32 = 4;

    pub(crate) async fn create(
        base_database_url: &str,
        database_name_prefix: &str,
    ) -> Result<Self> {
        let template = match std::env::var("IRONRAG_TEST_DATABASE_TEMPLATE") {
            Ok(name) => name,
            Err(std::env::VarError::NotPresent) => {
                return Self::create_empty(base_database_url, database_name_prefix).await;
            }
            Err(error) => return Err(error.into()),
        };
        Self::create_from(base_database_url, database_name_prefix, &template).await
    }

    /// Schema transitions, first boot and extension installation need an unmigrated database.
    pub(crate) async fn create_empty(
        base_database_url: &str,
        database_name_prefix: &str,
    ) -> Result<Self> {
        Self::create_from(base_database_url, database_name_prefix, "template1").await
    }

    async fn create_from(
        base_database_url: &str,
        database_name_prefix: &str,
        template: &str,
    ) -> Result<Self> {
        let admin_url = database_url_with_name(base_database_url, "postgres")?;
        for identifier in [database_name_prefix, template] {
            anyhow::ensure!(
                !identifier.is_empty()
                    && identifier.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'),
                "invalid test database identifier"
            );
        }
        anyhow::ensure!(template.len() <= 63, "test database template name is too long");
        // Keep the entire UUID within PostgreSQL's 63-byte identifier limit.
        let name = format!("{database_name_prefix:.30}_{}", Uuid::now_v7().simple());
        let database_url = database_url_with_name(base_database_url, &name)?;
        let mut admin = PgConnection::connect(&admin_url)
            .await
            .context("failed to connect to postgres admin database")?;

        sqlx::query(sqlx::AssertSqlSafe(format!(
            "create database \"{name}\" template \"{template}\""
        )))
        .execute(&mut admin)
        .await
        .with_context(|| format!("failed to create test database {name}"))?;

        Ok(Self { database_url, admin_url, name, cleaned: false })
    }

    pub(crate) async fn migrated_pool(&self) -> Result<PgPool> {
        self.migrated_pool_with_limit(Self::DEFAULT_POOL_LIMIT).await
    }

    pub(crate) async fn migrated_pool_with_limit(&self, limit: u32) -> Result<PgPool> {
        let pool = PgPoolOptions::new().max_connections(limit).connect(&self.database_url).await?;
        run_postgres_migrations(&pool)
            .await
            .with_context(|| format!("failed to migrate test database {}", self.name))?;
        Ok(pool)
    }

    pub(crate) async fn drop(mut self) -> Result<()> {
        drop_database(&self.admin_url, &self.name).await?;
        self.cleaned = true;
        Ok(())
    }
}

impl Drop for TempPostgresDatabase {
    fn drop(&mut self) {
        if self.cleaned {
            return;
        }
        let admin_url = self.admin_url.clone();
        let name = self.name.clone();
        // The test runtime may be unwinding. Finish cleanup before returning
        // without replacing the original test failure.
        let worker = std::thread::Builder::new().spawn(move || {
            let Ok(runtime) = tokio::runtime::Builder::new_current_thread().enable_all().build()
            else {
                return;
            };
            let _ = runtime.block_on(drop_database(&admin_url, &name));
        });
        if let Ok(worker) = worker {
            let _ = worker.join();
        }
    }
}

async fn drop_database(admin_url: &str, name: &str) -> Result<()> {
    let mut admin = PgConnection::connect(admin_url)
        .await
        .context("failed to reconnect postgres admin database for cleanup")?;
    sqlx::query(sqlx::AssertSqlSafe(format!("drop database if exists \"{name}\" with (force)")))
        .execute(&mut admin)
        .await
        .with_context(|| format!("failed to drop test database {name}"))?;
    Ok(())
}
