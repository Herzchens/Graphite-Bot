BEGIN;

-- Spec §5.1: pull what a spend is short of from the Bank. Off unless the player turns it on.
ALTER TABLE player_settings ADD COLUMN auto_pull BOOLEAN NOT NULL DEFAULT FALSE;

-- Spec §4.5. The outstanding amount stays in player_balances.liability; this is its history.
CREATE TABLE liability_events (
    operation_id UUID NOT NULL REFERENCES operations(id),
    player_id UUID NOT NULL REFERENCES players(id),
    delta BIGINT NOT NULL CHECK (delta <> 0),
    outstanding_after BIGINT NOT NULL CHECK (outstanding_after >= 0),
    created_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (operation_id, player_id)
);

CREATE INDEX liability_events_player ON liability_events (player_id, created_at DESC);

CREATE INDEX player_balances_owing ON player_balances (player_id) WHERE liability > 0;

CREATE FUNCTION graphite_forbid_liability_event_mutation()
RETURNS TRIGGER
LANGUAGE plpgsql
AS $$
BEGIN
    RAISE EXCEPTION 'Graphite liability history is immutable';
END;
$$;

CREATE TRIGGER liability_events_immutable
BEFORE UPDATE OR DELETE ON liability_events
FOR EACH ROW EXECUTE FUNCTION graphite_forbid_liability_event_mutation();

-- One operator rollback per operation: who did it, why and what it changed.
CREATE TABLE operation_rollbacks (
    source_operation_id UUID PRIMARY KEY REFERENCES operations(id),
    operation_id UUID NOT NULL UNIQUE REFERENCES operations(id),
    operator_discord_user_id BIGINT NOT NULL CHECK (operator_discord_user_id > 0),
    reason TEXT NOT NULL CHECK (char_length(reason) BETWEEN 1 AND 500),
    receipt JSONB NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp()
);

COMMIT;
