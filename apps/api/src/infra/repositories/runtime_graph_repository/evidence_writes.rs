use sqlx::{Executor, PgPool, Postgres};
use uuid::Uuid;

use super::types::RuntimeGraphEvidenceRow;

/// Provenance columns a runtime graph evidence identity is built from.
///
/// The named payload keeps the target identity plus every optional identifier
/// from being passed positionally; the same fields also appear on
/// [`CreateRuntimeGraphEvidenceInput`] and [`GraphEvidenceChunkContext`].
pub(super) struct RuntimeGraphEvidenceIdentityInput<'a> {
    pub target_kind: &'a str,
    pub target_id: Uuid,
    pub document_id: Option<Uuid>,
    pub revision_id: Option<Uuid>,
    pub activated_by_attempt_id: Option<Uuid>,
    pub chunk_id: Option<Uuid>,
    pub page_ref: Option<&'a str>,
    pub source_file_name: Option<&'a str>,
}

pub(super) fn runtime_graph_evidence_identity_prefix(
    input: RuntimeGraphEvidenceIdentityInput<'_>,
) -> String {
    format!(
        "{}:{}:{}:{}:{}:{}:{}:{}:",
        input.target_kind,
        input.target_id,
        input.document_id.map_or_else(|| "none".to_string(), |value| value.to_string()),
        input.revision_id.map_or_else(|| "none".to_string(), |value| value.to_string()),
        input.activated_by_attempt_id.map_or_else(|| "none".to_string(), |value| value.to_string()),
        input.chunk_id.map_or_else(|| "none".to_string(), |value| value.to_string()),
        input.page_ref.unwrap_or("none"),
        input.source_file_name.unwrap_or("none"),
    )
}

pub(super) fn runtime_graph_evidence_identity_key(
    input: RuntimeGraphEvidenceIdentityInput<'_>,
    evidence_context_key: &str,
) -> String {
    format!("{}{}", runtime_graph_evidence_identity_prefix(input), evidence_context_key)
}
/// Values required to create or refresh one runtime graph evidence link.
///
/// The named payload makes the evidence provenance explicit at call sites and
/// prevents unrelated optional identifiers from being swapped positionally.
pub struct CreateRuntimeGraphEvidenceInput<'a> {
    pub library_id: Uuid,
    pub target_kind: &'a str,
    pub target_id: Uuid,
    pub document_id: Option<Uuid>,
    pub revision_id: Option<Uuid>,
    pub activated_by_attempt_id: Option<Uuid>,
    pub chunk_id: Option<Uuid>,
    pub source_file_name: Option<&'a str>,
    pub page_ref: Option<&'a str>,
    pub evidence_text: &'a str,
    pub confidence_score: Option<f64>,
    pub evidence_context_key: &'a str,
}

/// Creates a runtime graph evidence link.
///
/// # Errors
/// Returns any `SQLx` error raised while inserting the evidence record.
pub async fn create_runtime_graph_evidence(
    pool: &PgPool,
    input: CreateRuntimeGraphEvidenceInput<'_>,
) -> Result<RuntimeGraphEvidenceRow, sqlx::Error> {
    let evidence_identity_key = runtime_graph_evidence_identity_key(
        RuntimeGraphEvidenceIdentityInput {
            target_kind: input.target_kind,
            target_id: input.target_id,
            document_id: input.document_id,
            revision_id: input.revision_id,
            activated_by_attempt_id: input.activated_by_attempt_id,
            chunk_id: input.chunk_id,
            page_ref: input.page_ref,
            source_file_name: input.source_file_name,
        },
        input.evidence_context_key,
    );
    sqlx::query_as::<_, RuntimeGraphEvidenceRow>(
        "insert into runtime_graph_evidence (
            id, library_id, evidence_identity_key, target_kind, target_id, document_id, revision_id, activated_by_attempt_id,
            chunk_id, source_file_name, page_ref, evidence_text, confidence_score
         ) values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)
         on conflict (library_id, evidence_identity_key) do update
         set document_id = excluded.document_id,
             revision_id = excluded.revision_id,
             activated_by_attempt_id = excluded.activated_by_attempt_id,
             chunk_id = excluded.chunk_id,
             source_file_name = excluded.source_file_name,
             page_ref = excluded.page_ref,
             evidence_text = excluded.evidence_text,
             confidence_score = excluded.confidence_score
         returning id, library_id, target_kind, target_id, document_id, revision_id, chunk_id, source_file_name,
            page_ref, evidence_text, confidence_score, created_at",
    )
    .bind(Uuid::now_v7())
    .bind(input.library_id)
    .bind(&evidence_identity_key)
    .bind(input.target_kind)
    .bind(input.target_id)
    .bind(input.document_id)
    .bind(input.revision_id)
    .bind(input.activated_by_attempt_id)
    .bind(input.chunk_id)
    .bind(input.source_file_name)
    .bind(input.page_ref)
    .bind(input.evidence_text)
    .bind(input.confidence_score)
    .fetch_one(pool)
    .await
}

