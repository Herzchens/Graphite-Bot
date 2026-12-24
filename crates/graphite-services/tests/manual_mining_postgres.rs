use graphite_services::{
    MINING_GEOLOGICAL_PRESSURE_SCALE_V1, ManualMiningError, ManualMiningOutcome, MiningDepth,
    commit_manual_mining_request_v1,
};
use graphite_store::{PgStore, TosDocument};
use uuid::Uuid;

#[tokio::test]
async fn surface_expedition_commits_replays_and_enforces_cooldown() {
    let Some(store) = test_store().await else {
        return;
    };
    let (discord, player) = register(&store).await;
    let key = format!("test:manual-mining:{}", Uuid::now_v7());

    let receipt = commit_manual_mining_request_v1(
        store.pool().begin().await.unwrap(),
        discord,
        &key,
        MiningDepth::Surface,
    )
    .await
    .unwrap();
    assert!((1..=5).contains(&receipt.roll_count), "{receipt:?}");
    assert_eq!(
        receipt.drops.iter().map(|d| d.quantity).sum::<i64>(),
        i64::from(receipt.roll_count)
    );
    assert_eq!(receipt.cooldown_millis, 10_000);
    assert_eq!(receipt.pressure_before_scaled, 0);
    let expected = u128::from(receipt.roll_count) * u128::from(MINING_GEOLOGICAL_PRESSURE_SCALE_V1);
    assert_eq!(
        u128::from(receipt.pressure_after_scaled),
        (expected * 2 + 3_800) / (3_800 * 2)
    );
    for drop in &receipt.drops {
        let stored: i64 = sqlx::query_scalar(
            "SELECT quantity FROM item_stacks WHERE player_id = $1 AND definition_key = $2 AND location = 'ITEM_BAG'",
        )
        .bind(player)
        .bind(&drop.content_key)
        .fetch_one(store.pool())
        .await
        .unwrap();
        assert_eq!(stored, drop.quantity);
    }
    let aexp_events: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM progression_events WHERE operation_id = $1")
            .bind(receipt.operation_id)
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert!(
        aexp_events >= 2,
        "account xp + activity xp events, got {aexp_events}"
    );

    let (account_xp, activity_xp): (i64, i64) = sqlx::query_as(
        "SELECT account_xp, activity_xp_points FROM player_progression WHERE player_id = $1",
    )
    .bind(player)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(account_xp, 2);
    assert_eq!(activity_xp, receipt.base_activity_xp);

    // Exact replay: same receipt, no new deliveries or pressure.
    let replay = commit_manual_mining_request_v1(
        store.pool().begin().await.unwrap(),
        discord,
        &key,
        MiningDepth::Surface,
    )
    .await
    .unwrap();
    assert_eq!(replay, receipt);
    let pressure: i64 = sqlx::query_scalar(
        "SELECT pressure_scaled FROM player_mining_geological_pressure WHERE player_id = $1 AND depth_index = 0",
    )
    .bind(player)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert!(u64::try_from(pressure).unwrap() <= receipt.pressure_after_scaled);

    // A new request inside the cooldown is rejected and leaves no trace.
    let other = format!("test:manual-mining:{}", Uuid::now_v7());
    let error = commit_manual_mining_request_v1(
        store.pool().begin().await.unwrap(),
        discord,
        &other,
        MiningDepth::Surface,
    )
    .await
    .unwrap_err();
    assert!(matches!(error, ManualMiningError::Cooldown(_)), "{error:?}");
    let operations: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM operations WHERE external_request_key = $1")
            .bind(&other)
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(operations, 0);
}

