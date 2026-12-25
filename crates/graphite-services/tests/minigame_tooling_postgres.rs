use graphite_services::{
    BombError, ChainLanguage, RetireError, RoomAction, bomb_party_create_v1, bomb_party_join_v1,
    bomb_party_leave_v1, bomb_party_start_v1, content_restore_v1, content_retire_v1,
    minigames_heartbeat_v1, minigames_pause_v1, minigames_resume_v1, room_again_v1, room_code_v1,
    room_fill_v1, room_redeem_code_v1, room_view_v1, room_wait_v1, room_watch_v1,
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

#[tokio::test]
async fn a_locked_room_plays_again_with_the_same_people() {
    let Some(store) = test_store().await else {
        return;
    };
    let pool = store.pool();
    let base = unique() + 700;
    let (guild, channel) = (base + 1, base + 2);
    let (a, b, stranger) = (base + 11, base + 12, base + 13);
    bomb_party_create_v1(pool, guild, channel, a, ChainLanguage::English)
        .await
        .unwrap();
    bomb_party_join_v1(pool, channel, b).await.unwrap();
    room_action(pool, channel, b).await;
    graphite_services::room_action_v1(pool, channel, a, RoomAction::Lock(true))
        .await
        .unwrap();
    bomb_party_start_v1(pool, channel, a).await.unwrap();
    bomb_party_leave_v1(pool, channel, b).await.unwrap();

    let (_, view) = room_again_v1(pool, channel, a).await.unwrap();
    let players: Vec<u64> = view.players.iter().map(|(player, _)| *player).collect();
    assert_eq!(players, [a, b]);
    assert!(view.locked);
    assert!(matches!(
        bomb_party_join_v1(pool, channel, stranger).await,
        Err(BombError::RoomLocked)
    ));
}

#[tokio::test]
async fn play_again_never_waits_for_somebody_who_is_seated_elsewhere() {
    let Some(store) = test_store().await else {
        return;
    };
    let pool = store.pool();
    let base = unique() + 800;
    let (guild, channel) = (base + 1, base + 2);
    let (a, b, waiting, leaving) = (base + 11, base + 12, base + 13, base + 14);
    bomb_party_create_v1(pool, guild, channel, a, ChainLanguage::English)
        .await
        .unwrap();
    bomb_party_join_v1(pool, channel, b).await.unwrap();
    room_action(pool, channel, b).await;
    bomb_party_start_v1(pool, channel, a).await.unwrap();
    for user in [waiting, leaving] {
        room_wait_v1(pool, channel, user).await.unwrap();
    }
    bomb_party_leave_v1(pool, channel, b).await.unwrap();

    // Another room is giving `leaving` a seat, which ends their waiting here. If this room waited
    // for that, two rooms doing it to each other would block for good.
    let mut elsewhere = PgStore::connect_with(&std::env::var("DATABASE_URL").unwrap(), 1)
        .await
        .unwrap()
        .pool()
        .begin()
        .await
        .unwrap();
    sqlx::query("DELETE FROM minigame_match_queue WHERE discord_user_id = $1")
        .bind(i64::try_from(leaving).unwrap())
        .execute(&mut *elsewhere)
        .await
        .unwrap();
    let again = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        room_again_v1(pool, channel, a),
    )
    .await
    .expect("the room does not wait");
    assert_eq!(again.unwrap().1.queued, [waiting]);
    elsewhere.commit().await.unwrap();
    let view = room_view_v1(pool, channel).await.unwrap();
    assert_eq!(view.queued, [waiting]);
    graphite_services::room_action_v1(pool, channel, a, RoomAction::Close)
        .await
        .unwrap();
}

/// Plays one game in a locked room twice, with a restart of the bot in the middle.
macro_rules! play_twice {
    ($pool:ident, $base:ident, $created:expr, $join:ident, $start:ident, $load:ident) => {{
        $base += 100;
        $created.await.unwrap();
        for player in 1..=3 {
            graphite_services::$join($pool, $base, $base + player)
                .await
                .unwrap();
            room_action($pool, $base, $base + player).await;
        }
        graphite_services::room_action_v1($pool, $base, $base, RoomAction::Lock(true))
            .await
            .unwrap();
        for round in 0..2 {
            graphite_services::$start($pool, $base, $base)
                .await
                .unwrap_or_else(|error| panic!("round {round}: {error}"));
            graphite_services::$load($pool).await.unwrap();
            finish($pool, $base).await;
            let (_, view) = room_again_v1($pool, $base, $base).await.unwrap();
            let mut players: Vec<u64> = view.players.iter().map(|(player, _)| *player).collect();
            // Some games draw the seats.
            players.sort_unstable();
            assert_eq!(players, [$base, $base + 1, $base + 2, $base + 3]);
            for player in 1..=3 {
                room_action($pool, $base, $base + player).await;
            }
        }
        graphite_services::room_action_v1($pool, $base, $base, RoomAction::Close)
            .await
            .unwrap();
    }};
}

