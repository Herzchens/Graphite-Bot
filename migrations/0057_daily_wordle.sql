BEGIN;

-- One Daily Wordle board per account and Asia/Bangkok day.
CREATE TABLE minigame_daily_wordle (
    player_id UUID NOT NULL REFERENCES players(id),
    day DATE NOT NULL,
    secret TEXT NOT NULL CHECK (length(secret) = 5),
    guesses TEXT[] NOT NULL DEFAULT '{}' CHECK (cardinality(guesses) <= 6),
    status TEXT NOT NULL DEFAULT 'ACTIVE'
        CHECK (status IN ('ACTIVE', 'SOLVED', 'FAILED', 'EXPIRED')),
    last_input_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (player_id, day)
);

COMMIT;
