BEGIN;

-- Players may opt out of public leaderboards (spec §55); internal rank calculation is unaffected.
ALTER TABLE players ADD COLUMN leaderboard_hidden BOOLEAN NOT NULL DEFAULT false;

COMMIT;
