use std::time::Duration;

use graphite_services::{
    BombError, MathProfile, MathRoomEvent, MathRoomMode, RoomInput, math_coop_message_v1,
    math_coop_skip_v1, math_room_create_v1, math_room_input_v1, math_room_join_v1,
    math_room_leave_v1, math_room_start_v1, math_room_sweep_v1,
};
use graphite_store::PgStore;
use uuid::Uuid;

fn unique() -> u64 {
    u64::try_from(Uuid::now_v7().as_u128() >> 70).unwrap() * 1_000
}

/// Solves a statement of the form `a + b`, `a - b` or `a × b` independently of the generator.
fn solve(statement: &str) -> i64 {
    // Algebra: "ax + b = c, x = ?".
    if let Some(equation) = statement.strip_suffix(", x = ?") {
        let (left, total) = equation.split_once(" = ").unwrap();
        let (factor, extra) = left.split_once("x + ").unwrap();
        let [total, factor, extra] = [total, factor, extra].map(|n| n.parse::<i64>().unwrap());
        return (total - extra) / factor;
    }
    let parts: Vec<&str> = statement.split(' ').collect();
    let (a, b): (i64, i64) = (parts[0].parse().unwrap(), parts[2].parse().unwrap());
    match parts[1] {
        "+" => a + b,
        "-" => a - b,
        _ => a * b,
    }
}

async fn wait(millis: u64) {
    tokio::time::sleep(Duration::from_millis(millis)).await;
}

fn problem_of(events: &[MathRoomEvent]) -> String {
    events
        .iter()
        .find_map(|event| match event {
            MathRoomEvent::Started { first, .. } => first.clone(),
            MathRoomEvent::CoopSolved { next, .. } | MathRoomEvent::CoopSkipped { next } => {
                Some(next.clone())
            }
            _ => None,
        })
        .unwrap()
}

#[tokio::test]
async fn math_coop_shares_a_stream_with_majority_skips() {
    let Some(store) = test_store().await else {
        return;
    };
    let pool = store.pool();
    let base = unique();
    let (guild, channel) = (base + 1, base + 2);
    let (a, b, c) = (base + 11, base + 12, base + 13);

    assert!(matches!(
        math_room_create_v1(
            pool,
            guild,
            channel,
            a,
            MathRoomMode::CoOp,
            Some(29),
            MathProfile::Arithmetic
        )
        .await,
        Err(BombError::BadStatement(_))
    ));
    math_room_create_v1(
        pool,
        guild,
        channel,
        a,
        MathRoomMode::CoOp,
        Some(30),
        MathProfile::Algebra,
    )
    .await
    .unwrap();
    math_room_join_v1(pool, channel, b).await.unwrap();
    ready(pool, channel, b).await;
    math_room_join_v1(pool, channel, c).await.unwrap();
    ready(pool, channel, c).await;
    let started = math_room_start_v1(pool, channel, a).await.unwrap();
    let mut problem = problem_of(&started);

    wait(450).await;
    // A wrong answer is silent; the right one by another teammate advances the shared stream.
    assert!(
        math_coop_message_v1(pool, channel, b, 1, "-999999")
            .await
            .unwrap()
            .is_empty()
    );
    let solved = math_coop_message_v1(pool, channel, c, 2, &solve(&problem).to_string())
        .await
        .unwrap();
    assert!(matches!(
        solved.as_slice(),
        [MathRoomEvent::CoopSolved { correct: 1, .. }]
    ));
    problem = problem_of(&solved);
    // Non-members and chat are ignored.
    assert!(
        math_coop_message_v1(pool, channel, base + 99, 3, "5")
            .await
            .unwrap()
            .is_empty()
    );

    // A skip needs 2 s on screen, then a strict majority (2 of 3).
    assert!(matches!(
        math_coop_skip_v1(pool, channel, a).await,
        Err(BombError::BadStatement(_))
    ));
    wait(2_100).await;
    let vote = math_coop_skip_v1(pool, channel, a).await.unwrap();
    assert!(matches!(
        vote.as_slice(),
        [MathRoomEvent::SkipVote {
            votes: 1,
            needed: 2
        }]
    ));
    let repeat = math_coop_skip_v1(pool, channel, a).await.unwrap();
    assert!(matches!(
        repeat.as_slice(),
        [MathRoomEvent::SkipVote { votes: 1, .. }]
    ));
    let skipped = math_coop_skip_v1(pool, channel, b).await.unwrap();
    assert!(matches!(
        skipped.as_slice(),
        [MathRoomEvent::CoopSkipped { .. }]
    ));
    assert_ne!(problem_of(&skipped), problem);

    // The deadline settles the shared score.
    sqlx::query(
        "UPDATE minigame_math_room SET deadline = clock_timestamp() - interval '1 second' \
          WHERE match_id = (SELECT id FROM minigame_matches WHERE channel_id = $1 \
                             AND state = 'ACTIVE')",
    )
    .bind(i64::try_from(channel).unwrap())
    .execute(pool)
    .await
    .unwrap();
    let posts = math_room_sweep_v1(pool).await.unwrap();
    assert!(posts.iter().any(|(posted, event)| *posted == channel
        && matches!(
            event,
            MathRoomEvent::CoopSettled {
                correct: 1,
                mistakes: 1,
                skips: 1
            }
        )));
}

