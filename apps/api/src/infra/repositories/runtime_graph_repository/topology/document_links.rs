use sqlx::PgPool;
use uuid::Uuid;

use super::super::{
    query_fragments::bulk_current_graph_target_bodies, types::RuntimeGraphDocumentLinkRow,
};
use super::scan_transaction::begin_topology_scan_tx;

#[derive(sqlx::FromRow)]
pub(crate) struct RevisionReference {
    pub kind: String,
    pub id: Uuid,
    pub rank: Option<i32>,
    pub score: Option<f64>,
    pub inclusion_reason: Option<String>,
}

/// Evidence belongs to the revision even without a published graph. Target IDs
/// require a ready projection: document responses cannot label stale topology.
/// Another document's stale evidence invalidates a shared target.
pub(crate) async fn revision_references(
    connection: &mut sqlx::PgConnection,
    scope: crate::infra::knowledge_plane::RevisionEvidenceScope,
    chunks: &[Uuid],
    limit: i64,
    include_targets: bool,
) -> Result<Vec<RevisionReference>, sqlx::Error> {
    sqlx::query_as(concat!(
        "with owner as materialized (
            select library_id, workspace_id, document_id, revision_id, graph_state
            from content_current_revision
            where library_id = $1 and workspace_id = $2 and document_id = $3 and revision_id = $4
         ), owned as materialized (
            select e.id, e.chunk_id, e.target_id, e.target_kind, e.confidence_score,
                   e.rank, coalesce(e.score, e.support_edge_score) as score,
                   coalesce(e.inclusion_reason, e.support_edge_inclusion_reason) as reason,
                   e.created_at, o.graph_state
            from owner o
            join runtime_graph_evidence e on e.library_id = o.library_id
            where e.document_id = $3 and e.revision_id = $4
              and (e.chunk_id is null or exists (
                  select 1 from knowledge_chunk c where c.chunk_id = e.chunk_id
                  and c.library_id = $1 and c.workspace_id = $2
                  and c.document_id = $3 and c.revision_id = $4))
         ), evidence_rows as (
            select id, confidence_score, created_at from owned
            union all
            select e.evidence_id, e.confidence, e.created_at from knowledge_evidence e
            join owner o using (workspace_id, library_id, document_id, revision_id)
            where e.evidence_state = 'active'
         ), evidence as materialized (
            select id, max(confidence_score) as confidence_score, min(created_at) as created_at
            from evidence_rows group by id
            order by created_at, id limit $6
         ), candidates as materialized (
            select e.*, s.projection_version from owned e
            join runtime_graph_snapshot s on s.library_id = $1
            where e.graph_state in ('ready','graph_degraded')
              and s.graph_status = 'ready' and s.projection_version > 0
              and s.topology_generation > 0 and s.node_count > 0 and s.edge_count >= 0
              and ((e.target_kind = 'edge' and e.id in (select id from evidence))
                or (e.target_kind = 'node' and e.chunk_id = any($5)))
         ), edges as materialized (
            select distinct g.id, g.from_node_id, g.to_node_id
            from candidates c join runtime_graph_edge g on g.id = c.target_id
            where c.target_kind = 'edge' and g.library_id = $1
              and g.projection_version = c.projection_version
              and g.from_node_id <> g.to_node_id and btrim(g.relation_type) <> ''
         ), nodes as materialized (
            select target_id as id from candidates where target_kind = 'node'
            union select from_node_id from edges union select to_node_id from edges
         ), ",
        bulk_current_graph_target_bodies!("node", "_n", "join nodes n on n.id = e.target_id"),
        ", ",
        bulk_current_graph_target_bodies!("edge", "_e", "join edges g on g.id = e.target_id"),
        ", visible_nodes as materialized (
            select n.id from runtime_graph_node n
            join admitted_n a on a.target_id = n.id
            where n.library_id = $1 and n.node_type <> 'document'
              and n.projection_version = (select projection_version from candidates limit 1)
         ), visible as materialized (
            select c.* from candidates c join visible_nodes n on n.id = c.target_id
            where c.target_kind = 'node'
            union all
            select c.* from candidates c join edges g on g.id = c.target_id
            join admitted_e a on a.target_id = g.id
            join visible_nodes src on src.id = g.from_node_id
            join visible_nodes dst on dst.id = g.to_node_id
            where c.target_kind = 'edge'
         ), targets as (
            select target_kind as kind, target_id as id, min(rank) as rank, max(score) as score,
                   (array_agg(reason order by rank, created_at, id))[1] as inclusion_reason
            from visible
            group by target_kind, target_id
         ), ranked as (
            select *, row_number() over (partition by kind order by rank, score desc nulls last, id) as pos
            from targets
         )
         select kind, id, rank, score, inclusion_reason, pos from ranked where $7 and pos <= $6
         union all
         select 'evidence', id, null, confidence_score, null,
                row_number() over (order by created_at, id) from evidence
         order by kind, pos"
    ))
    .bind(scope.library_id)
    .bind(scope.workspace_id)
    .bind(scope.document_id)
    .bind(scope.revision_id)
    .bind(chunks)
    .bind(limit)
    .bind(include_targets)
    .fetch_all(connection)
    .await
}

