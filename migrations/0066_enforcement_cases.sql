BEGIN;

-- Operator enforcement cases (Spec Part XVII). Scope is a RiskDimension that can gate; level follows
-- the ladder in integrity_policy::EnforcementLevel (a case starts at VERIFY_REQUIRED and climbs one
-- rung at a time through validate_escalation).
CREATE TABLE enforcement_cases (
    case_no BIGSERIAL PRIMARY KEY,
    discord_user_id BIGINT NOT NULL,
    scope TEXT NOT NULL CHECK (scope IN ('AUTOMATION', 'CHAT', 'ECONOMY', 'EXPLOIT', 'ACCOUNT')),
    level TEXT NOT NULL DEFAULT 'VERIFY_REQUIRED' CHECK (level IN (
        'VERIFY_REQUIRED', 'TEMP_THROTTLE', 'SCOPE_RESTRICTION', 'SOFT_FREEZE',
        'HARD_FREEZE_REVIEW', 'CONFIRMED_SANCTION', 'FULL_SUSPENSION_OR_BAN')),
    verdict TEXT NOT NULL DEFAULT 'UNDER_REVIEW'
        CHECK (verdict IN ('UNDER_REVIEW', 'GUILTY', 'NOT_GUILTY')),
    reason TEXT NOT NULL CHECK (length(reason) BETWEEN 1 AND 500),
    opened_by BIGINT NOT NULL,
    opened_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    verdict_by BIGINT,
    released_by BIGINT,
    released_at TIMESTAMPTZ,
    CHECK ((released_at IS NULL) = (released_by IS NULL))
);

CREATE INDEX enforcement_cases_active_freeze
    ON enforcement_cases (discord_user_id)
    WHERE released_at IS NULL
      AND level IN ('SOFT_FREEZE', 'HARD_FREEZE_REVIEW', 'CONFIRMED_SANCTION',
                    'FULL_SUSPENSION_OR_BAN');

COMMIT;
