use graphite_services::{
    AutomationError, AutomationPurchase, AutomationTrack, DirectFishingBookPool,
    FishingDirectBookCandidateV1, Machine, automation_target_v1, commit_automation_fuel_request_v1,
    commit_automation_purchase_v1, commit_automation_start_v1, commit_automation_tool_request_v1,
    commit_fisher_collect_v1, commit_miner_collect_v1, commit_shop_buy_request_v1,
    direct_fishing_book_pool_members, issue_miner_challenge, load_machine,
    preview_automation_start_v1,
};
use graphite_store::{PgStore, TosDocument};
use uuid::Uuid;

#[tokio::test]
async fn unlock_and_upgrade_spend_activity_xp_once_at_the_confirmed_price() {
    let Some(store) = test_store().await else {
        return;
    };
    let (discord, player) = register(&store).await;
    sqlx::query("UPDATE player_progression SET activity_xp_points = 20000 WHERE player_id = $1")
        .bind(player)
        .execute(store.pool())
        .await
        .unwrap();
    let key = || format!("test:automation:{}", Uuid::now_v7());
    let begin = || async { store.pool().begin().await.unwrap() };
    let miner = Machine::Miner;

    let preview = commit_automation_purchase_v1(
        begin().await,
        discord,
        &key(),
        miner,
        AutomationPurchase::Unlock,
        0,
    )
    .await;
    assert!(matches!(
        preview,
        Err(AutomationError::CostChanged { cost: 15_000 })
    ));
    assert!(
        !load_machine(store.pool(), discord, miner)
            .await
            .unwrap()
            .unlocked
    );

    let unlock_key = key();
    let unlocked = commit_automation_purchase_v1(
        begin().await,
        discord,
        &unlock_key,
        miner,
        AutomationPurchase::Unlock,
        15_000,
    )
    .await
    .unwrap();
    assert_eq!(unlocked.activity_xp_after, 5_000);
    let replay = commit_automation_purchase_v1(
        begin().await,
        discord,
        &unlock_key,
        miner,
        AutomationPurchase::Unlock,
        15_000,
    )
    .await
    .unwrap();
    assert_eq!(replay, unlocked);

    let upgrade = AutomationPurchase::Upgrade {
        track: AutomationTrack::Radar,
        levels: Some(3),
    };
    let cost: i64 = (1..=3)
        .map(|level| AutomationTrack::Radar.level_cost(level).unwrap())
        .sum();
    let bought =
        commit_automation_purchase_v1(begin().await, discord, &key(), miner, upgrade, cost)
            .await
            .unwrap();
    assert_eq!(bought.quote.level_after, 3);
    assert_eq!(bought.activity_xp_after, 5_000 - cost);
    let view = load_machine(store.pool(), discord, miner).await.unwrap();
    assert!(view.levels.contains(&(AutomationTrack::Radar, 3)));

    sqlx::query("UPDATE player_balances SET wallet = 100000 WHERE player_id = $1")
        .bind(player)
        .execute(store.pool())
        .await
        .unwrap();
    commit_shop_buy_request_v1(begin().await, discord, &key(), "resource.coal", 40)
        .await
        .unwrap();
    assert!(matches!(
        commit_automation_fuel_request_v1(begin().await, discord, &key(), miner, 33).await,
        Err(AutomationError::HopperLimit)
    ));
    let fuel_key = key();
    for _ in 0..2 {
        let loaded =
            commit_automation_fuel_request_v1(begin().await, discord, &fuel_key, miner, 32)
                .await
                .unwrap();
        assert_eq!(loaded.coal_after, 32);
    }
    let taken = commit_automation_fuel_request_v1(begin().await, discord, &key(), miner, -2)
        .await
        .unwrap();
    assert_eq!(taken.coal_after, 30);
    let bag: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(quantity), 0)::BIGINT FROM item_stacks           WHERE player_id = $1 AND definition_key = 'resource.coal' AND location = 'ITEM_BAG'",
    )
    .bind(player)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(bag, 10);

    let pickaxe = Uuid::now_v7();
    let mut tx = begin().await;
    sqlx::query(
        "INSERT INTO item_instances (id, definition_key, definition_version, owner_player_id, \
         created_by_operation_id, location, current_durability, max_durability) \
         SELECT $1, d.key, d.version, $2, (SELECT id FROM operations WHERE player_id = $2 LIMIT 1), \
                'TOOL_LOCKER', 10, 10 \
           FROM item_definition_versions d WHERE d.key = 'equipment.pickaxe.iron' AND d.version = 1",
    )
    .bind(pickaxe)
    .bind(player)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO item_instance_equipment_structural_state (item_instance_id, \
         creation_roll_numerator, creation_roll_denominator, upgrade_level, \
         normal_enchant_slot_capacity, special_enchant_slot_capacity) VALUES ($1, 1, 2, 0, 4, 3)",
    )
    .bind(pickaxe)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let location = || async {
        sqlx::query_scalar::<_, String>("SELECT location FROM item_instances WHERE id = $1")
            .bind(pickaxe)
            .fetch_one(store.pool())
            .await
            .unwrap()
    };
    commit_automation_tool_request_v1(begin().await, discord, &key(), miner, Some(pickaxe))
        .await
        .unwrap();
    assert_eq!(location().await, "AUTOMATION_SLOT");
    // Already installed, so it is no longer available from the Tool Locker.
    assert!(matches!(
        commit_automation_tool_request_v1(begin().await, discord, &key(), miner, Some(pickaxe))
            .await,
        Err(AutomationError::ToolUnavailable("Pickaxe"))
    ));
    // A trip needs the challenge answer; a wrong one consumes the challenge.
    let (left, right) = issue_miner_challenge(store.pool(), discord, 0)
        .await
        .unwrap();
    let answer = i32::from(left) + i32::from(right);
    for attempt in [answer + 1, answer] {
        assert!(matches!(
            commit_automation_start_v1(store.pool(), discord, &key(), miner, 0, attempt).await,
            Err(AutomationError::ChallengeFailed)
        ));
    }
    assert!(matches!(
        commit_automation_start_v1(store.pool(), discord, &key(), miner, 1, 0).await,
        Err(AutomationError::ChallengeFailed)
    ));
    // Without a depth the first target is the Surface, and nothing is spent by looking.
    assert_eq!(
        automation_target_v1(store.pool(), discord, miner, false)
            .await
            .unwrap(),
        0
    );
    assert!(matches!(
        preview_automation_start_v1(store.pool(), discord, miner, 1).await,
        Err(AutomationError::DepthLocked)
    ));
    let preview = preview_automation_start_v1(store.pool(), discord, miner, 0)
        .await
        .unwrap();
    assert_eq!(
        (
            preview.cycles,
            preview.coal,
            preview.runtime_seconds,
            preview.wear
        ),
        (2, 1, 240, Some(10))
    );
    let mine = preview.mine.unwrap();
    assert_eq!((mine.deepest, mine.density_percent), (0, 100));
    // The preview replaced the challenge above.
    let (left, right) = preview.challenge;
    let answer = i32::from(left) + i32::from(right);
    assert!(
        load_machine(store.pool(), discord, miner)
            .await
            .unwrap()
            .trip
            .is_none()
    );
    let start_key = key();
    let trip = commit_automation_start_v1(store.pool(), discord, &start_key, miner, 0, answer)
        .await
        .unwrap();
    // Ten durability is two cycles of five work units, which one Coal covers.
    assert_eq!(
        (trip.cycles, trip.coal_used, trip.runtime_seconds),
        (2, 1, 240)
    );
    assert_eq!(
        commit_automation_start_v1(store.pool(), discord, &start_key, miner, 0, answer)
            .await
            .unwrap(),
        trip
    );
    assert!(matches!(
        load_machine(store.pool(), discord, miner)
            .await
            .unwrap()
            .trip,
        Some((0, _))
    ));
    assert!(matches!(
        preview_automation_start_v1(store.pool(), discord, miner, 0).await,
        Err(AutomationError::TripActive)
    ));
    assert!(matches!(
        commit_automation_tool_request_v1(begin().await, discord, &key(), miner, None).await,
        Err(AutomationError::TripActive)
    ));
    assert!(matches!(
        commit_miner_collect_v1(begin().await, discord, &key()).await,
        Err(AutomationError::StillRunning(_))
    ));
    sqlx::query(
        "UPDATE automation_trips SET ends_at = now() - interval '1 second' WHERE player_id = $1",
    )
    .bind(player)
    .execute(store.pool())
    .await
    .unwrap();
    let collect_key = key();
    let collected = commit_miner_collect_v1(begin().await, discord, &collect_key)
        .await
        .unwrap();
    assert!(collected.activity_xp > 0 && !collected.drops.is_empty());
    assert_eq!(
        commit_miner_collect_v1(begin().await, discord, &collect_key)
            .await
            .unwrap(),
        collected
    );
    assert!(matches!(
        commit_miner_collect_v1(begin().await, discord, &key()).await,
        Err(AutomationError::NoTrip)
    ));
    commit_automation_tool_request_v1(begin().await, discord, &key(), miner, None)
        .await
        .unwrap();
    assert_eq!(location().await, "TOOL_LOCKER");
    assert!(view.levels.contains(&(AutomationTrack::Drill, 0)));
    // The same confirmation no longer matches: the next three levels cost more.
    assert!(matches!(
        commit_automation_purchase_v1(begin().await, discord, &key(), miner, upgrade, cost).await,
        Err(AutomationError::CostChanged { .. } | AutomationError::InsufficientActivityXp { .. })
    ));
}

