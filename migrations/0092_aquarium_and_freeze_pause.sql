BEGIN;

-- The Aquarium (Spec §21, §77.2) shows fish by slot. True death reads only CATCH_BAG, so fish here
-- are safe from it.
ALTER TABLE player_storage_profiles
    ADD COLUMN aquarium_level BIGINT NOT NULL DEFAULT 0 CHECK (aquarium_level >= 0);

ALTER TABLE item_instances DROP CONSTRAINT item_instances_location_check;
ALTER TABLE item_instances ADD CONSTRAINT item_instances_location_check CHECK (location IN (
    'EQUIPPED', 'TOOL_LOCKER', 'ITEM_BAG', 'CATCH_BAG', 'TEMP_OVERFLOW', 'MARKET_ESCROW',
    'TRADE_ESCROW', 'PROCESSING_OUTPUT', 'TRASH_RECOVERY', 'JOB_RESERVATION', 'DESTROYED',
    'AUTOMATION_SLOT', 'AQUARIUM'
));

-- Every bag, locker, Aquarium and Pokédex read filters by owner.
CREATE INDEX item_instances_owner_location_idx ON item_instances (owner_player_id, location);

-- A Hard Freeze pauses accrual and execution. While an account is hard frozen, a sweep moves its
-- unfinished jobs and trips forward by the time that passed since the previous sweep.
CREATE TABLE hard_freeze_pauses (
    player_id UUID PRIMARY KEY REFERENCES players(id),
    paused_until TIMESTAMPTZ NOT NULL
);

CREATE FUNCTION graphite_pause_hard_frozen_jobs() RETURNS BIGINT
LANGUAGE plpgsql
AS $$
DECLARE
    v_player RECORD;
    v_from TIMESTAMPTZ;
    v_to TIMESTAMPTZ;
    v_frozen BOOLEAN;
    v_count BIGINT := 0;
BEGIN
    FOR v_player IN
        SELECT p.id, p.discord_user_id FROM players p
         WHERE p.id IN (SELECT h.player_id FROM hard_freeze_pauses h)
            OR p.discord_user_id IN (
                SELECT e.discord_user_id FROM enforcement_cases e
                 WHERE e.scope IN ('ACCOUNT', 'ECONOMY', 'EXPLOIT')
                   AND e.level IN ('HARD_FREEZE_REVIEW', 'CONFIRMED_SANCTION', 'FULL_SUSPENSION_OR_BAN')
                   AND e.released_at IS NULL
                   AND (e.expires_at IS NULL OR e.expires_at > clock_timestamp()))
         ORDER BY p.id FOR NO KEY UPDATE OF p
    LOOP
        -- When the latest hard freeze ends or ended; now, if it is still on.
        SELECT COALESCE(BOOL_OR(x.ends > clock_timestamp()), FALSE),
               LEAST(MAX(x.ends), clock_timestamp())
          INTO v_frozen, v_to
          FROM (SELECT LEAST(COALESCE(e.released_at, 'infinity'), COALESCE(e.expires_at, 'infinity')) AS ends
                  FROM enforcement_cases e
                 WHERE e.discord_user_id = v_player.discord_user_id
                   AND e.scope IN ('ACCOUNT', 'ECONOMY', 'EXPLOIT')
                   AND e.level IN ('HARD_FREEZE_REVIEW', 'CONFIRMED_SANCTION', 'FULL_SUSPENSION_OR_BAN')) x;
        SELECT h.paused_until INTO v_from FROM hard_freeze_pauses h WHERE h.player_id = v_player.id;
        IF v_from IS NOT NULL AND v_to > v_from THEN
            UPDATE smelt_jobs s SET started_at = s.started_at + (v_to - v_from)
              FROM service_jobs j
             WHERE j.id = s.job_id AND j.player_id = v_player.id AND j.state = 'RUNNING'
               AND s.started_at + s.units * INTERVAL '20 seconds' > v_from;
            UPDATE forge_jobs s SET ready_at = s.ready_at + (v_to - v_from)
              FROM service_jobs j
             WHERE j.id = s.job_id AND j.player_id = v_player.id AND j.state = 'RUNNING'
               AND s.ready_at > v_from;
            UPDATE advanced_forge_jobs s SET ready_at = s.ready_at + (v_to - v_from)
              FROM service_jobs j
             WHERE j.id = s.job_id AND j.player_id = v_player.id AND j.state = 'RUNNING'
               AND s.ready_at > v_from;
            UPDATE repair_jobs s SET ready_at = s.ready_at + (v_to - v_from)
              FROM service_jobs j
             WHERE j.id = s.job_id AND j.player_id = v_player.id AND j.state = 'RUNNING'
               AND s.ready_at > v_from;
            UPDATE automation_trips SET ends_at = ends_at + (v_to - v_from)
             WHERE player_id = v_player.id AND ends_at > v_from;
        END IF;
        IF v_frozen THEN
            INSERT INTO hard_freeze_pauses (player_id, paused_until) VALUES (v_player.id, v_to)
            ON CONFLICT (player_id) DO UPDATE SET paused_until = EXCLUDED.paused_until;
        ELSE
            DELETE FROM hard_freeze_pauses WHERE player_id = v_player.id;
        END IF;
        v_count := v_count + 1;
    END LOOP;
    RETURN v_count;
END
$$;

COMMIT;
