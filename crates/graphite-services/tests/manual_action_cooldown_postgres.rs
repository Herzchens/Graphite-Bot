use graphite_services::{
    ManualActionCooldownError, ManualActionKind, enforce_and_arm_manual_action_cooldown,
};
use graphite_store::PgStore;
use uuid::Uuid;

#[tokio::test]
async fn cooldown_arms_blocks_expires_and_covers_switching_activity() {
    let Some(store) = test_store().await else {
        return;
    };
    let nonce = Uuid::now_v7();
    let (player_id, discord) = seed_player(&store, nonce).await;
    let first = seed_operation(&store, player_id, discord, nonce, "first").await;
    let second = seed_operation(&store, player_id, discord, nonce, "second").await;

    let mut tx = store.pool().begin().await.unwrap();
    enforce_and_arm_manual_action_cooldown(
        &mut tx,
        first,
        player_id,
        ManualActionKind::Fish,
        10_000,
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();

    let mut tx = store.pool().begin().await.unwrap();
    let error = enforce_and_arm_manual_action_cooldown(
        &mut tx,
        second,
        player_id,
        ManualActionKind::Fish,
        10_000,
    )
    .await
    .unwrap_err();
    let ManualActionCooldownError::Active { remaining_millis } = error else {
        panic!("expected active cooldown, got {error:?}");
    };
    assert!((1..=10_000).contains(&remaining_millis));
    tx.rollback().await.unwrap();

    // Switching takes the full base even when speed bonuses made the same activity ready.
    sqlx::query(
        "UPDATE player_manual_action_cooldowns SET ready_at = now(), \
            updated_at = now() - interval '8 seconds' WHERE player_id = $1",
    )
    .bind(player_id)
    .execute(store.pool())
    .await
    .unwrap();
    let mut tx = store.pool().begin().await.unwrap();
    let switched = enforce_and_arm_manual_action_cooldown(
        &mut tx,
        second,
        player_id,
        ManualActionKind::Mine,
        7_500,
    )
    .await;
    assert!(matches!(
        switched,
        Err(ManualActionCooldownError::Active { remaining_millis }) if remaining_millis <= 2_000
    ));
    tx.rollback().await.unwrap();
    sqlx::query(
        "UPDATE player_manual_action_cooldowns \
            SET updated_at = now() - interval '10 seconds' WHERE player_id = $1",
    )
    .bind(player_id)
    .execute(store.pool())
    .await
    .unwrap();
    let mut tx = store.pool().begin().await.unwrap();
    enforce_and_arm_manual_action_cooldown(
        &mut tx,
        second,
        player_id,
        ManualActionKind::Mine,
        10_000,
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();

    // Once expired the next attempt is accepted and re-arms.
    sqlx::query(
        "UPDATE player_manual_action_cooldowns SET ready_at = now() - interval '1 second' WHERE player_id = $1 AND action = 'FISH'",
    )
    .bind(player_id)
    .execute(store.pool())
    .await
    .unwrap();
    let mut tx = store.pool().begin().await.unwrap();
    enforce_and_arm_manual_action_cooldown(
        &mut tx,
        second,
        player_id,
        ManualActionKind::Fish,
        7_500,
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let armed_by: Uuid = sqlx::query_scalar(
        "SELECT armed_by_operation_id FROM player_manual_action_cooldowns WHERE player_id = $1 AND action = 'FISH'",
    )
    .bind(player_id)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(armed_by, second);
}

#[tokio::test]
async fn rollback_never_arms_and_zero_cooldown_is_rejected() {
    let Some(store) = test_store().await else {
        return;
    };
    let nonce = Uuid::now_v7();
    let (player_id, discord) = seed_player(&store, nonce).await;
    let operation = seed_operation(&store, player_id, discord, nonce, "rb").await;

    let mut tx = store.pool().begin().await.unwrap();
    enforce_and_arm_manual_action_cooldown(
        &mut tx,
        operation,
        player_id,
        ManualActionKind::Fish,
        10_000,
    )
    .await
    .unwrap();
    tx.rollback().await.unwrap();
    let rows: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM player_manual_action_cooldowns WHERE player_id = $1",
    )
    .bind(player_id)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(rows, 0);

    let mut tx = store.pool().begin().await.unwrap();
    assert!(matches!(
        enforce_and_arm_manual_action_cooldown(
            &mut tx,
            operation,
            player_id,
            ManualActionKind::Fish,
            0
        )
        .await,
        Err(ManualActionCooldownError::InvalidCooldown)
    ));
    tx.rollback().await.unwrap();
}

#[tokio::test]
async fn concurrent_attempts_serialize_so_only_one_is_accepted() {
    let Some(store) = test_store().await else {
        return;
    };
    let nonce = Uuid::now_v7();
    let (player_id, discord) = seed_player(&store, nonce).await;
    let first = seed_operation(&store, player_id, discord, nonce, "c1").await;
    let second = seed_operation(&store, player_id, discord, nonce, "c2").await;

    let mut tx_a = store.pool().begin().await.unwrap();
    let mut tx_b = store.pool().begin().await.unwrap();
    enforce_and_arm_manual_action_cooldown(
        &mut tx_a,
        first,
        player_id,
        ManualActionKind::Fish,
        10_000,
    )
    .await
    .unwrap();
    sqlx::query("SET LOCAL lock_timeout = '100ms'")
        .execute(&mut *tx_b)
        .await
        .unwrap();
    assert!(matches!(
        enforce_and_arm_manual_action_cooldown(
            &mut tx_b,
            second,
            player_id,
            ManualActionKind::Fish,
            10_000
        )
        .await,
        Err(ManualActionCooldownError::Database(_))
    ));
    tx_b.rollback().await.unwrap();
    tx_a.commit().await.unwrap();

    let mut tx = store.pool().begin().await.unwrap();
    assert!(matches!(
        enforce_and_arm_manual_action_cooldown(
            &mut tx,
            second,
            player_id,
            ManualActionKind::Fish,
            10_000
        )
        .await,
        Err(ManualActionCooldownError::Active { .. })
    ));
    tx.rollback().await.unwrap();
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

async fn seed_player(store: &PgStore, nonce: Uuid) -> (Uuid, i64) {
    let player_id = Uuid::now_v7();
    let raw = u64::from_be_bytes(nonce.as_bytes()[..8].try_into().unwrap());
    let discord = i64::try_from((raw % 7_999_999_999_999_999_000_u64).saturating_add(1)).unwrap();
    sqlx::query("INSERT INTO players (id, discord_user_id) VALUES ($1, $2)")
        .bind(player_id)
        .bind(discord)
        .execute(store.pool())
        .await
        .unwrap();
    (player_id, discord)
}

async fn seed_operation(
    store: &PgStore,
    player_id: Uuid,
    discord: i64,
    nonce: Uuid,
    suffix: &str,
) -> Uuid {
    let operation_id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO operations (id, external_request_key, actor_discord_user_id, player_id, kind, state, policy_version, request_hash, rng_root) VALUES ($1, $2, $3, $4, 'MANUAL_COOLDOWN_TEST', 'PENDING', 1, $5, $6)",
    )
    .bind(operation_id)
    .bind(format!("test:manual-cooldown:{nonce}:{suffix}:{operation_id}"))
    .bind(discord)
    .bind(player_id)
    .bind([51_u8; 32].as_slice())
    .bind([53_u8; 32].as_slice())
    .execute(store.pool())
    .await
    .unwrap();
    operation_id
}
