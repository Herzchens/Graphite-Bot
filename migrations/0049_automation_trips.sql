BEGIN;

-- Auto Miner trips (spec section 43). The whole trip is resolved at Start and paid out at Collect.
CREATE TABLE automation_trips (
    player_id UUID NOT NULL REFERENCES players(id),
    machine TEXT NOT NULL CHECK (machine IN ('MINER', 'FISHER')),
    depth_index SMALLINT NOT NULL,
    ends_at TIMESTAMPTZ NOT NULL,
    drops JSONB NOT NULL,
    activity_xp BIGINT NOT NULL CHECK (activity_xp >= 0),
    PRIMARY KEY (player_id, machine)
);

-- Single-use, short-lived Discord-native Start challenge (spec section 73).
CREATE TABLE automation_challenges (
    player_id UUID PRIMARY KEY REFERENCES players(id),
    depth_index SMALLINT NOT NULL,
    answer INTEGER NOT NULL,
    expires_at TIMESTAMPTZ NOT NULL
);

COMMIT;
