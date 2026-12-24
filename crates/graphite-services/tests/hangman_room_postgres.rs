use graphite_services::{
    BombError, HangmanRoomEvent, HangmanRoomMode, hangman_coop_guess_v1, hangman_race_guess_v1,
    hangman_room_create_v1, hangman_room_join_v1, hangman_room_leave_v1, hangman_room_start_v1,
    hangman_room_sweep_v1,
};
use graphite_store::PgStore;
use uuid::Uuid;

fn unique() -> u64 {
    u64::try_from(Uuid::now_v7().as_u128() >> 70).unwrap() * 1_000
}

async fn secret(store: &PgStore, channel: u64) -> String {
    sqlx::query_scalar(
        "SELECT w.secret FROM minigame_hangman_room w JOIN minigame_matches m ON m.id = w.match_id \
          WHERE m.channel_id = $1 AND m.state = 'ACTIVE'",
    )
    .bind(i64::try_from(channel).unwrap())
    .fetch_one(store.pool())
    .await
    .unwrap()
}

fn absent_letter(word: &str) -> char {
    ('a'..='z').find(|letter| !word.contains(*letter)).unwrap()
}

#[tokio::test]
async fn hangman_coop_shares_mistakes_and_race_keeps_boards_private() {
    let Some(store) = test_store().await else {
        return;
    };
    let pool = store.pool();
    let base = unique();
    let (guild, channel) = (base + 1, base + 2);
    let (a, b, c) = (base + 11, base + 12, base + 13);

    // Co-op: a miss then the whole word by another member.
    hangman_room_create_v1(pool, guild, channel, a, HangmanRoomMode::CoOp)
        .await
        .unwrap();
    assert!(matches!(
        hangman_room_start_v1(pool, channel, a).await,
        Err(BombError::TooFewPlayers)
    ));
    hangman_room_join_v1(pool, channel, b).await.unwrap();
    ready(pool, channel, b).await;
    hangman_room_start_v1(pool, channel, a).await.unwrap();
    let word = secret(&store, channel).await;
    let miss = absent_letter(&word).to_string();
    assert!(
        hangman_coop_guess_v1(pool, channel, c, 1, &miss)
            .await
            .unwrap()
            .is_empty()
    );
    let first = hangman_coop_guess_v1(pool, channel, a, 2, &miss)
        .await
        .unwrap();
    assert!(matches!(
        first.as_slice(),
        [HangmanRoomEvent::CoopGuess { mistakes: 1, .. }]
    ));
    assert!(
        hangman_coop_guess_v1(pool, channel, b, 3, &miss)
            .await
            .unwrap()
            .is_empty()
    );
    let solved = hangman_coop_guess_v1(pool, channel, b, 4, &word)
        .await
        .unwrap();
    assert!(matches!(
        solved.as_slice(),
        [
            HangmanRoomEvent::CoopGuess { mistakes: 1, .. },
            HangmanRoomEvent::CoopSettled {
                solved: true,
                mistakes: 1,
                ..
            }
        ]
    ));

    // Race: private boards; a fewer-mistake solver ranks first; a hanged player is listed.
    hangman_room_create_v1(pool, guild, channel, a, HangmanRoomMode::Race)
        .await
        .unwrap();
    hangman_room_join_v1(pool, channel, b).await.unwrap();
    ready(pool, channel, b).await;
    hangman_room_join_v1(pool, channel, c).await.unwrap();
    ready(pool, channel, c).await;
    hangman_room_start_v1(pool, channel, a).await.unwrap();
    let word = secret(&store, channel).await;
    let miss = absent_letter(&word).to_string();
    let own = hangman_race_guess_v1(pool, a, &word).await.unwrap();
    assert!(matches!(
        own.events.as_slice(),
        [HangmanRoomEvent::RaceFinished {
            solved: true,
            mistakes: 0,
            ..
        }]
    ));
    assert!(matches!(
        hangman_race_guess_v1(pool, a, &miss).await,
        Err(BombError::WrongPhase)
    ));
    let other = hangman_race_guess_v1(pool, b, &miss).await.unwrap();
    assert_eq!(other.mistakes, 1);
    assert!(other.events.is_empty());
    assert!(matches!(
        hangman_race_guess_v1(pool, b, &miss).await,
        Err(BombError::BadStatement(_))
    ));
    hangman_race_guess_v1(pool, b, &word).await.unwrap();
    let events = hangman_room_leave_v1(pool, channel, c).await.unwrap();
    let Some(HangmanRoomEvent::RaceSettled {
        ranking, failed, ..
    }) = events.last()
    else {
        panic!("expected the race to settle, got {events:?}");
    };
    assert_eq!(ranking, &vec![(a, 0), (b, 1)]);
    assert!(failed.is_empty());

    // A Co-op board nobody touches ends at its idle deadline.
    hangman_room_create_v1(pool, guild, channel, a, HangmanRoomMode::CoOp)
        .await
        .unwrap();
    hangman_room_join_v1(pool, channel, b).await.unwrap();
    ready(pool, channel, b).await;
    hangman_room_start_v1(pool, channel, a).await.unwrap();
    sqlx::query(
        "UPDATE minigame_hangman_room SET deadline = clock_timestamp() - interval '1 second' \
          WHERE match_id = (SELECT id FROM minigame_matches \
                             WHERE channel_id = $1 AND state = 'ACTIVE')",
    )
    .bind(i64::try_from(channel).unwrap())
    .execute(pool)
    .await
    .unwrap();
    let posts = hangman_room_sweep_v1(pool).await.unwrap();
    assert!(posts.iter().any(|(posted, event)| {
        *posted == channel
            && matches!(
                event,
                HangmanRoomEvent::CoopSettled {
                    solved: false,
                    mistakes: 0,
                    ..
                }
            )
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