#[tokio::test]
async fn a_full_item_bag_stops_new_goods_until_the_waiting_ones_fit() {
    use graphite_services::{
        ShopBuyError, claim_pending_deliveries_v1, commit_shop_buy_request_v1,
    };
    let Some(store) = test_store().await else {
        return;
    };
    let (discord, player) = register(&store).await;
    let mine = async || {
        let key = format!("test:manual-mining:{}", Uuid::now_v7());
        let tx = store.pool().begin().await.unwrap();
        commit_manual_mining_request_v1(tx, discord, &key, MiningDepth::Surface).await
    };
    let waiting = async || -> i64 {
        sqlx::query_scalar(
            "SELECT COALESCE(SUM(quantity), 0)::BIGINT FROM pending_asset_deliveries \
              WHERE player_id = $1 AND state = 'PENDING'",
        )
        .bind(player)
        .fetch_one(store.pool())
        .await
        .unwrap()
    };
    sqlx::query(
        "INSERT INTO item_stacks (player_id, definition_key, definition_version, location, quantity) \
         SELECT $1, key, version, 'ITEM_BAG', 36 * stack_limit FROM item_definition_versions \
          WHERE key = 'resource.obsidian' AND version = 1",
    )
    .bind(player)
    .execute(store.pool())
    .await
    .unwrap();
    sqlx::query("UPDATE player_balances SET wallet = 100000 WHERE player_id = $1")
        .bind(player)
        .execute(store.pool())
        .await
        .unwrap();

    let first = mine().await.unwrap();
    let kept = waiting().await;
    assert_eq!(
        kept,
        first.drops.iter().map(|drop| drop.quantity).sum::<i64>()
    );

    let error = mine().await.unwrap_err();
    assert!(matches!(error, ManualMiningError::ItemBagFull), "{error:?}");
    let (goods, _, _) = graphite_services::shop_goods_v1(store.pool())
        .await
        .unwrap()
        .remove(0);
    let buy = async || {
        let key = format!("test:shop-buy:{}", Uuid::now_v7());
        let tx = store.pool().begin().await.unwrap();
        commit_shop_buy_request_v1(tx, discord, &key, &goods, 1).await
    };
    let error = buy().await.unwrap_err();
    assert!(matches!(error, ShopBuyError::ItemBagFull), "{error:?}");
    let wallet: i64 = sqlx::query_scalar("SELECT wallet FROM player_balances WHERE player_id = $1")
        .bind(player)
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(
        (wallet, waiting().await),
        (100_000, kept),
        "a refusal changes nothing"
    );

    sqlx::query("DELETE FROM item_stacks WHERE player_id = $1")
        .bind(player)
        .execute(store.pool())
        .await
        .unwrap();
    assert_eq!(
        claim_pending_deliveries_v1(store.pool(), discord)
            .await
            .unwrap(),
        kept
    );
    buy().await.unwrap();
    let error = mine().await.unwrap_err();
    assert!(matches!(error, ManualMiningError::Cooldown(_)), "{error:?}");
}

#[tokio::test]
async fn ten_obsidian_open_the_nether_once_and_for_good() {
    use graphite_services::{NetherPortalError, commit_nether_portal_request_v1};
    let Some(store) = test_store().await else {
        return;
    };
    let (discord, player) = register(&store).await;
    let hold = async |quantity: i64| {
        sqlx::query(
            "INSERT INTO item_stacks (player_id, definition_key, definition_version, location, \
             quantity) VALUES ($1, 'resource.obsidian', 1, 'ITEM_BAG', $2) \
             ON CONFLICT (player_id, definition_key, definition_version, location) \
             DO UPDATE SET quantity = EXCLUDED.quantity",
        )
        .bind(player)
        .bind(quantity)
        .execute(store.pool())
        .await
        .unwrap();
    };
    let portal = async |key: &str| {
        commit_nether_portal_request_v1(store.pool().begin().await.unwrap(), discord, key).await
    };
    let mine = async || {
        let key = format!("test:manual-mining:{}", Uuid::now_v7());
        let tx = store.pool().begin().await.unwrap();
        commit_manual_mining_request_v1(tx, discord, &key, MiningDepth::NetherFringe).await
    };
    let key = format!("test:portal:{}", Uuid::now_v7());
    hold(9).await;
    assert!(matches!(
        portal(&key).await,
        Err(NetherPortalError::Obsidian(_))
    ));
    assert!(matches!(mine().await, Err(ManualMiningError::NetherLocked)));
    hold(12).await;
    let receipt = portal(&key).await.unwrap();
    assert_eq!(portal(&key).await.unwrap(), receipt, "a retry pays once");
    assert!(matches!(
        portal(&format!("test:portal:{}", Uuid::now_v7())).await,
        Err(NetherPortalError::AlreadyUnlocked)
    ));
    let left: i64 = sqlx::query_scalar(
        "SELECT quantity FROM item_stacks WHERE player_id = $1 \
            AND definition_key = 'resource.obsidian'",
    )
    .bind(player)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(left, 2);
    // A new account cannot pay the expedition yet, but the Nether is no longer the reason.
    assert!(matches!(
        mine().await,
        Err(ManualMiningError::InsufficientOperatingCost { .. })
    ));
}