/// Single per-row payload for `bulk_create_runtime_graph_evidence_for_chunk`.
///
/// All other evidence columns are constant per merge call (the chunk's
/// `document_id` / `revision_id` / `attempt_id` / `chunk_id` / `source_file_name` /
/// `evidence_text`), so the bulk insert sends N rows in one round-trip
/// instead of N separate INSERTs.
#[derive(Debug, Clone)]
pub struct GraphEvidenceTarget {
    pub target_kind: &'static str,
    pub target_id: Uuid,
    pub evidence_context_key: &'static str,
}

/// Chunk-level context shared by every row of one bulk evidence insert.
///
/// The named payload keeps the six optional identifiers and the shared text
/// columns from being passed positionally.
pub struct GraphEvidenceChunkContext<'a> {
    pub library_id: Uuid,
    pub document_id: Option<Uuid>,
    pub revision_id: Option<Uuid>,
    pub activated_by_attempt_id: Option<Uuid>,
    pub chunk_id: Option<Uuid>,
    pub source_file_name: Option<&'a str>,
    pub evidence_text: &'a str,
    pub confidence_score: Option<f64>,
    pub targets: &'a [GraphEvidenceTarget],
}

/// Bulk-inserts a batch of `runtime_graph_evidence` rows that share the same
/// chunk-level context (library / document / revision / attempt / chunk /
/// `source_file_name` / `evidence_text`). Replaces N sequential
/// `create_runtime_graph_evidence` calls with a single `INSERT ... SELECT
/// FROM unnest(...)` round-trip — for a typical chunk with 10 entities and
/// 10 relations, that's ~50 round-trips collapsed into 1.
///
/// # Errors
/// Returns any `SQLx` error raised while running the bulk insert.
pub async fn bulk_create_runtime_graph_evidence_for_chunk_with_executor<'e, E>(
    executor: E,
    context: GraphEvidenceChunkContext<'_>,
) -> Result<(), sqlx::Error>
where
    E: Executor<'e, Database = Postgres>,
{
    if context.targets.is_empty() {
        return Ok(());
    }
    // Postgres forbids `ON CONFLICT DO UPDATE` from touching the same
    // conflict target twice in one statement. The chunk merge happily
    // emits duplicate evidence rows when the same entity / edge gets
    // mentioned multiple times inside one chunk (e.g. an entity appears
    // both as itself and as the target of a relation), which produced
    // the runtime error
    //   ON CONFLICT DO UPDATE command cannot affect row a second time
    // and broke the entire chunk merge. Dedupe by `evidence_identity_key`
    // here so the bulk insert sees each unique row exactly once. Order
    // is preserved so the first occurrence wins.
    let count = context.targets.len();
    let mut seen = std::collections::HashSet::with_capacity(count);
    let mut ids = Vec::with_capacity(count);
    let mut identity_keys = Vec::with_capacity(count);
    let mut target_kinds = Vec::with_capacity(count);
    let mut target_ids = Vec::with_capacity(count);
    for target in context.targets {
        let identity_key = runtime_graph_evidence_identity_key(
            RuntimeGraphEvidenceIdentityInput {
                target_kind: target.target_kind,
                target_id: target.target_id,
                document_id: context.document_id,
                revision_id: context.revision_id,
                activated_by_attempt_id: context.activated_by_attempt_id,
                chunk_id: context.chunk_id,
                page_ref: None,
                source_file_name: context.source_file_name,
            },
            target.evidence_context_key,
        );
        if !seen.insert(identity_key.clone()) {
            continue;
        }
        ids.push(Uuid::now_v7());
        identity_keys.push(identity_key);
        target_kinds.push(target.target_kind.to_string());
        target_ids.push(target.target_id);
    }
    if ids.is_empty() {
        return Ok(());
    }

    sqlx::query(
        "insert into runtime_graph_evidence (
            id, library_id, evidence_identity_key, target_kind, target_id,
            document_id, revision_id, activated_by_attempt_id, chunk_id,
            source_file_name, page_ref, evidence_text, confidence_score
         )
         select
            ids.id, $2, ids.identity_key, ids.target_kind, ids.target_id,
            $3, $4, $5, $6, $7, NULL, $8, $9
         from unnest($1::uuid[], $10::text[], $11::text[], $12::uuid[])
            as ids(id, identity_key, target_kind, target_id)
         on conflict (library_id, evidence_identity_key) do update
         set document_id = excluded.document_id,
             revision_id = excluded.revision_id,
             activated_by_attempt_id = excluded.activated_by_attempt_id,
             chunk_id = excluded.chunk_id,
             source_file_name = excluded.source_file_name,
             page_ref = excluded.page_ref,
             evidence_text = excluded.evidence_text,
             confidence_score = excluded.confidence_score
         where runtime_graph_evidence.document_id is distinct from excluded.document_id
            or runtime_graph_evidence.revision_id is distinct from excluded.revision_id
            or runtime_graph_evidence.activated_by_attempt_id is distinct from excluded.activated_by_attempt_id
            or runtime_graph_evidence.chunk_id is distinct from excluded.chunk_id
            or runtime_graph_evidence.source_file_name is distinct from excluded.source_file_name
            or runtime_graph_evidence.page_ref is distinct from excluded.page_ref
            or runtime_graph_evidence.evidence_text is distinct from excluded.evidence_text
            or runtime_graph_evidence.confidence_score is distinct from excluded.confidence_score",
    )
    .bind(&ids)
    .bind(context.library_id)
    .bind(context.document_id)
    .bind(context.revision_id)
    .bind(context.activated_by_attempt_id)
    .bind(context.chunk_id)
    .bind(context.source_file_name)
    .bind(context.evidence_text)
    .bind(context.confidence_score)
    .bind(&identity_keys)
    .bind(&target_kinds)
    .bind(&target_ids)
    .execute(executor)
    .await
    .map(|_| ())
}

