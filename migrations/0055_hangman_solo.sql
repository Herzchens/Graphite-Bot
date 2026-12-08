BEGIN;

-- One live Hangman Solo board per player.
CREATE TABLE minigame_hangman_runs (
    player_id UUID PRIMARY KEY REFERENCES players(id),
    secret TEXT NOT NULL,
    difficulty SMALLINT NOT NULL CHECK (difficulty BETWEEN 0 AND 2),
    letters TEXT NOT NULL DEFAULT '',
    wrong_answers TEXT[] NOT NULL DEFAULT '{}',
    expires_at TIMESTAMPTZ NOT NULL,
    next_input_at TIMESTAMPTZ NOT NULL
);

ALTER TABLE minigame_budgets ADD COLUMN hangman_start_at TIMESTAMPTZ;

COMMIT;
