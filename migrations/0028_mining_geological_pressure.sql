BEGIN;

-- Per account x geological zone (Mining depth) pressure, shared by Manual Mine and Auto Miner.
-- pressure_scaled is a fixed-point value over 10^12 (1.0 == 1_000_000_000_000); recovery is
-- applied lazily from last_recovered_at, never reset at midnight.
CREATE TABLE player_mining_geological_pressure (
    player_id UUID NOT NULL REFERENCES players(id),
    depth_index SMALLINT NOT NULL CHECK (depth_index BETWEEN 0 AND 15),
    pressure_scaled BIGINT NOT NULL DEFAULT 0 CHECK (pressure_scaled BETWEEN 0 AND 1000000000000),
    last_recovered_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (player_id, depth_index)
);

COMMIT;
