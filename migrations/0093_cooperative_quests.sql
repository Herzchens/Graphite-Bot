BEGIN;

-- Every quest reads one player's committed actions by kind and time.
CREATE INDEX operations_player_kind_committed_idx ON operations (player_id, kind, committed_at)
    WHERE state = 'COMMITTED';
CREATE INDEX operations_manual_committed_idx ON operations (committed_at, player_id)
    WHERE state = 'COMMITTED' AND kind IN ('MANUAL_MINING', 'MANUAL_FISHING_CAST', 'SMELT');

-- Co-op contracts (Spec §53.1, §77.8). Three candidates a day; a party of 2-4 locks its roster on
-- start. Contributions are derived from committed actions until the contract completes, then stored.
CREATE TABLE coop_contracts (
    id UUID PRIMARY KEY,
    code TEXT NOT NULL UNIQUE,
    day_start TIMESTAMPTZ NOT NULL,
    slot SMALLINT NOT NULL CHECK (slot BETWEEN 0 AND 2),
    template TEXT NOT NULL CHECK (template IN ('MINE_EXPEDITIONS', 'MINE_BLOCKS', 'FISH_CASTS', 'KILL_MONSTERS')),
    difficulty TEXT NOT NULL CHECK (difficulty IN ('EASY', 'NORMAL', 'HARD', 'RARE')),
    adapter_version INTEGER NOT NULL DEFAULT 1 CHECK (adapter_version > 0),
    is_public BOOLEAN NOT NULL,
    owner_id UUID NOT NULL REFERENCES players(id),
    state TEXT NOT NULL DEFAULT 'FORMING' CHECK (state IN ('FORMING', 'ACTIVE', 'COMPLETED', 'CLOSED')),
    party_size SMALLINT CHECK (party_size BETWEEN 2 AND 4),
    goal BIGINT CHECK (goal > 0),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    started_at TIMESTAMPTZ,
    ends_at TIMESTAMPTZ,
    CHECK ((started_at IS NULL) = (goal IS NULL)),
    CHECK ((started_at IS NULL) = (ends_at IS NULL)),
    CHECK ((started_at IS NULL) = (party_size IS NULL)),
    CHECK (state NOT IN ('ACTIVE', 'COMPLETED') OR started_at IS NOT NULL)
);
CREATE INDEX coop_contracts_queue_idx ON coop_contracts (day_start, slot, created_at) WHERE state = 'FORMING' AND is_public;

CREATE TABLE coop_members (
    contract_id UUID NOT NULL REFERENCES coop_contracts(id) ON DELETE CASCADE,
    player_id UUID NOT NULL REFERENCES players(id),
    joined_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    -- Fixed when the contract completes.
    contribution BIGINT CHECK (contribution >= 0),
    claimed_at TIMESTAMPTZ,
    claimed_operation_id UUID REFERENCES operations(id),
    CHECK ((claimed_at IS NULL) = (claimed_operation_id IS NULL)),
    PRIMARY KEY (contract_id, player_id)
);
CREATE INDEX coop_members_player_idx ON coop_members (player_id, claimed_at);

-- The global weekly objective. Finishing it starts a 24-hour event for everyone.
CREATE TABLE global_objectives (
    week_start TIMESTAMPTZ PRIMARY KEY,
    target BIGINT NOT NULL CHECK (target >= 10000),
    completed_at TIMESTAMPTZ,
    event_id BIGINT REFERENCES events(id)
);

-- One unit per committed manual action. A SMELT operation that paid Activity EXP is a claim.
CREATE FUNCTION graphite_manual_actions(p_from TIMESTAMPTZ, p_to TIMESTAMPTZ)
RETURNS TABLE (player_id UUID, actions BIGINT)
LANGUAGE sql
STABLE
AS $$
    SELECT o.player_id, COUNT(*) FROM operations o
     WHERE o.state = 'COMMITTED' AND o.kind IN ('MANUAL_MINING', 'MANUAL_FISHING_CAST', 'SMELT')
       AND o.committed_at >= p_from AND o.committed_at < p_to
       AND (o.kind <> 'SMELT' OR COALESCE((o.result->>'activity_xp')::BIGINT, 0) > 0)
     GROUP BY o.player_id
