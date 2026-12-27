use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::{Duration, Instant},
};

use tokio::sync::{Mutex, RwLock};
use uuid::Uuid;

use crate::{
    app::state::AppState,
    infra::repositories::{
        self, RuntimeGraphProjectionIdentity, RuntimeGraphQueryEdgeRow, RuntimeGraphQueryNodeRow,
    },
    services::knowledge::error::KnowledgeServiceError,
};

use super::snapshot_identity::published_snapshot_identity;

/// Evict idle graph projections after 15 minutes to keep active libraries warm
/// while still reclaiming RAM for libraries that are no longer queried. Every
/// read still revalidates publication currentness via `graph_projection_is_current`.
const PROJECTION_FRESHNESS_TTL: Duration = Duration::from_mins(15);
const PROJECTION_CACHE_MAX_ENTRIES: usize = 8;
const PROJECTION_LOAD_LOCK_MAX_ENTRIES: usize = 64;

#[derive(Debug, Clone)]
pub(crate) struct ActiveRuntimeGraphProjection {
    pub nodes: Vec<RuntimeGraphQueryNodeRow>,
    pub edges: Vec<RuntimeGraphQueryEdgeRow>,
    pub node_positions: HashMap<Uuid, usize>,
    pub edge_positions: HashMap<Uuid, usize>,
    pub incident_edge_ids: HashMap<Uuid, Vec<Uuid>>,
}

impl ActiveRuntimeGraphProjection {
    fn build_unfiltered(
        nodes: Vec<RuntimeGraphQueryNodeRow>,
        edges: Vec<RuntimeGraphQueryEdgeRow>,
    ) -> Self {
        let mut node_positions = HashMap::with_capacity(nodes.len());
        for (position, node) in nodes.iter().enumerate() {
            node_positions.insert(node.id, position);
        }
        let mut edge_positions = HashMap::with_capacity(edges.len());
        let mut incident_edge_ids = HashMap::<Uuid, Vec<Uuid>>::new();
        for (position, edge) in edges.iter().enumerate() {
            if !node_positions.contains_key(&edge.from_node_id)
                || !node_positions.contains_key(&edge.to_node_id)
            {
                continue;
            }
            edge_positions.insert(edge.id, position);
            incident_edge_ids.entry(edge.from_node_id).or_default().push(edge.id);
            incident_edge_ids.entry(edge.to_node_id).or_default().push(edge.id);
        }
        Self { nodes, edges, node_positions, edge_positions, incident_edge_ids }
    }

    /// Builds a projection with quality-guarded edge filtering and precomputed
    /// lookup maps so query execution constructs `QueryGraphIndex` in O(1).
    pub(crate) fn from_guarded_projection(
        nodes: Vec<RuntimeGraphQueryNodeRow>,
        edges: Vec<RuntimeGraphQueryEdgeRow>,
        guard: &crate::services::graph::quality_guard::GraphQualityGuardService,
    ) -> Self {
        let mut all_node_positions = HashMap::with_capacity(nodes.len());
        for (position, node) in nodes.iter().enumerate() {
            all_node_positions.insert(node.id, position);
        }
        let mut edge_positions = HashMap::with_capacity(edges.len());
        let mut connected_node_ids = HashSet::with_capacity(edges.len().saturating_mul(2));
        for (position, edge) in edges.iter().enumerate() {
            let Some(&from_position) = all_node_positions.get(&edge.from_node_id) else {
                continue;
            };
            let Some(&to_position) = all_node_positions.get(&edge.to_node_id) else {
                continue;
            };
            let from_node_key = nodes[from_position].identity_key.as_str();
            let to_node_key = nodes[to_position].identity_key.as_str();
            if !guard.allows_relation(from_node_key, to_node_key, &edge.relation_type) {
                continue;
            }
            edge_positions.insert(edge.id, position);
            connected_node_ids.insert(edge.from_node_id);
            connected_node_ids.insert(edge.to_node_id);
        }
        let node_positions: HashMap<Uuid, usize> = nodes
            .iter()
            .enumerate()
            .filter_map(|(position, node)| {
                (node.node_type == "document" || connected_node_ids.contains(&node.id))
                    .then_some((node.id, position))
            })
            .collect();
        let mut incident_edge_ids = HashMap::<Uuid, Vec<Uuid>>::with_capacity(node_positions.len());
        for edge in &edges {
            if !edge_positions.contains_key(&edge.id)
                || !node_positions.contains_key(&edge.from_node_id)
                || !node_positions.contains_key(&edge.to_node_id)
            {
                continue;
            }
            incident_edge_ids.entry(edge.from_node_id).or_default().push(edge.id);
            incident_edge_ids.entry(edge.to_node_id).or_default().push(edge.id);
        }
        Self { nodes, edges, node_positions, edge_positions, incident_edge_ids }
    }

