//! Server settings, profile privacy, notifications and Net Worth against PostgreSQL.

use graphite_services::{
    GuildSettingsChange, GuildSettingsError, NotificationError, NotificationMode, PrivacyChange,
    change_guild_settings_v1, change_privacy_v1, collect_ready_notifications_v1,
    estimated_net_worth_v1, guild_settings_v1, load_account_leaderboard, public_profile_fields_v1,
    read_notifications_v1, record_guild_player_v1, set_notification_mode_v1,
    take_notification_deliveries_v1,
};
use graphite_store::{PgStore, TosDocument};
use uuid::Uuid;

fn snowflake() -> u64 {
    let uuid = Uuid::now_v7();
    (u64::from_be_bytes(uuid.as_bytes()[8..16].try_into().unwrap()) % 8_000_000_000_000_000_000)
        .max(1)
}

async fn notify(
    store: &PgStore,
    player: Uuid,
    category: &str,
    key: &str,
    amount: i64,
    group: bool,
) {
    sqlx::query("SELECT graphite_notify($1, $2, 'ITEMS_SOLD', $3, '{}'::jsonb, $4, $5)")
        .bind(player)
        .bind(category)
        .bind(key)
        .bind(amount)
        .bind(group)
        .execute(store.pool())
        .await
        .unwrap();
}

#[tokio::test]
async fn server_settings_change_one_at_a_time_and_stay_in_their_server() {
    let Some(store) = test_store().await else {
        return;
    };
    let pool = store.pool();
    let (guild, other) = (snowflake(), snowflake());
    let (first, second) = (snowflake(), snowflake());
    let change = async |guild, change| change_guild_settings_v1(pool, guild, 1, &change).await;

    let fresh = guild_settings_v1(pool, guild).await.unwrap();
    assert_eq!(fresh.prefix, None);
    assert!(fresh.level_messages && fresh.allows_games_in(first));

    change(guild, GuildSettingsChange::Prefix(Some("đ!".to_owned())))
        .await
        .unwrap();
    change(guild, GuildSettingsChange::LevelMessages(false))
        .await
        .unwrap();
    let settings = change(
        guild,
        GuildSettingsChange::GameChannel {
            channel: first,
            allowed: true,
        },
    )
    .await
    .unwrap();
    assert_eq!(settings.prefix.as_deref(), Some("đ!"));
    assert!(!settings.level_messages);
    assert!(settings.allows_games_in(first) && !settings.allows_games_in(second));

    // Another server cannot take the channel out, and keeps its own defaults.
    change(
        other,
        GuildSettingsChange::GameChannel {
            channel: first,
            allowed: false,
        },
    )
    .await
    .unwrap();
    assert_eq!(guild_settings_v1(pool, guild).await.unwrap(), settings);
    assert!(guild_settings_v1(pool, other).await.unwrap().level_messages);

    let refused = change(guild, GuildSettingsChange::Prefix(Some("/".to_owned()))).await;
    assert!(matches!(refused, Err(GuildSettingsError::InvalidPrefix)));
    let open = change(guild, GuildSettingsChange::GamesEverywhere)
        .await
        .unwrap();
    assert!(open.allows_games_in(second));
}

#[tokio::test]
async fn the_server_leaderboard_lists_only_people_seen_there() {
    let Some(store) = test_store().await else {
        return;
    };
    let guild = snowflake();
    let (member, _) = register(&store).await;
    let (outsider, _) = register(&store).await;
    record_guild_player_v1(store.pool(), guild, member)
        .await
        .unwrap();
    // Someone without an account is ignored.
    record_guild_player_v1(store.pool(), guild, snowflake())
        .await
        .unwrap();
    let board = load_account_leaderboard(store.pool(), member, Some(guild))
        .await
        .unwrap();
    let listed: Vec<u64> = board.entries.iter().map(|e| e.discord_user_id).collect();
    assert_eq!(listed, [member]);
    assert_ne!(member, outsider);
}

