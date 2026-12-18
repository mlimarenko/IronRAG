mod content;
mod identity;
mod materialization;
mod types;
mod web;

pub(crate) use content::{AdmissionSource, admit_content_request, update_document_hint};
pub use content::{admit_content_with_failpoint, admit_visibility_intent_with_failpoint};
pub(crate) use materialization::admit_web_capture_in_transaction;
pub use materialization::admit_web_capture_materialization_with_failpoint;
pub use types::{
    AdmissionError, AdmissionFailpoint, AdmissionIngestJobRow, AdmissionOutcome,
    ContentAdmissionBundle, ContentAdmissionRequest, ContentAdmissionTarget, RevisionAdmission,
    VisibilityAdmissionBundle, VisibilityAdmissionRequest,
    WebCaptureMaterializationAdmissionBundle, WebCaptureMaterializationAdmissionRequest,
    WebRunAdmissionBundle, WebRunAdmissionRequest,
};
pub use web::admit_web_run_with_failpoint;
pub(crate) use web::{WebPageAdmission, queue_web_discovered_page};

use sqlx::{Acquire, Postgres, QueryBuilder, Transaction};
use uuid::Uuid;

use self::types::{AdmissionIngestJobRow as JobRow, MutationIdentityRow};
use super::{content_mutation_repository, ops_repository};

const MUTATION_COLUMNS: &str = content_mutation_repository::content_mutation_projection!();

#[derive(Clone, Copy)]
pub(super) struct MutationKey<'a> {
    workspace_id: Uuid,
    principal_id: Option<Uuid>,
    scope: &'a str,
    surface: &'a str,
    key: Option<&'a str>,
}

const KEY_OWNERS: &str = "select r.id, r.workspace_id, r.idempotency_scope,
    exists(select 1 from content_mutation_predecessor_audit a where a.id=r.id) as historical
    from content_mutation_reference r where r.request_surface=$1::surface_kind and r.idempotency_key=$2
    and (r.idempotency_scope=$3 or r.reservation_principal_id=$4) order by r.id";

/// Bound both staging and admission locks. Workers processing accepted runs
/// and reclaiming staged files use their own transactions.
pub(crate) async fn begin_request_admission(
    postgres: &sqlx::PgPool,
) -> Result<Transaction<'static, Postgres>, sqlx::Error> {
    // Deduplication must see the writer that committed while we waited.
    let mut transaction = postgres.begin_with("begin isolation level read committed").await?;
    // pg_settings reports milliseconds; zero means unlimited. Keep stricter limits.
    sqlx::query(
        "select set_config('lock_timeout', least(nullif(setting::int, 0), 2000)::text, true)
         from pg_settings where name = 'lock_timeout'",
    )
    .fetch_one(&mut *transaction)
    .await?;
    Ok(transaction)
}

enum DocumentTarget<'a> {
    Existing(Uuid),
    Create {
        external_key: Option<&'a str>,
        key: MutationKey<'a>,
        page: Option<&'a WebCaptureMaterializationAdmissionRequest>,
    },
    WebRun,
}

impl DocumentTarget<'_> {
    async fn reserve(
        self,
        transaction: &mut Transaction<'_, Postgres>,
        library_id: Uuid,
    ) -> Result<bool, sqlx::Error> {
        use super::ingest_repository::preparation::try_document_turn;

        match self {
            Self::WebRun => Ok(true),
            Self::Existing(id) => try_document_turn(transaction, id).await,
            Self::Create { external_key, key, page } => {
                // Reserve only the document that can be locked. A replay bypasses
                // deduplication, and a duplicate skips the external-key lookup.
                let replay = sqlx::query_scalar::<_, Uuid>(sqlx::AssertSqlSafe(format!(
                    "select item.document_id from ({KEY_OWNERS}) owner
                     join content_mutation_item item on item.mutation_id = owner.id
                     where owner.workspace_id = $5 and owner.idempotency_scope = $3
                       and not owner.historical and item.document_id is not null"
                )))
                .bind(key.surface)
                .bind(key.key)
                .bind(key.scope)
                .bind(key.principal_id)
                .bind(key.workspace_id)
                .fetch_optional(&mut **transaction)
                .await?;
                if let Some(id) = replay {
                    return try_document_turn(transaction, id).await;
                }
                if let Some(page) = page
                    && let Some(id) =
                        materialization::readable_duplicate(transaction, page, false).await?
                {
                    return try_document_turn(transaction, id).await;
                }
                if let Some(external_key) = external_key
                    && let Some(id) = sqlx::query_scalar(
                        "select id from content_document where library_id = $1
                         and external_key = $2 and document_state = 'active'",
                    )
                    .bind(library_id)
                    .bind(external_key.trim())
                    .fetch_optional(&mut **transaction)
                    .await?
                {
                    return try_document_turn(transaction, id).await;
                }
                Ok(true)
            }
        }
    }
}

