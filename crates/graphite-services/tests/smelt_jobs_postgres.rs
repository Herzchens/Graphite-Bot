use graphite_services::{
    SmeltAction, SmeltError, SmeltFuelKind, commit_shop_buy_request_v1, commit_smelt_request_v1,
};
use graphite_store::{PgStore, TosDocument};
use uuid::Uuid;

#[tokio::test]
async fn smelting_settles_once_and_stopping_returns_unused_material() {
    let Some(store) = test_store().await else {
        return;
    };
    let (discord, player) = register(&store).await;
    sqlx::query("UPDATE player_balances SET wallet = 1000000 WHERE player_id = $1")
        .bind(player)
        .execute(store.pool())
        .await
        .unwrap();
    // Wood Logs stand in for bought fuel; ore is granted directly.
    commit_shop_buy_request_v1(
        store.pool().begin().await.unwrap(),
        discord,
        &key(),
        "resource.coal",
        10,
    )
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO item_stacks (player_id, definition_key, definition_version, location, quantity) \
         VALUES ($1, 'resource.ore.iron', 1, 'ITEM_BAG', 40)",
    )
    .bind(player)
    .execute(store.pool())
    .await
    .unwrap();
    let act = |action: SmeltAction| {
        let store = store.clone();
        async move {
            commit_smelt_request_v1(
                store.pool().begin().await.unwrap(),
                discord,
                &key(),
                &action,
            )
            .await
        }
    };
    let start = SmeltAction::Start {
        input_key: "resource.ore.iron".to_owned(),
        units: 16,
        fuel: SmeltFuelKind::Coal,
    };
    assert_eq!(act(start.clone()).await.unwrap().units, 16);
    assert!(matches!(
        act(SmeltAction::Claim).await,
        Err(SmeltError::NoJob)
    ));

    // Stopped immediately: all raw and both unopened Coal come back, no output or AEXP.
    let stopped = act(SmeltAction::Stop).await.unwrap();
    assert_eq!(
        (
            stopped.units,
            stopped.returned_raw,
            stopped.returned_fuel,
            stopped.activity_xp
        ),
        (0, 16, 2, 0)
    );
    assert_eq!(quantity(&store, player, "resource.ore.iron").await, 40);
    assert_eq!(quantity(&store, player, "resource.coal").await, 10);

    act(start).await.unwrap();
    sqlx::query(
        "UPDATE smelt_jobs SET started_at = now() - interval '1 hour' \
          WHERE job_id IN (SELECT id FROM service_jobs WHERE player_id = $1 AND state = 'RUNNING')",
    )
    .bind(player)
    .execute(store.pool())
    .await
    .unwrap();
    let (first, second) = tokio::join!(act(SmeltAction::Claim), act(SmeltAction::Claim));
    assert_eq!(u8::from(first.is_ok()) + u8::from(second.is_ok()), 1);
    assert_eq!(first.or(second).unwrap().activity_xp, 2);
    assert_eq!(quantity(&store, player, "resource.ingot.iron").await, 16);
    assert_eq!(quantity(&store, player, "resource.ore.iron").await, 24);
    assert_eq!(quantity(&store, player, "resource.coal").await, 8);
}

async fn quantity(store: &PgStore, player: Uuid, item: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT COALESCE(SUM(quantity), 0)::BIGINT FROM item_stacks \
          WHERE player_id = $1 AND definition_key = $2 AND location = 'ITEM_BAG'",
    )
    .bind(player)
    .bind(item)
    .fetch_one(store.pool())
    .await
    .unwrap()
}

fn key() -> String {
    format!("test:smelt:{}", Uuid::now_v7())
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
    let player = sqlx::query_scalar("SELECT id FROM players WHERE discord_user_id = $1")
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
