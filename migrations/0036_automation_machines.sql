BEGIN;

-- Permanent per-account Auto Miner / Auto Fisher entities (spec §43). `levels` maps track code to
-- level; absent tracks are level 0.
CREATE TABLE automation_machines (
    player_id UUID NOT NULL REFERENCES players(id),
    machine TEXT NOT NULL CHECK (machine IN ('MINER', 'FISHER')),
    levels JSONB NOT NULL DEFAULT '{}'::jsonb CHECK (jsonb_typeof(levels) = 'object'),
    unlocked_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (player_id, machine)
);

COMMIT;
