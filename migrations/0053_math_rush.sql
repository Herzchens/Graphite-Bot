BEGIN;

-- One live Math Rush Solo run per player; the row is removed when the run is settled.
CREATE TABLE minigame_math_runs (
    player_id UUID PRIMARY KEY REFERENCES players(id),
    seed BYTEA NOT NULL,
    deadline TIMESTAMPTZ NOT NULL,
    problem INTEGER NOT NULL DEFAULT 0 CHECK (problem >= 0),
    correct INTEGER NOT NULL DEFAULT 0 CHECK (correct >= 0),
    mistakes INTEGER NOT NULL DEFAULT 0 CHECK (mistakes >= 0),
    next_input_at TIMESTAMPTZ NOT NULL
);

-- Shared ordinary Minigame reward envelope (Spec §93.7). Money is held in thousandths; Activity
-- EXP is held as refill milliseconds (20 000 ms is one point).
CREATE TABLE minigame_budgets (
    player_id UUID PRIMARY KEY REFERENCES players(id),
    money_millis BIGINT NOT NULL DEFAULT 10000000 CHECK (money_millis >= 0),
    aexp_millis BIGINT NOT NULL DEFAULT 800000 CHECK (aexp_millis >= 0),
    refilled_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    day DATE NOT NULL DEFAULT (clock_timestamp() AT TIME ZONE 'Asia/Bangkok')::date,
    money_today BIGINT NOT NULL DEFAULT 0 CHECK (money_today >= 0),
    aexp_today BIGINT NOT NULL DEFAULT 0 CHECK (aexp_today >= 0),
    account_xp_today BIGINT NOT NULL DEFAULT 0 CHECK (account_xp_today >= 0),
    account_xp_at TIMESTAMPTZ,
    paid_start_at TIMESTAMPTZ
);

COMMIT;