fn runtime_graph_document_links_sql(filter_target_ids: bool) -> String {
    let target_filter = if filter_target_ids { "and evidence.target_id = any($3)" } else { "" };
    format!(
        "with active_node_links as (
            select
                evidence.document_id,
                evidence.target_id as target_node_id,
                'entity'::text as target_node_type,
                'supports'::text as relation_type,
                count(*)::bigint as support_count
            from runtime_graph_evidence as evidence
            inner join content_document as document
                on document.id = evidence.document_id
               and document.document_state = 'active'
               and document.deleted_at is null
            inner join runtime_graph_node as node
                on node.library_id = evidence.library_id
               and node.id = evidence.target_id
               and node.projection_version = $2
            where evidence.library_id = $1
              and evidence.target_kind = 'node'
              and evidence.document_id is not null
              {target_filter}
            group by evidence.document_id, evidence.target_id
        ),
        active_edge_links as (
            select
                evidence.document_id,
                evidence.target_id as target_node_id,
                'topic'::text as target_node_type,
                'supports'::text as relation_type,
                count(*)::bigint as support_count
            from runtime_graph_evidence as evidence
            inner join content_document as document
                on document.id = evidence.document_id
               and document.document_state = 'active'
               and document.deleted_at is null
            inner join runtime_graph_edge as edge
                on edge.library_id = evidence.library_id
               and edge.id = evidence.target_id
               and edge.projection_version = $2
            where evidence.library_id = $1
              and evidence.target_kind = 'edge'
              and evidence.document_id is not null
              {target_filter}
            group by evidence.document_id, evidence.target_id
        )
        select document_id, target_node_id, target_node_type, relation_type, support_count
        from (
            select * from active_node_links
            union all
            select * from active_edge_links
        ) as links
        order by support_count desc, document_id asc, target_node_id asc"
    )
}

/// Lists document-to-runtime-graph links for the active projection.
///
/// # Errors
/// Returns any `SQLx` error raised while querying document link rows.
pub async fn list_runtime_graph_document_links_by_library(
    pool: &PgPool,
    library_id: Uuid,
    projection_version: i64,
) -> Result<Vec<RuntimeGraphDocumentLinkRow>, sqlx::Error> {
    let mut tx = begin_topology_scan_tx(pool).await?;
    let rows = sqlx::query_as::<_, RuntimeGraphDocumentLinkRow>(sqlx::AssertSqlSafe(
        runtime_graph_document_links_sql(false),
    ))
    .bind(library_id)
    .bind(projection_version)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(rows)
}

/// Lists document-to-runtime-graph links for the active projection, filtered
/// to one visible set of target ids.
///
/// # Errors
/// Returns any `SQLx` error raised while querying filtered document links.
pub async fn list_runtime_graph_document_links_by_target_ids(
    pool: &PgPool,
    library_id: Uuid,
    projection_version: i64,
    target_ids: &[Uuid],
) -> Result<Vec<RuntimeGraphDocumentLinkRow>, sqlx::Error> {
    if target_ids.is_empty() {
        return Ok(Vec::new());
    }

    sqlx::query_as::<_, RuntimeGraphDocumentLinkRow>(sqlx::AssertSqlSafe(
        runtime_graph_document_links_sql(true),
    ))
    .bind(library_id)
    .bind(projection_version)
    .bind(target_ids)
    .fetch_all(pool)
    .await
}

#[cfg(test)]
mod tests {
    use super::runtime_graph_document_links_sql;

    #[test]
    fn unfiltered_document_links_query_has_no_target_parameter() {
        assert!(!runtime_graph_document_links_sql(false).contains("$3"));
    }

    #[test]
    fn filtered_document_links_query_applies_target_ids_to_both_lanes() {
        assert_eq!(
            runtime_graph_document_links_sql(true).matches("evidence.target_id = any($3)").count(),
            2
        );
    }
}
