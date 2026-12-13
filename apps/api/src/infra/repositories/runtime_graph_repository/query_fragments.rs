macro_rules! runtime_graph_node_columns {
    () => {
        "id, library_id, \u{63}anonical_key, label, node_type, aliases_json, summary,
            metadata_json, support_count, projection_version, created_at, updated_at"
    };
}

pub(super) use runtime_graph_node_columns;

macro_rules! runtime_graph_edge_columns {
    () => {
        "id, library_id, from_node_id, to_node_id, relation_type, \u{63}anonical_key,
            summary, weight, support_count, metadata_json, projection_version, created_at, updated_at"
    };
}

pub(super) use runtime_graph_edge_columns;

/// Aggregated graph labels and summaries cannot be separated from their source
/// evidence. Admit a target only when all its evidence is still current.
macro_rules! current_graph_target {
    ($target:literal, $kind:literal) => {
        concat!(
            "exists (select 1 from runtime_graph_evidence visible_evidence
             where visible_evidence.target_id = ",
            $target,
            ".id
               and visible_evidence.library_id = ",
            $target,
            ".library_id
               and visible_evidence.target_kind = '",
            $kind,
            "')
             and not exists (select 1 from runtime_graph_evidence stale_evidence
             left join content_current_revision current_revision
               on current_revision.document_id = stale_evidence.document_id
              and current_revision.revision_id = stale_evidence.revision_id
              and current_revision.library_id = stale_evidence.library_id
             where stale_evidence.target_id = ",
            $target,
            ".id
               and stale_evidence.library_id = ",
            $target,
            ".library_id
               and stale_evidence.target_kind = '",
            $kind,
            "'
               and (current_revision.revision_id is null
                    or current_revision.graph_state not in ('ready', 'graph_degraded')))"
        )
    };
}

pub(super) use current_graph_target;

// Evaluate the canonical current-revision view once per distinct lineage for
// bulk scans. OFFSET 0 prevents the planner from flattening the EXISTS back
// into the per-evidence join, which produced a much worse plan on large graphs.
//
// The body arm exists so one statement can compose several target kinds; the
// suffix keeps their CTE names distinct. A statement that needs one kind keeps
// using the single-argument form and the historical CTE names. A candidate join
// restricts both evidence reads so no evidence for a selected target is lost.
macro_rules! bulk_current_graph_target_bodies {
    ($kind:literal, $suffix:literal) => {
        bulk_current_graph_target_bodies!($kind, $suffix, "")
    };
    ($kind:literal, $suffix:literal, $candidate_join:literal) => {
        concat!(
            "lineage",
            $suffix,
            " as materialized (
                select distinct e.document_id, e.revision_id, e.library_id
                from runtime_graph_evidence e ",
            $candidate_join,
            " where e.library_id = $1 and e.target_kind = '",
            $kind,
            "'
                  and e.document_id is not null and e.revision_id is not null
            ), checked",
            $suffix,
            " as materialized (
                select l.*, exists (
                    select 1 from content_current_revision r
                    where r.library_id = l.library_id and r.document_id = l.document_id
                      and r.revision_id = l.revision_id
                      and r.graph_state in ('ready', 'graph_degraded') offset 0
                ) as current
                from lineage",
            $suffix,
            " l
            ), admitted",
            $suffix,
            " as materialized (
                select e.target_id
                from runtime_graph_evidence e ",
            $candidate_join,
            " left join checked",
            $suffix,
            " c on c.library_id = e.library_id
                  and c.document_id = e.document_id and c.revision_id = e.revision_id
                where e.library_id = $1 and e.target_kind = '",
            $kind,
            "'
                group by e.target_id having bool_and(coalesce(c.current, false))
            )"
        )
    };
}

macro_rules! bulk_current_graph_targets {
    ($kind:literal) => {
        bulk_current_graph_targets!($kind, "")
    };
    ($kind:literal, $suffix:literal) => {
        concat!("with ", bulk_current_graph_target_bodies!($kind, $suffix), " ")
    };
}

