BEGIN;

-- One live Typing Race Solo prompt per player. `canonical` is the exact visible text; the
-- displayed copy carries invisible copy-poison characters that are never part of it.
CREATE TABLE minigame_typing_runs (
    player_id UUID PRIMARY KEY REFERENCES players(id),
    class SMALLINT NOT NULL CHECK (class BETWEEN 0 AND 2),
    canonical TEXT NOT NULL,
    deadline TIMESTAMPTZ NOT NULL
);

ALTER TABLE minigame_budgets ADD COLUMN typing_start_at TIMESTAMPTZ;

COMMIT;
