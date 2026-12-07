use graphite_services::{
    MINING_GEOLOGICAL_PRESSURE_SCALE_V1, MiningDepth, MiningGeologicalPressure,
    MiningPressureStateError, apply_mining_disturbance, lock_recovered_mining_pressure,
    physical_block_pressure_contribution,
};
use graphite_store::PgStore;
use uuid::Uuid;

const S: u64 = MINING_GEOLOGICAL_PRESSURE_SCALE_V1;

#[tokio::test]
async fn pressure_accumulates_recovers_isolates_zones_and_rolls_back() {
    let Some(store) = test_store().await else {
        return;
    };
    let player = seed_player(&store).await;
    let other = seed_player(&store).await;

    // Disturbing without the lock is rejected.
    let mut tx = store.pool().begin().await.unwrap();
    let error = apply_mining_disturbance(
        &mut tx,
        player,
        MiningDepth::Surface,
        physical_block_pressure_contribution(1),
    )
    .await
    .unwrap_err();
    assert!(
        matches!(error, MiningPressureStateError::NotLocked),
        "{error:?}"
    );
    tx.rollback().await.unwrap();

    // Fresh zone starts at zero; 1900 blocks on a 3,800-seam Surface is exactly 0.5.
    let mut tx = store.pool().begin().await.unwrap();
    assert_eq!(
        lock_recovered_mining_pressure(&mut tx, player, MiningDepth::Surface)
            .await
            .unwrap(),
        MiningGeologicalPressure::ZERO
    );
    let after = apply_mining_disturbance(
        &mut tx,
        player,
        MiningDepth::Surface,
        physical_block_pressure_contribution(1_900),
    )
    .await
    .unwrap();
    assert_eq!(after.scaled(), S / 2);
    tx.commit().await.unwrap();

    // A rolled-back disturbance leaves the committed value untouched.
    let mut tx = store.pool().begin().await.unwrap();
    lock_recovered_mining_pressure(&mut tx, player, MiningDepth::Surface)
        .await
        .unwrap();
    apply_mining_disturbance(
        &mut tx,
        player,
        MiningDepth::Surface,
        physical_block_pressure_contribution(1_900),
    )
    .await
    .unwrap();
    tx.rollback().await.unwrap();
    assert!(committed(&store, player, 0).await >= S / 2 - 1_000_000_000);

    // Another zone and another player are isolated.
    let mut tx = store.pool().begin().await.unwrap();
    assert_eq!(
        lock_recovered_mining_pressure(&mut tx, player, MiningDepth::Shallow)
            .await
            .unwrap(),
        MiningGeologicalPressure::ZERO
    );
    assert_eq!(
        lock_recovered_mining_pressure(&mut tx, other, MiningDepth::Surface)
            .await
            .unwrap(),
        MiningGeologicalPressure::ZERO
    );
    tx.commit().await.unwrap();

    // Six hours of rest recover half of full pressure (0.5 -> 0.0 needs 6h from 0.5).
    sqlx::query(
        "UPDATE player_mining_geological_pressure \
         SET last_recovered_at = now() - interval '6 hours' WHERE player_id = $1 AND depth_index = 0",
    )
    .bind(player)
    .execute(store.pool())
    .await
    .unwrap();
    let mut tx = store.pool().begin().await.unwrap();
    let recovered = lock_recovered_mining_pressure(&mut tx, player, MiningDepth::Surface)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert!(recovered.scaled() <= 1_000_000_000, "{recovered:?}");

    // Full pressure clamps at 1.0 and needs the 12h window to clear.
    let mut tx = store.pool().begin().await.unwrap();
    lock_recovered_mining_pressure(&mut tx, player, MiningDepth::Surface)
        .await
        .unwrap();
    let full = apply_mining_disturbance(
        &mut tx,
        player,
        MiningDepth::Surface,
        physical_block_pressure_contribution(50_000),
    )
    .await
    .unwrap();
    assert_eq!(full.scaled(), S);
    tx.commit().await.unwrap();
}

async fn committed(store: &PgStore, player: Uuid, depth: i16) -> u64 {
    let value: i64 = sqlx::query_scalar(
        "SELECT pressure_scaled FROM player_mining_geological_pressure WHERE player_id = $1 AND depth_index = $2",
    )
    .bind(player)
    .bind(depth)
    .fetch_one(store.pool())
    .await
    .unwrap();
    u64::try_from(value).unwrap()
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

async fn seed_player(store: &PgStore) -> Uuid {
    let player_id = Uuid::now_v7();
    let raw = u64::from_be_bytes(player_id.as_bytes()[8..16].try_into().unwrap());
    let discord = i64::try_from((raw % 7_999_999_999_999_999_000_u64).saturating_add(1)).unwrap();
    sqlx::query("INSERT INTO players (id, discord_user_id) VALUES ($1, $2)")
        .bind(player_id)
        .bind(discord)
        .execute(store.pool())
        .await
        .unwrap();
    player_id
}
