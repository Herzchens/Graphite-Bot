BEGIN;

-- Finished Enchant Book candidates of an Auto Fisher trip, issued at the first Collect.
ALTER TABLE automation_trips ADD COLUMN books JSONB NOT NULL DEFAULT '[]'::jsonb;

COMMIT;
