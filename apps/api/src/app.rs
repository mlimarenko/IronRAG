pub mod bootstrap;
mod catalog_seed;
pub mod config;
pub mod shutdown;
pub mod state;
mod supervisor;

#[cfg(test)]
pub(crate) use catalog_seed::{seeded_model_rate, seeded_provider};

use axum::Router;
use std::net::SocketAddr;
use tracing::{info, warn};

use crate::{
    domains::deployment::ServiceRole,
    infra::persistence::{run_postgres_migrations, validate_required_bootstrap_state},
    interfaces::http::{self, middleware::apply_http_middleware},
    services::content::storage::types::ContentStorageProbeStatus,
};

/// Seeds the required clean-v1 AI provider and model catalog.
///
/// Startup authority and integration tests share this entrypoint so catalog
/// identities, typed purpose eligibility, and provider profiles cannot drift.
///
/// # Errors
/// Returns an error when a catalog row cannot be validated or persisted.
pub async fn seed_clean_v1_ai_catalog(postgres: &sqlx::PgPool) -> anyhow::Result<()> {
    catalog_seed::seed_clean_v1_catalog(postgres).await
}

/// Boots the HTTP server and serves the `IronRAG` API.
///
/// # Errors
/// Returns any configuration, bind, listener, or serve error encountered during startup.
pub async fn run() -> anyhow::Result<()> {
    let mut config = config::Settings::from_env()?;
    let role = config.service_role_kind().map_err(anyhow::Error::msg)?;

    // `run` retains settings for role-specific listeners. Build state through
    // the in-place path so the retained copy is scrubbed before any clone.
    let state = state::AppState::new_from_retained_settings(&mut config).await?;
    let deployment_id =
        crate::observability::resolve_deployment_id(&state.persistence.postgres).await;
    crate::observability::init_tracing(deployment_id, std::io::stdout())?;

    // Both producer roles can execute a leased ingest attempt: the API through
    // the explicit single-job execute endpoint and the worker through its
    // dispatcher. Initialize the shared heartbeat executor before either role
    // serves readiness or claims work, so an unavailable executor aborts
    // startup instead of leaving a ready instance that cannot heartbeat. The
    // one-shot startup authority never executes an attempt and must not create
    // it.
    if !matches!(role, ServiceRole::Startup) {
        crate::services::ingest::worker::initialize_attempt_heartbeat_executor().await?;
    }

    let graph_backend = state.graph_runtime.backend_name.as_str();
    let shutdown = shutdown::ShutdownSignal::new();
    let signal_listener = spawn_signal_listener(shutdown.clone());
    let mut critical_tasks = Vec::with_capacity(3);
    if role.runs_ingestion_workers() {
        critical_tasks.push(supervisor::CriticalTask::new(
            "ingestion-worker",
            crate::services::ingest::worker::spawn_ingestion_worker(
                state.clone(),
                shutdown.subscribe(),
            ),
        ));
    }
    if let Some(handle) =
        crate::services::knowledge::preparation_worker::spawn_topology_preparation_worker(
            state.clone(),
            role,
            shutdown.subscribe(),
        )
    {
        critical_tasks.push(supervisor::CriticalTask::new("topology-preparation", handle));
    }
    if let Some(handle) = crate::services::maintenance::scheduler::spawn_maintenance_scheduler(
        state.clone(),
        shutdown.subscribe(),
    ) {
        critical_tasks.push(supervisor::CriticalTask::new("maintenance-scheduler", handle));
    }
    if let Some(handle) = crate::services::maintenance::scheduler::spawn_billing_maintenance(
        state.clone(),
        shutdown.subscribe(),
    ) {
        critical_tasks.push(supervisor::CriticalTask::new("billing-maintenance", handle));
    }
    if !state.settings.runs_maintenance_scheduler() {
        critical_tasks.push(supervisor::CriticalTask::new(
            "db-pool-metrics",
            crate::services::maintenance::scheduler::spawn_db_pool_metrics_reporter(
                state.clone(),
                shutdown.subscribe(),
            ),
        ));
    }
    if let Some(handle) = crate::services::webhook::outbox::spawn_webhook_lifecycle_outbox_relay(
        state.clone(),
        shutdown.subscribe(),
    ) {
        critical_tasks.push(supervisor::CriticalTask::new("webhook-outbox-relay", handle));
    }

    let role_future = async {
        match role {
            ServiceRole::Startup => {
                run_startup_authority(
                    &state,
                    &config.bootstrap_settings(),
                    &config.destructive_fresh_bootstrap_settings(),
                )
                .await
            }
            ServiceRole::Api => {
                // The issue sink belongs to the API role only: the worker and
                // startup roles must never open a resolver or outbound socket
                // for it, even when the DSN file is configured.
                crate::observability::error_tracking::init_issue_sink(
                    config.error_reporting_dsn_file.as_deref(),
                );
                run_http_api(&config, &state, graph_backend, shutdown.clone()).await
            }
            ServiceRole::Worker => {
                info!(
                    service = %config.service_name,
                    service_role = %config.service_role,
                    environment = %config.environment,
                    graph_backend,
                    ingestion_max_parallel_jobs_global = config.ingestion_max_parallel_jobs_global,
                    ingestion_max_parallel_jobs_per_workspace = config.ingestion_max_parallel_jobs_per_workspace,
                    ingestion_max_parallel_jobs_per_library = config.ingestion_max_parallel_jobs_per_library,
                    "starting ironrag worker service",
                );
                run_probe_http_api(&config, &state, graph_backend, shutdown.clone()).await
            }
        }
    };
    let run_result =
        Box::pin(supervisor::supervise(role_future, critical_tasks, shutdown.clone())).await;

    signal_listener.abort();
    let _ = signal_listener.await;
    crate::observability::shutdown_tracing().await;
    run_result
}

