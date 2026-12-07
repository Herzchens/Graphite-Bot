use graphite_services::{
    MINING_GEOLOGICAL_PRESSURE_SCALE_V1, ManualMiningError, MiningDepth,
    commit_manual_mining_request_v1,
};
use graphite_store::{PgStore, TosDocument};
use uuid::Uuid;

#[tokio::test]
async fn surface_expedition_commits_replays_and_enforces_cooldown() {
    let Some(store) = test_store().await else {
        return;
    };
    let (discord, player) = register(&store).await;
    let key = format!("test:manual-mining:{}", Uuid::now_v7());

    let receipt = commit_manual_mining_request_v1(
        store.pool().begin().await.unwrap(),
        discord,
        &key,
        MiningDepth::Surface,
    )
    .await
    .unwrap();
    assert!((1..=5).contains(&receipt.roll_count), "{receipt:?}");
    assert_eq!(
        receipt.drops.iter().map(|d| d.quantity).sum::<i64>(),
        i64::from(receipt.roll_count)
    );
    assert_eq!(receipt.cooldown_millis, 10_000);
    assert_eq!(receipt.pressure_before_scaled, 0);
    let expected = u128::from(receipt.roll_count) * u128::from(MINING_GEOLOGICAL_PRESSURE_SCALE_V1);
    assert_eq!(
        u128::from(receipt.pressure_after_scaled),
        (expected * 2 + 3_800) / (3_800 * 2)
    );
    for drop in &receipt.drops {
        let stored: i64 = sqlx::query_scalar(
            "SELECT quantity FROM item_stacks WHERE player_id = $1 AND definition_key = $2 AND location = 'ITEM_BAG'",
        )
        .bind(player)
        .bind(&drop.content_key)
        .fetch_one(store.pool())
        .await
        .unwrap();
        assert_eq!(stored, drop.quantity);
    }
    let aexp_events: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM progression_events WHERE operation_id = $1")
            .bind(receipt.operation_id)
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert!(
        aexp_events >= 2,
        "account xp + activity xp events, got {aexp_events}"
    );

    let (account_xp, activity_xp): (i64, i64) = sqlx::query_as(
        "SELECT account_xp, activity_xp_points FROM player_progression WHERE player_id = $1",
    )
    .bind(player)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(account_xp, 2);
    assert_eq!(activity_xp, receipt.base_activity_xp);

    // Exact replay: same receipt, no new deliveries or pressure.
    let replay = commit_manual_mining_request_v1(
        store.pool().begin().await.unwrap(),
        discord,
        &key,
        MiningDepth::Surface,
    )
    .await
    .unwrap();
    assert_eq!(replay, receipt);
    let pressure: i64 = sqlx::query_scalar(
        "SELECT pressure_scaled FROM player_mining_geological_pressure WHERE player_id = $1 AND depth_index = 0",
    )
    .bind(player)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert!(u64::try_from(pressure).unwrap() <= receipt.pressure_after_scaled);

    // A new request inside the cooldown is rejected and leaves no trace.
    let other = format!("test:manual-mining:{}", Uuid::now_v7());
    let error = commit_manual_mining_request_v1(
        store.pool().begin().await.unwrap(),
        discord,
        &other,
        MiningDepth::Surface,
    )
    .await
    .unwrap_err();
    assert!(matches!(error, ManualMiningError::Cooldown(_)), "{error:?}");
    let operations: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM operations WHERE external_request_key = $1")
            .bind(&other)
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(operations, 0);
}

#[tokio::test]
async fn deeper_depths_fail_closed_before_any_mutation() {
    let Some(store) = test_store().await else {
        return;
    };
    let (discord, _) = register(&store).await;
    let key = format!("test:manual-mining:{}", Uuid::now_v7());
    let error = commit_manual_mining_request_v1(
        store.pool().begin().await.unwrap(),
        discord,
        &key,
        MiningDepth::Shallow,
    )
    .await
    .unwrap_err();
    assert!(matches!(
        error,
        ManualMiningError::EncounterPhaseUnavailable
    ));
}

async fn register(store: &PgStore) -> (u64, Uuid) {
    let version = match store.current_tos().await.unwrap() {
        Some(current) => current.version,
        None => {
            // Parallel tests may bootstrap the same ToS row; accept losing that race.
            let _ = store
                .ensure_tos_document(&TosDocument {
                    version: 1,
                    document_url: "https://example.invalid/tos/v1".to_owned(),
                    document_sha256: [9; 32],
                })
                .await;
            store
                .current_tos()
                .await
                .unwrap()
                .expect("ToS bootstrapped")
                .version
        }
    };
    let uuid = Uuid::now_v7();
    let raw = u64::from_be_bytes(uuid.as_bytes()[8..16].try_into().unwrap());
    let discord = (raw % 8_000_000_000_000_000_000_u64).max(1);
    store
        .register_player(
            discord,
            version,
            &[7_u8; 32],
            &format!("test:register:{uuid}"),
        )
        .await
        .unwrap();
    let player: Uuid = sqlx::query_scalar("SELECT id FROM players WHERE discord_user_id = $1")
        .bind(i64::try_from(discord).unwrap())
        .fetch_one(store.pool())
        .await
        .unwrap();
    (discord, player)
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