    #[cfg(test)]
    pub(crate) fn from_unfiltered_parts(
        nodes: Vec<RuntimeGraphQueryNodeRow>,
        edges: Vec<RuntimeGraphQueryEdgeRow>,
    ) -> Self {
        Self::build_unfiltered(nodes, edges)
    }
}

#[derive(Debug, Clone)]
struct CacheEntry {
    projection: Arc<ActiveRuntimeGraphProjection>,
    inserted_at: Instant,
}

/// In-memory cache of admitted graph projections. Key is the published
/// topology identity `(library_id, projection_version, topology_generation)`;
/// values are `Arc`-shared so multiple concurrent queries can read the same
/// projection without cloning 100k+ rows. Cache is populated lazily by
/// `load_active_runtime_graph_projection` and evicts older versions for the
/// same library on every insert, and idle entries after
/// `PROJECTION_FRESHNESS_TTL` to bound RSS on multi-library deployments.
type RuntimeGraphProjectionEntries = HashMap<RuntimeGraphProjectionIdentity, CacheEntry>;
type RuntimeGraphProjectionLoadLocks = HashMap<RuntimeGraphProjectionIdentity, Arc<Mutex<()>>>;

#[derive(Debug, Default, Clone)]
pub struct RuntimeGraphProjectionCache {
    entries: Arc<RwLock<RuntimeGraphProjectionEntries>>,
    load_locks: Arc<Mutex<RuntimeGraphProjectionLoadLocks>>,
    pub(crate) counts: Arc<repositories::GraphProjectionCountsCache>,
    #[cfg(feature = "test-support")]
    read_pause: Arc<Mutex<Option<LibraryReadPause>>>,
    #[cfg(feature = "test-support")]
    search_read_pause: Arc<Mutex<Option<LibraryReadPause>>>,
}

#[cfg(feature = "test-support")]
#[derive(Debug)]
struct LibraryReadPause {
    library_id: Uuid,
    reached: tokio::sync::oneshot::Sender<()>,
    release: tokio::sync::oneshot::Receiver<()>,
}

impl RuntimeGraphProjectionCache {
    /// Parks the next final graph read check for this app and library after its
    /// payload has been loaded. Unlike a process-global probe, another fixture
    /// or an unrelated upload cannot consume this one-shot test gate.
    #[cfg(feature = "test-support")]
    pub async fn pause_next_graph_read(
        &self,
        library_id: Uuid,
    ) -> (tokio::sync::oneshot::Receiver<()>, tokio::sync::oneshot::Sender<()>) {
        install_library_read_pause(&self.read_pause, library_id).await
    }

    #[cfg(feature = "test-support")]
    pub(crate) async fn pause_selected_graph_read(&self, library_id: Uuid) {
        pause_library_read(&self.read_pause, library_id).await;
    }

    /// Parks the next hydrated HTTP search response for this app/library, without
    /// allowing graph prewarm or another fixture to consume the test gate.
    #[cfg(feature = "test-support")]
    pub async fn pause_next_search_read(
        &self,
        library_id: Uuid,
    ) -> (tokio::sync::oneshot::Receiver<()>, tokio::sync::oneshot::Sender<()>) {
        install_library_read_pause(&self.search_read_pause, library_id).await
    }

    #[cfg(feature = "test-support")]
    pub(crate) async fn pause_selected_search_read(&self, library_id: Uuid) {
        pause_library_read(&self.search_read_pause, library_id).await;
    }

    async fn get(
        &self,
        selected: RuntimeGraphProjectionIdentity,
    ) -> Option<Arc<ActiveRuntimeGraphProjection>> {
        self.entries
            .read()
            .await
            .get(&selected)
            .filter(|entry| entry.inserted_at.elapsed() < PROJECTION_FRESHNESS_TTL)
            .map(|entry| entry.projection.clone())
    }

    async fn insert(
        &self,
        selected: RuntimeGraphProjectionIdentity,
        projection: Arc<ActiveRuntimeGraphProjection>,
    ) {
        let mut guard = self.entries.write().await;
        // Keep one live projection per library and evict any TTL-expired
        // entries from other libraries to reclaim RAM.
        guard.retain(|identity, entry| {
            identity.library_id != selected.library_id
                && entry.inserted_at.elapsed() < PROJECTION_FRESHNESS_TTL
        });
        while guard.len() >= PROJECTION_CACHE_MAX_ENTRIES {
            let Some(oldest) =
                guard.iter().min_by_key(|(_, entry)| entry.inserted_at).map(|(key, _)| *key)
            else {
                break;
            };
            guard.remove(&oldest);
        }
        guard.insert(selected, CacheEntry { projection, inserted_at: Instant::now() });
        drop(guard);

        let mut load_locks = self.load_locks.lock().await;
        load_locks.retain(|identity, _| {
            identity.library_id != selected.library_id || *identity == selected
        });
    }