/// Ends the running match of a channel as if it had been played out.
async fn finish(pool: &sqlx::PgPool, channel: u64) {
    let channel = i64::try_from(channel).unwrap();
    sqlx::query(
        "DELETE FROM minigame_player_leases WHERE match_id IN ( \
             SELECT id FROM minigame_matches WHERE channel_id = $1)",
    )
    .bind(channel)
    .execute(pool)
    .await
    .unwrap();
    let ended = sqlx::query(
        "UPDATE minigame_matches SET state = 'SETTLED', ended_at = clock_timestamp() \
          WHERE channel_id = $1 AND state = 'ACTIVE'",
    )
    .bind(channel)
    .execute(pool)
    .await
    .unwrap();
    assert_eq!(ended.rows_affected(), 1);
}

#[tokio::test]
async fn every_game_can_be_played_again_in_a_locked_room() {
    use graphite_services::*;
    let Some(store) = test_store().await else {
        return;
    };
    let pool = store.pool();
    let mut base = unique() + 10_000;
    let english = ChainLanguage::English;
    play_twice!(
        pool,
        base,
        bomb_party_create_v1(pool, base, base, base, english),
        bomb_party_join_v1,
        bomb_party_start_v1,
        bomb_party_load_active_v1
    );
    for class in [TypingClass::Sprint, TypingClass::Endurance] {
        play_twice!(
            pool,
            base,
            race_create_v1(pool, base, base, base, english, class),
            race_join_v1,
            race_start_v1,
            race_load_active_v1
        );
        play_twice!(
            pool,
            base,
            relay_create_v1(pool, base, base, base, english, class),
            relay_join_v1,
            relay_start_v1,
            relay_load_active_v1
        );
    }
    for mode in [WordleRoomMode::CoOp, WordleRoomMode::Race] {
        play_twice!(
            pool,
            base,
            wordle_room_create_v1(pool, base, base, base, mode),
            wordle_room_join_v1,
            wordle_room_start_v1,
            wordle_room_load_active_v1
        );
    }
    for mode in [HangmanRoomMode::CoOp, HangmanRoomMode::Race] {
        play_twice!(
            pool,
            base,
            hangman_room_create_v1(pool, base, base, base, mode),
            hangman_room_join_v1,
            hangman_room_start_v1,
            hangman_room_load_active_v1
        );
    }
    for mode in [MathRoomMode::CoOp, MathRoomMode::Room] {
        play_twice!(
            pool,
            base,
            math_room_create_v1(pool, base, base, base, mode, None, MathProfile::Fractions),
            math_room_join_v1,
            math_room_start_v1,
            math_room_load_active_v1
        );
    }
    for mode in [GuessrRoomMode::CoOp, GuessrRoomMode::Room] {
        let options = (mode, GuessrLanguage::Vietnamese, GuessrDifficulty::Hard);
        play_twice!(
            pool,
            base,
            guessr_room_create_v1(pool, base, base, base, options),
            guessr_room_join_v1,
            guessr_room_start_v1,
            guessr_room_load_active_v1
        );
    }
    for mode in [
        TriviaRoomMode::CoOp,
        TriviaRoomMode::Room,
        TriviaRoomMode::Team,
    ] {
        let options = (mode, TriviaLanguage::English, TriviaDifficulty::Easy);
        play_twice!(
            pool,
            base,
            trivia_room_create_v1(pool, base, base, base, options, None),
            trivia_room_join_v1,
            trivia_room_start_v1,
            trivia_room_load_active_v1
        );
    }
    play_twice!(
        pool,
        base,
        truths_create_v1(pool, base, base, base, Some(60), None),
        truths_join_v1,
        truths_start_v1,
        bomb_party_load_active_v1
    );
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

    // The database was away for a minute while the bot kept running.
    let channel = operator + 1;
    bomb_party_create_v1(pool, operator, channel, operator, ChainLanguage::English)
        .await
        .unwrap();
    let left = || async {
        sqlx::query_scalar::<_, f64>(
            "SELECT EXTRACT(EPOCH FROM (lobby_expires_at - clock_timestamp()))::float8 \
               FROM minigame_matches WHERE channel_id = $1",
        )
        .bind(i64::try_from(channel).unwrap())
        .fetch_one(pool)
        .await
        .unwrap()
    };
    let before = left().await;
    sqlx::query("UPDATE minigame_system SET heartbeat_at = clock_timestamp() - interval '60 s'")
        .execute(pool)
        .await
        .unwrap();
    let away = sqlx::PgPool::connect_lazy("postgres://nobody@127.0.0.1:1/none").unwrap();
    away.close().await;
    minigames_heartbeat_v1(&away).await.unwrap_err();
    minigames_heartbeat_v1(pool).await.unwrap();
    let after = left().await;
    assert!(after - before > 50.0, "{before} {after}");
    minigames_heartbeat_v1(pool).await.unwrap();
    assert!(left().await <= after);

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
