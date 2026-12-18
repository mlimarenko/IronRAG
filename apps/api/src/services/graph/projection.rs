use std::collections::BTreeSet;
use std::time::Duration;

use anyhow::{Context, anyhow};
use sqlx::PgConnection;
use tokio::time::sleep;
use uuid::Uuid;

use crate::domains::ops::{GRAPH_STATUS_EMPTY, GRAPH_STATUS_READY};
use crate::services::graph::projection_guard::GraphWriteFailureDecision;
use crate::{
    app::state::AppState,
    infra::{
        knowledge_plane::LibraryProjectionTargets,
        knowledge_rows::{
            GraphViewData, GraphViewEdgeWrite, GraphViewNodeWrite, GraphViewWriteError,
            sanitize_graph_view_writes,
        },
        repositories::{
            self, RuntimeGraphSnapshotRow, content_document_list_repository,
            content_fingerprint_repository, runtime_graph_repository::RuntimeGraphRebuildGuard,
        },
    },
    services::graph::{error::GraphServiceError, quality_guard::GraphQualityGuardService},
    services::knowledge::preparation,
    shared::json_coercion::from_value_or_default,
};

#[derive(Debug)]
pub struct GraphProjectionScope {
    pub library_id: Uuid,
    pub projection_version: i64,
    pub build_epoch: Uuid,
    pub targeted_node_ids: Vec<Uuid>,
    pub targeted_edge_ids: Vec<Uuid>,
    pub source_truth_publication: GraphSourceTruthPublication,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GraphSourceTruthPublication {
    Immediate,
    DeferredToLifecycle,
}

#[derive(Debug, Clone)]
pub struct GraphProjectionOutcome {
    pub projection_version: i64,
    pub node_count: usize,
    pub edge_count: usize,
    pub graph_status: String,
}

#[derive(Debug)]
struct ProjectionWrites {
    nodes: Vec<GraphViewNodeWrite>,
    edges: Vec<GraphViewEdgeWrite>,
    remove_node_ids: Vec<Uuid>,
    remove_edge_ids: Vec<Uuid>,
    projection_pruned_node_ids: Vec<Uuid>,
    projection_pruned_edge_ids: Vec<Uuid>,
}

impl GraphProjectionOutcome {
    #[must_use]
    pub fn has_materialized_graph(&self) -> bool {
        self.graph_status == GRAPH_STATUS_READY && (self.node_count > 0 || self.edge_count > 0)
    }
}

impl GraphProjectionScope {
    #[must_use]
    pub fn new(library_id: Uuid, projection_version: i64) -> Self {
        Self {
            library_id,
            projection_version,
            build_epoch: Uuid::now_v7(),
            targeted_node_ids: Vec::new(),
            targeted_edge_ids: Vec::new(),
            source_truth_publication: GraphSourceTruthPublication::Immediate,
        }
    }

    #[must_use]
    pub const fn defer_source_truth_to_lifecycle(mut self) -> Self {
        self.source_truth_publication = GraphSourceTruthPublication::DeferredToLifecycle;
        self
    }

    #[must_use]
    pub fn with_targeted_refresh(
        mut self,
        mut targeted_node_ids: Vec<Uuid>,
        mut targeted_edge_ids: Vec<Uuid>,
    ) -> Self {
        targeted_node_ids.sort_unstable();
        targeted_node_ids.dedup();
        targeted_edge_ids.sort_unstable();
        targeted_edge_ids.dedup();
        self.targeted_node_ids = targeted_node_ids;
        self.targeted_edge_ids = targeted_edge_ids;
        self
    }

    #[must_use]
    pub const fn is_targeted_refresh(&self) -> bool {
        !self.targeted_node_ids.is_empty() || !self.targeted_edge_ids.is_empty()
    }
}

#[must_use]
pub(crate) fn active_projection_version(snapshot: Option<&RuntimeGraphSnapshotRow>) -> i64 {
    snapshot.map(|row| row.projection_version).filter(|value| *value > 0).unwrap_or(1)
}

#[must_use]
pub(crate) fn next_projection_version(snapshot: Option<&RuntimeGraphSnapshotRow>) -> i64 {
    snapshot.map_or(1, |_| active_projection_version(snapshot) + 1)
}

pub(crate) async fn resolve_projection_scope(
    state: &AppState,
    library_id: Uuid,
) -> Result<GraphProjectionScope, GraphServiceError> {
    let snapshot =
        repositories::get_runtime_graph_snapshot(&state.persistence.postgres, library_id)
            .await
            .context("failed to load graph snapshot while resolving projection scope")?;
    Ok(GraphProjectionScope::new(library_id, active_projection_version(snapshot.as_ref())))
}

pub(crate) async fn ensure_empty_graph_snapshot(
    state: &AppState,
    scope: &GraphProjectionScope,
) -> Result<GraphProjectionOutcome, GraphServiceError> {
    persist_runtime_graph_snapshot(
        state,
        scope,
        GraphSnapshotState {
            graph_status: "building",
            node_count: 0,
            edge_count: 0,
            provenance_coverage_percent: Some(0.0),
            last_error_message: None,
        },
    )
    .await?;
    persist_runtime_graph_snapshot(
        state,
        scope,
        GraphSnapshotState {
            graph_status: "empty",
            node_count: 0,
            edge_count: 0,
            provenance_coverage_percent: Some(0.0),
            last_error_message: None,
        },
    )
    .await?;

    Ok(GraphProjectionOutcome {
        projection_version: scope.projection_version,
        node_count: 0,
        edge_count: 0,
        graph_status: "empty".to_string(),
    })
}

/// Payload for one runtime graph snapshot write.
///
/// Groups the status/count/coverage/error fields shared by the pool and
/// executor snapshot writers so both entry points stay within the argument
/// budget; every field is written verbatim.
pub(super) struct GraphSnapshotState<'a> {
    pub(super) graph_status: &'a str,
    pub(super) node_count: i32,
    pub(super) edge_count: i32,
    pub(super) provenance_coverage_percent: Option<f64>,
    pub(super) last_error_message: Option<&'a str>,
}

