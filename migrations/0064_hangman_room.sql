BEGIN;

ALTER TABLE minigame_matches DROP CONSTRAINT minigame_matches_game_check;
ALTER TABLE minigame_matches
    ADD CONSTRAINT minigame_matches_game_check
    CHECK (game IN ('BOMB_PARTY', 'TWO_TRUTHS', 'TYPING_RACE', 'WORDLE_ROOM', 'HANGMAN_ROOM'));

CREATE TABLE minigame_hangman_room (
    match_id UUID PRIMARY KEY REFERENCES minigame_matches(id) ON DELETE CASCADE,
    mode TEXT NOT NULL CHECK (mode IN ('CO_OP', 'RACE')),
    secret TEXT NOT NULL CHECK (length(secret) BETWEEN 6 AND 8),
    started_at TIMESTAMPTZ NOT NULL,
    deadline TIMESTAMPTZ NOT NULL
);

-- `player` is 0 for the shared Co-op board.
CREATE TABLE minigame_hangman_room_boards (
    match_id UUID NOT NULL REFERENCES minigame_matches(id) ON DELETE CASCADE,
    player BIGINT NOT NULL,
    letters TEXT NOT NULL DEFAULT '',
    wrong_answers TEXT[] NOT NULL DEFAULT '{}',
    PRIMARY KEY (match_id, player)
);

CREATE TABLE minigame_hangman_room_results (
    match_id UUID NOT NULL REFERENCES minigame_matches(id) ON DELETE CASCADE,
    player BIGINT NOT NULL,
    solved BOOLEAN NOT NULL,
    mistakes INTEGER NOT NULL CHECK (mistakes >= 0),
    finish_ms BIGINT NOT NULL CHECK (finish_ms >= 0),
    PRIMARY KEY (match_id, player)
);

COMMIT;
