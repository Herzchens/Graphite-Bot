use graphite_services::{
    EquipmentSlot, EquipmentTier, SoulBindBindError, UpgradeAttemptAction, UpgradeAttemptError,
    commit_soulbind_bind_request_v1, commit_upgrade_attempt_request_v1,
    preview_upgrade_attempt_resource_cost,
};
use graphite_store::{PgStore, TosDocument};
use uuid::Uuid;

#[tokio::test]
async fn binding_requires_rebirth_and_consumes_the_package_once() {
    let Some(store) = test_store().await else {
        return;
    };
    let (discord, player) = register(&store).await;
    for statement in [
        "UPDATE player_balances SET wallet = 10000000 WHERE player_id = $1",
        "UPDATE player_progression SET activity_xp_points = 100000 WHERE player_id = $1",
        "INSERT INTO item_stacks (player_id, definition_key, definition_version, location, quantity) \
         VALUES ($1, 'rune.soulbind', 1, 'ITEM_BAG', 1), ($1, 'resource.gem.onyx', 1, 'ITEM_BAG', 20), \
                ($1, 'resource.ingot.platinum', 1, 'ITEM_BAG', 8), \
                ($1, 'material.netherite_billet', 1, 'ITEM_BAG', 2)",
    ] {
        sqlx::query(statement)
            .bind(player)
            .execute(store.pool())
            .await
            .unwrap();
    }
    let item = Uuid::now_v7();
    let mut tx = store.pool().begin().await.unwrap();
    sqlx::query(
        "INSERT INTO item_instances (id, definition_key, definition_version, owner_player_id, \
         created_by_operation_id, location, current_durability, max_durability) \
         VALUES ($1, 'equipment.sword.netherite', 1, $2, \
                 (SELECT id FROM operations WHERE player_id = $2 LIMIT 1), 'TOOL_LOCKER', 6300, 6300)",
    )
    .bind(item)
    .bind(player)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO item_instance_equipment_structural_state (item_instance_id, creation_roll_numerator, \
         creation_roll_denominator, upgrade_level, normal_enchant_slot_capacity, special_enchant_slot_capacity) \
         VALUES ($1, 1, 2, 0, 4, 3)",
    )
    .bind(item)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();

    let bind = |request: String, money| {
        let store = store.clone();
        async move {
            commit_soulbind_bind_request_v1(
                store.pool().begin().await.unwrap(),
                discord,
                &request,
                item,
                money,
            )
            .await
        }
    };
    assert!(matches!(
        bind(key(), 0).await,
        Err(SoulBindBindError::Preflight(_))
    ));
    sqlx::query("UPDATE players SET rebirth_count = 1 WHERE id = $1")
        .bind(player)
        .execute(store.pool())
        .await
        .unwrap();
    let Err(SoulBindBindError::Quote { money, .. }) = bind(key(), 0).await else {
        panic!("expected a quote");
    };
    let request = key();
    let receipt = bind(request.clone(), money).await.unwrap();
    assert_eq!(bind(request, money).await.unwrap(), receipt);
    let (bound, left): (bool, i64) = sqlx::query_as(
        "SELECT (SELECT is_soulbound FROM item_instance_soulbind_state WHERE item_instance_id = $2), \
                (SELECT COALESCE(SUM(quantity), 0)::BIGINT FROM item_stacks WHERE player_id = $1)",
    )
    .bind(player)
    .bind(item)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert!(bound);
    assert_eq!(left, 0);

    // +1 is guaranteed, so the SoulBound top-up is charged on top of the attempt cost.
    sqlx::query(
        "INSERT INTO item_stacks (player_id, definition_key, definition_version, location, quantity)          VALUES ($1, 'resource.netherite_scrap', 1, 'ITEM_BAG', 1)",
    )
    .bind(player)
    .execute(store.pool())
    .await
    .unwrap();
    let upgrade = |target, money| {
        let store = store.clone();
        async move {
            commit_upgrade_attempt_request_v1(
                store.pool().begin().await.unwrap(),
                discord,
                &key(),
                UpgradeAttemptAction {
                    item_id: item,
                    confirmed_target_level: target,
                    confirmed_money_cost: money,
                    orb: None,
                },
            )
            .await
        }
    };
    let Err(UpgradeAttemptError::Quote { money: quoted, .. }) = upgrade(0, 0).await else {
        panic!("expected a quote");
    };
    let plain = preview_upgrade_attempt_resource_cost(
        EquipmentTier::Netherite,
        EquipmentSlot::Sword,
        None,
        1,
    )
    .unwrap()
    .money_cost;
    assert!(quoted > plain);
    assert_eq!(upgrade(1, quoted).await.unwrap().money_spent, quoted);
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
