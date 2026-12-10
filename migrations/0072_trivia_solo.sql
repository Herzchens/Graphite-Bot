BEGIN;

-- One Trivia Solo practice run per player; the row stays after the run to enforce the start floor.
CREATE TABLE minigame_trivia_runs (
    player_id UUID PRIMARY KEY REFERENCES players(id),
    active BOOLEAN NOT NULL,
    lang TEXT NOT NULL CHECK (lang IN ('en', 'vi')),
    difficulty TEXT NOT NULL CHECK (difficulty IN ('EASY', 'NORMAL', 'HARD', 'EXPERT')),
    total SMALLINT NOT NULL CHECK (total BETWEEN 1 AND 20),
    answered SMALLINT NOT NULL DEFAULT 0 CHECK (answered >= 0),
    correct SMALLINT NOT NULL DEFAULT 0 CHECK (correct BETWEEN 0 AND answered),
    current_id TEXT NOT NULL,
    used TEXT[] NOT NULL DEFAULT '{}',
    deadline TIMESTAMPTZ NOT NULL,
    started_at TIMESTAMPTZ NOT NULL
);

COMMIT;
