use crate::{web_ingest_fixture, web_ingest_support};

use anyhow::{Context, Result};
use std::time::Duration;
use tokio::{sync::broadcast, time};

use ironrag_backend::{infra::repositories::ingest_repository, services::ingest::worker};

use web_ingest_fixture::{WebIngestFixture, assert_outside_boundary_page_excluded};

#[tokio::test]
#[ignore = "requires local postgres with required extensions"]
async fn canceling_discovery_before_start_settles_the_whole_unclaimed_seed() -> Result<()> {
    let fixture = WebIngestFixture::create("web_cancel_seed").await?;
    let result = async {
        let state = &fixture.state;
        let pool =
            crate::postgres_activity::single_connection_pool(&state.persistence.postgres).await?;
        for (recursive, paused) in [(false, false), (true, false), (false, true), (true, true)] {
            let url = format!("https://example.com/seed?pause={paused}");
            let run = if recursive {
                fixture.submit_recursive_run(url, "same_host", Some(1), Some(20)).await?
            } else {
                fixture.submit_single_page_run(url).await?
            };
            let job_id = sqlx::query_scalar(
                "select id from ingest_job where mutation_id=$1 and job_kind='web_discovery'",
            )
            .bind(run.mutation_id)
            .fetch_one(&pool)
            .await?;
            if paused {
                state.application_services.ingest.pause_job(state, job_id).await?;
            }
            let job = state.application_services.ingest.get_job(state, job_id).await?;
            let mut stale = job.clone();
            stale.job_kind = "content_mutation".into();
            assert_eq!(ingest_repository::cancel_ingest_job(&pool, &stale).await?, 0);
            assert_eq!(ingest_repository::cancel_ingest_job(&pool, &job).await?, 1);
            let settled: bool = sqlx::query_scalar(
                "select j.queue_state='canceled' and r.run_state='canceled'
                     and m.mutation_state='canceled' and o.status='canceled'
                     and p.candidate_state='canceled' and p.mutation_item_id is null
                     and p.classification_reason='cancel_requested'
                     and r.completed_at=m.completed_at and r.completed_at=o.completed_at
                 from content_web_ingest_run r join content_mutation m on m.id=r.mutation_id
                 join content_web_discovered_page p on p.run_id=r.id
                 join ops_async_operation o on o.id=r.async_operation_id
                 join ingest_job j on j.async_operation_id=o.id where r.id=$1",
            )
            .bind(run.run_id)
            .fetch_one(&pool)
            .await?;
            assert!(settled, "cancel left an unowned web import");
            assert_eq!(ingest_repository::cancel_ingest_job(&pool, &job).await?, 0);
        }
        pool.close().await;
        Ok(())
    }
    .await;
    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires local postgres with required extensions"]
async fn cancel_discovery_between_a_filtered_seed_and_its_first_link() -> Result<()> {
    use ironrag_backend::shared::web::ingest::WebRunState;

    let fixture = WebIngestFixture::create("web_filtered_seed").await?;
    let result = async {
        let state = &fixture.state;
        let pool = &state.persistence.postgres;
        let run = fixture
            .submit_recursive_run("https://example.com/seed".into(), "same_host", Some(1), Some(20))
            .await?;
        let job_id = sqlx::query_scalar("select id from ingest_job where mutation_id=$1")
            .bind(run.mutation_id)
            .fetch_one(pool)
            .await?;
        ingest_repository::claim_queued_ingest_job_by_id(pool, job_id, "lease", "worker")
            .await?
            .context("missing discovery job")?;
        ingest_repository::advance_web_ingest_run(pool, run.run_id, WebRunState::Discovering)
            .await?;
        sqlx::query(
            "update content_web_discovered_page
             set candidate_state='excluded', classification_reason='url_filter' where run_id=$1",
        )
        .bind(run.run_id)
        .execute(pool)
        .await?;
        let job = state.application_services.ingest.get_job(state, job_id).await?;
        assert_eq!(ingest_repository::cancel_ingest_job(pool, &job).await?, 1);
        let closed: bool = sqlx::query_scalar(
            "select j.queue_state='canceled' and r.run_state='canceled'
                 and r.cancel_requested_at is not null and m.mutation_state='canceled'
                 and o.status='canceled' and p.candidate_state='excluded'
                 and p.classification_reason='url_filter'
             from content_web_ingest_run r join content_mutation m on m.id=r.mutation_id
             join content_web_discovered_page p on p.run_id=r.id
             join ops_async_operation o on o.id=r.async_operation_id
             join ingest_job j on j.async_operation_id=o.id where r.id=$1",
        )
        .bind(run.run_id)
        .fetch_one(pool)
        .await?;
        assert!(closed);
        Ok(())
    }
    .await;
    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires local postgres with required extensions"]
async fn partial_handoff_preserves_the_page_owner_and_the_aggregate_outcome() -> Result<()> {
    let fixture = WebIngestFixture::create("web_partial_cancel").await?;
    let server = web_ingest_support::WebTestServer::start().await?;
    let result = Box::pin(async {
        let state = &fixture.state;
        let pool = &state.persistence.postgres;
        let web = &state.application_services.web_ingest;
        let ingest = &state.application_services.ingest;
        sqlx::query(
            "create unique index reject_second_page on ingest_job (library_id)
             where job_kind='web_materialize_page' and queue_state='queued'",
        )
        .execute(pool)
        .await?;
        for fail_discovery in [false, true] {
            let run = fixture
                .submit_recursive_run(
                    server.url(&format!("/recursive/seed?fail={fail_discovery}")),
                    "same_host",
                    Some(1),
                    Some(20),
                )
                .await?;
            assert!(
                Box::pin(web.execute_recursive_discovery_job(state, run.run_id)).await.is_err()
            );
            let (page_job, key) = sqlx::query_as::<_, (uuid::Uuid, String)>(
                "select j.id,p.snapshot_storage_key from content_web_discovered_page p
                 join ops_async_operation o on o.subject_id=p.id
                 join ingest_job j on j.async_operation_id=o.id
                 where p.run_id=$1 and p.candidate_state='queued' and j.queue_state='queued'",
            )
            .bind(run.run_id)
            .fetch_one(pool)
            .await?;
            let page = ingest.get_job(state, page_job).await?;
            let remaining: i64 = sqlx::query_scalar(
                "select count(*) from content_web_discovered_page
                 where run_id=$1 and candidate_state='eligible'",
            )
            .bind(run.run_id)
            .fetch_one(pool)
            .await?;
            assert!(remaining > 0, "the failed handoff must not consume the next page");
            if fail_discovery {
                web.fail_recursive_discovery_job(state, run.run_id, "web_discovery_failed").await?;
            } else {
                let id = sqlx::query_scalar("select id from ingest_job where mutation_id=$1")
                    .bind(run.mutation_id)
                    .fetch_one(pool)
                    .await?;
                let discovery = ingest.get_job(state, id).await?;
                assert_eq!(ingest_repository::cancel_ingest_job(pool, &discovery).await?, 1);
                Box::pin(web.execute_recursive_discovery_job(state, run.run_id)).await?;
                let counts = ingest_repository::get_web_run_counts(pool, run.run_id).await?;
                assert_eq!((counts.queued, counts.canceled), (1, remaining));
            }
            let parent = || {
                sqlx::query_as::<
                    _,
                    (String, String, String, Option<chrono::DateTime<chrono::Utc>>, Option<String>),
                >(
                    "select r.run_state::text,m.mutation_state::text,o.status::text,
                        r.completed_at,r.failure_code
                 from content_web_ingest_run r join content_mutation m on r.mutation_id=m.id
                 join ops_async_operation o on r.async_operation_id=o.id
                 where r.id=$1 and r.cancel_requested_at is null",
                )
                .bind(run.run_id)
                .fetch_one(pool)
            };
            let before = parent().await?;
            assert_eq!(before.0, if fail_discovery { "failed" } else { "processing" });
            assert_eq!(ingest_repository::cancel_ingest_job(pool, &page).await?, 1);
            let preserved: bool = sqlx::query_scalar(
                "select j.queue_state='canceled' and o.status='canceled'
                        and p.candidate_state='canceled' and p.snapshot_storage_key=$2
                        and p.mutation_item_id is null
                 from ingest_job j join ops_async_operation o on j.async_operation_id=o.id
                 join content_web_discovered_page p on p.id=o.subject_id where j.id=$1",
            )
            .bind(page.id)
            .bind(key)
            .fetch_one(pool)
            .await?;
            assert!(preserved);
            let after = parent().await?;
            if fail_discovery {
                assert_eq!(before, after);
            } else {
                assert_eq!(
                    (after.0.as_str(), after.1.as_str(), after.2.as_str()),
                    ("canceled", "canceled", "canceled")
                );
                assert!(after.3.is_some());
            }
        }
        Ok(())
    })
    .await;
    server.shutdown().await?;
    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires local postgres with required extensions"]
async fn page_cancel_is_atomic_and_does_not_cancel_siblings_or_their_parent() -> Result<()> {
    let fixture = WebIngestFixture::create("web_cancel_page").await?;
    let server = web_ingest_support::WebTestServer::start().await?;
    let result = Box::pin(async {
        let state = &fixture.state;
        let pool = &state.persistence.postgres;
        let web = &state.application_services.web_ingest;
        let run = fixture
            .submit_recursive_run(server.url("/recursive/seed"), "same_host", Some(1), Some(20))
            .await?;
        Box::pin(web.execute_recursive_discovery_job(state, run.run_id)).await?;
        let jobs = state
            .application_services
            .ingest
            .list_jobs(state, Some(fixture.workspace_id), Some(fixture.library_id))
            .await?;
        let discovery =
            jobs.iter().find(|job| job.job_kind == "web_discovery").context("missing discovery")?;
        assert_eq!(ingest_repository::cancel_ingest_job(pool, discovery).await?, 0);
        let pages: Vec<_> =
            jobs.iter().filter(|job| job.job_kind == "web_materialize_page").collect();
        assert!(pages.len() > 1);
        let first = pages[0];
        let states = || {
            sqlx::query_as::<_, (String, String, String, String, String)>(
                "select j.queue_state::text, o.status::text, p.candidate_state::text,
                    r.run_state::text, parent.status::text
             from ingest_job j join ops_async_operation o on o.id=j.async_operation_id
             join content_web_discovered_page p on p.id=o.subject_id
             join content_web_ingest_run r on r.id=p.run_id
             join ops_async_operation parent on parent.id=r.async_operation_id
             where j.id=$1 and r.id=$2 and r.cancel_requested_at is null",
            )
            .bind(first.id)
            .bind(run.run_id)
            .fetch_one(pool)
        };
        let before = states().await?;
        sqlx::query(
            "alter table ops_async_operation add constraint reject_page_cancel
             check (status <> 'canceled') not valid",
        )
        .execute(pool)
        .await?;
        let err = ingest_repository::cancel_ingest_job(pool, first)
            .await
            .expect_err("rejected page operation");
        assert_eq!(
            err.downcast_ref::<sqlx::Error>()
                .and_then(sqlx::Error::as_database_error)
                .and_then(|db| db.constraint()),
            Some("reject_page_cancel")
        );
        assert_eq!(states().await?, before);
        sqlx::query("alter table ops_async_operation drop constraint reject_page_cancel")
            .execute(pool)
            .await?;
        assert_eq!(ingest_repository::cancel_ingest_job(pool, first).await?, 1);
        assert_eq!(
            states().await?,
            (
                "canceled".into(),
                "canceled".into(),
                "canceled".into(),
                "processing".into(),
                "processing".into()
            )
        );
        assert_eq!(
            ingest_repository::get_web_run_counts(pool, run.run_id).await?.queued,
            i64::try_from(pages.len() - 1)?
        );
        state.application_services.ingest.pause_job(state, pages[1].id).await?;
        web.cancel_run(state, run.run_id).await?;
        let open: i64 = sqlx::query_scalar(
            "select count(*) from ingest_job j
             join ops_async_operation o on o.id=j.async_operation_id
             where j.library_id=$1 and (j.queue_state <> 'canceled' or o.status <> 'canceled')",
        )
        .bind(fixture.library_id)
        .fetch_one(pool)
        .await?;
        assert_eq!(open, 0);
        Ok(())
    })
    .await;
    server.shutdown().await?;
    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires local postgres with required extensions"]
async fn recursive_run_surfaces_mixed_page_outcomes_with_truthful_partial_counts() -> Result<()> {
    let fixture = WebIngestFixture::create("web_ingest_visibility_mixed").await?;
    let server = web_ingest_support::WebTestServer::start().await?;

    let result = async {
        let mut seed_url =
            reqwest::Url::parse(&server.url("/recursive/seed")).context("parse recursive seed")?;
        seed_url.query_pairs_mut().append_pair("broken", "1").append_pair("unsupported", "1");

        let submitted_run = fixture
            .submit_recursive_run(seed_url.to_string(), "same_host", Some(1), Some(20))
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
            .context("failed to list visibility pages")?;
        let documents = fixture
            .state
            .application_services
            .content
            .list_documents(&fixture.state, fixture.library_id)
            .await
            .context("failed to list visibility documents")?;

        let _ = shutdown_tx.send(());
        let _ = time::timeout(Duration::from_secs(5), worker_handle).await;

        assert_eq!(run.run_state, "completed_partial");
        assert_eq!(run.counts.discovered, 7);
        assert_eq!(run.counts.eligible, 5);
        assert_eq!(run.counts.processed, 4);
        assert_eq!(run.counts.failed, 1);
        assert_eq!(run.counts.blocked, 1);
        assert_eq!(run.counts.excluded, 1);
        assert_eq!(run.counts.canceled, 0);
        assert_eq!(usize::try_from(run.counts.discovered)?, pages.len());
        assert_eq!(
            run.counts.discovered,
            run.counts.processed
                + run.counts.duplicates
                + run.counts.excluded
                + run.counts.blocked
                + run.counts.failed
                + run.counts.canceled
        );
        assert_eq!(documents.len(), 4);

        assert!(pages.iter().any(|page| {
            page.normalized_url == server.url("/unsupported.bin")
                && page.candidate_state == "failed"
                && page.classification_reason.as_deref() == Some("unsupported_content")
        }));
        assert!(pages.iter().any(|page| {
            page.normalized_url == server.url("/recursive/missing")
                && page.candidate_state == "blocked"
                && page.classification_reason.as_deref() == Some("inaccessible")
        }));
        assert!(
            pages.iter().all(|page| page.normalized_url != server.url("/recursive/depth-two")),
            "the crawler must not admit children after reaching max_depth"
        );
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
async fn cancel_requested_during_discovery_stops_new_admission_and_marks_seed_canceled()
-> Result<()> {
    let fixture = WebIngestFixture::create("web_ingest_visibility_cancel").await?;
    let server = web_ingest_support::WebTestServer::start().await?;

    let result = async {
        let mut seed_url =
            reqwest::Url::parse(&server.url("/recursive/seed")).context("parse recursive seed")?;
        seed_url.query_pairs_mut().append_pair("sleepMs", "800");

        let submitted_run = fixture
            .submit_recursive_run(seed_url.to_string(), "same_host", Some(1), Some(20))
            .await?;
        let (shutdown_tx, shutdown_rx) = broadcast::channel(1);
        let worker_handle = worker::spawn_ingestion_worker(fixture.state.clone(), shutdown_rx);

        time::sleep(Duration::from_millis(100)).await;
        let _ = fixture
            .state
            .application_services
            .web_ingest
            .cancel_run(&fixture.state, submitted_run.run_id)
            .await
            .context("failed to request recursive cancel")?;

        let run =
            fixture.wait_for_run_terminal(submitted_run.run_id, Duration::from_secs(20)).await?;
        let pages = fixture
            .state
            .application_services
            .web_ingest
            .list_pages(&fixture.state, run.run_id)
            .await
            .context("failed to list canceled visibility pages")?;
        let jobs = fixture
            .state
            .application_services
            .ingest
            .list_jobs(&fixture.state, Some(fixture.workspace_id), Some(fixture.library_id))
            .await
            .context("failed to list authoritative jobs for canceled run")?;

        let _ = shutdown_tx.send(());
        let _ = time::timeout(Duration::from_secs(5), worker_handle).await;

        assert_eq!(run.run_state, "canceled");
        assert_eq!(run.counts.discovered, 1);
        assert_eq!(run.counts.eligible, 1);
        assert_eq!(run.counts.processed, 0);
        assert_eq!(run.counts.queued, 0);
        assert_eq!(run.counts.processing, 0);
        assert_eq!(run.counts.canceled, 1);
        assert_eq!(pages.len(), 1);
        assert_eq!(pages[0].candidate_state, "canceled");
        assert_eq!(pages[0].classification_reason.as_deref(), Some("cancel_requested"));
        assert_eq!(jobs.iter().filter(|job| job.job_kind == "web_discovery").count(), 1);
        assert_eq!(jobs.iter().filter(|job| job.job_kind == "web_materialize_page").count(), 0);

        Ok(())
    }
    .await;

    server.shutdown().await?;
    fixture.cleanup().await?;
    result
}
