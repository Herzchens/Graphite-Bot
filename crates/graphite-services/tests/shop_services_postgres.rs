use graphite_services::{
    CanonicalEnchant, EnchantBookError, EnchantRemovalError, RepairAction, RepairError,
    ShopBuyError, StackConversionError, commit_alloy_request_v1, commit_enchant_book_request_v1,
    commit_enchant_removal_request_v1, commit_market_list_request_v1, commit_npc_sale_request_v1,
    commit_open_request_v1, commit_repair_request_v1, commit_shop_buy_request_v1,
    return_expired_listings_v1,
};
use graphite_store::{PgStore, TosDocument};
use uuid::Uuid;

fn key() -> String {
    Uuid::now_v7().to_string()
}

#[tokio::test]
async fn a_shop_book_is_bought_once_a_week_applied_and_taken_off_again() {
    let Some(store) = test_store().await else {
        return;
    };
    let pool = store.pool();
    let (user, player) = register(&store).await;
    set_wallet(&store, player, 5_000_000).await;
    let buy = async |name: &str, quantity| {
        let tx = pool.begin().await.unwrap();
        commit_shop_buy_request_v1(tx, user, &key(), name, quantity).await
    };
    for refused in ["Efficiency VI", "Mending I", "Bait Rack IV", "Master I"] {
        assert!(
            matches!(buy(refused, 1).await, Err(ShopBuyError::NotForSale)),
            "{refused}"
        );
    }
    let book = buy("Efficiency II", 1).await.unwrap();
    assert_eq!(book.total, 105_000);
    assert!(matches!(
        buy("efficiency 2", 1).await,
        Err(ShopBuyError::WeeklyLimit { remaining: 0 })
    ));
    let pickaxe = item(&store, player, "equipment.pickaxe.iron", "TOOL_LOCKER").await;
    let apply = async |book: Uuid, item: Uuid| {
        let tx = pool.begin().await.unwrap();
        commit_enchant_book_request_v1(tx, user, &key(), book, item, 0).await
    };
    apply(book.book_id.unwrap(), pickaxe).await.unwrap();

    let remove = async |user: u64, key: &str, recover: bool, fee: i64| {
        let tx = pool.begin().await.unwrap();
        commit_enchant_removal_request_v1(
            tx,
            user,
            key,
            pickaxe,
            CanonicalEnchant::Efficiency,
            recover,
            fee,
        )
        .await
    };
    assert!(matches!(
        remove(user, &key(), true, 0).await,
        Err(EnchantRemovalError::Quote { money: 21_000, .. })
    ));
    let (stranger, _) = register(&store).await;
    assert!(matches!(
        remove(stranger, &key(), false, 21_000).await,
        Err(EnchantRemovalError::NotFound)
    ));
    // Recovering without a Blank Book changes nothing.
    assert!(matches!(
        remove(user, &key(), true, 21_000).await,
        Err(EnchantRemovalError::BlankBook(_))
    ));
    assert_eq!(enchants(&store, pickaxe).await, 1);
    let mut before = wallet(&store, player).await;
    let request = key();
    let plain = remove(user, &request, false, 21_000).await.unwrap();
    assert_eq!(plain.recovered_book_id, None);
    assert_eq!(remove(user, &request, false, 21_000).await.unwrap(), plain);
    before -= 21_000;
    assert_eq!(wallet(&store, player).await, before);
    assert_eq!(enchants(&store, pickaxe).await, 0);

    // Recovery uses up a Blank Book whether it works or not; go on until both happened.
    assert_eq!(buy("Blank Enchant Book", 10).await.unwrap().total, 500_000);
    let (mut saved, mut lost, mut blanks) = (0, 0, 10);
    while saved == 0 || lost == 0 {
        if blanks == 0 {
            buy("Blank Enchant Book", 10).await.unwrap();
            blanks = 10;
        }
        set_wallet(&store, player, 5_000_000).await;
        embed(&store, pickaxe).await;
        let receipt = remove(user, &key(), true, 21_000).await.unwrap();
        blanks -= 1;
        assert_eq!(owned(&store, player, "enchant.book.blank").await, blanks);
        assert_eq!(enchants(&store, pickaxe).await, 0);
        match receipt.recovered_book_id {
            Some(book) => {
                saved += 1;
                if saved == 1 {
                    // The recovered book is a real one with the same enchant and level.
                    let applied = apply(book, pickaxe).await.unwrap();
                    assert_eq!(
                        (applied.enchant_key.as_str(), applied.level),
                        ("EFFICIENCY", 2)
                    );
                    sqlx::query(
                        "DELETE FROM item_instance_embedded_enchants WHERE item_instance_id = $1",
                    )
                    .bind(pickaxe)
                    .execute(pool)
                    .await
                    .unwrap();
                }
            }
            None => lost += 1,
        }
    }
}

