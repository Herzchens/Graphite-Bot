use graphite_services::{
    ReportCategory, ReportError, ReportOutcome, TruthsEvent, report_close_v1, report_get_v1,
    report_hold_v1, report_truths_v1, reports_open_v1, reports_purge_v1, truths_create_v1,
    truths_join_v1, truths_start_v1, truths_submit_v1,
};
use graphite_store::PgStore;
use uuid::Uuid;

fn unique() -> u64 {
    u64::try_from(Uuid::now_v7().as_u128() >> 70).unwrap() * 1_000
}

#[tokio::test]
async fn reports_are_private_deduplicated_limited_and_retained_for_thirty_days() {
    let Some(store) = test_store().await else {
        return;
    };
    let pool = store.pool();
    let base = unique();
    let (guild, channel) = (base + 1, base + 2);
    let (a, b, c) = (base + 11, base + 12, base + 13);
    let spectator = base + 20;
    let operator = base + 30;

    truths_create_v1(pool, guild, channel, a, None, None)
        .await
        .unwrap();
    truths_join_v1(pool, channel, b).await.unwrap();
    ready(pool, channel, b).await;
    truths_join_v1(pool, channel, c).await.unwrap();
    ready(pool, channel, c).await;

    // Nothing to report before statements exist.
    assert!(matches!(
        report_truths_v1(pool, channel, b, ReportCategory::Spam, "").await,
        Err(ReportError::NothingToReport)
    ));
    let started = truths_start_v1(pool, channel, a).await.unwrap();
    let [TruthsEvent::Started { order, author }] = started.events.as_slice() else {
        panic!("expected a start event");
    };
    let voter = order.iter().copied().find(|id| id != author).unwrap();
    assert!(matches!(
        report_truths_v1(pool, channel, voter, ReportCategory::Spam, "").await,
        Err(ReportError::NothingToReport)
    ));
    let lines = ["I own a cat", "I have visited Mars", "I like tea"];
    truths_submit_v1(pool, *author, lines, 2).await.unwrap();

    // The author cannot report themselves; bad notes are refused.
    assert!(matches!(
        report_truths_v1(pool, channel, *author, ReportCategory::Other, "").await,
        Err(ReportError::OwnContent)
    ));
    assert!(matches!(
        report_truths_v1(
            pool,
            channel,
            voter,
            ReportCategory::Other,
            &"x".repeat(301)
        )
        .await,
        Err(ReportError::BadNote)
    ));
    let first = report_truths_v1(pool, channel, voter, ReportCategory::Harassment, "rude")
        .await
        .unwrap();
    assert!(matches!(
        report_truths_v1(pool, channel, voter, ReportCategory::Spam, "").await,
        Err(ReportError::Duplicate)
    ));
    // A spectator outside the match may report the same round.
    let second = report_truths_v1(pool, channel, spectator, ReportCategory::Privacy, "")
        .await
        .unwrap();
    assert_ne!(first, second);

    let report = report_get_v1(pool, first).await.unwrap();
    assert_eq!(report.reporter_role, "PARTICIPANT");
    assert_eq!(report.author, *author);
    assert_eq!(report.evidence.len(), 3);
    assert_eq!(
        report_get_v1(pool, second).await.unwrap().reporter_role,
        "SPECTATOR"
    );

    // Daily rate limit: five filings per reporter per 24 hours.
    sqlx::query(
        "INSERT INTO content_reports (source, match_id, round_seat, guild_id, channel_id, \
                author_discord, reporter_discord, reporter_role, category, evidence) \
         SELECT 'TWO_TRUTHS', gen_random_uuid(), 0, 1, 1, 1, $1, 'SPECTATOR', 'SPAM', ARRAY['x'] \
           FROM generate_series(1, 4)",
    )
    .bind(i64::try_from(spectator).unwrap())
    .execute(pool)
    .await
    .unwrap();
    assert!(matches!(
        report_truths_v1(pool, channel, spectator, ReportCategory::Spam, "").await,
        Err(ReportError::RateLimited)
    ));

    // Humans close reports; closing starts the 30-day retention and cannot repeat.
    assert_eq!(report_get_v1(pool, first).await.unwrap().status, "OPEN");
    assert!(reports_open_v1(pool, 25).await.is_ok());
    let closed = report_close_v1(pool, operator, first, ReportOutcome::Dismissed)
        .await
        .unwrap();
    assert_eq!(closed.status, "DISMISSED");
    assert!(matches!(
        report_close_v1(pool, operator, first, ReportOutcome::Actioned).await,
        Err(ReportError::Closed)
    ));
    let days: f64 = sqlx::query_scalar(
        "SELECT (EXTRACT(EPOCH FROM (retain_until - closed_at)) / 86400)::float8 FROM content_reports \
          WHERE id = $1",
    )
    .bind(first)
    .fetch_one(pool)
    .await
    .unwrap();
    assert!((days - 30.0).abs() < 0.01);

    // Purge only removes closed, unheld, expired evidence.
    report_close_v1(pool, operator, second, ReportOutcome::Actioned)
        .await
        .unwrap();
    report_hold_v1(pool, second, true).await.unwrap();
    sqlx::query(
        "UPDATE content_reports SET retain_until = clock_timestamp() - interval '1 second' \
          WHERE id = ANY($1)",
    )
    .bind(vec![first, second])
    .execute(pool)
    .await
    .unwrap();
    reports_purge_v1(pool).await.unwrap();
    assert!(matches!(
        report_get_v1(pool, first).await,
        Err(ReportError::NotFound)
    ));
    assert_eq!(
        report_get_v1(pool, second).await.unwrap().status,
        "ACTIONED"
    );
    report_hold_v1(pool, second, false).await.unwrap();
    reports_purge_v1(pool).await.unwrap();
    assert!(matches!(
        report_get_v1(pool, second).await,
        Err(ReportError::NotFound)
    ));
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
