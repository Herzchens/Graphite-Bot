use graphite_services::{
    commit_chat_xp_v1, eligible_chat_text, set_chat_xp_channel_v1, set_partner_xp_modifier_v1,
};
use graphite_store::{PgStore, TosDocument};
use uuid::Uuid;

#[tokio::test]
async fn chat_pays_once_a_minute_and_never_for_repeats_or_blocked_channels() {
    let Some(store) = test_store().await else {
        return;
    };
    let pool = store.pool();
    let (user, player) = register(&store).await;
    let channel = snowflake();
    let guild = snowflake();
    let say = async |channel: u64, text: &str| {
        let text = eligible_chat_text(text).unwrap();
        commit_chat_xp_v1(pool, user, guild, channel, snowflake(), &text)
            .await
            .unwrap()
    };
    let xp = async || -> i64 {
        sqlx::query_scalar("SELECT account_xp FROM player_progression WHERE player_id = $1")
            .bind(player)
            .fetch_one(pool)
            .await
            .unwrap()
    };
    let minute_passes = async || {
        sqlx::query(
            "UPDATE chat_xp_state SET last_award_at = last_award_at - interval '61 seconds' \
              WHERE player_id = $1",
        )
        .bind(player)
        .execute(pool)
        .await
        .unwrap();
    };

    // Two messages at the same moment, in two servers: one minute, one award.
    let (one, two) = tokio::join!(say(channel, "good morning"), say(channel + 1, "hello all"));
    assert_eq!(u8::from(one.is_some()) + u8::from(two.is_some()), 1);
    let one_won = one.is_some();
    let first = one.or(two).unwrap();
    assert!((15..=25).contains(&first.rolled_xp));
    assert_eq!(xp().await, first.rolled_xp);
    assert_eq!(say(channel, "still chatting").await, None);

    // The same words in other clothes are still a repeat.
    minute_passes().await;
    let repeat = if one_won {
        "Good  MORNING!"
    } else {
        "Hello, all"
    };
    assert_eq!(say(channel, repeat).await, None);
    let second = say(channel, "something new").await.unwrap();
    assert_eq!(xp().await, first.rolled_xp + second.rolled_xp);

    minute_passes().await;
    set_chat_xp_channel_v1(pool, 1, channel, user, false)
        .await
        .unwrap();
    assert_eq!(say(channel, "is this thing on").await, None);
    set_chat_xp_channel_v1(pool, 1, channel, user, true)
        .await
        .unwrap();
    assert!(say(channel, "is this thing on").await.is_some());

    // A redelivered event pays nothing more, and a stranger has nothing to pay into.
    minute_passes().await;
    let id = snowflake();
    let once = commit_chat_xp_v1(pool, user, guild, channel, id, "one event")
        .await
        .unwrap();
    assert!(once.is_some());
    let total = xp().await;
    minute_passes().await;
    let again = commit_chat_xp_v1(pool, user, guild, channel, id, "one event")
        .await
        .unwrap();
    assert_eq!(again, once);
    assert_eq!(xp().await, total);
    let stranger = commit_chat_xp_v1(
        pool,
        snowflake(),
        guild,
        channel,
        snowflake(),
        "hello there",
    )
    .await
    .unwrap();
    assert_eq!(stranger, None);

    // A partner server's modifier applies there; out-of-range values are refused.
    assert!(
        set_partner_xp_modifier_v1(pool, 1, guild, 151)
            .await
            .is_err()
    );
    assert_eq!(
        set_partner_xp_modifier_v1(pool, 1, guild, 150)
            .await
            .unwrap(),
        (10_000, 15_000)
    );
    minute_passes().await;
    let boosted = say(channel, "partner bonus please").await.unwrap();
    assert!((23..=38).contains(&boosted.rolled_xp));
}

fn snowflake() -> u64 {
    u64::try_from(Uuid::now_v7().as_u128() & 0x3fff_ffff_ffff_ffff).unwrap()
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
