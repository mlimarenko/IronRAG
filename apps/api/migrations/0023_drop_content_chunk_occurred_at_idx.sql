-- no-transaction
-- All temporal queries filter knowledge_chunk.occurred_at (using
-- knowledge_chunk_library_occurred_index); idx_content_chunk_occurred_at is
-- unreferenced by application queries (idx_scan=0, 223 MB).
DROP INDEX CONCURRENTLY IF EXISTS public.idx_content_chunk_occurred_at;
