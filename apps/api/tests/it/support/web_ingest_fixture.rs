use std::time::Duration;

use anyhow::{Context, Result};
use sha2::{Digest, Sha256};
use tokio::{sync::broadcast, time};
use uuid::Uuid;

use ironrag_backend::{
    app::{config::Settings, state::AppState},
    domains::{
        content::ContentDocumentSummary,
        ingest::{WebDiscoveredPage, WebIngestRun},
    },
    infra::persistence::Persistence,
    services::{
        catalog_service::{CreateLibraryCommand, CreateWorkspaceCommand},
        content::storage::ContentStorageService,
        ingest::{web::CreateWebIngestRunCommand, worker},
    },
    shared::web::ingest::WebIngestUrlFilter,
};

use crate::{ingest_ai_fixture, temp_postgres_database::TempPostgresDatabase};

#[allow(
    dead_code,
    reason = "shared fixture assertions are compiled into integration binaries that exercise different subsets"
)]
pub(crate) fn assert_outside_boundary_page_excluded(pages: &[WebDiscoveredPage]) {
    assert!(pages.iter().any(|page| {
        page.normalized_url == "https://external.example/docs"
            && page.candidate_state == "excluded"
            && page.classification_reason.as_deref() == Some("outside_boundary_policy")
    }));
}

/// One filtered recursive crawl submission: the crawl bounds plus the
/// crawl-stage and materialization-stage URL filters.
pub(crate) struct FilteredRecursiveCrawlRequest<'a> {
    pub(crate) seed_url: String,
    pub(crate) boundary_policy: &'a str,
    pub(crate) max_depth: Option<i32>,
    pub(crate) max_pages: Option<i32>,
    pub(crate) crawl_filter: WebIngestUrlFilter,
    pub(crate) materialization_filter: WebIngestUrlFilter,
}

pub(crate) struct WebIngestFixture {
    pub(crate) state: AppState,
    temp_database: TempPostgresDatabase,
    // Held for the fixture's lifetime: dropping it removes every captured
    // page snapshot.
    _content_storage_root: tempfile::TempDir,
    pub(crate) workspace_id: Uuid,
    pub(crate) library_id: Uuid,
}

impl WebIngestFixture {
    pub(crate) fn snapshot_key(&self, url: &str, body: &[u8]) -> String {
        ContentStorageService::build_web_snapshot_storage_key(
            self.workspace_id,
            self.library_id,
            url,
            &format!("sha256:{}", hex::encode(Sha256::digest(body))),
        )
    }

    pub(crate) async fn create(prefix: &str) -> Result<Self> {
        let mut settings = Settings::from_env().context("failed to load settings for fixture")?;
        let temp_database =
            TempPostgresDatabase::create(&settings.database_url, "web_ingest").await?;
        settings.database_url = temp_database.database_url.clone();
        // Crawling persists a snapshot of every fetched page. The default root
        // is `/var/lib/ironrag/content-storage`, which no test can write, so
        // discovery failed with `web_snapshot_persist_failed` and the run never
        // reached a terminal state.
        let content_storage_root =
            tempfile::tempdir().context("failed to create web ingest storage root")?;
        settings.dependency_object_storage_mode = "disabled".to_string();
        settings.content_storage_provider = "filesystem".to_string();
        settings.content_storage_topology = "single_node".to_string();
        settings.content_storage_key_prefix.clear();
        settings.content_storage_root = content_storage_root.path().to_string_lossy().into_owned();

        let postgres = temp_database.migrated_pool().await?;

        let redis = redis::Client::open(settings.redis_url.clone())
            .context("failed to build redis client")?;
        let persistence = Persistence::for_tests(postgres, redis);
        settings.credential_master_key =
            Some("KioqKioqKioqKioqKioqKioqKioqKioqKioqKioqKio=".to_string());
        let mut state = AppState::from_dependencies(settings, persistence)?;
        crate::web_ingest_support::enable_loopback_test_transport(&mut state);
        let workspace = state
            .application_services
            .catalog
            .create_workspace(
                &state,
                CreateWorkspaceCommand {
                    slug: Some(format!("{prefix}-workspace-{}", Uuid::now_v7().simple())),
                    display_name: format!("{prefix} workspace"),
                    created_by_principal_id: None,
                },
            )
            .await
            .context("failed to create workspace")?;
        let library = state
            .application_services
            .catalog
            .create_library(
                &state,
                CreateLibraryCommand {
                    workspace_id: workspace.id,
                    slug: Some(format!("{prefix}-library-{}", Uuid::now_v7().simple())),
                    display_name: format!("{prefix} library"),
                    description: Some(format!("{prefix} integration test fixture")),
                    created_by_principal_id: None,
                },
            )
            .await
            .context("failed to create library")?;
        ingest_ai_fixture::configure_ingest_ai(&mut state, workspace.id, library.id, prefix)
            .await?;

        Ok(Self {
            state,
            temp_database,
            _content_storage_root: content_storage_root,
            workspace_id: workspace.id,
            library_id: library.id,
        })
    }