pub(super) use bulk_current_graph_targets;

// The composing arm expands to this body macro, and a `macro_rules!` call is
// resolved where the outer macro is invoked, so every consumer of
// `bulk_current_graph_targets!` imports this name too.
pub(super) use bulk_current_graph_target_bodies;

/// The shared `on conflict` body every runtime graph node upsert uses.
///
/// A longer non-empty summary wins over a shorter or absent one, so a later
/// merge pass cannot erase a richer summary an earlier pass produced. The
/// optional argument carries assignments only one caller needs, spliced into
/// the same `set` list.
macro_rules! runtime_graph_node_conflict_update {
    () => {
        runtime_graph_node_conflict_update!("")
    };
    ($extra_assignments:expr) => {
        concat!(
            "on conflict (library_id, \u{63}anonical_key, projection_version) do update
         set label = excluded.label,
             node_type = excluded.node_type,
             aliases_json = excluded.aliases_json,
             ",
            $extra_assignments,
            "summary = CASE
                 WHEN excluded.summary IS NOT NULL AND excluded.summary != ''
                      AND (runtime_graph_node.summary IS NULL OR runtime_graph_node.summary = ''
                           OR length(excluded.summary) > length(runtime_graph_node.summary))
                 THEN excluded.summary
                 ELSE runtime_graph_node.summary
             END,
             metadata_json = excluded.metadata_json,
             support_count = excluded.support_count,
             updated_at = now()"
        )
    };
}

pub(super) use runtime_graph_node_conflict_update;

pub(super) fn admitted_runtime_graph_nodes_query(extra_filter: &str) -> String {
    admitted_runtime_graph_nodes_select_query(
        "node.id, node.library_id, node.\u{63}anonical_key, node.label, node.node_type,
         node.aliases_json, node.summary, node.metadata_json, node.support_count,
         node.projection_version, node.created_at, node.updated_at",
        extra_filter,
    )
}

pub(super) fn admitted_runtime_graph_nodes_select_query(
    columns: &str,
    extra_filter: &str,
) -> String {
    let node_visibility = current_graph_target!("node", "node");
    let edge_visibility = current_graph_target!("edge", "edge");
    format!(
        "select {columns}
         from runtime_graph_node as node
         where node.library_id = $1
            and node.projection_version = $2
            {extra_filter}
            and {node_visibility}
            and (
                 node.node_type = 'document'
                 or exists (
                     select 1 from runtime_graph_edge as edge
                     where edge.library_id = $1 and edge.projection_version = $2
                       and edge.from_node_id = node.id
                       and btrim(edge.relation_type) <> ''
                       and edge.from_node_id <> edge.to_node_id
                       and {edge_visibility}
                 )
                 or exists (
                     select 1 from runtime_graph_edge as edge
                     where edge.library_id = $1 and edge.projection_version = $2
                       and edge.to_node_id = node.id
                       and btrim(edge.relation_type) <> ''
                       and edge.from_node_id <> edge.to_node_id
                       and {edge_visibility}
                 )
           )
         order by node.node_type asc, node.label asc, node.created_at asc, node.id asc"
    )
}

pub(super) fn admitted_runtime_graph_edges_select_query(columns: &str) -> String {
    let visibility = current_graph_target!("edge", "edge");
    format!(
        "select {columns} from runtime_graph_edge as edge
        where library_id = $1 and projection_version = $2
          and btrim(relation_type) <> '' and from_node_id <> to_node_id
          and {visibility}
        order by relation_type asc, created_at asc, id asc"
    )
}

