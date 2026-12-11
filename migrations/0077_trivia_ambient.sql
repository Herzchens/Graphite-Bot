BEGIN;

-- Channels with Ambient Open Trivia (Spec 93.10): a persisted, activity-gated scheduler.
CREATE TABLE trivia_ambient_channels (
    channel_id BIGINT PRIMARY KEY,
    guild_id BIGINT NOT NULL,
    lang TEXT NOT NULL CHECK (lang IN ('en', 'vi')),
    configured_by BIGINT NOT NULL,
    configured_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    activity_at TIMESTAMPTZ,
    next_due_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp() + interval '6 minutes',
    recent TEXT[] NOT NULL DEFAULT '{}'
);

-- At most one open question per channel.
CREATE TABLE trivia_ambient_questions (
    channel_id BIGINT PRIMARY KEY REFERENCES trivia_ambient_channels(channel_id) ON DELETE CASCADE,
    item_id TEXT NOT NULL,
    difficulty TEXT NOT NULL CHECK (difficulty IN ('EASY', 'NORMAL', 'HARD', 'EXPERT')),
    base_money BIGINT NOT NULL CHECK (base_money > 0),
    deadline TIMESTAMPTZ NOT NULL
);

-- Guild opportunity ceiling: 10 questions per rolling hour across all enabled channels.
CREATE TABLE trivia_ambient_asks (
    guild_id BIGINT NOT NULL,
    asked_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp()
);
CREATE INDEX trivia_ambient_asks_guild_idx ON trivia_ambient_asks (guild_id, asked_at);

ALTER TABLE minigame_budgets ADD COLUMN trivia_ambient_claim_at TIMESTAMPTZ;

COMMIT;
