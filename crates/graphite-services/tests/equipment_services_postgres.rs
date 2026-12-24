use graphite_services::{
    AdvancedForgeAction, CanonicalEnchant, EnchantCombineAction, EnchantCombineError, MasterAction,
    MasterError, ProtectionOrbTier, RepairAction, RepairError, RerollError, SlotOrbAttemptError,
    SlotOrbFamily, UpgradeAttemptAction, UpgradeAttemptError, commit_advanced_forge_request_v1,
    commit_alloy_request_v1, commit_enchant_book_request_v1, commit_enchant_combine_request_v1,
    commit_master_request_v1, commit_repair_request_v1, commit_reroll_request_v1,
    commit_slot_orb_attempt_request_v1, commit_upgrade_attempt_request_v1,
};
use graphite_store::{PgStore, TosDocument};
use uuid::Uuid;

#[tokio::test]
async fn boosts_are_quoted_and_spent_and_walkers_mutate() {
    let Some(store) = test_store().await else {
        return;
    };
    let (user, player) = register(&store).await;
    rich(&store, player).await;
    give(&store, player, "orb.enchant_catalyst", 1).await;
    let combine = async |request: &str, action: EnchantCombineAction| {
        let tx = store.pool().begin().await.unwrap();
        commit_enchant_combine_request_v1(tx, user, request, action).await
    };
    let mut action = EnchantCombineAction {
        first_book_id: book(&store, player, "EFFICIENCY", 9).await,
        second_book_id: book(&store, player, "EFFICIENCY", 9).await,
        confirmed_money: 0,
        extra_activity_exp: 200_000,
        catalyst: true,
    };
    let Err(EnchantCombineError::ConfirmationRequired {
        money,
        activity_exp: 225_000,
        success_percent,
    }) = combine(&key(), action).await
    else {
        panic!("expected a quote");
    };
    assert!((success_percent - 20.971).abs() < 1e-9, "{success_percent}");
    action.confirmed_money = money;
    let request = key();
    let before = balances(&store, player).await;
    let receipt = combine(&request, action).await.unwrap();
    assert_eq!(combine(&request, action).await.unwrap(), receipt);
    assert_eq!(receipt.target_level, 10);
    let after = balances(&store, player).await;
    assert_eq!((before.0 - after.0, before.1 - after.1), (money, 225_000));
    assert_eq!(owned(&store, player, "orb.enchant_catalyst").await, 0);

    // Without a Catalyst in the bag nothing else is charged either.
    let mut action = EnchantCombineAction {
        first_book_id: book(&store, player, "DAY_WALKER", 1).await,
        second_book_id: book(&store, player, "NIGHT_WALKER", 1).await,
        confirmed_money: 0,
        extra_activity_exp: 0,
        catalyst: true,
    };
    let Err(EnchantCombineError::ConfirmationRequired { money, .. }) =
        combine(&key(), action).await
    else {
        panic!("expected a quote");
    };
    action.confirmed_money = money;
    assert!(matches!(
        combine(&key(), action).await,
        Err(EnchantCombineError::Catalyst(_))
    ));
    assert_eq!(balances(&store, player).await, after);
    action.catalyst = false;
    let receipt = combine(&key(), action).await.unwrap();
    assert_eq!(
        (receipt.enchant_key.as_str(), receipt.target_level),
        ("SHADOW_WALKER", 1)
    );
    let destroyed = if receipt.result_book_id.is_some() {
        2
    } else {
        1
    };
    assert_eq!(receipt.destroyed_book_ids.len(), destroyed);
}