pub(super) async fn persist_runtime_graph_snapshot(
    state: &AppState,
    scope: &GraphProjectionScope,
    snapshot: GraphSnapshotState<'_>,
) -> Result<RuntimeGraphSnapshotRow, GraphServiceError> {
    let GraphSnapshotState {
        graph_status,
        node_count,
        edge_count,
        provenance_coverage_percent,
        last_error_message,
    } = snapshot;
    repositories::upsert_runtime_graph_snapshot(
        &state.persistence.postgres,
        repositories::RuntimeGraphSnapshotInput {
            library_id: scope.library_id,
            graph_status,
            projection_version: scope.projection_version,
            build_epoch: scope.build_epoch,
            node_count,
            edge_count,
            provenance_coverage_percent,
            last_error_message,
        },
        scope.source_truth_publication == GraphSourceTruthPublication::Immediate,
    )
    .await?
    .ok_or_else(|| GraphServiceError::StateConflict {
        message: format!(
            "runtime graph snapshot publish conflict for library {} projection {} build {}",
            scope.library_id, scope.projection_version, scope.build_epoch
        ),
    })
}

pub(crate) async fn project_normalized_graph(
    state: &AppState,
    scope: &GraphProjectionScope,
) -> Result<GraphProjectionOutcome, GraphServiceError> {
    // `synchronize_projection_support_counts` runs three library-wide
    // sweeps (recalculate support counts, prune zero-support edges,
    // prune zero-support nodes). On a mid-sized graph (27k edges / 10k
    // nodes / 37k active graph summaries) that sweep costs ~5s. Running
    // it after **every** chunk merge is O(chunks × graph-size) and
    // dominates worker throughput on any non-trivial library.
    //
    // For a targeted refresh (one chunk's contribution) the incident
    // nodes/edges we just upserted cannot create new zero-support
    // orphans anywhere OUTSIDE their own subgraph — support counts
    // only drop when a source_truth_version is superseded, and that
    // happens during full projections. So the sync is safe to skip on
    // targeted paths and run only on full rebuilds.
    if scope.is_targeted_refresh() {
        return project_targeted_normalized_graph(state, scope).await.map_err(Into::into);
    }
    synchronize_projection_support_counts(state, scope).await?;
    let nodes = repositories::list_admitted_runtime_graph_nodes_by_library(
        &state.persistence.postgres,
        scope.library_id,
        scope.projection_version,
    )
    .await
    .context("failed to load active graph nodes for projection")?;
    let edges = repositories::list_admitted_runtime_graph_edges_by_library(
        &state.persistence.postgres,
        scope.library_id,
        scope.projection_version,
    )
    .await
    .context("failed to load active graph edges for projection")?;

    if nodes.is_empty() && edges.is_empty() {
        return ensure_empty_graph_snapshot(state, scope).await;
    }

    let provenance_coverage_percent =
        provenance_coverage_percent(state, scope.library_id, scope.projection_version).await?;
    persist_runtime_graph_snapshot(
        state,
        scope,
        GraphSnapshotState {
            graph_status: "building",
            node_count: i32::try_from(nodes.len()).unwrap_or(i32::MAX),
            edge_count: i32::try_from(edges.len()).unwrap_or(i32::MAX),
            provenance_coverage_percent: Some(provenance_coverage_percent),
            last_error_message: None,
        },
    )
    .await
    .context("failed to mark graph snapshot as building")?;
    // Intentionally DO NOT invalidate the topology cache here. The
    // `building` transition advertises work in flight but the previous
    // `ready` snapshot (same projection_version as the cache key) is
    // still the published active graph until the next `ready` upsert
    // below swaps it out. Dropping the cache here caused every ingest
    // cycle on a library to DEL the only live key before the replacement
    // landed, forcing every concurrent GET to rebuild from Postgres and
    // producing 25 s cold-path storms on reference libraries.

    // Node/edge write construction + sanitization is the single biggest
    // synchronous CPU hot spot of the extract_graph stage: for a prod
    // reference library (25k nodes, 80k edges) this clones ~105k rows with
    // `serde_json::Value` payloads, sorts 80k edges, and walks a 25k
    // BTreeSet — all on the tokio worker thread. Hand it to
    // `spawn_blocking` so the runtime can service the heartbeat and
    // cancel poll tasks while the CPU work happens on the blocking
    // thread pool. The move-in transfers ownership of the freshly
    // loaded rows; the move-out returns the sanitized writes.
    let projection_quality_guard = state.bulk_ingest_hardening_services.graph_quality_guard.clone();
    let sanitize_task = tokio::task::spawn_blocking(move || {
        projection_writes_from_rows(&projection_quality_guard, &nodes, &edges)
    });
    let projection_writes =
        sanitize_task.await.context("graph projection sanitize task panicked")?;
    prune_disallowed_projection_rows(state, scope, &projection_writes).await?;

    if let Err(error) =
        execute_projection_write_with_guard(state, scope, "library_projection", || {
            state.graph_store.replace_library_projection(
                scope.library_id,
                scope.projection_version,
                &projection_writes.nodes,
                &projection_writes.edges,
            )
        })
        .await
    {
        let failure_message = error.to_string();
        persist_runtime_graph_snapshot(
            state,
            scope,
            GraphSnapshotState {
                graph_status: "failed",
                node_count: i32::try_from(projection_writes.nodes.len()).unwrap_or(i32::MAX),
                edge_count: i32::try_from(projection_writes.edges.len()).unwrap_or(i32::MAX),
                provenance_coverage_percent: Some(provenance_coverage_percent),
                last_error_message: Some(&failure_message),
            },
        )
        .await
        .context("failed to mark graph snapshot as failed after graph-store refresh error")?;
        return Err(error.context("failed to refresh the active graph view").into());
    }

    persist_runtime_graph_snapshot(
        state,
        scope,
        GraphSnapshotState {
            graph_status: "ready",
            node_count: i32::try_from(projection_writes.nodes.len()).unwrap_or(i32::MAX),
            edge_count: i32::try_from(projection_writes.edges.len()).unwrap_or(i32::MAX),
            provenance_coverage_percent: Some(provenance_coverage_percent),
            last_error_message: None,
        },
    )
    .await
    .context("failed to mark graph snapshot as ready")?;
    admit_topology_preparation(state, scope.library_id).await;
    Ok(GraphProjectionOutcome {
        projection_version: scope.projection_version,
        node_count: projection_writes.nodes.len(),
        edge_count: projection_writes.edges.len(),
        graph_status: "ready".to_string(),
    })
}

