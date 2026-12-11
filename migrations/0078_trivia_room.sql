BEGIN;

ALTER TABLE minigame_matches DROP CONSTRAINT minigame_matches_game_check;
ALTER TABLE minigame_matches
    ADD CONSTRAINT minigame_matches_game_check
    CHECK (game IN ('BOMB_PARTY', 'TWO_TRUTHS', 'TYPING_RACE', 'WORDLE_ROOM', 'HANGMAN_ROOM',
                    'TYPING_RELAY', 'MATH_ROOM', 'WEREWOLF', 'TRIVIA_ROOM'));

ALTER TABLE minigame_matches DROP CONSTRAINT minigame_matches_room_mode_check;
ALTER TABLE minigame_matches
    ADD CONSTRAINT minigame_matches_room_mode_check
    CHECK (room_mode IN ('CO_OP', 'RACE', 'ROOM'));

-- Trivia Co-op and Room (Spec 93.10): one question at a time, answered in the channel.
CREATE TABLE minigame_trivia_room (
    match_id UUID PRIMARY KEY REFERENCES minigame_matches(id) ON DELETE CASCADE,
    mode TEXT NOT NULL CHECK (mode IN ('CO_OP', 'ROOM')),
    lang TEXT NOT NULL CHECK (lang IN ('en', 'vi')),
    difficulty TEXT NOT NULL CHECK (difficulty IN ('EASY', 'NORMAL', 'HARD', 'EXPERT')),
    rounds SMALLINT NOT NULL CHECK (rounds BETWEEN 1 AND 20),
    round SMALLINT NOT NULL DEFAULT 0 CHECK (round >= 0),
    sudden BOOLEAN NOT NULL DEFAULT FALSE,
    item_id TEXT,
    used TEXT[] NOT NULL DEFAULT '{}',
    deadline TIMESTAMPTZ
);

CREATE TABLE minigame_trivia_room_scores (
    match_id UUID NOT NULL REFERENCES minigame_matches(id) ON DELETE CASCADE,
    player BIGINT NOT NULL,
    points INTEGER NOT NULL DEFAULT 0 CHECK (points >= 0),
    PRIMARY KEY (match_id, player)
);

COMMIT;