async fn lock_document_admission(
    transaction: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    library_id: Uuid,
    target: DocumentTarget<'_>,
) -> Result<(), AdmissionError> {
    // Only the first admission competes with the prepared writer.
    sqlx::query(
        "select pg_advisory_xact_lock(hashtextextended('content.admission:' || $1::uuid::text, 0))",
    )
    .bind(library_id)
    .execute(&mut **transaction)
    .await?;
    let mut turn = transaction.begin().await?;
    super::ingest_repository::preparation::queue_publication(&mut turn, library_id).await?;
    if let Some(state) = lock_library_state(&mut turn, workspace_id, library_id, true).await? {
        require_active(library_id, &state)?;
        if target.reserve(&mut turn, library_id).await? {
            turn.commit().await?;
            return Ok(());
        }
    }
    // A lifecycle owner may need the writer's job. Drop the turn before
    // waiting on it or on a document already reserved by that writer.
    turn.rollback().await?;
    let Some(state) = lock_library_state(transaction, workspace_id, library_id, false).await?
    else {
        return Err(AdmissionError::InvariantViolation("workspace/library scope does not exist"));
    };
    require_active(library_id, &state)
}

async fn lock_library_state(
    transaction: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    library_id: Uuid,
    skip_locked: bool,
) -> Result<Option<String>, sqlx::Error> {
    let mut query =
        QueryBuilder::new("select lifecycle_state::text from catalog_library where id = ");
    query
        .push_bind(library_id)
        .push(" and workspace_id = ")
        .push_bind(workspace_id)
        .push(" for no key update");
    if skip_locked {
        query.push(" skip locked");
    }
    query.build_query_scalar().fetch_optional(&mut **transaction).await
}

fn require_active(library_id: Uuid, lifecycle_state: &str) -> Result<(), AdmissionError> {
    if lifecycle_state != "active" {
        return Err(AdmissionError::LibraryArchived { library_id });
    }
    Ok(())
}

pub(super) fn idempotency_scope(workspace_id: Uuid, principal_id: Option<Uuid>) -> String {
    principal_id.map_or_else(
        || format!("v1:system:{workspace_id}"),
        |principal_id| format!("v1:principal:{workspace_id}:{principal_id}"),
    )
}

/// Finds a bound key only to bypass fresh-content deduplication. Callers must
/// still use atomic admission to validate and replay its immutable request.
pub async fn has_bound_content_key(
    postgres: &sqlx::PgPool,
    workspace_id: Uuid,
    principal_id: Option<Uuid>,
    request_surface: &str,
    key: Option<&str>,
) -> Result<bool, sqlx::Error> {
    let Some(key) = key.map(str::trim).filter(|key| !key.is_empty()) else {
        return Ok(false);
    };
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!("select exists({KEY_OWNERS})")))
        .bind(request_surface)
        .bind(key)
        .bind(idempotency_scope(workspace_id, principal_id))
        .bind(principal_id)
        .fetch_one(postgres)
        .await
}

pub use identity::{
    RevisionAdmissionEvidence, fingerprint, verified_revision_admission, verify_fingerprint,
};

fn check_failpoint(
    requested: Option<AdmissionFailpoint>,
    current: AdmissionFailpoint,
) -> Result<(), AdmissionError> {
    if requested == Some(current) {
        return Err(AdmissionError::InjectedFailure(current));
    }
    Ok(())
}

