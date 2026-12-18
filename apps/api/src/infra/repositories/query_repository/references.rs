use super::*;

pub(crate) struct AdmittedSearchChunk {
    pub(crate) chunk: crate::infra::knowledge_rows::KnowledgeChunkRow,
    pub(crate) snapshot:
        crate::infra::repositories::content_document_head_repository::ContentDocumentReadSnapshot,
    pub(crate) rank: i32,
}

/// Append both projections while the publication and the validated chunk remain locked.
pub(crate) async fn append_admitted_search_chunks(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    execution_id: Uuid,
    bundle_id: Uuid,
    workspace_id: Uuid,
    library_id: Uuid,
    candidates: &[AdmittedSearchChunk],
    reason: &str,
) -> Result<(), sqlx::Error> {
    if candidates.is_empty() {
        return Ok(());
    }
    let tx: &mut PgConnection = tx.as_mut();
    let linked: bool = sqlx::query_scalar(
        "select exists (
            select 1 from knowledge_context_bundle b
            join query_execution e on e.id = b.query_execution_id
            where b.bundle_id = $1 and e.id = $2 and e.context_bundle_id = b.bundle_id
              and b.workspace_id = $3 and e.workspace_id = $3
              and b.library_id = $4 and e.library_id = $4
            for share of b, e nowait
        )",
    )
    .bind(bundle_id)
    .bind(execution_id)
    .bind(workspace_id)
    .bind(library_id)
    .fetch_one(&mut *tx)
    .await?;
    if !linked {
        return Err(sqlx::Error::RowNotFound);
    }

    let mut ordered: Vec<_> = candidates.iter().collect();
    ordered.sort_by_key(|candidate| (candidate.chunk.document_id, candidate.chunk.chunk_id));
    let mut chunk_ids = Vec::new();
    let mut ranks = Vec::new();
    for candidate in ordered {
        let chunk = &candidate.chunk;
        // Never wait while holding locks from this or an earlier candidate:
        // ingest can lock knowledge_revision before the document head.
        let document: Option<Uuid> =
            sqlx::query_scalar("select id from content_document where id = $1 for share nowait")
                .bind(chunk.document_id)
                .fetch_optional(&mut *tx)
                .await?;
        if document.is_none() {
            return Err(sqlx::Error::RowNotFound);
        }
        let locked: Option<Uuid> = sqlx::query_scalar(
            "select h.document_id from content_document_head h
             join content_revision r on r.id = $2 and r.document_id = h.document_id
             join knowledge_revision kr on kr.revision_id = r.id
             join knowledge_chunk k on k.chunk_id = $3 and k.revision_id = r.id
             where h.document_id = $1
             for share of h, r, kr, k nowait",
        )
        .bind(chunk.document_id)
        .bind(chunk.revision_id)
        .bind(chunk.chunk_id)
        .fetch_optional(&mut *tx)
        .await?;
        if locked.is_none() {
            return Err(sqlx::Error::RowNotFound);
        }
        let current: bool = sqlx::query_scalar(
            "select exists (
                select 1 from content_current_revision c
                join knowledge_chunk k on k.chunk_id = $1
                where c.document_id = $2 and c.revision_id = $3
                  and c.workspace_id = $4 and c.library_id = $5
                  and c.visibility_intent_id is not distinct from $6
                  and k.document_id = c.document_id and k.revision_id = c.revision_id
                  and k.workspace_id = c.workspace_id and k.library_id = c.library_id
                  and k.chunk_state = 'ready'
                  and k.span_start is not distinct from $7
                  and k.span_end is not distinct from $8
                  and k.content_text = $9 and k.normalized_text = $10
                  and k.window_text is not distinct from $11
            )",
        )
        .bind(chunk.chunk_id)
        .bind(chunk.document_id)
        .bind(chunk.revision_id)
        .bind(workspace_id)
        .bind(library_id)
        .bind(candidate.snapshot.head.visibility_intent_id)
        .bind(chunk.span_start)
        .bind(chunk.span_end)
        .bind(&chunk.content_text)
        .bind(&chunk.normalized_text)
        .bind(&chunk.window_text)
        .fetch_one(&mut *tx)
        .await?;
        if !current {
            return Err(sqlx::Error::RowNotFound);
        }
        chunk_ids.push(chunk.chunk_id);
        ranks.push(candidate.rank);
    }
    if !chunk_ids.is_empty() {
        sqlx::query(
            "insert into knowledge_bundle_chunk
                 (bundle_id, chunk_id, library_id, rank, score, inclusion_reason, created_at)
             select $1, chunk_id, $2, rank, 1.0, $5, now()
             from (
                 select distinct on (chunk_id) chunk_id, rank
                 from unnest($3::uuid[], $4::int[]) with ordinality
                      as input(chunk_id, rank, ord)
                 order by chunk_id, ord
             ) deduplicated
             on conflict (bundle_id, chunk_id) do update
             set inclusion_reason = excluded.inclusion_reason",
        )
        .bind(bundle_id)
        .bind(library_id)
        .bind(&chunk_ids)
        .bind(&ranks)
        .bind(reason)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "insert into query_chunk_reference (execution_id, chunk_id, rank, score)
             select $1, chunk_id, rank, 1.0
             from unnest($2::uuid[], $3::int[]) as input(chunk_id, rank)
             on conflict (execution_id, chunk_id) do nothing",
        )
        .bind(execution_id)
        .bind(&chunk_ids)
        .bind(&ranks)
        .execute(&mut *tx)
        .await?;
    }
    Ok(())
}

