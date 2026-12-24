BEGIN;

-- Voice Werewolf (Spec §93.19). A table binds one match to its game thread and voice room; one
-- server has at most one, because the bot can be in one voice room per server.
ALTER TABLE minigame_match_players ADD COLUMN ready BOOLEAN NOT NULL DEFAULT FALSE;
-- SYSTEM_PAUSED: the phase clock stops and private actions are refused.
ALTER TABLE minigame_werewolf ADD COLUMN paused_at TIMESTAMPTZ;

CREATE TABLE werewolf_tables (
    match_id UUID PRIMARY KEY REFERENCES minigame_matches(id) ON DELETE CASCADE,
    guild_id BIGINT NOT NULL UNIQUE,
    home_channel_id BIGINT NOT NULL,
    voice_channel_id BIGINT NOT NULL,
    -- The bot created the voice room and removes it afterwards.
    voice_temporary BOOLEAN NOT NULL,
    wolf_channel_id BIGINT,
    board_message_id BIGINT
);

-- People this bot server-muted. A row is written before the mute and removed after the unmute, so a
-- crash never leaves anyone muted for good.
CREATE TABLE werewolf_mutes (
    guild_id BIGINT NOT NULL,
    discord_user_id BIGINT NOT NULL,
    muted_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (guild_id, discord_user_id)
);

-- Day messages are deleted from Discord at night; this short-lived copy is evidence for reports.
CREATE TABLE werewolf_day_messages (
    message_id BIGINT PRIMARY KEY,
    match_id UUID NOT NULL REFERENCES minigame_matches(id) ON DELETE CASCADE,
    discord_user_id BIGINT NOT NULL,
    content TEXT NOT NULL,
    sent_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    removed BOOLEAN NOT NULL DEFAULT FALSE
);
CREATE INDEX werewolf_day_messages_match_idx ON werewolf_day_messages (match_id, sent_at);
CREATE INDEX werewolf_day_messages_sent_idx ON werewolf_day_messages (sent_at);

-- Moderators who unmuted someone during a game, as named by the audit log.
CREATE TABLE werewolf_interference (
    id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    guild_id BIGINT NOT NULL,
    discord_user_id BIGINT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX werewolf_interference_actor_idx ON werewolf_interference (discord_user_id, created_at);

CREATE TABLE werewolf_reports (
    id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    match_id UUID NOT NULL REFERENCES minigame_matches(id) ON DELETE CASCADE,
    guild_id BIGINT NOT NULL,
    reporter_discord BIGINT NOT NULL,
    category TEXT NOT NULL CHECK (category IN ('SPOILING', 'SECRET_ACCESS_ABUSE', 'VOICE_INTERFERENCE',
                                               'MODERATOR_ABUSE', 'HARASSMENT', 'OTHER')),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (match_id, reporter_discord, category)
);

-- Account deletion replaces players.discord_user_id; these tables follow it.
CREATE FUNCTION graphite_forget_werewolf_player() RETURNS TRIGGER
LANGUAGE plpgsql
AS $$
BEGIN
    DELETE FROM werewolf_day_messages WHERE discord_user_id = OLD.discord_user_id;
    UPDATE werewolf_interference SET discord_user_id = NEW.discord_user_id
     WHERE discord_user_id = OLD.discord_user_id;
    UPDATE werewolf_reports SET reporter_discord = NEW.discord_user_id
     WHERE reporter_discord = OLD.discord_user_id;
    RETURN NULL;
END
$$;
CREATE TRIGGER players_forget_werewolf AFTER UPDATE OF discord_user_id ON players
    FOR EACH ROW EXECUTE FUNCTION graphite_forget_werewolf_player();

COMMIT;