    async fn load_lock(&self, selected: RuntimeGraphProjectionIdentity) -> Arc<Mutex<()>> {
        let key = selected;
        let mut guard = self.load_locks.lock().await;
        guard.retain(|_, lock| Arc::strong_count(lock) > 1);
        if let Some(lock) = guard.get(&key) {
            return Arc::clone(lock);
        }
        if guard.len() >= PROJECTION_LOAD_LOCK_MAX_ENTRIES {
            // Every retained lock is currently referenced by an active load.
            // Avoid growing the registry; this caller can still load safely,
            // it merely loses singleflight coalescing until capacity returns.
            return Arc::new(Mutex::new(()));
        }
        Arc::clone(guard.entry(key).or_insert_with(|| Arc::new(Mutex::new(()))))
    }
}

#[cfg(feature = "test-support")]
async fn install_library_read_pause(
    pending: &Mutex<Option<LibraryReadPause>>,
    library_id: Uuid,
) -> (tokio::sync::oneshot::Receiver<()>, tokio::sync::oneshot::Sender<()>) {
    let (reached_tx, reached) = tokio::sync::oneshot::channel();
    let (release, release_rx) = tokio::sync::oneshot::channel();
    *pending.lock().await =
        Some(LibraryReadPause { library_id, reached: reached_tx, release: release_rx });
    (reached, release)
}

#[cfg(feature = "test-support")]
async fn pause_library_read(pending: &Mutex<Option<LibraryReadPause>>, library_id: Uuid) {
    let pause = {
        let mut guard = pending.lock().await;
        if guard.as_ref().is_some_and(|pause| pause.library_id == library_id) {
            guard.take()
        } else {
            None
        }
    };
    if let Some(pause) = pause {
        let _ = pause.reached.send(());
        let _ = pause.release.await;
    }
}

#[derive(Debug, thiserror::Error)]
#[error("runtime graph projection store unavailable")]
pub(crate) struct RuntimeGraphStoreUnavailable;

fn graph_projection_read_error(error: sqlx::Error) -> KnowledgeServiceError {
    let operational = match &error {
        sqlx::Error::Io(_) | sqlx::Error::PoolTimedOut | sqlx::Error::PoolClosed => true,
        sqlx::Error::Database(database) => {
            database.code().is_some_and(|code| code.starts_with("08") || code == "57P03")
        }
        _ => false,
    };
    if operational {
        KnowledgeServiceError::Internal(RuntimeGraphStoreUnavailable.into())
    } else {
        KnowledgeServiceError::Repository(error)
    }
}

/// Populate the cache without exposing an unchecked projection. The subsequent
/// active read selects the publication again, even if none existed here.
pub(crate) async fn prefetch_graph_projection(state: &AppState, library_id: Uuid) {
    if load_current_graph_projection(state, library_id).await.is_err() {
        tracing::debug!(%library_id, "graph projection prefetch did not populate the cache");
    }
}

pub(crate) async fn load_active_runtime_graph_projection(
    state: &AppState,
    library_id: Uuid,
) -> Result<Arc<ActiveRuntimeGraphProjection>, KnowledgeServiceError> {
    let (selected, projection) = load_current_graph_projection(state, library_id).await?;
    if let Some(selected) = selected {
        ensure_selected_graph_current(state, selected).await?;
    }
    Ok(projection)
}

pub(crate) fn selected_graph_projection(
    snapshot: &repositories::RuntimeGraphSnapshotRow,
) -> Result<RuntimeGraphProjectionIdentity, KnowledgeServiceError> {
    published_snapshot_identity(snapshot, snapshot.library_id)?;
    Ok(snapshot.projection_identity())
}

/// A stale snapshot is a complete projection from an earlier source
/// generation. Read surfaces may serve it with an explicit stale marker;
/// malformed identities remain fail-closed, and ready/empty snapshots keep the
/// published currentness contract.
pub(crate) struct ReadableGraphProjection {
    pub(crate) identity: RuntimeGraphProjectionIdentity,
    pub(crate) stale: bool,
}

