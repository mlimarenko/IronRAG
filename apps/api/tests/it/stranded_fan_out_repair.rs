//! PostgreSQL integration coverage for the stranded fan-out parent repair
//! (IRG-218).
//!
//! A batch endpoint creates one parent `ops_async_operation` and fans out to
//! children linked by `parent_async_operation_id`; the parent is the only row a
//! poller watches. The detached worker that owns its terminal transition can be
//! aborted by a release (the runtime dropping it on shutdown) or a panic,
//! leaving the parent `processing` while every child has settled. Nothing else
//! transitions a `library`-subject parent, so the operator repair must derive
//! the parent's terminal state from the persisted children.
//!
//! A reprocess parent can also outlive its admission timeout with no children.
//! Repair must distinguish that case from a worker still admitting the selection.
//!
//! Run with:
//! `cargo test -p ironrag-backend --features test-support --test it -- --ignored stranded_fan_out_repair::`

use crate::content_lifecycle_support::ContentLifecycleFixture;

use anyhow::{Context, Result};
use sqlx::PgPool;
use uuid::Uuid;

use ironrag_backend::domains::ops::DocumentBatchKind;
use ironrag_backend::infra::repositories::{
    iam_repository,
    ops_repository::{self, FanOutSettleGuard},
};
use ironrag_backend::services::maintenance::repair;

const STRANDED_FAN_OUT_OPERATION_KIND: &str = "batch_delete_documents";

/// Plants a fan-out parent in `parent_status` with one child per entry of
/// `child_statuses` — the row shape a batch endpoint leaves behind.
async fn plant_fan_out(
    fixture: &ContentLifecycleFixture,
    operation_kind: &str,
    parent_status: &str,
    child_statuses: &[&str],
) -> Result<Uuid> {
    let pool = &fixture.state.persistence.postgres;
    let parent_id = Uuid::now_v7();
    sqlx::query(
        "insert into ops_async_operation (
             id, workspace_id, library_id, operation_kind, surface_kind,
             status, subject_kind, subject_id
         ) values (
             $1, $2, $3, $4, 'rest',
             $5::ops_async_operation_status, 'library', $3
         )",
    )
    .bind(parent_id)
    .bind(fixture.workspace_id)
    .bind(fixture.library_id)
    .bind(operation_kind)
    .bind(parent_status)
    .execute(pool)
    .await
    .context("failed to plant a fan-out parent")?;
    plant_fan_out_children(fixture, parent_id, child_statuses).await?;
    Ok(parent_id)
}

async fn plant_fan_out_children(
    fixture: &ContentLifecycleFixture,
    parent_id: Uuid,
    child_statuses: &[&str],
) -> Result<()> {
    let pool = &fixture.state.persistence.postgres;
    for child_status in child_statuses {
        sqlx::query(
            "insert into ops_async_operation (
                 id, workspace_id, library_id, operation_kind, surface_kind,
                 status, subject_kind, subject_id, parent_async_operation_id
             ) values (
                 $1, $2, $3, 'delete', 'rest',
                 $4::ops_async_operation_status, 'document', $5, $6
             )",
        )
        .bind(Uuid::now_v7())
        .bind(fixture.workspace_id)
        .bind(fixture.library_id)
        .bind(child_status)
        .bind(Uuid::now_v7())
        .bind(parent_id)
        .execute(pool)
        .await
        .context("failed to plant a fan-out child")?;
    }
    Ok(())
}

async fn plant_reprocess_batch(
    fixture: &ContentLifecycleFixture,
    principal_id: Uuid,
    expected: usize,
    child_statuses: &[&str],
) -> Result<Uuid> {
    let parent = fixture
        .state
        .application_services
        .ops
        .create_document_batch_parent(
            &fixture.state,
            fixture.workspace_id,
            fixture.library_id,
            principal_id,
            expected,
            DocumentBatchKind::Reprocess { timeout: std::time::Duration::from_hours(2) },
        )
        .await?;
    assert!(parent.result_json.is_none(), "a pending operation exposes no result");
    plant_fan_out_children(fixture, parent.id, child_statuses).await?;
    Ok(parent.id)
}

