-- Serialize catalog_library projection invalidation per library. Concurrent
-- ingest completions in one library otherwise take the same row lock from
-- different trigger paths and deadlock (PostgreSQL 40P01).
CREATE OR REPLACE FUNCTION public.invalidate_library_readable_projection(target_library_id uuid) RETURNS void
    LANGUAGE plpgsql
    SET search_path TO 'pg_catalog', 'public'
    AS $$
begin
    perform pg_advisory_xact_lock(
        hashtextextended('ironrag.catalog_library.' || target_library_id::text, 0)
    );
    update public.catalog_library
    set readable_projection_version = null
    where id = target_library_id;
end
$$;
