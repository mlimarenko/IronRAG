//! `execute` returns only the named job. Actions that return the active
//! queue require permission to read that response before changing any job.

use anyhow::{Context, Result};
use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode, header},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tower::ServiceExt;
use uuid::Uuid;

use ironrag_backend::{
    app::state::AppState,
    domains::content::EnrichmentScope,
    infra::repositories::iam_repository,
    interfaces::http::{
        auth::hash_token,
        authorization::{PERMISSION_DOCUMENT_READ, PERMISSION_LIBRARY_WRITE, PERMISSION_OPS_READ},
        router,
    },
    services::{
        content::service::{AdmitMutationCommand, CreateDocumentCommand, RevisionAdmission},
        ingest::{service::AdmitIngestJobCommand, worker},
    },
    shared::auth_tokens::mint_plaintext_api_token,
};

use crate::{
    content_lifecycle_support::{self, ContentLifecycleFixture},
    http_response_support::response_json,
    iam_token_support::mint_api_token,
    ingest_ai_fixture,
    postgres_activity::wait_for_blocked_query,
};

const SOURCE_FILE_NAME: &str = "irg360-execute.txt";

fn app(state: &AppState) -> Router {
    Router::new().nest("/v1", router()).with_state(state.clone())
}

async fn rest_post(
    state: &AppState,
    token: &str,
    path: &str,
    payload: Value,
) -> Result<(StatusCode, Value)> {
    let response = app(state)
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(path)
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(payload.to_string()))
                .with_context(|| format!("failed to build POST {path}"))?,
        )
        .await
        .with_context(|| format!("POST {path} failed"))?;
    let status = response.status();
    Ok((status, response_json(response).await?))
}

async fn rest_get(state: &AppState, token: &str, path: &str) -> Result<(StatusCode, Value)> {
    let response = app(state)
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(path)
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .with_context(|| format!("failed to build GET {path}"))?,
        )
        .await
        .with_context(|| format!("GET {path} failed"))?;
    let status = response.status();
    Ok((status, response_json(response).await?))
}

/// A real API token for the fixture workspace with `library_write` and nothing
/// else: no `ops_read`, so the global queue snapshot is out of its reach.
async fn mint_library_writer(
    fixture: &ContentLifecycleFixture,
    label: &str,
) -> Result<(String, Uuid)> {
    let postgres = &fixture.state.persistence.postgres;
    let plaintext = mint_plaintext_api_token();
    let token = iam_repository::create_api_token(
        postgres,
        Some(fixture.workspace_id),
        label,
        "irg360-execute",
        None,
        None,
    )
    .await
    .with_context(|| format!("failed to create the api token for {label}"))?;
    iam_repository::create_api_token_secret(postgres, token.principal_id, &hash_token(&plaintext))
        .await
        .with_context(|| format!("failed to create the api token secret for {label}"))?;
    // Workspace-scoped requests also check membership, not only grants.
    iam_repository::upsert_workspace_membership(
        postgres,
        fixture.workspace_id,
        token.principal_id,
        "active",
    )
    .await
    .with_context(|| format!("failed to create the workspace membership for {label}"))?;
    iam_repository::create_grant(
        postgres,
        &iam_repository::NewGrant {
            principal_id: token.principal_id,
            resource_kind: "workspace",
            resource_id: fixture.workspace_id,
            permission_kind: PERMISSION_LIBRARY_WRITE,
            granted_by_principal_id: None,
            expires_at: None,
        },
    )
    .await
    .with_context(|| format!("failed to grant library_write for {label}"))?;
    Ok((plaintext, token.principal_id))
}

fn sha256_checksum(text: &str) -> String {
    format!("sha256:{}", hex::encode(Sha256::digest(text.as_bytes())))
}

