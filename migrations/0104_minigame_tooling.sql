BEGIN;

-- Invite code of a room, and whether "Play again" was already offered after its match.
ALTER TABLE minigame_matches
    ADD COLUMN invite_code TEXT CHECK (length(invite_code) = 6),
    ADD COLUMN again_offered_at TIMESTAMPTZ;
UPDATE minigame_matches SET again_offered_at = clock_timestamp()
 WHERE state NOT IN ('LOBBY', 'ACTIVE');
CREATE UNIQUE INDEX minigame_matches_invite_code
    ON minigame_matches (invite_code) WHERE state IN ('LOBBY', 'ACTIVE');

-- Waiting for a seat. It holds no lease.
CREATE TABLE minigame_match_queue (
    match_id UUID NOT NULL REFERENCES minigame_matches(id) ON DELETE CASCADE,
    discord_user_id BIGINT NOT NULL,
    queued_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (match_id, discord_user_id)
);
CREATE INDEX minigame_match_queue_user_idx ON minigame_match_queue (discord_user_id);

CREATE TABLE minigame_match_spectators (
    match_id UUID NOT NULL REFERENCES minigame_matches(id) ON DELETE CASCADE,
    discord_user_id BIGINT NOT NULL,
    PRIMARY KEY (match_id, discord_user_id)
);

-- One row: the operator pause, and the last time the bot was seen alive.
CREATE TABLE minigame_system (
    id BOOLEAN PRIMARY KEY DEFAULT TRUE CHECK (id),
    paused_at TIMESTAMPTZ,
    paused_by BIGINT,
    heartbeat_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp()
);
INSERT INTO minigame_system DEFAULT VALUES;

-- Content an operator took out of rotation. Running rounds keep it.
CREATE TABLE retired_content (
    content_id TEXT PRIMARY KEY CHECK (length(content_id) BETWEEN 1 AND 100),
    reason TEXT NOT NULL CHECK (length(reason) BETWEEN 1 AND 300),
    retired_by BIGINT NOT NULL,
    retired_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp()
);

ALTER TABLE minigame_trivia_runs ADD COLUMN topic TEXT;
ALTER TABLE minigame_trivia_room ADD COLUMN topic TEXT;

-- Math Rush verification burst.
ALTER TABLE minigame_math_runs
    ADD COLUMN shown_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    ADD COLUMN fast_streak INTEGER NOT NULL DEFAULT 0 CHECK (fast_streak >= 0);
ALTER TABLE minigame_budgets ADD COLUMN math_check_since TIMESTAMPTZ;

COMMIT;
