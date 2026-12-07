use graphite_services::{
    AdvancedForgeAction, AdvancedForgeError, AdvancedForgeStackRecipe,
    commit_advanced_forge_request_v1,
};
use graphite_store::{PgStore, TosDocument};
use uuid::Uuid;

#[tokio::test]
async fn billet_craft_then_promotion_keeps_the_item_and_its_upgrade() {
    let Some(store) = test_store().await else {
        return;
    };
    let (discord, player) = register(&store).await;
    for statement in [
        "UPDATE player_balances SET wallet = 1000000 WHERE player_id = $1",
        "UPDATE player_progression SET activity_xp_points = 100000 WHERE player_id = $1",
        "INSERT INTO item_stacks (player_id, definition_key, definition_version, location, quantity) \
         VALUES ($1, 'resource.netherite_scrap', 1, 'ITEM_BAG', 4), \
                ($1, 'resource.ingot.gold', 1, 'ITEM_BAG', 4)",
    ] {
        sqlx::query(statement)
            .bind(player)
            .execute(store.pool())
            .await
            .unwrap();
    }
    // A half-worn +3 Obsidian Sword in the Tool Locker.
    let item = Uuid::now_v7();
    let mut tx = store.pool().begin().await.unwrap();
    sqlx::query(
        "INSERT INTO item_instances (id, definition_key, definition_version, owner_player_id, \
         created_by_operation_id, location, current_durability, max_durability) \
         VALUES ($1, 'equipment.sword.obsidian', 1, $2, \
                 (SELECT id FROM operations WHERE player_id = $2 LIMIT 1), 'TOOL_LOCKER', 2100, 4200)",
    )
    .bind(item)
    .bind(player)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO item_instance_equipment_structural_state (item_instance_id, creation_roll_numerator, \
         creation_roll_denominator, upgrade_level, normal_enchant_slot_capacity, special_enchant_slot_capacity) \
         VALUES ($1, 1, 2, 3, 4, 3)",
    )
    .bind(item)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();

    let act = |action| {
        let store = store.clone();
        async move {
            commit_advanced_forge_request_v1(
                store.pool().begin().await.unwrap(),
                discord,
                &key(),
                action,
            )
            .await
        }
    };
    let craft = |confirmed| AdvancedForgeAction::Craft {
        recipe: AdvancedForgeStackRecipe::NetheriteBillet,
        confirmed,
    };
    assert!(matches!(
        act(craft(false)).await,
        Err(AdvancedForgeError::Quote { money: 5_000, .. })
    ));
    act(craft(true)).await.unwrap();
    assert!(matches!(
        act(AdvancedForgeAction::Collect).await,
        Err(AdvancedForgeError::NothingReady)
    ));
    finish_jobs(&store, player).await;
    assert!(act(AdvancedForgeAction::Collect).await.unwrap().succeeded);

    act(AdvancedForgeAction::Promote {
        item_id: item,
        confirmed: true,
    })
    .await
    .unwrap();
    finish_jobs(&store, player).await;
    let (first, second) = tokio::join!(
        act(AdvancedForgeAction::Collect),
        act(AdvancedForgeAction::Collect)
    );
    assert_eq!(u8::from(first.is_ok()) + u8::from(second.is_ok()), 1);
    let promoted: (String, String, i64, i64, i64) = sqlx::query_as(
        "SELECT i.definition_key, i.location, i.current_durability, i.max_durability, \
                x.upgrade_level::BIGINT FROM item_instances i \
           JOIN item_instance_equipment_structural_state x ON x.item_instance_id = i.id \
          WHERE i.id = $1",
    )
    .bind(item)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(
        promoted,
        (
            "equipment.sword.netherite".to_owned(),
            "TOOL_LOCKER".to_owned(),
            3_150,
            6_300,
            3
        )
    );
}

async fn finish_jobs(store: &PgStore, player: Uuid) {
    sqlx::query(
        "UPDATE advanced_forge_jobs SET ready_at = now() \
          WHERE job_id IN (SELECT id FROM service_jobs WHERE player_id = $1)",
    )
    .bind(player)
    .execute(store.pool())
    .await
    .unwrap();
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
