BEGIN;

-- Standard Lottery (Spec §4.6): 10 slots of 10,000 Money, a 5-minute window from the first ticket.
CREATE TABLE lottery_rounds (
    round_no BIGSERIAL PRIMARY KEY,
    state TEXT NOT NULL DEFAULT 'OPEN' CHECK (state IN ('OPEN', 'SETTLED')),
    -- Fixed when the round opens, so no retry of the settlement can draw another slot.
    rng_root BYTEA NOT NULL CHECK (octet_length(rng_root) = 32),
    opened_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    closes_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp() + INTERVAL '5 minutes',
    winning_slot SMALLINT CHECK (winning_slot BETWEEN 0 AND 9),
    settled_at TIMESTAMPTZ,
    CHECK ((state = 'SETTLED') = (winning_slot IS NOT NULL)),
    CHECK ((state = 'SETTLED') = (settled_at IS NOT NULL))
);

CREATE UNIQUE INDEX lottery_rounds_one_open ON lottery_rounds ((TRUE)) WHERE state = 'OPEN';

-- A slot without a player is a house ticket; the settlement writes those explicitly.
CREATE TABLE lottery_tickets (
    round_no BIGINT NOT NULL REFERENCES lottery_rounds(round_no),
    slot SMALLINT NOT NULL CHECK (slot BETWEEN 0 AND 9),
    player_id UUID REFERENCES players(id),
    operation_id UUID REFERENCES operations(id),
    channel_id BIGINT,
    PRIMARY KEY (round_no, slot),
    CHECK ((player_id IS NULL) = (operation_id IS NULL))
);

CREATE INDEX lottery_tickets_by_player ON lottery_tickets (round_no, player_id);

COMMIT;
