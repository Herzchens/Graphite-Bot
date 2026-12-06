BEGIN;

CREATE TABLE player_manual_action_cooldowns (
    player_id UUID NOT NULL REFERENCES players(id),
    action TEXT NOT NULL CHECK (action IN ('FISH', 'MINE')),
    ready_at TIMESTAMPTZ NOT NULL,
    armed_by_operation_id UUID NOT NULL REFERENCES operations(id),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (player_id, action)
);

COMMIT;
