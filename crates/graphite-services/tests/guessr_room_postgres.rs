use graphite_content::packs::guessr_items;
use graphite_services::{
    BombError, GuessrDifficulty, GuessrLanguage, GuessrRoomEvent, GuessrRoomMode,
    guessr_room_create_v1, guessr_room_guess_v1, guessr_room_join_v1, guessr_room_leave_v1,
    guessr_room_start_v1, guessr_room_sweep_v1,
};
use graphite_store::PgStore;
use uuid::Uuid;

fn unique() -> u64 {
    u64::try_from(Uuid::now_v7().as_u128() >> 70).unwrap() * 1_000
}

async fn answer(store: &PgStore, channel: u64) -> String {
    let id: String = sqlx::query_scalar(
        "SELECT t.item_id FROM minigame_guessr_room t JOIN minigame_matches m ON m.id = t.match_id \
          WHERE m.channel_id = $1 AND m.state = 'ACTIVE'",
    )
    .bind(i64::try_from(channel).unwrap())
    .fetch_one(store.pool())
    .await
    .unwrap();
    guessr_items()
        .iter()
        .find(|item| item.id == id)
        .unwrap()
        .answer
        .clone()
}

async fn shift(store: &PgStore, channel: u64, opened: &str, deadline: &str) {
    sqlx::query(
        "UPDATE minigame_guessr_room SET opened_at = clock_timestamp() - $2::interval, \
                deadline = clock_timestamp() + $3::interval \
          WHERE match_id = (SELECT id FROM minigame_matches WHERE channel_id = $1 AND state = 'ACTIVE')",
    )
    .bind(i64::try_from(channel).unwrap())
    .bind(opened)
    .bind(deadline)
    .execute(store.pool())
    .await
    .unwrap();
}

async fn lobby(store: &PgStore, mode: GuessrRoomMode, count: usize) -> (u64, Vec<u64>) {
    let pool = store.pool();
    let base = unique();
    let (guild, channel) = (base + 1, base + 2);
    let users: Vec<u64> = (0..count as u64).map(|n| base + 10 + n).collect();
    guessr_room_create_v1(
        pool,
        guild,
        channel,
        users[0],
        (mode, GuessrLanguage::English, GuessrDifficulty::Easy),
    )
    .await
    .unwrap();
    for user in &users[1..] {
        guessr_room_join_v1(pool, channel, *user).await.unwrap();
        ready(pool, channel, *user).await;
    }
    guessr_room_start_v1(pool, channel, users[0]).await.unwrap();
    (channel, users)
}

#[tokio::test]
async fn a_coop_team_has_one_guess_per_round_after_the_discussion_window() {
    let Some(store) = test_store().await else {
        return;
    };
    let pool = store.pool();
    let (channel, users) = lobby(&store, GuessrRoomMode::CoOp, 2).await;
    let (a, b) = (users[0], users[1]);
    assert!(
        matches!(
            guessr_room_guess_v1(pool, a, "anything", false).await,
            Err(BombError::BadStatement(_))
        ),
        "no shared guess inside the first 10 seconds"
    );
    let mut last = Vec::new();
    for round in 1..=5 {
        shift(&store, channel, "11 seconds", "49 seconds").await;
        let right = answer(&store, channel).await;
        // Round 2 is missed on purpose: the team's one guess is wrong.
        let text = if round == 2 {
            "Atlantis"
        } else {
            right.as_str()
        };
        let who = if round % 2 == 0 { b } else { a };
        let guess = guessr_room_guess_v1(pool, who, text, false).await.unwrap();
        assert!(matches!(
            guess.events.first(),
            Some(GuessrRoomEvent::CoopGuess { correct, .. }) if *correct == (round != 2)
        ));
        last = guess.events;
    }
    let Some(GuessrRoomEvent::Settled { scores, .. }) = last.last() else {
        panic!("the fifth round settles the room: {last:?}");
    };
    assert_eq!(scores.iter().map(|(_, points)| points).sum::<i32>(), 4);
}

#[tokio::test]
async fn a_room_keeps_guesses_private_until_everyone_locks_then_reveals_together() {
    let Some(store) = test_store().await else {
        return;
    };
    let pool = store.pool();
    let (channel, users) = lobby(&store, GuessrRoomMode::Room, 3).await;
    let (a, b, c) = (users[0], users[1], users[2]);
    let right = answer(&store, channel).await;
    assert!(
        matches!(
            guessr_room_guess_v1(pool, a, &right, false).await,
            Err(BombError::BadStatement(_))
        ),
        "a public Room guess is refused"
    );
    let first = guessr_room_guess_v1(pool, a, &right, true).await.unwrap();
    assert_eq!(first.events, vec![GuessrRoomEvent::Locked { player: a }]);
    assert!(
        matches!(
            guessr_room_guess_v1(pool, a, &right, true).await,
            Err(BombError::BadStatement(_))
        ),
        "one guess per round"
    );
    guessr_room_guess_v1(pool, b, "Atlantis", true)
        .await
        .unwrap();
    // c leaves, so everyone still in the room has locked and the round reveals.
    let left = guessr_room_leave_v1(pool, channel, c).await.unwrap();
    assert!(matches!(
        left.as_slice(),
        [
            GuessrRoomEvent::Forfeit { .. },
            GuessrRoomEvent::Reveal { .. },
            GuessrRoomEvent::Question { round: 2, .. }
        ]
    ));
    let GuessrRoomEvent::Reveal { guesses, .. } = &left[1] else {
        unreachable!();
    };
    assert_eq!(guesses.len(), 2);
    assert!(
        guesses
            .iter()
            .any(|(player, _, correct)| *player == a && *correct)
    );
    assert!(
        guesses
            .iter()
            .any(|(player, _, correct)| *player == b && !*correct)
    );
    // Round 2: only a guesses; the deadline reveals and a leads the final tally by one.
    let right = answer(&store, channel).await;
    guessr_room_guess_v1(pool, a, &right, true).await.unwrap();
    shift(&store, channel, "61 seconds", "-1 second").await;
    let swept = guessr_room_sweep_v1(pool).await.unwrap();
    assert!(swept.iter().any(|(posted, event)| *posted == channel
        && matches!(event, GuessrRoomEvent::Reveal { guesses, .. } if guesses.len() == 1)));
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
