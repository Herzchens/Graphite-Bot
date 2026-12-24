-- /stats and the achievements counted every operation a player ever made, on every look. Finished
-- weeks never change (a committed operation stays committed), so they are counted once.
CREATE TABLE player_lifetime_counters (
    player_id UUID PRIMARY KEY REFERENCES players(id),
    counted_to TIMESTAMPTZ NOT NULL,
    expeditions BIGINT NOT NULL,
    blocks BIGINT NOT NULL,
    kills BIGINT NOT NULL,
    deaths BIGINT NOT NULL,
    casts BIGINT NOT NULL
);

-- What the player committed in [p_from, p_to), by the rules of graphite_quest_progress.
CREATE FUNCTION graphite_count_operations(p_player UUID, p_from TIMESTAMPTZ, p_to TIMESTAMPTZ)
RETURNS TABLE (expeditions BIGINT, blocks BIGINT, kills BIGINT, deaths BIGINT, casts BIGINT)
LANGUAGE sql
STABLE
AS $$
    SELECT COUNT(*) FILTER (WHERE m.settled),
           COALESCE(SUM(m.rolls) FILTER (WHERE m.settled), 0)::BIGINT,
           COALESCE(SUM(m.kills) FILTER (WHERE m.settled), 0)::BIGINT,
           COUNT(*) FILTER (WHERE m.died),
           (SELECT COUNT(*) FROM operations
             WHERE player_id = p_player AND kind = 'MANUAL_FISHING_CAST' AND state = 'COMMITTED'
               AND committed_at >= p_from AND committed_at < p_to)
      FROM (SELECT COALESCE(result->>'outcome', 'Settled') = 'Settled' AS settled,
                   COALESCE(result->>'outcome', '') = 'TrueDeath' AS died,
                   (result->>'roll_count')::BIGINT AS rolls,
                   (SELECT SUM((e->>'kills')::BIGINT)
                      FROM jsonb_array_elements(COALESCE(result->'encounters', '[]'::jsonb)) e) AS kills
              FROM operations
             WHERE player_id = p_player AND kind = 'MANUAL_MINING' AND state = 'COMMITTED'
               AND committed_at >= p_from AND committed_at < p_to) m
$$;

-- The lifetime totals: what is stored plus what came after it.
CREATE FUNCTION graphite_lifetime_counters(p_player UUID)
RETURNS TABLE (expeditions BIGINT, blocks BIGINT, kills BIGINT, deaths BIGINT, casts BIGINT)
LANGUAGE sql
STABLE
AS $$
    SELECT COALESCE(c.expeditions, 0) + n.expeditions, COALESCE(c.blocks, 0) + n.blocks,
           COALESCE(c.kills, 0) + n.kills, COALESCE(c.deaths, 0) + n.deaths,
           COALESCE(c.casts, 0) + n.casts
      FROM (VALUES (1)) one(x)
      LEFT JOIN player_lifetime_counters c ON c.player_id = p_player
     CROSS JOIN LATERAL graphite_count_operations(
           p_player, COALESCE(c.counted_to, '-infinity'), 'infinity') n
$$;

-- Moves the stored part forward once a week. It stops a day ago: later operations may still commit.
CREATE FUNCTION graphite_store_lifetime_counters(p_player UUID) RETURNS VOID
LANGUAGE sql
AS $$
    INSERT INTO player_lifetime_counters
    SELECT p.id, cut.at, COALESCE(c.expeditions, 0) + n.expeditions, COALESCE(c.blocks, 0) + n.blocks,
           COALESCE(c.kills, 0) + n.kills, COALESCE(c.deaths, 0) + n.deaths,
           COALESCE(c.casts, 0) + n.casts
      FROM players p
      LEFT JOIN player_lifetime_counters c ON c.player_id = p.id
     CROSS JOIN (SELECT now() - INTERVAL '1 day' AS at) cut
     CROSS JOIN LATERAL graphite_count_operations(
           p.id, COALESCE(c.counted_to, '-infinity'), cut.at) n
     WHERE p.id = p_player AND p.status <> 'DELETED'
       AND COALESCE(c.counted_to, p.created_at) < now() - INTERVAL '8 days'
    ON CONFLICT (player_id) DO UPDATE
       SET counted_to = EXCLUDED.counted_to, expeditions = EXCLUDED.expeditions,
           blocks = EXCLUDED.blocks, kills = EXCLUDED.kills, deaths = EXCLUDED.deaths,
           casts = EXCLUDED.casts
     WHERE player_lifetime_counters.counted_to < EXCLUDED.counted_to
$$;

CREATE OR REPLACE FUNCTION graphite_drop_achievements() RETURNS TRIGGER
LANGUAGE plpgsql
AS $$
BEGIN
    DELETE FROM player_achievements WHERE player_id = NEW.id;
    DELETE FROM player_showcase WHERE player_id = NEW.id;
    DELETE FROM achievement_checkpoints WHERE player_id = NEW.id;
    DELETE FROM player_lifetime_counters WHERE player_id = NEW.id;
    RETURN NULL;
END
$$;
