pub mod pg_context_store;
pub mod pg_document_store;
pub mod pg_graph_store;
pub mod pg_search_store;
pub(crate) mod pg_vector_config;

const CURRENT_LIBRARY_PREPARED_REVISIONS_SQL: &str = "
    select current_revision.document_id, current_revision.revision_id,
           current_revision.workspace_id, current_revision.library_id
    from content_current_revision current_revision
    join knowledge_document d
      on d.document_id = current_revision.document_id
     and d.workspace_id = current_revision.workspace_id
     and d.library_id = current_revision.library_id
     and d.document_state = 'active'
     and d.deleted_at is null
    join knowledge_structured_revision sr
      on sr.revision_id = current_revision.revision_id
     and sr.workspace_id = current_revision.workspace_id
     and sr.library_id = current_revision.library_id
     and sr.document_id = current_revision.document_id
     and sr.preparation_state = 'prepared'
    where current_revision.library_id = $1";

const CURRENT_LIBRARY_READY_CHUNKS_SQL: &str = "
    from knowledge_chunk c
    join selected_revisions using (document_id, revision_id, workspace_id, library_id)
    where c.library_id = $1 and c.chunk_state = 'ready'";

const PUBLISHED_VECTOR_CHANNEL_SQL: &str =
    "current_revision.vector_state = 'ready' and current_revision.vector_ready_at is not null";

/// Graph reads and source invalidation must agree on which readable revisions contribute.
pub(crate) const GRAPH_LANE_READINESS: &str =
    "current_revision.graph_state in ('ready', 'graph_degraded')";
