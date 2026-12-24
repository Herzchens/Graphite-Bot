use graphite_content::packs::trivia_items;
use graphite_services::{
    BombError, TriviaDifficulty, TriviaLanguage, TriviaRoomEvent, TriviaRoomMode,
    trivia_room_answer_v1, trivia_room_create_v1, trivia_room_join_v1, trivia_room_leave_v1,
    trivia_room_start_v1, trivia_room_sweep_v1,
};
use graphite_store::PgStore;
use uuid::Uuid;

fn unique() -> u64 {
    u64::try_from(Uuid::now_v7().as_u128() >> 70).unwrap() * 1_000
}

async fn answer(store: &PgStore, channel: u64) -> String {
    let id: String = sqlx::query_scalar(
        "SELECT t.item_id FROM minigame_trivia_room t JOIN minigame_matches m ON m.id = t.match_id \
          WHERE m.channel_id = $1 AND m.state = 'ACTIVE'",
    )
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

async fn expire(store: &PgStore, channel: u64) {
    sqlx::query(
        "UPDATE minigame_trivia_room SET deadline = clock_timestamp() - interval '1 second' \
          WHERE match_id = (SELECT id FROM minigame_matches WHERE channel_id = $1 AND state = 'ACTIVE')",
    )
    .bind(i64::try_from(channel).unwrap())
    .execute(store.pool())
    .await
    .unwrap();
}

async fn lobby(store: &PgStore, mode: TriviaRoomMode, players: &[u64]) -> (u64, Vec<u64>) {
    let pool = store.pool();
    let base = unique();
    let (guild, channel) = (base + 1, base + 2);
    let users: Vec<u64> = (0..players.len() as u64).map(|n| base + 10 + n).collect();
    trivia_room_create_v1(
        pool,
        guild,
        channel,
        users[0],
        (mode, TriviaLanguage::English, TriviaDifficulty::Easy),
        None,
    )
    .await
    .unwrap();
    for user in &users[1..] {
        trivia_room_join_v1(pool, channel, *user).await.unwrap();
        ready(pool, channel, *user).await;
    }
    (channel, users)
}

#[tokio::test]
async fn a_room_is_won_by_first_correct_answers() {
    let Some(store) = test_store().await else {
        return;
    };
    let pool = store.pool();
    let (channel, users) = lobby(&store, TriviaRoomMode::Room, &[0, 0]).await;
    let (a, b) = (users[0], users[1]);
    assert!(matches!(
        trivia_room_start_v1(pool, channel, b).await,
        Err(BombError::NotOwner)
    ));
    let started = trivia_room_start_v1(pool, channel, a).await.unwrap();
    assert!(matches!(
        started.as_slice(),
        [TriviaRoomEvent::Question {
            round: 1,
            rounds: 5,
            sudden: false,
            seconds: 25,
            ..
        }]
    ));
    assert!(
        trivia_room_answer_v1(pool, channel, a, 2, "not it at all")
            .await
            .unwrap()
            .is_empty()
    );
    let mut message = 10;
    let mut last = Vec::new();
    for round in 1..=5 {
        let right = answer(&store, channel).await;
        message += 1;
        let who = if round == 5 { b } else { a };
        last = trivia_room_answer_v1(pool, channel, who, message, &right)
            .await
            .unwrap();
        assert!(matches!(
            last.first(),
            Some(TriviaRoomEvent::RoundSolved { .. })
        ));
    }
    // a wins 4-1, so there is no sudden death.
    let Some(TriviaRoomEvent::Settled { scores, tied, .. }) = last.last() else {
        panic!("the fifth round settles the room: {last:?}");
    };
    assert_eq!((scores[0], scores[1], *tied), ((a, 4), (b, 1), false));
    let winner: Option<i64> = sqlx::query_scalar(
        "SELECT winner_discord FROM minigame_matches WHERE channel_id = $1 AND state = 'SETTLED'",
    )
    .bind(i64::try_from(channel).unwrap())
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(winner, Some(i64::try_from(a).unwrap()));
}

#[tokio::test]
async fn an_outsider_who_posts_the_answer_voids_the_question_at_most_twice() {
    let Some(store) = test_store().await else {
        return;
    };
    let pool = store.pool();
    let (channel, users) = lobby(&store, TriviaRoomMode::Room, &[0, 0]).await;
    let (a, outsider) = (users[0], users[0] + 500);
    trivia_room_start_v1(pool, channel, a).await.unwrap();
    let say = async |who: u64, message: u64, text: &str| {
        trivia_room_answer_v1(pool, channel, who, message, text)
            .await
            .unwrap()
    };
    assert!(say(outsider, 1, "not it at all").await.is_empty());
    for message in [2, 3] {
        let leaked = answer(&store, channel).await;
        let events = say(outsider, message, &leaked).await;
        let [
            TriviaRoomEvent::QuestionVoided {
                player,
                answer: shown,
            },
            TriviaRoomEvent::Question {
                round: 1,
                sudden: false,
                seconds: 25,
                ..
            },
        ] = events.as_slice()
        else {
            panic!("the question is replaced inside the same round: {events:?}");
        };
        assert_eq!((*player, shown), (outsider, &leaked));
        // Discord can deliver the same message twice.
        assert!(say(outsider, message, &leaked).await.is_empty());
    }
    // Nobody can stop a match for good.
    let right = answer(&store, channel).await;
    assert!(say(outsider, 4, &right).await.is_empty());
    let solved = say(a, 5, &right).await;
    assert!(matches!(
        solved.as_slice(),
        [
            TriviaRoomEvent::RoundSolved { .. },
            TriviaRoomEvent::Question { round: 2, .. }
        ]
    ));
}

#[tokio::test]
async fn an_outsider_changes_nothing_in_coop_and_a_voided_team_question_gives_new_tries() {
    let Some(store) = test_store().await else {
        return;
    };
    let pool = store.pool();
    let (channel, users) = lobby(&store, TriviaRoomMode::CoOp, &[0, 0]).await;
    trivia_room_start_v1(pool, channel, users[0]).await.unwrap();
    let right = answer(&store, channel).await;
    assert!(
        trivia_room_answer_v1(pool, channel, users[0] + 500, 1, &right)
            .await
            .unwrap()
            .is_empty()
    );

    let (channel, users) = lobby(&store, TriviaRoomMode::Team, &[0, 0, 0, 0]).await;
    trivia_room_start_v1(pool, channel, users[0]).await.unwrap();
    for message in 1..=3 {
        trivia_room_answer_v1(pool, channel, users[1], message, "nope")
            .await
            .unwrap();
    }
    let leaked = answer(&store, channel).await;
    let events = trivia_room_answer_v1(pool, channel, users[0] + 500, 4, &leaked)
        .await
        .unwrap();
    assert!(matches!(
        events.first(),
        Some(TriviaRoomEvent::QuestionVoided { .. })
    ));
    let right = answer(&store, channel).await;
    let solved = trivia_room_answer_v1(pool, channel, users[1], 5, &right)
        .await
        .unwrap();
    assert!(matches!(
        solved.first(),
        Some(TriviaRoomEvent::RoundSolved { .. })
    ));
}

#[tokio::test]
async fn a_tied_room_plays_sudden_death_between_the_leaders_only() {
    let Some(store) = test_store().await else {
        return;
    };
    let pool = store.pool();
    let (channel, users) = lobby(&store, TriviaRoomMode::Room, &[0, 0, 0]).await;
    let (a, b, c) = (users[0], users[1], users[2]);
    trivia_room_start_v1(pool, channel, a).await.unwrap();
    let mut message = 0;
    // a and b trade rounds 1-2 and c takes none; rounds 3-4 time out; round 5 times out too: 1-1-0.
    for who in [a, b] {
        message += 1;
        let right = answer(&store, channel).await;
        trivia_room_answer_v1(pool, channel, who, message, &right)
            .await
            .unwrap();
    }
    for _ in 0..3 {
        expire(&store, channel).await;
        trivia_room_sweep_v1(pool).await.unwrap();
    }
    let sudden: i16 = sqlx::query_scalar(
        "SELECT round FROM minigame_trivia_room t JOIN minigame_matches m ON m.id = t.match_id \
          WHERE m.channel_id = $1 AND m.state = 'ACTIVE' AND t.sudden",
    )
    .bind(i64::try_from(channel).unwrap())
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(sudden, 6);
    // c is not tied at the top, so c's correct answer is ignored; b's wins the match.
    let right = answer(&store, channel).await;
    assert!(
        trivia_room_answer_v1(pool, channel, c, 100, &right)
            .await
            .unwrap()
            .is_empty()
    );
    let events = trivia_room_answer_v1(pool, channel, b, 101, &right)
        .await
        .unwrap();
    let Some(TriviaRoomEvent::Settled { scores, tied, .. }) = events.last() else {
        panic!("sudden death settles: {events:?}");
    };
    assert_eq!((scores[0], *tied), ((b, 2), false));
}

#[tokio::test]
async fn a_coop_team_shares_the_score_timeouts_advance_and_leaving_the_last_player_ends_it() {
    let Some(store) = test_store().await else {
        return;
    };
    let pool = store.pool();
    let (channel, users) = lobby(&store, TriviaRoomMode::CoOp, &[0, 0]).await;
    let (a, b) = (users[0], users[1]);
    let started = trivia_room_start_v1(pool, channel, a).await.unwrap();
    assert!(matches!(
        started.as_slice(),
        [TriviaRoomEvent::Question { seconds: 45, .. }]
    ));
    let right = answer(&store, channel).await;
    let solved = trivia_room_answer_v1(pool, channel, b, 1, &right)
        .await
        .unwrap();
    assert!(matches!(
        solved.as_slice(),
        [
            TriviaRoomEvent::RoundSolved { .. },
            TriviaRoomEvent::Question { round: 2, .. }
        ]
    ));
    // A concurrent sweep from another test may consume the timeout, so check the stored round.
    for _ in 0..20 {
        expire(&store, channel).await;
        trivia_room_sweep_v1(pool).await.unwrap();
        let round: i16 = sqlx::query_scalar(
            "SELECT round FROM minigame_trivia_room t JOIN minigame_matches m ON m.id = t.match_id \
              WHERE m.channel_id = $1 AND m.state = 'ACTIVE'",
        )
        .bind(i64::try_from(channel).unwrap())
        .fetch_one(pool)
        .await
        .unwrap();
        if round >= 3 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    trivia_room_leave_v1(pool, channel, a).await.unwrap();
    let last = trivia_room_leave_v1(pool, channel, b).await.unwrap();
    let Some(TriviaRoomEvent::Settled { scores, .. }) = last.last() else {
        panic!("the last player leaving settles: {last:?}");
    };
    assert_eq!(scores.iter().map(|(_, points)| points).sum::<i32>(), 1);
}

#[tokio::test]
async fn team_v_team_needs_equal_teams_limits_submissions_and_scores_for_the_team() {
    let Some(store) = test_store().await else {
        return;
    };
    let pool = store.pool();
    let (channel, users) = lobby(&store, TriviaRoomMode::Team, &[0, 0, 0]).await;
    // Three players cannot make two equal teams.
    assert_eq!(
        trivia_room_start_v1(pool, channel, users[0])
            .await
            .unwrap_err()
            .to_string(),
        "two teams need at least four players"
    );
    let base = users[0] + 20;
    let fourth = base;
    trivia_room_join_v1(pool, channel, fourth).await.unwrap();
    ready(pool, channel, fourth).await;
    let fifth = base + 1;
    trivia_room_join_v1(pool, channel, fifth).await.unwrap();
    ready(pool, channel, fifth).await;
    assert!(
        matches!(
            trivia_room_start_v1(pool, channel, users[0]).await,
            Err(BombError::BadStatement(_))
        ),
        "five players are not two equal teams"
    );
    trivia_room_leave_v1(pool, channel, fifth).await.unwrap();
    let started = trivia_room_start_v1(pool, channel, users[0]).await.unwrap();
    assert!(matches!(
        started.as_slice(),
        [TriviaRoomEvent::Question {
            round: 1,
            seconds: 25,
            ..
        }]
    ));
    let all = [users[0], users[1], users[2], fourth];
    // Seat order alternates the teams: players 0 and 2 are team A, 1 and 3 are team B.
    let (a1, b1, a2) = (all[0], all[1], all[2]);
    let right = answer(&store, channel).await;
    let mut message = 0;
    // Three wrong submissions use up b1's allowance, so the fourth message (the right answer) is ignored.
    for wrong in ["nope", "still no", "never"] {
        message += 1;
        assert!(
            trivia_room_answer_v1(pool, channel, b1, message, wrong)
                .await
                .unwrap()
                .is_empty()
        );
    }
    message += 1;
    assert!(
        trivia_room_answer_v1(pool, channel, b1, message, &right)
            .await
            .unwrap()
            .is_empty()
    );
    // Long chat is not a submission and never counts against a player.
    message += 1;
    assert!(
        trivia_room_answer_v1(
            pool,
            channel,
            a1,
            message,
            "this is a long chat line, not an answer at all"
        )
        .await
        .unwrap()
        .is_empty()
    );
    // a2 answers for team A.
    message += 1;
    let solved = trivia_room_answer_v1(pool, channel, a2, message, &right)
        .await
        .unwrap();
    assert!(matches!(
        solved.as_slice(),
        [
            TriviaRoomEvent::RoundSolved { .. },
            TriviaRoomEvent::Question { round: 2, .. }
        ]
    ));
    // Team B takes the other four rounds: it wins 4-1.
    let mut last = Vec::new();
    for _ in 0..4 {
        let right = answer(&store, channel).await;
        message += 1;
        last = trivia_room_answer_v1(pool, channel, b1, message, &right)
            .await
            .unwrap();
    }
    let Some(TriviaRoomEvent::Settled { scores, tied, .. }) = last.last() else {
        panic!("the fifth round settles the match: {last:?}");
    };
    assert_eq!((scores[0], scores[1], *tied), ((1, 4), (0, 1), false));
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