#[tokio::test]
async fn starter_tools_work_in_both_machines_and_never_wear() {
    let Some(store) = test_store().await else {
        return;
    };
    let (discord, player) = register(&store).await;
    let key = || format!("test:automation:{}", Uuid::now_v7());
    for (machine, code, tool) in [
        (Machine::Miner, "MINER", "equipment.pickaxe.wood.starter"),
        (Machine::Fisher, "FISHER", "equipment.rod.basic.starter"),
    ] {
        sqlx::query(
            "INSERT INTO automation_machines (player_id, machine, levels, fuel_coal) \
             VALUES ($1, $2, '{}'::jsonb, 1)",
        )
        .bind(player)
        .bind(code)
        .execute(store.pool())
        .await
        .unwrap();
        let mut tx = store.pool().begin().await.unwrap();
        let tool: Uuid = sqlx::query_scalar(
            "UPDATE item_instances SET location = 'TOOL_LOCKER' \
              WHERE owner_player_id = $1 AND definition_key = $2 RETURNING id",
        )
        .bind(player)
        .bind(tool)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        sqlx::query("DELETE FROM equipment_slots WHERE item_instance_id = $1")
            .bind(tool)
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let tx = store.pool().begin().await.unwrap();
        commit_automation_tool_request_v1(tx, discord, &key(), machine, Some(tool))
            .await
            .unwrap();
        if machine == Machine::Fisher {
            // An unlocked River stays closed to the unbreakable Rod, as it does for /fish.
            sqlx::query(
                "INSERT INTO player_fishing_area_unlocks (player_id, area, granted_by_operation_id) \
                 SELECT player_id, 'RIVER', id FROM operations WHERE player_id = $1 LIMIT 1",
            )
            .bind(player)
            .execute(store.pool())
            .await
            .unwrap();
            let (left, right) = issue_miner_challenge(store.pool(), discord, 1)
                .await
                .unwrap();
            let answer = i32::from(left) + i32::from(right);
            assert!(matches!(
                commit_automation_start_v1(store.pool(), discord, &key(), machine, 1, answer).await,
                Err(AutomationError::StarterRodOutsidePool)
            ));
        }
        let (left, right) = issue_miner_challenge(store.pool(), discord, 0)
            .await
            .unwrap();
        let answer = i32::from(left) + i32::from(right);
        let trip = commit_automation_start_v1(store.pool(), discord, &key(), machine, 0, answer)
            .await
            .unwrap();
        // One Coal's worth of work, not cut short by wear.
        assert!(trip.cycles >= 3, "{trip:?}");
        let state: (Option<i64>, bool) = sqlx::query_as(
            "SELECT current_durability::BIGINT, is_broken FROM item_instances WHERE id = $1",
        )
        .bind(tool)
        .fetch_one(store.pool())
        .await
        .unwrap();
        assert_eq!(state, (None, false));
    }
}

