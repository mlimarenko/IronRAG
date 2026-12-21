-- no-transaction
CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_billing_execution_cost_rollup_state_due_is_dirty
    ON public.billing_execution_cost_rollup_state USING btree (next_attempt_at, dirty_at, owning_execution_id)
    WHERE is_dirty;
