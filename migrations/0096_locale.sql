BEGIN;

-- Spec §66: a player's language, else the server's, else en-US. NULL means not chosen.
ALTER TABLE player_settings ADD COLUMN locale TEXT CHECK (locale IN ('en-US', 'vi'));
ALTER TABLE guild_settings ADD COLUMN locale TEXT CHECK (locale IN ('en-US', 'vi'));

COMMIT;
