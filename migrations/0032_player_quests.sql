BEGIN;

-- Player Quest boards (spec §53, §77.4). Rows are generated lazily and deterministically per
-- (player, board, period). Progress is derived from COMMITTED manual operations after
-- `progress_from`, so only committed operations progress objectives and a reroll resets progress
-- by moving `progress_from`. CLAIMED rows are permanent; unclaimed completed rows stay claimable
-- after their period ends.
CREATE TABLE player_quests (
    id UUID PRIMARY KEY,
    player_id UUID NOT NULL REFERENCES players(id),
    board TEXT NOT NULL CHECK (board IN ('DAILY', 'WEEKLY')),
    period_start TIMESTAMPTZ NOT NULL,
    period_end TIMESTAMPTZ NOT NULL,
    slot SMALLINT NOT NULL CHECK (slot BETWEEN 0 AND 2),
    template TEXT NOT NULL CHECK (template IN ('MINE_EXPEDITIONS', 'MINE_BLOCKS', 'FISH_CASTS', 'KILL_MONSTERS')),
    difficulty TEXT NOT NULL CHECK (difficulty IN ('EASY', 'NORMAL', 'HARD', 'RARE')),
    goal BIGINT NOT NULL CHECK (goal > 0),
    reward_money BIGINT NOT NULL CHECK (reward_money >= 0),
    reward_aexp BIGINT NOT NULL CHECK (reward_aexp >= 0),
    reward_account_xp BIGINT NOT NULL CHECK (reward_account_xp >= 0),
    progress_from TIMESTAMPTZ NOT NULL,
    state TEXT NOT NULL DEFAULT 'ACTIVE' CHECK (state IN ('ACTIVE', 'CLAIMED')),
    claimed_operation_id UUID REFERENCES operations(id),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CHECK ((state = 'CLAIMED') = (claimed_operation_id IS NOT NULL)),
    CHECK (period_end > period_start),
    UNIQUE (player_id, board, period_start, slot)
);

CREATE INDEX player_quests_claimable_idx ON player_quests (player_id, state, period_end);

CREATE TABLE player_quest_rerolls (
    player_id UUID NOT NULL REFERENCES players(id),
    board TEXT NOT NULL CHECK (board IN ('DAILY', 'WEEKLY')),
    period_start TIMESTAMPTZ NOT NULL,
    used INTEGER NOT NULL CHECK (used >= 0),
    PRIMARY KEY (player_id, board, period_start)
);

-- Objective progress from committed manual operations in [p_from, p_to). Mining objectives count
-- settled expeditions only (a true death voids the expedition's output).
CREATE FUNCTION graphite_quest_progress(
    p_player UUID, p_template TEXT, p_from TIMESTAMPTZ, p_to TIMESTAMPTZ
) RETURNS BIGINT
LANGUAGE sql
STABLE
AS $$
    SELECT COALESCE(CASE p_template
        WHEN 'FISH_CASTS' THEN (
            SELECT COUNT(*) FROM operations
             WHERE player_id = p_player AND kind = 'MANUAL_FISHING_CAST' AND state = 'COMMITTED'
               AND committed_at >= p_from AND committed_at < p_to)
        WHEN 'MINE_EXPEDITIONS' THEN (
            SELECT COUNT(*) FROM operations
             WHERE player_id = p_player AND kind = 'MANUAL_MINING' AND state = 'COMMITTED'
               AND committed_at >= p_from AND committed_at < p_to
               AND COALESCE(result->>'outcome', 'Settled') = 'Settled')
        WHEN 'MINE_BLOCKS' THEN (
            SELECT COALESCE(SUM((result->>'roll_count')::BIGINT), 0) FROM operations
             WHERE player_id = p_player AND kind = 'MANUAL_MINING' AND state = 'COMMITTED'
               AND committed_at >= p_from AND committed_at < p_to
               AND COALESCE(result->>'outcome', 'Settled') = 'Settled')
        WHEN 'KILL_MONSTERS' THEN (
            SELECT COALESCE(SUM((
                SELECT COALESCE(SUM((e->>'kills')::BIGINT), 0)
                  FROM jsonb_array_elements(COALESCE(result->'encounters', '[]'::jsonb)) e)), 0)
              FROM operations
             WHERE player_id = p_player AND kind = 'MANUAL_MINING' AND state = 'COMMITTED'
               AND committed_at >= p_from AND committed_at < p_to
               AND COALESCE(result->>'outcome', 'Settled') = 'Settled')
        ELSE 0 END, 0)::BIGINT
$$;

COMMIT;
