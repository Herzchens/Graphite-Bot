BEGIN;

-- One Daily Guessr board per account and Asia/Bangkok day.
CREATE TABLE minigame_daily_guessr (
    player_id UUID NOT NULL REFERENCES players(id),
    day DATE NOT NULL,
    lang TEXT NOT NULL CHECK (lang IN ('en', 'vi')),
    items TEXT[] NOT NULL CHECK (cardinality(items) = 5),
    round SMALLINT NOT NULL DEFAULT 0 CHECK (round BETWEEN 0 AND 5),
    correct SMALLINT NOT NULL DEFAULT 0 CHECK (correct BETWEEN 0 AND 5),
    status TEXT NOT NULL DEFAULT 'ACTIVE' CHECK (status IN ('ACTIVE', 'DONE')),
    expires_at TIMESTAMPTZ NOT NULL,
    next_input_at TIMESTAMPTZ NOT NULL,
    PRIMARY KEY (player_id, day)
);

COMMIT;
