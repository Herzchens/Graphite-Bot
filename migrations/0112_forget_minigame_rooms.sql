-- Account deletion replaces players.discord_user_id; the room tables added after it follow it too.
-- Invitations, bans, spectator seats and queue places mean nothing without the account.
CREATE FUNCTION graphite_forget_minigame_rooms() RETURNS TRIGGER
LANGUAGE plpgsql
AS $$
BEGIN
    DELETE FROM minigame_match_guests WHERE discord_user_id = OLD.discord_user_id;
    DELETE FROM minigame_match_spectators WHERE discord_user_id = OLD.discord_user_id;
    DELETE FROM minigame_match_queue WHERE discord_user_id = OLD.discord_user_id;
    RETURN NULL;
END
$$;
CREATE TRIGGER players_forget_minigame_rooms AFTER UPDATE OF discord_user_id ON players
    FOR EACH ROW EXECUTE FUNCTION graphite_forget_minigame_rooms();