fn build_router(state: state::AppState) -> Router {
    build_http_router(state, false)
}

fn build_probe_router(state: state::AppState) -> Router {
    build_http_router(state, true)
}

fn build_http_router(state: state::AppState, probe_only: bool) -> Router {
    let api_router = if probe_only {
        http::probe_router()
    } else {
        http::middleware::benchmark_guard::apply(http::router(), state.clone())
    };
    apply_http_middleware(Router::new().nest("/v1", api_router), state)
}

async fn run_http_api(
    config: &config::Settings,
    state: &state::AppState,
    graph_backend: &str,
    shutdown: shutdown::ShutdownSignal,
) -> anyhow::Result<()> {
    if state.settings.runtime_graph_projection_prewarm_enabled {
        spawn_runtime_graph_projection_prewarm(
            state.clone(),
            state.settings.runtime_graph_projection_prewarm_max_libraries,
        );
    }
    let router = build_router(state.clone());
    let addr: SocketAddr = config.bind_addr.parse()?;
    info!(
        service = %config.service_name,
        service_role = %config.service_role,
        environment = %config.environment,
        graph_backend,
        knowledge_backend = %state.graph_runtime.backend_name,
        query_intent_cache_ttl_hours = state.retrieval_intelligence.query_intent_cache_ttl_hours,
        rerank_enabled = state.retrieval_intelligence.rerank_enabled,
        extraction_recovery_enabled = state.retrieval_intelligence.extraction_recovery_enabled,
        targeted_reconciliation_enabled = state.retrieval_intelligence.targeted_reconciliation_enabled,
        document_activity_freshness_seconds = state
            .bulk_ingest_hardening
            .document_activity_freshness_seconds,
        document_stalled_after_seconds = state.bulk_ingest_hardening.document_stalled_after_seconds,
        graph_filter_empty_relations = state.bulk_ingest_hardening.graph_filter_empty_relations,
        graph_filter_degenerate_self_loops = state
            .bulk_ingest_hardening
            .graph_filter_degenerate_self_loops,
        runtime_graph_projection_prewarm_enabled = state.settings.runtime_graph_projection_prewarm_enabled,
        runtime_graph_projection_prewarm_max_libraries = state.settings.runtime_graph_projection_prewarm_max_libraries,
        mcp_memory_default_read_window_chars = state.mcp_memory.default_read_window_chars,
        mcp_memory_max_read_window_chars = state.mcp_memory.max_read_window_chars,
        mcp_memory_default_search_limit = state.mcp_memory.default_search_limit,
        mcp_memory_max_search_limit = state.mcp_memory.max_search_limit,
        mcp_memory_audit_enabled = state.mcp_memory.audit_enabled,
        minimum_slice_capacity = state.pipeline_hardening.minimum_slice_capacity,
        token_touch_min_interval_seconds = state.pipeline_hardening.token_touch_min_interval_seconds,
        heartbeat_write_min_interval_seconds = state
            .pipeline_hardening
            .heartbeat_write_min_interval_seconds,
        graph_progress_checkpoint_interval_seconds = state
            .pipeline_hardening
            .graph_progress_checkpoint_interval_seconds,
        graph_retry_limit = state.resolve_settle_blockers.projection_retry_limit,
        provider_request_size_soft_limit_bytes = state
            .resolve_settle_blockers
            .provider_request_size_soft_limit_bytes,
        provider_timeout_retry_limit = state
            .resolve_settle_blockers
            .provider_timeout_retry_limit,
        %addr,
        "starting ironrag backend"
    );
    let listener = tokio::net::TcpListener::bind(addr).await?;
    // `with_connect_info` is required for the login-rate-limit source-key
    // fallback (`ConnectInfo<SocketAddr>`) to ever see a real peer address
    // instead of always missing; see `interfaces::http::iam::session`.
    let server = axum::serve(listener, router.into_make_service_with_connect_info::<SocketAddr>())
        .with_graceful_shutdown(async move {
            shutdown.wait().await;
        });
    server.await?;
    Ok(())
}

