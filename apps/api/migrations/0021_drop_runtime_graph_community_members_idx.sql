-- no-transaction
-- No query predicates member_node_ids with GIN operators (@>/&&); callers only
-- project member_node_ids or use scalar = ANY(c.member_node_ids), leaving this
-- 673 MB GIN index at idx_scan=0 while slowing every community rebuild.
DROP INDEX CONCURRENTLY IF EXISTS public.runtime_graph_community_members_idx;
