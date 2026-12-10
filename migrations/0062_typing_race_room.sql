BEGIN;

ALTER TABLE minigame_matches DROP CONSTRAINT minigame_matches_game_check;
ALTER TABLE minigame_matches
    ADD CONSTRAINT minigame_matches_game_check
    CHECK (game IN ('BOMB_PARTY', 'TWO_TRUTHS', 'TYPING_RACE'));

-- Prompt class of a Typing Race lobby (0 Sprint, 1 Standard, 2 Endurance).
ALTER TABLE minigame_matches
    ADD COLUMN race_class SMALLINT CHECK (race_class BETWEEN 0 AND 2);

CREATE TABLE minigame_race_state (
    match_id UUID PRIMARY KEY REFERENCES minigame_matches(id) ON DELETE CASCADE,
    canonical TEXT NOT NULL,
    started_at TIMESTAMPTZ NOT NULL,
    deadline TIMESTAMPTZ NOT NULL
);

CREATE TABLE minigame_race_finishes (
    match_id UUID NOT NULL REFERENCES minigame_matches(id) ON DELETE CASCADE,
    discord_user_id BIGINT NOT NULL,
    finish_ms BIGINT NOT NULL CHECK (finish_ms >= 0),
    PRIMARY KEY (match_id, discord_user_id)
);

COMMIT;