async fn run_probe_http_api(
    config: &config::Settings,
    state: &state::AppState,
    graph_backend: &str,
    shutdown: shutdown::ShutdownSignal,
) -> anyhow::Result<()> {
    let router = build_probe_router(state.clone());
    let addr: SocketAddr = config.bind_addr.parse()?;
    info!(
        service = %config.service_name,
        service_role = %config.service_role,
        environment = %config.environment,
        graph_backend,
        %addr,
        "starting ironrag probe server",
    );
    let listener = tokio::net::TcpListener::bind(addr).await?;
    let server = axum::serve(listener, router).with_graceful_shutdown(async move {
        shutdown.wait().await;
    });
    server.await?;
    Ok(())
}

async fn run_startup_authority(
    state: &state::AppState,
    bootstrap_settings: &config::BootstrapSettings,
    destructive_bootstrap: &config::DestructiveFreshBootstrapSettings,
) -> anyhow::Result<()> {
    report_startup_authority(state);
    prepare_authority_persistence(state).await?;
    ensure_content_storage_ready(state).await?;
    run_startup_bootstraps(state, bootstrap_settings, destructive_bootstrap).await?;
    info!("startup authority completed");
    Ok(())
}

fn report_startup_authority(state: &state::AppState) {
    info!(
        service = %state.settings.service_name,
        service_role = %state.settings.service_role,
        environment = %state.settings.environment,
        startup_authority_mode = %state.settings.startup_authority_mode,
        "running startup authority",
    );
}

/// Runs the ordered persistence preconditions of the startup-authority role:
/// migrations, the clean-v1 catalog seed, then the required bootstrap state
/// validation. Kept as one helper so the authority flow states the sequence,
/// not three indistinguishable `?` hops.
async fn prepare_authority_persistence(state: &state::AppState) -> anyhow::Result<()> {
    run_postgres_migrations(&state.persistence.postgres).await?;
    seed_clean_v1_ai_catalog(&state.persistence.postgres).await?;
    validate_required_bootstrap_state(&state.persistence.postgres, &state.settings).await
}

/// Prepares content storage and fails closed unless the provider reports a
/// healthy startup state. Extracted from the authority flow so the storage
/// probe's error formatting does not nest inside it.
async fn ensure_content_storage_ready(state: &state::AppState) -> anyhow::Result<()> {
    let storage_probe = state.content_storage.prepare_startup().await?;
    if !matches!(storage_probe.status, ContentStorageProbeStatus::Ok) {
        anyhow::bail!(
            "content storage startup validation failed: {}",
            storage_probe
                .message
                .unwrap_or_else(|| "provider did not report a healthy startup state".to_string())
        );
    }
    Ok(())
}

async fn run_startup_bootstraps(
    state: &state::AppState,
    _bootstrap_settings: &config::BootstrapSettings,
    _destructive_bootstrap: &config::DestructiveFreshBootstrapSettings,
) -> anyhow::Result<()> {
    // Env-keyed account side effects must run on every startup, regardless
    // of whether a bootstrap admin login is configured. Operators who
    // created the admin via the UI still need their
    // `IRONRAG_AI_PROVIDER_API_KEYS_JSON_B64` entries to land as instance-scope
    // accounts; gating that on `ui_bootstrap_admin` was the bug behind "I
    // added a key and it never appeared in admin → AI".
    state.application_services.ai_catalog.ensure_env_ai_accounts(state).await.map_err(|error| {
        anyhow::anyhow!("failed to ensure env-keyed provider accounts: {error}")
    })?;

    if state.ui_bootstrap_admin.is_some() {
        bootstrap::ensure_bootstrap_admin(state)
            .await
            .map_err(|error| anyhow::anyhow!("failed to initialize bootstrap admin: {error}"))?;
    } else {
        info!("bootstrap admin side effect not required at startup");
    }

    Ok(())
}