pub(crate) fn readable_graph_projection(
    snapshot: &repositories::RuntimeGraphSnapshotRow,
) -> Result<ReadableGraphProjection, KnowledgeServiceError> {
    if snapshot.graph_status == "stale" {
        if !snapshot.has_valid_topology() {
            return Err(KnowledgeServiceError::GraphIntegrity {
                message: format!(
                    "library {}: stale snapshot has an invalid identity",
                    snapshot.library_id
                ),
            });
        }
        return Ok(ReadableGraphProjection {
            identity: snapshot.projection_identity(),
            stale: true,
        });
    }
    Ok(ReadableGraphProjection { identity: selected_graph_projection(snapshot)?, stale: false })
}

pub(crate) async fn ensure_selected_graph_current(
    state: &AppState,
    selected: RuntimeGraphProjectionIdentity,
) -> Result<(), KnowledgeServiceError> {
    #[cfg(feature = "test-support")]
    state.runtime_graph_projection_cache.pause_selected_graph_read(selected.library_id).await;
    if !repositories::content_fingerprint_repository::graph_projection_is_current(
        &state.persistence.postgres,
        selected,
    )
    .await?
    {
        return Err(KnowledgeServiceError::GraphNotReady {
            message: "selected graph projection or its sources are no longer published".to_string(),
        });
    }
    Ok(())
}

async fn load_current_graph_projection(
    state: &AppState,
    library_id: Uuid,
) -> Result<
    (Option<RuntimeGraphProjectionIdentity>, Arc<ActiveRuntimeGraphProjection>),
    KnowledgeServiceError,
> {
    let snapshot =
        repositories::get_runtime_graph_snapshot(&state.persistence.postgres, library_id)
            .await
            .map_err(graph_projection_read_error)?;
    let Some(snapshot_row) = snapshot else {
        // A library whose graph was never published — empty, still ingesting,
        // or graph extraction disabled — is a routine state, not an integrity
        // breach. Queries proceed over vector and lexical retrieval with an
        // empty graph, exactly like a published-empty snapshot; the graph
        // workbench keeps its own explicit missing-snapshot surface.
        tracing::info!(
            stage = "graph_projection",
            %library_id,
            "no published graph snapshot; serving an empty projection"
        );
        return Ok((None, empty_graph_projection()));
    };
    let selected = selected_graph_projection(&snapshot_row)?;
    if snapshot_row.graph_status == "empty" {
        return Ok((Some(selected), empty_graph_projection()));
    }

    if let Some(cached) =
        cached_graph_projection(state, selected, "runtime graph projection cache hit").await
    {
        return Ok((Some(selected), cached));
    }

    let load_lock = state.runtime_graph_projection_cache.load_lock(selected).await;
    let _load_guard = load_lock.lock().await;
    if let Some(cached) = cached_graph_projection(
        state,
        selected,
        "runtime graph projection cache hit after coalesced load",
    )
    .await
    {
        return Ok((Some(selected), cached));
    }

    let projection = load_graph_projection_from_postgres(state, selected).await?;
    Ok((Some(selected), projection))
}

pub(crate) fn empty_graph_projection() -> Arc<ActiveRuntimeGraphProjection> {
    Arc::new(ActiveRuntimeGraphProjection::build_unfiltered(Vec::new(), Vec::new()))
}

async fn cached_graph_projection(
    state: &AppState,
    selected: RuntimeGraphProjectionIdentity,
    cache_hit_message: &str,
) -> Option<Arc<ActiveRuntimeGraphProjection>> {
    let cached = state.runtime_graph_projection_cache.get(selected).await?;
    let RuntimeGraphProjectionIdentity { library_id, projection_version, topology_generation } =
        selected;
    tracing::debug!(
        stage = "graph_projection_cache",
        %library_id,
        projection_version,
        topology_generation,
        node_count = cached.nodes.len(),
        edge_count = cached.edges.len(),
        "{cache_hit_message}"
    );
    Some(cached)
}

