use graphite_services::{
    EquipmentSlot, EquipmentTier, ForgeRecipe, RepairAction, RepairError,
    commit_forge_claim_request_v1, commit_forge_start_request_v1, commit_repair_request_v1,
    commit_shop_buy_request_v1, forge_recipe,
};
use graphite_store::{PgStore, TosDocument};
use uuid::Uuid;

#[tokio::test]
async fn damaged_forged_gear_can_be_cancelled_with_refund_or_repaired_once() {
    let Some(store) = test_store().await else {
        return;
    };
    let (discord, player) = register(&store).await;
    sqlx::query("UPDATE player_balances SET wallet = 1000000 WHERE player_id = $1")
        .bind(player)
        .execute(store.pool())
        .await
        .unwrap();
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
    sqlx::query("UPDATE item_instances SET current_durability = 0, is_broken = TRUE WHERE id = $1")
        .bind(item)
        .execute(store.pool())
        .await
        .unwrap();

    let act = |action: RepairAction| {
        let store = store.clone();
        async move {
            commit_repair_request_v1(store.pool().begin().await.unwrap(), discord, &key(), action)
                .await
        }
    };
    let Err(RepairError::Quote { money, units, .. }) = act(RepairAction::Start {
        item_id: item,
        confirmed_money_cost: 0,
    })
    .await
    else {
        panic!("expected a quote");
    };
    let start = RepairAction::Start {
        item_id: item,
        confirmed_money_cost: money,
    };
    let before = (wallet(&store, player).await, wood(&store, player).await);
    // The running job's length in seconds.
    let length = async || -> f64 {
        sqlx::query_scalar(
            "SELECT EXTRACT(EPOCH FROM r.ready_at - j.created_at)::float8 FROM repair_jobs r \
               JOIN service_jobs j ON j.id = r.job_id \
              WHERE r.item_instance_id = $1 AND j.state = 'RUNNING'",
        )
        .bind(item)
        .fetch_one(store.pool())
        .await
        .unwrap()
    };
    act(start).await.unwrap();
    let ordinary = length().await;
    assert!(matches!(
        act(start).await,
        Err(RepairError::ItemUnavailable)
    ));
    let cancelled = act(RepairAction::Cancel { item_id: item }).await.unwrap();
    assert_eq!(cancelled.refunded_units, units * 4 / 5);
    assert_eq!(wallet(&store, player).await, before.0 - money);
    assert_eq!(wood(&store, player).await, before.1 - units + units * 4 / 5);
    assert_eq!(state(&store, item).await, ("TOOL_LOCKER".to_owned(), 0));

    // Enough Rebirths reach the 10% cap; the price is unchanged.
    sqlx::query("UPDATE players SET rebirth_count = 1000 WHERE id = $1")
        .bind(player)
        .execute(store.pool())
        .await
        .unwrap();
    let paid = wallet(&store, player).await;
    act(start).await.unwrap();
    assert_eq!(wallet(&store, player).await, paid - money);
    let reborn = length().await;
    assert!(
        (reborn - ordinary * 0.9).abs() <= 1.0,
        "{ordinary} s became {reborn} s"
    );
    assert!(matches!(
        act(RepairAction::Claim).await,
        Err(RepairError::NothingReady)
    ));
    sqlx::query("UPDATE repair_jobs SET ready_at = now() WHERE item_instance_id = $1")
        .bind(item)
        .execute(store.pool())
        .await
        .unwrap();
    let (first, second) = tokio::join!(
        act(RepairAction::Claim),
        act(RepairAction::Cancel { item_id: item })
    );
    assert_eq!(u8::from(first.is_ok()) + u8::from(second.is_ok()), 1);
    let (location, durability) = state(&store, item).await;
    assert_eq!(location, "TOOL_LOCKER");
    assert_eq!(durability, if first.is_ok() { 600 } else { 0 });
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

async fn state(store: &PgStore, item: Uuid) -> (String, i64) {
    sqlx::query_as("SELECT location, current_durability FROM item_instances WHERE id = $1")
        .bind(item)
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