/// Prepare and validate the projection in the rebuild's repeatable-read snapshot.
pub(super) async fn project_rebuilt_graph(
    state: &AppState,
    guard: &mut RuntimeGraphRebuildGuard,
    scope: &GraphProjectionScope,
) -> Result<GraphProjectionOutcome, GraphServiceError> {
    let connection = guard.connection();
    let t0 = std::time::Instant::now();
    synchronize_rebuilt_graph_support_with_connection(connection, scope).await?;
    let sync_ms = t0.elapsed().as_millis();

    let t1 = std::time::Instant::now();
    let (node_count, edge_count) = prune_rebuilt_graph_projection(state, connection, scope).await?;
    let prune_ms = t1.elapsed().as_millis();

    let t2 = std::time::Instant::now();
    let outcome = publish_rebuilt_graph_projection(guard, scope, node_count, edge_count).await?;
    let publish_ms = t2.elapsed().as_millis();

    tracing::info!(
        library_id = %scope.library_id,
        projection_version = scope.projection_version,
        node_count,
        edge_count,
        sync_ms,
        prune_ms,
        publish_ms,
        "runtime graph rebuild projection phases complete",
    );
    Ok(outcome)
}

/// Synchronizes rebuilt-graph support counts and logs the prune outcome.
///
/// Kept separate so the projection entry point keeps its side effects in the
/// same order without carrying the tracing macro's complexity.
async fn synchronize_rebuilt_graph_support_with_connection(
    connection: &mut PgConnection,
    scope: &GraphProjectionScope,
) -> Result<(), GraphServiceError> {
    let support_prune = repositories::synchronize_runtime_graph_support_and_prune_with_connection(
        connection,
        scope.library_id,
        scope.projection_version,
    )
    .await
    .context("failed to atomically synchronize rebuilt graph support")?;
    tracing::debug!(
        library_id = %scope.library_id,
        deleted_nodes = support_prune.deleted_node_count,
        deleted_edges = support_prune.deleted_edge_count,
        deleted_summaries = support_prune.deleted_summary_count,
        "atomically synchronized rebuilt graph support",
    );
    Ok(())
}

/// Compact rebuild classifier. Payload columns stay in PostgreSQL unchanged.
#[derive(Default)]
struct RebuildProjectionClassifier {
    nodes: std::collections::HashMap<Uuid, RebuildProjectionNode>,
    rejected_edges: Vec<Uuid>,
    edge_count: usize,
}

struct RebuildProjectionNode {
    identity_key: String,
    allowed: bool,
    document: bool,
    connected: bool,
}

impl RebuildProjectionClassifier {
    fn node(
        &mut self,
        guard: &GraphQualityGuardService,
        node: repositories::RuntimeGraphRebuildNodeRow,
    ) {
        self.nodes.insert(
            node.id,
            RebuildProjectionNode {
                allowed: guard.allows_node(&node.node_type, &node.label),
                document: node.node_type == "document",
                identity_key: node.identity_key,
                connected: false,
            },
        );
    }

    fn edge(
        &mut self,
        guard: &GraphQualityGuardService,
        edge: repositories::RuntimeGraphRebuildEdgeRow,
    ) {
        let allowed =
            self.nodes.get(&edge.from_node_id).zip(self.nodes.get(&edge.to_node_id)).is_some_and(
                |(from, to)| {
                    from.allowed
                        && to.allowed
                        && guard.allows_relation(
                            &from.identity_key,
                            &to.identity_key,
                            &edge.relation_type,
                        )
                },
            );
        if allowed {
            self.edge_count += 1;
            // Both endpoints were checked above, including the self-loop case.
            if let Some(node) = self.nodes.get_mut(&edge.from_node_id) {
                node.connected = true;
            }
            if let Some(node) = self.nodes.get_mut(&edge.to_node_id) {
                node.connected = true;
            }
        } else {
            self.rejected_edges.push(edge.id);
        }
    }

    fn finish(self) -> (Vec<Uuid>, Vec<Uuid>, usize, usize) {
        let node_count = self
            .nodes
            .values()
            .filter(|node| node.allowed && (node.document || node.connected))
            .count();
        let rejected_nodes = self
            .nodes
            .into_iter()
            .filter(|(_, node)| !node.allowed || (!node.document && !node.connected))
            .map(|(id, _)| id)
            .collect();
        (rejected_nodes, self.rejected_edges, node_count, self.edge_count)
    }
}

async fn prune_rebuilt_graph_projection(
    state: &AppState,
    connection: &mut PgConnection,
    scope: &GraphProjectionScope,
) -> Result<(usize, usize), GraphServiceError> {
    let guard = &state.bulk_ingest_hardening_services.graph_quality_guard;
    let mut classifier = RebuildProjectionClassifier::default();
    repositories::visit_runtime_graph_rebuild_nodes(
        connection,
        scope.library_id,
        scope.projection_version,
        |node| classifier.node(guard, node),
    )
    .await
    .context("failed to scan rebuilt graph nodes")?;
    repositories::visit_runtime_graph_rebuild_edges(
        connection,
        scope.library_id,
        scope.projection_version,
        |edge| classifier.edge(guard, edge),
    )
    .await
    .context("failed to scan rebuilt graph edges")?;
    // Classify the entire graph before deleting: a valid connection may occur in
    // the final page. Only compact identities and rejected IDs survive the scan.
    let (nodes, edges, node_count, edge_count) = classifier.finish();
    for edge_ids in edges.chunks(512) {
        repositories::prune_runtime_graph_projection_rows_with_connection(
            connection,
            scope.library_id,
            scope.projection_version,
            &[],
            edge_ids,
        )
        .await
        .context("failed to prune rejected rebuild edges")?;
    }
    for node_ids in nodes.chunks(512) {
        repositories::prune_runtime_graph_projection_rows_with_connection(
            connection,
            scope.library_id,
            scope.projection_version,
            node_ids,
            &[],
        )
        .await
        .context("failed to prune rejected rebuild nodes")?;
    }
    Ok((node_count, edge_count))
}