#[tokio::test]
async fn master_holds_two_full_repairs_and_then_disappears() {
    let Some(store) = test_store().await else {
        return;
    };
    let (user, player) = register(&store).await;
    let pickaxe = item(&store, player, "equipment.pickaxe.iron", "TOOL_LOCKER").await;
    let act = async |request: &str, action| {
        let tx = store.pool().begin().await.unwrap();
        commit_master_request_v1(tx, user, request, action).await
    };
    assert!(matches!(
        act(&key(), MasterAction::Buy).await,
        Err(MasterError::ActivityXp(_))
    ));
    rich(&store, player).await;
    let before = balances(&store, player).await;
    let request = key();
    let bought = act(&request, MasterAction::Buy).await.unwrap();
    assert_eq!(act(&request, MasterAction::Buy).await.unwrap(), bought);
    let tx = store.pool().begin().await.unwrap();
    commit_enchant_book_request_v1(tx, user, &key(), bought.book_id.unwrap(), pickaxe, 0)
        .await
        .unwrap();
    let repair = MasterAction::Repair { item_id: pickaxe };
    assert!(matches!(
        act(&key(), repair).await,
        Err(MasterError::NotDamaged)
    ));
    let upgrade = MasterAction::Upgrade {
        item_id: pickaxe,
        confirmed_top_up: 0,
    };
    act(&key(), upgrade).await.unwrap();
    assert!(matches!(
        act(&key(), upgrade).await,
        Err(MasterError::AlreadyMasterTwo)
    ));
    let after = balances(&store, player).await;
    assert_eq!((before.0 - after.0, before.1 - after.1), (0, 750_000));
    for left in [1, 0] {
        damage(&store, pickaxe).await;
        let receipt = act(&key(), repair).await.unwrap();
        assert_eq!((receipt.level, receipt.durability_restored), (left, 100));
        assert_eq!(durability(&store, pickaxe).await, (100, 100, false));
    }
    damage(&store, pickaxe).await;
    assert!(matches!(
        act(&key(), repair).await,
        Err(MasterError::ItemUnavailable)
    ));
}

#[tokio::test]
async fn a_reroll_uses_up_carving_and_charges_bound_gear_only_for_what_it_gains() {
    let Some(store) = test_store().await else {
        return;
    };
    let (user, player) = register(&store).await;
    rich(&store, player).await;
    for bound in [false, true] {
        let sword = item(&store, player, "equipment.sword.diamond", "TOOL_LOCKER").await;
        let reroll = async |request: &str, money| {
            let tx = store.pool().begin().await.unwrap();
            commit_reroll_request_v1(tx, user, request, sword, money).await
        };
        assert!(matches!(
            reroll(&key(), 0).await,
            Err(RerollError::ItemUnavailable)
        ));
        embed(&store, sword, "CARVING", 1).await;
        embed(&store, sword, "EMPOWERING", 10).await;
        if bound {
            sqlx::query(
                "INSERT INTO item_instance_soulbind_state (item_instance_id, is_soulbound) \
                 VALUES ($1, TRUE) \
                 ON CONFLICT (item_instance_id) DO UPDATE SET is_soulbound = TRUE",
            )
            .bind(sword)
            .execute(store.pool())
            .await
            .unwrap();
        }
        let Err(RerollError::Quote {
            money,
            roll_percent: 50.0,
        }) = reroll(&key(), 0).await
        else {
            panic!("expected a quote");
        };
        let before = balances(&store, player).await;
        let request = key();
        let receipt = reroll(&request, money).await.unwrap();
        assert_eq!(reroll(&request, money).await.unwrap(), receipt);
        assert_eq!(receipt.old_roll, 500_000);
        assert_eq!(
            balances(&store, player).await,
            (before.0 - receipt.money_spent, before.1)
        );
        if bound {
            assert!(receipt.money_spent <= money);
        } else {
            assert_eq!(receipt.money_spent, money);
        }
        let (roll, enchants): (f64, Vec<String>) = sqlx::query_as(
            "SELECT x.creation_roll_numerator::float8 / x.creation_roll_denominator::float8, \
                    ARRAY(SELECT enchant_key FROM item_instance_embedded_enchants e \
                           WHERE e.item_instance_id = x.item_instance_id) \
               FROM item_instance_equipment_structural_state x WHERE x.item_instance_id = $1",
        )
        .bind(sword)
        .fetch_one(store.pool())
        .await
        .unwrap();
        assert!((roll - f64::from(receipt.new_roll) / 1e6).abs() < 1e-12);
        assert_eq!(enchants, [CanonicalEnchant::Empowering.persisted_key()]);
    }
}