/// Bulk-inserts `runtime_graph_evidence` rows across multiple chunks in one
/// SQL statement while sending each chunk's `evidence_text` once via a CTE.
///
/// Deduplicates `evidence_identity_key` across the entire batch (first
/// occurrence wins) so PostgreSQL's `ON CONFLICT DO UPDATE` never visits the
/// same conflict key twice in one statement.
///
/// # Errors
/// Returns any `SQLx` error raised while running the batch evidence upsert.
pub async fn bulk_create_runtime_graph_evidence_for_chunks_with_executor<'e, E>(
    executor: E,
    library_id: Uuid,
    chunks: &[GraphEvidenceChunkContext<'_>],
) -> Result<(), sqlx::Error>
where
    E: Executor<'e, Database = Postgres>,
{
    let total_targets: usize = chunks.iter().map(|chunk| chunk.targets.len()).sum();
    if total_targets == 0 {
        return Ok(());
    }

    let mut seen = std::collections::HashSet::with_capacity(total_targets);
    let mut ids = Vec::with_capacity(total_targets);
    let mut identity_keys = Vec::with_capacity(total_targets);
    let mut target_kinds = Vec::with_capacity(total_targets);
    let mut target_ids = Vec::with_capacity(total_targets);
    let mut target_chunk_indices = Vec::with_capacity(total_targets);

    let mut chunk_indices = Vec::with_capacity(chunks.len());
    let mut document_ids = Vec::with_capacity(chunks.len());
    let mut revision_ids = Vec::with_capacity(chunks.len());
    let mut attempt_ids = Vec::with_capacity(chunks.len());
    let mut chunk_ids = Vec::with_capacity(chunks.len());
    let mut source_file_names = Vec::with_capacity(chunks.len());
    let mut evidence_texts = Vec::with_capacity(chunks.len());
    let mut confidence_scores = Vec::with_capacity(chunks.len());

    for (raw_idx, chunk) in chunks.iter().enumerate() {
        if chunk.targets.is_empty() {
            continue;
        }
        let chunk_idx = i32::try_from(raw_idx).map_err(|_| {
            sqlx::Error::InvalidArgument("too many chunks in evidence batch".into())
        })?;
        let mut chunk_has_rows = false;
        for target in chunk.targets {
            let identity_key = runtime_graph_evidence_identity_key(
                RuntimeGraphEvidenceIdentityInput {
                    target_kind: target.target_kind,
                    target_id: target.target_id,
                    document_id: chunk.document_id,
                    revision_id: chunk.revision_id,
                    activated_by_attempt_id: chunk.activated_by_attempt_id,
                    chunk_id: chunk.chunk_id,
                    page_ref: None,
                    source_file_name: chunk.source_file_name,
                },
                target.evidence_context_key,
            );
            if !seen.insert(identity_key.clone()) {
                continue;
            }
            chunk_has_rows = true;
            ids.push(Uuid::now_v7());
            identity_keys.push(identity_key);
            target_kinds.push(target.target_kind.to_string());
            target_ids.push(target.target_id);
            target_chunk_indices.push(chunk_idx);
        }
        if chunk_has_rows {
            chunk_indices.push(chunk_idx);
            document_ids.push(chunk.document_id);
            revision_ids.push(chunk.revision_id);
            attempt_ids.push(chunk.activated_by_attempt_id);
            chunk_ids.push(chunk.chunk_id);
            source_file_names.push(chunk.source_file_name);
            evidence_texts.push(chunk.evidence_text);
            confidence_scores.push(chunk.confidence_score);
        }
    }

    if ids.is_empty() {
        return Ok(());
    }

    sqlx::query(
        "with chunk_meta as (
            select *
            from unnest(
                $1::int[], $2::uuid[], $3::uuid[], $4::uuid[], $5::uuid[],
                $6::text[], $7::text[], $8::double precision[]
            ) as c(
                chunk_idx, document_id, revision_id, activated_by_attempt_id,
                chunk_id, source_file_name, evidence_text, confidence_score
            )
         ),
         targets as (
            select *
            from unnest($9::uuid[], $10::text[], $11::text[], $12::uuid[], $13::int[])
            as t(id, identity_key, target_kind, target_id, chunk_idx)
         )
         insert into runtime_graph_evidence (
            id, library_id, evidence_identity_key, target_kind, target_id,
            document_id, revision_id, activated_by_attempt_id, chunk_id,
            source_file_name, page_ref, evidence_text, confidence_score
         )
         select
            t.id, $14::uuid, t.identity_key, t.target_kind, t.target_id,
            c.document_id, c.revision_id, c.activated_by_attempt_id, c.chunk_id,
            c.source_file_name, NULL, c.evidence_text, c.confidence_score
         from targets t
         join chunk_meta c on c.chunk_idx = t.chunk_idx
         order by t.identity_key
         on conflict (library_id, evidence_identity_key) do update
         set document_id = excluded.document_id,
             revision_id = excluded.revision_id,
             activated_by_attempt_id = excluded.activated_by_attempt_id,
             chunk_id = excluded.chunk_id,
             source_file_name = excluded.source_file_name,
             page_ref = excluded.page_ref,
             evidence_text = excluded.evidence_text,
             confidence_score = excluded.confidence_score
         where runtime_graph_evidence.document_id is distinct from excluded.document_id
            or runtime_graph_evidence.revision_id is distinct from excluded.revision_id
            or runtime_graph_evidence.activated_by_attempt_id is distinct from excluded.activated_by_attempt_id
            or runtime_graph_evidence.chunk_id is distinct from excluded.chunk_id
            or runtime_graph_evidence.source_file_name is distinct from excluded.source_file_name
            or runtime_graph_evidence.page_ref is distinct from excluded.page_ref
            or runtime_graph_evidence.evidence_text is distinct from excluded.evidence_text
            or runtime_graph_evidence.confidence_score is distinct from excluded.confidence_score",
    )
    .bind(&chunk_indices)
    .bind(&document_ids)
    .bind(&revision_ids)
    .bind(&attempt_ids)
    .bind(&chunk_ids)
    .bind(&source_file_names)
    .bind(&evidence_texts)
    .bind(&confidence_scores)
    .bind(&ids)
    .bind(&identity_keys)
    .bind(&target_kinds)
    .bind(&target_ids)
    .bind(&target_chunk_indices)
    .bind(library_id)
    .execute(executor)
    .await
    .map(|_| ())
}