/// Admits a `reprocess` mutation that records `principal_id` as its origin, so
/// the resulting job is admitted rather than unattributed — and leaves it
/// queued, because nothing dispatches admission.
async fn admit_queued_reprocess(
    fixture: &ContentLifecycleFixture,
    principal_id: Uuid,
    enrichment_scope: Option<EnrichmentScope>,
) -> Result<Uuid> {
    let state = &fixture.state;
    let source = "IRG-360 exact job execute response source text.\n";
    let checksum = sha256_checksum(source);
    let document = state
        .application_services
        .content
        .create_document(
            state,
            CreateDocumentCommand {
                workspace_id: fixture.workspace_id,
                library_id: fixture.library_id,
                external_key: Some(format!("irg360-execute-{}", Uuid::now_v7().simple())),
                file_name: Some(SOURCE_FILE_NAME.to_string()),
                created_by_principal_id: None,
                parent_external_key: None,
            },
        )
        .await
        .context("failed to create the execute response document")?;
    let storage_key = state
        .content_storage
        .persist_revision_source(
            fixture.workspace_id,
            fixture.library_id,
            SOURCE_FILE_NAME,
            &checksum,
            source.as_bytes(),
        )
        .await
        .context("failed to persist the execute response source bytes")?;
    let admission = state
        .application_services
        .content
        .admit_mutation(
            state,
            AdmitMutationCommand {
                workspace_id: fixture.workspace_id,
                library_id: fixture.library_id,
                document_id: document.id,
                operation_kind: "reprocess".to_string(),
                enrichment_scope,
                idempotency_key: Some(format!("irg360-execute-{}", Uuid::now_v7().simple())),
                requested_by_principal_id: Some(principal_id),
                request_surface: "rest".to_string(),
                source_identity: None,
                revision: Some(RevisionAdmission {
                    content_source_kind: "upload".to_string(),
                    replacement: ironrag_contracts::documents::ReplacementIdentity {
                        file_name: SOURCE_FILE_NAME.to_string(),
                        checksum,
                        mime_type: "text/plain".to_string(),
                        byte_size: i64::try_from(source.len()).unwrap_or(i64::MAX),
                        title: Some("IRG-360 Execute Response".to_string()),
                        language_code: None,
                        source_uri: Some(format!("upload://{SOURCE_FILE_NAME}")),
                        document_hint: None,
                    },
                    visibility_intent_id: None,
                    base_revision_id: None,
                    storage_key: Some(storage_key),
                }),
                parent_async_operation_id: None,
            },
        )
        .await
        .context("failed to admit the execute response mutation")?;
    admission.job_id.context("the execute response mutation admitted no ingest job")
}

async fn admit_unattributed_job(fixture: &ContentLifecycleFixture, job_kind: &str) -> Result<Uuid> {
    let job = fixture
        .state
        .application_services
        .ingest
        .admit_job(
            &fixture.state,
            AdmitIngestJobCommand {
                workspace_id: fixture.workspace_id,
                library_id: fixture.library_id,
                mutation_id: None,
                mutation_item_id: None,
                connector_id: None,
                async_operation_id: None,
                knowledge_document_id: None,
                knowledge_revision_id: None,
                job_kind: job_kind.to_string(),
                priority: 100,
                dedupe_key: None,
                available_at: None,
            },
        )
        .await
        .context("failed to admit the queued job under test")?;
    Ok(job.id)
}

