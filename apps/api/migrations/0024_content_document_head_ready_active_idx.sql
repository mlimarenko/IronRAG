-- no-transaction

CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_content_document_head_ready_active
    ON public.content_document_head (document_id, active_revision_id)
    WHERE active_revision_id IS NOT NULL
      AND readable_revision_id = active_revision_id;