#[tracing::instrument(
    name = "graph.recalculate_target_support",
    skip_all,
    fields(nodes = node_ids.len(), edges = edge_ids.len())
)]
pub async fn recalculate_runtime_graph_support_counts_by_ids_with_executor(
    connection: &mut sqlx::PgConnection,
    library_id: Uuid,
    projection_version: i64,
    node_ids: &[Uuid],
    edge_ids: &[Uuid],
) -> Result<(u64, u64), sqlx::Error> {
    let mut node_rows_affected = 0_u64;
    for batch in node_ids.chunks(SUPPORT_COUNT_RECALCULATION_BATCH_SIZE) {
        let result = sqlx::query(RECALCULATE_RUNTIME_GRAPH_NODE_SUPPORT_COUNTS_BY_IDS_SQL)
            .bind(library_id)
            .bind(projection_version)
            .bind(batch)
            .execute(&mut *connection)
            .await?;
        node_rows_affected = node_rows_affected.saturating_add(result.rows_affected());
    }
    let mut edge_rows_affected = 0_u64;
    for batch in edge_ids.chunks(SUPPORT_COUNT_RECALCULATION_BATCH_SIZE) {
        let result = sqlx::query(RECALCULATE_RUNTIME_GRAPH_EDGE_SUPPORT_COUNTS_BY_IDS_SQL)
            .bind(library_id)
            .bind(projection_version)
            .bind(batch)
            .execute(&mut *connection)
            .await?;
        edge_rows_affected = edge_rows_affected.saturating_add(result.rows_affected());
    }
    Ok((node_rows_affected, edge_rows_affected))
}

