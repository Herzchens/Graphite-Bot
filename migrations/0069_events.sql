BEGIN;

-- Operator-managed events (Spec 64): Global, Partner/Guild and System modifiers.
CREATE TABLE events (
    id BIGSERIAL PRIMARY KEY,
    name TEXT NOT NULL CHECK (length(name) BETWEEN 1 AND 80),
    scope TEXT NOT NULL CHECK (scope IN ('GLOBAL', 'PARTNER_GUILD', 'SYSTEM')),
    guild_id BIGINT,
    family TEXT NOT NULL CHECK (family IN ('ACTIVITY_EXP', 'ACTION_SPEED')),
    -- Relative bonus in basis points; the family cap is enforced by the service.
    value_bp INTEGER NOT NULL CHECK (value_bp > 0),
    stack_group TEXT NOT NULL,
    automation_allowed BOOLEAN NOT NULL DEFAULT FALSE,
    state TEXT NOT NULL DEFAULT 'DRAFT'
        CHECK (state IN ('DRAFT', 'SCHEDULED', 'ACTIVE', 'PAUSED', 'ENDED', 'CANCELLED')),
    version INTEGER NOT NULL DEFAULT 1,
    -- Usable duration; downtime and pauses never consume it.
    duration_secs BIGINT NOT NULL CHECK (duration_secs > 0),
    starts_at TIMESTAMPTZ,
    ends_at TIMESTAMPTZ,
    remaining_secs BIGINT CHECK (remaining_secs >= 0),
    compensated_secs BIGINT NOT NULL DEFAULT 0,
    created_by BIGINT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    activated_at TIMESTAMPTZ,
    ended_at TIMESTAMPTZ,
    CHECK ((scope = 'PARTNER_GUILD') = (guild_id IS NOT NULL)),
    CHECK (state <> 'SCHEDULED' OR starts_at IS NOT NULL),
    CHECK ((state = 'ACTIVE') = (ends_at IS NOT NULL)),
    CHECK ((state = 'PAUSED') = (remaining_secs IS NOT NULL))
);

CREATE INDEX events_live ON events (state, ends_at) WHERE state IN ('ACTIVE', 'SCHEDULED');

-- One row: the last moment any shard confirmed the service was up (downtime compensation).
CREATE TABLE event_clock (
    id BOOLEAN PRIMARY KEY DEFAULT TRUE CHECK (id),
    last_beat TIMESTAMPTZ NOT NULL
);
INSERT INTO event_clock (last_beat) VALUES (clock_timestamp());

COMMIT;