#[tokio::test]
async fn a_soulbound_item_never_pays_twice_for_the_same_appraisal() {
    let Some(store) = test_store().await else {
        return;
    };
    let (user, player) = register(&store).await;
    rich(&store, player).await;
    let upgrade = async |item_id, confirmed: Option<(u64, i64)>| {
        let (confirmed_target_level, confirmed_money_cost) = confirmed.unwrap_or_default();
        let action = UpgradeAttemptAction {
            item_id,
            confirmed_target_level,
            confirmed_money_cost,
            orb: None,
        };
        let tx = store.pool().begin().await.unwrap();
        commit_upgrade_attempt_request_v1(tx, user, &key(), action).await
    };
    let [free, bound] = [
        item(&store, player, "equipment.sword.netherite", "TOOL_LOCKER").await,
        item(&store, player, "equipment.sword.netherite", "TOOL_LOCKER").await,
    ];
    sqlx::query("INSERT INTO item_instance_soulbind_state (item_instance_id, is_soulbound) VALUES ($1, TRUE)")
        .bind(bound)
        .execute(store.pool())
        .await
        .unwrap();
    let Err(UpgradeAttemptError::Quote { material, .. }) = upgrade(bound, None).await else {
        panic!("expected a quote");
    };
    give(&store, player, material, 1_000).await;
    let plain = quoted(upgrade(free, None).await);
    let first = quoted(upgrade(bound, None).await);
    assert!(first.1 > plain.1, "the first +1 pays for protection");
    // +1 always succeeds.
    assert!(upgrade(bound, Some(first)).await.unwrap().succeeded);

    // A lost level comes back without a second charge.
    set_level(&store, bound, 0).await;
    assert_eq!(quoted(upgrade(bound, None).await), plain);
    let receipt = upgrade(bound, Some(plain)).await.unwrap();
    assert!(receipt.succeeded);
    assert_eq!(receipt.money_spent, plain.1);

    // Above the highest level paid for, protection costs Money again.
    set_level(&store, free, 1).await;
    let plain = quoted(upgrade(free, None).await);
    assert!(quoted(upgrade(bound, None).await).1 > plain.1);
}

#[tokio::test]
async fn a_forged_slot_orb_replaces_its_price() {
    let Some(store) = test_store().await else {
        return;
    };
    let (user, player) = register(&store).await;
    rich(&store, player).await;
    let sword = item(&store, player, "equipment.sword.iron", "TOOL_LOCKER").await;
    set_level(&store, sword, 5).await;
    let attempt = async |money| {
        let tx = store.pool().begin().await.unwrap();
        let family = SlotOrbFamily::NormalClass;
        commit_slot_orb_attempt_request_v1(tx, user, &key(), sword, family, money).await
    };
    let quote = async || match attempt(0).await {
        Err(SlotOrbAttemptError::ConfirmationRequired { money, .. }) => money,
        other => panic!("expected a quote, got {other:?}"),
    };
    let bought = quote().await;
    give(&store, player, "fishing.fragment.normal_slot_orb", 4).await;
    give(&store, player, "resource.gem.amethyst", 4).await;
    let tx = store.pool().begin().await.unwrap();
    commit_alloy_request_v1(tx, user, &key(), "Normal", 1)
        .await
        .unwrap();
    assert_eq!(owned(&store, player, "orb.slot.normal").await, 1);
    let held = quote().await;
    assert_eq!(bought - held, 100_000);
    attempt(held).await.unwrap();
    assert_eq!(owned(&store, player, "orb.slot.normal").await, 0);
}

