use graphite_services::{
    BombError, WordleRoomEvent, WordleRoomMode, wordle_coop_guess_v1, wordle_race_guess_v1,
    wordle_room_create_v1, wordle_room_join_v1, wordle_room_leave_v1, wordle_room_start_v1,
};
use graphite_store::PgStore;
use uuid::Uuid;

fn unique() -> u64 {
    u64::try_from(Uuid::now_v7().as_u128() >> 70).unwrap() * 1_000
}

async fn secret(store: &PgStore, channel: u64) -> String {
    sqlx::query_scalar(
        "SELECT w.secret FROM minigame_wordle_room w JOIN minigame_matches m ON m.id = w.match_id \
          WHERE m.channel_id = $1 AND m.state = 'ACTIVE'",
    )
    .bind(i64::try_from(channel).unwrap())
    .fetch_one(store.pool())
    .await
    .unwrap()
}

#[tokio::test]
async fn wordle_coop_shares_a_board_and_race_keeps_boards_private() {
    let Some(store) = test_store().await else {
        return;
    };
    let pool = store.pool();
    let base = unique();
    let (guild, channel) = (base + 1, base + 2);
    let (a, b, c) = (base + 11, base + 12, base + 13);

    wordle_room_create_v1(pool, guild, channel, a, WordleRoomMode::CoOp)
        .await
        .unwrap();
    assert!(matches!(
        wordle_room_start_v1(pool, channel, a).await,
        Err(BombError::TooFewPlayers)
    ));
    wordle_room_join_v1(pool, channel, b).await.unwrap();
    ready(pool, channel, b).await;
    wordle_room_start_v1(pool, channel, a).await.unwrap();
    let word = secret(&store, channel).await;
    let other = if word == "crane" { "slate" } else { "crane" };
    assert!(
        wordle_coop_guess_v1(pool, channel, c, 1, other)
            .await
            .unwrap()
            .is_empty()
    );
    let first = wordle_coop_guess_v1(pool, channel, a, 2, other)
        .await
        .unwrap();
    assert!(matches!(
        first.as_slice(),
        [WordleRoomEvent::CoopGuess { used: 1, .. }]
    ));
    assert!(
        wordle_coop_guess_v1(pool, channel, b, 3, other)
            .await
            .unwrap()
            .is_empty()
    );
    let solved = wordle_coop_guess_v1(pool, channel, b, 4, &word)
        .await
        .unwrap();
    assert!(matches!(
        solved.as_slice(),
        [
            WordleRoomEvent::CoopGuess { used: 2, .. },
            WordleRoomEvent::CoopSettled {
                solved: true,
                used: 2,
                ..
            }
        ]
    ));

    wordle_room_create_v1(pool, guild, channel, a, WordleRoomMode::Race)
        .await
        .unwrap();
    wordle_room_join_v1(pool, channel, b).await.unwrap();
    ready(pool, channel, b).await;
    wordle_room_join_v1(pool, channel, c).await.unwrap();
    ready(pool, channel, c).await;
    wordle_room_start_v1(pool, channel, a).await.unwrap();
    let word = secret(&store, channel).await;
    let other = if word == "crane" { "slate" } else { "crane" };
    let miss = wordle_race_guess_v1(pool, b, other).await.unwrap();
    assert_eq!(miss.board.len(), 1);
    assert!(miss.events.is_empty());
    let own = wordle_race_guess_v1(pool, a, &word).await.unwrap();
    assert_eq!(own.board.len(), 1);
    assert!(matches!(
        own.events.as_slice(),
        [WordleRoomEvent::RaceFinished {
            solved: true,
            guesses: 1,
            ..
        }]
    ));
    assert!(matches!(
        wordle_race_guess_v1(pool, a, other).await,
        Err(BombError::WrongPhase)
    ));
    wordle_race_guess_v1(pool, b, &word).await.unwrap();
    let events = wordle_room_leave_v1(pool, channel, c).await.unwrap();
    let Some(WordleRoomEvent::RaceSettled {
        ranking, unsolved, ..
    }) = events.last()
    else {
        panic!("expected the race to settle, got {events:?}");
    };
    assert_eq!(ranking, &vec![(a, 1), (b, 2)]);
    assert!(unsolved.is_empty());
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
