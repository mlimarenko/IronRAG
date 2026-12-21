-- no-transaction
-- Duplicate of PRIMARY KEY index knowledge_structured_block_pkey on (block_id);
-- idx_scan=0 in production while adding 279 MB and write I/O on every insert.
DROP INDEX CONCURRENTLY IF EXISTS public.knowledge_structured_block_block_id_index;