    #[allow(
        dead_code,
        reason = "shared fixture methods are compiled into integration binaries that exercise different subsets"
    )]
    pub(crate) async fn submit_single_page_run(&self, seed_url: String) -> Result<WebIngestRun> {
        self.submit_run(seed_url, "single_page", None, None, None).await
    }

    #[allow(
        dead_code,
        reason = "shared fixture methods are compiled into integration binaries that exercise different subsets"
    )]
    pub(crate) async fn submit_single_page_run_to_terminal(
        &self,
        seed_url: String,
    ) -> Result<WebIngestRun> {
        let submitted = self.submit_single_page_run(seed_url).await?;
        let (shutdown_tx, shutdown_rx) = broadcast::channel(1);
        let worker_handle = worker::spawn_ingestion_worker(self.state.clone(), shutdown_rx);
        let terminal = self.wait_for_run_terminal(submitted.run_id, Duration::from_secs(20)).await;
        let _ = shutdown_tx.send(());
        time::timeout(Duration::from_secs(5), worker_handle)
            .await
            .context("single-page worker did not stop")?
            .context("single-page worker task panicked")?;
        terminal
    }

    #[allow(
        dead_code,
        reason = "shared fixture methods are compiled into integration binaries that exercise different subsets"
    )]
    pub(crate) async fn submit_recursive_run(
        &self,
        seed_url: String,
        boundary_policy: &str,
        max_depth: Option<i32>,
        max_pages: Option<i32>,
    ) -> Result<WebIngestRun> {
        self.submit_run(
            seed_url,
            "recursive_crawl",
            Some(boundary_policy.to_string()),
            max_depth,
            max_pages,
        )
        .await
    }

    #[allow(
        dead_code,
        reason = "shared fixture methods are compiled into integration binaries that exercise different subsets"
    )]
    pub(crate) async fn submit_recursive_run_with_filters(
        &self,
        request: FilteredRecursiveCrawlRequest<'_>,
    ) -> Result<WebIngestRun> {
        self.state
            .application_services
            .web_ingest
            .create_run(
                &self.state,
                CreateWebIngestRunCommand {
                    workspace_id: self.workspace_id,
                    library_id: self.library_id,
                    seed_url: request.seed_url,
                    mode: "recursive_crawl".to_string(),
                    boundary_policy: Some(request.boundary_policy.to_string()),
                    max_depth: request.max_depth,
                    max_pages: request.max_pages,
                    crawl_filter: request.crawl_filter,
                    materialization_filter: request.materialization_filter,
                    requested_by_principal_id: None,
                    request_surface: "internal".to_string(),
                    idempotency_key: None,
                },
            )
            .await
            .context("failed to submit filtered recursive web ingest run")
    }

    async fn submit_run(
        &self,
        seed_url: String,
        mode: &str,
        boundary_policy: Option<String>,
        max_depth: Option<i32>,
        max_pages: Option<i32>,
    ) -> Result<WebIngestRun> {
        self.state
            .application_services
            .web_ingest
            .create_run(
                &self.state,
                CreateWebIngestRunCommand {
                    workspace_id: self.workspace_id,
                    library_id: self.library_id,
                    seed_url,
                    mode: mode.to_string(),
                    boundary_policy,
                    max_depth,
                    max_pages,
                    crawl_filter: ironrag_backend::shared::web::ingest::default_web_ingest_policy()
                        .crawl_filter,
                    materialization_filter:
                        ironrag_backend::shared::web::ingest::default_web_ingest_policy()
                            .materialization_filter,
                    requested_by_principal_id: None,
                    request_surface: "internal".to_string(),
                    idempotency_key: None,
                },
            )
            .await
            .context("failed to submit web ingest run")
    }

    #[allow(
        dead_code,
        reason = "shared fixture methods are compiled into integration binaries that exercise different subsets"
    )]
    pub(crate) async fn wait_for_document_ready(
        &self,
        document_id: Uuid,
        timeout: Duration,
    ) -> Result<ContentDocumentSummary> {
        let deadline = time::Instant::now() + timeout;
        loop {
            let summary = self
                .state
                .application_services
                .content
                .get_document(&self.state, document_id)
                .await
                .context("failed to poll document while waiting for authoritative worker")?;
            let readiness = summary.readiness.as_ref();
            let mutation = summary.pipeline.latest_mutation.as_ref();
            if readiness.is_some_and(|value| {
                value.text_state == "text_readable"
                    && value.vector_state == "ready"
                    && value.graph_state == "ready"
            }) && mutation.is_some_and(|value| value.mutation_state == "applied")
            {
                return Ok(summary);
            }
            if time::Instant::now() >= deadline {
                anyhow::bail!("timed out waiting for document {document_id} to become ready");
            }
            time::sleep(Duration::from_millis(250)).await;
        }
    }

    #[allow(
        dead_code,
        reason = "shared fixture methods are compiled into integration binaries that exercise different subsets"
    )]
    pub(crate) async fn wait_for_run_terminal(
        &self,
        run_id: Uuid,
        timeout: Duration,
    ) -> Result<WebIngestRun> {
        let deadline = time::Instant::now() + timeout;
        loop {
            let run = self
                .state
                .application_services
                .web_ingest
                .get_run(&self.state, run_id)
                .await
                .context("failed to poll web ingest run")?;
            if matches!(
                run.run_state.as_str(),
                "completed" | "completed_partial" | "failed" | "canceled"
            ) {
                return Ok(run);
            }
            if time::Instant::now() >= deadline {
                anyhow::bail!("timed out waiting for web ingest run {run_id} to finish");
            }
            time::sleep(Duration::from_millis(250)).await;
        }
    }

    pub(crate) async fn cleanup(self) -> Result<()> {
        self.state.persistence.postgres.close().await;
        self.temp_database.drop().await
    }
}