$$;

CREATE FUNCTION graphite_week_start() RETURNS TIMESTAMPTZ
LANGUAGE sql
STABLE
AS $$ SELECT date_trunc('week', now() AT TIME ZONE 'Asia/Bangkok') AT TIME ZONE 'Asia/Bangkok' $$;

-- Opens this week's objective and completes any recent one that reached its target.
CREATE FUNCTION graphite_global_objective_tick() RETURNS BIGINT
LANGUAGE plpgsql
AS $$
DECLARE
    v_row RECORD;
    v_done BIGINT := 0;
    v_event BIGINT;
BEGIN
    IF NOT EXISTS (SELECT 1 FROM global_objectives WHERE week_start = graphite_week_start()) THEN
        INSERT INTO global_objectives (week_start, target)
        SELECT graphite_week_start(), GREATEST(10000, 70 * COUNT(*))
          FROM graphite_manual_actions(now() - INTERVAL '14 days', now()) a
          JOIN players p ON p.id = a.player_id AND p.status <> 'DELETED'
         WHERE a.actions >= 10
        ON CONFLICT DO NOTHING;
    END IF;
    FOR v_row IN
        SELECT g.week_start, g.target FROM global_objectives g
         WHERE g.completed_at IS NULL AND g.week_start > now() - INTERVAL '8 days'
         ORDER BY g.week_start FOR UPDATE
    LOOP
        CONTINUE WHEN (SELECT COALESCE(SUM(a.actions), 0)
                         FROM graphite_manual_actions(v_row.week_start, v_row.week_start + INTERVAL '7 days') a)
                      < v_row.target;
        INSERT INTO events (name, scope, family, value_bp, stack_group, duration_secs, state, starts_at,
                            activated_at, ends_at, created_by)
        VALUES ('Global weekly objective', 'SYSTEM', 'ACTIVITY_EXP', 1000, 'SYSTEM:GLOBAL_OBJECTIVE', 86400,
                'ACTIVE', clock_timestamp(), clock_timestamp(), clock_timestamp() + INTERVAL '24 hours', 0)
        RETURNING id INTO v_event;
        UPDATE global_objectives SET completed_at = clock_timestamp(), event_id = v_event
         WHERE week_start = v_row.week_start;
        v_done := v_done + 1;
    END LOOP;
    RETURN v_done;
END
$$;

-- The server weekly quest counts actions committed inside that server.
CREATE TABLE guild_weekly_actions (
    guild_id BIGINT NOT NULL,
    week_start TIMESTAMPTZ NOT NULL,
    player_id UUID NOT NULL REFERENCES players(id),
    actions BIGINT NOT NULL CHECK (actions > 0),
    claimed_operation_id UUID REFERENCES operations(id),
    PRIMARY KEY (guild_id, week_start, player_id)
);
-- One server reward per person and week, whichever servers they play in.
CREATE UNIQUE INDEX guild_weekly_actions_one_claim ON guild_weekly_actions (player_id, week_start)
    WHERE claimed_operation_id IS NOT NULL;

CREATE FUNCTION graphite_count_guild_action() RETURNS TRIGGER
LANGUAGE plpgsql
AS $$
DECLARE
    v_guild BIGINT := NULLIF(current_setting('graphite.guild_id', TRUE), '')::BIGINT;
BEGIN
    IF v_guild IS NOT NULL THEN
        INSERT INTO guild_weekly_actions (guild_id, week_start, player_id, actions)
        VALUES (v_guild, graphite_week_start(), NEW.player_id, 1)
        ON CONFLICT (guild_id, week_start, player_id)
        DO UPDATE SET actions = guild_weekly_actions.actions + 1;
    END IF;
    RETURN NULL;
END
$$;
CREATE TRIGGER operations_count_guild_action AFTER UPDATE ON operations
    FOR EACH ROW WHEN (NEW.state = 'COMMITTED' AND OLD.state <> 'COMMITTED'
                       AND NEW.kind IN ('MANUAL_MINING', 'MANUAL_FISHING_CAST'))
    EXECUTE FUNCTION graphite_count_guild_action();

COMMIT;
