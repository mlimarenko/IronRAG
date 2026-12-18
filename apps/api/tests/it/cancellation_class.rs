//! PostgreSQL integration tests for retries, cancellation and detached work.

use std::{error::Error, time::Duration};

use anyhow::Context;
use axum::{Json, extract::State};
use sha2::{Digest, Sha256};
use sqlx::postgres::PgPool;
use uuid::Uuid;

use ironrag_backend::{
    domains::{iam::PrincipalKind, ops::DocumentBatchKind},
    infra::repositories::{
        iam_repository::{self, SystemRole},
        ingest_repository::{self, CancelDisposition},
        runtime_graph_repository,
    },
    interfaces::http::{
        auth::{AuthContext, AuthTokenKind},
        content::batch::{
            BatchCancelRequest, BatchDocumentOperation, batch_cancel_documents,
            reprocess_single_document, spawn_batch_delete_worker_for_test,
        },
        ops::{BulkIngestQueueActionRequest, IngestQueueBulkAction, bulk_ingest_queue_action},
        router_support::ApiError,
    },
    services::content::{
        service::{
            ContentMutationAdmission, CreateDocumentCommand, CreateRevisionCommand,
            PromoteHeadCommand, UploadInlineDocumentCommand,
        },
        storage::ContentStorageService,
    },
    shared::cancellation::{graph_convergence_fault, one_shot_pause_probe},
};

use crate::content_lifecycle_support::ContentLifecycleFixture;
use crate::postgres_activity::single_connection_pool;

