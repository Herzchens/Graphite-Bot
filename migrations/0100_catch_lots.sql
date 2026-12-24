-- Junk and treasure from manual casts stay in the Catch Bag as whole lots (Spec fishing §21): they
-- take up weight, are lost whole on true death, and leave only for the Item Bag.
CREATE TABLE catch_lots (
    id UUID PRIMARY KEY,
    player_id UUID NOT NULL REFERENCES players(id),
    operation_id UUID NOT NULL REFERENCES operations(id),
    mutation_key TEXT NOT NULL,
    definition_key TEXT NOT NULL,
    definition_version INTEGER NOT NULL,
    quantity BIGINT NOT NULL CHECK (quantity > 0),
    weight_grams BIGINT NOT NULL CHECK (weight_grams > 0),
    location TEXT NOT NULL DEFAULT 'CATCH_BAG' CHECK (location IN ('CATCH_BAG', 'EXTRACTED', 'DESTROYED')),
    created_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    UNIQUE (operation_id, mutation_key),
    FOREIGN KEY (definition_key, definition_version) REFERENCES item_definition_versions (key, version)
);
CREATE INDEX catch_lots_bag_idx ON catch_lots (player_id, created_at, id) WHERE location = 'CATCH_BAG';

CREATE FUNCTION graphite_drop_catch_lots() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    UPDATE catch_lots SET location = 'DESTROYED' WHERE player_id = NEW.id AND location = 'CATCH_BAG';
    RETURN NULL;
END $$;
CREATE TRIGGER players_drop_catch_lots AFTER UPDATE OF status ON players
    FOR EACH ROW WHEN (NEW.status = 'DELETED' AND OLD.status <> 'DELETED')
    EXECUTE FUNCTION graphite_drop_catch_lots();
