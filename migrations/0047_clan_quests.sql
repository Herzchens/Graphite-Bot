BEGIN;

-- Five weekly mini Clan quests (spec section 61). The board is derived from (clan, week), so it needs
-- no generation step. Goals and rewards are PROPOSED. Progress counts current members only, from the
-- later of the week start and joining.
CREATE FUNCTION graphite_clan_quests(p_clan UUID, p_week TIMESTAMPTZ)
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
                          GREATEST(m.joined_at, p_week), p_week + INTERVAL '7 days'))
                 FROM clan_members m WHERE m.clan_id = p_clan), 0)::BIGINT
      FROM board b
     ORDER BY b.slot
$$;

COMMIT;
