use graphite_services::{
    BombError, ChainLanguage, RaceEvent, TypingClass, race_create_v1, race_join_v1, race_leave_v1,
    race_start_v1, race_submit_v1, race_sweep_v1,
};
use graphite_store::PgStore;
use uuid::Uuid;

fn unique() -> u64 {
    u64::try_from(Uuid::now_v7().as_u128() >> 70).unwrap() * 1_000
}

async fn canonical(store: &PgStore, channel: u64) -> String {
    sqlx::query_scalar(
        "SELECT r.canonical FROM minigame_race_state r JOIN minigame_matches m ON m.id = r.match_id \
          WHERE m.channel_id = $1 AND m.state = 'ACTIVE'",
    )
    .bind(i64::try_from(channel).unwrap())
    .fetch_one(store.pool())
    .await
    .unwrap()
}

#[tokio::test]
async fn typing_race_room_ranks_finishers_by_commit_order() {
    let Some(store) = test_store().await else {
        return;
    };
    let pool = store.pool();
    let base = unique();
    let (guild, channel) = (base + 1, base + 2);
    let (a, b, c) = (base + 11, base + 12, base + 13);

    race_create_v1(
        pool,
        guild,
        channel,
        a,
        ChainLanguage::English,
        TypingClass::Sprint,
    )
    .await
    .unwrap();
    assert!(matches!(
        race_start_v1(pool, channel, a).await,
        Err(BombError::TooFewPlayers)
    ));
    race_join_v1(pool, channel, b).await.unwrap();
    ready(pool, channel, b).await;
    race_join_v1(pool, channel, c).await.unwrap();
    ready(pool, channel, c).await;
    let started = race_start_v1(pool, channel, a).await.unwrap();
    assert!(matches!(
        started.as_slice(),
        [RaceEvent::Started { seconds: 45, .. }]
    ));
    let text = canonical(&store, channel).await;

    // Chat and wrong copies are ignored; the pasted copy with invisible characters fails.
    assert!(
        race_submit_v1(pool, channel, b, 1, "hello")
            .await
            .unwrap()
            .is_empty()
    );
    let RaceEvent::Started { prompt, .. } = &started[0] else {
        unreachable!()
    };
    assert!(
        race_submit_v1(pool, channel, b, 2, prompt)
            .await
            .unwrap()
            .is_empty()
    );
    // The first exact message wins place 1; a second try by the same player does nothing.
    let first = race_submit_v1(pool, channel, b, 3, &text).await.unwrap();
    assert!(matches!(
        first.as_slice(),
        [RaceEvent::Finished { place: 1, .. }]
    ));
    assert!(
        race_submit_v1(pool, channel, b, 4, &text)
            .await
            .unwrap()
            .is_empty()
    );
    let second = race_submit_v1(pool, channel, a, 5, &text).await.unwrap();
    assert!(matches!(
        second.as_slice(),
        [RaceEvent::Finished { place: 2, .. }]
    ));
    // The last racer leaving ends it: everyone remaining has finished.
    let events = race_leave_v1(pool, channel, c).await.unwrap();
    let Some(RaceEvent::Settled {
        ranking,
        unfinished,
    }) = events.last()
    else {
        panic!("expected settlement, got {events:?}");
    };
    assert_eq!(ranking.len(), 2);
    assert_eq!(ranking[0].0, b);
    assert_eq!(ranking[1].0, a);
    assert!(unfinished.is_empty());

    // A race nobody finishes ends at its deadline; leases are free again.
    race_create_v1(
        pool,
        guild,
        channel,
        a,
        ChainLanguage::Vietnamese,
        TypingClass::Sprint,
    )
    .await
    .unwrap();
    race_join_v1(pool, channel, b).await.unwrap();
    ready(pool, channel, b).await;
    race_start_v1(pool, channel, a).await.unwrap();
    sqlx::query(
        "UPDATE minigame_race_state SET deadline = clock_timestamp() - interval '1 second' \
          WHERE match_id = (SELECT id FROM minigame_matches \
                             WHERE channel_id = $1 AND state = 'ACTIVE')",
    )
    .bind(i64::try_from(channel).unwrap())
    .execute(pool)
    .await
    .unwrap();
    let posts = race_sweep_v1(pool).await.unwrap();
    assert!(posts.iter().any(|(posted, event)| {
        *posted == channel
            && matches!(event, RaceEvent::Settled { ranking, unfinished }
                if ranking.is_empty() && unfinished.len() == 2)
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

async fn ready(pool: &sqlx::PgPool, channel: u64, user: u64) {
    let action = graphite_services::RoomAction::Ready(true);
    graphite_services::room_action_v1(pool, channel, user, action)
        .await
        .unwrap();
}
