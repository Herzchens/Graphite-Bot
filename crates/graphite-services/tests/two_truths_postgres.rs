use graphite_services::{
    BombError, TruthsEvent, truths_create_v1, truths_join_v1, truths_start_v1, truths_submit_v1,
    truths_sweep_v1, truths_vote_v1,
};
use graphite_store::PgStore;
use uuid::Uuid;

fn unique() -> u64 {
    u64::try_from(Uuid::now_v7().as_u128() >> 70).unwrap() * 1_000
}

async fn due(store: &PgStore, channel: u64) -> Vec<TruthsEvent> {
    sqlx::query(
        "UPDATE minigame_truths_state SET phase_deadline = clock_timestamp() - interval '1 second' \
          WHERE match_id = (SELECT id FROM minigame_matches \
                             WHERE channel_id = $1 AND state = 'ACTIVE')",
    )
    .bind(i64::try_from(channel).unwrap())
    .execute(store.pool())
    .await
    .unwrap();
    truths_sweep_v1(store.pool())
        .await
        .unwrap()
        .into_iter()
        .filter(|(posted, _)| *posted == channel)
        .map(|(_, event)| event)
        .collect()
}

#[tokio::test]
async fn two_truths_scores_a_round_and_skips_silent_authors() {
    let Some(store) = test_store().await else {
        return;
    };
    let pool = store.pool();
    let base = unique();
    let (guild, channel) = (base + 1, base + 2);
    let (a, b, c) = (base + 11, base + 12, base + 13);

    for (author, vote) in [(29, 45), (181, 45), (90, 14), (90, 91)] {
        assert!(matches!(
            truths_create_v1(pool, guild, channel, a, Some(author), Some(vote)).await,
            Err(BombError::BadStatement(_))
        ));
    }
    truths_create_v1(pool, guild, channel, a, Some(180), Some(15))
        .await
        .unwrap();
    truths_join_v1(pool, channel, b).await.unwrap();
    ready(pool, channel, b).await;
    assert!(matches!(
        truths_start_v1(pool, channel, a).await,
        Err(BombError::TooFewPlayers)
    ));
    truths_join_v1(pool, channel, c).await.unwrap();
    ready(pool, channel, c).await;
    let started = truths_start_v1(pool, channel, a).await.unwrap();
    let [TruthsEvent::Started { order, author }] = started.events.as_slice() else {
        panic!("expected a start event");
    };
    let submit_left: f64 = sqlx::query_scalar(
        "SELECT EXTRACT(EPOCH FROM t.phase_deadline - clock_timestamp())::DOUBLE PRECISION \
           FROM minigame_truths_state t JOIN minigame_matches m ON m.id = t.match_id \
          WHERE m.channel_id = $1",
    )
    .bind(i64::try_from(channel).unwrap())
    .fetch_one(pool)
    .await
    .unwrap();
    assert!((170.0..=180.0).contains(&submit_left), "{submit_left}");
    let voters: Vec<u64> = order.iter().copied().filter(|id| id != author).collect();

    // Only the author may write; bad statements are refused before anything changes.
    let lines = ["I own a cat", "I have visited Mars", "I like tea"];
    assert!(matches!(
        truths_submit_v1(pool, voters[0], lines, 2).await,
        Err(BombError::WrongPhase)
    ));
    assert!(matches!(
        truths_submit_v1(pool, *author, ["ping @all", "b", "c"], 1).await,
        Err(BombError::BadStatement(_))
    ));
    let voting = truths_submit_v1(pool, *author, lines, 2).await.unwrap();
    let [TruthsEvent::Voting { statements, .. }] = voting.events.as_slice() else {
        panic!("expected voting");
    };
    let lie = statements
        .iter()
        .position(|text| text == "I have visited Mars")
        .unwrap();
    let wrong = (lie + 1) % 3;

    // The author cannot vote; voters may change their mind until the lock.
    assert!(matches!(
        truths_vote_v1(pool, *author, 1).await,
        Err(BombError::WrongPhase)
    ));
    truths_vote_v1(pool, voters[0], wrong + 1).await.unwrap();
    truths_vote_v1(pool, voters[0], lie + 1).await.unwrap();
    truths_vote_v1(pool, voters[1], wrong + 1).await.unwrap();
    let revealed = due(&store, channel).await;
    let [
        TruthsEvent::Revealed {
            lie: shown_lie,
            fooled,
            correct,
            no_vote,
            ..
        },
    ] = revealed.as_slice()
    else {
        panic!("expected a reveal, got {revealed:?}");
    };
    assert_eq!(
        (*shown_lie, *fooled, *correct, *no_vote),
        (lie + 1, 1, 1, 0)
    );
    let points: Vec<(i64, i32)> = sqlx::query_as(
        "SELECT discord_user_id, points FROM minigame_match_players p \
           JOIN minigame_matches m ON m.id = p.match_id WHERE m.channel_id = $1",
    )
    .bind(i64::try_from(channel).unwrap())
    .fetch_all(pool)
    .await
    .unwrap();
    let points_of = |user: u64| {
        points
            .iter()
            .find(|(id, _)| *id == i64::try_from(user).unwrap())
            .unwrap()
            .1
    };
    assert_eq!(points_of(*author), 1);
    assert_eq!(points_of(voters[0]), 1);
    assert_eq!(points_of(voters[1]), 0);

    // The reveal gives way to the next author, who stays silent and is skipped, and so on.
    assert!(matches!(
        due(&store, channel).await.as_slice(),
        [TruthsEvent::NextAuthor { .. }]
    ));
    assert!(matches!(
        due(&store, channel).await.as_slice(),
        [
            TruthsEvent::AuthorSkipped { .. },
            TruthsEvent::NextAuthor { .. }
        ]
    ));
    let finish = due(&store, channel).await;
    let [
        TruthsEvent::AuthorSkipped { .. },
        TruthsEvent::Finished { ranking },
    ] = finish.as_slice()
    else {
        panic!("expected the match to finish, got {finish:?}");
    };
    assert_eq!(ranking.iter().map(|(_, points)| *points).sum::<i32>(), 2);
    // Leases are released.
    truths_create_v1(pool, guild, channel, a, None, None)
        .await
        .unwrap();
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