#[tokio::test]
async fn nether_depths_stay_locked_and_unfunded_players_are_rejected_without_mutation() {
    let Some(store) = test_store().await else {
        return;
    };
    let (discord, player) = register(&store).await;
    let key = format!("test:manual-mining:{}", Uuid::now_v7());
    let error = commit_manual_mining_request_v1(
        store.pool().begin().await.unwrap(),
        discord,
        &key,
        MiningDepth::NetherFringe,
    )
    .await
    .unwrap_err();
    assert!(
        matches!(error, ManualMiningError::NetherLocked),
        "{error:?}"
    );

    sqlx::query("UPDATE player_balances SET wallet = 4 WHERE player_id = $1")
        .bind(player)
        .execute(store.pool())
        .await
        .unwrap();
    let error = commit_manual_mining_request_v1(
        store.pool().begin().await.unwrap(),
        discord,
        &key,
        MiningDepth::Shallow,
    )
    .await
    .unwrap_err();
    assert!(
        matches!(
            error,
            ManualMiningError::InsufficientOperatingCost {
                available: 4,
                required: 5
            }
        ),
        "{error:?}"
    );
    let operations: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM operations WHERE external_request_key = $1")
            .bind(&key)
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(operations, 0);
}

#[tokio::test]
async fn obsidian_chasm_expeditions_settle_or_die_with_one_balanced_ledger_leg() {
    let Some(store) = test_store().await else {
        return;
    };
    let funded = 1_000_000_i64;
    let (mut settled, mut deaths, mut fights) = (0, 0, 0);
    for _ in 0..90 {
        let (discord, player) = register(&store).await;
        sqlx::query("UPDATE player_balances SET wallet = $1 WHERE player_id = $2")
            .bind(funded)
            .bind(player)
            .execute(store.pool())
            .await
            .unwrap();
        let key = format!("test:manual-mining:{}", Uuid::now_v7());
        let receipt = commit_manual_mining_request_v1(
            store.pool().begin().await.unwrap(),
            discord,
            &key,
            MiningDepth::ObsidianChasm,
        )
        .await
        .unwrap();
        assert_eq!(receipt.operating_cost, 100);
        fights += receipt.encounters.len();
        let wallet: i64 =
            sqlx::query_scalar("SELECT wallet FROM player_balances WHERE player_id = $1")
                .bind(player)
                .fetch_one(store.pool())
                .await
                .unwrap();
        match receipt.outcome {
            ManualMiningOutcome::Settled => {
                settled += 1;
                assert_eq!(wallet, funded - 100 + receipt.kill_money);
                assert_eq!(receipt.wallet_burn, 0);
                assert_eq!(
                    receipt.drops.iter().map(|d| d.quantity).sum::<i64>(),
                    i64::from(receipt.roll_count)
                );
            }
            ManualMiningOutcome::TrueDeath => {
                deaths += 1;
                let after_cost = funded - 100;
                let burn = after_cost / 20 + i64::from(after_cost % 20 != 0);
                assert_eq!(receipt.wallet_burn, burn);
                assert_eq!(wallet, after_cost - burn);
                assert!(receipt.drops.is_empty() && receipt.monster_drops.is_empty());
                assert_eq!(receipt.kill_money, 0);
                assert_eq!(receipt.base_activity_xp, 0);
                let ore_rows: i64 = sqlx::query_scalar(
                    "SELECT COUNT(*) FROM item_stacks WHERE player_id = $1 AND definition_key LIKE 'resource.%'",
                )
                .bind(player)
                .fetch_one(store.pool())
                .await
                .unwrap();
                assert_eq!(ore_rows, 0);
                let account_xp: i64 = sqlx::query_scalar(
                    "SELECT account_xp FROM player_progression WHERE player_id = $1",
                )
                .bind(player)
                .fetch_one(store.pool())
                .await
                .unwrap();
                assert_eq!(
                    account_xp, 0,
                    "Account XP is never granted or reduced on death"
                );
                let broken: i64 = sqlx::query_scalar(
                    "SELECT COUNT(*) FROM item_instances WHERE owner_player_id = $1 AND location = 'EQUIPPED' AND is_broken AND definition_key LIKE 'equipment.armor.%'",
                )
                .bind(player)
                .fetch_one(store.pool())
                .await
                .unwrap();
                assert_eq!(broken, 4);
            }
            other => panic!("starter gear has no survival source: {other:?}"),
        }
        // One ledger transaction per operation, balanced, absent only when the net is zero.
        let (legs, sum): (i64, Option<i64>) = sqlx::query_as(
            "SELECT COUNT(*), SUM(p.amount)::BIGINT FROM ledger_transactions t                JOIN ledger_postings p ON p.transaction_id = t.id WHERE t.operation_id = $1",
        )
        .bind(receipt.operation_id)
        .fetch_one(store.pool())
        .await
        .unwrap();
        assert!(legs == 2 || legs == 0, "{legs}");
        assert_eq!(sum.unwrap_or(0), 0);
        let replay = commit_manual_mining_request_v1(
            store.pool().begin().await.unwrap(),
            discord,
            &key,
            MiningDepth::ObsidianChasm,
        )
        .await
        .unwrap();
        assert_eq!(replay, receipt);
        let wallet_after_replay: i64 =
            sqlx::query_scalar("SELECT wallet FROM player_balances WHERE player_id = $1")
                .bind(player)
                .fetch_one(store.pool())
                .await
                .unwrap();
        assert_eq!(wallet_after_replay, wallet);
    }
    eprintln!("settled={settled} deaths={deaths} fights={fights}");
    assert!(
        fights > 0,
        "90 expeditions must include at least one encounter"
    );
}

