use graphite_core::RootSeed;
use graphite_services::{
    AquariumError, AquariumMove, DiscardTarget, ItemMark, StorageTrack, StorageUpgradeError,
    TRASH_LIMIT, TrashError, commit_aquarium_move_v1, commit_discard_request_v1,
    commit_open_request_v1, commit_storage_upgrade_request_v1, commit_trash_restore_request_v1,
    expire_trash_v1, item_name, load_aquarium_v1, load_pokedex_v1, set_item_mark_v1,
    settle_true_death_inventory, storage_upgrade_quotes_v1, trash_entries_v1,
};
use graphite_store::{PgStore, TosDocument};
use uuid::Uuid;

fn key() -> String {
    Uuid::now_v7().to_string()
}

#[tokio::test]
async fn a_storage_level_costs_its_confirmed_price_once() {
    let Some(store) = test_store().await else {
        return;
    };
    let (user, player) = register(&store).await;
    set_wallet(&store, player, 45_000).await;
    let buy = async |key: String, track, price| {
        let tx = store.pool().begin().await.unwrap();
        commit_storage_upgrade_request_v1(tx, user, &key, track, price).await
    };
    assert!(matches!(
        buy(key(), StorageTrack::ItemBag, 1).await,
        Err(StorageUpgradeError::PriceNotConfirmed(20_000))
    ));
    let request = key();
    let bought = buy(request.clone(), StorageTrack::ItemBag, 20_000)
        .await
        .unwrap();
    assert_eq!(bought.wallet_after, 25_000);
    let replay = buy(request, StorageTrack::ItemBag, 20_000).await.unwrap();
    assert_eq!(replay, bought);
    // The old price no longer buys the next level, so a double click cannot buy two.
    assert!(matches!(
        buy(key(), StorageTrack::ItemBag, 20_000).await,
        Err(StorageUpgradeError::PriceNotConfirmed(59_000))
    ));
    assert!(matches!(
        buy(key(), StorageTrack::ItemBag, 59_000).await,
        Err(StorageUpgradeError::Money(_))
    ));
    buy(key(), StorageTrack::CatchBag, 25_000).await.unwrap();
    let quotes = storage_upgrade_quotes_v1(store.pool(), user).await.unwrap();
    assert_eq!(
        quotes
            .iter()
            .map(|quote| (quote.level, quote.capacity))
            .collect::<Vec<_>>(),
        [(1, 42), (1, 1_250_000), (0, 250_000), (0, 20)]
    );
}

#[tokio::test]
async fn the_aquarium_holds_fish_by_slot_and_the_pokedex_counts_only_hand_caught_ones() {
    let Some(store) = test_store().await else {
        return;
    };
    let pool = store.pool();
    let (user, player) = register(&store).await;
    let catch = async |kind: &str, species: &str, grams: i64, location: &str| {
        let (operation, id) = (Uuid::now_v7(), Uuid::now_v7());
        sqlx::query(
            "INSERT INTO operations (id, player_id, actor_discord_user_id, external_request_key, \
                kind, policy_version, request_hash, rng_root, state) \
             VALUES ($1, $2, $3, $4, $5, 1, $6, $6, 'COMMITTED')",
        )
        .bind(operation)
        .bind(player)
        .bind(i64::try_from(user).unwrap())
        .bind(key())
        .bind(kind)
        .bind([5_u8; 32].as_slice())
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO item_instances (id, definition_key, definition_version, owner_player_id, \
                created_by_operation_id, location, catch_weight_grams) \
             VALUES ($1, $2, 1, $3, $4, $5, $6)",
        )
        .bind(id)
        .bind(species)
        .bind(player)
        .bind(operation)
        .bind(location)
        .bind(grams)
        .execute(pool)
        .await
        .unwrap();
        id
    };
    let go = async |key: String, fish, moved| {
        let tx = pool.begin().await.unwrap();
        commit_aquarium_move_v1(tx, user, &key, fish, moved).await
    };
    let carp = catch(
        "MANUAL_FISHING_CAST",
        "fishing.fish.carp",
        600_000,
        "CATCH_BAG",
    )
    .await;
    catch("MANUAL_FISHING_CAST", "fishing.fish.carp", 900, "DESTROYED").await;
    catch("AUTOMATION_FISH", "fishing.fish.koi", 5_000, "CATCH_BAG").await;

    let request = key();
    let stored = go(request.clone(), carp, AquariumMove::Store)
        .await
        .unwrap();
    assert_eq!((stored.used, stored.slots), (1, 20));
    assert_eq!(
        go(request, carp, AquariumMove::Store).await.unwrap(),
        stored
    );
    assert!(matches!(
        go(key(), carp, AquariumMove::Store).await,
        Err(AquariumError::FishNotFound)
    ));
    // Someone else's fish cannot be moved.
    let (stranger, _) = register(&store).await;
    let tx = pool.begin().await.unwrap();
    assert!(matches!(
        commit_aquarium_move_v1(tx, stranger, &key(), carp, AquariumMove::Take).await,
        Err(AquariumError::FishNotFound)
    ));
    // Taking it back needs room in the 1,000 kg Catch Bag; a refusal leaves it where it was.
    let big = catch(
        "MANUAL_FISHING_CAST",
        "fishing.fish.shark",
        500_000,
        "CATCH_BAG",
    )
    .await;
    assert!(matches!(
        go(key(), carp, AquariumMove::Take).await,
        Err(AquariumError::CatchBagFull)
    ));
    assert_eq!(load_aquarium_v1(pool, user).await.unwrap().fish[0].id, carp);
    for _ in 0..19 {
        catch("AUTOMATION_FISH", "fishing.fish.bass", 10, "AQUARIUM").await;
    }
    assert!(matches!(
        go(key(), big, AquariumMove::Store).await,
        Err(AquariumError::Full(20))
    ));

    let dex = load_pokedex_v1(pool, user).await.unwrap();
    assert_eq!(dex.len(), 22);
    let entry = |species: &str| {
        let entry = dex.iter().find(|e| e.definition_key == species).unwrap();
        (entry.caught, entry.best_weight_grams)
    };
    // The lost Carp still counts; Automation never does.
    assert_eq!(entry("fishing.fish.carp"), (2, 600_000));
    assert_eq!(entry("fishing.fish.koi"), (0, 0));
    assert_eq!(entry("fishing.fish.bass"), (0, 0));
}

