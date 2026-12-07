use graphite_services::{SlotOrbAttemptError, SlotOrbFamily, commit_slot_orb_attempt_request_v1};
use graphite_store::{PgStore, TosDocument};
use uuid::Uuid;

#[tokio::test]
async fn a_slot_attempt_requires_the_exact_price_and_charges_once() {
    let Some(store) = test_store().await else {
        return;
    };
    let (discord, player) = register(&store).await;
    sqlx::query("UPDATE player_balances SET wallet = 1000000 WHERE player_id = $1")
        .bind(player)
        .execute(store.pool())
        .await
        .unwrap();
    let sword = item(&store, player, "equipment.sword.iron", "TOOL_LOCKER").await;
    let attempt = |request: String, money: i64| {
        let store = store.clone();
        async move {
            let tx = store.pool().begin().await.unwrap();
            let family = SlotOrbFamily::NormalClass;
            commit_slot_orb_attempt_request_v1(tx, discord, &request, sword, family, money).await
        }
    };
    // +0 is not eligible yet.
    assert!(matches!(
        attempt(key(), 0).await,
        Err(SlotOrbAttemptError::Preflight(_))
    ));
    sqlx::query(
        "UPDATE item_instance_equipment_structural_state SET upgrade_level = 5 \
          WHERE item_instance_id = $1",
    )
    .bind(sword)
    .execute(store.pool())
    .await
    .unwrap();
    let Err(SlotOrbAttemptError::ConfirmationRequired {
        slot: 5,
        money,
        success_percent: 70,
    }) = attempt(key(), 0).await
    else {
        panic!("expected a confirmation request");
    };
    assert!(money > 100_000);
    let request = key();
    let receipt = attempt(request.clone(), money).await.unwrap();
    assert_eq!(attempt(request, money).await.unwrap(), receipt);
    let (wallet, capacity): (i64, i16) = sqlx::query_as(
        "SELECT b.wallet, x.normal_enchant_slot_capacity FROM player_balances b, \
         item_instance_equipment_structural_state x \
         WHERE b.player_id = $1 AND x.item_instance_id = $2",
    )
    .bind(player)
    .bind(sword)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(wallet, 1_000_000 - money);
    assert_eq!(capacity, if receipt.succeeded { 5 } else { 4 });
}

async fn item(store: &PgStore, player: Uuid, definition: &str, location: &str) -> Uuid {
    let id = Uuid::now_v7();
    let mut tx = store.pool().begin().await.unwrap();
    sqlx::query(
        "INSERT INTO item_instances (id, definition_key, definition_version, owner_player_id, \
         created_by_operation_id, location, current_durability, max_durability) \
         VALUES ($1, $2, 1, $3, (SELECT id FROM operations WHERE player_id = $3 LIMIT 1), $4, 100, 100)",
    )
    .bind(id)
    .bind(definition)
    .bind(player)
    .bind(location)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO item_instance_equipment_structural_state (item_instance_id, creation_roll_numerator, \
         creation_roll_denominator, upgrade_level, normal_enchant_slot_capacity, special_enchant_slot_capacity) \
         VALUES ($1, 1, 2, 0, 4, 3)",
    )
    .bind(id)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    id
}

fn key() -> String {
    format!("test:slot:{}", Uuid::now_v7())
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