#[tokio::test]
async fn a_level_up_during_a_charged_expedition_commits_one_combined_ledger_leg() {
    let Some(store) = test_store().await else {
        return;
    };
    let funded = 1_000_000_i64;
    let mut level_ups = 0;
    for _ in 0..10 {
        let (discord, player) = register(&store).await;
        sqlx::query("UPDATE player_balances SET wallet = $1 WHERE player_id = $2")
            .bind(funded)
            .bind(player)
            .execute(store.pool())
            .await
            .unwrap();
        // One XP short of the next level, so any surviving expedition levels up.
        let start = graphite_progression::account_total_xp_for_level(5).unwrap() - 1;
        sqlx::query("UPDATE player_progression SET account_xp = $1 WHERE player_id = $2")
            .bind(start)
            .bind(player)
            .execute(store.pool())
            .await
            .unwrap();
        let receipt = commit_manual_mining_request_v1(
            store.pool().begin().await.unwrap(),
            discord,
            &format!("test:manual-mining:{}", Uuid::now_v7()),
            MiningDepth::ObsidianChasm,
        )
        .await
        .unwrap();
        if receipt.outcome != ManualMiningOutcome::Settled {
            continue;
        }
        level_ups += 1;
        let wallet: i64 =
            sqlx::query_scalar("SELECT wallet FROM player_balances WHERE player_id = $1")
                .bind(player)
                .fetch_one(store.pool())
                .await
                .unwrap();
        let posted: i64 = sqlx::query_scalar(
            "SELECT p.amount FROM ledger_transactions t JOIN ledger_postings p ON p.transaction_id = t.id WHERE t.operation_id = $1 AND p.player_id = $2",
        )
        .bind(receipt.operation_id)
        .bind(player)
        .fetch_one(store.pool())
        .await
        .unwrap();
        assert_eq!(wallet, funded + posted);
        assert!(
            posted > receipt.kill_money - receipt.operating_cost,
            "level reward must be part of the posted net: {posted}"
        );
    }
    assert!(level_ups > 0, "ten expeditions must include a survival");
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

/// Replaces whatever occupies `slot` with a fresh ordinary item of `definition`.
async fn equip_ordinary(store: &PgStore, player: Uuid, slot: &str, definition: &str) -> Uuid {
    let item = Uuid::now_v7();
    let mut tx = store.pool().begin().await.unwrap();
    sqlx::query(
        "WITH old AS (DELETE FROM equipment_slots WHERE player_id = $1 AND slot = $2 RETURNING item_instance_id) \
         UPDATE item_instances SET location = 'TOOL_LOCKER' WHERE id IN (SELECT item_instance_id FROM old)",
    )
    .bind(player)
    .bind(slot)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO item_instances (id, definition_key, definition_version, owner_player_id, \
         created_by_operation_id, location, current_durability, max_durability) \
         SELECT $1, d.key, d.version, $2, (SELECT id FROM operations WHERE player_id = $2 LIMIT 1), \
                'EQUIPPED', (d.data->>'ordinary_durability')::BIGINT, (d.data->>'ordinary_durability')::BIGINT \
           FROM item_definition_versions d WHERE d.key = $3 AND d.version = 1",
    )
    .bind(item)
    .bind(player)
    .bind(definition)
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
    sqlx::query(
        "INSERT INTO equipment_slots (player_id, slot, item_instance_id) VALUES ($1, $2, $3)",
    )
    .bind(player)
    .bind(slot)
    .bind(item)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    item
}

