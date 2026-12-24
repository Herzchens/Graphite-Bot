BEGIN;

-- Achievements (Spec §54). The catalogue is in code; an earned tier is permanent and is paid once.
CREATE TABLE player_achievements (
    player_id UUID NOT NULL REFERENCES players(id),
    key TEXT NOT NULL,
    tier SMALLINT NOT NULL CHECK (tier > 0),
    earned_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    operation_id UUID NOT NULL REFERENCES operations(id),
    PRIMARY KEY (player_id, key, tier)
);

-- Outlives account deletion: the deleted player row no longer identifies anybody.
CREATE TABLE achievement_world_firsts (
    key TEXT NOT NULL,
    tier SMALLINT NOT NULL,
    player_id UUID NOT NULL REFERENCES players(id),
    achieved_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (key, tier)
);

CREATE TABLE player_showcase (
    player_id UUID PRIMARY KEY REFERENCES players(id),
    selected TEXT[] NOT NULL DEFAULT '{}' CHECK (cardinality(selected) <= 3),
    title TEXT
);

CREATE TABLE achievement_checkpoints (
    player_id UUID PRIMARY KEY REFERENCES players(id),
    checked_at TIMESTAMPTZ NOT NULL
);

-- Every operation up to this moment (less a safety overlap) has been looked at.
CREATE TABLE achievement_sweep (
    id BOOLEAN PRIMARY KEY DEFAULT TRUE CHECK (id),
    swept_until TIMESTAMPTZ NOT NULL
);
INSERT INTO achievement_sweep (swept_until) VALUES (clock_timestamp() - INTERVAL '14 days');

CREATE INDEX operations_committed_at_idx ON operations (committed_at) WHERE state = 'COMMITTED';
CREATE INDEX trade_sessions_initiator_done_idx ON trade_sessions (initiator_id) WHERE state = 'COMMITTED';
CREATE INDEX trade_sessions_partner_done_idx ON trade_sessions (partner_id) WHERE state = 'COMMITTED';

CREATE FUNCTION graphite_drop_achievements() RETURNS TRIGGER
LANGUAGE plpgsql
AS $$
BEGIN
    DELETE FROM player_achievements WHERE player_id = NEW.id;
    DELETE FROM player_showcase WHERE player_id = NEW.id;
    DELETE FROM achievement_checkpoints WHERE player_id = NEW.id;
    RETURN NULL;
END
$$;

CREATE TRIGGER players_drop_achievements AFTER UPDATE OF status ON players
    FOR EACH ROW WHEN (NEW.status = 'DELETED' AND OLD.status <> 'DELETED')
    EXECUTE FUNCTION graphite_drop_achievements();

-- Set when players were told that the event started; events already running are not announced.
ALTER TABLE events ADD COLUMN announced_at TIMESTAMPTZ;
UPDATE events SET announced_at = clock_timestamp() WHERE state NOT IN ('DRAFT', 'SCHEDULED');

COMMIT;
