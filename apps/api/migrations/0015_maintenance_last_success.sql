-- Older completions include skips. They cannot establish a successful run.
ALTER TABLE public.maintenance_job_run ADD COLUMN last_success_at timestamptz;
