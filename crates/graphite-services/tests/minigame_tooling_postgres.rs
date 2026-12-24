use graphite_services::{
    BombError, ChainLanguage, RetireError, RoomAction, bomb_party_create_v1, bomb_party_join_v1,
    bomb_party_leave_v1, bomb_party_start_v1, content_restore_v1, content_retire_v1,
    minigames_pause_v1, minigames_resume_v1, room_again_v1, room_code_v1, room_fill_v1,
    room_redeem_code_v1, room_view_v1, room_wait_v1, room_watch_v1,
};
use graphite_store::PgStore;
use uuid::Uuid;

fn unique() -> u64 {
    u64::try_from(Uuid::now_v7().as_u128() >> 70).unwrap() * 1_000
}

#[tokio::test]
async fn code_spectator_queue_and_another_round() {
    let Some(store) = test_store().await else {
        return;
    };
    let pool = store.pool();
    let base = unique() + 900;
    let (guild, channel) = (base + 1, base + 2);
    let (a, b, c, d) = (base + 11, base + 12, base + 13, base + 14);
    bomb_party_create_v1(pool, guild, channel, a, ChainLanguage::English)
        .await
        .unwrap();
    bomb_party_join_v1(pool, channel, b).await.unwrap();
    assert!(matches!(
        room_code_v1(pool, channel, b).await,
        Err(BombError::NotOwner)
    ));
    let code = room_code_v1(pool, channel, a).await.unwrap();
    assert_eq!(code.len(), 6);
    assert_eq!(
        room_redeem_code_v1(pool, guild, c, &code).await.unwrap().0,
        channel
    );
    room_watch_v1(pool, channel, c, true).await.unwrap();
    bomb_party_start_v1(pool, channel, a).await.unwrap_err();
    room_action(pool, channel, b).await;
    bomb_party_start_v1(pool, channel, a).await.unwrap();
    // A running room queues people instead of seating them.
    assert_eq!(room_wait_v1(pool, channel, d).await.unwrap(), Some(1));
    bomb_party_leave_v1(pool, channel, b).await.unwrap();

    let (_, view) = room_again_v1(pool, channel, a).await.unwrap();
    assert_eq!(view.owner, a);
    assert_eq!(view.queued, [d]);
    // The bot fills free seats after every room command.
    assert_eq!(room_fill_v1(pool, channel).await.unwrap(), [d]);
    let view = room_view_v1(pool, channel).await.unwrap();
    assert!(view.players.iter().any(|(player, _)| *player == d));
    assert_eq!(view.spectators, [c]);
    assert!(view.queued.is_empty());
    graphite_services::room_action_v1(pool, channel, a, RoomAction::Close)
        .await
        .unwrap();
}

async fn room_action(pool: &sqlx::PgPool, channel: u64, user: u64) {
    graphite_services::room_action_v1(pool, channel, user, RoomAction::Ready(true))
        .await
        .unwrap();
}

#[tokio::test]
async fn pause_and_retirement_are_applied_once() {
    let Some(store) = test_store().await else {
        return;
    };
    let pool = store.pool();
    let operator = unique();
    minigames_resume_v1(pool).await.unwrap();
    assert!(minigames_pause_v1(pool, operator).await.unwrap());
    assert!(!minigames_pause_v1(pool, operator).await.unwrap());
    assert!(minigames_resume_v1(pool).await.unwrap().is_some());
    assert!(minigames_resume_v1(pool).await.unwrap().is_none());

    let id = "wordle:apple";
    let _ = content_restore_v1(pool, id).await;
    content_retire_v1(pool, operator, id, "test").await.unwrap();
    assert!(matches!(
        content_retire_v1(pool, operator, id, "test").await,
        Err(RetireError::AlreadyRetired)
    ));
    content_restore_v1(pool, id).await.unwrap();
    assert!(matches!(
        content_retire_v1(pool, operator, "nothing", "test").await,
        Err(RetireError::UnknownContent)
    ));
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
