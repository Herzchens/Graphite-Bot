BEGIN;

ALTER TABLE minigame_matches DROP CONSTRAINT minigame_matches_game_check;
ALTER TABLE minigame_matches
    ADD CONSTRAINT minigame_matches_game_check
    CHECK (game IN ('BOMB_PARTY', 'TWO_TRUTHS', 'TYPING_RACE', 'WORDLE_ROOM'));

-- Wordle Co-op shares one board; Race gives every player a private board (Spec 93.12).
CREATE TABLE minigame_wordle_room (
    match_id UUID PRIMARY KEY REFERENCES minigame_matches(id) ON DELETE CASCADE,
    mode TEXT NOT NULL CHECK (mode IN ('CO_OP', 'RACE')),
    secret TEXT NOT NULL CHECK (length(secret) = 5),
    deadline TIMESTAMPTZ NOT NULL
);

-- `player` is 0 for the shared Co-op board.
CREATE TABLE minigame_wordle_room_guesses (
    match_id UUID NOT NULL REFERENCES minigame_matches(id) ON DELETE CASCADE,
    player BIGINT NOT NULL,
    seq INTEGER NOT NULL CHECK (seq BETWEEN 1 AND 6),
    guess TEXT NOT NULL CHECK (length(guess) = 5),
    PRIMARY KEY (match_id, player, seq)
);

CREATE TABLE minigame_wordle_room_results (
    match_id UUID NOT NULL REFERENCES minigame_matches(id) ON DELETE CASCADE,
    player BIGINT NOT NULL,
    solved BOOLEAN NOT NULL,
    guesses INTEGER NOT NULL,
    finish_ms BIGINT NOT NULL,
    PRIMARY KEY (match_id, player)
);

ALTER TABLE minigame_matches ADD COLUMN room_mode TEXT CHECK (room_mode IN ('CO_OP', 'RACE'));

COMMIT;
