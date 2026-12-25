-- Same result as before (migration 0084), but read from the week's operations instead of everything a
-- member ever earned, so the clan page and the weekly settlement do not slow down with age.
CREATE OR REPLACE FUNCTION graphite_clan_contributions(p_clan UUID, p_week TIMESTAMPTZ)
RETURNS TABLE (player_id UUID, contribution BIGINT)
LANGUAGE sql
STABLE
AS $$
    SELECT m.player_id,
           GREATEST(0,
               COALESCE(earned.manual, 0)
             + FLOOR(COALESCE(earned.chat, 0) / 3)
             - COALESCE((SELECT SUM(s.amount)
                   FROM clan_xp_spends s JOIN clan_quest_rerolls r ON r.id = s.reroll_id
                  WHERE s.player_id = m.player_id AND r.clan_id = p_clan
                    AND r.week_start = p_week), 0))::BIGINT
      FROM clan_members m
      LEFT JOIN LATERAL (
          SELECT SUM(x.amount) FILTER (WHERE o.kind <> 'CHAT_XP') AS manual,
                 SUM(x.amount) FILTER (WHERE o.kind = 'CHAT_XP') AS chat
            FROM operations o
           CROSS JOIN LATERAL (
               SELECT (e.payload->'receipt'->>
                          CASE e.event_kind WHEN 'ACTIVITY_XP_GRANTED' THEN 'amount'
                                            ELSE 'requested_xp' END)::BIGINT AS amount
                 FROM progression_events e
                WHERE e.operation_id = o.id
                  AND e.event_kind = CASE o.kind WHEN 'CHAT_XP' THEN 'ACCOUNT_XP_GRANTED'
                                                 ELSE 'ACTIVITY_XP_GRANTED' END
                  AND e.player_id = m.player_id
               OFFSET 0) x
           WHERE o.player_id = m.player_id
             AND o.kind IN ('MANUAL_MINING', 'MANUAL_FISHING_CAST', 'CHAT_XP')
             AND o.state = 'COMMITTED'
             AND o.committed_at >= GREATEST(m.joined_at, p_week)
             AND o.committed_at < p_week + INTERVAL '7 days') earned ON TRUE
     WHERE m.clan_id = p_clan
$$;
