-- A current revision can gain different prepared bytes without changing its
-- head or readability. Invalidate snapshot receipts even when its ID stays put.
CREATE FUNCTION public.bump_source_truth_for_current_text_update() RETURNS trigger
    LANGUAGE plpgsql
    SET search_path TO 'pg_catalog', 'public'
    AS $$
begin
    if exists (
        select 1
        from public.content_current_revision current_revision
        where current_revision.revision_id = new.revision_id
          and current_revision.library_id = new.library_id
    ) then
        perform public.bump_library_source_truth_versions(array[new.library_id]);
    end if;
    return new;
end
$$;

CREATE TRIGGER trg_knowledge_revision_current_text_truth
    AFTER UPDATE OF normalized_text ON public.knowledge_revision
    FOR EACH ROW
    WHEN (
        OLD.text_state = 'text_readable'
        AND OLD.text_readable_at IS NOT NULL
        AND OLD.normalized_text IS DISTINCT FROM NEW.normalized_text
    )
    EXECUTE FUNCTION public.bump_source_truth_for_current_text_update();