/// Publishes the rebuilt graph projection and its terminal snapshot.
async fn publish_rebuilt_graph_projection(
    guard: &mut RuntimeGraphRebuildGuard,
    scope: &GraphProjectionScope,
    node_count: usize,
    edge_count: usize,
) -> Result<GraphProjectionOutcome, GraphServiceError> {
    let provenance_coverage_percent = provenance_coverage_percent_with_connection(
        guard.connection(),
        scope.library_id,
        scope.projection_version,
    )
    .await?;
    let graph_status = rebuilt_graph_status(node_count, edge_count);
    let candidate = repositories::RuntimeGraphSnapshotInput {
        library_id: scope.library_id,
        projection_version: scope.projection_version,
        build_epoch: scope.build_epoch,
        graph_status,
        node_count: i32::try_from(node_count).unwrap_or(i32::MAX),
        edge_count: i32::try_from(edge_count).unwrap_or(i32::MAX),
        provenance_coverage_percent: Some(provenance_coverage_percent),
        last_error_message: None,
    };
    if !content_fingerprint_repository::rebuild_sources_match_projection(
        guard.connection(),
        &candidate,
    )
    .await?
    {
        return Err(GraphServiceError::PersistenceIntegrity {
            message: "rebuilt graph does not match its published sources and topology".to_owned(),
        });
    }

    // Text writers invalidate the snapshot while holding the catalog row.
    // Take the same order, only after the last full evidence scan.
    guard.advance_source_truth().await?;
    for status in ["building", graph_status] {
        repositories::upsert_runtime_graph_snapshot_with_executor(
            guard.connection(),
            repositories::RuntimeGraphSnapshotInput { graph_status: status, ..candidate },
        )
        .await?
        .filter(|row| {
            row.library_id == scope.library_id
                && row.projection_version == scope.projection_version
                && row.graph_status == status
                && row.node_count == candidate.node_count
                && row.edge_count == candidate.edge_count
        })
        .ok_or_else(|| GraphServiceError::StateConflict {
            message: format!(
                "runtime graph rebuild snapshot conflict for library {} projection {} build {}",
                scope.library_id, scope.projection_version, scope.build_epoch
            ),
        })?;
    }

    Ok(GraphProjectionOutcome {
        projection_version: scope.projection_version,
        node_count,
        edge_count,
        graph_status: graph_status.to_string(),
    })
}

#[must_use]
const fn rebuilt_graph_status(node_count: usize, edge_count: usize) -> &'static str {
    if node_count == 0 && edge_count == 0 { GRAPH_STATUS_EMPTY } else { GRAPH_STATUS_READY }
}

fn projection_writes_from_rows(
    quality_guard: &GraphQualityGuardService,
    nodes: &[repositories::RuntimeGraphNodeRow],
    edges: &[repositories::RuntimeGraphEdgeRow],
) -> ProjectionWrites {
    let node_writes = nodes
        .iter()
        .map(|node| GraphViewNodeWrite {
            node_id: node.id,
            identity_key: node.identity_key.clone(),
            label: node.label.clone(),
            node_type: node.node_type.clone(),
            support_count: node.support_count,
            summary: node.summary.clone(),
            aliases: from_value_or_default("runtime_graph_node.aliases_json", &node.aliases_json),
            metadata_json: node.metadata_json.clone(),
        })
        .collect::<Vec<_>>();
    let input_node_ids = node_writes.iter().map(|node| node.node_id).collect::<BTreeSet<_>>();
    let projection_pruned_node_ids = node_writes
        .iter()
        .filter(|node| !quality_guard.allows_node(&node.node_type, &node.label))
        .map(|node| node.node_id)
        .collect::<BTreeSet<_>>();
    let edge_writes = edges
        .iter()
        .map(|edge| GraphViewEdgeWrite {
            edge_id: edge.id,
            from_node_id: edge.from_node_id,
            to_node_id: edge.to_node_id,
            relation_type: edge.relation_type.clone(),
            identity_key: edge.identity_key.clone(),
            support_count: edge.support_count,
            summary: edge.summary.clone(),
            weight: edge.weight,
            metadata_json: edge.metadata_json.clone(),
        })
        .collect::<Vec<_>>();
    let input_edge_ids = edge_writes.iter().map(|edge| edge.edge_id).collect::<BTreeSet<_>>();
    let projection_pruned_edge_ids = edge_writes
        .iter()
        .filter(|edge| {
            projection_pruned_node_ids.contains(&edge.from_node_id)
                || projection_pruned_node_ids.contains(&edge.to_node_id)
        })
        .map(|edge| edge.edge_id)
        .collect::<Vec<_>>();
    let filtered =
        quality_guard.filter_projection(&GraphViewData { nodes: node_writes, edges: edge_writes });
    let (nodes, edges, _skipped_edge_count) =
        sanitize_graph_view_writes(&filtered.nodes, &filtered.edges);
    let retained_node_ids = nodes.iter().map(|node| node.node_id).collect::<BTreeSet<_>>();
    let retained_edge_ids = edges.iter().map(|edge| edge.edge_id).collect::<BTreeSet<_>>();
    let remove_node_ids =
        input_node_ids.difference(&retained_node_ids).copied().collect::<Vec<_>>();
    let remove_edge_ids =
        input_edge_ids.difference(&retained_edge_ids).copied().collect::<Vec<_>>();
    ProjectionWrites {
        nodes,
        edges,
        remove_node_ids,
        remove_edge_ids,
        projection_pruned_node_ids: projection_pruned_node_ids.into_iter().collect(),
        projection_pruned_edge_ids,
    }
}

