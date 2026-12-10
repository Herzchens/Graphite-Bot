BEGIN;

-- One live Guessr Solo round per player; a round has a single guess.
CREATE TABLE minigame_guessr_runs (
    player_id UUID PRIMARY KEY REFERENCES players(id),
    item_id TEXT NOT NULL,
    reveals SMALLINT NOT NULL DEFAULT 0 CHECK (reveals BETWEEN 0 AND 4),
    expires_at TIMESTAMPTZ NOT NULL,
    next_input_at TIMESTAMPTZ NOT NULL
);

ALTER TABLE minigame_budgets ADD COLUMN guessr_start_at TIMESTAMPTZ;

COMMIT;