async fn find_mutation_for_update(
    transaction: &mut Transaction<'_, Postgres>,
    key: MutationKey<'_>,
) -> Result<Option<MutationIdentityRow>, AdmissionError> {
    let Some(value) = key.key else {
        return Ok(None);
    };
    content_mutation_repository::lock_mutation_key_namespace(
        transaction,
        key.scope,
        key.surface,
        key.key,
        key.principal_id,
    )
    .await?;
    let owners: Vec<(Uuid, Uuid, Option<String>, bool)> =
        sqlx::query_as(sqlx::AssertSqlSafe(format!("{KEY_OWNERS} for update of r")))
            .bind(key.surface)
            .bind(value)
            .bind(key.scope)
            .bind(key.principal_id)
            .fetch_all(&mut **transaction)
            .await?;
    let Some(first) = owners.first() else {
        return Ok(None);
    };
    if owners.len() != 1
        || first.3
        || first.1 != key.workspace_id
        || first.2.as_deref() != Some(key.scope)
    {
        return Err(AdmissionError::IdempotencyConflict { mutation_id: first.0 });
    }
    let query = format!(
        "select {MUTATION_COLUMNS}, m.request_identity
         from content_mutation m join content_mutation_reference r on r.id=m.id
         where m.id=$1 for update of m"
    );
    let modern = sqlx::query_as::<_, MutationIdentityRow>(sqlx::AssertSqlSafe(query))
        .bind(first.0)
        .fetch_optional(&mut **transaction)
        .await?;
    modern.map(Some).ok_or(AdmissionError::IdempotencyConflict { mutation_id: first.0 })
}

struct NewMutation<'a> {
    pub workspace_id: Uuid,
    pub library_id: Uuid,
    pub operation_kind: &'a str,
    pub requested_by_principal_id: Option<Uuid>,
    pub request_surface: &'a str,
    pub idempotency_key: Option<&'a str>,
    pub source_identity: Option<&'a str>,
    pub idempotency_scope: &'a str,
    pub request_fingerprint: &'a str,
    pub request_identity: &'a serde_json::Value,
}

async fn insert_mutation(
    transaction: &mut Transaction<'_, Postgres>,
    input: NewMutation<'_>,
) -> Result<content_mutation_repository::ContentMutationRow, AdmissionError> {
    let id = Uuid::now_v7();
    content_mutation_repository::reserve_mutation_reference(
        transaction,
        content_mutation_repository::MutationReferenceReservation {
            id,
            workspace_id: input.workspace_id,
            library_id: input.library_id,
            principal_id: input.requested_by_principal_id,
            surface: input.request_surface,
            scope: input.idempotency_scope,
            key: input.idempotency_key,
        },
    )
    .await?;
    let query = format!(
        "with inserted as (insert into content_mutation (
            id, workspace_id, library_id, operation_kind,
            requested_by_principal_id,
            source_identity, mutation_state, requested_at,
             request_fingerprint, request_identity
         ) values (
            $1, $2, $3, $4::content_mutation_operation_kind,
            $5, $6, 'accepted', now(), $7, $8
         ) returning *) select {MUTATION_COLUMNS}, m.request_identity from inserted m
         join content_mutation_reference r on r.id=m.id"
    );
    let mutation = sqlx::query_as::<_, MutationIdentityRow>(sqlx::AssertSqlSafe(query))
        .bind(id)
        .bind(input.workspace_id)
        .bind(input.library_id)
        .bind(input.operation_kind)
        .bind(input.requested_by_principal_id)
        .bind(input.source_identity)
        .bind(input.request_fingerprint)
        .bind(input.request_identity)
        .fetch_one(&mut **transaction)
        .await?;
    Ok(mutation.into_row())
}

async fn load_operation_by_subject(
    transaction: &mut Transaction<'_, Postgres>,
    subject_kind: &str,
    subject_id: Uuid,
) -> Result<Option<ops_repository::OpsAsyncOperationRow>, AdmissionError> {
    Ok(sqlx::query_as::<_, ops_repository::OpsAsyncOperationRow>(
        "select
            id, workspace_id, library_id, operation_kind,
            surface_kind::text as surface_kind, status::text as status,
            subject_kind, subject_id, parent_async_operation_id,
            created_at, completed_at, failure_code, failure_disposition, result_json
         from ops_async_operation
         where subject_kind = $1 and subject_id = $2
         order by created_at desc, id desc
         limit 1
         for update",
    )
    .bind(subject_kind)
    .bind(subject_id)
    .fetch_optional(&mut **transaction)
    .await?)
}

