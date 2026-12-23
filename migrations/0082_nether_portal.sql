BEGIN;

-- Spec 28: the Nether is unlocked once, permanently and per account, for 10 Obsidian.
ALTER TABLE players ADD COLUMN nether_unlocked_at TIMESTAMPTZ;

COMMIT;