#[tokio::test]
async fn auto_fisher_stores_fish_and_delivers_them_once() {
    let Some(store) = test_store().await else {
        return;
    };
    let (discord, player) = register(&store).await;
    let key = || format!("test:automation:{}", Uuid::now_v7());
    let begin = || async { store.pool().begin().await.unwrap() };
    sqlx::query(
        "INSERT INTO automation_machines (player_id, machine, fuel_coal) VALUES ($1, 'FISHER', 5)",
    )
    .bind(player)
    .execute(store.pool())
    .await
    .unwrap();
    let rod = Uuid::now_v7();
    let mut tx = begin().await;
    sqlx::query(
        "INSERT INTO item_instances (id, definition_key, definition_version, owner_player_id, \
         created_by_operation_id, location, current_durability, max_durability) \
         SELECT $1, d.key, d.version, $2, (SELECT id FROM operations WHERE player_id = $2 LIMIT 1), \
                'AUTOMATION_SLOT', 40, 40 \
           FROM item_definition_versions d WHERE d.key = 'equipment.rod.iron' AND d.version = 1",
    )
    .bind(rod)
    .bind(player)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO item_instance_equipment_structural_state (item_instance_id, \
         creation_roll_numerator, creation_roll_denominator, upgrade_level, \
         normal_enchant_slot_capacity, special_enchant_slot_capacity) VALUES ($1, 1, 2, 0, 4, 3)",
    )
    .bind(rod)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query("UPDATE automation_machines SET tool_item_id = $2 WHERE player_id = $1")
        .bind(player)
        .bind(rod)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    // Ten activated Rare Bait: the 40-cast trip uses all ten.
    sqlx::query(
        "INSERT INTO item_stacks (player_id, definition_key, definition_version, location, quantity) \
         VALUES ($1, 'fishing.bait.rare', 1, 'ITEM_BAG', 10)",
    )

    .bind(player)
    .execute(store.pool())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO player_active_fishing_baits (player_id, bait_kind, definition_key, \
         definition_version, activated_by_operation_id) \
         SELECT $1, 'RARE', 'fishing.bait.rare', 1, id FROM operations WHERE player_id = $1 LIMIT 1",
    )
    .bind(player)
    .execute(store.pool())
    .await
    .unwrap();
    // Four active categories do not fit a Rod without Bait Rack.
    for kind in ["QUALITY", "STURDY", "SCHOOL"] {
        sqlx::query(
            "INSERT INTO player_active_fishing_baits (player_id, bait_kind, definition_key,              definition_version, activated_by_operation_id)              SELECT $1, $2, 'fishing.bait.' || LOWER($2), 1, id FROM operations               WHERE player_id = $1 LIMIT 1",
        )
        .bind(player)
        .bind(kind)
        .execute(store.pool())
        .await
        .unwrap();
    }
    let (left, right) = issue_miner_challenge(store.pool(), discord, 0)
        .await
        .unwrap();
    let refused = commit_automation_start_v1(
        store.pool(),
        discord,
        &key(),
        Machine::Fisher,
        0,
        i32::from(left) + i32::from(right),
    )
    .await;
    assert!(matches!(refused, Err(AutomationError::TooManyBaits)));
    sqlx::query(
        "DELETE FROM player_active_fishing_baits WHERE player_id = $1 AND bait_kind <> 'RARE'",
    )
    .bind(player)
    .execute(store.pool())
    .await
    .unwrap();
    let (left, right) = issue_miner_challenge(store.pool(), discord, 0)
        .await
        .unwrap();
    let trip = commit_automation_start_v1(
        store.pool(),
        discord,
        &key(),
        Machine::Fisher,
        0,
        i32::from(left) + i32::from(right),
    )
    .await
    .unwrap();
    // Forty durability is forty casts of 30 seconds.
    assert_eq!((trip.cycles, trip.runtime_seconds), (40, 1_200));
    let bait: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(quantity), 0)::BIGINT FROM item_stacks \
          WHERE player_id = $1 AND definition_key = 'fishing.bait.rare'",
    )
    .bind(player)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(bait, 0);
    sqlx::query(
        "UPDATE automation_trips SET ends_at = now() - interval '1 second' WHERE player_id = $1",
    )
    .bind(player)
    .execute(store.pool())
    .await
    .unwrap();
    // Add one Book to the stored trip so Collect issues it regardless of the rolls.
    let pool = DirectFishingBookPool::ShopCommon;
    let book = FishingDirectBookCandidateV1 {
        treasure_slot: 0,
        pool,
        enchant: direct_fishing_book_pool_members(pool)[0],
        level: 1,
    };
    sqlx::query(
        "UPDATE automation_trips SET books = $2 WHERE player_id = $1 AND machine = 'FISHER'",
    )
    .bind(player)
    .bind(serde_json::json!([book]))
    .execute(store.pool())
    .await
    .unwrap();
    let collect_key = key();
    let collected = commit_fisher_collect_v1(begin().await, discord, &collect_key)
        .await
        .unwrap();
    assert!(collected.delivered > 0 && collected.activity_xp > 0);
    assert_eq!(
        commit_fisher_collect_v1(begin().await, discord, &collect_key)
            .await
            .unwrap(),
        collected
    );
    let fish: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM item_instances WHERE owner_player_id = $1 AND location = 'CATCH_BAG'",
    )
    .bind(player)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(fish, collected.delivered);
    // The replayed Collect issued no second copy.
    let books: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM item_instances i            JOIN item_instance_finished_enchant_books b ON b.item_instance_id = i.id           WHERE i.owner_player_id = $1",
    )
    .bind(player)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(books, 1);
}