async fn prune_disallowed_projection_rows(
    state: &AppState,
    scope: &GraphProjectionScope,
    projection_writes: &ProjectionWrites,
) -> Result<(), GraphServiceError> {
    if projection_writes.projection_pruned_node_ids.is_empty()
        && projection_writes.projection_pruned_edge_ids.is_empty()
    {
        return Ok(());
    }

    let outcome = repositories::prune_runtime_graph_projection_rows(
        &state.persistence.postgres,
        scope.library_id,
        scope.projection_version,
        &projection_writes.projection_pruned_node_ids,
        &projection_writes.projection_pruned_edge_ids,
    )
    .await
    .context("failed to atomically prune disallowed graph projection rows")?;
    trace_disallowed_projection_prune(scope, &outcome);
    Ok(())
}

fn trace_disallowed_projection_prune(
    scope: &GraphProjectionScope,
    outcome: &repositories::RuntimeGraphProjectionPruneOutcome,
) {
    tracing::debug!(
        library_id = %scope.library_id,
        deleted_nodes = outcome.deleted_node_count,
        deleted_edges = outcome.deleted_edge_count,
        deleted_summaries = outcome.deleted_summary_count,
        "atomically pruned disallowed graph projection rows",
    );
}

/// Publication only admits durable demand; the worker owns preparation.
pub(crate) async fn admit_topology_preparation(state: &AppState, library_id: Uuid) {
    if let Err(error) = preparation::admit(state, library_id).await {
        tracing::warn!(%library_id, %error, "graph topology preparation admission failed");
    }
}

async fn synchronize_projection_support_counts(
    state: &AppState,
    scope: &GraphProjectionScope,
) -> anyhow::Result<()> {
    let outcome = repositories::synchronize_runtime_graph_support_and_prune(
        &state.persistence.postgres,
        scope.library_id,
        scope.projection_version,
    )
    .await
    .context("failed to atomically synchronize active graph support")?;
    tracing::debug!(
        library_id = %scope.library_id,
        deleted_nodes = outcome.deleted_node_count,
        deleted_edges = outcome.deleted_edge_count,
        deleted_summaries = outcome.deleted_summary_count,
        "atomically synchronized active graph support",
    );

    Ok(())
}

async fn project_targeted_normalized_graph(
    state: &AppState,
    scope: &GraphProjectionScope,
) -> anyhow::Result<GraphProjectionOutcome> {
    let mut targeted_edge_ids = scope.targeted_edge_ids.iter().copied().collect::<BTreeSet<_>>();
    let incident_edges = repositories::list_admitted_runtime_graph_edges_by_node_ids(
        &state.persistence.postgres,
        scope.library_id,
        scope.projection_version,
        &scope.targeted_node_ids,
    )
    .await
    .context("failed to load incident graph edges for targeted projection refresh")?;
    targeted_edge_ids.extend(incident_edges.iter().map(|edge| edge.id));
    let targeted_edge_ids = targeted_edge_ids.into_iter().collect::<Vec<_>>();
    let refreshed_edges = repositories::list_admitted_runtime_graph_edges_by_ids(
        &state.persistence.postgres,
        scope.library_id,
        scope.projection_version,
        &targeted_edge_ids,
    )
    .await
    .context("failed to load targeted graph edges for projection refresh")?;
    let support_node_ids = scope
        .targeted_node_ids
        .iter()
        .copied()
        .chain(refreshed_edges.iter().flat_map(|edge| [edge.from_node_id, edge.to_node_id]))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let refreshed_nodes = repositories::list_admitted_runtime_graph_nodes_by_ids(
        &state.persistence.postgres,
        scope.library_id,
        scope.projection_version,
        &support_node_ids,
    )
    .await
    .context("failed to load targeted graph nodes for projection refresh")?;

    // Same rationale as in `project_normalized_graph`: hand the
    // synchronous clone/sort/sanitize hot path to `spawn_blocking` so
    // the heartbeat loop keeps getting scheduled during reconcile.
    let projection_quality_guard = state.bulk_ingest_hardening_services.graph_quality_guard.clone();
    let targeted_sanitize_task = tokio::task::spawn_blocking(move || {
        projection_writes_from_rows(&projection_quality_guard, &refreshed_nodes, &refreshed_edges)
    });
    let mut projection_writes =
        targeted_sanitize_task.await.context("targeted graph projection sanitize task panicked")?;
    let projection_pruned_incident_edge_ids =
        repositories::list_runtime_graph_edge_ids_by_node_ids(
            &state.persistence.postgres,
            scope.library_id,
            scope.projection_version,
            &projection_writes.projection_pruned_node_ids,
        )
        .await
        .context("failed to load incident graph edges for targeted projection prune")?;
    projection_writes
        .projection_pruned_edge_ids
        .extend(projection_pruned_incident_edge_ids.iter().copied());
    projection_writes.projection_pruned_edge_ids.sort_unstable();
    projection_writes.projection_pruned_edge_ids.dedup();
    prune_disallowed_projection_rows(state, scope, &projection_writes).await?;

    let remove_node_ids = scope
        .targeted_node_ids
        .iter()
        .copied()
        .chain(projection_writes.remove_node_ids.iter().copied())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let remove_edge_ids = targeted_edge_ids
        .iter()
        .copied()
        .chain(projection_writes.remove_edge_ids.iter().copied())
        .chain(projection_pruned_incident_edge_ids)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();

    let counts = repositories::count_admitted_runtime_graph_projection(
        &state.persistence.postgres,
        scope.library_id,
        scope.projection_version,
    )
    .await
    .context("failed to count admitted graph rows before targeted projection refresh")?;
    let node_count = usize::try_from(counts.node_count).unwrap_or_default();
    let edge_count = usize::try_from(counts.edge_count).unwrap_or_default();
    let provenance_coverage_percent =
        provenance_coverage_percent(state, scope.library_id, scope.projection_version).await?;
    persist_runtime_graph_snapshot(
        state,
        scope,
        GraphSnapshotState {
            graph_status: "building",
            node_count: i32::try_from(node_count).unwrap_or(i32::MAX),
            edge_count: i32::try_from(edge_count).unwrap_or(i32::MAX),
            provenance_coverage_percent: Some(provenance_coverage_percent),
            last_error_message: None,
        },
    )
    .await
    .context("failed to claim targeted graph snapshot build")?;

    if let Err(error) =
        execute_projection_write_with_guard(state, scope, "targeted_projection", || {
            state.graph_store.refresh_library_projection_targets(LibraryProjectionTargets {
                library_id: scope.library_id,
                projection_version: scope.projection_version,
                remove_node_ids: &remove_node_ids,
                remove_edge_ids: &remove_edge_ids,
                nodes: &projection_writes.nodes,
                edges: &projection_writes.edges,
            })
        })
        .await
    {
        let failure_message = error.to_string();
        persist_runtime_graph_snapshot(
            state,
            scope,
            GraphSnapshotState {
                graph_status: "failed",
                node_count: i32::try_from(node_count).unwrap_or(i32::MAX),
                edge_count: i32::try_from(edge_count).unwrap_or(i32::MAX),
                provenance_coverage_percent: Some(provenance_coverage_percent),
                last_error_message: Some(&failure_message),
            },
        )
        .await
        .context("failed to mark targeted graph snapshot as failed")?;
        return Err(error.context("failed to refresh targeted graph view"));
    }
    let graph_status =
        if node_count == 0 && edge_count == 0 { GRAPH_STATUS_EMPTY } else { GRAPH_STATUS_READY };

    persist_runtime_graph_snapshot(
        state,
        scope,
        GraphSnapshotState {
            graph_status,
            node_count: i32::try_from(node_count).unwrap_or(i32::MAX),
            edge_count: i32::try_from(edge_count).unwrap_or(i32::MAX),
            provenance_coverage_percent: Some(provenance_coverage_percent),
            last_error_message: None,
        },
    )
    .await
    .context("failed to persist targeted graph snapshot state")?;
    // Do not DEL the topology cache on targeted refreshes. The snapshot
    // upsert advances `topology_generation`, so new reads move to a new
    // `graph:{library_id}:v{projection_version}:g{generation}` key while
    // any in-flight reads on the previous key finish normally and old
    // bytes age out via TTL.
    Ok(GraphProjectionOutcome {
        projection_version: scope.projection_version,
        node_count,
        edge_count,
        graph_status: graph_status.to_string(),
    })
}

