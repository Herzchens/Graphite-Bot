-- Whether a level-up is told in the inbox instead of the channel where it happened.
ALTER TABLE player_settings ADD COLUMN private_levels BOOLEAN NOT NULL DEFAULT FALSE;
