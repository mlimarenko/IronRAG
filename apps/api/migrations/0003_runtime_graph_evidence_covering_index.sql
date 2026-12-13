-- no-transaction
-- Covering index for materialized-lineage graph projection counts (IRG-500).
-- Allows full-library runtime_graph_evidence scans in projection counts to use
-- index-only scans without hitting the heap for every evidence row.
CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_runtime_graph_evidence_library_target_lineage
    ON public.runtime_graph_evidence (library_id, target_kind, target_id)
    INCLUDE (document_id, revision_id, activated_by_attempt_id);
