BEGIN;

-- Weekly Clan progression and settlement history (spec §60, §62).
ALTER TABLE clans
    ADD COLUMN progress_xp BIGINT NOT NULL DEFAULT 0 CHECK (progress_xp >= 0),
    ADD COLUMN highest_level INTEGER NOT NULL DEFAULT 1 CHECK (highest_level BETWEEN 1 AND 20),
    ADD COLUMN inactive_weeks INTEGER NOT NULL DEFAULT 0 CHECK (inactive_weeks >= 0);

CREATE TABLE clan_weekly_settlements (
    clan_id UUID NOT NULL REFERENCES clans(id),
    week_start TIMESTAMPTZ NOT NULL,
    weekly_xp BIGINT NOT NULL CHECK (weekly_xp >= 0),
    progress_gain BIGINT NOT NULL CHECK (progress_gain >= 0),
    decay BIGINT NOT NULL CHECK (decay >= 0),
    level_after INTEGER NOT NULL,
    settled_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (clan_id, week_start)
);

COMMIT;
