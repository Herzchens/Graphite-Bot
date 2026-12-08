BEGIN;

-- Old Tag and name stay reserved after a rename; the latest row also drives the rename cooldown.
CREATE TABLE clan_name_reservations (
    clan_id UUID NOT NULL REFERENCES clans(id),
    tag TEXT NOT NULL,
    name TEXT NOT NULL,
    renamed_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX clan_name_reservations_clan_idx ON clan_name_reservations (clan_id, renamed_at);

COMMIT;
