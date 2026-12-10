BEGIN;

-- Shared multiplayer match container (Spec §93.3), first used by Bomb Party.
CREATE TABLE minigame_matches (
    id UUID PRIMARY KEY,
    game TEXT NOT NULL CHECK (game IN ('BOMB_PARTY')),
    guild_id BIGINT NOT NULL,
    channel_id BIGINT NOT NULL,
    language TEXT NOT NULL CHECK (language IN ('EN', 'VI')),
    owner_discord BIGINT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('LOBBY', 'ACTIVE', 'SETTLED', 'CANCELLED', 'EXPIRED')),
    created_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    lobby_expires_at TIMESTAMPTZ NOT NULL,
    ended_at TIMESTAMPTZ,
    winner_discord BIGINT,
    last_message_id BIGINT NOT NULL DEFAULT 0
);

-- One open (lobby or active) match per channel.
CREATE UNIQUE INDEX minigame_matches_open_channel
    ON minigame_matches (channel_id) WHERE state IN ('LOBBY', 'ACTIVE');

CREATE TABLE minigame_match_players (
    match_id UUID NOT NULL REFERENCES minigame_matches(id) ON DELETE CASCADE,
    discord_user_id BIGINT NOT NULL,
    seat INTEGER NOT NULL DEFAULT 0 CHECK (seat >= 0),
    lives INTEGER NOT NULL DEFAULT 3 CHECK (lives BETWEEN 0 AND 4),
    alive BOOLEAN NOT NULL DEFAULT TRUE,
    alphabet_mask BIGINT NOT NULL DEFAULT 0,
    PRIMARY KEY (match_id, discord_user_id)
);

-- A player may actively take part in only one multiplayer match at a time.
CREATE TABLE minigame_player_leases (
    discord_user_id BIGINT PRIMARY KEY,
    match_id UUID NOT NULL REFERENCES minigame_matches(id) ON DELETE CASCADE
);

CREATE TABLE minigame_bomb_state (
    match_id UUID PRIMARY KEY REFERENCES minigame_matches(id) ON DELETE CASCADE,
    current_seat INTEGER NOT NULL,
    prompt TEXT NOT NULL,
    prompt_age INTEGER NOT NULL DEFAULT 0 CHECK (prompt_age >= 0),
    used TEXT[] NOT NULL DEFAULT '{}',
    bomb_deadline TIMESTAMPTZ NOT NULL
);

COMMIT;
