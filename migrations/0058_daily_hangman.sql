BEGIN;

-- One Daily Hangman board per account and Asia/Bangkok day.
CREATE TABLE minigame_daily_hangman (
    player_id UUID NOT NULL REFERENCES players(id),
    day DATE NOT NULL,
    secret TEXT NOT NULL,
    letters TEXT NOT NULL DEFAULT '',
    wrong_answers TEXT[] NOT NULL DEFAULT '{}',
    status TEXT NOT NULL DEFAULT 'ACTIVE'
        CHECK (status IN ('ACTIVE', 'SOLVED', 'FAILED', 'EXPIRED')),
    last_input_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (player_id, day)
);

COMMIT;
