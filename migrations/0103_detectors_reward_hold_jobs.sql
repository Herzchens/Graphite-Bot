BEGIN;

-- More detectors. Like the earlier ones they start in DRAFT.
INSERT INTO detector_rules (code, dimension) VALUES
    ('CHAT_REPETITION', 'CHAT'),
    ('ROUND_THE_CLOCK', 'AUTOMATION'),
    ('CIRCULAR_TRANSFER', 'ECONOMY'),
    ('LEDGER_ANOMALY', 'EXPLOIT'),
    ('MINIGAME_ANSWER_TIMING', 'AUTOMATION');

CREATE INDEX operations_kind_created_idx ON operations (kind, created_at);
CREATE INDEX player_pay_transfers_created_idx ON player_pay_transfers (created_at);
CREATE INDEX ledger_transactions_created_idx ON ledger_transactions (created_at);
CREATE INDEX player_balances_updated_idx ON player_balances (updated_at);

-- Minigame rewards of an account under review: paid once on release, or voided.
CREATE TABLE minigame_held_rewards (
    id UUID PRIMARY KEY,
    operation_id UUID NOT NULL UNIQUE REFERENCES operations(id),
    player_id UUID NOT NULL REFERENCES players(id),
    money BIGINT NOT NULL CHECK (money >= 0),
    activity_xp BIGINT NOT NULL CHECK (activity_xp >= 0),
    account_xp BIGINT NOT NULL CHECK (account_xp >= 0),
    provenance JSONB NOT NULL,
    state TEXT NOT NULL DEFAULT 'HELD' CHECK (state IN ('HELD', 'RELEASED', 'VOIDED')),
    created_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    resolved_at TIMESTAMPTZ,
    CHECK ((state = 'HELD') = (resolved_at IS NULL))
);

CREATE INDEX minigame_held_rewards_open_idx ON minigame_held_rewards (created_at) WHERE state = 'HELD';

-- Events may also speed up service jobs.
ALTER TABLE events DROP CONSTRAINT events_family_check;
ALTER TABLE events ADD CONSTRAINT events_family_check
    CHECK (family IN ('ACTIVITY_EXP', 'ACTION_SPEED', 'PROCESSING_SPEED'));

-- A Smelting job keeps the modifiers in force when it was started.
ALTER TABLE smelt_jobs
    ADD COLUMN unit_millis BIGINT NOT NULL DEFAULT 20000 CHECK (unit_millis > 0),
    ADD COLUMN aexp_bonus_bp INTEGER NOT NULL DEFAULT 0 CHECK (aexp_bonus_bp >= 0);

-- Audit trail of the partner chat XP modifier.
CREATE TABLE partner_xp_changes (
    id BIGSERIAL PRIMARY KEY,
    guild_id BIGINT NOT NULL,
    old_bps INTEGER NOT NULL,
    new_bps INTEGER NOT NULL,
    changed_by BIGINT NOT NULL,
    changed_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp()
);

COMMIT;
