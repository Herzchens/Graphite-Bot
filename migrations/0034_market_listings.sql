BEGIN;

-- Fixed-price player Market for stackable resources (spec §56). The listing row is the
-- MARKET_ESCROW record: listed units leave the seller's Item Bag and exist only here until bought
-- or returned. `unit_appraisal` snapshots the canonical appraisal used for fees.
CREATE TABLE market_listings (
    id UUID PRIMARY KEY,
    number BIGINT GENERATED ALWAYS AS IDENTITY UNIQUE,
    seller_id UUID NOT NULL REFERENCES players(id),
    definition_key TEXT NOT NULL,
    definition_version INTEGER NOT NULL,
    quantity_remaining BIGINT NOT NULL CHECK (quantity_remaining >= 0),
    unit_price BIGINT NOT NULL CHECK (unit_price > 0),
    unit_appraisal BIGINT NOT NULL CHECK (unit_appraisal > 0),
    state TEXT NOT NULL DEFAULT 'ACTIVE' CHECK (state IN ('ACTIVE', 'SOLD', 'CANCELLED', 'RETURNED')),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    expires_at TIMESTAMPTZ NOT NULL,
    closed_at TIMESTAMPTZ,
    FOREIGN KEY (definition_key, definition_version)
        REFERENCES item_definition_versions(key, version),
    CHECK ((state = 'ACTIVE') = (quantity_remaining > 0)),
    CHECK ((state = 'ACTIVE') = (closed_at IS NULL))
);

CREATE INDEX market_listings_browse_idx
    ON market_listings (definition_key, unit_price, number) WHERE state = 'ACTIVE';
CREATE INDEX market_listings_seller_idx ON market_listings (seller_id, state);

COMMIT;
