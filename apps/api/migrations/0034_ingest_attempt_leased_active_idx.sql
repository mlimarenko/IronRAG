-- no-transaction
-- Cover active leased ingest attempts so stale lease recovery avoids scanning
-- all leased/historical rows on ingest_attempt and ingest_job.
CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_ingest_attempt_leased_active
    ON public.ingest_attempt (heartbeat_at, job_id)
    WHERE (attempt_state = 'leased'::ingest_attempt_state AND finished_at IS NULL);
