use graphite_services::{
    EventError, EventScope, EventSpec, FishingRarity, ManualFishingSuccessfulProgressionOutcomeV1,
    ModifierFamily, event_bonus_v1, event_cancel_v1, event_create_v1, event_end_v1, event_get_v1,
    event_pause_v1, event_resume_v1, event_schedule_v1, event_start_v1, events_tick_v1,
    set_event_guild_context_v1, settle_manual_fishing_successful_progression_v1,
};
use graphite_store::PgStore;
use uuid::Uuid;

fn unique() -> u64 {
    u64::try_from(Uuid::now_v7().as_u128() >> 70).unwrap() * 1_000
}

fn spec(guild: u64, value_bp: i64, group: &str) -> EventSpec {
    EventSpec {
        name: "Test event".to_owned(),
        scope: EventScope::PartnerGuild(guild),
        family: ModifierFamily::ActivityExp,
        value_bp,
        duration_secs: 3_600,
        automation_allowed: false,
        stack_group: Some(group.to_owned()),
    }
}

async fn bonus(
    store: &PgStore,
    guild: Option<u64>,
    family: ModifierFamily,
    automation: bool,
) -> (i64, bool, usize) {
    let mut tx = store.pool().begin().await.unwrap();
    if let Some(guild) = guild {
        set_event_guild_context_v1(&mut tx, guild).await.unwrap();
    }
    let result = event_bonus_v1(&mut tx, family, automation).await.unwrap();
    tx.rollback().await.unwrap();
    (
        result.applied_bp,
        result.cap_applied,
        result.event_ids.len(),
    )
}

#[tokio::test]
async fn lifecycle_validation_and_transitions() {
    let Some(store) = test_store().await else {
        return;
    };
    let pool = store.pool();
    let (guild, operator) = (unique() + 1, unique() + 2);

    assert!(matches!(
        event_create_v1(pool, operator, &spec(guild, 7_501, "g")).await,
        Err(EventError::BadValue)
    ));
    let mut bad = spec(guild, 100, "g");
    bad.family = ModifierFamily::MoneyReward;
    assert!(matches!(
        event_create_v1(pool, operator, &bad).await,
        Err(EventError::UnsupportedFamily)
    ));
    bad = spec(guild, 100, "g");
    bad.duration_secs = 30;
    assert!(matches!(
        event_create_v1(pool, operator, &bad).await,
        Err(EventError::BadDuration)
    ));

    let event = event_create_v1(pool, operator, &spec(guild, 1_000, "g"))
        .await
        .unwrap();
    assert_eq!(event.state, "DRAFT");
    assert!(matches!(
        event_pause_v1(pool, event.id).await,
        Err(EventError::InvalidTransition)
    ));
    // A scheduled event opens on the first tick after its time and keeps its full length.
    event_schedule_v1(pool, event.id, 0).await.unwrap();
    // Any shard's tick may open it first, so only the resulting state is asserted.
    events_tick_v1(pool).await.unwrap();
    let active = event_get_v1(pool, event.id).await.unwrap();
    assert_eq!(active.state, "ACTIVE");
    assert!(active.seconds_left.unwrap() > 3_590);
    // Pausing keeps the unused time and stops the clock.
    let paused = event_pause_v1(pool, event.id).await.unwrap();
    assert_eq!(paused.state, "PAUSED");
    assert!(paused.seconds_left.unwrap() > 3_590);
    assert_eq!(
        bonus(&store, Some(guild), ModifierFamily::ActivityExp, false)
            .await
            .0,
        0
    );
    event_resume_v1(pool, event.id).await.unwrap();
    let ended = event_end_v1(pool, event.id).await.unwrap();
    assert_eq!(ended.state, "ENDED");
    assert!(matches!(
        event_start_v1(pool, event.id).await,
        Err(EventError::InvalidTransition)
    ));
    assert!(matches!(
        event_cancel_v1(pool, event.id).await,
        Err(EventError::InvalidTransition)
    ));
    assert!(matches!(
        event_get_v1(pool, i64::MAX).await,
        Err(EventError::NotFound)
    ));

    // Expiry ends an active event on the next tick.
    let short = event_create_v1(pool, operator, &spec(guild, 1_000, "g"))
        .await
        .unwrap();
    event_start_v1(pool, short.id).await.unwrap();
    sqlx::query(
        "UPDATE events SET ends_at = clock_timestamp() - interval '1 second' WHERE id = $1",
    )
    .bind(short.id)
    .execute(pool)
    .await
    .unwrap();
    assert!(
        events_tick_v1(pool)
            .await
            .unwrap()
            .ended
            .contains(&short.id)
    );
}

