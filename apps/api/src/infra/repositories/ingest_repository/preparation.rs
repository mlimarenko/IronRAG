use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use super::lock_latest_leased_revision_attempt;
use crate::infra::{
    knowledge_plane::{IngestAttemptMutationOutcome, IngestRevisionWriteAuthority},
    repositories::catalog_repository,
};

/// Queue bulk writers before any row lock. Otherwise one writer can block
/// another's final lock upgrade and force it to rebuild the same indexes.
async fn queue_writer(
    pool: &PgPool,
    library_id: Uuid,
) -> Result<Transaction<'static, Postgres>, sqlx::Error> {
    let mut transaction = pool.begin().await?;
    sqlx::query("select pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("content.chunk-publication:{library_id}"))
        .execute(&mut *transaction)
        .await?;
    Ok(transaction)
}

pub(crate) fn lock_unavailable(error: &sqlx::Error) -> bool {
    matches!(error, sqlx::Error::Database(e) if e.code().as_deref() == Some("55P03"))
}

/// A same-document admission may need our job or revision. Never wait for its
/// turn while holding either row.
pub(crate) async fn try_document_turn(
    transaction: &mut Transaction<'_, Postgres>,
    document_id: Uuid,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("select pg_try_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("content.preparation-document:{document_id}"))
        .fetch_one(&mut **transaction)
        .await
}

pub(crate) async fn queue_publication(
    transaction: &mut Transaction<'_, Postgres>,
    library_id: Uuid,
) -> Result<(), sqlx::Error> {
    sqlx::query("select pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("content.admission-publication:{library_id}"))
        .execute(&mut **transaction)
        .await?;
    Ok(())
}

pub(crate) struct PreparationWrite<'a> {
    pool: &'a PgPool,
    authority: IngestRevisionWriteAuthority,
    pub(crate) transaction: Transaction<'static, Postgres>,
}

pub(crate) enum PreparationChange {
    BlocksOrFacts,
    Chunks,
}

impl PreparationChange {
    pub(crate) async fn commit(
        self,
        mut transaction: Transaction<'_, Postgres>,
        library_id: Uuid,
    ) -> Result<(), sqlx::Error> {
        if matches!(self, Self::Chunks) {
            catalog_repository::touch_library_source_truth_version_with_executor(
                &mut *transaction,
                library_id,
            )
            .await?;
        }
        transaction.commit().await
    }
}

impl<'a> PreparationWrite<'a> {
    /// Keep deletion and lease changes out, but allow sibling admissions
    /// while PostgreSQL writes the blocks, chunks or facts and their indexes.
    pub(crate) async fn begin(
        pool: &'a PgPool,
        authority: IngestRevisionWriteAuthority,
    ) -> Result<Option<Self>, sqlx::Error> {
        let IngestRevisionWriteAuthority { workspace_id, library_id, attempt_id, revision_id } =
            authority;
        let mut transaction = queue_writer(pool, library_id).await?;
        let active = sqlx::query(
            "select id from catalog_library
             where id = $1 and workspace_id = $2 and lifecycle_state = 'active'
             for key share",
        )
        .bind(library_id)
        .bind(workspace_id)
        .fetch_optional(&mut *transaction)
        .await?;
        if active.is_none()
            || !lock_latest_leased_revision_attempt(
                &mut transaction,
                library_id,
                attempt_id,
                revision_id,
            )
            .await?
        {
            transaction.rollback().await?;
            return Ok(None);
        }
        Ok(Some(Self { pool, authority, transaction }))
    }

    async fn lock_publication(&mut self, document_id: Uuid) -> Result<bool, sqlx::Error> {
        let IngestRevisionWriteAuthority { workspace_id, library_id, .. } = self.authority;
        if try_document_turn(&mut self.transaction, document_id).await? {
            queue_publication(&mut self.transaction, library_id).await?;
        }
        Ok(sqlx::query(
            "select id from catalog_library
             where id = $1 and workspace_id = $2 and lifecycle_state = 'active'
             for no key update nowait",
        )
        .bind(library_id)
        .bind(workspace_id)
        .fetch_optional(&mut *self.transaction)
        .await?
        .is_some())
    }

    /// A lifecycle writer may already hold the parent and need our job.
    /// On conflict, roll back before waiting. `None` requires a fresh lease
    /// check and a full retry, never a commit of the staged rows.
    pub(crate) async fn publish<T>(
        mut self,
        document_id: Uuid,
        staged: T,
        change: PreparationChange,
    ) -> Result<Option<IngestAttemptMutationOutcome<T>>, sqlx::Error> {
        let IngestRevisionWriteAuthority { workspace_id, library_id, .. } = self.authority;
        match self.lock_publication(document_id).await {
            Ok(true) => {
                change.commit(self.transaction, library_id).await?;
                Ok(Some(IngestAttemptMutationOutcome::Applied(staged)))
            }
            Ok(false) => {
                self.transaction.rollback().await?;
                Ok(Some(IngestAttemptMutationOutcome::AuthorityLost))
            }
            Err(error) if lock_unavailable(&error) => {
                self.transaction.rollback().await?;
                let mut wait = queue_writer(self.pool, library_id).await?;
                let exists = catalog_repository::lock_library_for_lifecycle_event_with_executor(
                    &mut *wait,
                    workspace_id,
                    library_id,
                )
                .await?;
                wait.rollback().await?;
                Ok((!exists).then_some(IngestAttemptMutationOutcome::AuthorityLost))
            }
            Err(error) => Err(error),
        }
    }
}