/// Rebuild node stream: the canonical bulk current-target CTEs are evaluated
/// once per kind, and the admitted edge endpoints are materialised once as a
/// set, so a node is joined to endpoint membership instead of re-running edge
/// visibility for every node row.
pub(super) fn admitted_runtime_graph_rebuild_nodes_query(columns: &str) -> String {
    format!(
        "with {node_targets},
         {edge_targets},
         endpoints as materialized (
             select edge.from_node_id as node_id
             from runtime_graph_edge as edge
             join admitted_e on admitted_e.target_id = edge.id
             where edge.library_id = $1 and edge.projection_version = $2
               and btrim(edge.relation_type) <> ''
               and edge.from_node_id <> edge.to_node_id
             union
             select edge.to_node_id as node_id
             from runtime_graph_edge as edge
             join admitted_e on admitted_e.target_id = edge.id
             where edge.library_id = $1 and edge.projection_version = $2
               and btrim(edge.relation_type) <> ''
               and edge.from_node_id <> edge.to_node_id
         )
         select {columns}
         from runtime_graph_node as node
         join admitted_n on admitted_n.target_id = node.id
         left join endpoints on endpoints.node_id = node.id
         where node.library_id = $1
            and node.projection_version = $2
            and (node.node_type = 'document' or endpoints.node_id is not null)
         order by node.node_type asc, node.label asc, node.created_at asc, node.id asc",
        node_targets = bulk_current_graph_target_bodies!("node", "_n"),
        edge_targets = bulk_current_graph_target_bodies!("edge", "_e"),
    )
}

/// Rebuild edge stream: same admission as the canonical bulk edge scan, with
/// the rebuild column list and ordering.
pub(super) fn admitted_runtime_graph_rebuild_edges_query(columns: &str) -> String {
    format!(
        "{}select {columns} from runtime_graph_edge as edge
        join admitted_b on admitted_b.target_id = edge.id
        where edge.library_id = $1 and edge.projection_version = $2
          and btrim(edge.relation_type) <> '' and edge.from_node_id <> edge.to_node_id
        order by edge.relation_type asc, edge.created_at asc, edge.id asc",
        bulk_current_graph_targets!("edge", "_b")
    )
}

pub(super) fn admitted_runtime_graph_counts_query() -> String {
    let sources = concat!(
        bulk_current_graph_target_bodies!("node", "_n"),
        ", ",
        bulk_current_graph_target_bodies!("edge", "_e"),
        ", ",
    );
    runtime_graph_counts_query(
        sources,
        "node.id in (select target_id from admitted_n)",
        "edge.id in (select target_id from admitted_e)",
        "",
    )
}

pub(super) fn admitted_runtime_graph_exists_query() -> String {
    let node_visibility = current_graph_target!("node", "node");
    let edge_visibility = current_graph_target!("edge", "edge");
    format!(
        "select exists (
            select 1 from runtime_graph_edge as edge
            where edge.library_id = $1 and edge.projection_version = $2
              and {edge_visibility}
              and btrim(edge.relation_type) <> ''
              and edge.from_node_id <> edge.to_node_id
        ) or exists (
            select 1 from runtime_graph_node as node
            where node.library_id = $1 and node.projection_version = $2
              and {node_visibility}
              and node.node_type = 'document'
        )"
    )
}

pub(super) fn runtime_graph_nodes_by_ids_or_document_type_select_query(columns: &str) -> String {
    let visibility = current_graph_target!("node", "node");
    format!(
        "select {columns} from runtime_graph_node as node
        where library_id=$1 and projection_version=$2
          and (node_type='document' or id=any($3::uuid[]))
          and {visibility}
        order by node_type asc, label asc, created_at asc, id asc"
    )
}

