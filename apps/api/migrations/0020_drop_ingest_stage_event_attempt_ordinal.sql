-- no-transaction
-- Duplicate of UNIQUE constraint index ingest_stage_event_attempt_id_ordinal_key
-- on (attempt_id, ordinal); idx_scan=0 in production while duplicating write I/O.
DROP INDEX CONCURRENTLY IF EXISTS public.idx_ingest_stage_event_attempt_ordinal;