async fn operation_status_and_code(
    pool: &PgPool,
    operation_id: Uuid,
) -> Result<(String, Option<String>)> {
    sqlx::query_as::<_, (String, Option<String>)>(
        "select status::text, failure_code from ops_async_operation where id = $1",
    )
    .bind(operation_id)
    .fetch_one(pool)
    .await
    .context("failed to read the fan-out parent state")
}

/// Reads a parent's status, failure code and `result_json` detail in one go.
async fn operation_state(
    pool: &PgPool,
    operation_id: Uuid,
) -> Result<(String, Option<String>, Option<serde_json::Value>)> {
    sqlx::query_as::<_, (String, Option<String>, Option<serde_json::Value>)>(
        "select status::text, failure_code, result_json from ops_async_operation where id = $1",
    )
    .bind(operation_id)
    .fetch_one(pool)
    .await
    .context("failed to read the fan-out parent state")
}

/// Reproduces the pre-IRG-218 release: a parent whose background graph step was
/// wrongly written as the operation's failure while its children succeeded.
async fn mark_parent_failed_with(
    fixture: &ContentLifecycleFixture,
    parent_id: Uuid,
    failure_code: &str,
) -> Result<()> {
    sqlx::query(
        "update ops_async_operation
            set status = 'failed'::ops_async_operation_status, failure_code = $2
          where id = $1",
    )
    .bind(parent_id)
    .bind(failure_code)
    .execute(&fixture.state.persistence.postgres)
    .await
    .context("failed to mark the fan-out parent failed")?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires local postgres service"]
async fn settles_parent_when_every_child_is_terminal() -> Result<()> {
    let fixture = ContentLifecycleFixture::create().await?;
    let result = async {
        let parent_id = plant_fan_out(
            &fixture,
            STRANDED_FAN_OUT_OPERATION_KIND,
            "processing",
            &["ready", "failed"],
        )
        .await?;

        let report = repair::reconcile_stranded_fan_out_operations(&fixture.state, false).await?;

        assert_eq!(report.candidates, 1, "the terminal fan-out must be a candidate");
        assert_eq!(report.settled, 1);
        assert_eq!(report.by_kind.len(), 1);
        assert_eq!(report.by_kind[0].operation_kind, STRANDED_FAN_OUT_OPERATION_KIND);
        assert_eq!(report.by_kind[0].operations, 1);
        let (status, failure_code) =
            operation_status_and_code(&fixture.state.persistence.postgres, parent_id).await?;
        assert_eq!(status, "failed", "a fan-out with a failed child settles failed");
        assert_eq!(
            failure_code.as_deref(),
            Some("children_failed:1/2"),
            "the aggregate names the failing child count"
        );
        Ok(())
    }
    .await;
    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires local postgres service"]
async fn settles_ready_parent_when_every_child_is_ready() -> Result<()> {
    let fixture = ContentLifecycleFixture::create().await?;
    let result = async {
        let parent_id = plant_fan_out(
            &fixture,
            STRANDED_FAN_OUT_OPERATION_KIND,
            "processing",
            &["ready", "ready"],
        )
        .await?;

        let report = repair::reconcile_stranded_fan_out_operations(&fixture.state, false).await?;

        assert_eq!(report.settled, 1);
        let (status, failure_code) =
            operation_status_and_code(&fixture.state.persistence.postgres, parent_id).await?;
        assert_eq!(status, "ready", "a fan-out with only successful children settles ready");
        assert_eq!(failure_code, None, "a ready parent carries no failure code");

        let pool = &fixture.state.persistence.postgres;
        let principal = iam_repository::create_principal(
            pool, "api_token", "Batch reprocess recovery", None,
        ).await?;
        let partial = plant_reprocess_batch(&fixture, principal.id, 2, &["ready"]).await?;
        let timeout = ops_repository::settle_fan_out_operation_from_children(
            pool, partial, Some("batch_timeout"), None, None, FanOutSettleGuard::InFlight,
        ).await?.context("timeout must settle partial selection")?;
        assert_eq!(timeout.status, "failed");
        assert_eq!(timeout.failure_code.as_deref(), Some("batch_timeout"));

        let complete = plant_reprocess_batch(&fixture, principal.id, 2, &["ready", "ready"]).await?;
        let failed = plant_reprocess_batch(&fixture, principal.id, 1, &["failed"]).await?;
        let without_receipt = plant_fan_out(
            &fixture, "batch_reprocess_documents", "processing", &["ready"],
        ).await?;
        let incomplete = plant_reprocess_batch(&fixture, principal.id, 2, &["ready"]).await?;
        sqlx::query("update ops_async_operation set result_json = result_json - 'timeoutSeconds' where id = $1")
            .bind(incomplete).execute(pool).await?;
        sqlx::query("update ops_async_operation set failure_code = 'source_unavailable' where parent_async_operation_id = $1")
            .bind(failed).execute(pool).await?;
        let recovered = repair::reconcile_stranded_fan_out_operations(&fixture.state, false).await?;
        assert_eq!(recovered.settled, 4);
        assert_eq!(operation_status_and_code(pool, complete).await?, ("ready".into(), None));
        assert_eq!(
            operation_status_and_code(pool, failed).await?,
            ("failed".into(), Some("source_unavailable".into())),
        );
        for id in [without_receipt, incomplete] {
            assert_eq!(
                operation_status_and_code(pool, id).await?,
                ("failed".into(), Some("children_unconfirmed".into())),
            );
        }

        Ok(())
    }
    .await;
    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires local postgres service"]
async fn incomplete_reprocess_waits_for_its_saved_deadline_even_without_children() -> Result<()> {
    let fixture = ContentLifecycleFixture::create().await?;
    let result = async {
        let pool = &fixture.state.persistence.postgres;
        let principal =
            iam_repository::create_principal(pool, "api_token", "Reprocess deadline", None).await?;
        let empty = plant_reprocess_batch(&fixture, principal.id, 2, &[]).await?;
        let partial = plant_reprocess_batch(&fixture, principal.id, 2, &["ready"]).await?;
        let active = plant_reprocess_batch(&fixture, principal.id, 2, &["processing"]).await?;
        let ids = [empty, partial, active];
        for (minutes, expected) in [(90, 0), (121, 2)] {
            sqlx::query(
                "update ops_async_operation set created_at = now() - make_interval(mins => $2)
                  where id = any($1)",
            )
            .bind(&ids[..])
            .bind(minutes)
            .execute(pool)
            .await?;
            let dry = repair::reconcile_stranded_fan_out_operations(&fixture.state, true).await?;
            assert_eq!((dry.candidates, dry.settled), (expected, 0));
            for id in ids {
                assert_eq!(operation_status_and_code(pool, id).await?, ("processing".into(), None));
            }
            let run = repair::reconcile_stranded_fan_out_operations(&fixture.state, false).await?;
            assert_eq!((run.candidates, run.settled), (expected, expected));
        }
        for id in [empty, partial] {
            assert_eq!(
                operation_status_and_code(pool, id).await?,
                ("failed".into(), Some("children_unconfirmed".into())),
            );
        }
        assert_eq!(operation_status_and_code(pool, active).await?, ("processing".into(), None));
        let rerun = repair::reconcile_stranded_fan_out_operations(&fixture.state, false).await?;
        assert_eq!(rerun.candidates, 0);
        Ok(())
    }
    .await;
    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires local postgres service"]
async fn repair_rechecks_children_after_concurrent_admission() -> Result<()> {
    let fixture = ContentLifecycleFixture::create().await?;
    let pool = &fixture.state.persistence.postgres;
    let principal = iam_repository::create_principal(pool, "api_token", "Batch", None).await?;
    let parent = plant_reprocess_batch(&fixture, principal.id, 1, &[]).await?;
    sqlx::query(
        "update ops_async_operation set created_at = now() - interval '3 hours' where id = $1",
    )
    .bind(parent)
    .execute(pool)
    .await?;
    let child = ops_repository::NewOpsAsyncOperation {
        workspace_id: fixture.workspace_id,
        library_id: Some(fixture.library_id),
        operation_kind: "content_mutation",
        surface_kind: "rest",
        requested_by_principal_id: Some(principal.id),
        status: "accepted",
        subject_kind: "document",
        subject_id: Some(Uuid::now_v7()),
        parent_async_operation_id: Some(parent),
        completed_at: None,
        failure_code: None,
    };
    let mut admission = pool.begin().await?;
    let accepted =
        ops_repository::create_async_operation_with_transaction(&mut admission, &child).await?;
    let writer = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_with((*pool.connect_options()).clone())
        .await?;
    let pid = sqlx::query_scalar("select pg_backend_pid()").fetch_one(&writer).await?;
    let settle = ops_repository::settle_fan_out_operation_from_children(
        &writer,
        parent,
        Some("children_unconfirmed"),
        None,
        None,
        FanOutSettleGuard::Stranded,
    );
    let commit = async {
        crate::postgres_activity::wait_for_backend_lock(pool, pid, "ops_async_operation").await?;
        admission.commit().await?;
        Ok::<_, anyhow::Error>(())
    };
    let (settled, committed) = tokio::join!(settle, commit);
    writer.close().await;
    assert!(settled?.is_none());
    committed?;
    assert_eq!(operation_status_and_code(pool, parent).await?, ("processing".into(), None));

    sqlx::query("update ops_async_operation set status = 'ready' where id = $1")
        .bind(accepted.id)
        .execute(pool)
        .await?;
    let report = repair::reconcile_stranded_fan_out_operations(&fixture.state, false).await?;
    assert_eq!(report.settled, 1);
    assert_eq!(operation_status_and_code(pool, parent).await?, ("ready".into(), None));
    let refused = ops_repository::NewOpsAsyncOperation {
        status: "failed",
        failure_code: Some("admission_refused"),
        completed_at: Some(ironrag_contracts::Timestamp::now()),
        subject_id: Some(Uuid::now_v7()),
        ..child
    };
    assert!(matches!(
        ops_repository::create_async_operation(pool, &refused).await,
        Err(sqlx::Error::RowNotFound)
    ));
    assert_eq!(ops_repository::get_async_operation_progress(pool, parent).await?.total, 1);
    fixture.cleanup().await
}

#[tokio::test]
#[ignore = "requires local postgres service"]
async fn dry_run_reports_without_writing() -> Result<()> {
    let fixture = ContentLifecycleFixture::create().await?;
    let result = async {
        let parent_id =
            plant_fan_out(&fixture, STRANDED_FAN_OUT_OPERATION_KIND, "processing", &["ready"])
                .await?;

        let report = repair::reconcile_stranded_fan_out_operations(&fixture.state, true).await?;

        assert_eq!(report.candidates, 1, "dry run must report the cohort");
        assert_eq!(report.settled, 0, "dry run must not write");
        assert!(report.dry_run);
        assert_eq!(
            operation_status_and_code(&fixture.state.persistence.postgres, parent_id).await?.0,
            "processing",
            "dry run must leave the parent stranded"
        );
        Ok(())
    }
    .await;
    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires local postgres service"]
async fn leaves_parent_with_in_flight_child_untouched() -> Result<()> {
    let fixture = ContentLifecycleFixture::create().await?;
    let result = async {
        let parent_id = plant_fan_out(
            &fixture,
            STRANDED_FAN_OUT_OPERATION_KIND,
            "processing",
            &["ready", "processing"],
        )
        .await?;

        let report = repair::reconcile_stranded_fan_out_operations(&fixture.state, false).await?;

        assert_eq!(report.candidates, 0, "a live child is not the stranded cohort");
        assert_eq!(report.settled, 0);
        assert_eq!(
            operation_status_and_code(&fixture.state.persistence.postgres, parent_id).await?.0,
            "processing"
        );
        Ok(())
    }
    .await;
    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires local postgres service"]
async fn leaves_parent_without_children_untouched() -> Result<()> {
    let fixture = ContentLifecycleFixture::create().await?;
    let result = async {
        let parent_id =
            plant_fan_out(&fixture, STRANDED_FAN_OUT_OPERATION_KIND, "processing", &[]).await?;

        let report = repair::reconcile_stranded_fan_out_operations(&fixture.state, false).await?;

        assert_eq!(report.candidates, 0, "a childless parent has no aggregate to derive");
        assert_eq!(report.settled, 0);
        assert_eq!(
            operation_status_and_code(&fixture.state.persistence.postgres, parent_id).await?.0,
            "processing"
        );
        Ok(())
    }
    .await;
    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires local postgres service"]
async fn second_run_is_idempotent() -> Result<()> {
    let fixture = ContentLifecycleFixture::create().await?;
    let result = async {
        let parent_id =
            plant_fan_out(&fixture, STRANDED_FAN_OUT_OPERATION_KIND, "processing", &["ready"])
                .await?;

        let first = repair::reconcile_stranded_fan_out_operations(&fixture.state, false).await?;
        let second = repair::reconcile_stranded_fan_out_operations(&fixture.state, false).await?;

        assert_eq!(first.settled, 1);
        assert_eq!(second.settled, 0, "the settled parent must not be a candidate again");
        assert_eq!(
            operation_status_and_code(&fixture.state.persistence.postgres, parent_id).await?.0,
            "ready"
        );
        Ok(())
    }
    .await;
    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires local postgres service"]
async fn reconciles_contradicted_outcome_parent_when_children_are_ready() -> Result<()> {
    let fixture = ContentLifecycleFixture::create().await?;
    let result = async {
        let parent_id = plant_fan_out(
            &fixture,
            STRANDED_FAN_OUT_OPERATION_KIND,
            "processing",
            &["ready", "ready"],
        )
        .await?;
        mark_parent_failed_with(&fixture, parent_id, "graph_projection_failed").await?;

        let report = repair::reconcile_contradicted_fan_out_outcomes(&fixture.state, false).await?;

        assert_eq!(report.candidates, 1, "the contradicted parent must be a candidate");
        assert_eq!(report.settled, 1);
        let (status, failure_code, detail) =
            operation_state(&fixture.state.persistence.postgres, parent_id).await?;
        assert_eq!(status, "ready", "the parent's outcome is its children's");
        assert_eq!(failure_code, None, "the background failure is not the parent's outcome");
        assert_eq!(
            detail
                .as_ref()
                .and_then(|value| value.pointer("/graph_convergence/failure_code"))
                .and_then(|value| value.as_str()),
            Some("graph_projection_failed"),
            "the background failure is kept as a detail",
        );

        let second = repair::reconcile_contradicted_fan_out_outcomes(&fixture.state, false).await?;
        assert_eq!(second.settled, 0, "the reconciled parent must not be a candidate again");
        Ok(())
    }
    .await;
    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires local postgres service"]
async fn dry_run_reports_contradicted_outcome_without_writing() -> Result<()> {
    let fixture = ContentLifecycleFixture::create().await?;
    let result = async {
        let parent_id =
            plant_fan_out(&fixture, STRANDED_FAN_OUT_OPERATION_KIND, "processing", &["ready"])
                .await?;
        mark_parent_failed_with(&fixture, parent_id, "graph_cleanup_failed").await?;

        let report = repair::reconcile_contradicted_fan_out_outcomes(&fixture.state, true).await?;

        assert_eq!(report.candidates, 1, "dry run must report the cohort");
        assert_eq!(report.settled, 0, "dry run must not write");
        assert!(report.dry_run);
        let (status, failure_code, detail) =
            operation_state(&fixture.state.persistence.postgres, parent_id).await?;
        assert_eq!(status, "failed", "dry run must leave the parent as it was");
        assert_eq!(failure_code.as_deref(), Some("graph_cleanup_failed"));
        assert_eq!(detail, None, "dry run must not write a detail");
        Ok(())
    }
    .await;
    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires local postgres service"]
async fn leaves_contradicted_parent_with_a_failed_child_untouched() -> Result<()> {
    let fixture = ContentLifecycleFixture::create().await?;
    let result = async {
        let parent_id = plant_fan_out(
            &fixture,
            STRANDED_FAN_OUT_OPERATION_KIND,
            "processing",
            &["ready", "failed"],
        )
        .await?;
        mark_parent_failed_with(&fixture, parent_id, "graph_projection_failed").await?;

        let report = repair::reconcile_contradicted_fan_out_outcomes(&fixture.state, false).await?;

        assert_eq!(report.candidates, 0, "a parent whose child really failed is not contradicted");
        assert_eq!(report.settled, 0);
        let (status, failure_code, _detail) =
            operation_state(&fixture.state.persistence.postgres, parent_id).await?;
        assert_eq!(status, "failed");
        assert_eq!(failure_code.as_deref(), Some("graph_projection_failed"));
        Ok(())
    }
    .await;
    fixture.cleanup().await?;
    result
}
