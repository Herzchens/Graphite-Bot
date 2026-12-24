use graphite_services::{
    EquipmentSlot, EquipmentTier, ForgeRecipe, UpgradeAttemptAction, UpgradeAttemptError,
    commit_forge_claim_request_v1, commit_forge_start_request_v1, commit_shop_buy_request_v1,
    commit_upgrade_attempt_request_v1, forge_recipe,
};
use graphite_store::{PgStore, TosDocument};
use uuid::Uuid;

#[tokio::test]
async fn confirmed_attempt_charges_once_and_replays_its_outcome() {
    let Some(store) = test_store().await else {
        return;
    };
    let (discord, player) = register(&store).await;
    for statement in [
        "UPDATE player_balances SET wallet = 1000000 WHERE player_id = $1",
        "UPDATE player_progression SET activity_xp_points = 100000 WHERE player_id = $1",
    ] {
        sqlx::query(statement)
            .bind(player)
            .execute(store.pool())
            .await
            .unwrap();
    }
    let ForgeRecipe { cost, .. } = forge_recipe(EquipmentTier::Wood, EquipmentSlot::Sword).unwrap();
    buy_wood(&store, discord, 40).await;
    commit_forge_start_request_v1(
        store.pool().begin().await.unwrap(),
        discord,
        &key(),
        EquipmentTier::Wood,
        EquipmentSlot::Sword,
        cost.money_cost,
    )
    .await
    .unwrap();
    sqlx::query("UPDATE forge_jobs SET ready_at = now() WHERE job_id IN (SELECT id FROM service_jobs WHERE player_id = $1)")
        .bind(player)
        .execute(store.pool())
        .await
        .unwrap();
    let item = commit_forge_claim_request_v1(store.pool().begin().await.unwrap(), discord, &key())
        .await
        .unwrap()
        .items[0]
        .item_instance_id;
    // Enchants must not block the upgrade.
    sqlx::query(
        "INSERT INTO item_instance_embedded_enchants (item_instance_id, enchant_key, level) \
         VALUES ($1, 'SHARPNESS', 1), ($1, 'FIRE_ASPECT', 1)",
    )
    .bind(item)
    .execute(store.pool())
    .await
    .unwrap();

    let mut action = UpgradeAttemptAction {
        item_id: item,
        confirmed_target_level: 0,
        confirmed_money_cost: 0,
        orb: None,
    };
    let attempt = |request: String, action| {
        let store = store.clone();
        async move {
            commit_upgrade_attempt_request_v1(
                store.pool().begin().await.unwrap(),
                discord,
                &request,
                action,
            )
            .await
        }
    };
    let Err(UpgradeAttemptError::Quote { target, money, .. }) = attempt(key(), action).await else {
        panic!("expected a quote");
    };
    assert_eq!(target, 1);
    action.confirmed_target_level = target;
    action.confirmed_money_cost = money;

    let before = (wallet(&store, player).await, wood(&store, player).await);
    let request = key();
    // +1 is guaranteed by the frozen table.
    let receipt = attempt(request.clone(), action).await.unwrap();
    assert!(receipt.succeeded);
    assert_eq!(receipt.new_level, 1);
    assert_eq!(attempt(request, action).await.unwrap(), receipt);
    assert_eq!(wallet(&store, player).await, before.0 - money);
    assert_eq!(wood(&store, player).await, before.1 - 1);
    // The old confirmation is stale for +2.
    assert!(matches!(
        attempt(key(), action).await,
        Err(UpgradeAttemptError::Quote { target: 2, .. })
    ));
}

async fn buy_wood(store: &PgStore, discord: u64, quantity: i64) {
    commit_shop_buy_request_v1(
        store.pool().begin().await.unwrap(),
        discord,
        &key(),
        "resource.wood.log",
        quantity,
    )
    .await
    .unwrap();
}

async fn wallet(store: &PgStore, player: Uuid) -> i64 {
    sqlx::query_scalar("SELECT wallet FROM player_balances WHERE player_id = $1")
        .bind(player)
        .fetch_one(store.pool())
        .await
        .unwrap()
}

async fn wood(store: &PgStore, player: Uuid) -> i64 {
    sqlx::query_scalar(
        "SELECT COALESCE(SUM(quantity), 0)::BIGINT FROM item_stacks \
          WHERE player_id = $1 AND definition_key = 'resource.wood.log'",
    )
    .bind(player)
    .fetch_one(store.pool())
    .await
    .unwrap()
}

fn key() -> String {
    format!("test:repair:{}", Uuid::now_v7())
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
