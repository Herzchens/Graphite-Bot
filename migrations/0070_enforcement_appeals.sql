BEGIN;

-- Temporary restrictions (15m/1h/24h) and confirmed sanctions (1/7/30 days) expire; a NULL
-- expiry is open-ended (permanent, or a sanction whose duration an operator has not set yet).
ALTER TABLE enforcement_cases
    ADD COLUMN expires_at TIMESTAMPTZ,
    ADD COLUMN verdict_at TIMESTAMPTZ;

-- One appeal per case, within 30 days of a GUILTY verdict.
CREATE TABLE enforcement_appeals (
    id BIGSERIAL PRIMARY KEY,
    case_no BIGINT NOT NULL UNIQUE REFERENCES enforcement_cases(case_no),
    discord_user_id BIGINT NOT NULL,
    statement TEXT NOT NULL CHECK (length(statement) BETWEEN 1 AND 500),
    state TEXT NOT NULL DEFAULT 'OPEN' CHECK (state IN ('OPEN', 'UPHELD', 'OVERTURNED')),
    created_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    resolved_by BIGINT,
    resolved_at TIMESTAMPTZ,
    CHECK ((state = 'OPEN') = (resolved_at IS NULL))
);

-- A false positive (NOT_GUILTY verdict or an overturned appeal) records the restricted time so
-- benefits can be corrected; `applied` flips when an operator has corrected them.
CREATE TABLE enforcement_compensations (
    id BIGSERIAL PRIMARY KEY,
    case_no BIGINT NOT NULL UNIQUE REFERENCES enforcement_cases(case_no),
    discord_user_id BIGINT NOT NULL,
    restricted_secs BIGINT NOT NULL CHECK (restricted_secs >= 0),
    reason TEXT NOT NULL CHECK (reason IN ('NOT_GUILTY', 'APPEAL_OVERTURNED')),
    applied BOOLEAN NOT NULL DEFAULT FALSE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp()
);

COMMIT;