async fn load_job(
    transaction: &mut Transaction<'_, Postgres>,
    mutation_id: Uuid,
    job_kind: &str,
) -> Result<Option<JobRow>, AdmissionError> {
    Ok(sqlx::query_as::<_, JobRow>(
        "select
            id, mutation_id, mutation_item_id, async_operation_id,
            knowledge_document_id, knowledge_revision_id,
            job_kind::text as job_kind, dedupe_key
         from ingest_job
         where mutation_id = $1 and job_kind = $2::ingest_job_kind
         order by queued_at asc, id asc
         limit 1
         for update",
    )
    .bind(mutation_id)
    .bind(job_kind)
    .fetch_optional(&mut **transaction)
    .await?)
}

struct NewJob<'a> {
    pub workspace_id: Uuid,
    pub library_id: Uuid,
    pub mutation_id: Uuid,
    pub mutation_item_id: Option<Uuid>,
    pub async_operation_id: Uuid,
    pub knowledge_document_id: Option<Uuid>,
    pub knowledge_revision_id: Option<Uuid>,
    pub job_kind: &'a str,
    pub priority: i32,
    pub dedupe_key: &'a str,
}

async fn insert_job(
    transaction: &mut Transaction<'_, Postgres>,
    input: NewJob<'_>,
) -> Result<JobRow, AdmissionError> {
    Ok(sqlx::query_as::<_, JobRow>(
        "insert into ingest_job (
            id, workspace_id, library_id, mutation_id, mutation_item_id,
            connector_id, async_operation_id, knowledge_document_id,
            knowledge_revision_id, job_kind, queue_state, priority,
            dedupe_key, queued_at, available_at
         ) values (
            $1, $2, $3, $4, $5, null, $6, $7, $8,
            $9::ingest_job_kind, 'queued', $10, $11, now(), now()
         )
         returning
            id, mutation_id, mutation_item_id, async_operation_id,
            knowledge_document_id, knowledge_revision_id,
            job_kind::text as job_kind, dedupe_key",
    )
    .bind(Uuid::now_v7())
    .bind(input.workspace_id)
    .bind(input.library_id)
    .bind(input.mutation_id)
    .bind(input.mutation_item_id)
    .bind(input.async_operation_id)
    .bind(input.knowledge_document_id)
    .bind(input.knowledge_revision_id)
    .bind(input.job_kind)
    .bind(input.priority)
    .bind(input.dedupe_key)
    .fetch_one(&mut **transaction)
    .await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idempotency_scope_separates_system_and_principal_requests() {
        let workspace_id = Uuid::nil();
        let principal_id = Uuid::max();

        assert_eq!(
            idempotency_scope(workspace_id, None),
            "v1:system:00000000-0000-0000-0000-000000000000"
        );
        assert_eq!(
            idempotency_scope(workspace_id, Some(principal_id)),
            "v1:principal:00000000-0000-0000-0000-000000000000:ffffffff-ffff-ffff-ffff-ffffffffffff"
        );
    }

    #[test]
    fn fingerprint_is_stable_and_uses_versioned_sha256_format() {
        let value = serde_json::json!({
            "workspaceId": Uuid::nil(), "libraryId": Uuid::max(),
            "operationKind": "delete", "sourceIdentity": null,
            "materializationToken": null,
            "target": {"kind": "existing", "documentId": Uuid::nil()},
            "revision": null, "replacement": null,
        });

        let computed_fingerprint = fingerprint(&value).unwrap();

        assert_eq!(computed_fingerprint, fingerprint(&value).unwrap());
        assert!(computed_fingerprint.starts_with("v1:sha256:"));
        assert_eq!(computed_fingerprint.len(), "v1:sha256:".len() + 64);
    }

    #[test]
    fn check_failpoint_rejects_only_the_requested_stage() {
        assert!(
            check_failpoint(Some(AdmissionFailpoint::AfterJob), AdmissionFailpoint::AfterJob)
                .is_err()
        );
        assert!(
            check_failpoint(Some(AdmissionFailpoint::AfterJob), AdmissionFailpoint::AfterHead)
                .is_ok()
        );
        assert!(check_failpoint(None, AdmissionFailpoint::AfterJob).is_ok());
    }
}