// Probe the evidence index by exact target id. Without fresh statistics a
// nested loop can otherwise repeat the whole projection's aggregate per target.
macro_rules! recalculate_target_support_sql {
    ($table:literal, $kind:literal $(, $filter:literal)?) => {
        concat!(
            "with desired_counts as (
                 select target.id, support.support_count
                 from ",
            $table,
            " as target
                 cross join lateral (
                     select count(*)::int as support_count
                     from runtime_graph_evidence as evidence
                     join content_document as document
                       on document.id = evidence.document_id
                      and document.library_id = $1
                      and document.document_state = 'active'
                      and document.deleted_at is null
                     where evidence.library_id = $1
                       and evidence.target_kind = '",
            $kind,
            "'
                       and evidence.target_id = target.id
                 ) support
                 where target.library_id = $1
                   and target.projection_version = $2",
            $($filter,)?
            ")
              update ",
            $table,
            " as target
              set support_count = desired_counts.support_count,
                  updated_at = now()
              from desired_counts
              where target.id = desired_counts.id
                and target.support_count is distinct from desired_counts.support_count"
        )
    };
}

pub const RECALCULATE_RUNTIME_GRAPH_NODE_SUPPORT_COUNTS_SQL: &str =
    recalculate_target_support_sql!("runtime_graph_node", "node");
pub const RECALCULATE_RUNTIME_GRAPH_EDGE_SUPPORT_COUNTS_SQL: &str =
    recalculate_target_support_sql!("runtime_graph_edge", "edge");