#[tokio::test]
async fn money_is_private_until_its_owner_shows_it() {
    let Some(store) = test_store().await else {
        return;
    };
    let pool = store.pool();
    let (user, _) = register(&store).await;
    let has = |fields: &[String], field: &str| fields.iter().any(|shown| shown == field);
    let fields = public_profile_fields_v1(pool, user).await.unwrap().unwrap();
    assert!(has(&fields, "LEVEL") && !has(&fields, "BALANCE") && !has(&fields, "ACTIVITY"));

    let show = PrivacyChange::Field {
        field: "balance".to_owned(),
        shown: true,
    };
    let fields = change_privacy_v1(pool, user, &show).await.unwrap();
    assert!(has(&fields, "BALANCE") && has(&fields, "LEVEL"));
    assert!(
        change_privacy_v1(pool, user, &PrivacyChange::Private)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        public_profile_fields_v1(pool, user).await.unwrap(),
        Some(Vec::new())
    );
    let unknown = PrivacyChange::Field {
        field: "password".to_owned(),
        shown: true,
    };
    assert!(change_privacy_v1(pool, user, &unknown).await.is_err());
}

#[tokio::test]
async fn an_event_is_reported_once_and_sales_join_one_row() {
    let Some(store) = test_store().await else {
        return;
    };
    let pool = store.pool();
    let (user, player) = register(&store).await;
    notify(&store, player, "MARKET", "sale:1", 100, true).await;
    notify(&store, player, "MARKET", "sale:2", 50, true).await;
    notify(&store, player, "ECONOMY", "pay:1", 7, false).await;
    notify(&store, player, "ECONOMY", "pay:1", 7, false).await;
    let (rows, older) = read_notifications_v1(pool, user).await.unwrap();
    assert_eq!(older, 0);
    let seen: Vec<_> = rows
        .iter()
        .map(|r| (r.events, r.amount, r.unread))
        .collect();
    assert_eq!(seen, [(1, 7, true), (2, 150, true)]);
    // Read rows are kept, and a later sale starts a new row.
    notify(&store, player, "MARKET", "sale:3", 5, true).await;
    let (rows, _) = read_notifications_v1(pool, user).await.unwrap();
    let seen: Vec<_> = rows.iter().map(|r| (r.amount, r.unread)).collect();
    assert_eq!(seen, [(5, true), (7, false), (150, false)]);
}

#[tokio::test]
async fn categories_can_be_silenced_except_security() {
    let Some(store) = test_store().await else {
        return;
    };
    let pool = store.pool();
    let (user, player) = register(&store).await;
    let set =
        async |category: &str, mode| set_notification_mode_v1(pool, user, category, mode, 77).await;
    set("market", NotificationMode::Off).await.unwrap();
    notify(&store, player, "MARKET", "sale:1", 1, true).await;
    assert!(
        read_notifications_v1(pool, user)
            .await
            .unwrap()
            .0
            .is_empty()
    );
    assert!(matches!(
        set("SECURITY", NotificationMode::Off).await,
        Err(NotificationError::CannotTurnOff)
    ));
    assert!(matches!(
        set("gossip", NotificationMode::Inbox).await,
        Err(NotificationError::UnknownCategory)
    ));
}

#[tokio::test]
async fn due_rows_are_handed_out_once_to_the_chosen_place() {
    let Some(store) = test_store().await else {
        return;
    };
    let pool = store.pool();
    let (user, player) = register(&store).await;
    set_notification_mode_v1(pool, user, "MARKET", NotificationMode::Channel, 77)
        .await
        .unwrap();
    notify(&store, player, "MARKET", "sale:1", 1, false).await;
    notify(&store, player, "ECONOMY", "pay:1", 2, false).await;
    // More quiet rows than one round sends must not hold up the message behind them.
    for number in 2..40 {
        notify(
            &store,
            player,
            "ECONOMY",
            &format!("pay:{number}"),
            2,
            false,
        )
        .await;
    }
    notify(&store, player, "SECURITY", "case:1", 3, false).await;
    // Oldest first, ahead of rows other tests left behind.
    sqlx::query(
        "UPDATE notifications SET created_at = now() - INTERVAL '10 years' WHERE player_id = $1",
    )
    .bind(player)
    .execute(pool)
    .await
    .unwrap();
    // A parallel test cannot take these: this is the only one that asks for deliveries.
    let mine = |rows: Vec<graphite_services::NotificationDelivery>| {
        let mut rows: Vec<_> = rows
            .into_iter()
            .filter(|row| row.discord_user_id == user)
            .map(|row| (row.notification.amount, row.direct_message, row.channel_id))
            .collect();
        rows.sort_unstable();
        rows
    };
    let sent = mine(take_notification_deliveries_v1(pool).await.unwrap());
    assert_eq!(sent, [(1, false, Some(77)), (3, true, None)]);
    assert!(mine(take_notification_deliveries_v1(pool).await.unwrap()).is_empty());
}