#[tokio::test]
#[ignore = "requires local postgres with required extensions"]
async fn suppressed_historical_sources_are_not_downloadable() -> anyhow::Result<()> {
    use ironrag_backend::interfaces::http::content::source_download::{
        SourceDownloadQuery, SourceRepresentation, download_document_source,
    };
    let fixture = ContentLifecycleFixture::create().await?;
    let result = async {
        let document_id = create_reprocessable_document(&fixture).await?;
        let old_revision_id = fixture
            .state
            .application_services
            .content
            .get_document_head(&fixture.state, document_id)
            .await?
            .and_then(|head| head.readable_revision_id)
            .context("base head missing")?;
        let principal_id = create_reprocess_principal(&fixture).await?;
        let mut auth = admin_auth(fixture.workspace_id);
        auth.principal_id = principal_id;
        let readable_response = Box::pin(download_document_source(
            auth.clone(),
            State(fixture.state.clone()),
            axum::extract::Path(document_id),
            axum::extract::Query(SourceDownloadQuery {
                revision_id: Some(old_revision_id),
                representation: None,
            }),
        ))
        .await?;
        assert_eq!(readable_response.status(), axum::http::StatusCode::OK);
        accept_document_visibility_intent(&fixture, document_id, principal_id).await?;
        for representation in [None, Some(SourceRepresentation::EditorMarkdown)] {
            let response = Box::pin(download_document_source(
                auth.clone(),
                State(fixture.state.clone()),
                axum::extract::Path(document_id),
                axum::extract::Query(SourceDownloadQuery {
                    revision_id: Some(old_revision_id),
                    representation,
                }),
            ))
            .await;
            use axum::response::IntoResponse;
            let error = response.expect_err("suppressed historical bytes must not be downloadable");
            assert_eq!(error.into_response().status(), axum::http::StatusCode::NOT_FOUND);
        }
        Ok(())
    }
    .await;
    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires local postgres with required extensions"]
async fn protected_reprocess_http_cannot_release_independent_intent() -> anyhow::Result<()> {
    let fixture = ContentLifecycleFixture::create().await?;
    let result = async {
        for idempotency_key in [None, Some("protected-retry")] {
            let document_id = create_reprocessable_document(&fixture).await?;
            let mut auth = admin_auth(fixture.workspace_id);
            auth.principal_id = create_reprocess_principal(&fixture).await?;
            let intent_id = accept_document_visibility_intent(&fixture, document_id, auth.principal_id).await?;
            let before: i64 = sqlx::query_scalar("select count(*) from content_mutation")
                .fetch_one(&fixture.state.persistence.postgres).await?;
            let payload = serde_json::from_value(serde_json::json!({"idempotencyKey": idempotency_key}))?;
            let error =
                Box::pin(ironrag_backend::interfaces::http::content::reprocess_document(
                    auth,
                    State(fixture.state.clone()),
                    axum::extract::Path(document_id),
                    Json(payload),
                ))
                .await.expect_err("reprocess cannot claim a protected replacement without its intent binding");
            assert!(matches!(error, ironrag_backend::interfaces::http::router_support::ApiError::VisibilityIntentRequired(_)));
            let (current_intent, readable): (Uuid, Option<Uuid>) = sqlx::query_as(
                "select h.visibility_intent_id, h.readable_revision_id
                  from content_document_head h
                  where h.document_id = $1",
            )
            .bind(document_id)
            .fetch_one(&fixture.state.persistence.postgres)
            .await?;
            assert_eq!(current_intent, intent_id, "reprocess must retain the independent obligation");
            assert_eq!(readable, None);
            let after: i64 = sqlx::query_scalar("select count(*) from content_mutation")
                .fetch_one(&fixture.state.persistence.postgres).await?;
            assert_eq!(after, before, "rejected protected reprocess admits no payload mutation");
        }
        Ok(())
    }
    .await;
    fixture.cleanup().await?;
    result
}

async fn accept_document_visibility_intent(
    fixture: &ContentLifecycleFixture,
    document_id: Uuid,
    principal_id: Uuid,
) -> anyhow::Result<Uuid> {
    use ironrag_backend::infra::repositories::admission_repository::{
        VisibilityAdmissionRequest, admit_visibility_intent_with_failpoint,
    };
    let request = VisibilityAdmissionRequest {
        workspace_id: fixture.workspace_id,
        library_id: fixture.library_id,
        document_id,
        requested_by_principal_id: Some(principal_id),
        request_surface: "rest".to_owned(),
        intent: ironrag_contracts::documents::CreateVisibilityIntentRequest {
            idempotency_key: format!("observed-denial-{document_id}"),
            source_identity: "cancellation-source".to_owned(),
            materialization_token: None,
            replacement: ironrag_contracts::documents::ReplacementIdentity {
                checksum: format!("sha256:{}", "a".repeat(64)),
                byte_size: 0,
                mime_type: "text/plain".to_owned(),
                file_name: "safe-replacement.txt".to_owned(),
                title: None,
                language_code: None,
                source_uri: None,
                document_hint: None,
            },
        },
    };
    Ok(admit_visibility_intent_with_failpoint(&fixture.state.persistence.postgres, &request, None)
        .await?
        .into_bundle()
        .receipt
        .visibility_intent_id)
}

/// A system administrator sufficient for both `POLICY_USAGE_READ` and the
/// library/document write policies the handlers check.
fn admin_auth(workspace_id: Uuid) -> AuthContext {
    AuthContext {
        token_id: Uuid::now_v7(),
        principal_id: Uuid::now_v7(),
        parent_principal_id: None,
        workspace_id: Some(workspace_id),
        token_kind: AuthTokenKind::Principal(PrincipalKind::ApiToken, 1),
        scopes: vec!["workspace_admin".to_string()],
        grants: Vec::new(),
        workspace_memberships: Vec::new(),
        visible_workspace_ids: [workspace_id].into_iter().collect(),
        is_system_admin: true,
        system_role: Some(SystemRole::Admin),
    }
}

/// Creates an uploaded document with a persisted source blob and a readable
/// base revision, so `reprocess_single_document` can resolve a reprocess source.
async fn create_reprocessable_document(fixture: &ContentLifecycleFixture) -> anyhow::Result<Uuid> {
    let workspace_id = fixture.workspace_id;
    let library_id = fixture.library_id;
    let document = fixture
        .state
        .application_services
        .content
        .create_document(
            &fixture.state,
            CreateDocumentCommand {
                workspace_id,
                library_id,
                external_key: Some(format!("irg203-cancel-{}", Uuid::now_v7())),
                file_name: Some("reprocess-base.txt".to_string()),
                created_by_principal_id: None,
                parent_external_key: None,
            },
        )
        .await
        .context("failed to create the reprocess base document")?;
    let document_id = document.id;

    let base_text = "line one\nline two\n";
    let base_checksum = format!("sha256:{}", hex::encode(Sha256::digest(base_text.as_bytes())));
    let storage_key = fixture
        .state
        .content_storage
        .persist_revision_source(
            workspace_id,
            library_id,
            "reprocess-base.txt",
            &base_checksum,
            base_text.as_bytes(),
        )
        .await
        .context("failed to persist the reprocess base source bytes")?;
    let base_revision = crate::content_lifecycle_support::create_imported_revision(
        &fixture.state,
        CreateRevisionCommand {
            document_id,
            content_source_kind: "upload".to_string(),
            checksum: base_checksum,
            mime_type: "text/plain".to_string(),
            byte_size: i64::try_from(base_text.len()).unwrap_or(i64::MAX),
            title: Some("reprocess-base.txt".to_string()),
            language_code: None,
            source_uri: Some("upload://reprocess-base.txt".to_string()),
            document_hint: None,
            storage_key: Some(storage_key),
            created_by_principal_id: None,
        },
        "reprocess-base.txt",
    )
    .await
    .context("failed to create the reprocess base revision")?;
    fixture
        .state
        .application_services
        .knowledge
        .set_revision_extract_state(
            &fixture.state,
            base_revision.id,
            "ready",
            Some(base_text),
            Some("sha256:irg203-base"),
        )
        .await
        .context("failed to make the reprocess base revision readable")?;
    fixture
        .state
        .application_services
        .content
        .promote_document_head(
            &fixture.state,
            PromoteHeadCommand {
                publishing_mutation_item_id: crate::content_lifecycle_support::publication_item(
                    &fixture.state.persistence.postgres,
                    base_revision.id,
                    "reprocess-base.txt",
                )
                .await?,
                document_id,
                active_revision_id: Some(base_revision.id),
                readable_revision_id: Some(base_revision.id),
                latest_mutation_id: None,
                latest_successful_attempt_id: None,
            },
        )
        .await
        .context("failed to promote the reprocess base head")?;
    Ok(document_id)
}

/// Creates the `iam_principal` the reprocess admissions must reference.
///
/// The admission persists `content_mutation.requested_by_principal_id`, which
/// is `content_mutation_requested_by_principal_id_fkey` -> `iam_principal(id)`.
/// A synthetic id fails admission with a foreign-key violation
/// (`map_admission_database_error` -> "references a resource that no longer
/// exists") before any mutation exists.
async fn create_reprocess_principal(fixture: &ContentLifecycleFixture) -> anyhow::Result<Uuid> {
    let principal = iam_repository::create_principal(
        &fixture.state.persistence.postgres,
        "user",
        "IRG-203 cancellation principal",
        None,
    )
    .await
    .context("failed to create the reprocess principal")?;
    Ok(principal.id)
}

/// Counts the non-terminal leftovers a caller abort could strand: head
/// mutations still accepted/running, jobs still queued/leased/paused, and
/// attempts still leased/running.
async fn non_terminal_leftovers(
    pool: &PgPool,
    document_id: Uuid,
) -> anyhow::Result<(i64, i64, i64)> {
    let mutations = sqlx::query_scalar::<_, i64>(
        "select count(*)::bigint
         from content_mutation m
         join content_mutation_item mi on mi.mutation_id = m.id
         where mi.document_id = $1
           and m.mutation_state in ('accepted', 'running')",
    )
    .bind(document_id)
    .fetch_one(pool)
    .await
    .context("failed to count non-terminal mutations")?;
    let jobs = sqlx::query_scalar::<_, i64>(
        "select count(*)::bigint
         from ingest_job
         where knowledge_document_id = $1
           and queue_state in ('queued', 'leased', 'paused')",
    )
    .bind(document_id)
    .fetch_one(pool)
    .await
    .context("failed to count non-terminal jobs")?;
    let attempts = sqlx::query_scalar::<_, i64>(
        "select count(*)::bigint
         from ingest_attempt a
         join ingest_job j on j.id = a.job_id
         where j.knowledge_document_id = $1
           and a.attempt_state in ('leased', 'running')",
    )
    .bind(document_id)
    .fetch_one(pool)
    .await
    .context("failed to count non-terminal attempts")?;
    Ok((mutations, jobs, attempts))
}

async fn mutation_state(pool: &PgPool, mutation_id: Uuid) -> anyhow::Result<String> {
    sqlx::query_scalar::<_, String>(
        "select mutation_state::text from content_mutation where id = $1",
    )
    .bind(mutation_id)
    .fetch_one(pool)
    .await
    .context("failed to read the mutation state")
}

fn reset_and_admission_finished(original_state: &str, replacement_admitted: bool) -> bool {
    original_state != "accepted" && original_state != "running" && replacement_admitted
}

#[test]
fn reset_completion_requires_the_replacement_admission() {
    for (state, admitted, expected) in [
        ("accepted", false, false),
        ("accepted", true, false),
        ("running", true, false),
        ("failed", false, false),
        ("failed", true, true),
        ("canceled", true, true),
        ("applied", true, true),
    ] {
        assert_eq!(
            reset_and_admission_finished(state, admitted),
            expected,
            "original={state}, replacement_admitted={admitted}",
        );
    }
}

/// The detached retry must commit both changes even if the caller disconnects.
async fn wait_for_reset_and_admission(
    pool: &PgPool,
    mutation_id: Uuid,
    document_id: Uuid,
    timeout: Duration,
) -> anyhow::Result<()> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let (state, admitted) = sqlx::query_as::<_, (String, bool)>(
            "select original.mutation_state::text,
                    exists (
                        select 1
                        from content_mutation replacement
                        join content_mutation_item item on item.mutation_id = replacement.id
                        where item.document_id = $2
                          and replacement.id <> original.id
                          and replacement.mutation_state in ('accepted', 'running')
                    )
             from content_mutation original
             where original.id = $1",
        )
        .bind(mutation_id)
        .bind(document_id)
        .fetch_one(pool)
        .await
        .context("failed to read the reset and replacement admission state")?;
        if reset_and_admission_finished(&state, admitted) {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            anyhow::bail!(
                "reprocess did not complete: original mutation {mutation_id} is {state}, replacement_admitted={admitted}"
            );
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

async fn wait_for_every_job_state(
    pool: &PgPool,
    job_ids: &[Uuid],
    expected: &str,
    timeout: Duration,
) -> anyhow::Result<()> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let mut observed = Vec::with_capacity(job_ids.len());
        for job_id in job_ids {
            let state = sqlx::query_scalar::<_, String>(
                "select queue_state::text from ingest_job where id = $1",
            )
            .bind(job_id)
            .fetch_one(pool)
            .await
            .context("failed to read a job queue_state")?;
            observed.push(state);
        }
        if observed.iter().all(|state| state == expected) {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            anyhow::bail!("jobs did not all reach {expected}; last observed: {observed:?}");
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// Bounded wait for every ingest job that belongs to one document to reach
/// `expected`. Used by the batch-cancel test, which does not know the job ids
/// upfront (the reprocess admission creates them).
async fn wait_for_document_jobs_state(
    pool: &PgPool,
    document_id: Uuid,
    expected: &str,
    timeout: Duration,
) -> anyhow::Result<()> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let observed: Vec<String> = sqlx::query_scalar(
            "select queue_state::text from ingest_job where knowledge_document_id = $1",
        )
        .bind(document_id)
        .fetch_all(pool)
        .await
        .context("failed to read the document's job queue states")?;
        if !observed.is_empty() && observed.iter().all(|state| state == expected) {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            anyhow::bail!(
                "document {document_id} jobs did not all reach {expected}; last observed: {observed:?}"
            );
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// Counts the non-terminal tracking parents of one batch endpoint in a
/// workspace. Scoped to `parent_async_operation_id IS NULL` and the endpoint's
/// `operation_kind` so the child `content_mutation` operations the reprocess
/// admission legitimately leaves `accepted` (no ingest worker runs in this
/// lane) are not miscounted.
async fn non_terminal_parent_ops_count(
    pool: &PgPool,
    workspace_id: Uuid,
    operation_kind: &str,
) -> anyhow::Result<i64> {
    sqlx::query_scalar::<_, i64>(
        "select count(*)::bigint
         from ops_async_operation
         where workspace_id = $1
           and operation_kind = $2
           and parent_async_operation_id is null
           and status in ('accepted', 'processing')",
    )
    .bind(workspace_id)
    .bind(operation_kind)
    .fetch_one(pool)
    .await
    .context("failed to count non-terminal parent operations")
}

/// Bounded wait until the endpoint's tracking parent has reached a terminal
/// state. Asserting immediately after the fan-out would race the finalize.
async fn wait_for_no_non_terminal_parent_ops(
    pool: &PgPool,
    workspace_id: Uuid,
    operation_kind: &str,
    timeout: Duration,
) -> anyhow::Result<()> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if non_terminal_parent_ops_count(pool, workspace_id, operation_kind).await? == 0 {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            let left = non_terminal_parent_ops_count(pool, workspace_id, operation_kind).await?;
            anyhow::bail!(
                "{operation_kind} left {left} non-terminal parent operation(s) after the caller abort"
            );
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

#[tokio::test]
#[ignore = "requires local postgres with required extensions"]
async fn reprocess_admits_stored_bytes_without_current_head()
-> Result<(), Box<dyn Error + Send + Sync>> {
    let fixture = ContentLifecycleFixture::create().await?;
    let result = async {
        let document_id = create_reprocessable_document(&fixture).await?;
        let principal_id = create_reprocess_principal(&fixture).await?;
        let pool = &fixture.state.persistence.postgres;
        assert!(
            fixture
                .state
                .application_services
                .content
                .get_current_revision(&fixture.state, document_id)
                .await?
                .is_some(),
            "fixture must start with a current readable revision"
        );
        sqlx::query(
            "update content_document_head set active_revision_id = null, \
             readable_revision_id = null where document_id = $1",
        )
        .bind(document_id)
        .execute(pool)
        .await?;
        let before: i64 =
            sqlx::query_scalar("select count(*) from content_revision where document_id = $1")
                .bind(document_id)
                .fetch_one(pool)
                .await?;

        let outcome =
            reprocess_single_document(&fixture.state, None, principal_id, None, document_id)
                .await?;
        let after: i64 =
            sqlx::query_scalar("select count(*) from content_revision where document_id = $1")
                .bind(document_id)
                .fetch_one(pool)
                .await?;
        assert_eq!(before + 1, after);
        assert!(outcome.result_revision_id.is_some());
        let head = fixture
            .state
            .application_services
            .content
            .get_document_head(&fixture.state, document_id)
            .await?
            .expect("head exists");
        assert_eq!(head.readable_revision_id, None);
        Ok(())
    }
    .await;
    fixture.cleanup().await?;
    result
}

async fn check_pending_retry(
    pool: &PgPool,
    document_id: Uuid,
    receipt: &ContentMutationAdmission,
) -> anyhow::Result<()> {
    let unchanged: bool = sqlx::query_scalar(
        "select exists (
             select 1 from content_document_head h
             join content_mutation m on m.id = h.latest_mutation_id
             join ingest_job j on j.mutation_id = m.id and j.knowledge_document_id = h.document_id
             join content_mutation_item i on i.id = j.mutation_item_id and i.mutation_id = m.id
             join ops_async_operation o on o.id = j.async_operation_id and o.subject_id = m.id
             where h.document_id = $1 and m.id = $2 and j.id = $3 and o.id = $4
               and i.result_revision_id = $5 and i.item_state = 'pending'
               and m.mutation_state = 'accepted' and j.queue_state = 'queued'
               and o.status = 'accepted' and o.completed_at is null
         )",
    )
    .bind(document_id)
    .bind(receipt.mutation.id)
    .bind(receipt.job_id)
    .bind(receipt.async_operation_id)
    .bind(receipt.result_revision_id)
    .fetch_one(pool)
    .await?;
    anyhow::ensure!(unchanged, "retry no longer owns its pending job and operation");
    anyhow::ensure!(non_terminal_leftovers(pool, document_id).await? == (1, 1, 0));
    Ok(())
}

#[tokio::test]
#[ignore = "requires local postgres with required extensions"]
async fn reprocess_replay_and_key_conflict_preserve_pending_work() -> anyhow::Result<()> {
    let fixture = ContentLifecycleFixture::create().await?;
    let result = async {
        let pool = &fixture.state.persistence.postgres;
        let principal = create_reprocess_principal(&fixture).await?;
        let first = create_reprocessable_document(&fixture).await?;
        let second = create_reprocessable_document(&fixture).await?;
        fixture
            .state
            .application_services
            .content
            .update_active_revision_document_hint(
                &fixture.state,
                first,
                None,
                Some("Edited before reprocess".to_owned()),
            )
            .await?;
        let submit = |id, key: &str| {
            reprocess_single_document(&fixture.state, None, principal, Some(key.to_owned()), id)
        };
        let accepted = submit(first, "one").await?;
        let hint: Option<String> =
            sqlx::query_scalar("select document_hint from content_revision where id=$1")
                .bind(accepted.result_revision_id)
                .fetch_one(pool)
                .await?;
        assert_eq!(hint.as_deref(), Some("Edited before reprocess"));
        let other = submit(second, "two").await?;
        let replay = submit(first, "one").await?;
        let conflict = submit(second, "one").await;
        anyhow::ensure!(matches!(conflict, Err(ApiError::IdempotencyConflict(_))));
        anyhow::ensure!(replay.replayed && replay.mutation.id == accepted.mutation.id);
        anyhow::ensure!(replay.job_id == accepted.job_id);
        anyhow::ensure!(replay.async_operation_id == accepted.async_operation_id);
        anyhow::ensure!(replay.result_revision_id == accepted.result_revision_id);
        check_pending_retry(pool, first, &accepted).await?;
        check_pending_retry(pool, second, &other).await?;

        let canceled = ingest_repository::cancel_jobs_for_document(
            pool,
            first,
            CancelDisposition::CANCELED_BY_REQUEST,
        )
        .await?;
        anyhow::ensure!(canceled == 1);
        fixture
            .state
            .application_services
            .content
            .update_active_revision_document_hint(&fixture.state, first, None, None)
            .await?;
        let newer = submit(first, "after-clear").await?;
        let old = submit(first, "one").await?;
        anyhow::ensure!(old.replayed && old.mutation.id == accepted.mutation.id);
        anyhow::ensure!(old.result_revision_id == accepted.result_revision_id);
        check_pending_retry(pool, first, &newer).await
    }
    .await;
    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires local postgres with required extensions"]
async fn reprocess_preserves_the_active_job_when_the_library_is_archived() -> anyhow::Result<()> {
    use ironrag_backend::infra::repositories::catalog_repository;

    let fixture = ContentLifecycleFixture::create().await?;
    let result = async {
        let pool = &fixture.state.persistence.postgres;
        let principal = create_reprocess_principal(&fixture).await?;
        let id = create_reprocessable_document(&fixture).await?;
        let submit = || reprocess_single_document(&fixture.state, None, principal, None, id);
        let original = submit().await?;
        catalog_repository::archive_library(pool, fixture.library_id).await?.context("library")?;
        anyhow::ensure!(matches!(submit().await, Err(ApiError::Conflict(_))));
        check_pending_retry(pool, id, &original).await
    }
    .await;
    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires local postgres with required extensions"]
async fn reprocess_lock_timeout_does_not_cancel_the_observed_mutation() -> anyhow::Result<()> {
    let fixture = ContentLifecycleFixture::create().await?;
    let result = async {
        let pool = &fixture.state.persistence.postgres;
        let principal = create_reprocess_principal(&fixture).await?;
        let id = create_reprocessable_document(&fixture).await?;
        let submit = |key: &str| {
            reprocess_single_document(&fixture.state, None, principal, Some(key.to_owned()), id)
        };
        let original = submit("original").await?;
        for before_cancel in [true, false] {
            let mut fence = pool.begin().await?;
            if before_cancel {
                sqlx::query("select id from catalog_library where id = $1 for no key update")
                    .bind(fixture.library_id)
                    .fetch_one(&mut *fence)
                    .await?;
            } else {
                // Block insertion of the new revision after the previous job was retired.
                sqlx::query("lock table content_revision in share mode")
                    .execute(&mut *fence)
                    .await?;
            }
            let result = tokio::time::timeout(Duration::from_secs(6), submit("retry")).await;
            fence.rollback().await?;
            let blocked = result.context("retry did not respect the admission lock timeout")?;
            anyhow::ensure!(matches!(
                blocked,
                Err(ApiError::ServiceUnavailable { kind: "database_contention", .. })
            ));
            check_pending_retry(pool, id, &original).await?;
        }
        let next = submit("retry").await?;
        anyhow::ensure!(!next.replayed && next.mutation.id != original.mutation.id);
        let retired: bool = sqlx::query_scalar(
            "select exists (
                 select 1 from ingest_job j
                 join content_mutation m on m.id = j.mutation_id
                 join content_mutation_item i on i.id = j.mutation_item_id
                 join ops_async_operation o on o.id = j.async_operation_id
                 join knowledge_revision r on r.revision_id = j.knowledge_revision_id
                 where j.id = $1 and j.queue_state = 'canceled' and m.mutation_state = 'failed'
                   and o.status = 'failed' and o.failure_code = 'superseded_by_retry'
                   and i.item_state = 'failed' and i.message = $2 and r.text_state = 'failed'
                   and r.vector_state = 'failed' and r.graph_state = 'failed'
             )",
        )
        .bind(original.job_id)
        .bind(CancelDisposition::SUPERSEDED_BY_RETRY.failure_message)
        .fetch_one(pool)
        .await?;
        anyhow::ensure!(retired, "incomplete retirement of the superseded job");
        check_pending_retry(pool, id, &next).await
    }
    .await;
    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires local postgres with required extensions"]
async fn parent_repair_rolls_back_a_late_reprocess_and_its_cancellation() -> anyhow::Result<()> {
    let fixture = ContentLifecycleFixture::create().await?;
    let state = &fixture.state;
    let pool = &state.persistence.postgres;
    let principal = create_reprocess_principal(&fixture).await?;
    let id = create_reprocessable_document(&fixture).await?;
    let original = reprocess_single_document(state, None, principal, None, id).await?;
    let parent = state
        .application_services
        .ops
        .create_document_batch_parent(
            state,
            fixture.workspace_id,
            fixture.library_id,
            principal,
            1,
            DocumentBatchKind::Reprocess { timeout: Duration::from_secs(60) },
        )
        .await?;
    sqlx::query(
        "update ops_async_operation set created_at = now() - interval '2 minutes' where id = $1",
    )
    .bind(parent.id)
    .execute(pool)
    .await?;
    let probe = one_shot_pause_probe::install();
    let repair = async {
        tokio::time::timeout(Duration::from_secs(10), probe.reached).await??;
        let report =
            ironrag_backend::services::maintenance::repair::reconcile_stranded_fan_out_operations(
                state, false,
            )
            .await?;
        assert_eq!(report.settled, 1);
        let _ = probe.release.send(());
        Ok::<_, anyhow::Error>(())
    };
    let (late, repaired) = tokio::join!(
        reprocess_single_document(state, Some(parent.id), principal, None, id),
        repair
    );
    repaired?;
    assert!(late.is_err());
    let outcome = state.application_services.ops.get_async_operation(state, parent.id).await?;
    assert_eq!(outcome.failure_code.as_deref(), Some("children_unconfirmed"));
    let progress =
        state.application_services.ops.get_async_operation_progress(state, parent.id).await?;
    assert_eq!(progress.total, 0);
    check_pending_retry(pool, id, &original).await?;
    fixture.cleanup().await
}

#[tokio::test]
#[ignore = "requires local postgres with required extensions"]
async fn reprocess_does_not_cancel_a_newer_job_on_the_same_base() -> anyhow::Result<()> {
    let fixture = ContentLifecycleFixture::create().await?;
    let result = async {
        let pool = &fixture.state.persistence.postgres;
        let principal = create_reprocess_principal(&fixture).await?;
        let id = create_reprocessable_document(&fixture).await?;
        let submit = |state, key: &str| {
            reprocess_single_document(state, None, principal, Some(key.to_owned()), id)
        };
        let mut other = fixture.state.clone();
        other.persistence.postgres = single_connection_pool(pool).await?;
        let pid = sqlx::query_scalar("select pg_backend_pid()")
            .fetch_one(&other.persistence.postgres)
            .await?;
        let original = submit(&fixture.state, "original").await?;
        let probe = one_shot_pause_probe::install();
        let race = async {
            tokio::time::timeout(Duration::from_secs(10), probe.reached).await??;
            check_pending_retry(pool, id, &original).await?;
            // Both callers observed the same mutation before the first commit.
            let unblock = async {
                crate::postgres_activity::wait_for_backend_lock(pool, pid, "content.admission:")
                    .await?;
                let _ = probe.release.send(());
                Ok::<_, anyhow::Error>(())
            };
            let (stale, unlocked) = tokio::join!(submit(&other, "stale"), unblock);
            unlocked?;
            anyhow::ensure!(matches!(stale, Err(ApiError::ConflictingMutation(_))));
            Ok::<_, anyhow::Error>(())
        };
        let (replacement, observation) = tokio::join!(submit(&fixture.state, "winner"), race);
        other.persistence.postgres.close().await;
        observation?;
        check_pending_retry(pool, id, &replacement?).await
    }
    .await;
    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires local postgres with required extensions"]
async fn reprocess_settles_leased_preparation_and_preserves_completed_stages() -> anyhow::Result<()>
{
    let fixture = ContentLifecycleFixture::create().await?;
    let result = async {
        let pool = &fixture.state.persistence.postgres;
        let principal = create_reprocess_principal(&fixture).await?;
        let id = create_reprocessable_document(&fixture).await?;
        let submit = || reprocess_single_document(&fixture.state, None, principal, None, id);
        let original = submit().await?;
        let base = sqlx::query_scalar::<_, Uuid>(
            "select readable_revision_id from content_document_head where document_id = $1",
        )
        .bind(id)
        .fetch_one(pool)
        .await?;
        sqlx::query(
            "with job as (
                 update ingest_job set queue_state = 'leased', queue_leased_at = now()
                 where id = $1 returning id, mutation_id, async_operation_id, knowledge_revision_id
             ), mutation as (
                 update content_mutation set mutation_state = 'running' where id = (select mutation_id from job)
             ), operation as (
                 update ops_async_operation set status = 'processing' where id = (select async_operation_id from job)
             ), attempt as (
                 insert into ingest_attempt (job_id, attempt_number, attempt_state)
                 select id, 1, 'running' from job returning id
             ), extracted as (
                 insert into ingest_stage_event (attempt_id, stage_name, stage_state, ordinal)
                 select id, 'extract_content', 'completed', 1 from attempt
             )
             insert into knowledge_structured_revision (
                 revision_id, workspace_id, library_id, document_id, preparation_state,
                 normalization_profile, source_format, block_count, chunk_count,
                 typed_fact_count, outline_json, prepared_at, updated_at
             ) select revision_id, workspace_id, library_id, document_id, 'preparing',
                      'fixture-v1', 'text', 0, 0, 0, '[]'::jsonb, now(), now()
                 from knowledge_revision where revision_id = (select knowledge_revision_id from job)",
        )
        .bind(original.job_id)
        .execute(pool)
        .await?;
        let mut fence = pool.begin().await?;
        sqlx::query("select revision_id from knowledge_structured_revision where revision_id = $1 for update")
            .bind(original.result_revision_id)
            .fetch_one(&mut *fence)
            .await?;
        let blocked = tokio::time::timeout(Duration::from_secs(6), submit()).await;
        fence.rollback().await?;
        anyhow::ensure!(matches!(
            blocked?,
            Err(ApiError::ServiceUnavailable { kind: "database_contention", .. })
        ));
        anyhow::ensure!(non_terminal_leftovers(pool, id).await? == (1, 1, 1));
        let next = submit().await?;
        let (preparation, attempt, text, readable) = sqlx::query_as::<_, (String, String, String, Uuid)>(
            "select s.preparation_state, a.attempt_state::text, r.text_state, h.readable_revision_id
             from ingest_job j join ingest_attempt a on a.job_id = j.id
             join knowledge_revision r on r.revision_id = j.knowledge_revision_id
             join knowledge_structured_revision s on s.revision_id = r.revision_id
             join content_document_head h on h.document_id = j.knowledge_document_id
             where j.id = $1 and j.queue_state = 'canceled' and a.finished_at is not null",
        )
        .bind(original.job_id)
        .fetch_one(pool)
        .await?;
        anyhow::ensure!(attempt == "canceled" && text == "text_readable" && readable == base);
        anyhow::ensure!(preparation == "failed", "superseded preparation is {preparation}");
        check_pending_retry(pool, id, &next).await
    }
    .await;
    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires local postgres with required extensions"]
async fn aborted_reprocess_leaves_no_non_terminal_state() -> Result<(), Box<dyn Error + Send + Sync>>
{
    let fixture = ContentLifecycleFixture::create().await?;

    let result =
        async {
            let document_id = create_reprocessable_document(&fixture).await?;
            let principal_id = create_reprocess_principal(&fixture).await?;

            // First admission creates the in-flight accepted mutation + queued job
            // the abort will find. No worker runs in this lane, so it stays inflight.
            let in_flight =
                reprocess_single_document(&fixture.state, None, principal_id, None, document_id)
                    .await
                    .context("failed to seed the in-flight reprocess mutation")?;
            let original_mutation_id = in_flight.mutation.id;

            let probe = one_shot_pause_probe::install();

            let caller = tokio::spawn({
                let state = fixture.state.clone();
                async move {
                    reprocess_single_document(&state, None, principal_id, None, document_id).await
                }
            });

            tokio::time::timeout(Duration::from_secs(10), probe.reached)
                .await
                .context("retry did not retire the observed job")??;
            let pool = fixture.state.persistence.postgres.clone();
            check_pending_retry(&pool, document_id, &in_flight).await?;
            caller.abort();
            let cancelled = caller.await;
            assert!(cancelled.is_err(), "the caller task must be cancelled, not completed");
            let _ = probe.release.send(());

            wait_for_reset_and_admission(
                &pool,
                original_mutation_id,
                document_id,
                Duration::from_secs(60),
            )
            .await
            .context("the detached reset and replacement admission did not complete")?;

            assert_eq!(non_terminal_leftovers(&pool, document_id).await?, (1, 1, 0));
            assert_eq!(
                mutation_state(&pool, original_mutation_id).await?,
                "failed",
                "the aborted reprocess must reconcile the original mutation to a terminal state",
            );
            Ok(())
        }
        .await;

    fixture.cleanup().await?;
    result
}

/// IRG-203 SITE-4: aborting the bulk-action caller after the first job must not
/// stop the detached fan-out; every selected job reaches the requested state and
/// the tracking parent operation is finalized.
#[tokio::test]
#[ignore = "requires local postgres with required extensions"]
async fn aborted_bulk_queue_action_still_applies_every_job()
-> Result<(), Box<dyn Error + Send + Sync>> {
    let fixture = ContentLifecycleFixture::create().await?;

    let result = async {
        let pool = fixture.state.persistence.postgres.clone();
        let mut job_ids = Vec::new();
        for _ in 0..3 {
            let job_id = sqlx::query_scalar::<_, Uuid>(
                "insert into ingest_job (workspace_id, library_id, job_kind, queue_state, priority)
                 values ($1, $2, 'reindex', 'queued', 100)
                 returning id",
            )
            .bind(fixture.workspace_id)
            .bind(fixture.library_id)
            .fetch_one(&pool)
            .await
            .context("failed to seed a queued ingest job")?;
            job_ids.push(job_id);
        }

        let probe = one_shot_pause_probe::install();
        let auth = admin_auth(fixture.workspace_id);
        let caller = tokio::spawn({
            let state = fixture.state.clone();
            let job_ids = job_ids.clone();
            async move {
                bulk_ingest_queue_action(
                    auth,
                    State(state),
                    Json(BulkIngestQueueActionRequest {
                        action: IngestQueueBulkAction::Cancel,
                        job_ids,
                    }),
                )
                .await
            }
        });

        probe.reached.await.context("the detached fan-out never reached its first-item pause")?;
        caller.abort();
        let cancelled = caller.await;
        assert!(cancelled.is_err(), "the caller task must be cancelled, not completed");
        let _ = probe.release.send(());

        wait_for_every_job_state(&pool, &job_ids, "canceled", Duration::from_secs(60))
            .await
            .context("the detached fan-out did not cancel every selected job")?;
        wait_for_no_non_terminal_parent_ops(
            &pool,
            fixture.workspace_id,
            "bulk_ingest_queue_action",
            Duration::from_secs(60),
        )
        .await
        .context("the detached bulk fan-out left a non-terminal parent operation")?;
        Ok(())
    }
    .await;

    fixture.cleanup().await?;
    result
}

/// IRG-203 SITE-4: aborting the batch-cancel caller after the first document
/// must not stop the detached fan-out; every selected document's jobs reach
/// `canceled` and the tracking parent operation is finalized.
#[tokio::test]
#[ignore = "requires local postgres with required extensions"]
async fn aborted_batch_cancel_still_cancels_every_document()
-> Result<(), Box<dyn Error + Send + Sync>> {
    let fixture = ContentLifecycleFixture::create().await?;

    let result = async {
        let pool = fixture.state.persistence.postgres.clone();
        let principal_id = create_reprocess_principal(&fixture).await?;
        let mut document_ids = Vec::new();
        for _ in 0..3 {
            let document_id = create_reprocessable_document(&fixture).await?;
            // One in-flight reprocess per document gives each a queued job for
            // the cancel to find. No worker runs in this lane, so it stays queued.
            reprocess_single_document(&fixture.state, None, principal_id, None, document_id)
                .await
                .context("failed to seed the in-flight reprocess mutation")?;
            document_ids.push(document_id);
        }

        let probe = one_shot_pause_probe::install();
        let auth = admin_auth(fixture.workspace_id);
        let caller = tokio::spawn({
            let state = fixture.state.clone();
            let document_ids = document_ids.clone();
            async move {
                batch_cancel_documents(
                    auth,
                    State(state),
                    Json(BatchCancelRequest { document_ids }),
                )
                .await
            }
        });

        probe
            .reached
            .await
            .context("the detached cancel fan-out never reached its first-item pause")?;
        caller.abort();
        let cancelled = caller.await;
        assert!(cancelled.is_err(), "the caller task must be cancelled, not completed");
        let _ = probe.release.send(());

        for document_id in &document_ids {
            wait_for_document_jobs_state(&pool, *document_id, "canceled", Duration::from_secs(60))
                .await
                .context("the detached fan-out did not cancel every selected document")?;
        }
        wait_for_no_non_terminal_parent_ops(
            &pool,
            fixture.workspace_id,
            "batch_cancel_documents",
            Duration::from_secs(60),
        )
        .await
        .context("the detached batch cancel left a non-terminal parent operation")?;
        Ok(())
    }
    .await;

    fixture.cleanup().await?;
    result
}

/// Creates `count` documents a batch delete can remove. When
/// `with_graph_evidence` is set, each also gets a runtime graph node so the
/// delete runs its graph-convergence step.
async fn create_batch_delete_documents(
    fixture: &ContentLifecycleFixture,
    count: usize,
    with_graph_evidence: bool,
) -> anyhow::Result<Vec<Uuid>> {
    let mut document_ids = Vec::new();
    for _ in 0..count {
        let document_id = create_reprocessable_document(fixture).await?;
        if with_graph_evidence {
            runtime_graph_repository::upsert_runtime_graph_document_node(
                &fixture.state.persistence.postgres,
                runtime_graph_repository::RuntimeGraphDocumentNodeInput {
                    library_id: fixture.library_id,
                    document_id,
                    identity_key: &format!("document:{document_id}"),
                    label: "Synthetic document",
                    aliases_json: serde_json::json!([]),
                    summary: None,
                    metadata_json: serde_json::json!({}),
                    support_count: 1,
                    projection_version: 1,
                },
            )
            .await
            .context("failed to seed a document graph node")?;
        }
        document_ids.push(document_id);
    }
    Ok(document_ids)
}

async fn plant_batch_delete_parent(
    fixture: &ContentLifecycleFixture,
    principal_id: Uuid,
    total: usize,
) -> anyhow::Result<Uuid> {
    let parent = fixture
        .state
        .application_services
        .ops
        .create_document_batch_parent(
            &fixture.state,
            fixture.workspace_id,
            fixture.library_id,
            principal_id,
            total,
            DocumentBatchKind::Delete,
        )
        .await?;
    Ok(parent.id)
}

/// IRG-218: a detached batch-delete worker aborted before it settles its parent
/// — the runtime dropping it on a rolling deployment — must still leave the
/// fan-out parent terminal. The abnormal-exit guard derives the parent from its
/// persisted children or force-fails it, so a poller never sees a hung
/// operation. Before IRG-218 the worker was a bare `tokio::spawn` with no
/// finalizer, and the parent stayed `processing` forever.
#[tokio::test]
#[ignore = "requires local postgres with required extensions"]
async fn aborted_batch_delete_worker_settles_parent() -> Result<(), Box<dyn Error + Send + Sync>> {
    use ironrag_backend::infra::repositories::content_mutation_repository;

    // Reserve a connection for the test lock plus room for each delete's
    // document lock, admission and cleanup without exhausting the pool.
    let fixture = ContentLifecycleFixture::create_with_pool_limit(10).await?;

    let result = async {
        let pool = fixture.state.persistence.postgres.clone();
        let principal_id = create_reprocess_principal(&fixture).await?;
        let document_ids = create_batch_delete_documents(&fixture, 3, false).await?;
        let parent_id =
            plant_batch_delete_parent(&fixture, principal_id, document_ids.len()).await?;

        // Keep one deletion pending even if the other two finish before the abort.
        let pending =
            content_mutation_repository::acquire_content_document_lock(&pool, document_ids[2])
                .await?;
        let probe = one_shot_pause_probe::install();
        let worker = spawn_batch_delete_worker_for_test(
            fixture.state.clone(),
            BatchDocumentOperation {
                parent_id,
                workspace_id: fixture.workspace_id,
                library_id: fixture.library_id,
                principal_id,
                document_ids: document_ids.clone(),
                parallelism: 3,
            },
        );

        probe
            .reached
            .await
            .context("the detached batch-delete fan-out never reached its first-child pause")?;
        worker.abort();
        let aborted = worker.await;
        assert!(aborted.is_err(), "the worker must be aborted, not completed");
        let _ = probe.release.send(());
        pending.rollback().await?;

        wait_for_no_non_terminal_parent_ops(
            &pool,
            fixture.workspace_id,
            "batch_delete_documents",
            Duration::from_secs(60),
        )
        .await
        .context("the aborted batch-delete worker left a non-terminal parent operation")?;

        let state = &fixture.state;
        let progress =
            state.application_services.ops.get_async_operation_progress(state, parent_id).await?;
        assert!((1..=2).contains(&progress.completed));
        assert_eq!(progress.failed, 0);
        let (status, failure_code) = sqlx::query_as::<_, (String, Option<String>)>(
            "select status::text, failure_code from ops_async_operation where id = $1",
        )
        .bind(parent_id)
        .fetch_one(&pool)
        .await
        .context("failed to read the settled parent operation")?;
        assert_eq!(
            status, "failed",
            "an aborted worker must force-fail a parent that still has in-flight children",
        );
        assert_eq!(
            failure_code.as_deref(),
            Some("batch_worker_aborted"),
            "the guard must record why it force-failed the parent",
        );
        Ok(())
    }
    .await;

    fixture.cleanup().await?;
    result
}

/// IRG-218 (second symptom): a background graph-projection failure after the
/// documents were deleted must not mark the parent failed. The parent's outcome
/// is its children's (`ready`); the projection failure is recorded as a
/// `graph_convergence` detail. Before IRG-218 the worker wrote
/// `failed/graph_projection_failed` directly and bypassed the aggregate.
#[tokio::test]
#[ignore = "requires local postgres with required extensions"]
async fn batch_delete_projection_failure_keeps_parent_ready()
-> Result<(), Box<dyn Error + Send + Sync>> {
    let fixture = ContentLifecycleFixture::create().await?;

    let result = async {
        let pool = fixture.state.persistence.postgres.clone();
        let principal_id = create_reprocess_principal(&fixture).await?;
        let document_ids = create_batch_delete_documents(&fixture, 2, true).await?;
        let parent_id =
            plant_batch_delete_parent(&fixture, principal_id, document_ids.len()).await?;

        graph_convergence_fault::install();
        let probe = one_shot_pause_probe::install();
        let worker = spawn_batch_delete_worker_for_test(
            fixture.state.clone(),
            BatchDocumentOperation {
                parent_id,
                workspace_id: fixture.workspace_id,
                library_id: fixture.library_id,
                principal_id,
                document_ids: document_ids.clone(),
                parallelism: 1,
            },
        );

        tokio::time::timeout(Duration::from_secs(10), probe.reached).await??;
        let report =
            ironrag_backend::services::maintenance::repair::reconcile_stranded_fan_out_operations(
                &fixture.state,
                false,
            )
            .await?;
        let _ = probe.release.send(());
        assert_eq!(report.candidates, 0, "the second delete has not been admitted yet");
        tokio::time::timeout(Duration::from_secs(60), worker)
            .await
            .context("the batch-delete worker did not finish")?
            .context("the batch-delete worker panicked")?;

        let (status, failure_code, detail) = sqlx::query_as::<
            _,
            (String, Option<String>, Option<serde_json::Value>),
        >(
            "select status::text, failure_code, result_json from ops_async_operation where id = $1",
        )
        .bind(parent_id)
        .fetch_one(&pool)
        .await
        .context("failed to read the settled parent operation")?;
        let child_states: Vec<(String, i64)> = sqlx::query_as(
            "select status::text, count(*)::bigint
               from ops_async_operation
              where parent_async_operation_id = $1
              group by 1 order by 1",
        )
        .bind(parent_id)
        .fetch_all(&pool)
        .await
        .context("failed to read the child states")?;
        assert_eq!(child_states, [("ready".to_owned(), 2)]);
        assert_eq!(
            status, "ready",
            "a background projection failure must not fail the deletion; \
             failure_code={failure_code:?} children={child_states:?} detail={detail:?}",
        );
        assert_eq!(failure_code, None, "the parent's outcome is its children's");
        assert_eq!(
            detail
                .as_ref()
                .and_then(|value| value.pointer("/graph_convergence/failure_code"))
                .and_then(|value| value.as_str()),
            Some("graph_projection_failed"),
            "the projection failure is recorded as a detail",
        );
        Ok(())
    }
    .await;

    fixture.cleanup().await?;
    result
}

/// Bounded wait until content storage no longer holds `storage_key`.
///
/// SITE-6's guard reclaims on an abnormal drop by spawning the reclaimer, so the
/// object disappears asynchronously; the test polls rather than asserting
/// immediately.
async fn wait_for_revision_source_absent(
    storage: &ContentStorageService,
    storage_key: &str,
    timeout: Duration,
) -> anyhow::Result<()> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let present = storage
            .has_revision_source(storage_key)
            .await
            .context("failed to probe the staged revision source")?;
        if !present {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            anyhow::bail!(
                "the caller abort left {storage_key} staged with no committed revision: the guard did not reclaim it"
            );
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn staged_upload(fixture: &ContentLifecycleFixture) -> UploadInlineDocumentCommand {
    UploadInlineDocumentCommand {
        enrichment_scope: None,
        workspace_id: fixture.workspace_id,
        library_id: fixture.library_id,
        external_key: Some(format!("staged-{}", Uuid::now_v7())),
        idempotency_key: None,
        requested_by_principal_id: None,
        request_surface: "rest".to_string(),
        source_identity: None,
        file_name: "staged.txt".to_string(),
        title: None,
        document_hint: None,
        mime_type: Some("text/plain".to_string()),
        file_bytes: b"staged source bytes\n".to_vec(),
        parent_external_key: None,
    }
}

fn staged_key(command: &UploadInlineDocumentCommand) -> String {
    ContentStorageService::build_revision_storage_key(
        command.workspace_id,
        command.library_id,
        &command.file_name,
        &format!("sha256:{}", hex::encode(Sha256::digest(&command.file_bytes))),
    )
}

#[tokio::test]
#[ignore = "requires local postgres with required extensions"]
async fn catalog_delete_waits_before_stashing_and_restores_bytes_on_commit_failure()
-> anyhow::Result<()> {
    use ironrag_backend::infra::repositories::content_mutation_repository;

    let fixture = ContentLifecycleFixture::create().await?;
    let result = Box::pin(async {
        let state = &fixture.state;
        let pool = &state.persistence.postgres;
        let command = staged_upload(&fixture);
        let key = staged_key(&command);
        state.application_services.content.upload_inline_document(state, command.clone()).await?;
        sqlx::raw_sql(
            "create function refuse_library_delete() returns trigger language plpgsql as $$
             begin perform pg_advisory_xact_lock(812, 2); raise exception 'reject catalog delete'; end $$;
             create constraint trigger refuse_library_delete after delete on catalog_library
             deferrable initially deferred for each row execute function refuse_library_delete()",
        )
        .execute(pool)
        .await?;
        let mut deleting = state.clone();
        deleting.persistence.postgres = single_connection_pool(pool).await?;
        for workspace in [false, true] {
            let mut reader = content_mutation_repository::acquire_content_library_storage_lock(
                pool, fixture.library_id,
            ).await?;
            let reader_pid = sqlx::query_scalar("select pg_backend_pid(), pg_advisory_lock(812, 2)")
                .fetch_one(&mut *reader).await?;
            let delete = async {
                let catalog = &deleting.application_services.catalog;
                if workspace {
                    catalog.delete_workspace(&deleting, fixture.workspace_id).await.map(|_| ())
                } else {
                    catalog.delete_library(&deleting, fixture.library_id).await.map(|_| ())
                }
            };
            let inspect = async {
                // The old path reached the deferred trigger after moving the directory.
                // The new path must instead queue behind the snapshot before that move.
                let waiting = crate::postgres_activity::wait_for_blocked_query(pool, reader_pid, "").await;
                let bytes = state.content_storage.read_revision_source(&key).await;
                reader.close().await?;
                waiting?;
                Ok::<_, anyhow::Error>(bytes)
            };
            let (outcome, during) = tokio::join!(delete, inspect);
            anyhow::ensure!(matches!(outcome, Err(ApiError::Internal)), "unexpected delete outcome: {outcome:?}");
            assert_eq!(state.content_storage.read_revision_source(&key).await?, command.file_bytes);
            assert_eq!(during?.context("catalog deletion moved bytes under a snapshot reader")?, command.file_bytes);
            let owners: i64 = sqlx::query_scalar("select count(*) from content_revision where storage_key=$1")
                .bind(&key).fetch_one(pool).await?;
            assert_eq!(owners, 1);
        }
        deleting.persistence.postgres.close().await;
        Ok(())
    }).await;
    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires local postgres with required extensions"]
async fn catalog_delete_waits_for_staged_uploads_without_blocking_a_sibling_library()
-> anyhow::Result<()> {
    use ironrag_backend::infra::repositories::catalog_repository;

    let fixture = ContentLifecycleFixture::create().await?;
    let result = Box::pin(async {
        let state = &fixture.state;
        let pool = &state.persistence.postgres;
        let sibling = catalog_repository::create_library(
            pool,
            fixture.workspace_id,
            "sibling",
            "Sibling",
            None,
            None,
        )
        .await?;
        sqlx::raw_sql(
            "create function refuse_catalog_delete() returns trigger language plpgsql as $$
             begin raise exception 'reject catalog delete'; end $$;
             create constraint trigger refuse_catalog_delete after delete on catalog_library
             deferrable initially deferred for each row execute function refuse_catalog_delete()",
        )
        .execute(pool)
        .await?;
        let mut writer = state.clone();
        writer.persistence.postgres = single_connection_pool(pool).await?;
        for workspace in [false, true] {
            let mut command = staged_upload(&fixture);
            command.file_bytes =
                format!("source before workspace delete: {workspace}").into_bytes();
            let key = staged_key(&command);
            let pid = sqlx::query_scalar("select pg_backend_pid()")
                .fetch_one(&writer.persistence.postgres)
                .await?;
            let probe = one_shot_pause_probe::install();
            let upload = writer
                .application_services
                .content
                .upload_inline_document(&writer, command.clone());
            let check = async {
                tokio::time::timeout(Duration::from_secs(5), probe.reached).await??;
                let delete = async {
                    let catalog = &state.application_services.catalog;
                    if workspace {
                        catalog.delete_workspace(state, fixture.workspace_id).await.map(|_| ())
                    } else {
                        catalog.delete_library(state, fixture.library_id).await.map(|_| ())
                    }
                };
                let inspect = async {
                    crate::postgres_activity::wait_for_blocked_query(
                        pool,
                        pid,
                        "pg_advisory_lock(",
                    )
                    .await?;
                    assert_eq!(
                        state.content_storage.read_revision_source(&key).await?,
                        command.file_bytes
                    );
                    if !workspace {
                        let neighbor = UploadInlineDocumentCommand {
                            library_id: sibling.id,
                            ..staged_upload(&fixture)
                        };
                        state
                            .application_services
                            .content
                            .upload_inline_document(state, neighbor)
                            .await?;
                    }
                    Ok::<_, anyhow::Error>(())
                };
                let (outcome, observed) = tokio::join!(delete, async move {
                    let observed = inspect.await;
                    drop(probe.release);
                    observed
                });
                observed?;
                anyhow::ensure!(
                    matches!(outcome, Err(ApiError::Internal)),
                    "unexpected deletion: {outcome:?}"
                );
                Ok::<_, anyhow::Error>(())
            };
            let (admission, observed) = tokio::join!(upload, check);
            observed?;
            let revision =
                admission?.mutation.items[0].result_revision_id.context("missing revision")?;
            let owner: String =
                sqlx::query_scalar("select storage_key from content_revision where id=$1")
                    .bind(revision)
                    .fetch_one(pool)
                    .await?;
            assert_eq!(owner, key);
            assert_eq!(state.content_storage.read_revision_source(&key).await?, command.file_bytes);
        }
        writer.persistence.postgres.close().await;
        Ok(())
    })
    .await;
    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires local postgres with required extensions"]
async fn cancelled_web_snapshot_keeps_its_lock_until_the_page_owns_the_file() -> anyhow::Result<()>
{
    use crate::{
        web_ingest_fixture::WebIngestFixture,
        web_ingest_support::{DOWNLOAD_TEXT, WebTestServer},
    };
    let fixture = WebIngestFixture::create("web_snapshot_cancellation").await?;
    let server = WebTestServer::start().await?;
    let result = Box::pin(async {
        let pool = &fixture.state.persistence.postgres;
        sqlx::raw_sql(
            "create function hold_page_link() returns trigger language plpgsql as $$
             begin perform pg_advisory_xact_lock(812, 1); return new; end $$;
             create trigger hold_page_link before update on content_web_discovered_page
             for each row when (new.snapshot_storage_key is not null and old.snapshot_storage_key is null)
             execute function hold_page_link()",
        )
        .execute(pool)
        .await?;
        let url = server.url("/download.txt");
        let key = fixture.snapshot_key(&url, DOWNLOAD_TEXT.as_bytes());
        let mut state = fixture.state.clone();
        state.persistence.postgres = single_connection_pool(pool).await?;
        let single = fixture.submit_single_page_run(url.clone()).await?;
        let recursive = fixture.submit_recursive_run(url.clone(), "same_host", Some(1), Some(2)).await?;
        for run in [single, recursive] {
            let mut gate = pool.begin().await?;
            let pid = sqlx::query_scalar("select pg_backend_pid(), pg_advisory_xact_lock(812, 1)")
                .fetch_one(&mut *gate).await?;
            let worker = tokio::spawn({
                let state = state.clone();
                async move {
                    Box::pin(state.application_services.web_ingest.execute_recursive_discovery_job(&state, run.run_id)).await
                }
            });
            let blocked = crate::postgres_activity::wait_for_blocked_query(pool, pid, "update content_web_discovered_page").await;
            let available: (bool, bool) = sqlx::query_as(
                "select pg_try_advisory_xact_lock(hashtextextended($1, 0)),
                        pg_try_advisory_xact_lock(hashtextextended($2, 0))",
            )
            .bind(format!("content.revision.source:{key}"))
            .bind(format!("content.library.storage:{}", fixture.library_id))
            .fetch_one(&mut *gate)
            .await?;
            let bytes = state.content_storage.read_revision_source(&key).await;
            worker.abort();
            let cancelled = worker.await;
            gate.commit().await?;
            blocked?;
            anyhow::ensure!(cancelled.is_err_and(|error| error.is_cancelled()));
            assert_eq!(available, (false, false));
            assert_eq!(bytes?, DOWNLOAD_TEXT.as_bytes());
            wait_for_revision_source_absent(&state.content_storage, &key, Duration::from_secs(5)).await?;
            let references: i64 = sqlx::query_scalar("select count(*) from content_revision where storage_key=$1")
                .bind(&key).fetch_one(pool).await?;
            assert_eq!(references, 0);
        }
        state.persistence.postgres.close().await;
        Ok(())
    }).await;
    server.shutdown().await?;
    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires local postgres with required extensions"]
async fn aborted_inline_upload_reclaims_staged_source_blob()
-> Result<(), Box<dyn Error + Send + Sync>> {
    let fixture = ContentLifecycleFixture::create().await?;

    let result = async {
        let command = staged_upload(&fixture);
        let storage_key = staged_key(&command);
        let probe = one_shot_pause_probe::install();
        let caller = tokio::spawn({
            let state = fixture.state.clone();
            let staged = command.clone();
            async move {
                state.application_services.content.upload_inline_document(&state, staged).await
            }
        });

        tokio::time::timeout(Duration::from_secs(10), probe.reached)
            .await?
            .context("the inline upload never paused between its blob write and admission")?;
        // The probe fires after the persist, so the staged blob must exist now.
        assert!(
            fixture
                .state
                .content_storage
                .has_revision_source(&storage_key)
                .await
                .context("failed to probe the staged blob after the write")?,
            "the staged blob must be present between the write and admission",
        );

        // A staged file must not need a second pool slot to commit its revision.
        let mut state = fixture.state.clone();
        state.persistence.postgres = single_connection_pool(&state.persistence.postgres).await?;
        let content = &state.application_services.content;
        let neighbor = UploadInlineDocumentCommand {
            external_key: Some("neighbor".to_string()),
            file_bytes: b"different contents under the same name".to_vec(),
            ..command.clone()
        };
        let neighbor_key = staged_key(&neighbor);
        let accepted = content.upload_inline_document(&state, neighbor.clone()).await;
        let competing = content.upload_inline_document(&state, command).await;
        state.persistence.postgres.close().await;
        caller.abort();
        let cancelled = caller.await;
        assert!(cancelled.is_err(), "the caller task must be cancelled, not completed");
        drop(probe.release);

        // The armed guard reclaims asynchronously on drop; bounded wait.
        wait_for_revision_source_absent(
            &fixture.state.content_storage,
            &storage_key,
            Duration::from_secs(30),
        )
        .await?;

        let referencing = sqlx::query_scalar::<_, i64>(
            "select count(*)::bigint from content_revision where storage_key = $1",
        )
        .bind(&storage_key)
        .fetch_one(&fixture.state.persistence.postgres)
        .await
        .context("failed to count revisions referencing the staged key")?;
        assert_eq!(
            referencing, 0,
            "the aborted upload must not have committed a revision referencing the staged key",
        );
        accepted.context("a different object must be admitted before the parked upload ends")?;
        assert!(matches!(
            competing,
            Err(ApiError::ServiceUnavailable { kind: "database_contention", .. })
        ));
        assert_eq!(
            state.content_storage.read_revision_source(&neighbor_key).await?,
            neighbor.file_bytes
        );
        Ok(())
    }
    .await;

    fixture.cleanup().await?;
    result
}

async fn cancel_upload_during_handoff<T>(
    fixture: &ContentLifecycleFixture,
    upload: UploadInlineDocumentCommand,
    next_owner: impl Future<Output = Result<T, ApiError>>,
) -> anyhow::Result<T> {
    use crate::postgres_activity::wait_for_blocked_query;
    let pool = &fixture.state.persistence.postgres;
    let mut blocker = pool.begin().await?;
    sqlx::query("select id from catalog_library where id=$1 for update")
        .bind(fixture.library_id)
        .execute(&mut *blocker)
        .await?;
    let mut first = fixture.state.clone();
    let cleanup_pool = single_connection_pool(pool).await?;
    first.persistence.postgres = cleanup_pool.clone();
    let pid = sqlx::query_scalar("select pg_backend_pid()").fetch_one(&cleanup_pool).await?;
    let parked = one_shot_pause_probe::install();
    let abandoned = tokio::spawn(async move {
        first.application_services.content.upload_inline_document(&first, upload).await
    });
    tokio::time::timeout(Duration::from_secs(5), parked.reached).await??;
    let handoff = async {
        let writer = wait_for_blocked_query(pool, pid, "pg_advisory_xact_lock(").await?;
        abandoned.abort();
        assert!(abandoned.await.is_err_and(|error| error.is_cancelled()));
        // The second owner has the file lock but cannot commit until the library is free.
        let cleanup = wait_for_blocked_query(pool, writer, "pg_advisory_xact_lock(").await?;
        assert_eq!(cleanup, pid);
        blocker.commit().await?;
        Ok::<_, anyhow::Error>(())
    };
    let (accepted, observed) = tokio::join!(next_owner, handoff);
    observed?;
    cleanup_pool.close().await;
    Ok(accepted?)
}

#[tokio::test]
#[ignore = "requires local postgres with required extensions"]
async fn aborted_upload_waits_for_the_next_owner_of_the_same_source() -> anyhow::Result<()> {
    let fixture = ContentLifecycleFixture::create().await?;
    let result = async {
        let state = &fixture.state;
        let pool = &state.persistence.postgres;
        let command = staged_upload(&fixture);
        let key = staged_key(&command);
        cancel_upload_during_handoff(
            &fixture,
            command.clone(),
            state.application_services.content.upload_inline_document(state, command.clone()),
        )
        .await?;
        let count: i64 =
            sqlx::query_scalar("select count(*) from content_revision where storage_key=$1")
                .bind(&key)
                .fetch_one(pool)
                .await?;
        assert_eq!(count, 1);
        assert_eq!(state.content_storage.read_revision_source(&key).await?, command.file_bytes);
        Ok(())
    }
    .await;
    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires local postgres with required extensions"]
async fn late_source_binding_protects_the_file_from_a_cancelled_upload() -> anyhow::Result<()> {
    let fixture = ContentLifecycleFixture::create().await?;
    let result = async {
        let state = &fixture.state;
        let pool = &state.persistence.postgres;
        let document = create_reprocessable_document(&fixture).await?;
        let (revision, key): (Uuid, String) =
            sqlx::query_as("select id, storage_key from content_revision where document_id = $1")
                .bind(document)
                .fetch_one(pool)
                .await?;
        sqlx::query("update content_revision set storage_key = null where id = $1")
            .bind(revision)
            .execute(pool)
            .await?;
        sqlx::query("update knowledge_revision set storage_ref = null where revision_id = $1")
            .bind(revision)
            .execute(pool)
            .await?;
        let bytes = state.content_storage.read_revision_source(&key).await?;
        let upload = UploadInlineDocumentCommand {
            file_name: "reprocess-base.txt".to_owned(),
            file_bytes: bytes.clone(),
            ..staged_upload(&fixture)
        };
        assert_eq!(staged_key(&upload), key);
        let resolved = cancel_upload_during_handoff(
            &fixture,
            upload,
            state.application_services.content.resolve_revision_storage_key(state, revision),
        )
        .await?;
        assert_eq!(resolved.as_ref(), Some(&key));
        let stored: (String, String) = sqlx::query_as(
            "select c.storage_key, k.storage_ref from content_revision c
             join knowledge_revision k on k.revision_id=c.id where c.id=$1",
        )
        .bind(revision)
        .fetch_one(pool)
        .await?;
        assert_eq!(stored, (key.clone(), key.clone()));
        assert_eq!(state.content_storage.read_revision_source(&key).await?, bytes);
        Ok(())
    }
    .await;
    fixture.cleanup().await?;
    result
}