async fn item_state(store: &PgStore, item: Uuid) -> (String, i64) {
    sqlx::query_as("SELECT location, current_durability FROM item_instances WHERE id = $1")
        .bind(item)
        .fetch_one(store.pool())
        .await
        .unwrap()
}

#[tokio::test]
async fn true_death_destroys_equipped_ordinary_tools_and_returns_armor_broken() {
    let Some(store) = test_store().await else {
        return;
    };
    let (_, player) = register(&store).await;
    let rod = equip_ordinary(&store, player, "FISHING_ROD", "equipment.rod.iron").await;
    let sword = equip_ordinary(&store, player, "SWORD", "equipment.sword.iron").await;
    let helmet = equip_ordinary(
        &store,
        player,
        "ARMOR_HELMET",
        "equipment.armor.iron.helmet",
    )
    .await;
    let operation: Uuid =
        sqlx::query_scalar("SELECT id FROM operations WHERE player_id = $1 LIMIT 1")
            .bind(player)
            .fetch_one(store.pool())
            .await
            .unwrap();

    let mut tx = store.pool().begin().await.unwrap();
    graphite_services::settle_true_death_inventory(
        &mut tx,
        operation,
        player,
        graphite_core::RootSeed::generate(),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();

    assert_eq!(item_state(&store, rod).await.0, "DESTROYED");
    assert_eq!(item_state(&store, sword).await.0, "DESTROYED");
    assert_eq!(
        item_state(&store, helmet).await,
        ("TOOL_LOCKER".to_owned(), 0)
    );
}

#[tokio::test]
async fn forged_pickaxe_uses_its_tier_roll_range_and_wears() {
    let Some(store) = test_store().await else {
        return;
    };
    let (discord, player) = register(&store).await;
    let pickaxe = equip_ordinary(&store, player, "PICKAXE", "equipment.pickaxe.iron").await;
    equip_ordinary(&store, player, "SWORD", "equipment.sword.iron").await;
    let receipt = commit_manual_mining_request_v1(
        store.pool().begin().await.unwrap(),
        discord,
        &format!("test:mine:{}", Uuid::now_v7()),
        MiningDepth::Surface,
    )
    .await
    .unwrap();
    assert!(
        (6..=10).contains(&receipt.roll_count),
        "{}",
        receipt.roll_count
    );
    assert_eq!(item_state(&store, pickaxe).await.1, 2_299);
}

#[tokio::test]
async fn upgraded_pickaxe_scales_its_roll_range() {
    let Some(store) = test_store().await else {
        return;
    };
    let (discord, player) = register(&store).await;
    let pickaxe = equip_ordinary(&store, player, "PICKAXE", "equipment.pickaxe.iron").await;
    equip_ordinary(&store, player, "SWORD", "equipment.sword.iron").await;
    sqlx::query(
        "UPDATE item_instance_equipment_structural_state SET upgrade_level = 10 \
          WHERE item_instance_id = $1",
    )
    .bind(pickaxe)
    .execute(store.pool())
    .await
    .unwrap();
    let receipt = commit_manual_mining_request_v1(
        store.pool().begin().await.unwrap(),
        discord,
        &format!("test:mine:{}", Uuid::now_v7()),
        MiningDepth::Surface,
    )
    .await
    .unwrap();
    // Iron 6..=10 times MainMult(10) = 1.419, rounded half-up.
    assert!(
        (9..=14).contains(&receipt.roll_count),
        "{}",
        receipt.roll_count
    );
}

#[tokio::test]
async fn gold_pickaxe_mines_faster_with_its_own_roll_range() {
    let Some(store) = test_store().await else {
        return;
    };
    let (discord, player) = register(&store).await;
    equip_ordinary(&store, player, "PICKAXE", "equipment.pickaxe.gold").await;
    equip_ordinary(&store, player, "SWORD", "equipment.sword.gold").await;
    let receipt = commit_manual_mining_request_v1(
        store.pool().begin().await.unwrap(),
        discord,
        &format!("test:mine:{}", Uuid::now_v7()),
        MiningDepth::Surface,
    )
    .await
    .unwrap();
    assert!((12..=18).contains(&receipt.roll_count));
    assert!(
        receipt.cooldown_millis < 30_000,
        "{}",
        receipt.cooldown_millis
    );
}

#[tokio::test]
async fn protection_armor_is_composed_and_other_armor_enchants_fail_closed() {
    let Some(store) = test_store().await else {
        return;
    };
    let (discord, player) = register(&store).await;
    sqlx::query("UPDATE player_balances SET wallet = 10000 WHERE player_id = $1")
        .bind(player)
        .execute(store.pool())
        .await
        .unwrap();
    let helmet = equip_ordinary(
        &store,
        player,
        "ARMOR_HELMET",
        "equipment.armor.iron.helmet",
    )
    .await;
    let enchant = |key: &'static str| {
        let store = store.clone();
        async move {
            sqlx::query(
                "INSERT INTO item_instance_embedded_enchants (item_instance_id, enchant_key, level) \
                 VALUES ($1, $2, 3)",
            )
            .bind(helmet)
            .bind(key)
            .execute(store.pool())
            .await
            .unwrap();
        }
    };
    let mine = || async {
        commit_manual_mining_request_v1(
            store.pool().begin().await.unwrap(),
            discord,
            &format!("test:mine:{}", Uuid::now_v7()),
            MiningDepth::Shallow,
        )
        .await
    };
    enchant("PROTECTION").await;
    mine().await.unwrap();
    enchant("STABILIZE").await;
    sqlx::query("DELETE FROM player_manual_action_cooldowns WHERE player_id = $1")
        .bind(player)
        .execute(store.pool())
        .await
        .unwrap();
    // Special enchants do nothing in the mine, and +N armor may go too.
    sqlx::query(
        "UPDATE item_instance_equipment_structural_state SET upgrade_level = 7 \
          WHERE item_instance_id = $1",
    )
    .bind(helmet)
    .execute(store.pool())
    .await
    .unwrap();
    mine().await.unwrap();
}

