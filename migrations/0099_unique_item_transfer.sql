-- Equipment on the Market and in Direct Trade. Unlike stacks, a unique item keeps its row: it waits
-- in MARKET_ESCROW or TRADE_ESCROW under its owner and changes hands by changing owner.
ALTER TABLE market_listings
    ADD COLUMN item_instance_id UUID REFERENCES item_instances(id),
    -- What the buyer sees: level, roll, enchants and durability, fixed because escrow freezes them.
    ADD COLUMN label TEXT,
    ADD CONSTRAINT market_listings_unique_shape CHECK (
        (item_instance_id IS NULL) = (label IS NULL)
        AND (item_instance_id IS NULL OR quantity_remaining <= 1)
    );

CREATE UNIQUE INDEX market_listings_one_active_per_item
    ON market_listings (item_instance_id) WHERE state = 'ACTIVE';

CREATE TABLE trade_offer_uniques (
    session_id UUID NOT NULL,
    player_id UUID NOT NULL,
    item_instance_id UUID NOT NULL REFERENCES item_instances(id),
    label TEXT NOT NULL,
    appraisal BIGINT NOT NULL CHECK (appraisal > 0),
    PRIMARY KEY (session_id, item_instance_id),
    FOREIGN KEY (session_id, player_id) REFERENCES trade_offers(session_id, player_id)
);
