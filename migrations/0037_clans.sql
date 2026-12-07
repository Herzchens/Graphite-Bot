BEGIN;

-- Graphite Clan membership (spec §59). A player belongs to at most one clan.
CREATE TABLE clans (
    id UUID PRIMARY KEY,
    tag TEXT NOT NULL,
    name TEXT NOT NULL,
    join_mode TEXT NOT NULL DEFAULT 'APPLICATION'
        CHECK (join_mode IN ('OPEN', 'APPLICATION', 'INVITE_ONLY')),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    disbanded_at TIMESTAMPTZ
);

CREATE UNIQUE INDEX clans_active_tag_idx ON clans (lower(tag)) WHERE disbanded_at IS NULL;
CREATE UNIQUE INDEX clans_active_name_idx ON clans (lower(name)) WHERE disbanded_at IS NULL;

CREATE TABLE clan_members (
    player_id UUID PRIMARY KEY REFERENCES players(id),
    clan_id UUID NOT NULL REFERENCES clans(id),
    role TEXT NOT NULL CHECK (role IN ('OWNER', 'OFFICER', 'MEMBER')),
    joined_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX clan_members_clan_idx ON clan_members (clan_id);
CREATE UNIQUE INDEX clan_members_one_owner_idx ON clan_members (clan_id) WHERE role = 'OWNER';

CREATE TABLE clan_requests (
    clan_id UUID NOT NULL REFERENCES clans(id),
    player_id UUID NOT NULL REFERENCES players(id),
    kind TEXT NOT NULL CHECK (kind IN ('INVITE', 'APPLICATION')),
    PRIMARY KEY (clan_id, player_id)
);

CREATE TABLE clan_cooldowns (
    player_id UUID PRIMARY KEY REFERENCES players(id),
    until TIMESTAMPTZ NOT NULL
);

COMMIT;