#[tokio::test]
#[ignore = "requires local postgres and redis services"]
async fn queue_actions_check_response_access_before_mutating_the_job() -> Result<()> {
    let fixture = ContentLifecycleFixture::create().await?;
    let result = async {
        let state = &fixture.state;
        let db = &state.persistence.postgres;
        let (writer, _) = mint_library_writer(&fixture, "queue-writer").await?;
        let reader = mint_api_token(
            db,
            Some(fixture.workspace_id),
            "workspace",
            "queue-reader",
            &[PERMISSION_OPS_READ],
        )
        .await?;
        let operator = mint_api_token(
            db,
            Some(fixture.workspace_id),
            "workspace",
            "queue-operator",
            &[PERMISSION_LIBRARY_WRITE, PERMISSION_OPS_READ],
        )
        .await?;
        admit_unattributed_job(&fixture, "graph_refresh").await?;
        let id = admit_unattributed_job(&fixture, "content_mutation").await?;
        let stored = || {
            sqlx::query_as::<_, (String, i64, chrono::DateTime<chrono::Utc>)>(
                "select queue_state::text, queue_rank, available_at from ingest_job where id = $1",
            )
            .bind(id)
            .fetch_one(db)
        };
        for (action, expected) in [
            ("move", "queued"),
            ("pause", "paused"),
            ("retry", "queued"),
            ("pause", "paused"),
            ("resume", "queued"),
            ("pause", "paused"),
            ("cancel", "canceled"),
        ] {
            let path = format!("/v1/ops/ingest-queue/jobs/{id}/{action}");
            let payload = if action == "move" { json!({"direction": "top"}) } else { json!({}) };
            let before = stored().await?;
            for token in [&writer, &reader.plaintext] {
                let (status, _) = rest_post(state, token, &path, payload.clone()).await?;
                assert_eq!(status, StatusCode::UNAUTHORIZED, "{action}");
                assert_eq!(stored().await?, before, "{action} changed a job despite refusal");
            }
            let (status, queue) = rest_post(state, &operator.plaintext, &path, payload).await?;
            assert_eq!(status, StatusCode::OK, "{action}: {queue}");
            let (job_state, rank, _) = stored().await?;
            assert_eq!(job_state, expected, "{action}");
            let items = queue["items"].as_array().context("missing refreshed queue")?;
            let item = items.iter().find(|row| row["jobId"] == json!(id));
            if action == "cancel" {
                assert!(item.is_none());
            } else {
                assert_eq!(item.context("job missing from queue")?["queueState"], expected);
            }
            if action == "move" {
                assert!(rank < before.1);
                assert_eq!(items[0]["jobId"], json!(id));
            }
        }
        Ok(())
    }
    .await;
    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires local postgres and redis services"]
async fn execute_endpoint_is_authorized_for_a_library_writer_without_ops_read() -> Result<()> {
    let fixture = ContentLifecycleFixture::create().await?;

    let result = async {
        let (token, _principal_id) =
            mint_library_writer(&fixture, "irg360-execute-authorization").await?;
        let job_id = admit_unattributed_job(&fixture, "content_mutation").await?;

        let path = format!("/v1/ops/ingest-queue/jobs/{job_id}/execute");
        let (status, body) = rest_post(&fixture.state, &token, &path, json!({})).await?;
        // Authorized: the refusal is the documented conflict for a job with no
        // admitted mutation origin, never a missing permission.
        assert_eq!(
            status,
            StatusCode::CONFLICT,
            "the exact execute endpoint must be authorized for a library writer: {body:#}",
        );

        let job = fixture
            .state
            .application_services
            .ingest
            .get_job(&fixture.state, job_id)
            .await?;
        assert_eq!(job.queue_state, "queued", "a refused execute must not lease the job");

        // The global active queue still owns its own permission.
        let (queue_status, queue_body) =
            rest_get(&fixture.state, &token, "/v1/ingest/queue").await?;
        assert_eq!(
            queue_status,
            StatusCode::UNAUTHORIZED,
            "the global queue snapshot must stay closed to a writer without ops_read: {queue_body:#}",
        );

        Ok(())
    }
    .await;

    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires local postgres and redis services"]
async fn execute_endpoint_returns_the_executed_job_and_not_the_global_queue() -> Result<()> {
    let mut fixture = ContentLifecycleFixture::create().await?;
    // The pipeline runs against the suite's in-process gateway, so this proves
    // a real admitted run without a network provider call.
    ingest_ai_fixture::configure_ingest_ai(
        &mut fixture.state,
        fixture.workspace_id,
        fixture.library_id,
        "IRG-360 execute response",
    )
    .await?;

    let result = async {
        let (token, principal_id) =
            mint_library_writer(&fixture, "irg360-execute-response").await?;
        let job_id = admit_queued_reprocess(&fixture, principal_id, None).await?;
        // A second queued job in the same library: the old response was the
        // global queue snapshot, which listed this one too.
        let unrelated_job_id = admit_unattributed_job(&fixture, "graph_refresh").await?;

        let path = format!("/v1/ops/ingest-queue/jobs/{job_id}/execute");
        let (status, body) = rest_post(&fixture.state, &token, &path, json!({})).await?;
        assert_eq!(
            status,
            StatusCode::OK,
            "the executed job must answer with its own record: {body:#}",
        );

        assert_eq!(
            body["job"]["id"],
            json!(job_id),
            "the response must carry the requested job: {body:#}",
        );
        assert_eq!(
            body["job"]["queue_state"],
            json!("completed"),
            "the response must carry the executed state, not the pre-run one: {body:#}",
        );
        assert!(
            body["latestAttempt"].is_object(),
            "the per-job DTO carries the executed attempt: {body:#}",
        );

        // Neither shape nor content of the global active-queue snapshot.
        assert!(
            body.get("items").is_none() && body.get("summary").is_none(),
            "the response must not be an active-queue snapshot: {body:#}",
        );
        let rendered = body.to_string();
        assert!(
            !rendered.contains(&unrelated_job_id.to_string()),
            "another queued job must never appear in the response: {body:#}",
        );

        Ok(())
    }
    .await;

    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires local postgres and redis services"]
async fn shutdown_during_embedding_resumes_without_republishing_text() -> Result<()> {
    check_interrupted_embedding(None, false).await?;
    check_interrupted_embedding(Some(EnrichmentScope::TextAndEmbedding), true).await
}

async fn check_interrupted_embedding(scope: Option<EnrichmentScope>, paused: bool) -> Result<()> {
    let mut fixture = ContentLifecycleFixture::create().await?;
    let result = tokio::time::timeout(std::time::Duration::from_secs(30), async {
        let gateway = ingest_ai_fixture::configure_ingest_ai(
            &mut fixture.state,
            fixture.workspace_id,
            fixture.library_id,
            "resume enrichment",
        )
        .await?;
        let (_, principal) = mint_library_writer(&fixture, "resume-enrichment").await?;
        let bounded = scope == Some(EnrichmentScope::TextAndEmbedding);
        let job = admit_queued_reprocess(&fixture, principal, scope).await?;
        let state = &fixture.state;
        let pool = &state.persistence.postgres;
        let ingest = &state.application_services.ingest;
        let embedding = gateway.block_next_embedding();
        let (shutdown, receiver) = tokio::sync::broadcast::channel(1);
        let worker = worker::spawn_ingestion_worker(state.clone(), receiver);
        embedding.await?;
        if paused {
            ingest.pause_job(state, job).await?;
        }
        shutdown.send(())?;
        worker.await?;

        let publication = || {
            sqlx::query_scalar::<_, Value>(
                "select jsonb_build_array(r.revision_id, k.text_readable_at, s.updated_at,
                                          h.latest_successful_attempt_id, m.completed_at, o.completed_at)
                 from ingest_job j
                 join content_current_revision r on r.document_id = j.knowledge_document_id
                 join knowledge_revision k on k.revision_id = r.revision_id
                 join knowledge_structured_revision s on s.revision_id = r.revision_id
                 join content_document_head h on h.document_id = r.document_id
                 join content_mutation m on m.id = j.mutation_id and m.mutation_state = 'applied'
                 join ops_async_operation o on o.id = j.async_operation_id and o.status = 'ready'
                 where j.id = $1 and m.requested_by_principal_id = $2
                   and (select count(*) from content_revision where document_id = r.document_id) = 1",
            )
            .bind(job)
            .bind(principal)
            .fetch_one(pool)
        };
        let published = publication().await?;
        let first = ingest.get_job_handle(state, job).await?;
        let interrupted = first.latest_attempt.context("missing interrupted attempt")?;
        anyhow::ensure!(interrupted.retryable && published[3] == json!(interrupted.id));
        if paused {
            anyhow::ensure!(first.job.queue_state == "paused");
            anyhow::ensure!(interrupted.failure_code.as_deref() == Some("paused_by_operator"));
            ingest.resume_job(state, job).await?;
        } else {
            anyhow::ensure!(first.job.queue_state == "queued");
            anyhow::ensure!(interrupted.failure_code.as_deref() == Some("shutdown_cancelled"));
            ingest.retry_job(state, job, None).await?;
        }
        let resumed = ingest.execute_job(state, job, "next-worker").await?;
        anyhow::ensure!(resumed.queue_state == "completed", "retry ended in {}", resumed.queue_state);
        anyhow::ensure!(publication().await? == published, "the original receipt changed");
        let enriched: bool = sqlx::query_scalar(
            "select r.vector_state = 'ready' and r.graph_state = $2
                 and exists (select 1 from ingest_stage_event e where e.attempt_id = a.id
                             and e.stage_name = 'embed_chunk' and e.stage_state = 'completed')
                 and not exists (select 1 from ingest_stage_event e where e.attempt_id = a.id
                                 and e.stage_name in ('extract_content','prepare_structure','chunk_content'))
             from ingest_job j
             join ingest_attempt a on a.job_id = j.id and a.attempt_number = 2
             join content_current_revision r on r.revision_id = j.knowledge_revision_id
             where j.id = $1 and a.attempt_state = 'succeeded'",
        )
        .bind(job)
        .bind(if bounded { "accepted" } else { "ready" })
        .fetch_one(pool)
        .await?;
        anyhow::ensure!(enriched, "retry did not complete the admitted plan {scope:?}");
        let calls = gateway.calls();
        anyhow::ensure!(calls.starts_with(&["embed_many", "embed_many"]), "{calls:?}");
        if bounded {
            anyhow::ensure!(calls.len() == 2, "bounded retry called extra providers: {calls:?}");
        } else {
            anyhow::ensure!(calls[2..].iter().all(|call| *call == "generate"), "{calls:?}");
        }
        Ok::<_, anyhow::Error>(())
    }).await;
    fixture.cleanup().await?;
    result?
}

#[derive(Clone, Copy, Debug)]
enum ChunkInterruption {
    PauseOnHeartbeat,
    PauseBeforeWrite,
    PauseThenShutdown,
    Shutdown,
}

async fn check_chunk_interruption(interruption: ChunkInterruption) -> Result<()> {
    let mut fixture = ContentLifecycleFixture::create().await?;
    let result = tokio::time::timeout(std::time::Duration::from_secs(30), async {
        ingest_ai_fixture::configure_ingest_ai(
            &mut fixture.state,
            fixture.workspace_id,
            fixture.library_id,
            "pause during preparation",
        )
        .await?;
        let (_, principal) = mint_library_writer(&fixture, "pause-during-preparation").await?;
        fixture.state.settings.ingestion_worker_heartbeat_interval_seconds =
            if matches!(interruption, ChunkInterruption::PauseOnHeartbeat) { 1 } else { 60 };
        let job = admit_queued_reprocess(&fixture, principal, None).await?;
        let state = &fixture.state;
        let pool = &state.persistence.postgres;
        let ingest = &state.application_services.ingest;
        let mut gate = pool.begin().await?;
        sqlx::query("select pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(format!("content.chunk-publication:{}", fixture.library_id))
            .execute(&mut *gate)
            .await?;
        let blocker = sqlx::query_scalar("select pg_backend_pid()").fetch_one(&mut *gate).await?;
        let paused = !matches!(interruption, ChunkInterruption::Shutdown);
        let interrupt = async {
            wait_for_blocked_query(pool, blocker, "pg_advisory_xact_lock").await?;
            if paused {
                ingest.pause_job(state, job).await?;
            }
            Ok::<_, anyhow::Error>(())
        };
        match interruption {
            ChunkInterruption::PauseThenShutdown | ChunkInterruption::Shutdown => {
                let (shutdown, receiver) = tokio::sync::broadcast::channel(1);
                let handle = worker::spawn_ingestion_worker(state.clone(), receiver);
                let result = interrupt.await;
                shutdown.send(())?;
                handle.await?;
                result?;
            }
            ChunkInterruption::PauseOnHeartbeat | ChunkInterruption::PauseBeforeWrite => {
                let mut execution = Box::pin(ingest.execute_job(state, job, "preparation-worker"));
                tokio::select! {
                    result = interrupt => result?,
                    result = &mut execution => anyhow::bail!("job left preparation before the pause: {}", result?.queue_state),
                }
                if matches!(interruption, ChunkInterruption::PauseBeforeWrite) {
                    gate.rollback().await?;
                }
                execution.await?;
            }
        }
        let attempts = sqlx::query_as::<_, (String, Option<String>, bool, bool)>(
            "select a.attempt_state::text, a.failure_code, a.retryable,
                    exists(select 1 from ingest_stage_event e where e.attempt_id = a.id
                           and e.stage_name = 'prepare_structure' and e.stage_state = 'failed')
             from ingest_attempt a where a.job_id = $1",
        )
        .bind(job)
        .fetch_all(pool)
        .await?;
        let (status, code) = if paused {
            ("abandoned", "paused_by_operator")
        } else {
            ("failed", "shutdown_cancelled")
        };
        anyhow::ensure!(attempts == [(status.into(), Some(code.into()), true, false)], "{attempts:?}");
        if paused {
            anyhow::ensure!(ingest.get_job(state, job).await?.queue_state == "paused");
            ingest.resume_job(state, job).await?;
        }
        anyhow::ensure!(ingest.get_job(state, job).await?.queue_state == "queued");
        Ok::<_, anyhow::Error>(())
    }).await;
    fixture.cleanup().await?;
    result?
}

#[tokio::test]
#[ignore = "requires local postgres and redis services"]
async fn chunk_queue_wait_preserves_pause_and_shutdown_outcomes() -> Result<()> {
    for interruption in [
        ChunkInterruption::PauseOnHeartbeat,
        ChunkInterruption::PauseBeforeWrite,
        ChunkInterruption::PauseThenShutdown,
        ChunkInterruption::Shutdown,
    ] {
        check_chunk_interruption(interruption)
            .await
            .with_context(|| format!("{interruption:?}"))?;
    }
    Ok(())
}

/// One raw HTTP answer, kept whole so an assertion can look at the status,
/// body bytes and the headers that distinguish a served object from a
/// redirect or a problem document.
struct RawHttpResponse {
    status: StatusCode,
    location: Option<String>,
    content_type: Option<String>,
    content_disposition: Option<String>,
    body: Vec<u8>,
}

fn header_value(headers: &axum::http::HeaderMap, name: axum::http::HeaderName) -> Option<String> {
    headers.get(name).and_then(|value| value.to_str().ok()).map(ToString::to_string)
}

async fn rest_get_raw(state: &AppState, token: &str, path: &str) -> Result<RawHttpResponse> {
    let response = app(state)
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(path)
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .with_context(|| format!("failed to build GET {path}"))?,
        )
        .await
        .with_context(|| format!("GET {path} failed"))?;
    let status = response.status();
    let location = header_value(response.headers(), header::LOCATION);
    let content_type = header_value(response.headers(), header::CONTENT_TYPE);
    let content_disposition = header_value(response.headers(), header::CONTENT_DISPOSITION);
    let body = axum::body::to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .with_context(|| format!("failed to collect the body of GET {path}"))?
        .to_vec();
    Ok(RawHttpResponse { status, location, content_type, content_disposition, body })
}

async fn rest_post_multipart(
    state: &AppState,
    token: &str,
    path: &str,
    body: String,
) -> Result<(StatusCode, Value)> {
    let response = app(state)
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(path)
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "multipart/form-data; boundary=irg454-boundary")
                .body(Body::from(body))
                .with_context(|| format!("failed to build multipart POST {path}"))?,
        )
        .await
        .with_context(|| format!("multipart POST {path} failed"))?;
    let status = response.status();
    Ok((status, response_json(response).await?))
}

