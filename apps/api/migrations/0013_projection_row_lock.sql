-- Admission already holds the library row. Taking a second, advisory lock
-- before this update lets a queue trigger deadlock with admission.
create or replace function public.invalidate_library_readable_projection(target_library_id uuid)
returns void
language sql
set search_path to 'pg_catalog', 'public'
as $$
    -- Lock even an already invalid projection until the trigger finishes its refresh.
    update public.catalog_library
    set readable_projection_version = null
    where id = target_library_id;
$$;
