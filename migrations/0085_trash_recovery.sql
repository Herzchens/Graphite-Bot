BEGIN;

-- Discarded items stay recoverable for 24 hours, then are gone (owner decision).
CREATE TABLE trash_entries (
    entry_no BIGSERIAL PRIMARY KEY,
    player_id UUID NOT NULL REFERENCES players(id),
    discard_operation_id UUID NOT NULL UNIQUE REFERENCES operations(id),
    restore_operation_id UUID REFERENCES operations(id),
    item_instance_id UUID REFERENCES item_instances(id),
    definition_key TEXT NOT NULL,
    definition_version INTEGER NOT NULL,
    quantity BIGINT NOT NULL CHECK (quantity > 0),
    state TEXT NOT NULL DEFAULT 'TRASHED' CHECK (state IN ('TRASHED', 'RESTORED', 'EXPIRED')),
    discarded_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    expires_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp() + INTERVAL '24 hours',
    FOREIGN KEY (definition_key, definition_version)
        REFERENCES item_definition_versions(key, version),
    CHECK (item_instance_id IS NULL OR quantity = 1),
    CHECK ((state = 'RESTORED') = (restore_operation_id IS NOT NULL))
);

CREATE INDEX trash_entries_open_by_player ON trash_entries (player_id, entry_no)
    WHERE state = 'TRASHED';
CREATE INDEX trash_entries_open_by_expiry ON trash_entries (expires_at) WHERE state = 'TRASHED';

COMMIT;
