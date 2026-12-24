use graphite_services::{
    EnchantBookError, EnchantCombineAction, EnchantCombineError, commit_enchant_book_request_v1,
    commit_enchant_combine_request_v1,
};
use graphite_store::{PgStore, TosDocument};
use uuid::Uuid;

#[tokio::test]
async fn a_book_enchants_a_rod_once_and_other_targets_are_refused() {
    let Some(store) = test_store().await else {
        return;
    };
    let (discord, player) = register(&store).await;
    let rod = item(&store, player, "equipment.rod.iron", "TOOL_LOCKER").await;
    let pickaxe = item(&store, player, "equipment.pickaxe.iron", "TOOL_LOCKER").await;
    let book = book(&store, player, "LURE", 3).await;
    let apply = |request: String, target: Uuid| {
        let store = store.clone();
        async move {
            commit_enchant_book_request_v1(
                store.pool().begin().await.unwrap(),
                discord,
                &request,
                book,
                target,
                0,
            )
            .await
        }
    };
    assert!(matches!(
        apply(key(), pickaxe).await,
        Err(EnchantBookError::TargetUnsupported)
    ));
    let request = key();
    let applied = apply(request.clone(), rod).await.unwrap();
    assert_eq!((applied.enchant_key.as_str(), applied.level), ("LURE", 3));
    assert_eq!(apply(request, rod).await.unwrap(), applied);
    assert!(matches!(
        apply(key(), rod).await,
        Err(EnchantBookError::BookUnavailable)
    ));
    let level: i16 = sqlx::query_scalar(
        "SELECT level FROM item_instance_embedded_enchants WHERE item_instance_id = $1",
    )
    .bind(rod)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(level, 3);
}

#[tokio::test]
async fn tools_take_only_composed_enchants() {
    let Some(store) = test_store().await else {
        return;
    };
    let (discord, player) = register(&store).await;
    for (definition, enchant, accepted) in [
        ("equipment.sword.iron", "SHARPNESS", true),
        ("equipment.sword.iron", "SMITE", true),
        ("equipment.pickaxe.iron", "EFFICIENCY", true),
        ("equipment.pickaxe.iron", "FORTUNE", true),
        ("equipment.pickaxe.iron", "SMELT", true),
        ("equipment.pickaxe.iron", "PICKAXE_TREASURE", true),
        ("equipment.pickaxe.iron", "STABILIZE", true),
        ("equipment.pickaxe.iron", "SHARPNESS", false),
    ] {
        let target = item(&store, player, definition, "TOOL_LOCKER").await;
        let book = book(&store, player, enchant, 3).await;
        let result = commit_enchant_book_request_v1(
            store.pool().begin().await.unwrap(),
            discord,
            &key(),
            book,
            target,
            0,
        )
        .await;
        assert_eq!(
            result.is_ok(),
            accepted,
            "{definition} {enchant}: {result:?}"
        );
    }
}

#[tokio::test]
async fn combining_charges_once_and_yields_the_next_level() {
    let Some(store) = test_store().await else {
        return;
    };
    let (discord, player) = register(&store).await;
    sqlx::query("UPDATE player_balances SET wallet = 10000 WHERE player_id = $1")
        .bind(player)
        .execute(store.pool())
        .await
        .unwrap();
    sqlx::query("UPDATE player_progression SET activity_xp_points = 1000 WHERE player_id = $1")
        .bind(player)
        .execute(store.pool())
        .await
        .unwrap();
    let first = book(&store, player, "LURE", 1).await;
    let second = book(&store, player, "LURE", 1).await;
    let other = book(&store, player, "LURE", 2).await;
    let combine = |request: String, a: Uuid, b: Uuid, fee: i64| {
        let store = store.clone();
        async move {
            let tx = store.pool().begin().await.unwrap();
            let action = EnchantCombineAction {
                first_book_id: a,
                second_book_id: b,
                confirmed_money: fee,
                extra_activity_exp: 0,
                catalyst: false,
            };
            commit_enchant_combine_request_v1(tx, discord, &request, action).await
        }
    };
    assert!(matches!(
        combine(key(), first, first, 2000).await,
        Err(EnchantCombineError::BookUnavailable)
    ));
    assert!(matches!(
        combine(key(), first, other, 2000).await,
        Err(EnchantCombineError::Mismatch)
    ));
    assert!(matches!(
        combine(key(), first, second, 0).await,
        Err(EnchantCombineError::ConfirmationRequired { money: 2000, .. })
    ));
    // Level II has no failure path.
    let request = key();
    let receipt = combine(request.clone(), first, second, 2000).await.unwrap();
    assert!(receipt.result_book_id.is_some());
    assert_eq!(receipt.destroyed_book_ids.len(), 2);
    assert_eq!(
        combine(request, first, second, 2000).await.unwrap(),
        receipt
    );
    let balances: (i64, i64) = sqlx::query_as(
        "SELECT b.wallet, p.activity_xp_points FROM player_balances b \
         JOIN player_progression p USING (player_id) WHERE b.player_id = $1",
    )
    .bind(player)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(balances, (8000, 900));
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

async fn book(store: &PgStore, player: Uuid, enchant: &str, level: i16) -> Uuid {
    let id = Uuid::now_v7();
    let mut tx = store.pool().begin().await.unwrap();
    sqlx::query(
        "INSERT INTO item_instances (id, definition_key, definition_version, owner_player_id, \
         created_by_operation_id, location) \
         SELECT $1, v.key, v.version, $2, (SELECT id FROM operations WHERE player_id = $2 LIMIT 1), 'ITEM_BAG' \
           FROM item_definition_versions v WHERE v.key = 'enchant.book.finished' ORDER BY v.version DESC LIMIT 1",
    )
    .bind(id)
    .bind(player)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO item_instance_finished_enchant_books (item_instance_id, enchant_key, level) \
         VALUES ($1, $2, $3)",
    )
    .bind(id)
    .bind(enchant)
    .bind(level)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    id
}

fn key() -> String {
    format!("test:enchant:{}", Uuid::now_v7())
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
