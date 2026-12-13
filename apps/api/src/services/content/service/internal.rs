use std::collections::HashMap;

use uuid::Uuid;

use crate::{
    infra::knowledge_rows::{KnowledgeRevisionRow, KnowledgeStructuredRevisionRow},
    infra::repositories::{content_revision_repository::ContentRevisionRow, ingest_repository},
};

#[derive(Debug, Clone)]
pub(super) struct InlineMutationContext {
    pub(super) mutation_id: Uuid,
    pub(super) job_id: Uuid,
    pub(super) item_id: Uuid,
    pub(super) workspace_id: Uuid,
    pub(super) library_id: Uuid,
    pub(super) document_id: Uuid,
    pub(super) revision_id: Uuid,
}

pub(super) struct PrefetchedDocumentSummaryData {
    pub(super) revisions_by_id: HashMap<Uuid, KnowledgeRevisionRow>,
    /// Canonical `content_revision` rows for the same IDs. Source availability
    /// reads `storage_key` here, never the stale `knowledge_revision.storage_ref`
    /// projection.
    pub(super) canonical_revisions_by_id: HashMap<Uuid, ContentRevisionRow>,
    pub(super) structured_revisions_by_revision_id: HashMap<Uuid, KnowledgeStructuredRevisionRow>,
    pub(super) web_pages_by_result_revision_id:
        HashMap<Uuid, ingest_repository::WebDiscoveredPageRow>,
}
