-- Materialize applied_generation < dirty_generation as a stored generated
-- boolean so PostgreSQL tracks exact MCV selectivity instead of hardcoding
-- 0.3333 for the two-column inequality.
ALTER TABLE public.billing_execution_cost_rollup_state
    ADD COLUMN IF NOT EXISTS is_dirty boolean
    GENERATED ALWAYS AS (applied_generation < dirty_generation) STORED;

ALTER TABLE public.billing_execution_cost_rollup_state SET (
    autovacuum_vacuum_scale_factor = 0.01,
    autovacuum_vacuum_insert_scale_factor = 0.01,
    autovacuum_analyze_scale_factor = 0.01
);
