BEGIN;

ALTER TABLE minigame_matches DROP CONSTRAINT minigame_matches_game_check;
ALTER TABLE minigame_matches
    ADD CONSTRAINT minigame_matches_game_check
    CHECK (game IN ('BOMB_PARTY', 'TWO_TRUTHS', 'TYPING_RACE', 'WORDLE_ROOM', 'HANGMAN_ROOM',
                    'TYPING_RELAY', 'MATH_ROOM'));

-- Configured run length of a Math Rush lobby (Spec 93.16); 30-180 s.
ALTER TABLE minigame_matches
    ADD COLUMN math_seconds INTEGER CHECK (math_seconds BETWEEN 30 AND 180);

CREATE TABLE minigame_math_room (
    match_id UUID PRIMARY KEY REFERENCES minigame_matches(id) ON DELETE CASCADE,
    mode TEXT NOT NULL CHECK (mode IN ('CO_OP', 'RACE')),
    seed BYTEA NOT NULL CHECK (octet_length(seed) = 32),
    started_at TIMESTAMPTZ NOT NULL,
    deadline TIMESTAMPTZ NOT NULL
);

-- `player` is 0 for the shared Co-op stream; Room keeps one independent board per player.
CREATE TABLE minigame_math_room_progress (
    match_id UUID NOT NULL REFERENCES minigame_matches(id) ON DELETE CASCADE,
    player BIGINT NOT NULL,
    idx INTEGER NOT NULL DEFAULT 0 CHECK (idx >= 0),
    correct INTEGER NOT NULL DEFAULT 0 CHECK (correct >= 0),
    mistakes INTEGER NOT NULL DEFAULT 0 CHECK (mistakes >= 0),
    skips INTEGER NOT NULL DEFAULT 0 CHECK (skips >= 0),
    solve_ms BIGINT NOT NULL DEFAULT 0 CHECK (solve_ms >= 0),
    shown_ms BIGINT NOT NULL DEFAULT 0 CHECK (shown_ms >= 0),
    PRIMARY KEY (match_id, player)
);

-- Co-op skip votes for the problem at `idx`.
CREATE TABLE minigame_math_room_votes (
    match_id UUID NOT NULL REFERENCES minigame_matches(id) ON DELETE CASCADE,
    idx INTEGER NOT NULL,
    player BIGINT NOT NULL,
    PRIMARY KEY (match_id, idx, player)
);

COMMIT;
