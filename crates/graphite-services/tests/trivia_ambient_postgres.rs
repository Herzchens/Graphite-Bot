use graphite_content::packs::trivia_items;
use graphite_services::{
    AmbientError, AmbientEvent, AmbientLanguage, AmbientOutcome, ChainLanguage,
    commit_trivia_ambient_answer_v1, configure_trivia_ambient_channel_v1,
    configure_wordchain_channel_v1, trivia_ambient_activity_v1, trivia_ambient_enabled_v1,
    trivia_ambient_sweep_v1,
};
use graphite_store::{PgStore, TosDocument};
use uuid::Uuid;

fn ids() -> (u64, u64) {
    let seed = Uuid::now_v7().as_u128();
    let base = u64::try_from(seed >> 66).unwrap() + 1_000;
    (base, base + 1)
}

async fn enable(store: &PgStore) -> (u64, u64) {
    let (guild, channel) = ids();
    configure_trivia_ambient_channel_v1(
        store.pool(),
        guild,
        channel,
        1,
        Some(AmbientLanguage::English),
    )
    .await
    .unwrap();
    trivia_ambient_activity_v1(store.pool(), channel)
        .await
        .unwrap();
    (guild, channel)
}

async fn due(store: &PgStore, channel: u64) {
    sqlx::query(
        "UPDATE trivia_ambient_channels SET next_due_at = clock_timestamp() - interval '1 second' \
         WHERE channel_id = $1",
    )
    .bind(i64::try_from(channel).unwrap())
    .execute(store.pool())
    .await
    .unwrap();
}

async fn ask(store: &PgStore, channel: u64) -> Vec<AmbientEvent> {
    // A concurrent sweep in another test may hold this channel's row and make ours skip it, so
    // retry until the channel has an open question (or a few attempts pass).
    let mut events = Vec::new();
    for _ in 0..20 {
        due(store, channel).await;
        events.extend(
            trivia_ambient_sweep_v1(store.pool())
                .await
                .unwrap()
                .into_iter()
                .filter(|(posted, _)| *posted == channel)
                .map(|(_, event)| event),
        );
        let open: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM trivia_ambient_questions WHERE channel_id = $1",
        )
        .bind(i64::try_from(channel).unwrap())
        .fetch_one(store.pool())
        .await
        .unwrap();
        if open > 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    events
}

async fn open_answer(store: &PgStore, channel: u64) -> String {
    let id: String =
        sqlx::query_scalar("SELECT item_id FROM trivia_ambient_questions WHERE channel_id = $1")
            .bind(i64::try_from(channel).unwrap())
            .fetch_one(store.pool())
            .await
            .unwrap();
    trivia_items()
        .iter()
        .find(|item| item.id == id)
        .unwrap()
        .answer
        .clone()
}