fn spawn_signal_listener(shutdown: shutdown::ShutdownSignal) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let signal_name = shutdown::wait_for_termination_signal().await;
        if shutdown.trigger() {
            warn!(signal = signal_name, "shutdown signal received");
        }
    })
}

/// Detached opt-in task that pre-loads the in-memory runtime graph
/// projection for active libraries on the backend role.
///
/// Without prewarm the first turn against a populated library incurs
/// a ~30+ s `plan.load_graph_index` cache miss while
/// `load_active_runtime_graph_projection` pulls hundreds of thousands
/// of edges and tens of thousands of nodes from Postgres. The miss
/// recurs after every backend restart and any time the 3-minute idle
/// TTL evicts an entry, even though steady-state queries hit a warm
/// cache cheaply.
///
/// Runs only when explicitly enabled. Large corpora can make all-library
/// prewarm allocate enough graph projection memory to OOM the API role; lazy
/// per-library loading remains the default path.
fn spawn_runtime_graph_projection_prewarm(state: state::AppState, max_libraries: usize) {
    tokio::spawn(async move {
        use futures::StreamExt;
        let prewarm_started = std::time::Instant::now();
        let mut libraries = match crate::infra::repositories::catalog_repository::list_libraries(
            &state.persistence.postgres,
            None,
        )
        .await
        {
            Ok(libraries) => libraries,
            Err(error) => {
                warn!(
                    error = format!("{error:#}"),
                    "runtime graph projection prewarm aborted: failed to list libraries"
                );
                return;
            }
        };
        let requested_library_count = libraries.len();
        if max_libraries > 0 && libraries.len() > max_libraries {
            libraries.truncate(max_libraries);
        }
        info!(
            stage = "graph_projection_prewarm_start",
            library_count = libraries.len(),
            requested_library_count,
            max_libraries,
            "runtime graph projection prewarm starting"
        );
        const PREWARM_CONCURRENCY: usize = 4;
        enum PrewarmOutcome {
            Warmed,
            Skipped,
            Failed,
        }
        let outcomes = futures::stream::iter(libraries.into_iter().map(|library| {
            let state = &state;
            async move {
                let library_id = library.id;
                let library_started = std::time::Instant::now();
                match crate::services::knowledge::runtime_read::load_active_runtime_graph_projection(
                    state, library_id,
                )
                .await
                {
                    Ok(projection) => {
                        let node_count = projection.nodes.len();
                        let edge_count = projection.edges.len();
                        if node_count == 0 && edge_count == 0 {
                            tracing::debug!(
                                stage = "graph_projection_prewarm_skip",
                                %library_id,
                                "runtime graph projection prewarm skipped empty library"
                            );
                            PrewarmOutcome::Skipped
                        } else {
                            info!(
                                stage = "graph_projection_prewarm_library",
                                %library_id,
                                node_count,
                                edge_count,
                                elapsed_ms = library_started.elapsed().as_millis() as u64,
                                "runtime graph projection prewarmed"
                            );
                            PrewarmOutcome::Warmed
                        }
                    }
                    Err(error) => {
                        warn!(
                            %library_id,
                            error = format!("{error:#}"),
                            "runtime graph projection prewarm failed for library"
                        );
                        PrewarmOutcome::Failed
                    }
                }
            }
        }))
        .buffer_unordered(PREWARM_CONCURRENCY)
        .collect::<Vec<_>>()
        .await;
        let mut warmed = 0_usize;
        let mut skipped = 0_usize;
        let mut failed = 0_usize;
        for outcome in outcomes {
            match outcome {
                PrewarmOutcome::Warmed => warmed += 1,
                PrewarmOutcome::Skipped => skipped += 1,
                PrewarmOutcome::Failed => failed += 1,
            }
        }
        info!(
            stage = "graph_projection_prewarm_done",
            warmed,
            skipped,
            failed,
            elapsed_ms = prewarm_started.elapsed().as_millis() as u64,
            "runtime graph projection prewarm complete"
        );
    });
}