#[tokio::test]
async fn armor_upgrades_raise_integrity_and_a_protection_orb_is_always_spent() {
    let Some(store) = test_store().await else {
        return;
    };
    let (user, player) = register(&store).await;
    rich(&store, player).await;
    give(&store, player, "resource.ingot.iron", 64).await;
    give(&store, player, "orb.protection.high", 1).await;
    let helmet = item(&store, player, "equipment.armor.iron.helmet", "TOOL_LOCKER").await;
    let base: i64 = sqlx::query_scalar(
        "SELECT (data->>'ordinary_durability')::BIGINT FROM item_definitions WHERE key = 'equipment.armor.iron.helmet'",
    )
    .fetch_one(store.pool())
    .await
    .unwrap();
    sqlx::query(
        "UPDATE item_instances SET current_durability = $2 / 2, max_durability = $2 WHERE id = $1",
    )
    .bind(helmet)
    .bind(base)
    .execute(store.pool())
    .await
    .unwrap();
    let mut action = UpgradeAttemptAction {
        item_id: helmet,
        confirmed_target_level: 0,
        confirmed_money_cost: 0,
        orb: Some(ProtectionOrbTier::High),
    };
    let attempt = async |action| {
        let tx = store.pool().begin().await.unwrap();
        commit_upgrade_attempt_request_v1(tx, user, &key(), action).await
    };
    assert!(matches!(
        attempt(action).await,
        Err(UpgradeAttemptError::OrbUseless)
    ));
    action.orb = None;
    (action.confirmed_target_level, action.confirmed_money_cost) = quoted(attempt(action).await);
    assert!(attempt(action).await.unwrap().succeeded);
    let (current, maximum, _) = durability(&store, helmet).await;
    let integrity = |level| {
        i64::from(
            graphite_services::upgraded_main_stat(u32::try_from(base).unwrap(), level).unwrap(),
        )
    };
    assert_eq!(maximum, integrity(1));
    assert!((current * 2 - maximum).abs() <= 2, "{current}/{maximum}");

    set_level(&store, helmet, 20).await;
    action.orb = Some(ProtectionOrbTier::High);
    (action.confirmed_target_level, action.confirmed_money_cost) = quoted(attempt(action).await);
    let receipt = attempt(action).await.unwrap();
    assert_eq!(owned(&store, player, "orb.protection.high").await, 0);
    let expected = if receipt.succeeded {
        21
    } else {
        20 - u64::from(receipt.downgraded)
    };
    assert_eq!(receipt.new_level, expected);
    if receipt.new_level != 20 {
        let (_, maximum, _) = durability(&store, helmet).await;
        assert_eq!(maximum, integrity(receipt.new_level));
        assert!(maximum > base, "{maximum} is not above {base}");
    }
    assert!(receipt.downgrade_prevented_by.is_none() || !receipt.downgraded);
}

#[tokio::test]
async fn grinding_saves_material_and_mosaic_returns_some_on_claim() {
    let Some(store) = test_store().await else {
        return;
    };
    let (user, player) = register(&store).await;
    rich(&store, player).await;
    give(&store, player, "resource.ingot.iron", 64).await;
    let sword = item(&store, player, "equipment.sword.iron", "TOOL_LOCKER").await;
    damage(&store, sword).await;
    let act = async |action| {
        let tx = store.pool().begin().await.unwrap();
        commit_repair_request_v1(tx, user, &key(), action).await
    };
    let quote = async || match act(RepairAction::Start {
        item_id: sword,
        confirmed_money_cost: 0,
    })
    .await
    {
        Err(RepairError::Quote { money, units, .. }) => (money, units),
        other => panic!("expected a quote, got {other:?}"),
    };
    let plain = quote().await;
    embed(&store, sword, "GRINDING", 10).await;
    let ground = quote().await;
    assert_eq!(ground.0, plain.0, "Grinding never lowers the Money cost");
    assert_eq!(ground.1, (plain.1 * 7 + 9) / 10);
    embed(&store, sword, "MOSAIC", 10).await;
    act(RepairAction::Start {
        item_id: sword,
        confirmed_money_cost: ground.0,
    })
    .await
    .unwrap();
    assert_eq!(
        owned(&store, player, "resource.ingot.iron").await,
        64 - ground.1
    );
    sqlx::query("UPDATE repair_jobs SET ready_at = now() WHERE item_instance_id = $1")
        .bind(sword)
        .execute(store.pool())
        .await
        .unwrap();
    let claimed = act(RepairAction::Claim).await.unwrap();
    assert!((0..=ground.1).contains(&claimed.refunded_units));
    assert_eq!(
        owned(&store, player, "resource.ingot.iron").await,
        64 - ground.1 + claimed.refunded_units
    );
    assert_eq!(durability(&store, sword).await, (100, 100, false));
}

