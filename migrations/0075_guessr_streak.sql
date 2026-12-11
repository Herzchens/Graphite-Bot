BEGIN;

-- One live Guessr Streak run per player.
CREATE TABLE minigame_guessr_streaks (
    player_id UUID PRIMARY KEY REFERENCES players(id),
    lang TEXT NOT NULL CHECK (lang IN ('en', 'vi')),
    correct SMALLINT NOT NULL DEFAULT 0 CHECK (correct >= 0),
    current_id TEXT NOT NULL,
    used TEXT[] NOT NULL DEFAULT '{}',
    expires_at TIMESTAMPTZ NOT NULL,
    next_input_at TIMESTAMPTZ NOT NULL
);

ALTER TABLE minigame_budgets ADD COLUMN guessr_streak_start_at TIMESTAMPTZ;

COMMIT;