/// A DB-backed reader holding one explicit `document_read` grant on exactly the
/// document under test: no workspace grant, so revocation can name one row.
async fn mint_document_reader(
    postgres: &sqlx::PgPool,
    workspace_id: Uuid,
    document_id: Uuid,
    label: &str,
) -> Result<(String, Uuid, Uuid)> {
    let plaintext = mint_plaintext_api_token();
    let token = iam_repository::create_api_token(
        postgres,
        Some(workspace_id),
        label,
        "irg454-source",
        None,
        None,
    )
    .await
    .with_context(|| format!("failed to create the api token for {label}"))?;
    iam_repository::create_api_token_secret(postgres, token.principal_id, &hash_token(&plaintext))
        .await
        .with_context(|| format!("failed to create the api token secret for {label}"))?;
    // Workspace-scoped requests also check membership, not only grants.
    iam_repository::upsert_workspace_membership(
        postgres,
        workspace_id,
        token.principal_id,
        "active",
    )
    .await
    .with_context(|| format!("failed to create the workspace membership for {label}"))?;
    let grant = iam_repository::create_grant(
        postgres,
        &iam_repository::NewGrant {
            principal_id: token.principal_id,
            resource_kind: "document",
            resource_id: document_id,
            permission_kind: PERMISSION_DOCUMENT_READ,
            granted_by_principal_id: None,
            expires_at: None,
        },
    )
    .await
    .with_context(|| format!("failed to grant document_read for {label}"))?;
    Ok((plaintext, token.principal_id, grant.id))
}