#[tokio::test]
async fn a_rod_refuses_enchants_that_would_stop_it_from_fishing() {
    let Some(store) = test_store().await else {
        return;
    };
    let (user, player) = register(&store).await;
    let rod = item(&store, player, "equipment.rod.iron", "TOOL_LOCKER").await;
    let apply = async |name| {
        let book = book(&store, player, name, 1).await;
        let tx = store.pool().begin().await.unwrap();
        commit_enchant_book_request_v1(tx, user, &key(), book, rod, 0).await
    };
    assert!(matches!(
        apply("EFFICIENCY").await,
        Err(EnchantBookError::TargetUnsupported)
    ));
    // The special family works on any gear, and a Rod that carries it still fishes.
    apply("GRINDING").await.unwrap();
}

#[tokio::test]
async fn alloys_and_sealed_loot_turn_into_their_contents_once() {
    let Some(store) = test_store().await else {
        return;
    };
    let pool = store.pool();
    let (user, player) = register(&store).await;
    give(&store, player, "resource.ingot.copper", 10).await;
    give(&store, player, "resource.ingot.tin", 2).await;
    let alloy = async |key: &str, name: &str, batches| {
        let tx = pool.begin().await.unwrap();
        commit_alloy_request_v1(tx, user, key, name, batches).await
    };
    assert!(matches!(
        alloy(&key(), "steel", 1).await,
        Err(StackConversionError::UnknownAlloy)
    ));
    assert!(matches!(
        alloy(&key(), "bronze", 0).await,
        Err(StackConversionError::InvalidQuantity(_))
    ));
    // Three batches need more Tin than there is; the Copper must stay too.
    assert!(matches!(
        alloy(&key(), "bronze", 3).await,
        Err(StackConversionError::Consume(_))
    ));
    assert_eq!(owned(&store, player, "resource.ingot.copper").await, 10);
    let request = key();
    let made = alloy(&request, "Bronze", 2).await.unwrap();
    assert_eq!(alloy(&request, "Bronze", 2).await.unwrap(), made);
    assert_eq!(owned(&store, player, "alloy.ingot.bronze").await, 8);
    assert_eq!(owned(&store, player, "resource.ingot.copper").await, 4);
    assert_eq!(owned(&store, player, "resource.ingot.tin").await, 0);

    give(&store, player, "fishing.container.sunken_cache", 16).await;
    let tx = pool.begin().await.unwrap();
    let opened = commit_open_request_v1(tx, user, &key(), "Sunken Cache", 16)
        .await
        .unwrap();
    assert_eq!(
        owned(&store, player, "fishing.container.sunken_cache").await,
        0
    );
    for (key, quantity) in &opened.received {
        assert_eq!(owned(&store, player, key).await, *quantity, "{key}");
    }
    let tx = pool.begin().await.unwrap();
    assert!(matches!(
        commit_open_request_v1(tx, user, &key(), "Coal", 1).await,
        Err(StackConversionError::NotSealed)
    ));
}

/// Every possible draw must name an item that exists, or an unlucky opening would fail.
#[tokio::test]
async fn every_sealed_item_can_be_opened_many_times() {
    let Some(store) = test_store().await else {
        return;
    };
    let pool = store.pool();
    let (user, player) = register(&store).await;
    for sealed in [
        "fishing.material_bundle.common",
        "fishing.material_bundle.refined",
        "fishing.material_bundle.deep",
        "fishing.container.weathered_crate",
        "fishing.container.ironbound_chest",
        "fishing.container.sunken_cache",
    ] {
        for _ in 0..4 {
            sqlx::query("DELETE FROM item_stacks WHERE player_id = $1")
                .bind(player)
                .execute(pool)
                .await
                .unwrap();
            give(&store, player, sealed, 16).await;
            let tx = pool.begin().await.unwrap();
            let opened = commit_open_request_v1(tx, user, &key(), sealed, 16)
                .await
                .unwrap();
            assert!(!opened.received.is_empty());
        }
    }
}

