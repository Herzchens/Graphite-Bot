BEGIN;

-- One row per successful /pay. It is the authoritative source for the rolling 24h principal cap,
-- the 5s anti-spam cooldown and the 30-per-hour limit (splitting cannot reset any of them).
CREATE TABLE player_pay_transfers (
    operation_id UUID PRIMARY KEY REFERENCES operations(id),
    sender_id UUID NOT NULL REFERENCES players(id),
    recipient_id UUID NOT NULL REFERENCES players(id),
    amount BIGINT NOT NULL CHECK (amount > 0),
    created_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    CHECK (sender_id <> recipient_id)
);

CREATE INDEX player_pay_transfers_sender_created_idx
    ON player_pay_transfers (sender_id, created_at DESC);

COMMIT;
