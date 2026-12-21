-- no-transaction
-- Cover ingest_job(knowledge_revision_id) so reextract_sql, jobs,
-- coordination and repair avoid full scans of ingest_job and repeated
-- per-row idx_ingest_attempt_job_state probes.
CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_ingest_job_knowledge_revision
    ON public.ingest_job (knowledge_revision_id)
    WHERE knowledge_revision_id IS NOT NULL;
