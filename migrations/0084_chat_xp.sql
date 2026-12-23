BEGIN;

-- Chat is the primary Account XP source (Spec §49, §77.5): 15-25 XP, at most once a minute.
CREATE TABLE chat_xp_state (
    player_id UUID PRIMARY KEY REFERENCES players(id),
    last_award_at TIMESTAMPTZ NOT NULL,
    -- Digests of the latest rewarded messages, newest first, so repeating them pays nothing.
    recent_messages BYTEA[] NOT NULL CHECK (cardinality(recent_messages) BETWEEN 1 AND 5)
);

CREATE TABLE chat_xp_blocked_channels (
    channel_id BIGINT PRIMARY KEY,
    guild_id BIGINT NOT NULL,
    blocked_by BIGINT NOT NULL,
    blocked_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- Clan contribution also counts floor(chat Account XP / 3) (Spec §60). Dividing the weekly sum
-- carries every remainder, so the 30-minute aggregation of the spec is not needed.
CREATE OR REPLACE FUNCTION graphite_clan_contributions(p_clan UUID, p_week TIMESTAMPTZ)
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
             + FLOOR(COALESCE((SELECT SUM((e.payload->'receipt'->>'requested_xp')::BIGINT)
                   FROM progression_events e JOIN operations o ON o.id = e.operation_id
                  WHERE e.player_id = m.player_id AND e.event_kind = 'ACCOUNT_XP_GRANTED'
                    AND o.kind = 'CHAT_XP' AND o.state = 'COMMITTED'
                    AND o.committed_at >= GREATEST(m.joined_at, p_week)
                    AND o.committed_at < p_week + INTERVAL '7 days'), 0) / 3)
             - COALESCE((SELECT SUM(s.amount)
                   FROM clan_xp_spends s JOIN clan_quest_rerolls r ON r.id = s.reroll_id
                  WHERE s.player_id = m.player_id AND r.clan_id = p_clan
                    AND r.week_start = p_week), 0))::BIGINT
      FROM clan_members m WHERE m.clan_id = p_clan
$$;

COMMIT;