const RECALCULATE_RUNTIME_GRAPH_NODE_SUPPORT_COUNTS_BY_IDS_SQL: &str =
    recalculate_target_support_sql!("runtime_graph_node", "node", " and target.id = any($3)");
const RECALCULATE_RUNTIME_GRAPH_EDGE_SUPPORT_COUNTS_BY_IDS_SQL: &str =
    recalculate_target_support_sql!("runtime_graph_edge", "edge", " and target.id = any($3)");

const SUPPORT_COUNT_RECALCULATION_BATCH_SIZE: usize = 1_000;

async fn recalculate_runtime_graph_support_counts_by_ids(
    pool: &PgPool,
    sql: &str,
    library_id: Uuid,
    projection_version: i64,
    target_ids: &[Uuid],
) -> Result<u64, sqlx::Error> {
    if target_ids.is_empty() {
        return Ok(0);
    }

    let mut rows_affected = 0_u64;
    for batch in target_ids.chunks(SUPPORT_COUNT_RECALCULATION_BATCH_SIZE) {
        let mut transaction =
            super::coordination::begin_runtime_graph_source_mutation(pool, library_id).await?;
        let result = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(library_id)
            .bind(projection_version)
            .bind(batch)
            .execute(&mut *transaction)
            .await?;
        super::coordination::commit_runtime_graph_source_mutation(
            transaction,
            library_id,
            result.rows_affected() > 0,
        )
        .await?;
        rows_affected = rows_affected.saturating_add(result.rows_affected());
    }
    Ok(rows_affected)
}

pub async fn recalculate_runtime_graph_node_support_counts_by_ids(
    pool: &PgPool,
    library_id: Uuid,
    projection_version: i64,
    node_ids: &[Uuid],
) -> Result<u64, sqlx::Error> {
    recalculate_runtime_graph_support_counts_by_ids(
        pool,
        RECALCULATE_RUNTIME_GRAPH_NODE_SUPPORT_COUNTS_BY_IDS_SQL,
        library_id,
        projection_version,
        node_ids,
    )
    .await
}

pub async fn recalculate_runtime_graph_edge_support_counts_by_ids(
    pool: &PgPool,
    library_id: Uuid,
    projection_version: i64,
    edge_ids: &[Uuid],
) -> Result<u64, sqlx::Error> {
    recalculate_runtime_graph_support_counts_by_ids(
        pool,
        RECALCULATE_RUNTIME_GRAPH_EDGE_SUPPORT_COUNTS_BY_IDS_SQL,
        library_id,
        projection_version,
        edge_ids,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::{
        RuntimeGraphEvidenceIdentityInput, runtime_graph_evidence_identity_key,
        runtime_graph_evidence_identity_prefix,
    };
    use uuid::Uuid;

    #[test]
    fn identity_prefix_renders_none_sentinels_and_optionals() {
        let target_id = Uuid::from_u128(7);
        let prefix = runtime_graph_evidence_identity_prefix(RuntimeGraphEvidenceIdentityInput {
            target_kind: "node",
            target_id,
            document_id: None,
            revision_id: Some(Uuid::from_u128(3)),
            activated_by_attempt_id: None,
            chunk_id: None,
            page_ref: None,
            source_file_name: Some("file.md"),
        });
        assert_eq!(
            prefix,
            format!("node:{target_id}:none:{}:none:none:none:file.md:", Uuid::from_u128(3))
        );
    }

    #[test]
    fn identity_key_appends_context_to_prefix() {
        let input = || RuntimeGraphEvidenceIdentityInput {
            target_kind: "edge",
            target_id: Uuid::from_u128(9),
            document_id: None,
            revision_id: None,
            activated_by_attempt_id: None,
            chunk_id: None,
            page_ref: Some("p1"),
            source_file_name: None,
        };
        let prefix = runtime_graph_evidence_identity_prefix(input());
        assert_eq!(
            runtime_graph_evidence_identity_key(input(), "entity:foo"),
            format!("{prefix}entity:foo")
        );
    }
}