/// One row that will land in `query_chunk_reference`. The turn layer
/// captures these in `RuntimeStructuredQueryResult.chunk_references`
/// and forwards them to `append_chunk_references` once it has an
/// `execution_id`. Keeping the repo-layer type small and insert-only
/// avoids leaking the internal `RuntimeMatchedChunk` into the query
/// repository surface.
#[derive(Debug, Clone, Copy)]
pub struct NewQueryChunkReference {
    pub chunk_id: Uuid,
    pub rank: i32,
    pub score: f64,
}

/// Persist the final ranked chunks that shaped a query execution's
/// answer context into `query_chunk_reference`. The write is an UNNEST
/// batch insert — one Postgres round-trip regardless of how many
/// chunks landed in the bundle. `ON CONFLICT DO NOTHING` makes the
/// call idempotent if the turn layer ever retries after a transient
/// failure on a later step (the caller holds the `execution_id` so a
/// replay cannot produce mismatched rows).
///
/// No-op when `references` is empty — avoids a redundant round-trip
/// on turns that produced no retrieved chunks.
pub async fn append_chunk_references(
    postgres: &PgPool,
    execution_id: Uuid,
    references: &[NewQueryChunkReference],
) -> Result<u64, sqlx::Error> {
    if references.is_empty() {
        return Ok(0);
    }
    let chunk_ids: Vec<Uuid> = references.iter().map(|reference| reference.chunk_id).collect();
    let ranks: Vec<i32> = references.iter().map(|reference| reference.rank).collect();
    let scores: Vec<f64> = references.iter().map(|reference| reference.score).collect();
    let result = sqlx::query(
        "insert into query_chunk_reference (execution_id, chunk_id, rank, score)
         select $1, chunk_id, rank, score
         from unnest($2::uuid[], $3::int[], $4::double precision[])
              as input(chunk_id, rank, score)
         on conflict (execution_id, chunk_id) do nothing",
    )
    .bind(execution_id)
    .bind(&chunk_ids)
    .bind(&ranks)
    .bind(&scores)
    .execute(postgres)
    .await?;
    Ok(result.rows_affected())
}

/// Deletes persisted query references that point at knowledge contributed by one document.
///
/// # Errors
/// Returns any `SQLx` error raised while deleting the persisted query references.
pub async fn delete_query_execution_references_by_document(
    pool: &PgPool,
    library_id: Uuid,
    document_id: Uuid,
) -> Result<u64, sqlx::Error> {
    let chunk_result = sqlx::query(
        "delete from query_chunk_reference as reference
         using query_execution as execution
         where reference.execution_id = execution.id
           and execution.library_id = $1
           and exists (
               select 1
               from content_chunk
               join content_revision
                 on content_revision.id = content_chunk.revision_id
               where content_chunk.id = reference.chunk_id
                 and content_revision.document_id = $2
           )",
    )
    .bind(library_id)
    .bind(document_id)
    .execute(pool)
    .await?;
    Ok(chunk_result.rows_affected())
}

/// Deletes persisted query references that point at knowledge contributed by one content revision.
///
/// # Errors
/// Returns any `SQLx` error raised while deleting revision-scoped query references.
pub async fn delete_query_execution_references_by_content_revision(
    pool: &PgPool,
    library_id: Uuid,
    document_id: Uuid,
    revision_id: Uuid,
) -> Result<u64, sqlx::Error> {
    delete_query_execution_references_by_content_revision_with_executor(
        pool,
        library_id,
        document_id,
        revision_id,
    )
    .await
}

pub async fn delete_query_execution_references_by_content_revision_with_executor<'e, E>(
    executor: E,
    library_id: Uuid,
    document_id: Uuid,
    revision_id: Uuid,
) -> Result<u64, sqlx::Error>
where
    E: sqlx::Executor<'e, Database = sqlx::Postgres>,
{
    let chunk_result = sqlx::query(
        "delete from query_chunk_reference as reference
         using query_execution as execution
         where reference.execution_id = execution.id
           and execution.library_id = $1
           and exists (
               select 1
               from content_chunk
               join content_revision
                 on content_revision.id = content_chunk.revision_id
               where content_chunk.id = reference.chunk_id
                 and content_revision.document_id = $2
                 and content_chunk.revision_id = $3
           )",
    )
    .bind(library_id)
    .bind(document_id)
    .bind(revision_id)
    .execute(executor)
    .await?;
    Ok(chunk_result.rows_affected())
}