/// Spec section 26: every unit that Fortune adds costs a quarter of a block of geological pressure,
/// by hand and in the Auto Miner alike.
#[tokio::test]
async fn fortune_units_of_the_auto_miner_add_geological_pressure() {
    let Some(store) = test_store().await else {
        return;
    };
    let (discord, player) = register(&store).await;
    let key = || format!("test:automation:{}", Uuid::now_v7());
    let pickaxe = Uuid::now_v7();
    let mut tx = store.pool().begin().await.unwrap();
    sqlx::query(
        "INSERT INTO item_instances (id, definition_key, definition_version, owner_player_id, \
         created_by_operation_id, location, current_durability, max_durability) \
         SELECT $1, 'equipment.pickaxe.iron', 1, $2, id, 'TOOL_LOCKER', 2300, 2300 \
           FROM operations WHERE player_id = $2 LIMIT 1",
    )
    .bind(pickaxe)
    .bind(player)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO item_instance_equipment_structural_state (item_instance_id, \
         creation_roll_numerator, creation_roll_denominator, upgrade_level, \
         normal_enchant_slot_capacity, special_enchant_slot_capacity) VALUES ($1, 1, 2, 0, 4, 3)",
    )
    .bind(pickaxe)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO item_instance_embedded_enchants (item_instance_id, enchant_key, level) \
         VALUES ($1, 'FORTUNE', 10)",
    )
    .bind(pickaxe)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO automation_machines (player_id, machine, levels, fuel_coal) \
         VALUES ($1, 'MINER', '{\"deepseek\": 15, \"storage\": 100, \"pool\": 100}'::jsonb, 32)",
    )
    .bind(player)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let tx = store.pool().begin().await.unwrap();
    commit_automation_tool_request_v1(tx, discord, &key(), Machine::Miner, Some(pickaxe))
        .await
        .unwrap();
    // Dripstone Cavern: a fifth of the rolls are ore that Fortune multiplies.
    let (left, right) = issue_miner_challenge(store.pool(), discord, 3)
        .await
        .unwrap();
    let answer = i32::from(left) + i32::from(right);
    assert_eq!(
        automation_target_v1(store.pool(), discord, Machine::Miner, true)
            .await
            .unwrap(),
        3
    );
    commit_automation_start_v1(store.pool(), discord, &key(), Machine::Miner, 3, answer)
        .await
        .unwrap();
    let (drops, pressure): (serde_json::Value, i64) = sqlx::query_as(
        "SELECT t.drops, g.pressure_scaled FROM automation_trips t \
           JOIN player_mining_geological_pressure g ON g.player_id = t.player_id \
            AND g.depth_index = t.depth_index WHERE t.player_id = $1",
    )
    .bind(player)
    .fetch_one(store.pool())
    .await
    .unwrap();
    let delivered: Vec<(String, i64)> = drops
        .as_array()
        .unwrap()
        .iter()
        .map(|drop| {
            (
                drop["content_key"].as_str().unwrap().to_owned(),
                drop["quantity"].as_i64().unwrap(),
            )
        })
        .collect();
    let units: i64 = delivered.iter().map(|drop| drop.1).sum();
    let rock = ["resource.cobblestone", "resource.deepslate"];
    let ore: Vec<i64> = delivered
        .iter()
        .filter(|drop| !rock.contains(&drop.0.as_str()))
        .map(|drop| drop.1)
        .collect();
    // Fortune X makes six units out of five, so a sixth of the ore is extra.
    let extra = ore.iter().sum::<i64>() / 6;
    assert!(extra > 50, "a long trip was expected: {delivered:?}");
    let quarters =
        i64::try_from((i128::from(pressure) * 8_800 * 4 + 500_000_000_000) / 1_000_000_000_000)
            .unwrap();
    let expected = 4 * (units - extra) + extra;
    let tolerance = 3 * i64::try_from(ore.len()).unwrap();
    assert!(
        (quarters - expected).abs() <= tolerance,
        "{quarters} quarter units of pressure, expected about {expected}"
    );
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