async fn claim(store: &PgStore, channel: u64, user: u64, text: &str) -> AmbientOutcome {
    // Discord message ids are unique, so tests running in parallel must not share one.
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let message = (u64::try_from(Uuid::now_v7().as_u128() >> 70).unwrap() << 8)
        + NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    commit_trivia_ambient_answer_v1(store.pool(), channel, user, message, text)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_due_active_channel_asks_once_and_the_first_exact_answer_is_paid() {
    let Some(store) = test_store().await else {
        return;
    };
    let (user, player) = register(&store).await;
    let (guild, channel) = enable(&store).await;
    // Not due yet: nothing is asked even though people are talking.
    let early = trivia_ambient_sweep_v1(store.pool()).await.unwrap();
    assert!(early.iter().all(|(posted, _)| *posted != channel));
    // Another test's sweep may be the one that asks here, so the stored rows are what counts.
    let asked = ask(&store, channel).await;
    assert!(matches!(
        asked.as_slice(),
        [] | [AmbientEvent::Asked { .. }]
    ));
    let asks: i64 =
        sqlx::query_scalar("SELECT count(*) FROM trivia_ambient_asks WHERE guild_id = $1")
            .bind(i64::try_from(guild).unwrap())
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(asks, 1);
    assert!(
        ask(&store, channel).await.is_empty(),
        "one open question per channel"
    );
    let answer = open_answer(&store, channel).await;
    let before = wallet(&store, player).await;
    assert_eq!(
        claim(&store, channel, user, "definitely wrong").await,
        AmbientOutcome::Ignored
    );
    let AmbientOutcome::Solved { reward, .. } = claim(&store, channel, user, &answer).await else {
        panic!("the exact answer solves the question");
    };
    assert!(reward.money > 0);
    assert_eq!(wallet(&store, player).await, before + reward.money);
    assert_eq!(
        claim(&store, channel, user, &answer).await,
        AmbientOutcome::Ignored
    );
}

#[tokio::test]
async fn unregistered_answers_are_ignored_and_the_claim_cooldown_leaves_the_question_open() {
    let Some(store) = test_store().await else {
        return;
    };
    let (user, _) = register(&store).await;
    let (other, _) = register(&store).await;
    let (_, channel) = enable(&store).await;
    ask(&store, channel).await;
    let answer = open_answer(&store, channel).await;
    assert_eq!(
        claim(&store, channel, 9_000_000_000_000_001, &answer).await,
        AmbientOutcome::Ignored
    );
    assert!(matches!(
        claim(&store, channel, user, &answer).await,
        AmbientOutcome::Solved { .. }
    ));
    ask(&store, channel).await;
    let second = open_answer(&store, channel).await;
    assert!(matches!(
        claim(&store, channel, user, &second).await,
        AmbientOutcome::Cooldown(wait) if (1..=60).contains(&wait)
    ));
    assert!(matches!(
        claim(&store, channel, other, &second).await,
        AmbientOutcome::Solved { .. }
    ));
}

#[tokio::test]
async fn silence_and_the_guild_ceiling_hold_questions_back_and_timeouts_close_them() {
    let Some(store) = test_store().await else {
        return;
    };
    let (guild, channel) = enable(&store).await;
    sqlx::query("UPDATE trivia_ambient_channels SET activity_at = clock_timestamp() - interval '11 minutes' WHERE channel_id = $1")
        .bind(i64::try_from(channel).unwrap())
        .execute(store.pool())
        .await
        .unwrap();
    assert!(
        ask(&store, channel).await.is_empty(),
        "no recent human activity"
    );
    trivia_ambient_activity_v1(store.pool(), channel)
        .await
        .unwrap();
    for _ in 0..10 {
        sqlx::query("INSERT INTO trivia_ambient_asks (guild_id) VALUES ($1)")
            .bind(i64::try_from(guild).unwrap())
            .execute(store.pool())
            .await
            .unwrap();
    }
    assert!(
        ask(&store, channel).await.is_empty(),
        "10 per hour per guild"
    );
    sqlx::query("DELETE FROM trivia_ambient_asks WHERE guild_id = $1")
        .bind(i64::try_from(guild).unwrap())
        .execute(store.pool())
        .await
        .unwrap();
    ask(&store, channel).await;
    let answer = open_answer(&store, channel).await;
    sqlx::query("UPDATE trivia_ambient_questions SET deadline = clock_timestamp() - interval '1 second' WHERE channel_id = $1")
        .bind(i64::try_from(channel).unwrap())
        .execute(store.pool())
        .await
        .unwrap();
    // Another test's sweep may consume the expired row first, so check the stored state.
    let swept = trivia_ambient_sweep_v1(store.pool()).await.unwrap();
    for (posted, event) in swept {
        if posted == channel {
            assert_eq!(
                event,
                AmbientEvent::TimedOut {
                    answer: answer.clone()
                }
            );
        }
    }
    let open: i64 =
        sqlx::query_scalar("SELECT count(*) FROM trivia_ambient_questions WHERE channel_id = $1")
            .bind(i64::try_from(channel).unwrap())
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(open, 0, "a timed-out question is closed");
}

async fn wallet(store: &PgStore, player: Uuid) -> i64 {
    sqlx::query_scalar("SELECT wallet FROM player_balances WHERE player_id = $1")
        .bind(player)
        .fetch_one(store.pool())
        .await
        .unwrap()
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

#[tokio::test]
async fn a_wordchain_channel_never_has_ambient_trivia() {
    let Some(store) = test_store().await else {
        return;
    };
    let pool = store.pool();
    let (guild, channel) = enable(&store).await;
    let chain = async |language| {
        configure_wordchain_channel_v1(pool, guild, channel, 1, language)
            .await
            .unwrap();
    };
    let ambient = async || {
        configure_trivia_ambient_channel_v1(pool, guild, channel, 1, Some(AmbientLanguage::English))
            .await
    };
    chain(Some(ChainLanguage::English)).await;
    assert!(!trivia_ambient_enabled_v1(pool, channel).await.unwrap());
    assert!(matches!(
        ambient().await,
        Err(AmbientError::WordChainChannel)
    ));
    chain(None).await;
    ambient().await.unwrap();
    configure_trivia_ambient_channel_v1(pool, guild, channel, 1, None)
        .await
        .unwrap();
}