async fn load_graph_projection_from_postgres(
    state: &AppState,
    selected: RuntimeGraphProjectionIdentity,
) -> Result<Arc<ActiveRuntimeGraphProjection>, KnowledgeServiceError> {
    let RuntimeGraphProjectionIdentity { library_id, projection_version, topology_generation } =
        selected;
    let load_started = std::time::Instant::now();
    // Use slim query rows (no `metadata_json`, no `identity_key` on edges) to
    // reduce per-row heap allocations on large corpora. On a 430 k-edge library
    // each dropped `serde_json::Value` is one fewer heap object; the cumulative
    // savings are proportional to the average `metadata_json` payload size
    // (typically 50–500 B/row depending on sub_type population).
    let (edges, mut nodes) = tokio::try_join!(
        repositories::list_admitted_runtime_graph_query_edges_by_library(
            &state.persistence.postgres,
            library_id,
            projection_version,
        ),
        repositories::list_admitted_runtime_graph_query_nodes_by_library(
            &state.persistence.postgres,
            library_id,
            projection_version,
        ),
    )
    .map_err(graph_projection_read_error)?;
    let mut connected_node_ids = HashSet::with_capacity(edges.len().saturating_mul(2));
    for edge in &edges {
        connected_node_ids.insert(edge.from_node_id);
        connected_node_ids.insert(edge.to_node_id);
    }
    nodes.retain(|node| node.node_type == "document" || connected_node_ids.contains(&node.id));
    let elapsed_ms = load_started.elapsed().as_millis();

    let projection = Arc::new(ActiveRuntimeGraphProjection::from_guarded_projection(
        nodes,
        edges,
        &state.bulk_ingest_hardening_services.graph_quality_guard,
    ));
    tracing::info!(
        stage = "graph_projection_cache",
        %library_id,
        projection_version,
        topology_generation,
        node_count = projection.nodes.len(),
        edge_count = projection.edges.len(),
        elapsed_ms,
        "runtime graph projection loaded from Postgres (cache miss)"
    );
    state.runtime_graph_projection_cache.insert(selected, Arc::clone(&projection)).await;
    Ok(projection)
}

#[cfg(test)]
mod tests {

    use super::*;

    #[test]
    fn graph_projection_marker_is_limited_to_operational_fetch_failures() {
        assert!(matches!(
            graph_projection_read_error(sqlx::Error::PoolTimedOut),
            KnowledgeServiceError::Internal(error)
                if error.downcast_ref::<RuntimeGraphStoreUnavailable>().is_some()
        ));
        assert!(matches!(
            graph_projection_read_error(sqlx::Error::RowNotFound),
            KnowledgeServiceError::Repository(sqlx::Error::RowNotFound)
        ));
    }

    fn snapshot(
        status: &str,
        version: i64,
        generation: i64,
        nodes: i32,
        edges: i32,
    ) -> repositories::RuntimeGraphSnapshotRow {
        repositories::RuntimeGraphSnapshotRow {
            library_id: Uuid::nil(),
            graph_status: status.to_string(),
            projection_version: version,
            topology_generation: generation,
            node_count: nodes,
            edge_count: edges,
            provenance_coverage_percent: None,
            last_built_at: None,
            last_error_message: None,
            created_at: ironrag_contracts::Timestamp::now(),
            updated_at: ironrag_contracts::Timestamp::now(),
        }
    }

    #[test]
    fn accepts_only_consistent_published_snapshots() {
        assert!(matches!(
            published_snapshot_identity(&snapshot("ready", 4, 2, 1, 0), Uuid::nil()),
            Ok((4, 2))
        ));
        assert!(matches!(
            published_snapshot_identity(&snapshot("empty", 4, 2, 0, 0), Uuid::nil()),
            Ok((4, 2))
        ));
    }

    #[tokio::test]
    async fn projection_cache_does_not_reuse_a_different_selected_generation()
    -> Result<(), KnowledgeServiceError> {
        let cache = RuntimeGraphProjectionCache::default();
        let first = selected_graph_projection(&snapshot("ready", 4, 2, 1, 0))?;
        let successor = selected_graph_projection(&snapshot("ready", 4, 3, 1, 0))?;
        let projection = empty_graph_projection();
        cache.insert(first, Arc::clone(&projection)).await;
        assert!(cache.get(first).await.is_some_and(|cached| Arc::ptr_eq(&cached, &projection)));
        assert!(cache.get(successor).await.is_none());
        let first_lock = cache.load_lock(first).await;
        let successor_lock = cache.load_lock(successor).await;
        assert!(!Arc::ptr_eq(&first_lock, &successor_lock));
        cache.insert(successor, Arc::clone(&projection)).await;
        assert!(cache.get(first).await.is_none());
        assert!(cache.get(successor).await.is_some());
        Ok(())
    }

    #[test]
    fn rejects_unpublished_or_inconsistent_snapshots() {
        for snapshot in [
            snapshot("building", 4, 2, 1, 0),
            snapshot("ready", 0, 2, 1, 0),
            snapshot("ready", 4, 0, 1, 0),
            snapshot("ready", 4, 2, -1, 0),
            snapshot("empty", 4, 2, 1, 0),
        ] {
            assert!(matches!(
                published_snapshot_identity(&snapshot, Uuid::nil()),
                Err(KnowledgeServiceError::GraphIntegrity { .. })
            ));
        }
    }
}