/// Total time a publication waits for the per-library graph lock before
/// failing as contention. The wait never holds an open transaction.
const PROJECTION_LOCK_WAIT: Duration = Duration::from_secs(30);
/// Pause between non-blocking lock attempts.
const PROJECTION_LOCK_RETRY: Duration = Duration::from_millis(100);

async fn execute_projection_write_with_guard<F, Fut>(
    state: &AppState,
    scope: &GraphProjectionScope,
    _scope_kind: &str,
    operation: F,
) -> anyhow::Result<()>
where
    F: Fn() -> Fut,
    Fut: std::future::Future<Output = Result<(), GraphViewWriteError>>,
{
    // Never block on the advisory lock while holding a pooled transaction:
    // reconcile callers keep row locks on the projection tables until their
    // transaction ends, so a blocking wait here can outlive the competing
    // publisher's write and deadlock the whole library. Retry a non-blocking
    // acquisition instead; each failed attempt rolls back before the pause.
    let deadline = std::time::Instant::now() + PROJECTION_LOCK_WAIT;
    let mut projection_lock = loop {
        if let Some(transaction) = repositories::try_acquire_runtime_library_graph_lock(
            &state.persistence.postgres,
            scope.library_id,
        )
        .await
        .context("failed to acquire graph projection advisory lock")?
        {
            break transaction;
        }
        if std::time::Instant::now() >= deadline {
            return Err(anyhow!(
                "graph projection publication lock stayed busy for {}s for library {} projection {}",
                PROJECTION_LOCK_WAIT.as_secs(),
                scope.library_id,
                scope.projection_version
            ));
        }
        sleep(PROJECTION_LOCK_RETRY).await;
    };
    let build_is_current = repositories::runtime_graph_snapshot_build_is_current(
        &mut *projection_lock,
        scope.library_id,
        scope.projection_version,
        scope.build_epoch,
    )
    .await
    .context("failed to verify graph snapshot build ownership")?;
    let result = if build_is_current {
        execute_projection_write_retries(state, operation).await
    } else {
        Err(anyhow!(
            "graph snapshot publish conflict: build {} no longer owns library {} projection {}",
            scope.build_epoch,
            scope.library_id,
            scope.projection_version
        ))
    };
    let release_result =
        repositories::release_runtime_library_graph_lock(projection_lock, scope.library_id)
            .await
            .context("failed to release graph projection advisory lock");
    match (result, release_result) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(error), Ok(())) => Err(error),
        (Ok(()), Err(release_error)) => Err(release_error),
        (Err(error), Err(release_error)) => Err(release_error).context(error.to_string()),
    }
}

async fn execute_projection_write_retries<F, Fut>(
    state: &AppState,
    operation: F,
) -> anyhow::Result<()>
where
    F: Fn() -> Fut,
    Fut: std::future::Future<Output = Result<(), GraphViewWriteError>>,
{
    let guard = &state.resolve_settle_blockers_services.graph_projection_guard;
    let mut contention_retries = 0usize;
    loop {
        match operation().await {
            Ok(()) => return Ok(()),
            Err(error) => match guard.classify_write_error(&error, contention_retries + 1) {
                GraphWriteFailureDecision::RetryContention => {
                    contention_retries += 1;
                    sleep(Duration::from_millis(200)).await;
                }
                GraphWriteFailureDecision::FailTerminal => {
                    return Err(anyhow!(error.to_string()));
                }
            },
        }
    }
}

