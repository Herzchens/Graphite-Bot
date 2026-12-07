BEGIN;

-- Direct Trade (spec §57). While a side is locked its Money sits in the ledger ESCROW account and
-- its items exist only in `trade_offer_items`.
CREATE TABLE trade_sessions (
    id UUID PRIMARY KEY,
    initiator_id UUID NOT NULL REFERENCES players(id),
    partner_id UUID NOT NULL REFERENCES players(id),
    state TEXT NOT NULL DEFAULT 'OPEN' CHECK (state IN ('OPEN', 'COMMITTED', 'CANCELLED')),
    revision INTEGER NOT NULL DEFAULT 1 CHECK (revision > 0),
    expires_at TIMESTAMPTZ NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    closed_at TIMESTAMPTZ,
    CHECK (initiator_id <> partner_id),
    CHECK ((state = 'OPEN') = (closed_at IS NULL))
);

CREATE INDEX trade_sessions_initiator_open_idx ON trade_sessions (initiator_id) WHERE state = 'OPEN';
CREATE INDEX trade_sessions_partner_open_idx ON trade_sessions (partner_id) WHERE state = 'OPEN';

CREATE TABLE trade_offers (
    session_id UUID NOT NULL REFERENCES trade_sessions(id),
    player_id UUID NOT NULL REFERENCES players(id),
    money BIGINT NOT NULL DEFAULT 0 CHECK (money >= 0),
    locked BOOLEAN NOT NULL DEFAULT false,
    confirmed BOOLEAN NOT NULL DEFAULT false,
    CHECK (locked OR NOT confirmed),
    PRIMARY KEY (session_id, player_id)
);

CREATE TABLE trade_offer_items (
    session_id UUID NOT NULL,
    player_id UUID NOT NULL,
    definition_key TEXT NOT NULL,
    definition_version INTEGER NOT NULL,
    quantity BIGINT NOT NULL CHECK (quantity > 0),
    unit_appraisal BIGINT NOT NULL CHECK (unit_appraisal > 0),
    PRIMARY KEY (session_id, player_id, definition_key),
    FOREIGN KEY (session_id, player_id) REFERENCES trade_offers(session_id, player_id),
    FOREIGN KEY (definition_key, definition_version)
        REFERENCES item_definition_versions(key, version)
);

COMMIT;
