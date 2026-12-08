BEGIN;

-- Clan quest rerolls (spec section 61). A row is a proposal until applied_at is set; one proposal
-- may be open per clan and week.
CREATE TABLE clan_quest_rerolls (
    id UUID PRIMARY KEY,
    clan_id UUID NOT NULL REFERENCES clans(id),
    week_start TIMESTAMPTZ NOT NULL,
    slot INTEGER NOT NULL CHECK (slot BETWEEN 0 AND 4),
    template TEXT,
    escalated BOOLEAN NOT NULL DEFAULT FALSE,
    applied_at TIMESTAMPTZ,
    closed_at TIMESTAMPTZ
);

CREATE UNIQUE INDEX clan_quest_rerolls_open_idx ON clan_quest_rerolls (clan_id, week_start)
    WHERE applied_at IS NULL AND closed_at IS NULL;

-- Electorate snapshot; accept stays NULL until the member votes.
CREATE TABLE clan_quest_votes (
    reroll_id UUID NOT NULL REFERENCES clan_quest_rerolls(id),
    player_id UUID NOT NULL REFERENCES players(id),
    accept BOOLEAN,
    PRIMARY KEY (reroll_id, player_id)
);

-- Weekly Clan XP paid by members; subtracted from their contribution of that week.
CREATE TABLE clan_xp_spends (
    reroll_id UUID NOT NULL REFERENCES clan_quest_rerolls(id),
    player_id UUID NOT NULL REFERENCES players(id),
    amount BIGINT NOT NULL CHECK (amount > 0),
    PRIMARY KEY (reroll_id, player_id)
);

-- The one definition of weekly contribution, used by the view, rerolls and settlement.
CREATE FUNCTION graphite_clan_contributions(p_clan UUID, p_week TIMESTAMPTZ)
RETURNS TABLE (player_id UUID, contribution BIGINT)
LANGUAGE sql
STABLE
AS $$
    SELECT m.player_id,
           GREATEST(0,
               COALESCE((SELECT SUM((e.payload->'receipt'->>'amount')::BIGINT)
                   FROM progression_events e JOIN operations o ON o.id = e.operation_id
                  WHERE e.player_id = m.player_id AND e.event_kind = 'ACTIVITY_XP_GRANTED'
                    AND o.kind IN ('MANUAL_MINING', 'MANUAL_FISHING_CAST') AND o.state = 'COMMITTED'
                    AND o.committed_at >= GREATEST(m.joined_at, p_week)
                    AND o.committed_at < p_week + INTERVAL '7 days'), 0)
             - COALESCE((SELECT SUM(s.amount)
                   FROM clan_xp_spends s JOIN clan_quest_rerolls r ON r.id = s.reroll_id
                  WHERE s.player_id = m.player_id AND r.clan_id = p_clan
                    AND r.week_start = p_week), 0))::BIGINT
      FROM clan_members m WHERE m.clan_id = p_clan
$$;

CREATE OR REPLACE FUNCTION graphite_clan_quests(p_clan UUID, p_week TIMESTAMPTZ)
RETURNS TABLE (slot INTEGER, template TEXT, goal BIGINT, reward_xp BIGINT, progress BIGINT)
LANGUAGE sql
STABLE
AS $$
    WITH board AS (
        SELECT s AS slot,
               (ARRAY['MINE_EXPEDITIONS', 'MINE_BLOCKS', 'FISH_CASTS', 'KILL_MONSTERS'])[
                   CASE WHEN s < 4 THEN s + 1
                        ELSE (abs(hashtext(p_clan::TEXT || p_week::TEXT)::BIGINT) % 4)::INTEGER + 1
                   END] AS template,
               CASE WHEN s < 4 THEN 1 ELSE 2 END AS scale
          FROM generate_series(0, 4) AS s
    ), rolled AS (
        SELECT b.slot, COALESCE(r.template, b.template) AS template, b.scale,
               GREATEST(p_week, r.applied_at) AS counted_from
          FROM board b
          LEFT JOIN LATERAL (
              SELECT template, applied_at FROM clan_quest_rerolls
               WHERE clan_id = p_clan AND week_start = p_week AND slot = b.slot
                 AND applied_at IS NOT NULL
               ORDER BY applied_at DESC LIMIT 1) r ON TRUE
    )
    SELECT b.slot,
           b.template,
           b.scale * CASE b.template
               WHEN 'MINE_EXPEDITIONS' THEN 200
               WHEN 'MINE_BLOCKS' THEN 2000
               WHEN 'FISH_CASTS' THEN 200
               ELSE 300 END::BIGINT,
           b.scale * 10000::BIGINT,
           COALESCE((
               SELECT SUM(graphite_quest_progress(
                          m.player_id, b.template,
                          GREATEST(m.joined_at, b.counted_from), p_week + INTERVAL '7 days'))
                 FROM clan_members m WHERE m.clan_id = p_clan), 0)::BIGINT
      FROM rolled b
     ORDER BY b.slot
$$;

COMMIT;
