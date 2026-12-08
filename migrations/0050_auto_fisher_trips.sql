BEGIN;

-- Auto Fisher trips share the trip table; depth_index holds the fishing area index. The duration is
-- needed for the combined two-machine Activity EXP cap.
ALTER TABLE automation_trips
    ADD COLUMN duration_seconds BIGINT NOT NULL DEFAULT 0 CHECK (duration_seconds >= 0);

COMMIT;
