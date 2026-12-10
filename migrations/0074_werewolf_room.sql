BEGIN;

ALTER TABLE minigame_matches DROP CONSTRAINT minigame_matches_game_check;
ALTER TABLE minigame_matches
    ADD CONSTRAINT minigame_matches_game_check
    CHECK (game IN ('BOMB_PARTY', 'TWO_TRUTHS', 'TYPING_RACE', 'WORDLE_ROOM', 'HANGMAN_ROOM',
                    'TYPING_RELAY', 'MATH_ROOM', 'WEREWOLF'));

-- The authoritative Werewolf state is this one row; nothing authoritative lives in memory.
CREATE TABLE minigame_werewolf (
    match_id UUID PRIMARY KEY REFERENCES minigame_matches(id) ON DELETE CASCADE,
    room JSONB NOT NULL,
    phase_started_at TIMESTAMPTZ NOT NULL,
    phase_deadline TIMESTAMPTZ NOT NULL
);

COMMIT;