/// IRG-454: an uploaded source revision is served byte-for-byte through the
/// canonical pinned download under a DB-resolved reader grant, and the very
/// same request stops carrying those bytes once that one grant is revoked.
#[tokio::test]
#[ignore = "requires local postgres and redis services"]
async fn uploaded_source_pin_is_served_until_its_reader_grant_is_revoked() -> Result<()> {
    let mut fixture = ContentLifecycleFixture::create().await?;
    let result = async {
        ingest_ai_fixture::configure_ingest_ai(
            &mut fixture.state,
            fixture.workspace_id,
            fixture.library_id,
            "IRG-454 uploaded source",
        )
        .await?;
        let postgres = &fixture.state.persistence.postgres;
        let source: &[u8] =
            b"IRG-454 synthetic uploaded source.\nThe second line keeps the bytes exact.\n";
        let source_text = std::str::from_utf8(source).context("synthetic source is valid UTF-8")?;
        let file_name = "irg454-upload.txt";
        let external_key = format!("irg454-upload-{}", Uuid::now_v7().simple());
        let (writer_token, _writer_principal) =
            mint_library_writer(&fixture, "irg454-upload-writer").await?;

        // The UI's upload contract: one multipart file plus its external key.
        let upload_path = format!("/v1/content/libraries/{}/documents", fixture.library_id);
        let multipart = format!(
            "--irg454-boundary\r\nContent-Disposition: form-data; name=\"external_key\"\r\n\r\n{external_key}\r\n\
             --irg454-boundary\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{file_name}\"\r\nContent-Type: text/plain\r\n\r\n{source_text}\r\n--irg454-boundary--\r\n"
        );
        let (upload_status, upload_body) =
            rest_post_multipart(&fixture.state, &writer_token, &upload_path, multipart).await?;
        assert_eq!(
            upload_status,
            StatusCode::CREATED,
            "the synthetic upload must be admitted: {upload_body:#}",
        );

        let mutation = &upload_body["mutation"];
        let document_id = Uuid::parse_str(
            upload_body["document"]["document"]["id"]
                .as_str()
                .context("upload document id")?,
        )?;
        let job_id = Uuid::parse_str(mutation["jobId"].as_str().context("admitting jobId")?)?;
        let mutation_id = Uuid::parse_str(
            mutation["mutation"]["id"].as_str().context("upload mutation id")?,
        )?;
        let items = mutation["items"].as_array().context("upload mutation items")?;
        assert_eq!(items.len(), 1, "one upload admits exactly one mutation item: {upload_body:#}");
        assert_eq!(
            items[0]["mutation_id"],
            json!(mutation_id),
            "the admitted item must belong to this mutation: {upload_body:#}",
        );
        assert_eq!(
            items[0]["document_id"],
            json!(document_id),
            "the admitted item must name the uploaded document: {upload_body:#}",
        );
        assert_eq!(
            items[0]["item_state"],
            json!("pending"),
            "the upload must be queued, not published: {upload_body:#}",
        );
        let revision_id = Uuid::parse_str(
            items[0]["result_revision_id"]
                .as_str()
                .context("uploaded source revision id")?,
        )?;
        let linked_mutation: Option<Uuid> =
            sqlx::query_scalar("select mutation_id from ingest_job where id = $1")
                .bind(job_id)
                .fetch_one(postgres)
                .await?;
        assert_eq!(
            linked_mutation,
            Some(mutation_id),
            "the admitting jobId must be this upload's linked job",
        );

        // The linked job, executed through the established in-process gateway.
        let (execute_status, execute_body) = rest_post(
            &fixture.state,
            &writer_token,
            &format!("/v1/ops/ingest-queue/jobs/{job_id}/execute"),
            json!({}),
        )
        .await?;
        assert_eq!(
            execute_status,
            StatusCode::OK,
            "the uploaded source job must execute: {execute_body:#}",
        );
        assert_eq!(execute_body["job"]["id"], json!(job_id), "{execute_body:#}");
        assert_eq!(
            execute_body["job"]["queue_state"],
            json!("completed"),
            "this exact job must reach completed: {execute_body:#}",
        );
        assert!(
            execute_body["latestAttempt"].is_object(),
            "the completed job carries its executed attempt: {execute_body:#}",
        );

        // The run published exactly the uploaded revision, whose stored identity
        // is still this synthetic source rather than a later head.
        content_lifecycle_support::assert_current_revision(postgres, document_id, revision_id)
            .await?;
        let stored: (String, String, i64, String) = sqlx::query_as(
            "select checksum, content_source_kind::text, byte_size, mime_type
             from content_revision where id = $1",
        )
        .bind(revision_id)
        .fetch_one(postgres)
        .await?;
        assert_eq!(
            stored.0,
            format!("sha256:{}", hex::encode(Sha256::digest(source))),
            "the published revision must be this upload's bytes",
        );
        assert_eq!(stored.1, "upload", "the published revision must be an upload");
        assert_eq!(stored.2, i64::try_from(source.len())?, "the published revision size moved");
        assert!(
            stored.3.starts_with("text/plain"),
            "the published revision mime type is {}",
            stored.3,
        );

        let source_path =
            format!("/v1/content/documents/{document_id}/source?revisionId={revision_id}");

        // One reader for the revocation, one untouched positive control.
        let (reader_token, reader_principal, reader_grant) =
            mint_document_reader(postgres, fixture.workspace_id, document_id, "irg454-reader")
                .await?;
        let (control_token, control_principal, control_grant) = mint_document_reader(
            postgres,
            fixture.workspace_id,
            document_id,
            "irg454-control-reader",
        )
        .await?;

        let served = rest_get_raw(&fixture.state, &reader_token, &source_path).await?;
        assert_eq!(
            served.status,
            StatusCode::OK,
            "the pinned source must be served: {}",
            String::from_utf8_lossy(&served.body),
        );
        assert!(served.location.is_none(), "a stored source must be served, not redirected");
        assert!(
            served.content_type.as_deref().unwrap_or_default().starts_with("text/plain"),
            "served content type: {:?}",
            served.content_type,
        );
        assert!(
            served.content_disposition.as_deref().unwrap_or_default().contains(file_name),
            "served disposition names the upload: {:?}",
            served.content_disposition,
        );
        assert_eq!(served.body, source, "the served bytes must be the uploaded bytes");

        // Revoke only this synthetic grant through the actual IAM repository.
        let revoked = iam_repository::delete_grant(postgres, reader_grant)
            .await?
            .context("the synthetic reader grant must exist to revoke")?;
        assert_eq!(revoked.id, reader_grant, "the revoked row is the captured grant");
        assert_eq!(
            revoked.principal_id, reader_principal,
            "only the synthetic reader's own grant may be revoked",
        );

        let denied = rest_get_raw(&fixture.state, &reader_token, &source_path).await?;
        // Authorization answers 401 (`ApiError::Unauthorized`), not 403.
        assert_eq!(
            denied.status,
            StatusCode::UNAUTHORIZED,
            "a revoked reader must be refused, not served: {}",
            String::from_utf8_lossy(&denied.body),
        );
        assert!(denied.location.is_none(), "a refusal must not redirect to the source");
        assert!(
            !denied.body.windows(source.len()).any(|window| window == source),
            "a refused download must carry no source bytes",
        );
        let problem: Value =
            serde_json::from_slice(&denied.body).context("the refusal is a problem document")?;
        assert_eq!(problem["status"], json!(401), "refusal body: {problem:#}");
        assert_eq!(problem["code"], json!("unauthorized"), "refusal body: {problem:#}");

        // Positive control: the untouched synthetic reader still gets exactly
        // those bytes, so the refusal above is the revoked grant and nothing else.
        let control = rest_get_raw(&fixture.state, &control_token, &source_path).await?;
        assert_eq!(
            control.status,
            StatusCode::OK,
            "an unrevoked synthetic reader must still be served: {}",
            String::from_utf8_lossy(&control.body),
        );
        assert!(control.location.is_none(), "a stored source must be served, not redirected");
        assert_eq!(control.body, source, "the control reader must receive the uploaded bytes");
        assert!(
            iam_repository::list_grants_by_principal(postgres, reader_principal)
                .await?
                .is_empty(),
            "the revoked reader must hold no remaining grant",
        );
        assert!(
            iam_repository::list_grants_by_principal(postgres, control_principal)
                .await?
                .iter()
                .any(|grant| grant.id == control_grant),
            "the control reader's grant must survive the revocation",
        );
        println!(
            "upload={} job={} pinned={} revoked={} control={} source_bytes={}",
            upload_status.as_u16(),
            execute_body["job"]["queue_state"].as_str().unwrap_or_default(),
            served.status.as_u16(),
            denied.status.as_u16(),
            control.status.as_u16(),
            source.len(),
        );

        Ok(())
    }
    .await;

    fixture.cleanup().await?;
    result
}