#[tokio::test]
async fn concurrent_events_share_one_capped_bucket_and_respect_scope() {
    let Some(store) = test_store().await else {
        return;
    };
    let pool = store.pool();
    let (guild, other, operator) = (unique() + 1, unique() + 5, unique() + 2);
    for (value, group) in [(5_000, "a"), (4_000, "b"), (1_000, "b")] {
        let event = event_create_v1(pool, operator, &spec(guild, value, group))
            .await
            .unwrap();
        event_start_v1(pool, event.id).await.unwrap();
    }
    // 5,000 + max(4,000, 1,000) = 9,000 is clamped to the Activity EXP cap of 7,500.
    let (applied, capped, count) =
        bonus(&store, Some(guild), ModifierFamily::ActivityExp, false).await;
    assert_eq!((applied, capped, count), (7_500, true, 3));
    // Another guild, or no guild context, never receives a Partner event.
    assert_eq!(
        bonus(&store, Some(other), ModifierFamily::ActivityExp, false)
            .await
            .0,
        0
    );
    assert_eq!(
        bonus(&store, None, ModifierFamily::ActivityExp, false)
            .await
            .0,
        0
    );
    // Partner events never reach automation, and other families are untouched.
    assert_eq!(
        bonus(&store, Some(guild), ModifierFamily::ActivityExp, true)
            .await
            .0,
        0
    );
    assert_eq!(
        bonus(&store, Some(guild), ModifierFamily::ActionSpeed, false)
            .await
            .0,
        0
    );
}

#[tokio::test]
async fn downtime_extends_active_events_and_cancel_keeps_committed_rewards() {
    let Some(store) = test_store().await else {
        return;
    };
    let pool = store.pool();
    let (guild, operator) = (unique() + 1, unique() + 2);
    let event = event_create_v1(pool, operator, &spec(guild, 5_000, "g"))
        .await
        .unwrap();
    event_start_v1(pool, event.id).await.unwrap();
    let before: f64 =
        sqlx::query_scalar("SELECT EXTRACT(EPOCH FROM ends_at)::float8 FROM events WHERE id = $1")
            .bind(event.id)
            .fetch_one(pool)
            .await
            .unwrap();

    // Ten minutes without any heartbeat is downtime and is added to every active event.
    sqlx::query("UPDATE event_clock SET last_beat = clock_timestamp() - interval '10 minutes'")
        .execute(pool)
        .await
        .unwrap();
    // A parallel test's tick may consume the gap first, so assert on this event, not on the tick.
    events_tick_v1(pool).await.unwrap();
    let after: f64 =
        sqlx::query_scalar("SELECT EXTRACT(EPOCH FROM ends_at)::float8 FROM events WHERE id = $1")
            .bind(event.id)
            .fetch_one(pool)
            .await
            .unwrap();
    assert!(after - before >= 599.0);
    assert!(event_get_v1(pool, event.id).await.unwrap().compensated_secs >= 600);

    // A manual Fishing settlement inside the guild gets +50% Activity EXP (9 -> 14, half-up).
    let nonce = Uuid::now_v7();
    let player_id = seed_player(&store, positive_snowflake(nonce)).await;
    let operation_id = seed_operation(&store, player_id, nonce).await;
    let outcome = ManualFishingSuccessfulProgressionOutcomeV1::Fish {
        landed_rarities: vec![FishingRarity::Common, FishingRarity::Mythic],
    };
    let mut tx = pool.begin().await.unwrap();
    set_event_guild_context_v1(&mut tx, guild).await.unwrap();
    let receipt =
        settle_manual_fishing_successful_progression_v1(&mut tx, operation_id, player_id, &outcome)
            .await
            .unwrap();
    assert_eq!(receipt.base_activity_xp, 9);
    assert_eq!(receipt.activity_xp.amount, 14);
    sqlx::query("UPDATE operations SET state = 'COMMITTED', committed_at = now() WHERE id = $1")
        .bind(operation_id)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    // Cancelling the event never claws back what was committed.
    event_cancel_v1(pool, event.id).await.unwrap();
    let points: i64 = sqlx::query_scalar(
        "SELECT activity_xp_points FROM player_progression WHERE player_id = $1",
    )
    .bind(player_id)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(points, 14);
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

async fn seed_player(store: &PgStore, discord_user_id: i64) -> Uuid {
    let player_id = Uuid::now_v7();
    sqlx::query("INSERT INTO players (id, discord_user_id) VALUES ($1, $2)")
        .bind(player_id)
        .bind(discord_user_id)
        .execute(store.pool())
        .await
        .unwrap();
    sqlx::query("INSERT INTO player_balances (player_id) VALUES ($1)")
        .bind(player_id)
        .execute(store.pool())
        .await
        .unwrap();
    player_id
}

async fn seed_operation(store: &PgStore, player_id: Uuid, nonce: Uuid) -> Uuid {
    let operation_id = Uuid::now_v7();
    let discord_user_id: i64 =
        sqlx::query_scalar("SELECT discord_user_id FROM players WHERE id = $1")
            .bind(player_id)
            .fetch_one(store.pool())
            .await
            .unwrap();
    sqlx::query(
        "INSERT INTO operations (id, external_request_key, actor_discord_user_id, player_id, kind, state, policy_version, request_hash, rng_root) VALUES ($1, $2, $3, $4, 'MANUAL_FISHING_PROGRESSION_TEST', 'PENDING', 1, $5, $6)",
    )
    .bind(operation_id)
    .bind(format!("test:events:{nonce}:{operation_id}"))
    .bind(discord_user_id)
    .bind(player_id)
    .bind([131_u8; 32].as_slice())
    .bind([137_u8; 32].as_slice())
    .execute(store.pool())
    .await
    .unwrap();
    operation_id
}

fn positive_snowflake(nonce: Uuid) -> i64 {
    let raw = u64::from_be_bytes(nonce.as_bytes()[..8].try_into().unwrap());
    i64::try_from((raw % 7_999_999_999_999_999_000_u64).saturating_add(1)).unwrap()
}
