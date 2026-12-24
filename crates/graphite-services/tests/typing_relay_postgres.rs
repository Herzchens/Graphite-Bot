use graphite_services::{
    BombError, ChainLanguage, RelayEvent, TypingClass, relay_create_v1, relay_join_v1,
    relay_leave_v1, relay_start_v1, relay_submit_v1, relay_sweep_v1,
};
use graphite_store::PgStore;
use uuid::Uuid;

fn unique() -> u64 {
    u64::try_from(Uuid::now_v7().as_u128() >> 70).unwrap() * 1_000
}

async fn segment(store: &PgStore, channel: u64, user: u64) -> String {
    sqlx::query_scalar(
        "SELECT s.canonical FROM minigame_relay_segments s JOIN minigame_matches m \
             ON m.id = s.match_id \
          WHERE m.channel_id = $1 AND m.state = 'ACTIVE' AND s.discord_user_id = $2",
    )
    .bind(i64::try_from(channel).unwrap())
    .bind(i64::try_from(user).unwrap())
    .fetch_one(store.pool())
    .await
    .unwrap()
}

#[tokio::test]
async fn typing_relay_needs_every_segment_and_fails_on_leave_or_deadline() {
    let Some(store) = test_store().await else {
        return;
    };
    let pool = store.pool();
    let base = unique();
    let (guild, channel) = (base + 1, base + 2);
    let (a, b, c) = (base + 11, base + 12, base + 13);

    relay_create_v1(
        pool,
        guild,
        channel,
        a,
        ChainLanguage::English,
        TypingClass::Standard,
    )
    .await
    .unwrap();
    assert!(matches!(
        relay_start_v1(pool, channel, a).await,
        Err(BombError::TooFewPlayers)
    ));
    relay_join_v1(pool, channel, b).await.unwrap();
    ready(pool, channel, b).await;
    relay_join_v1(pool, channel, c).await.unwrap();
    ready(pool, channel, c).await;
    let started = relay_start_v1(pool, channel, a).await.unwrap();
    assert!(matches!(
        started.as_slice(),
        [RelayEvent::Started { segments, .. }] if segments.len() == 3
    ));
    let (sa, sb, sc) = (
        segment(&store, channel, a).await,
        segment(&store, channel, b).await,
        segment(&store, channel, c).await,
    );
    // Typing someone else's segment or chatting does nothing.
    assert!(
        relay_submit_v1(pool, channel, a, 1, &sb)
            .await
            .unwrap()
            .is_empty()
    );
    let first = relay_submit_v1(pool, channel, a, 2, &sa).await.unwrap();
    assert!(matches!(
        first.as_slice(),
        [RelayEvent::SegmentDone { remaining: 2, .. }]
    ));
    assert!(
        relay_submit_v1(pool, channel, a, 3, &sa)
            .await
            .unwrap()
            .is_empty()
    );
    relay_submit_v1(pool, channel, b, 4, &sb).await.unwrap();
    let done = relay_submit_v1(pool, channel, c, 5, &sc).await.unwrap();
    assert!(matches!(
        done.as_slice(),
        [
            RelayEvent::SegmentDone { remaining: 0, .. },
            RelayEvent::Won { .. }
        ]
    ));

    // A member leaving with an unfinished segment fails the relay and names them.
    relay_create_v1(
        pool,
        guild,
        channel,
        a,
        ChainLanguage::English,
        TypingClass::Standard,
    )
    .await
    .unwrap();
    relay_join_v1(pool, channel, b).await.unwrap();
    ready(pool, channel, b).await;
    relay_start_v1(pool, channel, a).await.unwrap();
    let events = relay_leave_v1(pool, channel, b).await.unwrap();
    assert!(matches!(
        events.as_slice(),
        [RelayEvent::Failed { missing }] if missing.contains(&b) && missing.contains(&a)
    ));

    // An untouched relay fails at its deadline.
    relay_create_v1(
        pool,
        guild,
        channel,
        a,
        ChainLanguage::English,
        TypingClass::Standard,
    )
    .await
    .unwrap();
    relay_join_v1(pool, channel, b).await.unwrap();
    ready(pool, channel, b).await;
    relay_start_v1(pool, channel, a).await.unwrap();
    sqlx::query(
        "UPDATE minigame_relay_state SET deadline = clock_timestamp() - interval '1 second' \
          WHERE match_id = (SELECT id FROM minigame_matches \
                             WHERE channel_id = $1 AND state = 'ACTIVE')",
    )
    .bind(i64::try_from(channel).unwrap())
    .execute(pool)
    .await
    .unwrap();
    let posts = relay_sweep_v1(pool).await.unwrap();
    assert!(posts.iter().any(|(posted, event)| {
        *posted == channel && matches!(event, RelayEvent::Failed { missing } if missing.len() == 2)
    }));
}

async fn test_store() -> Option<PgStore> {
    let Ok(database_url) = std::env::var("DATABASE_URL") else {
        eprintln!("DATABASE_URL is not set; skipping PostgreSQL integration test");
        return None;
    };
    let store = graphite_store::PgStore::connect(&database_url)
        .await
        .unwrap();
    store.migrate().await.unwrap();
    Some(store)
}

#[tokio::test]
async fn a_relay_starts_after_someone_left_and_someone_else_joined() {
    let Some(store) = test_store().await else {
        return;
    };
    let pool = store.pool();
    let base = unique();
    let (channel, a, b, c, d) = (base + 502, base + 511, base + 512, base + 513, base + 514);
    relay_create_v1(
        pool,
        base + 501,
        channel,
        a,
        ChainLanguage::English,
        TypingClass::Sprint,
    )
    .await
    .unwrap();
    for user in [b, c] {
        relay_join_v1(pool, channel, user).await.unwrap();
    }
    relay_leave_v1(pool, channel, b).await.unwrap();
    relay_join_v1(pool, channel, d).await.unwrap();
    for user in [c, d] {
        ready(pool, channel, user).await;
    }
    relay_start_v1(pool, channel, a).await.unwrap();
}

async fn ready(pool: &sqlx::PgPool, channel: u64, user: u64) {
    let action = graphite_services::RoomAction::Ready(true);
    graphite_services::room_action_v1(pool, channel, user, action)
        .await
        .unwrap();
}
