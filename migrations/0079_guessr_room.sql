BEGIN;

ALTER TABLE minigame_matches DROP CONSTRAINT minigame_matches_game_check;
ALTER TABLE minigame_matches
    ADD CONSTRAINT minigame_matches_game_check
    CHECK (game IN ('BOMB_PARTY', 'TWO_TRUTHS', 'TYPING_RACE', 'WORDLE_ROOM', 'HANGMAN_ROOM',
                    'TYPING_RELAY', 'MATH_ROOM', 'WEREWOLF', 'TRIVIA_ROOM', 'GUESSR_ROOM'));

-- Guessr Co-op and Room (Spec 93.15): one flag per round.
CREATE TABLE minigame_guessr_room (
    match_id UUID PRIMARY KEY REFERENCES minigame_matches(id) ON DELETE CASCADE,
    mode TEXT NOT NULL CHECK (mode IN ('CO_OP', 'ROOM')),
    lang TEXT NOT NULL CHECK (lang IN ('en', 'vi')),
    difficulty TEXT NOT NULL CHECK (difficulty IN ('EASY', 'NORMAL', 'HARD', 'EXPERT')),
    rounds SMALLINT NOT NULL CHECK (rounds BETWEEN 1 AND 20),
    round SMALLINT NOT NULL DEFAULT 0 CHECK (round >= 0),
    item_id TEXT,
    used TEXT[] NOT NULL DEFAULT '{}',
    opened_at TIMESTAMPTZ,
    deadline TIMESTAMPTZ
);

-- `player` is 0 for the Co-op team's one shared guess.
CREATE TABLE minigame_guessr_room_guesses (
    match_id UUID NOT NULL REFERENCES minigame_matches(id) ON DELETE CASCADE,
    round SMALLINT NOT NULL,
    player BIGINT NOT NULL,
    guess TEXT NOT NULL CHECK (char_length(guess) BETWEEN 1 AND 80),
    PRIMARY KEY (match_id, round, player)
);

-- `player` is 0 for the Co-op team score.
CREATE TABLE minigame_guessr_room_scores (
    match_id UUID NOT NULL REFERENCES minigame_matches(id) ON DELETE CASCADE,
    player BIGINT NOT NULL,
    points INTEGER NOT NULL DEFAULT 0 CHECK (points >= 0),
    PRIMARY KEY (match_id, player)
);

COMMIT;
