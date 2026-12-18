-- Each entry pins a document and the revision exposed to the agent or debug trace.
-- A null revision denotes an operational hit with no readable content.
ALTER TABLE public.query_execution
    ADD COLUMN protected_documents jsonb NOT NULL DEFAULT '[]';

CREATE FUNCTION public.query_documents_current(ws uuid, lib uuid, bindings jsonb)
RETURNS boolean LANGUAGE sql STABLE AS $$
    SELECT NOT EXISTS (
        SELECT FROM jsonb_array_elements(bindings) AS b(pair)
        WHERE NOT EXISTS (
            SELECT FROM public.content_document d
            LEFT JOIN public.content_document_head h ON h.document_id = d.id
            LEFT JOIN public.content_current_revision r
              ON r.document_id = d.id AND r.workspace_id = ws AND r.library_id = lib
            WHERE d.id = (pair->>0)::uuid AND d.workspace_id = ws AND d.library_id = lib
              AND d.deleted_at IS NULL AND d.document_state = 'active'
              AND (r.revision_id IS NOT NULL OR h.visibility_intent_id IS NULL)
              AND r.revision_id IS NOT DISTINCT FROM (pair->>1)::uuid
        )
    )
$$;
