use crate::{web_ingest_fixture, web_ingest_support};

use anyhow::{Context, Result};
use std::time::Duration;
use tokio::{sync::broadcast, time};

use ironrag_backend::services::ingest::worker;
use ironrag_backend::shared::web::ingest::{WebIngestPattern, WebIngestUrlFilter};

use web_ingest_fixture::{
    FilteredRecursiveCrawlRequest, WebIngestFixture, assert_outside_boundary_page_excluded,
};

#[tokio::test]
#[ignore = "requires local postgres with required extensions"]
async fn recursive_crawl_same_host_respects_depth_and_excludes_external_links() -> Result<()> {
    let fixture = WebIngestFixture::create("web_ingest_recursive_same_host").await?;
    let server = web_ingest_support::WebTestServer::start().await?;

    let result = async {
        let submitted_run = fixture
            .submit_recursive_run(server.url("/recursive/seed"), "same_host", Some(1), Some(20))
            .await?;
        let (shutdown_tx, shutdown_rx) = broadcast::channel(1);
        let worker_handle = worker::spawn_ingestion_worker(fixture.state.clone(), shutdown_rx);
        let run =
            fixture.wait_for_run_terminal(submitted_run.run_id, Duration::from_secs(20)).await?;
        let pages = fixture
            .state
            .application_services
            .web_ingest
            .list_pages(&fixture.state, run.run_id)
            .await
            .context("failed to list recursive same-host pages")?;
        let documents = fixture
            .state
            .application_services
            .content
            .list_documents(&fixture.state, fixture.library_id)
            .await
            .context("failed to list recursive same-host documents")?;

        let _ = shutdown_tx.send(());
        let _ = time::timeout(Duration::from_secs(5), worker_handle).await;

        assert_eq!(run.mode, "recursive_crawl");
        assert_eq!(run.run_state, "completed_partial");
        assert_eq!(documents.len(), 4);
        assert!(pages.iter().any(|page| {
            page.normalized_url == server.url("/recursive/first")
                && page.candidate_state == "processed"
        }));
        assert!(pages.iter().any(|page| {
            page.normalized_url == server.url("/recursive/second")
                && page.candidate_state == "processed"
        }));
        assert!(pages.iter().any(|page| {
            page.normalized_url == server.url("/recursive/cycle-a")
                && page.candidate_state == "processed"
        }));
        assert_outside_boundary_page_excluded(&pages);
        assert!(!pages.iter().any(|page| {
            matches!(
                page.normalized_url.as_str(),
                value if value == server.url("/recursive/cycle-b")
                    || value == server.url("/recursive/depth-two")
            )
        }));

        Ok(())
    }
    .await;

    server.shutdown().await?;
    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires local postgres with required extensions"]
async fn recursive_crawl_allow_external_materializes_reachable_external_pages() -> Result<()> {
    let fixture = WebIngestFixture::create("web_ingest_recursive_allow_external").await?;
    let server = web_ingest_support::WebTestServer::start().await?;
    let external_server = web_ingest_support::WebTestServer::start_external().await?;

    let result = async {
        let mut seed_url = reqwest::Url::parse(&server.url("/recursive/seed"))
            .context("failed to parse recursive seed url")?;
        seed_url
            .query_pairs_mut()
            .append_pair("external", &external_server.url("/recursive/external"));

        let submitted_run = fixture
            .submit_recursive_run(seed_url.to_string(), "allow_external", Some(1), Some(20))
            .await?;
        let (shutdown_tx, shutdown_rx) = broadcast::channel(1);
        let worker_handle = worker::spawn_ingestion_worker(fixture.state.clone(), shutdown_rx);
        let run =
            fixture.wait_for_run_terminal(submitted_run.run_id, Duration::from_secs(60)).await?;
        let pages = fixture
            .state
            .application_services
            .web_ingest
            .list_pages(&fixture.state, run.run_id)
            .await
            .context("failed to list allow-external pages")?;
        let documents = fixture
            .state
            .application_services
            .content
            .list_documents(&fixture.state, fixture.library_id)
            .await
            .context("failed to list allow-external documents")?;

        let _ = shutdown_tx.send(());
        let _ = time::timeout(Duration::from_secs(5), worker_handle).await;

        assert_eq!(run.run_state, "completed");
        assert!(documents.len() >= 5);
        assert!(pages.iter().any(|page| {
            page.normalized_url == external_server.url("/recursive/external")
                && page.candidate_state == "processed"
                && page.host_classification == "external"
        }));

        Ok(())
    }
    .await;

    external_server.shutdown().await?;
    server.shutdown().await?;
    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires local postgres with required extensions"]
async fn recursive_crawl_allowlist_traverses_to_matching_urls() -> Result<()> {
    let fixture = WebIngestFixture::create("web_ingest_recursive_allowlist_traversal").await?;
    let server = web_ingest_support::WebTestServer::start().await?;

    let result = async {
        let submitted_run = fixture
            .submit_recursive_run_with_filters(FilteredRecursiveCrawlRequest {
                seed_url: server.url("/recursive/seed"),
                boundary_policy: "same_host",
                max_depth: Some(2),
                max_pages: Some(20),
                crawl_filter: WebIngestUrlFilter::default(),
                materialization_filter: WebIngestUrlFilter {
                    allow_patterns: vec![WebIngestPattern {
                        kind: "path_prefix".to_string(),
                        value: "/recursive/depth-two".to_string(),
                        source: None,
                    }],
                    block_patterns: Vec::new(),
                },
            })
            .await?;
        let (shutdown_tx, shutdown_rx) = broadcast::channel(1);
        let worker_handle = worker::spawn_ingestion_worker(fixture.state.clone(), shutdown_rx);
        let run =
            fixture.wait_for_run_terminal(submitted_run.run_id, Duration::from_secs(20)).await?;
        let pages = fixture
            .state
            .application_services
            .web_ingest
            .list_pages(&fixture.state, run.run_id)
            .await
            .context("failed to list allowlist traversal pages")?;
        let documents = fixture
            .state
            .application_services
            .content
            .list_documents(&fixture.state, fixture.library_id)
            .await
            .context("failed to list allowlist traversal documents")?;

        let _ = shutdown_tx.send(());
        let _ = time::timeout(Duration::from_secs(5), worker_handle).await;

        assert_eq!(run.run_state, "completed_partial");
        assert_eq!(documents.len(), 1);
        assert!(pages.iter().any(|page| {
            page.normalized_url == server.url("/recursive/seed")
                && page.candidate_state == "excluded"
                && page.classification_reason.as_deref() == Some("url_filter")
        }));
        assert!(pages.iter().any(|page| {
            page.normalized_url == server.url("/recursive/first")
                && page.candidate_state == "excluded"
                && page.classification_reason.as_deref() == Some("url_filter")
        }));
        assert!(pages.iter().any(|page| {
            page.normalized_url == server.url("/recursive/depth-two")
                && page.candidate_state == "processed"
        }));

        Ok(())
    }
    .await;

    server.shutdown().await?;
    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires local postgres with required extensions"]
async fn recursive_crawl_visits_each_cycle_url_once_and_terminates() -> Result<()> {
    let fixture = WebIngestFixture::create("web_ingest_recursive_cycle").await?;
    let server = web_ingest_support::WebTestServer::start().await?;

    let result = async {
        let submitted_run = fixture
            .submit_recursive_run(server.url("/recursive/seed"), "same_host", Some(3), Some(20))
            .await?;
        let (shutdown_tx, shutdown_rx) = broadcast::channel(1);
        let worker_handle = worker::spawn_ingestion_worker(fixture.state.clone(), shutdown_rx);
        let run =
            fixture.wait_for_run_terminal(submitted_run.run_id, Duration::from_secs(20)).await?;
        let pages = fixture
            .state
            .application_services
            .web_ingest
            .list_pages(&fixture.state, run.run_id)
            .await
            .context("failed to list recursive cycle pages")?;

        let _ = shutdown_tx.send(());
        let _ = time::timeout(Duration::from_secs(5), worker_handle).await;

        assert_eq!(run.run_state, "completed_partial");
        for cycle_path in ["/recursive/cycle-a", "/recursive/cycle-b"] {
            let cycle_url = server.url(cycle_path);
            let matches =
                pages.iter().filter(|page| page.normalized_url == cycle_url).collect::<Vec<_>>();
            assert_eq!(matches.len(), 1, "cycle URL must be persisted exactly once");
            assert_eq!(matches[0].candidate_state, "processed");
        }
        assert_eq!(pages.iter().filter(|page| page.candidate_state == "processed").count(), 7);
        assert_outside_boundary_page_excluded(&pages);

        Ok(())
    }
    .await;

    server.shutdown().await?;
    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires local postgres with required extensions"]
async fn recursive_crawl_keeps_redirect_alias_duplicates_without_failing_run() -> Result<()> {
    let fixture = WebIngestFixture::create("web_ingest_recursive_alias_duplicates").await?;
    let server = web_ingest_support::WebTestServer::start().await?;

    let result = async {
        let submitted_run = fixture
            .submit_recursive_run(
                server.url("/recursive/alias-seed"),
                "same_host",
                Some(2),
                Some(20),
            )
            .await?;
        let (shutdown_tx, shutdown_rx) = broadcast::channel(1);
        let worker_handle = worker::spawn_ingestion_worker(fixture.state.clone(), shutdown_rx);
        let run =
            fixture.wait_for_run_terminal(submitted_run.run_id, Duration::from_secs(20)).await?;
        let pages = fixture
            .state
            .application_services
            .web_ingest
            .list_pages(&fixture.state, run.run_id)
            .await
            .context("failed to list recursive alias pages")?;

        let _ = shutdown_tx.send(());
        let _ = time::timeout(Duration::from_secs(5), worker_handle).await;

        assert_eq!(run.run_state, "completed");
        assert!(pages.iter().any(|page| {
            page.normalized_url == server.url("/recursive/alias-direct")
                && page.candidate_state == "processed"
        }));
        assert!(pages.iter().any(|page| {
            page.normalized_url == server.url("/recursive/alias-short")
                && page.final_url.as_deref() == Some(server.url("/recursive/alias-direct").as_str())
                && page.candidate_state == "duplicate"
                && page.classification_reason.as_deref() == Some("duplicate_canonical_url")
        }));

        Ok(())
    }
    .await;

    server.shutdown().await?;
    fixture.cleanup().await?;
    result
}

async fn reject_page_job(fixture: &WebIngestFixture, seed: String) -> Result<uuid::Uuid> {
    let run = fixture.submit_recursive_run(seed, "same_host", Some(1), Some(20)).await?;
    let state = &fixture.state;
    let pool = &state.persistence.postgres;
    sqlx::query(
        "alter table ingest_job add constraint reject_page_job
         check (job_kind <> 'web_materialize_page') not valid",
    )
    .execute(pool)
    .await?;
    let web = &state.application_services.web_ingest;
    Box::pin(web.execute_recursive_discovery_job(state, run.run_id))
        .await
        .expect_err("page job insertion must fail");
    sqlx::query("alter table ingest_job drop constraint reject_page_job").execute(pool).await?;
    let counts: (i64, i64, i64, i64) = sqlx::query_as(
        "select count(*) filter (where candidate_state='eligible' and snapshot_storage_key is not null),
                count(*) filter (where candidate_state='queued'),
                (select count(*) from ops_async_operation where subject_kind='content_web_discovered_page'),
                (select count(*) from ingest_job where job_kind='web_materialize_page')
         from content_web_discovered_page where run_id=$1",
    )
    .bind(run.run_id)
    .fetch_one(pool)
    .await?;
    assert_eq!(counts, (4, 0, 0, 0), "page job failure left a partial handoff");
    Ok(run.run_id)
}

#[tokio::test]
#[ignore = "requires local postgres with required extensions"]
async fn recursive_crawl_queue_atomic_rollback_retry_and_late_failure() -> Result<()> {
    let fixture = WebIngestFixture::create("web_ingest_recursive_queue_atomic").await?;
    let server = web_ingest_support::WebTestServer::start().await?;
    let result = Box::pin(async {
        let run_id = reject_page_job(&fixture, server.url("/recursive/seed")).await?;
        let pool = &fixture.state.persistence.postgres;
        let mut state = fixture.state.clone();
        state.persistence.postgres = crate::postgres_activity::single_connection_pool(pool).await?;
        let web = &state.application_services.web_ingest;
        let retry = || Box::pin(web.execute_recursive_discovery_job(&state, run_id));
        tokio::try_join!(
            retry(),
            Box::pin(web.execute_recursive_discovery_job(&fixture.state, run_id))
        )?;
        retry().await?;
        web.fail_recursive_discovery_job(&state, run_id, "web_discovery_failed").await?;
        let queued: (i64, i64, i64, i64) = sqlx::query_as(
            "select count(distinct p.id), count(o.id), count(j.id),
                    count(*) filter (where j.queue_state='queued' and o.status='accepted')
             from content_web_ingest_run r join content_web_discovered_page p on p.run_id=r.id
             join content_mutation m on m.id=r.mutation_id
             join ops_async_operation parent on parent.id=r.async_operation_id
             left join ops_async_operation o on o.subject_id=p.id
             left join ingest_job j on j.async_operation_id=o.id
             where r.id=$1 and r.run_state='processing' and r.failure_code is null
               and m.mutation_state in ('accepted','running') and parent.status='processing'
               and p.candidate_state='queued' and p.snapshot_storage_key is not null",
        )
        .bind(run_id)
        .fetch_one(pool)
        .await?;
        assert_eq!(queued, (4, 4, 4, 4));
        state.persistence.postgres.close().await;
        let (shutdown_tx, shutdown_rx) = broadcast::channel(1);
        let worker = worker::spawn_ingestion_worker(fixture.state.clone(), shutdown_rx);
        let settled = fixture.wait_for_run_terminal(run_id, Duration::from_secs(20)).await;
        let _ = shutdown_tx.send(());
        let _ = time::timeout(Duration::from_secs(5), worker).await;
        let settled = settled?;
        assert_eq!(settled.run_state, "completed_partial");
        assert_eq!(settled.counts.processed, 4);
        Ok(())
    })
    .await;
    server.shutdown().await?;
    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires local postgres with required extensions"]
async fn cancel_run_fences_an_already_waiting_page_handoff() -> Result<()> {
    use crate::postgres_activity::{single_connection_pool, wait_for_backend_lock};
    use ironrag_backend::infra::repositories::ingest_repository;

    let fixture = WebIngestFixture::create("web_queue_cancel").await?;
    let server = web_ingest_support::WebTestServer::start().await?;
    let result = Box::pin(async {
        let run_id = reject_page_job(&fixture, server.url("/recursive/seed")).await?;
        let pool = &fixture.state.persistence.postgres;
        let mut state = fixture.state.clone();
        state.persistence.postgres = single_connection_pool(pool).await?;
        let worker_pid = sqlx::query_scalar("select pg_backend_pid()")
            .fetch_one(&state.persistence.postgres)
            .await?;
        let mut parent = pool.begin().await?;
        let blocker = sqlx::query_scalar(
            "select pg_backend_pid() from catalog_library where id=$1 for no key update",
        )
        .bind(fixture.library_id)
        .fetch_one(&mut *parent)
        .await?;
        let race = async {
            crate::postgres_activity::wait_for_blocked_query(pool, blocker, "from catalog_library")
                .await?;
            let release = async {
                wait_for_backend_lock(pool, worker_pid, "from catalog_library").await?;
                parent.commit().await?;
                Ok::<_, anyhow::Error>(())
            };
            let web = &state.application_services.web_ingest;
            let (queued, released) = tokio::join!(
                Box::pin(web.execute_recursive_discovery_job(&state, run_id)),
                release
            );
            released?;
            queued?;
            Ok::<_, anyhow::Error>(())
        };
        tokio::try_join!(
            ingest_repository::request_web_run_cancellation(
                pool,
                run_id,
                ironrag_contracts::Timestamp::now()
            ),
            race
        )?;
        let canceled: (i64, i64, i64) = sqlx::query_as(
            "select count(*) filter (where p.candidate_state='canceled'), count(o.id), count(j.id)
             from content_web_discovered_page p join content_web_ingest_run r on r.id=p.run_id
             left join ops_async_operation o on o.subject_id=p.id
             left join ingest_job j on j.async_operation_id=o.id
             where r.id=$1 and r.run_state='canceled'",
        )
        .bind(run_id)
        .fetch_one(pool)
        .await?;
        assert_eq!(canceled, (4, 0, 0));
        state.persistence.postgres.close().await;
        Ok(())
    })
    .await;
    server.shutdown().await?;
    fixture.cleanup().await?;
    result
}
