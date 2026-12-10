BEGIN;

ALTER TABLE minigame_matches DROP CONSTRAINT minigame_matches_game_check;
ALTER TABLE minigame_matches
    ADD CONSTRAINT minigame_matches_game_check
    CHECK (game IN ('BOMB_PARTY', 'TWO_TRUTHS', 'TYPING_RACE', 'WORDLE_ROOM', 'HANGMAN_ROOM',
                    'TYPING_RELAY'));

CREATE TABLE minigame_relay_state (
    match_id UUID PRIMARY KEY REFERENCES minigame_matches(id) ON DELETE CASCADE,
    started_at TIMESTAMPTZ NOT NULL,
    deadline TIMESTAMPTZ NOT NULL
);

-- One contiguous prompt segment per player, owned by the player's seat.
CREATE TABLE minigame_relay_segments (
    match_id UUID NOT NULL REFERENCES minigame_matches(id) ON DELETE CASCADE,
    seat INTEGER NOT NULL CHECK (seat >= 0),
    discord_user_id BIGINT NOT NULL,
    canonical TEXT NOT NULL CHECK (length(canonical) > 0),
    done_ms BIGINT CHECK (done_ms >= 0),
    PRIMARY KEY (match_id, seat)
);

COMMIT;
