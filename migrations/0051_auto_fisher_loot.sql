BEGIN;

-- Stackable junk and treasure of an Auto Fisher trip, delivered at the first Collect.
ALTER TABLE automation_trips ADD COLUMN items JSONB NOT NULL DEFAULT '{}'::jsonb;

COMMIT;