async fn provenance_coverage_percent(
    state: &AppState,
    library_id: Uuid,
    projection_version: i64,
) -> Result<f64, GraphServiceError> {
    let (ready_document_count, projected_document_count) =
        content_document_list_repository::count_library_ready_and_projected_documents_in_snapshot(
            &state.persistence.postgres,
            library_id,
            projection_version,
        )
        .await
        .context("failed to count graph provenance coverage from one database snapshot")?;
    Ok(document_coverage_percent(projected_document_count, ready_document_count))
}

async fn provenance_coverage_percent_with_connection(
    connection: &mut PgConnection,
    library_id: Uuid,
    projection_version: i64,
) -> Result<f64, GraphServiceError> {
    let (ready_document_count, projected_document_count) =
        content_document_list_repository::count_library_ready_and_projected_documents_with_executor(
            connection,
            library_id,
            projection_version,
        )
        .await
        .context("failed to count rebuilt graph provenance coverage")?;
    Ok(document_coverage_percent(projected_document_count, ready_document_count))
}

fn document_coverage_percent(projected_document_count: i64, ready_document_count: i64) -> f64 {
    if ready_document_count <= 0 {
        return 0.0;
    }
    let projected_document_count = projected_document_count.clamp(0, ready_document_count);
    projected_document_count as f64 * 100.0 / ready_document_count as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provenance_coverage_reports_projected_document_share() {
        assert_eq!(document_coverage_percent(9, 100), 9.0);
        assert_eq!(document_coverage_percent(110, 100), 100.0);
        assert_eq!(document_coverage_percent(0, 0), 0.0);
    }

    #[test]
    fn rebuilt_graph_status_is_empty_only_when_both_counts_are_zero() {
        assert_eq!(rebuilt_graph_status(0, 0), GRAPH_STATUS_EMPTY);
        assert_eq!(rebuilt_graph_status(1, 0), GRAPH_STATUS_READY);
        assert_eq!(rebuilt_graph_status(0, 1), GRAPH_STATUS_READY);
        assert_eq!(rebuilt_graph_status(2, 3), GRAPH_STATUS_READY);
    }

    #[test]
    fn defaults_projection_version_to_one_when_snapshot_is_absent() {
        assert_eq!(active_projection_version(None), 1);
    }

    #[test]
    fn keeps_existing_projection_version_when_snapshot_exists() {
        let snapshot = RuntimeGraphSnapshotRow {
            library_id: Uuid::nil(),
            graph_status: "ready".to_string(),
            projection_version: 7,
            topology_generation: 1,
            node_count: 3,
            edge_count: 2,
            provenance_coverage_percent: Some(100.0),
            last_built_at: None,
            last_error_message: None,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        };

        assert_eq!(active_projection_version(Some(&snapshot)), 7);
    }

    #[test]
    fn falls_back_to_one_when_snapshot_version_is_zero() {
        let snapshot = RuntimeGraphSnapshotRow {
            library_id: Uuid::nil(),
            graph_status: "building".to_string(),
            projection_version: 0,
            topology_generation: 0,
            node_count: 0,
            edge_count: 0,
            provenance_coverage_percent: Some(0.0),
            last_built_at: None,
            last_error_message: None,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        };

        assert_eq!(active_projection_version(Some(&snapshot)), 1);
    }

    #[test]
    fn increments_projection_version_for_rebuilds() {
        let snapshot = RuntimeGraphSnapshotRow {
            library_id: Uuid::nil(),
            graph_status: "ready".to_string(),
            projection_version: 3,
            topology_generation: 1,
            node_count: 2,
            edge_count: 1,
            provenance_coverage_percent: Some(100.0),
            last_built_at: None,
            last_error_message: None,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        };

        assert_eq!(next_projection_version(Some(&snapshot)), 4);
        assert_eq!(next_projection_version(None), 1);
    }

    #[test]
    fn projection_scope_defers_source_truth_for_lifecycle_owned_publication() {
        let immediate = GraphProjectionScope::new(Uuid::nil(), 4);
        assert_eq!(immediate.source_truth_publication, GraphSourceTruthPublication::Immediate);
        let scope = immediate.defer_source_truth_to_lifecycle();

        assert_eq!(
            scope.source_truth_publication,
            GraphSourceTruthPublication::DeferredToLifecycle
        );
    }

    #[test]
    fn projection_writes_apply_quality_guard_before_graph_store_write() {
        let library_id = Uuid::now_v7();
        let document_id = Uuid::now_v7();
        let entity_id = Uuid::now_v7();
        let literal_id = Uuid::now_v7();
        let quality_guard = GraphQualityGuardService::new(true, true);
        let nodes = vec![
            runtime_node(library_id, document_id, "document:alpha", "Alpha Doc", "document"),
            runtime_node(library_id, entity_id, "entity:alpha", "Alpha Entity", "entity"),
            runtime_node(library_id, literal_id, "attribute:false", "false", "attribute"),
        ];
        let edges = vec![
            runtime_edge(
                library_id,
                document_id,
                entity_id,
                "document:alpha--mentions--entity:alpha",
            ),
            runtime_edge(
                library_id,
                document_id,
                literal_id,
                "document:alpha--mentions--attribute:false",
            ),
        ];

        let projection_writes = projection_writes_from_rows(&quality_guard, &nodes, &edges);

        assert_eq!(projection_writes.nodes.len(), 2);
        assert!(projection_writes.nodes.iter().all(|node| node.node_id != literal_id));
        assert_eq!(projection_writes.edges.len(), 1);
        assert_eq!(projection_writes.edges[0].to_node_id, entity_id);
        assert_eq!(projection_writes.remove_node_ids, vec![literal_id]);
        assert_eq!(projection_writes.remove_edge_ids.len(), 1);
        assert_eq!(projection_writes.projection_pruned_node_ids, vec![literal_id]);
        assert_eq!(projection_writes.projection_pruned_edge_ids.len(), 1);
    }

    #[test]
    fn projection_writes_do_not_prune_view_only_orphans() {
        let library_id = Uuid::now_v7();
        let orphan_id = Uuid::now_v7();
        let quality_guard = GraphQualityGuardService::new(true, true);
        let nodes = vec![runtime_node(library_id, orphan_id, "entity:orphan", "Orphan", "entity")];

        let projection_writes = projection_writes_from_rows(&quality_guard, &nodes, &[]);

        assert!(projection_writes.nodes.is_empty());
        assert_eq!(projection_writes.remove_node_ids, vec![orphan_id]);
        assert!(projection_writes.projection_pruned_node_ids.is_empty());
        assert!(projection_writes.projection_pruned_edge_ids.is_empty());
    }

    #[test]
    fn projection_writes_track_relation_rejections_for_full_rebuild_prune() {
        let library_id = Uuid::now_v7();
        let document_id = Uuid::now_v7();
        let entity_id = Uuid::now_v7();
        let quality_guard = GraphQualityGuardService::new(true, true);
        let nodes = vec![
            runtime_node(library_id, document_id, "document:alpha", "Alpha Doc", "document"),
            runtime_node(library_id, entity_id, "entity:alpha", "Alpha Entity", "entity"),
        ];
        let mut rejected_edge = runtime_edge(
            library_id,
            document_id,
            entity_id,
            "document:alpha--invalid--entity:alpha",
        );
        rejected_edge.relation_type = "Invalid Predicate".to_string();
        let rejected_edge_id = rejected_edge.id;

        let projection_writes =
            projection_writes_from_rows(&quality_guard, &nodes, &[rejected_edge]);

        assert_eq!(projection_writes.nodes.len(), 1);
        assert_eq!(projection_writes.nodes[0].node_id, document_id);
        assert!(projection_writes.edges.is_empty());
        assert_eq!(projection_writes.remove_node_ids, vec![entity_id]);
        assert_eq!(projection_writes.remove_edge_ids, vec![rejected_edge_id]);
        assert!(projection_writes.projection_pruned_node_ids.is_empty());
        assert!(projection_writes.projection_pruned_edge_ids.is_empty());
    }

    #[test]
    fn compact_rebuild_classifier_matches_payload_projection_across_pages() {
        let library_id = Uuid::now_v7();
        let ids = (0..520).map(|_| Uuid::now_v7()).collect::<Vec<_>>();
        let mut nodes = ids
            .iter()
            .enumerate()
            .map(|(index, id)| {
                runtime_node(library_id, *id, &format!("entity:{index}"), "Entity", "entity")
            })
            .collect::<Vec<_>>();
        nodes[0].node_type = "document".to_string();
        nodes[1].label = "false".to_string();
        nodes[2].node_type = "document".to_string();
        let mut edges = vec![
            runtime_edge(library_id, ids[0], ids[1], "literal"),
            runtime_edge(library_id, ids[0], ids[3], "invalid"),
            runtime_edge(library_id, ids[4], ids[4], "loop"),
            runtime_edge(library_id, ids[5], Uuid::now_v7(), "missing"),
        ];
        edges[1].relation_type = "Invalid Predicate".to_string();
        // Connections arriving after a page boundary must retain earlier nodes.
        edges.extend((6..519).map(|index| runtime_edge(library_id, ids[index], ids[519], "late")));
        for guard in
            [GraphQualityGuardService::default(), GraphQualityGuardService::new(false, false)]
        {
            let expected = projection_writes_from_rows(&guard, &nodes, &edges);
            let mut classifier = RebuildProjectionClassifier::default();
            for page in nodes.chunks(512) {
                for node in page {
                    classifier.node(
                        &guard,
                        repositories::RuntimeGraphRebuildNodeRow {
                            id: node.id,
                            identity_key: node.identity_key.clone(),
                            label: node.label.clone(),
                            node_type: node.node_type.clone(),
                        },
                    );
                }
            }
            for page in edges.chunks(512) {
                for edge in page {
                    classifier.edge(
                        &guard,
                        repositories::RuntimeGraphRebuildEdgeRow {
                            id: edge.id,
                            from_node_id: edge.from_node_id,
                            to_node_id: edge.to_node_id,
                            relation_type: edge.relation_type.clone(),
                        },
                    );
                }
            }
            let (removed_nodes, removed_edges, node_count, edge_count) = classifier.finish();
            assert_eq!(node_count, expected.nodes.len());
            assert_eq!(edge_count, expected.edges.len());
            assert_eq!(
                removed_nodes.into_iter().collect::<BTreeSet<_>>(),
                expected.remove_node_ids.into_iter().collect()
            );
            assert_eq!(
                removed_edges.into_iter().collect::<BTreeSet<_>>(),
                expected.remove_edge_ids.into_iter().collect()
            );
        }
    }

    fn runtime_node(
        library_id: Uuid,
        id: Uuid,
        identity_key: &str,
        label: &str,
        node_type: &str,
    ) -> repositories::RuntimeGraphNodeRow {
        repositories::RuntimeGraphNodeRow {
            id,
            library_id,
            identity_key: identity_key.to_string(),
            label: label.to_string(),
            node_type: node_type.to_string(),
            aliases_json: serde_json::json!([]),
            summary: None,
            metadata_json: serde_json::json!({}),
            support_count: 1,
            projection_version: 1,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        }
    }

    fn runtime_edge(
        library_id: Uuid,
        from_node_id: Uuid,
        to_node_id: Uuid,
        identity_key: &str,
    ) -> repositories::RuntimeGraphEdgeRow {
        repositories::RuntimeGraphEdgeRow {
            id: Uuid::now_v7(),
            library_id,
            from_node_id,
            to_node_id,
            relation_type: "mentions".to_string(),
            identity_key: identity_key.to_string(),
            summary: None,
            weight: None,
            support_count: 1,
            metadata_json: serde_json::json!({}),
            projection_version: 1,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        }
    }
}