#[tokio::test]
async fn promoted_armor_keeps_the_integrity_of_its_upgrade_level() {
    let Some(store) = test_store().await else {
        return;
    };
    let (user, player) = register(&store).await;
    rich(&store, player).await;
    give(&store, player, "material.netherite_billet", 64).await;
    let helmet = item(
        &store,
        player,
        "equipment.armor.obsidian.helmet",
        "TOOL_LOCKER",
    )
    .await;
    set_level(&store, helmet, 10).await;
    let act = async |action| {
        let tx = store.pool().begin().await.unwrap();
        commit_advanced_forge_request_v1(tx, user, &key(), action).await
    };
    act(AdvancedForgeAction::Promote {
        item_id: helmet,
        confirmed: true,
    })
    .await
    .unwrap();
    sqlx::query(
        "UPDATE advanced_forge_jobs SET ready_at = now() \
          WHERE job_id IN (SELECT id FROM service_jobs WHERE player_id = $1)",
    )
    .bind(player)
    .execute(store.pool())
    .await
    .unwrap();
    act(AdvancedForgeAction::Collect).await.unwrap();
    let base: i64 = sqlx::query_scalar(
        "SELECT (data->>'ordinary_durability')::BIGINT FROM item_definitions WHERE key = 'equipment.armor.netherite.helmet'",
    )
    .fetch_one(store.pool())
    .await
    .unwrap();
    let base = u32::try_from(base).unwrap();
    assert_eq!(
        durability(&store, helmet).await.1,
        i64::from(graphite_services::upgraded_main_stat(base, 10).unwrap())
    );
}

fn quoted<T: std::fmt::Debug>(result: Result<T, UpgradeAttemptError>) -> (u64, i64) {
    match result {
        Err(UpgradeAttemptError::Quote { target, money, .. }) => (target, money),
        other => panic!("expected a quote, got {other:?}"),
    }
}

async fn rich(store: &PgStore, player: Uuid) {
    for statement in [
        "UPDATE player_balances SET wallet = 1000000000000 WHERE player_id = $1",
        "UPDATE player_progression SET activity_xp_points = 100000000 WHERE player_id = $1",
    ] {
        sqlx::query(statement)
            .bind(player)
            .execute(store.pool())
            .await
            .unwrap();
    }
}

async fn balances(store: &PgStore, player: Uuid) -> (i64, i64) {
    sqlx::query_as(
        "SELECT b.wallet, p.activity_xp_points FROM player_balances b \
         JOIN player_progression p USING (player_id) WHERE b.player_id = $1",
    )
    .bind(player)
    .fetch_one(store.pool())
    .await
    .unwrap()
}

async fn give(store: &PgStore, player: Uuid, definition: &str, quantity: i64) {
    sqlx::query(
        "INSERT INTO item_stacks (player_id, definition_key, definition_version, location, quantity) \
         SELECT $1, key, definition_version, 'ITEM_BAG', $3 FROM item_definitions WHERE key = $2",
    )
    .bind(player)
    .bind(definition)
    .bind(quantity)
    .execute(store.pool())
    .await
    .unwrap();
}

async fn owned(store: &PgStore, player: Uuid, definition: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT COALESCE(SUM(quantity), 0)::BIGINT FROM item_stacks \
          WHERE player_id = $1 AND definition_key = $2",
    )
    .bind(player)
    .bind(definition)
    .fetch_one(store.pool())
    .await
    .unwrap()
}

async fn embed(store: &PgStore, item: Uuid, enchant: &str, level: i16) {
    sqlx::query(
        "INSERT INTO item_instance_embedded_enchants (item_instance_id, enchant_key, level) \
         VALUES ($1, $2, $3)",
    )
    .bind(item)
    .bind(enchant)
    .bind(level)
    .execute(store.pool())
    .await
    .unwrap();
}

async fn set_level(store: &PgStore, item: Uuid, level: i64) {
    sqlx::query(
        "UPDATE item_instance_equipment_structural_state SET upgrade_level = $2 \
          WHERE item_instance_id = $1",
    )
    .bind(item)
    .bind(level)
    .execute(store.pool())
    .await
    .unwrap();
}

async fn damage(store: &PgStore, item: Uuid) {
    sqlx::query("UPDATE item_instances SET current_durability = 0, is_broken = TRUE WHERE id = $1")
        .bind(item)
        .execute(store.pool())
        .await
        .unwrap();
}

async fn durability(store: &PgStore, item: Uuid) -> (i64, i64, bool) {
    sqlx::query_as(
        "SELECT current_durability, max_durability, is_broken FROM item_instances WHERE id = $1",
    )
    .bind(item)
    .fetch_one(store.pool())
    .await
    .unwrap()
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