#[tokio::test]
async fn a_payment_tells_the_person_who_received_it() {
    let Some(store) = test_store().await else {
        return;
    };
    let pool = store.pool();
    let (sender, sender_id) = register(&store).await;
    let (receiver, receiver_id) = register(&store).await;
    sqlx::query(
        "INSERT INTO outbox_events (id, operation_id, topic, payload) \
                 SELECT gen_random_uuid(), o.id, 'pay.transfer.committed', $2 \
                   FROM operations o WHERE o.actor_discord_user_id = $1 LIMIT 1",
    )
    .bind(i64::try_from(sender).unwrap())
    .bind(serde_json::json!({"sender_id": sender_id, "recipient_id": receiver_id, "amount": 250}))
    .execute(pool)
    .await
    .unwrap();
    let (rows, _) = read_notifications_v1(pool, receiver).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        (rows[0].kind.as_str(), rows[0].amount),
        ("MONEY_RECEIVED", 250)
    );
    assert_eq!(rows[0].params["user"], sender.to_string());
    assert!(
        read_notifications_v1(pool, sender)
            .await
            .unwrap()
            .0
            .is_empty()
    );
}

#[tokio::test]
async fn net_worth_adds_money_and_stacks_at_the_system_appraisal() {
    let Some(store) = test_store().await else {
        return;
    };
    let pool = store.pool();
    let (user, player) = register(&store).await;
    let empty = estimated_net_worth_v1(pool, user).await.unwrap();
    assert_eq!(empty.assets, 0, "starter gear is worth nothing");
    let (key, version, price): (String, i32, i64) = sqlx::query_as(
        "SELECT d.key, d.version, e.canonical_appraisal FROM active_content_registry a \
           JOIN npc_price_entries e ON e.policy_version = a.version \
           JOIN item_definition_versions d ON d.key = e.content_key \
          WHERE e.canonical_appraisal > 0 AND d.stackable ORDER BY d.key LIMIT 1",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO item_stacks (player_id, definition_key, definition_version, location, quantity) \
         VALUES ($1, $2, $3, 'ITEM_BAG', 3)",
    )
    .bind(player)
    .bind(&key)
    .bind(version)
    .execute(pool)
    .await
    .unwrap();
    let worth = estimated_net_worth_v1(pool, user).await.unwrap();
    assert_eq!((worth.money, worth.assets), (empty.money, 3 * price));
    collect_ready_notifications_v1(pool).await.unwrap();
}

async fn register(store: &PgStore) -> (u64, Uuid) {
    let version = match store.current_tos().await.unwrap() {
        Some(current) => current.version,
        None => {
            // Parallel tests may bootstrap the same ToS row; accept losing that race.
            let _ = store
                .ensure_tos_document(&TosDocument {
                    version: 1,
                    document_url: "https://example.invalid/tos/v1".to_owned(),
                    document_sha256: [9; 32],
                })
                .await;
            store
                .current_tos()
                .await
                .unwrap()
                .expect("ToS bootstrapped")
                .version
        }
    };
    let uuid = Uuid::now_v7();
    let raw = u64::from_be_bytes(uuid.as_bytes()[8..16].try_into().unwrap());
    let discord = (raw % 8_000_000_000_000_000_000_u64).max(1);
    store
        .register_player(
            discord,
            version,
            &[7_u8; 32],
            &format!("test:register:{uuid}"),
        )
        .await
        .unwrap();
    let player = sqlx::query_scalar("SELECT id FROM players WHERE discord_user_id = $1")
        .bind(i64::try_from(discord).unwrap())
        .fetch_one(store.pool())
        .await
        .unwrap();
    (discord, player)
}
async fn test_store() -> Option<PgStore> {
    let Ok(database_url) = std::env::var("DATABASE_URL") else {
        eprintln!("DATABASE_URL is not set; skipping PostgreSQL integration test");
        return None;
    };
    let store = PgStore::connect(&database_url).await.unwrap();
    store.migrate().await.unwrap();
    Some(store)
}
