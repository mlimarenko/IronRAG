-- no-transaction
-- sqlx executes a migration file as one simple query, and PostgreSQL wraps
-- multiple statements in an implicit transaction where DROP INDEX
-- CONCURRENTLY is refused. Keep exactly one concurrent drop per file.
DROP INDEX CONCURRENTLY IF EXISTS public.idx_runtime_graph_evidence_library_body_literal_trgm;
