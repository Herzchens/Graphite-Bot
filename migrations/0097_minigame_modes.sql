BEGIN;

ALTER TABLE minigame_hangman_runs ADD COLUMN category TEXT NOT NULL DEFAULT 'Common words';
ALTER TABLE minigame_daily_hangman ADD COLUMN category TEXT NOT NULL DEFAULT 'Common words';
ALTER TABLE minigame_hangman_room ADD COLUMN category TEXT NOT NULL DEFAULT 'Common words';
-- Phrases are longer than the single words used until now.
ALTER TABLE minigame_hangman_room DROP CONSTRAINT minigame_hangman_room_secret_check;
ALTER TABLE minigame_hangman_room
    ADD CONSTRAINT minigame_hangman_room_secret_check CHECK (length(secret) BETWEEN 3 AND 60);

ALTER TABLE minigame_wordle_runs ADD COLUMN hard BOOLEAN NOT NULL DEFAULT FALSE;
ALTER TABLE minigame_daily_wordle ADD COLUMN hard BOOLEAN NOT NULL DEFAULT FALSE;

ALTER TABLE minigame_math_runs
    ADD COLUMN profile SMALLINT NOT NULL DEFAULT 0 CHECK (profile BETWEEN 0 AND 14);
ALTER TABLE minigame_math_room
    ADD COLUMN profile SMALLINT NOT NULL DEFAULT 0 CHECK (profile BETWEEN 0 AND 14);
ALTER TABLE minigame_matches
    ADD COLUMN math_profile SMALLINT CHECK (math_profile BETWEEN 0 AND 14);

ALTER TABLE minigame_typing_runs ADD COLUMN language TEXT NOT NULL DEFAULT 'EN'
    CHECK (language IN ('EN', 'VI'));

-- Spec §93.18: the owner may set both deadlines before the match.
ALTER TABLE minigame_matches
    ADD COLUMN author_seconds INTEGER CHECK (author_seconds BETWEEN 30 AND 180),
    ADD COLUMN vote_seconds INTEGER CHECK (vote_seconds BETWEEN 15 AND 90);

-- Personal records per game and class. They pay nothing.
CREATE TABLE minigame_records (
    player_id UUID NOT NULL REFERENCES players(id),
    game TEXT NOT NULL CHECK (game ~ '^[a-z0-9.]{1,40}$'),
    plays INTEGER NOT NULL DEFAULT 0 CHECK (plays >= 0),
    wins INTEGER NOT NULL DEFAULT 0 CHECK (wins BETWEEN 0 AND plays),
    best BIGINT,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (player_id, game)
);

COMMIT;
