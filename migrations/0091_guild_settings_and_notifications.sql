BEGIN;

-- The announcement switch of a server beside its text prefix (migration 0001, unused until now), and
-- the channels its Minigames are limited to (no row: every channel).
ALTER TABLE guild_settings
    ADD COLUMN level_messages BOOLEAN NOT NULL DEFAULT TRUE,
    ADD COLUMN changed_by BIGINT,
    ADD CONSTRAINT guild_settings_prefix_shape
        CHECK (char_length(text_prefix) BETWEEN 1 AND 5 AND text_prefix !~ '[[:space:]]');

CREATE TABLE guild_minigame_channels (
    channel_id BIGINT PRIMARY KEY,
    guild_id BIGINT NOT NULL
);

CREATE INDEX guild_minigame_channels_by_guild ON guild_minigame_channels (guild_id);

-- Who has used the bot in which server, for server leaderboards.
CREATE TABLE guild_players (
    guild_id BIGINT NOT NULL,
    player_id UUID NOT NULL REFERENCES players(id),
    seen_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (guild_id, player_id)
);

-- The profile sections other people may see. Money and Activity EXP are private by default (Spec 67).
ALTER TABLE player_settings
    ADD COLUMN public_fields TEXT[] NOT NULL
        DEFAULT '{LEVEL,STATS,ACHIEVEMENTS,EQUIPMENT,NET_WORTH,CLAN}'
        CHECK (public_fields <@ '{LEVEL,STATS,ACHIEVEMENTS,EQUIPMENT,NET_WORTH,CLAN,BALANCE,ACTIVITY}'::TEXT[]);

-- No row: INBOX, except SECURITY and SYSTEM, which are also sent by DM.
CREATE TABLE notification_preferences (
    player_id UUID NOT NULL REFERENCES players(id),
    category TEXT NOT NULL,
    mode TEXT NOT NULL CHECK (mode IN ('OFF', 'INBOX', 'DM', 'CHANNEL', 'BOTH')),
    channel_id BIGINT,
    PRIMARY KEY (player_id, category),
    CHECK (mode <> 'OFF' OR category NOT IN ('SECURITY', 'SYSTEM')),
    CHECK ((mode IN ('CHANNEL', 'BOTH')) = (channel_id IS NOT NULL))
);

-- The text is rendered when it is read or sent, so only its kind and values are stored.
CREATE TABLE notifications (
    id BIGSERIAL PRIMARY KEY,
    player_id UUID NOT NULL REFERENCES players(id),
    category TEXT NOT NULL CHECK (category IN (
        'QUEST', 'MARKET', 'TRADE', 'CLAN', 'AUTOMATION', 'PROCESSING', 'EVENT', 'ECONOMY',
        'ACHIEVEMENT', 'SECURITY', 'SYSTEM'
    )),
    kind TEXT NOT NULL,
    params JSONB NOT NULL DEFAULT '{}'::jsonb,
    -- How many events this row stands for, and their total amount.
    events BIGINT NOT NULL DEFAULT 1,
    amount BIGINT NOT NULL DEFAULT 0,
    -- The event behind the row, so finding it twice reports it once.
    event_key TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    delivered_at TIMESTAMPTZ,
    read_at TIMESTAMPTZ,
    UNIQUE (player_id, event_key)
);

CREATE INDEX notifications_inbox ON notifications (player_id, id DESC);
CREATE INDEX notifications_undelivered ON notifications (created_at) WHERE delivered_at IS NULL;

-- p_group joins the event to an unread row of the same kind that was not sent yet.
CREATE FUNCTION graphite_notify(
    p_player UUID, p_category TEXT, p_kind TEXT, p_key TEXT,
    p_params JSONB DEFAULT '{}'::jsonb, p_amount BIGINT DEFAULT 0, p_group BOOLEAN DEFAULT FALSE
) RETURNS VOID
LANGUAGE plpgsql
AS $$
BEGIN
    IF EXISTS (SELECT 1 FROM notification_preferences
                WHERE player_id = p_player AND category = p_category AND mode = 'OFF') THEN
        RETURN;
    END IF;
    IF p_group THEN
        UPDATE notifications SET events = events + 1, amount = amount + p_amount
         WHERE id = (SELECT id FROM notifications
                      WHERE player_id = p_player AND kind = p_kind
                        AND read_at IS NULL AND delivered_at IS NULL
                      ORDER BY id DESC LIMIT 1);
        IF FOUND THEN
            RETURN;
        END IF;
    END IF;
    INSERT INTO notifications (player_id, category, kind, event_key, params, amount)
    VALUES (p_player, p_category, p_kind, p_key, p_params, p_amount)
    ON CONFLICT (player_id, event_key) DO NOTHING;
END;
$$;

