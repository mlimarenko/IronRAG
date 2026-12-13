-- A zero rate is explicit. Never infer one from a missing catalog price.
ALTER TABLE ai_model_catalog
    ALTER COLUMN currency_code DROP DEFAULT,
    ALTER COLUMN currency_code DROP NOT NULL,
    ALTER COLUMN input_price_per_1m DROP DEFAULT,
    ALTER COLUMN input_price_per_1m DROP NOT NULL,
    ALTER COLUMN cached_input_price_per_1m DROP DEFAULT,
    ALTER COLUMN cached_input_price_per_1m DROP NOT NULL,
    ALTER COLUMN cache_write_input_price_per_1m DROP DEFAULT,
    ALTER COLUMN cache_write_input_price_per_1m DROP NOT NULL,
    ALTER COLUMN output_price_per_1m DROP DEFAULT,
    ALTER COLUMN output_price_per_1m DROP NOT NULL,
    ADD COLUMN pricing_from_catalog boolean NOT NULL DEFAULT false,
    ADD CONSTRAINT ai_model_catalog_base_pricing CHECK (
        (currency_code IS NOT NULL AND input_price_per_1m IS NOT NULL AND output_price_per_1m IS NOT NULL)
        OR
        (currency_code IS NULL AND input_price_per_1m IS NULL AND output_price_per_1m IS NULL
            AND cached_input_price_per_1m IS NULL AND cache_write_input_price_per_1m IS NULL
            AND long_context_threshold_tokens IS NULL)
    );

-- Only untouched built-in models (deterministic UUIDv5) follow catalog prices.
-- Older edits have no field-level audit, so preserve the entire saved tariff.
UPDATE ai_model_catalog model
   SET pricing_from_catalog = true
 WHERE model.metadata_json ->> 'seedSource' = 'clean_v1'
   AND uuid_extract_version(model.id) = 5
   AND NOT EXISTS (
       SELECT 1 FROM audit_event_subject subject
       JOIN audit_event event ON event.id = subject.audit_event_id
       WHERE subject.subject_kind = 'model_catalog' AND subject.subject_id = model.id
         AND event.action_kind IN ('ai.model_catalog.create', 'ai.model_catalog.update')
         AND event.result_kind = 'succeeded'
   );

-- Remove the old USD placeholder, not the currency of an explicit zero charge.
ALTER TABLE billing_execution_cost ALTER COLUMN currency_code DROP NOT NULL;
UPDATE billing_execution_cost cost
   SET currency_code = NULL
 WHERE total_cost = 0 AND currency_code = 'USD'
   AND (provider_call_count = 0 OR unpriced_provider_call_count > 0)
   AND NOT EXISTS (
       SELECT 1 FROM billing_provider_call call_row
       JOIN billing_usage usage ON usage.provider_call_id = call_row.id
       JOIN billing_charge charge ON charge.usage_id = usage.id
       WHERE call_row.owning_execution_kind = cost.owning_execution_kind
         AND call_row.owning_execution_id = cost.owning_execution_id
   );

-- The original Jev seed encoded "not published" as zero. Preserve the ledger
-- and exclude only its placeholders, never operator-entered or nonzero rates.
ALTER TABLE billing_charge ADD COLUMN rate_confirmed boolean NOT NULL DEFAULT true;

CREATE VIEW billing_confirmed_charge AS
SELECT id, usage_id, currency_code, unit_price, total_price, priced_at
FROM billing_charge WHERE rate_confirmed;

WITH affected AS (
    UPDATE billing_charge charge
       SET rate_confirmed = false
      FROM billing_usage usage
      JOIN billing_provider_call call_row ON call_row.id = usage.provider_call_id
      JOIN ai_model_catalog model ON model.id = call_row.model_catalog_id
      JOIN ai_provider_catalog provider ON provider.id = model.provider_catalog_id
     WHERE charge.usage_id = usage.id
       AND charge.unit_price = 0 AND charge.total_price = 0 AND charge.currency_code = 'USD'
       AND provider.id = call_row.provider_catalog_id AND provider.provider_kind = 'typesafe'
       AND model.model_name = 'jev-latest' AND model.pricing_from_catalog
       AND model.currency_code = 'USD' AND model.input_price_per_1m = 0
       AND model.output_price_per_1m = 0 AND model.cached_input_price_per_1m = 0
       AND model.cache_write_input_price_per_1m = 0 AND model.long_context_threshold_tokens IS NULL
    RETURNING call_row.owning_execution_kind, call_row.owning_execution_id,
              call_row.workspace_id, call_row.library_id
)
INSERT INTO billing_execution_cost_rollup_state AS state
    (owning_execution_kind, owning_execution_id, workspace_id, library_id)
SELECT DISTINCT owning_execution_kind, owning_execution_id, workspace_id, library_id FROM affected
ON CONFLICT (owning_execution_kind, owning_execution_id) DO UPDATE
SET dirty_generation = state.dirty_generation + 1, dirty_at = now(), next_attempt_at = now(),
    repair_attempts = 0, last_error = NULL, terminal_error_code = NULL;