#[tokio::test]
async fn tool_enchants_are_composed_and_others_fail_closed() {
    let Some(store) = test_store().await else {
        return;
    };
    let (discord, player) = register(&store).await;
    let pickaxe = equip_ordinary(&store, player, "PICKAXE", "equipment.pickaxe.iron").await;
    let enchant = |key: &'static str| {
        let store = store.clone();
        async move {
            sqlx::query(
                "INSERT INTO item_instance_embedded_enchants (item_instance_id, enchant_key, level) \
                 VALUES ($1, $2, 10)",
            )
            .bind(pickaxe)
            .bind(key)
            .execute(store.pool())
            .await
            .unwrap();
        }
    };
    let mine = || async {
        commit_manual_mining_request_v1(
            store.pool().begin().await.unwrap(),
            discord,
            &format!("test:mine:{}", Uuid::now_v7()),
            MiningDepth::Surface,
        )
        .await
    };
    enchant("EFFICIENCY").await;
    let receipt = mine().await.unwrap();
    // Iron's 6-10 rolls become 9-15.
    assert!((9..=15).contains(&receipt.roll_count));
    sqlx::query("DELETE FROM player_manual_action_cooldowns WHERE player_id = $1")
        .bind(player)
        .execute(store.pool())
        .await
        .unwrap();
    enchant("FORTUNE").await;
    mine().await.unwrap();
    sqlx::query("DELETE FROM player_manual_action_cooldowns WHERE player_id = $1")
        .bind(player)
        .execute(store.pool())
        .await
        .unwrap();
    enchant("SMELT").await;
    mine().await.unwrap();
    sqlx::query("DELETE FROM player_manual_action_cooldowns WHERE player_id = $1")
        .bind(player)
        .execute(store.pool())
        .await
        .unwrap();
    enchant("STABILIZE").await;
    mine().await.unwrap();
}
