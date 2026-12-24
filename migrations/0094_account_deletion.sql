BEGIN;

-- Personal-data deletion (Spec §2.4). Money and assets are burned, gameplay state goes, and records
-- that must stay (ledger, operations, enforcement) keep only a random stand-in for the Discord ID.
-- The caller has locked the player and refused open trades, running games, active freezes and a Clan
-- that still has other members.
CREATE FUNCTION graphite_delete_player(p_player UUID, p_operation UUID, p_identity BYTEA)
RETURNS TIMESTAMPTZ
LANGUAGE plpgsql
AS $$
DECLARE
    v_discord BIGINT;
    v_text TEXT;
    -- 2^62 and up: Discord does not reach these IDs before 2049, and nothing links one to its account.
    v_standin BIGINT := 4611686018427387904
        + (('x' || encode(substr(decode(replace(gen_random_uuid()::text, '-', ''), 'hex'), 9, 8), 'hex'))::bit(64)::bigint
           & 4611686018427387903);
    v_wallet BIGINT;
    v_bank BIGINT;
    v_ledger UUID := gen_random_uuid();
    v_clan UUID;
    v_table TEXT;
    v_until TIMESTAMPTZ;
BEGIN
    SELECT discord_user_id INTO STRICT v_discord FROM players WHERE id = p_player AND status <> 'DELETED' FOR UPDATE;
    v_text := v_discord::TEXT;

    SELECT wallet, bank INTO STRICT v_wallet, v_bank FROM player_balances WHERE player_id = p_player FOR UPDATE;
    IF v_wallet + v_bank > 0 THEN
        INSERT INTO ledger_transactions (id, operation_id, kind, provenance)
        VALUES (v_ledger, p_operation, 'ACCOUNT_DELETION', '{"reason": "account deletion"}');
        INSERT INTO ledger_postings (transaction_id, sequence, player_id, account_kind, amount)
        SELECT v_ledger, x.sequence, x.owner, x.account, x.amount
          FROM (VALUES (0::SMALLINT, p_player, 'WALLET', -v_wallet),
                       (1::SMALLINT, p_player, 'BANK', -v_bank),
                       (2::SMALLINT, NULL::UUID, 'SYSTEM', v_wallet + v_bank)) x(sequence, owner, account, amount)
         WHERE x.amount <> 0;
    END IF;
    UPDATE player_balances SET wallet = 0, bank = 0, liability = 0, updated_at = now() WHERE player_id = p_player;
    UPDATE player_progression SET account_xp = 0, activity_xp_points = 0, updated_at = now() WHERE player_id = p_player;

    UPDATE service_jobs SET state = 'CANCELLED', updated_at = now() WHERE player_id = p_player AND state = 'RUNNING';
    UPDATE market_listings SET state = 'CANCELLED', quantity_remaining = 0, closed_at = now()
     WHERE seller_id = p_player AND state = 'ACTIVE';
    UPDATE pending_asset_deliveries SET state = 'CANCELLED', resolved_at = now()
     WHERE player_id = p_player AND state = 'PENDING';

    SELECT clan_id INTO v_clan FROM clan_members WHERE player_id = p_player AND role = 'OWNER';
    IF v_clan IS NOT NULL THEN
        DELETE FROM clan_requests WHERE clan_id = v_clan;
        UPDATE clans SET disbanded_at = clock_timestamp() WHERE id = v_clan;
    END IF;

    -- A party that is still forming goes on without this member; a started one keeps its roster.
    UPDATE coop_contracts SET state = 'CLOSED' WHERE owner_id = p_player AND state = 'FORMING';
    DELETE FROM coop_members m USING coop_contracts c
     WHERE c.id = m.contract_id AND m.player_id = p_player AND c.state = 'FORMING';

    -- Gameplay and preference rows that nothing else refers to.
    FOREACH v_table IN ARRAY ARRAY[
        'equipment_slots', 'automation_trips', 'automation_challenges', 'automation_machines',
        'item_stacks', 'trash_entries', 'bank_lots', 'chat_xp_state', 'clan_cooldowns', 'clan_members',
        'clan_quest_votes', 'clan_requests', 'guild_players', 'hard_freeze_pauses', 'minigame_budgets',
        'minigame_daily_guessr', 'minigame_daily_hangman', 'minigame_daily_wordle', 'minigame_guessr_runs',
        'minigame_guessr_streaks', 'minigame_hangman_runs', 'minigame_math_runs', 'minigame_trivia_runs',
        'minigame_typing_runs', 'minigame_wordle_runs', 'notification_preferences', 'notifications',
        'player_active_fishing_baits', 'player_fishing_area_unlocks', 'player_manual_action_cooldowns',
        'player_mining_geological_pressure', 'player_quest_rerolls', 'player_quests', 'player_settings',
        'tos_acceptances'
    ] LOOP
        EXECUTE format('DELETE FROM %I WHERE player_id = $1', v_table) USING p_player;
    END LOOP;
    UPDATE item_instances SET location = 'DESTROYED' WHERE owner_player_id = p_player AND location <> 'DESTROYED';

    -- Records that stay: replace the Discord ID everywhere it is stored.
    DELETE FROM account_verifications WHERE discord_user_id = v_discord;
    DELETE FROM verification_challenges WHERE discord_user_id = v_discord;
    DELETE FROM minigame_truths_state t USING minigame_matches m, minigame_match_players p
     WHERE m.id = t.match_id AND p.match_id = m.id AND p.discord_user_id = v_discord
       AND m.state NOT IN ('LOBBY', 'ACTIVE');
    UPDATE minigame_werewolf w SET room = replace(w.room::TEXT, v_text, v_standin::TEXT)::JSONB
      FROM minigame_match_players p WHERE p.match_id = w.match_id AND p.discord_user_id = v_discord;
    UPDATE wordchain_chains SET actors = array_replace(actors, v_discord, v_standin),
           last_actor = CASE WHEN last_actor = v_discord THEN v_standin ELSE last_actor END
     WHERE v_discord = ANY (actors) OR last_actor = v_discord;
    FOR v_table, v_text IN
        SELECT x.t, x.c FROM (VALUES
            ('content_reports', 'author_discord'), ('content_reports', 'reporter_discord'),
            ('detector_findings', 'discord_user_id'), ('enforcement_appeals', 'discord_user_id'),
            ('enforcement_cases', 'discord_user_id'), ('enforcement_compensations', 'discord_user_id'),
            ('minigame_match_players', 'discord_user_id'), ('minigame_matches', 'owner_discord'),
            ('minigame_matches', 'winner_discord'), ('minigame_race_finishes', 'discord_user_id'),
            ('minigame_relay_segments', 'discord_user_id'), ('chat_xp_blocked_channels', 'blocked_by'),
            ('guild_settings', 'changed_by'), ('trivia_ambient_channels', 'configured_by'),
            ('wordchain_channels', 'configured_by')) x(t, c)
    LOOP
        EXECUTE format('UPDATE %I SET %I = $1 WHERE %I = $2', v_table, v_text, v_text) USING v_standin, v_discord;
    END LOOP;
    v_text := v_discord::TEXT;
    UPDATE operations
       SET actor_discord_user_id = CASE WHEN actor_discord_user_id = v_discord THEN v_standin ELSE actor_discord_user_id END,
           external_request_key = replace(external_request_key, v_text, v_standin::TEXT),
           result = CASE WHEN result::TEXT LIKE '%' || v_text || '%'
                         THEN replace(result::TEXT, v_text, v_standin::TEXT)::JSONB ELSE result END
     WHERE player_id = p_player OR actor_discord_user_id = v_discord;
    UPDATE outbox_events e SET payload = replace(e.payload::TEXT, v_text, v_standin::TEXT)::JSONB
      FROM operations o
     WHERE o.id = e.operation_id AND o.player_id = p_player AND e.payload::TEXT LIKE '%' || v_text || '%';
    -- Other people's inbox rows that name this account.
    UPDATE notifications SET params = replace(params::TEXT, v_text, v_standin::TEXT)::JSONB
     WHERE params::TEXT LIKE '%' || v_text || '%';

    UPDATE players SET status = 'DELETED', deleted_at = now(), discord_user_id = v_standin,
           leaderboard_hidden = TRUE, rebirth_count = 0, nether_unlocked_at = NULL
     WHERE id = p_player;
    INSERT INTO deletion_cooldowns (identity_hmac, expires_at) VALUES (p_identity, now() + INTERVAL '14 days')
    ON CONFLICT (identity_hmac) DO UPDATE SET expires_at = EXCLUDED.expires_at, created_at = now()
    RETURNING expires_at INTO v_until;
    RETURN v_until;
END
$$;

COMMIT;
