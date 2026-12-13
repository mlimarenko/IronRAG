-- Private count-scope binding for one portal execution (IRG-552).
--
-- A portal execution that receives a successful count_word_occurrences payload
-- records the exact authenticated principal and the canonical authorized
-- document scope under which that payload was produced. The binding is
-- server-owned and never projected as public evidence or raw secret material.
-- Executions that never receive a count stay unbound; both columns are null
-- together or populated together.
ALTER TABLE public.query_execution
    ADD COLUMN count_scope_principal_id uuid,
    ADD COLUMN count_scope_digest text;

ALTER TABLE public.query_execution
    ADD CONSTRAINT query_execution_count_scope_binding_paired
    CHECK ((count_scope_principal_id IS NULL) = (count_scope_digest IS NULL));
