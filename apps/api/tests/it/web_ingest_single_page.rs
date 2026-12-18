use crate::{web_ingest_fixture, web_ingest_support};

use std::time::Duration;

use anyhow::{Context, Result};
use tokio::{sync::broadcast, time};

use ironrag_backend::services::ingest::worker;

use web_ingest_fixture::WebIngestFixture;

#[tokio::test]
#[ignore = "requires local postgres with required extensions"]
async fn single_page_default_does_not_follow_links() -> Result<()> {
    let fixture = WebIngestFixture::create("web_ingest_single_page").await?;
    let server = web_ingest_support::WebTestServer::start().await?;

    let result = async {
        let run = fixture.submit_single_page_run_to_terminal(server.url("/seed")).await?;
        let pages = fixture
            .state
            .application_services
            .web_ingest
            .list_pages(&fixture.state, run.run_id)
            .await
            .context("failed to list run pages")?;
        let documents = fixture
            .state
            .application_services
            .content
            .list_documents(&fixture.state, fixture.library_id)
            .await
            .context("failed to list documents")?;

        assert_eq!(run.run_state, "completed");
        assert_eq!(pages.len(), 1);
        assert_eq!(pages[0].normalized_url, server.url("/seed"));
        assert_eq!(pages[0].candidate_state, "processed");
        assert_eq!(documents.len(), 1);

        Ok(())
    }
    .await;

    server.shutdown().await?;
    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires local postgres with required extensions"]
async fn single_page_direct_download_passthrough_materializes_one_document() -> Result<()> {
    let fixture = WebIngestFixture::create("web_ingest_single_page").await?;
    let server = web_ingest_support::WebTestServer::start().await?;

    let result = async {
        let run = fixture.submit_single_page_run_to_terminal(server.url("/download.txt")).await?;
        let documents = fixture
            .state
            .application_services
            .content
            .list_documents(&fixture.state, fixture.library_id)
            .await
            .context("failed to list documents after download ingest")?;

        assert_eq!(run.run_state, "completed");
        assert_eq!(documents.len(), 1);
        assert_eq!(
            documents[0].active_revision.as_ref().map(|revision| revision.mime_type.as_str()),
            Some("text/plain; charset=utf-8")
        );
        assert_eq!(
            documents[0]
                .active_revision
                .as_ref()
                .and_then(|revision| revision.source_uri.as_deref()),
            Some(server.url("/download.txt").as_str())
        );

        // The second URL has the same body but a different storage key. Only
        // the discovered page owns this file; no revision is created for it.
        let copy = server.url("/copy.txt");
        let key = fixture.snapshot_key(&copy, web_ingest_support::DOWNLOAD_TEXT.as_bytes());
        let duplicate = fixture.submit_single_page_run_to_terminal(copy).await?;
        let page: (String, String, i64) = sqlx::query_as(
            "select candidate_state::text, snapshot_storage_key,
                    (select count(*) from content_revision where storage_key = $2)
             from content_web_discovered_page where run_id = $1",
        )
        .bind(duplicate.run_id)
        .bind(&key)
        .fetch_one(&fixture.state.persistence.postgres)
        .await?;
        assert_eq!(page, ("duplicate".to_string(), key.clone(), 0));
        assert_eq!(
            fixture.state.content_storage.read_revision_source(&key).await?,
            web_ingest_support::DOWNLOAD_TEXT.as_bytes()
        );

        Ok(())
    }
    .await;

    server.shutdown().await?;
    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires local postgres with required extensions"]
async fn web_refetch_locks_the_new_key_and_commits_on_one_connection() -> Result<()> {
    use ironrag_backend::{
        infra::repositories::iam_repository,
        interfaces::http::{content::batch::reprocess_single_document, router_support::ApiError},
    };
    use web_ingest_support::{DOWNLOAD_TEXT, UPDATED_TEXT};

    let fixture = WebIngestFixture::create("web_refetch").await?;
    let server = web_ingest_support::WebTestServer::start().await?;
    let result = Box::pin(async {
        let url = server.url("/changing.txt");
        let old_key = fixture.snapshot_key(&url, DOWNLOAD_TEXT.as_bytes());
        let new_key = fixture.snapshot_key(&url, UPDATED_TEXT.as_bytes());
        let run = fixture.submit_single_page_run_to_terminal(url).await?;
        let pool = &fixture.state.persistence.postgres;
        let document_id = sqlx::query_scalar(
            "select document_id from content_web_discovered_page where run_id=$1 and candidate_state='processed'",
        )
        .bind(run.run_id)
        .fetch_one(pool)
        .await?;
        let principal = iam_repository::create_principal(pool, "api_token", "Web refetch", None).await?;
        let mut state = fixture.state.clone();
        state.persistence.postgres = crate::postgres_activity::single_connection_pool(pool).await?;
        let retry = || reprocess_single_document(&state, None, principal.id, None, document_id);
        let mut owner = pool.begin().await?;
        sqlx::query("select pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(format!("content.revision.source:{new_key}"))
            .execute(&mut *owner)
            .await?;
        let blocked = time::timeout(Duration::from_secs(5), retry()).await?;
        assert!(matches!(blocked, Err(ApiError::ServiceUnavailable { kind: "database_contention", .. })));
        assert!(!state.content_storage.has_revision_source(&new_key).await?);
        owner.commit().await?;

        let accepted = retry().await?;
        let stored: String = sqlx::query_scalar(
            "select storage_key from content_revision where id=$1 and document_id=$2",
        )
        .bind(accepted.result_revision_id.context("missing refetched revision")?)
        .bind(document_id)
        .fetch_one(pool)
        .await?;
        assert_eq!(stored, new_key);
        assert_eq!(state.content_storage.read_revision_source(&new_key).await?, UPDATED_TEXT.as_bytes());
        assert_eq!(state.content_storage.read_revision_source(&old_key).await?, DOWNLOAD_TEXT.as_bytes());
        state.persistence.postgres.close().await;
        Ok(())
    }).await;
    server.shutdown().await?;
    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires local postgres with required extensions"]
async fn single_page_unsupported_payload_fails_without_materializing_documents() -> Result<()> {
    let fixture = WebIngestFixture::create("web_ingest_single_page").await?;
    let server = web_ingest_support::WebTestServer::start().await?;

    let result = async {
        let url = server.url("/unsupported.bin");
        let key = fixture.snapshot_key(&url, web_ingest_support::UNSUPPORTED_BINARY);
        let run = fixture.submit_single_page_run_to_terminal(url).await?;
        let pages = fixture
            .state
            .application_services
            .web_ingest
            .list_pages(&fixture.state, run.run_id)
            .await
            .context("failed to list failed run pages")?;
        let documents = fixture
            .state
            .application_services
            .content
            .list_documents(&fixture.state, fixture.library_id)
            .await
            .context("failed to list documents after unsupported ingest")?;

        assert_eq!(run.run_state, "failed");
        assert_eq!(run.failure_code.as_deref(), Some("unsupported_content"));
        assert_eq!(pages.len(), 1);
        assert_eq!(pages[0].candidate_state, "failed");
        assert_eq!(pages[0].classification_reason.as_deref(), Some("unsupported_content"));
        assert_eq!(documents.len(), 0);
        anyhow::ensure!(
            !fixture.state.content_storage.has_revision_source(&key).await?,
            "rejected single page left an unowned snapshot",
        );

        Ok(())
    }
    .await;

    server.shutdown().await?;
    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires local postgres with required extensions"]
async fn single_page_redirects_normalize_to_final_url_identity() -> Result<()> {
    let fixture = WebIngestFixture::create("web_ingest_single_page").await?;
    let server = web_ingest_support::WebTestServer::start().await?;

    let result = async {
        let run = fixture.submit_single_page_run_to_terminal(server.url("/redirect")).await?;
        let pages = fixture
            .state
            .application_services
            .web_ingest
            .list_pages(&fixture.state, run.run_id)
            .await
            .context("failed to list redirect run pages")?;
        let documents = fixture
            .state
            .application_services
            .content
            .list_documents(&fixture.state, fixture.library_id)
            .await
            .context("failed to list documents after redirect ingest")?;

        assert_eq!(run.run_state, "completed");
        assert_eq!(pages.len(), 1);
        assert_eq!(pages[0].normalized_url, server.url("/redirect"));
        assert_eq!(pages[0].final_url.as_deref(), Some(server.url("/authoritative").as_str()));
        assert_eq!(pages[0].preferred_url.as_deref(), Some(server.url("/authoritative").as_str()));
        assert_eq!(documents.len(), 1);
        assert_eq!(documents[0].document.external_key, server.url("/authoritative"));

        Ok(())
    }
    .await;

    server.shutdown().await?;
    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires local postgres with required extensions"]
async fn repeated_single_page_submission_reuses_document_without_duplicate_revision() -> Result<()>
{
    let fixture = WebIngestFixture::create("web_ingest_single_page").await?;
    let server = web_ingest_support::WebTestServer::start().await?;

    let result = async {
        let (shutdown_tx, shutdown_rx) = broadcast::channel(1);
        let worker_handle = worker::spawn_ingestion_worker(fixture.state.clone(), shutdown_rx);

        let first_submitted = fixture.submit_single_page_run(server.url("/seed")).await?;
        let first_run =
            fixture.wait_for_run_terminal(first_submitted.run_id, Duration::from_secs(20)).await?;
        let first_page = fixture
            .state
            .application_services
            .web_ingest
            .list_pages(&fixture.state, first_run.run_id)
            .await
            .context("failed to list first run pages")?;
        let second_submitted = fixture.submit_single_page_run(server.url("/seed")).await?;
        let second_run =
            fixture.wait_for_run_terminal(second_submitted.run_id, Duration::from_secs(20)).await?;
        let second_page = fixture
            .state
            .application_services
            .web_ingest
            .list_pages(&fixture.state, second_run.run_id)
            .await
            .context("failed to list second run pages")?;
        let documents = fixture
            .state
            .application_services
            .content
            .list_documents(&fixture.state, fixture.library_id)
            .await
            .context("failed to list documents after repeated submit")?;

        assert_eq!(documents.len(), 1);
        assert_eq!(first_page.len(), 1);
        assert_eq!(second_page.len(), 1);
        assert_eq!(first_page[0].document_id, second_page[0].document_id);
        assert_eq!(second_page[0].candidate_state, "duplicate");
        assert_eq!(second_page[0].classification_reason.as_deref(), Some("duplicate_content"));

        let document_id = documents[0].document.id;
        let revisions = fixture
            .state
            .application_services
            .content
            .list_revisions(&fixture.state, document_id)
            .await
            .context("failed to list revisions after repeated submit")?;
        assert_eq!(revisions.len(), 1);

        let _ = shutdown_tx.send(());
        time::timeout(Duration::from_secs(5), worker_handle)
            .await
            .context("repeated single-page worker did not stop")?
            .context("repeated single-page worker task panicked")?;

        Ok(())
    }
    .await;

    server.shutdown().await?;
    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires local postgres with required extensions"]
async fn single_page_worker_runs_web_capture_through_authoritative_pipeline() -> Result<()> {
    let fixture = WebIngestFixture::create("web_ingest_single_page").await?;
    let server = web_ingest_support::WebTestServer::start().await?;

    let result = async {
        let run = fixture.submit_single_page_run(server.url("/seed")).await?;
        assert_eq!(run.run_state, "accepted");

        let (shutdown_tx, shutdown_rx) = broadcast::channel(1);
        let worker_handle = worker::spawn_ingestion_worker(fixture.state.clone(), shutdown_rx);

        let terminal_run =
            fixture.wait_for_run_terminal(run.run_id, Duration::from_secs(20)).await?;
        let pages = fixture
            .state
            .application_services
            .web_ingest
            .list_pages(&fixture.state, run.run_id)
            .await
            .context("failed to list terminal single-page run pages")?;
        let document_id = pages
            .first()
            .and_then(|page| page.document_id)
            .context("terminal single-page run is missing its materialized document id")?;
        let terminal_summary = fixture
            .state
            .application_services
            .content
            .get_document(&fixture.state, document_id)
            .await
            .context("failed to load terminal single-page document summary")?;
        let mutation_id = terminal_summary
            .pipeline
            .latest_mutation
            .as_ref()
            .map(|mutation| mutation.id)
            .context("missing latest mutation after authoritative worker execution")?;
        // The run settles when its page settles, which the base publication can
        // do before the enrichment stages finish. The stage assertions below are
        // about the pipeline, so wait for the authoritative attempt to reach a
        // terminal state instead of racing the run's own settlement.
        let deadline = time::Instant::now() + Duration::from_secs(20);
        let attempt_id = loop {
            let handle = fixture
                .state
                .application_services
                .ingest
                .get_job_handle_by_mutation_id(&fixture.state, mutation_id)
                .await
                .context("failed to reload authoritative ingest job handle")?
                .context("missing authoritative ingest job handle after worker execution")?;
            // Attempt states are the database vocabulary (`leased`, `running`,
            // `succeeded`, `failed`, `abandoned`, `canceled`); `completed` is a
            // queue state, not an attempt state.
            if let Some(attempt) = handle.latest_attempt.as_ref()
                && matches!(
                    attempt.attempt_state.as_str(),
                    "succeeded" | "failed" | "abandoned" | "canceled"
                )
            {
                break attempt.id;
            }
            if time::Instant::now() >= deadline {
                anyhow::bail!(
                    "ingest attempt for mutation {mutation_id} did not reach a terminal state"
                );
            }
            time::sleep(Duration::from_millis(100)).await;
        };
        let stage_events = fixture
            .state
            .application_services
            .ingest
            .list_stage_events(&fixture.state, attempt_id)
            .await
            .context("failed to list authoritative ingest stage events")?;
        let extract_details = &stage_events
            .iter()
            .find(|event| event.stage_name == "extract_content" && event.stage_state == "completed")
            .context("missing completed extraction stage")?
            .details_json;
        assert_eq!(
            extract_details["source"],
            "admitted_html_unit",
            "HTML publication must reuse the snapshot's admitted conversion",
        );
        let completed_graph_details = &stage_events
            .iter()
            .find(|event| event.stage_name == "extract_graph" && event.stage_state == "completed")
            .context("missing completed authoritative graph stage")?
            .details_json;
        assert_eq!(
            completed_graph_details
                .get("extractedEntityCandidates")
                .and_then(serde_json::Value::as_u64),
            Some(2),
            "the deterministic graph fixture must extract its grounded entities: {completed_graph_details}"
        );
        assert!(
            completed_graph_details
                .get("graphContributionCount")
                .and_then(serde_json::Value::as_u64)
                .is_some_and(|count| count > 0),
            "the deterministic graph fixture must contribute to the active projection: {completed_graph_details}"
        );
        assert_eq!(
            completed_graph_details.get("graphReady").and_then(serde_json::Value::as_bool),
            Some(true),
            "a positive deterministic graph contribution must publish as ready: {completed_graph_details}"
        );
        // The document summary fetched before the attempt reached its terminal
        // state is a stale snapshot: readiness is published by the finalization
        // that runs after the graph stage. Read the same revision again once it
        // is ready, and assert against that authoritative detail.
        let ready_summary =
            fixture.wait_for_document_ready(document_id, Duration::from_secs(15)).await?;
        assert_eq!(
            ready_summary
                .readiness
                .as_ref()
                .map(|readiness| readiness.graph_state.as_str()),
            Some("ready"),
            "the terminal document readiness must agree with its completed graph stage: {completed_graph_details}"
        );
        let ready_readiness_summary = serde_json::to_value(
            ready_summary.readiness_summary.as_ref().context("missing ready readiness summary")?,
        )
        .context("failed to serialize ready readiness summary")?;

        let _ = shutdown_tx.send(());
        let _ = time::timeout(Duration::from_secs(5), worker_handle).await;

        assert_eq!(
            ready_summary.readiness.as_ref().map(|readiness| readiness.text_state.as_str()),
            Some("text_readable")
        );
        assert_eq!(terminal_run.run_state, "completed");
        assert_eq!(
            ready_summary.readiness.as_ref().map(|readiness| readiness.graph_state.as_str()),
            Some("ready")
        );
        assert_eq!(
            ready_readiness_summary.get("activityStatus").and_then(serde_json::Value::as_str),
            Some("ready")
        );
        let observed_stages = stage_events
            .iter()
            .map(|event| (event.stage_name.as_str(), event.stage_state.as_str()))
            .collect::<Vec<_>>();

        assert!(observed_stages.contains(&("extract_content", "completed")));
        assert!(observed_stages.contains(&("prepare_structure", "started")));
        assert!(observed_stages.contains(&("prepare_structure", "completed")));
        assert!(observed_stages.contains(&("chunk_content", "completed")));
        assert!(observed_stages.contains(&("extract_technical_facts", "completed")));
        assert!(observed_stages.contains(&("embed_chunk", "completed")));
        assert!(observed_stages.contains(&("extract_graph", "started")));
        assert!(observed_stages.contains(&("extract_graph", "completed")));
        assert!(observed_stages.contains(&("finalizing", "completed")));

        Ok(())
    }
    .await;

    server.shutdown().await?;
    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires local postgres with required extensions"]
async fn single_page_lost_commit_keeps_registered_key_and_item() -> Result<()> {
    use std::sync::{Arc, OnceLock};

    use ironrag_backend::services::ingest::web::LOST_WEB_CAPTURE_ACK;

    let fixture = WebIngestFixture::create("web_lost_ack").await?;
    let server = web_ingest_support::WebTestServer::start().await?;

    let result = Box::pin(async {
        fixture.submit_single_page_run_to_terminal(server.url("/download.txt")).await?;
        let url = server.url("/copy.txt");
        let key = fixture.snapshot_key(&url, web_ingest_support::DOWNLOAD_TEXT.as_bytes());
        let duplicate = fixture.submit_single_page_run(url).await?;
        let service = &fixture.state.application_services.web_ingest;
        let lost = Arc::new(OnceLock::new());
        LOST_WEB_CAPTURE_ACK
            .scope(
                lost.clone(),
                Box::pin(service.execute_recursive_discovery_job(&fixture.state, duplicate.run_id)),
            )
            .await?;
        let item_id = lost.get().context("capture did not reach commit")?;
        // Inspect the committed rows directly: get_run also reconciles pending items.
        let row: (String, String, String, String, String, i64) = sqlx::query_as(
            "select r.run_state::text, m.mutation_state::text, p.candidate_state::text,
                    i.item_state::text, p.snapshot_storage_key,
                    (select count(*) from content_revision where storage_key = $3)
             from content_web_ingest_run r
             join content_mutation m on m.id = r.mutation_id
             join content_web_discovered_page p on p.run_id = r.id
             join content_mutation_item i on i.id = p.mutation_item_id and i.mutation_id = m.id
             where r.id = $1 and i.id = $2 and p.result_revision_id is null",
        )
        .bind(duplicate.run_id)
        .bind(item_id)
        .bind(&key)
        .fetch_one(&fixture.state.persistence.postgres)
        .await?;
        assert_eq!(
            row,
            (
                "completed".into(),
                "applied".into(),
                "duplicate".into(),
                "skipped".into(),
                key.clone(),
                0
            )
        );
        assert_eq!(
            fixture.state.content_storage.read_revision_source(&key).await?,
            web_ingest_support::DOWNLOAD_TEXT.as_bytes()
        );
        Ok(())
    })
    .await;

    server.shutdown().await?;
    fixture.cleanup().await?;
    result
}
