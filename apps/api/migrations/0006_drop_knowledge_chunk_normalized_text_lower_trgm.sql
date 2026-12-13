-- no-transaction
-- sqlx executes a migration file as one simple query, and PostgreSQL wraps
-- multiple statements in an implicit transaction where DROP INDEX
-- CONCURRENTLY is refused. Keep exactly one concurrent drop per file.
DROP INDEX CONCURRENTLY IF EXISTS public.knowledge_chunk_normalized_text_lower_trgm;
