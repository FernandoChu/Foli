-- Keep a one-provider request separate from the worker's current progress.
-- A different worker may pick up the job, including after a restart.
ALTER TABLE downloads ADD COLUMN requested_provider TEXT;