#[tokio::test]
async fn math_room_keeps_boards_independent_and_ranks_deterministically() {
    let Some(store) = test_store().await else {
        return;
    };
    let pool = store.pool();
    let base = unique();
    let (guild, channel) = (base + 1, base + 2);
    let (a, b, c) = (base + 11, base + 12, base + 13);

    math_room_create_v1(
        pool,
        guild,
        channel,
        a,
        MathRoomMode::Room,
        None,
        MathProfile::Arithmetic,
    )
    .await
    .unwrap();
    for user in [b, c] {
        math_room_join_v1(pool, channel, user).await.unwrap();
        ready(pool, channel, user).await;
    }
    math_room_start_v1(pool, channel, a).await.unwrap();

    // Every player starts from the same first problem.
    let first_a = math_room_input_v1(pool, a, RoomInput::Show).await.unwrap();
    let first_b = math_room_input_v1(pool, b, RoomInput::Show).await.unwrap();
    assert_eq!(first_a.problem, first_b.problem);
    assert!(first_a.seconds_left > 55);

    // Too fast is refused; then A solves two, B solves one with a mistake, C leaves.
    assert!(matches!(
        math_room_input_v1(pool, a, RoomInput::Answer(1)).await,
        Err(BombError::BadStatement(_))
    ));
    wait(450).await;
    let mut problem_a = first_a.problem.clone();
    for _ in 0..2 {
        let step = math_room_input_v1(pool, a, RoomInput::Answer(solve(&problem_a)))
            .await
            .unwrap();
        assert_eq!(step.accepted, Some(true));
        problem_a = step.problem;
        wait(450).await;
    }
    let wrong = math_room_input_v1(pool, b, RoomInput::Answer(solve(&first_b.problem) + 1))
        .await
        .unwrap();
    assert_eq!(wrong.accepted, Some(false));
    assert_eq!(wrong.problem, first_b.problem);
    let right = math_room_input_v1(pool, b, RoomInput::Answer(solve(&first_b.problem)))
        .await
        .unwrap();
    assert_eq!((right.accepted, right.correct), (Some(true), 1));
    // B's board advanced independently of A's.
    assert_eq!(
        math_room_input_v1(pool, a, RoomInput::Show)
            .await
            .unwrap()
            .correct,
        2
    );
    // An individual skip works after 2 s and never needs a vote.
    wait(2_100).await;
    let skip = math_room_input_v1(pool, b, RoomInput::Skip).await.unwrap();
    assert_eq!(skip.correct, 1);
    math_room_leave_v1(pool, channel, c).await.unwrap();
    assert!(matches!(
        math_room_input_v1(pool, c, RoomInput::Show).await,
        Err(BombError::NoActiveMatch)
    ));

    sqlx::query(
        "UPDATE minigame_math_room SET deadline = clock_timestamp() - interval '1 second' \
          WHERE match_id = (SELECT id FROM minigame_matches WHERE channel_id = $1 \
                             AND state = 'ACTIVE')",
    )
    .bind(i64::try_from(channel).unwrap())
    .execute(pool)
    .await
    .unwrap();
    let posts = math_room_sweep_v1(pool).await.unwrap();
    let ranking = posts
        .iter()
        .find_map(|(posted, event)| match event {
            MathRoomEvent::RoomSettled { ranking } if *posted == channel => Some(ranking.clone()),
            _ => None,
        })
        .unwrap();
    // The forfeited player is not ranked; A (2 correct) beats B (1 correct, 1 mistake).
    assert_eq!(ranking, vec![(a, 2, 0, false), (b, 1, 1, false)]);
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