CREATE FUNCTION graphite_notify_market() RETURNS TRIGGER
LANGUAGE plpgsql
AS $$
BEGIN
    IF NEW.state = 'RETURNED' AND OLD.state = 'ACTIVE' THEN
        PERFORM graphite_notify(NEW.seller_id, 'MARKET', 'LISTING_RETURNED', 'listing:' || NEW.number,
            jsonb_build_object('listing', NEW.number, 'item', NEW.definition_key));
    ELSIF NEW.state IN ('ACTIVE', 'SOLD') AND NEW.quantity_remaining < OLD.quantity_remaining THEN
        PERFORM graphite_notify(NEW.seller_id, 'MARKET', 'ITEMS_SOLD',
            'sale:' || NEW.number || ':' || NEW.quantity_remaining,
            jsonb_build_object('item', NEW.definition_key),
            (OLD.quantity_remaining - NEW.quantity_remaining) * NEW.unit_price, TRUE);
    END IF;
    RETURN NULL;
END;
$$;

CREATE TRIGGER market_listings_notify AFTER UPDATE ON market_listings
    FOR EACH ROW EXECUTE FUNCTION graphite_notify_market();

CREATE FUNCTION graphite_notify_trade() RETURNS TRIGGER
LANGUAGE plpgsql
AS $$
BEGIN
    PERFORM graphite_notify(NEW.partner_id, 'TRADE', 'TRADE_OPENED', 'trade:' || NEW.id,
        jsonb_build_object('user', (SELECT discord_user_id::TEXT FROM players WHERE id = NEW.initiator_id)));
    RETURN NULL;
END;
$$;

CREATE TRIGGER trade_sessions_notify AFTER INSERT ON trade_sessions
    FOR EACH ROW EXECUTE FUNCTION graphite_notify_trade();

CREATE FUNCTION graphite_notify_payment() RETURNS TRIGGER
LANGUAGE plpgsql
AS $$
BEGIN
    PERFORM graphite_notify((NEW.payload->>'recipient_id')::UUID, 'ECONOMY', 'MONEY_RECEIVED',
        'pay:' || NEW.operation_id,
        jsonb_build_object('user', (SELECT discord_user_id::TEXT FROM players
                                     WHERE id = (NEW.payload->>'sender_id')::UUID)),
        (NEW.payload->>'amount')::BIGINT);
    RETURN NULL;
END;
$$;

CREATE TRIGGER outbox_events_notify_payment AFTER INSERT ON outbox_events
    FOR EACH ROW WHEN (NEW.topic = 'pay.transfer.committed')
    EXECUTE FUNCTION graphite_notify_payment();

CREATE FUNCTION graphite_notify_lottery() RETURNS TRIGGER
LANGUAGE plpgsql
AS $$
BEGIN
    PERFORM graphite_notify(player_id, 'ECONOMY', 'LOTTERY_WON', 'lottery:' || NEW.round_no,
        jsonb_build_object('round', NEW.round_no))
       FROM lottery_tickets
      WHERE round_no = NEW.round_no AND slot = NEW.winning_slot AND player_id IS NOT NULL;
    RETURN NULL;
END;
$$;

CREATE TRIGGER lottery_rounds_notify AFTER UPDATE ON lottery_rounds
    FOR EACH ROW WHEN (OLD.state = 'OPEN' AND NEW.state = 'SETTLED')
    EXECUTE FUNCTION graphite_notify_lottery();

-- Sanctions, releases, verdicts and appeal decisions always reach the player. The reason is part of
-- the case, which only shows it after a GUILTY verdict.
CREATE FUNCTION graphite_notify_case() RETURNS TRIGGER
LANGUAGE plpgsql
AS $$
DECLARE
    target UUID := (SELECT id FROM players WHERE discord_user_id = NEW.discord_user_id);
    what TEXT;
BEGIN
    IF NEW.released_at IS NOT NULL AND OLD.released_at IS NULL THEN
        what := 'CASE_RELEASED';
    ELSIF NEW.verdict <> OLD.verdict THEN
        what := 'CASE_VERDICT';
    ELSIF NEW.level <> OLD.level AND NEW.level NOT IN ('VERIFY_REQUIRED', 'TEMP_THROTTLE') THEN
        what := 'CASE_RESTRICTION';
    END IF;
    IF target IS NOT NULL AND what IS NOT NULL THEN
        PERFORM graphite_notify(target, 'SECURITY', what,
            concat_ws(':', 'case', NEW.case_no, what, NEW.level, NEW.verdict),
            jsonb_build_object('case', NEW.case_no, 'verdict', NEW.verdict));
    END IF;
    RETURN NULL;
END;
$$;

CREATE TRIGGER enforcement_cases_notify AFTER UPDATE ON enforcement_cases
    FOR EACH ROW EXECUTE FUNCTION graphite_notify_case();

CREATE FUNCTION graphite_notify_appeal() RETURNS TRIGGER
LANGUAGE plpgsql
AS $$
BEGIN
    PERFORM graphite_notify(id, 'SECURITY', 'APPEAL_DECIDED', 'appeal:' || NEW.id,
        jsonb_build_object('case', NEW.case_no, 'state', NEW.state))
       FROM players WHERE discord_user_id = NEW.discord_user_id;
    RETURN NULL;
END;
$$;

CREATE TRIGGER enforcement_appeals_notify AFTER UPDATE ON enforcement_appeals
    FOR EACH ROW WHEN (OLD.state = 'OPEN' AND NEW.state <> 'OPEN')
    EXECUTE FUNCTION graphite_notify_appeal();

COMMIT;
