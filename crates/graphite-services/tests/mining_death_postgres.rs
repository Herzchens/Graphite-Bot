use graphite_core::RootSeed;
use graphite_services::settle_true_death_inventory;
use graphite_store::{PgStore, TosDocument};
use uuid::Uuid;

#[tokio::test]
async fn true_death_destroys_about_half_of_bag_stacks_and_catch_lots_deterministically() {
    let Some(store) = test_store().await else {
        return;
    };
    let (_, player) = register(&store).await;
    let operation = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO operations (id, external_request_key, actor_discord_user_id, player_id, kind, \
         state, policy_version, request_hash, rng_root) \
         SELECT $1, $2, discord_user_id, id, 'MANUAL_MINING', 'PENDING', 1, $3, $4 FROM players WHERE id = $5",
    )
    .bind(operation)
    .bind(format!("test:death:{operation}"))
    .bind([1_u8; 32].as_slice())
    .bind([2_u8; 32].as_slice())
    .bind(player)
    .execute(store.pool())
    .await
    .unwrap();
    let keys = [
        "resource.coal",
        "resource.stone",
        "resource.redstone",
        "resource.lapis",
        "resource.deepslate",
        "resource.obsidian",
        "monster_loot.string",
        "monster_loot.bone_bundle",
        "monster_loot.rotten_flesh",
        "monster_loot.slimeball",
        "monster_loot.tough_hide",
        "monster_loot.blaze_powder",
    ];
    for key in keys {
        sqlx::query(
            "INSERT INTO item_stacks (player_id, definition_key, definition_version, location, quantity) \
             VALUES ($1, $2, 1, 'ITEM_BAG', 5)",
        )
        .bind(player)
        .bind(key)
        .execute(store.pool())
        .await
        .unwrap();
    }
    for _ in 0..40 {
        sqlx::query(
            "INSERT INTO item_instances (id, definition_key, definition_version, owner_player_id, \
             created_by_operation_id, location, catch_weight_grams) \
             VALUES ($1, 'fishing.fish.bluegill', 1, $2, $3, 'CATCH_BAG', 100)",
        )
        .bind(Uuid::now_v7())
        .bind(player)
        .bind(operation)
        .execute(store.pool())
        .await
        .unwrap();
    }
    let root = RootSeed::from_bytes([9; 32]);
    let mut tx = store.pool().begin().await.unwrap();
    let loss = settle_true_death_inventory(&mut tx, operation, player, root)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let remaining_stacks: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM item_stacks WHERE player_id = $1 AND location = 'ITEM_BAG'",
    )
    .bind(player)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(
        remaining_stacks + i64::try_from(loss.destroyed_stacks.len()).unwrap(),
        i64::try_from(keys.len()).unwrap()
    );
    assert!(
        loss.destroyed_stacks
            .iter()
            .all(|(_, quantity)| *quantity == 5)
    );
    let destroyed_lots: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM item_instances WHERE owner_player_id = $1 AND location = 'DESTROYED'",
    )
    .bind(player)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(destroyed_lots, i64::from(loss.destroyed_catch_lots));
    assert!((5..=35).contains(&loss.destroyed_catch_lots), "{loss:?}");
    let kept_lots: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM item_instances WHERE owner_player_id = $1 AND location = 'CATCH_BAG'",
    )
    .bind(player)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(kept_lots + destroyed_lots, 40);
    // Starter equipment is never destroyed.
    let equipped: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM item_instances WHERE owner_player_id = $1 AND location = 'EQUIPPED'",
    )
    .bind(player)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert!(equipped >= 4);
}

/// Section 37 counts occupied Item Bag slots, and every Enchant Book occupies one.
#[tokio::test]
async fn true_death_destroys_about_half_of_the_books_in_the_item_bag() {
    let Some(store) = test_store().await else {
        return;
    };
    let (_, player) = register(&store).await;
    let operation: Uuid =
        sqlx::query_scalar("SELECT id FROM operations WHERE player_id = $1 LIMIT 1")
            .bind(player)
            .fetch_one(store.pool())
            .await
            .unwrap();
    for number in 0..40 {
        let book = Uuid::now_v7();
        let mut tx = store.pool().begin().await.unwrap();
        sqlx::query(
            "INSERT INTO item_instances (id, definition_key, definition_version, owner_player_id, \
             created_by_operation_id, location, is_favorite) \
             VALUES ($1, 'enchant.book.finished', 1, $2, $3, 'ITEM_BAG', $4)",
        )
        .bind(book)
        .bind(player)
        .bind(operation)
        // A mark protects from selling, never from dying (section 77.15).
        .bind(number % 2 == 0)
        .execute(&mut *tx)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO item_instance_finished_enchant_books (item_instance_id, enchant_key, level) \
             VALUES ($1, 'SHARPNESS', 5)",
        )
        .bind(book)
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }
    let mut tx = store.pool().begin().await.unwrap();
    settle_true_death_inventory(&mut tx, operation, player, RootSeed::from_bytes([9; 32]))
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let (lost, kept, marked_lost): (i64, i64, i64) = sqlx::query_as(
        "SELECT COUNT(*) FILTER (WHERE location = 'DESTROYED'), \
                COUNT(*) FILTER (WHERE location = 'ITEM_BAG'), \
                COUNT(*) FILTER (WHERE location = 'DESTROYED' AND is_favorite) \
           FROM item_instances \
          WHERE owner_player_id = $1 AND definition_key = 'enchant.book.finished'",
    )
    .bind(player)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(lost + kept, 40);
    assert!((5..=35).contains(&lost), "{lost} of 40 books were lost");
    assert!(marked_lost > 0);
}

async fn register(store: &PgStore) -> (u64, Uuid) {
    let version = match store.current_tos().await.unwrap() {
        Some(current) => current.version,
        None => {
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