#[tokio::test]
async fn starter_armor_is_mended_with_leather_and_starter_tools_are_not_repairable() {
    let Some(store) = test_store().await else {
        return;
    };
    let pool = store.pool();
    let (user, player) = register(&store).await;
    give(&store, player, "resource.leather", 3).await;
    set_wallet(&store, player, 100).await;
    let starter = async |definition: &str| -> Uuid {
        let mut tx = pool.begin().await.unwrap();
        let id: Uuid = sqlx::query_scalar(
            "SELECT id FROM item_instances WHERE owner_player_id = $1 AND definition_key = $2",
        )
        .bind(player)
        .bind(definition)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        sqlx::query("DELETE FROM equipment_slots WHERE item_instance_id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query("UPDATE item_instances SET location = 'TOOL_LOCKER' WHERE id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        id
    };
    let chest = starter("equipment.armor.leather.chest.starter").await;
    let act = async |action| {
        let tx = pool.begin().await.unwrap();
        commit_repair_request_v1(tx, user, &key(), action).await
    };
    let start = |item_id, confirmed_money_cost| RepairAction::Start {
        item_id,
        confirmed_money_cost,
    };
    assert!(matches!(
        act(start(chest, 100)).await,
        Err(RepairError::Math(_))
    ));
    sqlx::query("UPDATE item_instances SET current_durability = 0, is_broken = TRUE WHERE id = $1")
        .bind(chest)
        .execute(pool)
        .await
        .unwrap();
    assert!(matches!(
        act(start(chest, 0)).await,
        Err(RepairError::Quote {
            money: 100,
            units: 3,
            material: "resource.leather",
            ..
        })
    ));
    act(start(chest, 100)).await.unwrap();
    assert_eq!(owned(&store, player, "resource.leather").await, 0);
    sqlx::query("UPDATE repair_jobs SET ready_at = now() WHERE item_instance_id = $1")
        .bind(chest)
        .execute(pool)
        .await
        .unwrap();
    act(RepairAction::Claim).await.unwrap();
    let (durability, broken): (i64, bool) =
        sqlx::query_as("SELECT current_durability, is_broken FROM item_instances WHERE id = $1")
            .bind(chest)
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!((durability, broken), (3, false));
    let pickaxe = starter("equipment.pickaxe.wood.starter").await;
    assert!(matches!(
        act(start(pickaxe, 0)).await,
        Err(RepairError::ItemUnavailable)
    ));
}

#[tokio::test]
async fn expired_listings_and_loot_leave_the_bag_or_come_back_to_it() {
    let Some(store) = test_store().await else {
        return;
    };
    let pool = store.pool();
    let (user, player) = register(&store).await;
    set_wallet(&store, player, 100_000).await;
    give(&store, player, "resource.coal", 5).await;
    let tx = pool.begin().await.unwrap();
    let listed = commit_market_list_request_v1(tx, user, &key(), "resource.coal", 5, 65)
        .await
        .unwrap();
    let state = async || -> String {
        sqlx::query_scalar("SELECT state FROM market_listings WHERE number = $1")
            .bind(listed.number)
            .fetch_one(pool)
            .await
            .unwrap()
    };
    return_expired_listings_v1(pool).await.unwrap();
    assert_eq!(state().await, "ACTIVE");
    sqlx::query(
        "UPDATE market_listings SET expires_at = now() - interval '1 second' WHERE number = $1",
    )
    .bind(listed.number)
    .execute(pool)
    .await
    .unwrap();
    let before = wallet(&store, player).await;
    let (one, two) = tokio::join!(
        return_expired_listings_v1(pool),
        return_expired_listings_v1(pool)
    );
    one.unwrap();
    two.unwrap();
    assert_eq!(state().await, "RETURNED");
    assert_eq!(owned(&store, player, "resource.coal").await, 5);
    assert_eq!(wallet(&store, player).await, before);

    give(&store, player, "fishing.junk.driftwood", 4).await;
    let tx = pool.begin().await.unwrap();
    commit_npc_sale_request_v1(tx, user, &key(), "Driftwood", Some(4))
        .await
        .unwrap();
    assert_eq!(wallet(&store, player).await, before + 40);
}

async fn wallet(store: &PgStore, player: Uuid) -> i64 {
    sqlx::query_scalar("SELECT wallet FROM player_balances WHERE player_id = $1")
        .bind(player)
        .fetch_one(store.pool())
        .await
        .unwrap()
}

async fn enchants(store: &PgStore, item: Uuid) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM item_instance_embedded_enchants WHERE item_instance_id = $1",
    )
    .bind(item)
    .fetch_one(store.pool())
    .await
    .unwrap()
}

async fn embed(store: &PgStore, item: Uuid) {
    sqlx::query(
        "INSERT INTO item_instance_embedded_enchants (item_instance_id, enchant_key, level) \
         VALUES ($1, 'EFFICIENCY', 2)",
    )
    .bind(item)
    .execute(store.pool())
    .await
    .unwrap();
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

async fn set_wallet(store: &PgStore, player: Uuid, wallet: i64) {
    sqlx::query("UPDATE player_balances SET wallet = $1 WHERE player_id = $2")
        .bind(wallet)
        .bind(player)
        .execute(store.pool())
        .await
        .unwrap();
}

async fn give(store: &PgStore, player: Uuid, item: &str, quantity: i64) {
    sqlx::query(
        "INSERT INTO item_stacks (player_id, definition_key, definition_version, location, \
         quantity) VALUES ($1, $2, 1, 'ITEM_BAG', $3)",
    )
    .bind(player)
    .bind(item)
    .bind(quantity)
    .execute(store.pool())
    .await
    .unwrap();
}

async fn owned(store: &PgStore, player: Uuid, item: &str) -> i64 {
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
