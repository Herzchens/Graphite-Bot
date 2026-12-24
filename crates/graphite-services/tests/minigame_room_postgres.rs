use graphite_services::{
    BombError, ChainLanguage, RoomAction, bomb_party_create_v1, bomb_party_join_v1,
    bomb_party_start_v1, drop_room_v1, find_room_v1, finished_room_threads_v1, is_room_thread_v1,
    place_room_v1, room_action_v1, room_thread_closed_v1, room_view_v1,
};
use graphite_store::PgStore;
use uuid::Uuid;

fn unique() -> u64 {
    u64::try_from(Uuid::now_v7().as_u128() >> 70).unwrap() * 1_000
}

#[tokio::test]
async fn the_owner_decides_who_plays_and_everyone_must_be_ready() {
    let Some(store) = test_store().await else {
        return;
    };
    let pool = store.pool();
    let base = unique() + 600;
    let (channel, a, b, c) = (base + 2, base + 11, base + 12, base + 13);
    let act = |user, action| room_action_v1(pool, channel, user, action);
    bomb_party_create_v1(pool, base + 1, channel, a, ChainLanguage::English)
        .await
        .unwrap();

    act(a, RoomAction::Lock(true)).await.unwrap();
    assert!(matches!(
        bomb_party_join_v1(pool, channel, b).await,
        Err(BombError::RoomLocked)
    ));
    act(a, RoomAction::Invite(b)).await.unwrap();
    bomb_party_join_v1(pool, channel, b).await.unwrap();
    assert!(matches!(
        act(b, RoomAction::Lock(false)).await,
        Err(BombError::NotOwner)
    ));
    // A kicked person needs a new invitation while the room is locked.
    act(a, RoomAction::Kick(b)).await.unwrap();
    assert!(matches!(
        bomb_party_join_v1(pool, channel, b).await,
        Err(BombError::RoomLocked)
    ));
    act(a, RoomAction::Lock(false)).await.unwrap();
    bomb_party_join_v1(pool, channel, c).await.unwrap();
    let banned = act(a, RoomAction::Ban(c)).await.unwrap();
    assert_eq!(banned.players, [(a, true)]);
    assert!(matches!(
        bomb_party_join_v1(pool, channel, c).await,
        Err(BombError::RoomBanned)
    ));
    act(a, RoomAction::Unban(c)).await.unwrap();
    bomb_party_join_v1(pool, channel, c).await.unwrap();
    bomb_party_join_v1(pool, channel, b).await.unwrap();

    assert!(matches!(
        bomb_party_start_v1(pool, channel, a).await,
        Err(BombError::NotReady(names)) if names == format!("<@{c}> <@{b}>")
    ));
    // The new owner counts as ready and the old one no longer does.
    act(a, RoomAction::Transfer(b)).await.unwrap();
    act(c, RoomAction::Ready(true)).await.unwrap();
    let view = room_view_v1(pool, channel).await.unwrap();
    assert_eq!(view.owner, b);
    assert_eq!(view.players, [(a, false), (c, true), (b, true)]);
    act(a, RoomAction::Ready(true)).await.unwrap();
    bomb_party_start_v1(pool, channel, b).await.unwrap();
    // The owner has no authority over a running match.
    for action in [RoomAction::Kick(a), RoomAction::Close] {
        assert!(matches!(act(b, action).await, Err(BombError::RoomRunning)));
    }
}

#[tokio::test]
async fn only_one_of_many_people_gets_the_last_seat() {
    let Some(store) = test_store().await else {
        return;
    };
    let pool = store.pool();
    let base = unique() + 700;
    let channel = base + 2;
    bomb_party_create_v1(pool, base + 1, channel, base + 10, ChainLanguage::English)
        .await
        .unwrap();
    for user in 11..17 {
        bomb_party_join_v1(pool, channel, base + user)
            .await
            .unwrap();
    }
    let mut race = tokio::task::JoinSet::new();
    for user in 20..30 {
        let pool = pool.clone();
        race.spawn(async move { bomb_party_join_v1(&pool, channel, base + user).await });
    }
    let results = race.join_all().await;
    assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
    assert_eq!(room_view_v1(pool, channel).await.unwrap().players.len(), 8);
    room_action_v1(pool, channel, base + 10, RoomAction::Close)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_room_moves_to_its_thread_and_the_thread_is_closed_once() {
    let Some(store) = test_store().await else {
        return;
    };
    let pool = store.pool();
    let base = unique() + 800;
    let (parent, thread, placeholder, a) = (base + 2, base + 3, base + 4, base + 11);
    let create = |channel| bomb_party_create_v1(pool, base + 1, channel, a, ChainLanguage::English);
    create(placeholder).await.unwrap();
    // Without a thread the lobby goes, and its owner is free again.
    drop_room_v1(pool, placeholder).await.unwrap();
    create(placeholder).await.unwrap();
    place_room_v1(pool, placeholder, thread, parent)
        .await
        .unwrap();
    assert_eq!(
        find_room_v1(pool, parent, a, Some("BOMB_PARTY"))
            .await
            .unwrap(),
        Some(thread)
    );
    assert_eq!(
        find_room_v1(pool, parent, a, Some("TYPING_RACE"))
            .await
            .unwrap(),
        None
    );
    assert!(is_room_thread_v1(pool, thread).await.unwrap());
    room_action_v1(pool, thread, a, RoomAction::Close)
        .await
        .unwrap();
    // People keep five minutes to read the result.
    assert!(
        !finished_room_threads_v1(pool)
            .await
            .unwrap()
            .contains(&thread)
    );
    sqlx::query(
        "UPDATE minigame_matches SET ended_at = clock_timestamp() - interval '1 year' \
          WHERE channel_id = $1",
    )
    .bind(i64::try_from(thread).unwrap())
    .execute(pool)
    .await
    .unwrap();
    assert!(
        finished_room_threads_v1(pool)
            .await
            .unwrap()
            .contains(&thread)
    );
    room_thread_closed_v1(pool, thread).await.unwrap();
    assert!(
        !finished_room_threads_v1(pool)
            .await
            .unwrap()
            .contains(&thread)
    );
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