#[tokio::test]
async fn discarded_items_come_back_within_a_day_or_never() {
    let Some(store) = test_store().await else {
        return;
    };
    let pool = store.pool();
    let (user, player) = register(&store).await;
    give(&store, player, "resource.coal", 30).await;
    let discard = async |target: DiscardTarget| {
        let tx = pool.begin().await.unwrap();
        commit_discard_request_v1(tx, user, &key(), &target).await
    };
    let restore = async |user: u64, entry: i64| {
        let tx = pool.begin().await.unwrap();
        commit_trash_restore_request_v1(tx, user, &key(), entry).await
    };
    let coal = |quantity| DiscardTarget::Stack {
        name: "Coal".to_owned(),
        quantity,
    };
    assert!(matches!(
        discard(coal(31)).await,
        Err(TrashError::Quantity(30))
    ));
    assert!(matches!(
        discard(coal(0)).await,
        Err(TrashError::Quantity(30))
    ));
    let first = discard(coal(12)).await.unwrap();
    assert_eq!(owned(&store, player, "resource.coal").await, 18);
    let (stranger, _) = register(&store).await;
    assert!(matches!(
        restore(stranger, first.entry_no).await,
        Err(TrashError::NothingToRestore)
    ));
    // Two restores at once give the stack back once.
    let (one, two) = tokio::join!(restore(user, first.entry_no), restore(user, first.entry_no));
    assert_eq!(u8::from(one.is_ok()) + u8::from(two.is_ok()), 1);
    assert_eq!(owned(&store, player, "resource.coal").await, 30);

    // The trash is not storage: entry eleven pushes the oldest out.
    let oldest = discard(coal(1)).await.unwrap();
    for _ in 1..TRASH_LIMIT {
        assert_eq!(discard(coal(1)).await.unwrap().dropped, 0);
    }
    assert_eq!(discard(coal(1)).await.unwrap().dropped, 1);
    assert!(matches!(
        restore(user, oldest.entry_no).await,
        Err(TrashError::NothingToRestore)
    ));
    sqlx::query("UPDATE trash_entries SET expires_at = now() WHERE player_id = $1")
        .bind(player)
        .execute(pool)
        .await
        .unwrap();
    assert!(trash_entries_v1(pool, user).await.unwrap().is_empty());
    expire_trash_v1(pool).await.unwrap();
    assert_eq!(owned(&store, player, "resource.coal").await, 19);
}

