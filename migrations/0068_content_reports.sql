BEGIN;

-- Human-reviewed reports of user-generated minigame content (Spec 93.15 "UGC moderation/reporting").
-- The reporter column is private: it is shown to operators only, never to the reported player or
-- the channel. `match_id` has no foreign key on purpose: the evidence outlives the match row.
CREATE TABLE content_reports (
    id BIGSERIAL PRIMARY KEY,
    source TEXT NOT NULL CHECK (source IN ('TWO_TRUTHS')),
    match_id UUID NOT NULL,
    round_seat INTEGER NOT NULL,
    guild_id BIGINT NOT NULL,
    channel_id BIGINT NOT NULL,
    author_discord BIGINT NOT NULL,
    reporter_discord BIGINT NOT NULL,
    reporter_role TEXT NOT NULL CHECK (reporter_role IN ('PARTICIPANT', 'SPECTATOR')),
    category TEXT NOT NULL
        CHECK (category IN ('HARASSMENT', 'OFFENSIVE', 'PRIVACY', 'SPAM', 'OTHER')),
    note TEXT NOT NULL DEFAULT '' CHECK (length(note) <= 300),
    evidence TEXT[] NOT NULL CHECK (cardinality(evidence) > 0),
    status TEXT NOT NULL DEFAULT 'OPEN' CHECK (status IN ('OPEN', 'ACTIONED', 'DISMISSED')),
    created_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    closed_at TIMESTAMPTZ,
    closed_by BIGINT,
    -- Appeal or legal hold: the evidence is kept past the 30-day retention.
    held BOOLEAN NOT NULL DEFAULT FALSE,
    retain_until TIMESTAMPTZ,
    CHECK ((status = 'OPEN') = (closed_at IS NULL)),
    CHECK ((status = 'OPEN') = (retain_until IS NULL)),
    -- One report per reporter per reported round.
    UNIQUE (reporter_discord, match_id, round_seat)
);

CREATE INDEX content_reports_open ON content_reports (created_at) WHERE status = 'OPEN';
CREATE INDEX content_reports_retention ON content_reports (retain_until)
    WHERE retain_until IS NOT NULL AND NOT held;
CREATE INDEX content_reports_reporter ON content_reports (reporter_discord, created_at);

COMMIT;
