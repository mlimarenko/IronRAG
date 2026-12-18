-- no-transaction
-- Cover (library_id, projection_version, id) so projection_membership_sql!
-- edge coverage EXCEPT uses an Index Only Scan instead of reading heap blocks.
CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_runtime_graph_edge_library_projection_id
    ON public.runtime_graph_edge (library_id, projection_version, id);
