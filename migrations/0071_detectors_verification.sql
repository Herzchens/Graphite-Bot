BEGIN;

-- Rule-based detectors with the §75 lifecycle. Findings are explainable signals, never guilt.
CREATE TABLE detector_rules (
    code TEXT PRIMARY KEY,
    dimension TEXT NOT NULL CHECK (dimension IN ('AUTOMATION', 'CHAT', 'ECONOMY', 'EXPLOIT', 'ACCOUNT')),
    stage TEXT NOT NULL DEFAULT 'DRAFT'
        CHECK (stage IN ('DRAFT', 'SHADOW', 'MEASURE', 'LIMITED_ENFORCEMENT', 'ACTIVE')),
    version INTEGER NOT NULL DEFAULT 1,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp()
);
INSERT INTO detector_rules (code, dimension) VALUES ('AUTOMATION_INTERVAL', 'AUTOMATION');

CREATE TABLE detector_findings (
    id BIGSERIAL PRIMARY KEY,
    code TEXT NOT NULL REFERENCES detector_rules(code),
    rule_version INTEGER NOT NULL,
    stage TEXT NOT NULL,
    discord_user_id BIGINT NOT NULL,
    signal TEXT NOT NULL,
    explanation TEXT NOT NULL,
    observed JSONB NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp()
);
CREATE INDEX detector_findings_user ON detector_findings (discord_user_id, created_at DESC);

-- Verification challenges. DISCORD is the low-friction text tier; WEB is the strong tier whose
-- token binds user, challenge id, scope, issue time and nonce, single-use and short-lived (§73).
CREATE TABLE verification_challenges (
    id UUID PRIMARY KEY,
    discord_user_id BIGINT NOT NULL,
    tier TEXT NOT NULL CHECK (tier IN ('DISCORD', 'WEB')),
    scope TEXT NOT NULL,
    nonce TEXT NOT NULL,
    prompt TEXT NOT NULL DEFAULT '',
    expected TEXT NOT NULL DEFAULT '',
    attempts INTEGER NOT NULL DEFAULT 0,
    state TEXT NOT NULL DEFAULT 'PENDING' CHECK (state IN ('PENDING', 'PASSED', 'FAILED', 'EXPIRED')),
    created_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp()
);
CREATE INDEX verification_challenges_user ON verification_challenges (discord_user_id, created_at DESC);

-- Passing a challenge satisfies VERIFY_REQUIRED for the scope until `verified_until`.
CREATE TABLE account_verifications (
    discord_user_id BIGINT NOT NULL,
    scope TEXT NOT NULL,
    verified_until TIMESTAMPTZ NOT NULL,
    PRIMARY KEY (discord_user_id, scope)
);

COMMIT;
