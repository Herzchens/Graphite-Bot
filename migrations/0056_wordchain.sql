BEGIN;

-- Dedicated WordChain channels (Spec §93.11). One live chain per channel.
CREATE TABLE wordchain_channels (
    channel_id BIGINT PRIMARY KEY,
    guild_id BIGINT NOT NULL,
    language TEXT NOT NULL CHECK (language IN ('EN', 'VI')),
    configured_by BIGINT NOT NULL,
    configured_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE wordchain_chains (
    channel_id BIGINT PRIMARY KEY REFERENCES wordchain_channels(channel_id) ON DELETE CASCADE,
    last_word TEXT NOT NULL,
    last_actor BIGINT,
    used TEXT[] NOT NULL,
    moves INTEGER NOT NULL DEFAULT 0 CHECK (moves >= 0),
    actors BIGINT[] NOT NULL DEFAULT '{}',
    last_message_id BIGINT NOT NULL DEFAULT 0
);

-- All profitable channels of one language in a guild share this bucket: 20,000 capacity and
-- 120,000/hour refill, held in thousandths of Money.
CREATE TABLE wordchain_guild_buckets (
    guild_id BIGINT NOT NULL,
    language TEXT NOT NULL CHECK (language IN ('EN', 'VI')),
    money_millis BIGINT NOT NULL DEFAULT 20000000 CHECK (money_millis >= 0),
    refilled_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (guild_id, language)
);

ALTER TABLE minigame_budgets
    ADD COLUMN wordchain_paid_at TIMESTAMPTZ,
    ADD COLUMN wordchain_finisher_at TIMESTAMPTZ;

COMMIT;
