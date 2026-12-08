BEGIN;

-- One live Wordle Solo board per player.
CREATE TABLE minigame_wordle_runs (
    player_id UUID PRIMARY KEY REFERENCES players(id),
    secret TEXT NOT NULL CHECK (length(secret) = 5),
    guesses TEXT[] NOT NULL DEFAULT '{}' CHECK (cardinality(guesses) < 6),
    expires_at TIMESTAMPTZ NOT NULL,
    next_input_at TIMESTAMPTZ NOT NULL
);

ALTER TABLE minigame_budgets ADD COLUMN wordle_start_at TIMESTAMPTZ;

COMMIT;
