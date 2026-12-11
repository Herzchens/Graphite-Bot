BEGIN;

ALTER TABLE minigame_matches DROP CONSTRAINT minigame_matches_room_mode_check;
ALTER TABLE minigame_matches
    ADD CONSTRAINT minigame_matches_room_mode_check
    CHECK (room_mode IN ('CO_OP', 'RACE', 'ROOM', 'TEAM'));

ALTER TABLE minigame_trivia_room DROP CONSTRAINT minigame_trivia_room_mode_check;
ALTER TABLE minigame_trivia_room
    ADD CONSTRAINT minigame_trivia_room_mode_check CHECK (mode IN ('CO_OP', 'ROOM', 'TEAM'));

-- Team-v-Team (Spec 93.10): two equal teams fixed when the match starts.
CREATE TABLE minigame_trivia_room_teams (
    match_id UUID NOT NULL REFERENCES minigame_matches(id) ON DELETE CASCADE,
    player BIGINT NOT NULL,
    team SMALLINT NOT NULL CHECK (team IN (0, 1)),
    PRIMARY KEY (match_id, player)
);

-- At most three valid answer submissions per player and question.
CREATE TABLE minigame_trivia_room_attempts (
    match_id UUID NOT NULL REFERENCES minigame_matches(id) ON DELETE CASCADE,
    round SMALLINT NOT NULL,
    player BIGINT NOT NULL,
    submissions SMALLINT NOT NULL DEFAULT 0 CHECK (submissions >= 0),
    PRIMARY KEY (match_id, round, player)
);

COMMIT;