#[tokio::test]
async fn starter_and_marked_equipment_cannot_be_discarded() {
    let Some(store) = test_store().await else {
        return;
    };
    let pool = store.pool();
    let (user, player) = register(&store).await;
    let discard = async |item: Uuid| {
        let tx = pool.begin().await.unwrap();
        commit_discard_request_v1(tx, user, &key(), &DiscardTarget::Unique(item)).await
    };
    let item: Uuid = sqlx::query_scalar(
        "SELECT id FROM item_instances WHERE owner_player_id = $1 AND is_starter \
            AND definition_key LIKE '%sword%' LIMIT 1",
    )
    .bind(player)
    .fetch_one(pool)
    .await
    .unwrap();
    assert!(matches!(discard(item).await, Err(TrashError::NotFound)));
    let mut tx = pool.begin().await.unwrap();
    for sql in [
        "DELETE FROM equipment_slots WHERE item_instance_id = $1",
        "UPDATE item_instances SET location = 'TOOL_LOCKER' WHERE id = $1",
    ] {
        sqlx::query(sql).bind(item).execute(&mut *tx).await.unwrap();
    }
    tx.commit().await.unwrap();
    assert!(matches!(
        discard(item).await,
        Err(TrashError::NotDiscardable)
    ));
    sqlx::query(
        "UPDATE item_instances SET is_starter = FALSE, is_account_bound = FALSE, \
         is_discardable = TRUE WHERE id = $1",
    )
    .bind(item)
    .execute(pool)
    .await
    .unwrap();
    set_item_mark_v1(pool, user, item, ItemMark::Favorite, true)
        .await
        .unwrap();
    assert!(matches!(discard(item).await, Err(TrashError::Marked)));
    set_item_mark_v1(pool, user, item, ItemMark::Favorite, false)
        .await
        .unwrap();
    let location = async || -> String {
        sqlx::query_scalar("SELECT location FROM item_instances WHERE id = $1")
            .bind(item)
            .fetch_one(pool)
            .await
            .unwrap()
    };
    let entry = discard(item).await.unwrap().entry_no;
    assert_eq!(location().await, "TRASH_RECOVERY");
    let tx = pool.begin().await.unwrap();
    commit_trash_restore_request_v1(tx, user, &key(), entry)
        .await
        .unwrap();
    assert_eq!(location().await, "TOOL_LOCKER");
    let entry = discard(item).await.unwrap().entry_no;
    sqlx::query("UPDATE trash_entries SET expires_at = now() WHERE entry_no = $1")
        .bind(entry)
        .execute(pool)
        .await
        .unwrap();
    expire_trash_v1(pool).await.unwrap();
    assert_eq!(location().await, "DESTROYED");
}

/// Otherwise ten stacks could sit out a dangerous trip in the trash for free, which is the death
/// insurance the Market and trade rules exist to prevent.
#[tokio::test]
async fn a_true_death_reaches_the_stacks_in_the_trash() {
    let Some(store) = test_store().await else {
        return;
    };
    let (user, player) = register(&store).await;
    let keys = [
        "resource.coal",
        "resource.stone",
        "resource.redstone",
        "resource.lapis",
        "resource.deepslate",
        "resource.obsidian",
        "monster_loot.string",
        "monster_loot.bone_bundle",
        "monster_loot.slimeball",
        "monster_loot.tough_hide",
    ];
    // Each death rolls anew, so ten of them leave next to nothing behind.
    for item in keys {
        give(&store, player, item, 5).await;
        let tx = store.pool().begin().await.unwrap();
        let target = DiscardTarget::Stack {
            name: item.to_owned(),
            quantity: 5,
        };
        commit_discard_request_v1(tx, user, &key(), &target)
            .await
            .unwrap();
    }
    let operation: Uuid =
        sqlx::query_scalar("SELECT id FROM operations WHERE player_id = $1 LIMIT 1")
            .bind(player)
            .fetch_one(store.pool())
            .await
            .unwrap();
    let mut lost = 0;
    for seed in 0..10 {
        let mut tx = store.pool().begin().await.unwrap();
        let loss = settle_true_death_inventory(
            &mut tx,
            operation,
            player,
            RootSeed::from_bytes([seed; 32]),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        lost += loss.destroyed_trash;
        assert!(loss.destroyed_stacks.is_empty());
    }
    let left = trash_entries_v1(store.pool(), user).await.unwrap().len();
    assert_eq!(left + usize::try_from(lost).unwrap(), keys.len());
    assert!(
        lost >= 8,
        "only {lost} of 10 stacks were lost in ten deaths"
    );
}

/// Replies show names instead of keys, so every name must be the catalog's and usable in a command.
#[tokio::test]
async fn item_names_match_the_catalog_and_can_be_typed() {
    let Some(store) = test_store().await else {
        return;
    };
    let catalog: Vec<(String, String)> = sqlx::query_as(
        "SELECT c.content_key, c.display_name FROM active_content_registry a \
           JOIN content_catalog_entries c ON c.policy_version = a.version",
    )
    .fetch_all(store.pool())
    .await
    .unwrap();
    assert!(catalog.len() > 90);
    for (key, name) in catalog {
        assert_eq!(item_name(&key), Some(name), "{key}");
    }

    let (user, player) = register(&store).await;
    give(&store, player, "fishing.material_bundle.common", 2).await;
    let name = item_name("fishing.material_bundle.common").unwrap();
    let tx = store.pool().begin().await.unwrap();
    commit_open_request_v1(tx, user, &key(), &name, 1)
        .await
        .unwrap();
    let tx = store.pool().begin().await.unwrap();
    let target = DiscardTarget::Stack { name, quantity: 1 };
    commit_discard_request_v1(tx, user, &key(), &target)
        .await
        .unwrap();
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