/// Substitutes only the exact leased candidate for its public source.
/// Other documents retain the public all-evidence membership fence.
pub(super) fn authorized_runtime_graph_counts_query() -> String {
    let sources = r"candidate as materialized (
        select r.id from content_revision r
        join content_document d on d.id=r.document_id
          and d.workspace_id=r.workspace_id and d.library_id=r.library_id
        join ingest_job j on j.knowledge_revision_id=r.id
          and j.knowledge_document_id=d.id and j.workspace_id=r.workspace_id
          and j.library_id=r.library_id
        join ingest_attempt a on a.job_id=j.id
        left join content_mutation m on m.id=j.mutation_id
        left join content_mutation_item i on i.id=j.mutation_item_id
        where r.library_id=$1 and r.document_id=$3 and r.id=$4
          and a.id=$5 and r.workspace_id=$6
          and d.document_state='active' and d.deleted_at is null
          and j.queue_state='leased' and a.attempt_state='leased'
          and not exists (select 1 from ingest_attempt newer
              where newer.job_id=j.id and newer.attempt_number>a.attempt_number)
          and ((j.job_kind='content_mutation'
                and m.workspace_id=r.workspace_id and m.library_id=r.library_id
                and m.mutation_state in ('accepted','running','applied')
                and i.mutation_id=m.id and i.document_id=d.id
                and i.result_revision_id=r.id and i.item_state in ('pending','applied'))
            or (j.job_kind='graph_refresh' and j.mutation_id is null
                and j.mutation_item_id is null and exists (
                    select 1 from content_current_revision c
                    where c.document_id=d.id and c.revision_id=r.id
                      and c.workspace_id=r.workspace_id and c.library_id=r.library_id)))
      ), lineage as materialized (
        select distinct e.document_id, e.revision_id, e.library_id
        from runtime_graph_evidence e
        where e.library_id=$1 and e.document_id is not null
          and e.revision_id is not null and e.document_id<>$3
      ), checked as materialized (
        select l.*, exists (
            select 1 from content_current_revision c
            where c.library_id=l.library_id and c.document_id=l.document_id
              and c.revision_id=l.revision_id offset 0
        ) as current
        from lineage l
      ), supported_targets as materialized (
        select evidence.target_id, evidence.target_kind
        from runtime_graph_evidence evidence
        left join checked c on c.library_id=evidence.library_id
          and c.document_id=evidence.document_id and c.revision_id=evidence.revision_id
        where evidence.library_id=$1
        group by evidence.target_id, evidence.target_kind
        having bool_and(coalesce(
            (evidence.document_id=$3 and evidence.revision_id=$4
             and evidence.activated_by_attempt_id=$5 and exists(select 1 from candidate))
            or (evidence.document_id<>$3 and c.current), false))
      ), ";
    runtime_graph_counts_query(
        sources,
        "node.id in (select target_id from supported_targets where target_kind='node')",
        "edge.id in (select target_id from supported_targets where target_kind='edge')",
        "where exists(select 1 from candidate)",
    )
}

/// Public and writer counts share topology and distinct cardinality semantics.
fn runtime_graph_counts_query(
    sources: &str,
    node_visibility: &str,
    edge_visibility: &str,
    authority_filter: &str,
) -> String {
    format!(
        "with {sources}admitted_edges as (
        select edge.id, edge.from_node_id, edge.to_node_id
        from runtime_graph_edge as edge
        where edge.library_id = $1
           and edge.projection_version = $2
           and {edge_visibility}
          and btrim(edge.relation_type) <> ''
          and edge.from_node_id <> edge.to_node_id
     ),
     admitted_edge_endpoints as (
        select admitted_edges.from_node_id as node_id
        from admitted_edges
        union
        select admitted_edges.to_node_id as node_id
        from admitted_edges
     )
     select
        (
            select count(*)
            from runtime_graph_node as node
            left join admitted_edge_endpoints as admitted on admitted.node_id = node.id
            where node.library_id = $1
               and node.projection_version = $2
               and {node_visibility}
              and (
                    node.node_type = 'document'
                    or admitted.node_id is not null
              )
        ) as node_count,
        (
            select count(*)
            from admitted_edges
         ) as edge_count
         {authority_filter}"
    )
}
