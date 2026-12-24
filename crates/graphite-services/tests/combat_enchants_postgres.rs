use graphite_core::{DomainRng, OperationId, RootSeed};
use graphite_services::{
    ArmorEffects, ArmorPieceState, ChestPrices, EncounterBias, KitInput, MANUAL_MINING_NUKE_DOMAIN,
    ManualMiningError, ManualMiningOutcome, ManualMiningReceiptV1, MiningDepth,
    PlayerSettingsError, SurvivalKit, SwordEffects, TOTEM_KEY, TotemPolicy,
    commit_manual_mining_request_v1, manual_mining_request_hash_v1, player_settings_v1,
    run_expedition_combat, set_timezone_v1, set_totem_policy_v1, settle_kill_rewards,
};
use graphite_store::{PgStore, TosDocument};
use uuid::Uuid;

const ARMOR: [(&str, &str); 4] = [
    ("ARMOR_HELMET", "equipment.armor.iron.helmet"),
    ("ARMOR_CHEST", "equipment.armor.iron.chest"),
    ("ARMOR_LEGS", "equipment.armor.iron.legs"),
    ("ARMOR_BOOTS", "equipment.armor.iron.boots"),
];

#[tokio::test]
async fn a_totem_saves_a_life_and_the_policy_decides_whether_to_stay() {
    let Some(store) = test_store().await else {
        return;
    };
    let (discord, player) = register(&store).await;
    give_totems(&store, player, 16).await;
    let escaped = mine_until(&store, discord, player, |receipt| {
        receipt.outcome != ManualMiningOutcome::Settled
    })
    .await;
    assert_eq!(escaped.outcome, ManualMiningOutcome::Escaped);
    assert_eq!(escaped.survival.totems, 1);
    assert_eq!(totems(&store, player).await, 15);
    assert!(escaped.drops.is_empty() && escaped.monster_drops.is_empty());
    assert_eq!((escaped.kill_money, escaped.base_activity_xp), (0, 0));
    assert_eq!((escaped.wallet_burn, escaped.activity_xp_lost), (0, 0));
    // The wear stays: one point of armor is left.
    let armor: i64 = sqlx::query_scalar(
        "SELECT SUM(i.current_durability)::BIGINT FROM equipment_slots s \
           JOIN item_instances i ON i.id = s.item_instance_id \
          WHERE s.player_id = $1 AND s.slot LIKE 'ARMOR_%'",
    )
    .bind(player)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(armor, 1);

    set_totem_policy_v1(store.pool(), discord, TotemPolicy::Continue)
        .await
        .unwrap();
    let mut before = totems(&store, player).await;
    let stayed = mine_until(&store, discord, player, |receipt| {
        receipt.survival.totems > 1 || receipt.outcome == ManualMiningOutcome::TrueDeath
    })
    .await;
    before -= i64::from(stayed.survival.totems);
    // One Totem, then two, then four. Trips before this one may have used a single Totem each.
    assert!([3, 7].contains(&stayed.survival.totems), "{stayed:?}");
    if stayed.outcome != ManualMiningOutcome::TrueDeath {
        assert!(totems(&store, player).await <= before);
    }
}

#[tokio::test]
async fn guardian_keeps_the_bags_and_breaks_the_gear() {
    let Some(store) = test_store().await else {
        return;
    };
    let (discord, player) = register(&store).await;
    let armor = wear(&store, player).await;
    enchant(&store, armor[1], "GUARDIAN", 2).await;
    let sword = equip_ordinary(&store, player, "SWORD", "equipment.sword.iron").await;
    sqlx::query("UPDATE player_progression SET activity_xp_points = 10000 WHERE player_id = $1")
        .bind(player)
        .execute(store.pool())
        .await
        .unwrap();
    let saved = loop {
        thin(&store, &armor).await;
        let receipt = mine_until(&store, discord, player, |_| true).await;
        if receipt.survival.guardian {
            break receipt;
        }
    };
    assert_eq!(saved.outcome, ManualMiningOutcome::GuardianSaved);
    assert!(saved.drops.is_empty() && saved.wallet_burn == 0);
    assert!(saved.activity_xp_lost > 0);
    assert_eq!(
        (saved.destroyed_item_stacks, saved.destroyed_catch_lots),
        (0, 0)
    );
    assert_eq!(level(&store, armor[1], "GUARDIAN").await, Some(1));
    for item in armor.into_iter().chain([sword]) {
        assert_eq!(item_state(&store, item).await, ("EQUIPPED".to_owned(), 0));
    }
}

#[tokio::test]
async fn nine_life_and_phoenix_are_paid_for_when_they_save() {
    let Some(store) = test_store().await else {
        return;
    };
    let (discord, player) = register(&store).await;
    let armor = wear(&store, player).await;
    for item in armor {
        enchant(&store, item, "NINE_LIFE", 9).await;
    }
    give_totems(&store, player, 16).await;
    loop {
        thin(&store, &armor).await;
        let receipt = mine_until(&store, discord, player, |_| true).await;
        if receipt.survival.nine_life {
            break;
        }
        refill_totems(&store, player).await;
    }
    let total: i64 = sqlx::query_scalar(
        "SELECT SUM(level)::BIGINT FROM item_instance_embedded_enchants \
          WHERE item_instance_id = ANY($1) AND enchant_key = 'NINE_LIFE'",
    )
    .bind(armor.as_slice())
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(total, 35);

    // Two survival families together are refused before anything is charged.
    enchant(&store, armor[1], "PHOENIX", 1).await;
    thin(&store, &armor).await;
    clear_cooldown(&store, player).await;
    let refused = mine(&store, discord, MiningDepth::ObsidianChasm).await;
    assert!(matches!(
        refused,
        Err(ManualMiningError::ConflictingSurvival)
    ));

    sqlx::query("DELETE FROM item_instance_embedded_enchants WHERE enchant_key = 'NINE_LIFE' AND item_instance_id = ANY($1)")
        .bind(armor.as_slice())
        .execute(store.pool())
        .await
        .unwrap();
    loop {
        thin(&store, &armor).await;
        let receipt = mine_until(&store, discord, player, |_| true).await;
        if receipt.survival.phoenix {
            break;
        }
        assert_eq!(level(&store, armor[1], "PHOENIX").await, Some(1));
        refill_totems(&store, player).await;
    }
    assert_eq!(level(&store, armor[1], "PHOENIX").await, None);
}

#[tokio::test]
async fn mending_spends_only_newly_earned_activity_exp() {
    let Some(store) = test_store().await else {
        return;
    };
    let (discord, player) = register(&store).await;
    let pickaxe = equip_ordinary(&store, player, "PICKAXE", "equipment.pickaxe.graphite").await;
    enchant(&store, pickaxe, "MENDING", 1).await;
    sqlx::query("UPDATE item_instances SET current_durability = 100 WHERE id = $1")
        .bind(pickaxe)
        .execute(store.pool())
        .await
        .unwrap();
    let receipt = mine(&store, discord, MiningDepth::Surface).await.unwrap();
    let restored = receipt.base_activity_xp / 5;
    assert!(restored > 0, "{}", receipt.base_activity_xp);
    assert_eq!(receipt.mending_xp, restored * 5);
    assert_eq!(item_state(&store, pickaxe).await.1, 99 + restored);
    let points: i64 = sqlx::query_scalar(
        "SELECT activity_xp_points FROM player_progression WHERE player_id = $1",
    )
    .bind(player)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(points, receipt.base_activity_xp - receipt.mending_xp);
}

#[tokio::test]
async fn walkers_follow_the_players_own_day_and_the_timezone_changes_rarely() {
    let Some(store) = test_store().await else {
        return;
    };
    let pool = store.pool();
    let (discord, player) = register(&store).await;
    let settings = player_settings_v1(pool, discord).await.unwrap();
    assert_eq!(settings.timezone, "Asia/Bangkok");
    assert_eq!(settings.totem_policy, TotemPolicy::Escape);
    assert!(matches!(
        set_timezone_v1(pool, discord, "Mars/Olympus").await,
        Err(PlayerSettingsError::UnknownTimezone)
    ));
    // The current timezone is not a change.
    set_timezone_v1(pool, discord, "asia/bangkok")
        .await
        .unwrap();
    let boots = wear(&store, player).await[3];
    let plain = mine(&store, discord, MiningDepth::Surface).await.unwrap();
    enchant(&store, boots, "DAY_WALKER", 10).await;
    clear_cooldown(&store, player).await;
    let first = mine(&store, discord, MiningDepth::Surface).await.unwrap();
    assert_eq!(
        first.cooldown_millis < plain.cooldown_millis,
        settings.is_day
    );
    // Twelve hours away it is the other half of the day.
    let other = set_timezone_v1(pool, discord, "etc/gmt+5").await.unwrap();
    assert_eq!(other, "Etc/GMT+5");
    let moved = player_settings_v1(pool, discord).await.unwrap();
    assert_ne!(moved.is_day, settings.is_day);
    clear_cooldown(&store, player).await;
    let second = mine(&store, discord, MiningDepth::Surface).await.unwrap();
    assert_ne!(second.cooldown_millis, first.cooldown_millis);
    assert!(matches!(
        set_timezone_v1(pool, discord, "Asia/Bangkok").await,
        Err(PlayerSettingsError::TimezoneCooldown(_))
    ));
    sqlx::query("UPDATE player_settings SET timezone_changed_at = now() - interval '31 days' WHERE player_id = $1")
        .bind(player)
        .execute(pool)
        .await
        .unwrap();
    set_timezone_v1(pool, discord, "UTC").await.unwrap();
}

#[tokio::test]
async fn a_nuke_pays_out_its_blast_and_breaks_the_pickaxe() {
    let Some(store) = test_store().await else {
        return;
    };
    let (discord, player) = register(&store).await;
    let pickaxe = equip_ordinary(&store, player, "PICKAXE", "equipment.pickaxe.iron").await;
    enchant(&store, pickaxe, "NUKE", 10).await;
    enchant(&store, pickaxe, "UNBREAKING", 10).await;
    enchant(&store, pickaxe, "MENDING", 1).await;
    // A trip whose stored random root makes the 0.025% check succeed.
    let operation = OperationId::from_uuid(Uuid::now_v7());
    let root = (0_u64..)
        .map(|seed| {
            let mut bytes = [0; 32];
            bytes[..8].copy_from_slice(&seed.to_be_bytes());
            bytes
        })
        .find(|bytes| {
            DomainRng::derive(
                RootSeed::from_bytes(*bytes),
                operation,
                MANUAL_MINING_NUKE_DOMAIN,
            )
            .sample_uniform_below(1_000_000)
            .unwrap()
                < 250
        })
        .unwrap();
    let key = plan_trip(
        &store,
        discord,
        player,
        operation,
        MiningDepth::Shallow,
        root,
    )
    .await;
    give_totems(&store, player, 16).await;
    set_totem_policy_v1(store.pool(), discord, TotemPolicy::Continue)
        .await
        .unwrap();
    let receipt = commit_manual_mining_request_v1(
        store.pool().begin().await.unwrap(),
        discord,
        &key,
        MiningDepth::Shallow,
    )
    .await
    .unwrap();
    assert_eq!(receipt.nuke_blast, Some(100));
    let (location, left) = item_state(&store, pickaxe).await;
    if receipt.outcome == ManualMiningOutcome::TrueDeath {
        assert_eq!(location, "DESTROYED");
    } else {
        assert_eq!((location.as_str(), left), ("EQUIPPED", 0));
        let mined: i64 = receipt.drops.iter().map(|drop| drop.quantity).sum();
        assert_eq!(mined, 100 + i64::from(receipt.roll_count));
        assert_eq!(receipt.mending_xp, 0);
    }
}

#[tokio::test]
async fn a_mob_chest_hands_over_its_books_and_equipment() {
    let Some(store) = test_store().await else {
        return;
    };
    let (discord, player) = register(&store).await;
    equip_ordinary(&store, player, "SWORD", "equipment.sword.graphite").await;
    for (slot, _) in ARMOR {
        let piece = slot.trim_start_matches("ARMOR_").to_lowercase();
        let definition = format!("equipment.armor.graphite.{piece}");
        equip_ordinary(&store, player, slot, &definition).await;
    }
    let integrity: Vec<i64> = sqlx::query_scalar(
        "SELECT i.current_durability FROM equipment_slots e JOIN item_instances i ON i.id = e.item_instance_id \
          WHERE e.player_id = $1 AND e.slot LIKE 'ARMOR%' \
          ORDER BY array_position(ARRAY['ARMOR_HELMET','ARMOR_CHEST','ARMOR_LEGS','ARMOR_BOOTS'], e.slot)",
    )
    .bind(player)
    .fetch_all(store.pool())
    .await
    .unwrap();
    let kit = KitInput {
        sword_damage: 25,
        sword_level: 0,
        petrify: false,
        protection_levels: 0,
        dodge_level: 0,
        sword: SwordEffects::default(),
        set: ArmorEffects::default(),
        bias: EncounterBias::default(),
        survival: SurvivalKit::default(),
        nuke_blast: None,
        blocks_per_minute: 18,
        armor: [0, 1, 2, 3].map(|index| {
            Some(ArmorPieceState {
                piece_index: index,
                integrity: u32::try_from(integrity[usize::from(index)]).unwrap(),
                unbreaking_level: 0,
                carry_ppm: 0,
            })
        }),
    };
    let prices: ChestPrices = sqlx::query_as(
        "SELECT p.content_key, p.canonical_appraisal FROM active_content_registry a \
           JOIN npc_price_entries p ON p.policy_version = a.version \
          WHERE p.canonical_appraisal IS NOT NULL",
    )
    .fetch_all(store.pool())
    .await
    .unwrap()
    .into_iter()
    .collect::<ChestPrices>();
    // Deep enough for frequent fights and generous chests.
    let depth = MiningDepth::ObsidianChasm;
    for want_book in [true, false] {
        let operation = OperationId::from_uuid(Uuid::now_v7());
        // The first stored root whose trip wins one.
        let (root, expected) = (0_u64..)
            .find_map(|seed| {
                let mut bytes = [0; 32];
                bytes[..8].copy_from_slice(&seed.to_be_bytes());
                let root = RootSeed::from_bytes(bytes);
                let trip = run_expedition_combat(root, operation.as_uuid(), depth, kit).unwrap();
                if trip.outcome != ManualMiningOutcome::Settled || trip.kills.is_empty() {
                    return None;
                }
                let rewards =
                    settle_kill_rewards(root, operation.as_uuid(), depth, 0, &trip.kills, &prices)
                        .unwrap();
                let won = if want_book {
                    rewards.books.len()
                } else {
                    rewards.gear.len()
                };
                (won > 0).then_some((bytes, rewards))
            })
            .unwrap();
        clear_cooldown(&store, player).await;
        // The seeds were searched with whole armor.
        sqlx::query(
            "UPDATE item_instances SET current_durability = max_durability, is_broken = FALSE \
              WHERE owner_player_id = $1 AND location = 'EQUIPPED'",
        )
        .bind(player)
        .execute(store.pool())
        .await
        .unwrap();
        let key = plan_trip(&store, discord, player, operation, depth, root).await;
        let trip = async || {
            let tx = store.pool().begin().await.unwrap();
            commit_manual_mining_request_v1(tx, discord, &key, depth)
                .await
                .unwrap()
        };
        let receipt = trip().await;
        assert_eq!(receipt.outcome, ManualMiningOutcome::Settled);
        assert_eq!(receipt.kill_money, expected.money);
        assert_eq!(
            receipt.chest_items.len(),
            expected.books.len() + expected.gear.len()
        );
        // A retry gives nothing twice.
        assert_eq!(trip().await, receipt);
        let issued: Vec<(String, String, Option<i64>)> = sqlx::query_as(
            "SELECT definition_key, location, current_durability FROM item_instances \
              WHERE owner_player_id = $1 AND created_by_operation_id = $2 ORDER BY location",
        )
        .bind(player)
        .bind(operation.as_uuid())
        .fetch_all(store.pool())
        .await
        .unwrap();
        assert_eq!(issued.len(), receipt.chest_items.len());
        if want_book {
            assert!(issued.contains(&(
                "enchant.book.finished".to_owned(),
                "ITEM_BAG".to_owned(),
                None
            )));
        } else {
            let (key, _) = &expected.gear[0];
            assert!(issued.iter().any(|(issued, location, durability)| {
                issued == key && location == "TOOL_LOCKER" && *durability > Some(0)
            }));
        }
    }
}

#[tokio::test]
async fn every_piece_of_chest_equipment_can_be_issued() {
    use graphite_services::{EquipmentSlot as S, EquipmentTier as T, forge_recipe};
    let Some(store) = test_store().await else {
        return;
    };
    for tier in [T::Copper, T::Iron, T::Diamond, T::Obsidian] {
        for slot in [
            S::Pickaxe,
            S::Sword,
            S::FishingRod,
            S::Helmet,
            S::Chestplate,
            S::Leggings,
            S::Boots,
        ] {
            let key = forge_recipe(tier, slot).unwrap().definition_key;
            let durability: Option<i64> = sqlx::query_scalar(
                "SELECT (data->>'ordinary_durability')::BIGINT FROM item_definition_versions \
                  WHERE key = $1 AND version = 1",
            )
            .bind(&key)
            .fetch_one(store.pool())
            .await
            .unwrap();
            assert!(durability > Some(0), "{key}");
        }
    }
}

/// Stores a pending trip with a chosen random root and funds it. Returns its request key.
async fn plan_trip(
    store: &PgStore,
    discord: u64,
    player: Uuid,
    operation: OperationId,
    depth: MiningDepth,
    root: [u8; 32],
) -> String {
    let key = format!("test:mine:{}", Uuid::now_v7());
    sqlx::query("UPDATE player_balances SET wallet = 10000 WHERE player_id = $1")
        .bind(player)
        .execute(store.pool())
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO operations (id, external_request_key, actor_discord_user_id, player_id, \
         kind, state, policy_version, request_hash, rng_root) \
         VALUES ($1, $2, $3, $4, 'MANUAL_MINING', 'PENDING', 1, $5, $6)",
    )
    .bind(operation.as_uuid())
    .bind(&key)
    .bind(i64::try_from(discord).unwrap())
    .bind(player)
    .bind(manual_mining_request_hash_v1(depth).as_slice())
    .bind(root.as_slice())
    .execute(store.pool())
    .await
    .unwrap();
    key
}

async fn mine(
    store: &PgStore,
    discord: u64,
    depth: MiningDepth,
) -> Result<ManualMiningReceiptV1, ManualMiningError> {
    commit_manual_mining_request_v1(
        store.pool().begin().await.unwrap(),
        discord,
        &format!("test:mine:{}", Uuid::now_v7()),
        depth,
    )
    .await
}

/// Goes back to the Obsidian Chasm, funded and rested, until a trip matches.
async fn mine_until(
    store: &PgStore,
    discord: u64,
    player: Uuid,
    done: impl Fn(&ManualMiningReceiptV1) -> bool,
) -> ManualMiningReceiptV1 {
    for _ in 0..400 {
        clear_cooldown(store, player).await;
        sqlx::query("UPDATE player_balances SET wallet = 10000 WHERE player_id = $1")
            .bind(player)
            .execute(store.pool())
            .await
            .unwrap();
        let receipt = mine(store, discord, MiningDepth::ObsidianChasm)
            .await
            .unwrap();
        if done(&receipt) {
            return receipt;
        }
    }
    panic!("400 trips without the expected result");
}

async fn clear_cooldown(store: &PgStore, player: Uuid) {
    sqlx::query("DELETE FROM player_manual_action_cooldowns WHERE player_id = $1")
        .bind(player)
        .execute(store.pool())
        .await
        .unwrap();
}

async fn wear(store: &PgStore, player: Uuid) -> [Uuid; 4] {
    let mut items = [Uuid::nil(); 4];
    for (item, (slot, definition)) in items.iter_mut().zip(ARMOR) {
        *item = equip_ordinary(store, player, slot, definition).await;
    }
    items
}

/// Leaves almost no armor, so the next fight is likely to be lethal.
async fn thin(store: &PgStore, armor: &[Uuid]) {
    sqlx::query(
        "UPDATE item_instances SET current_durability = 1, is_broken = FALSE WHERE id = ANY($1)",
    )
    .bind(armor)
    .execute(store.pool())
    .await
    .unwrap();
}

async fn enchant(store: &PgStore, item: Uuid, key: &str, level: i16) {
    sqlx::query(
        "INSERT INTO item_instance_embedded_enchants (item_instance_id, enchant_key, level) \
         VALUES ($1, $2, $3)",
    )
    .bind(item)
    .bind(key)
    .bind(level)
    .execute(store.pool())
    .await
    .unwrap();
}

async fn level(store: &PgStore, item: Uuid, key: &str) -> Option<i16> {
    sqlx::query_scalar(
        "SELECT level FROM item_instance_embedded_enchants \
          WHERE item_instance_id = $1 AND enchant_key = $2",
    )
    .bind(item)
    .bind(key)
    .fetch_optional(store.pool())
    .await
    .unwrap()
}

async fn give_totems(store: &PgStore, player: Uuid, quantity: i64) {
    sqlx::query(
        "INSERT INTO item_stacks (player_id, definition_key, definition_version, quantity, location) \
         VALUES ($1, $2, 1, $3, 'ITEM_BAG')",
    )
    .bind(player)
    .bind(TOTEM_KEY)
    .bind(quantity)
    .execute(store.pool())
    .await
    .unwrap();
}

async fn refill_totems(store: &PgStore, player: Uuid) {
    sqlx::query("DELETE FROM item_stacks WHERE player_id = $1")
        .bind(player)
        .execute(store.pool())
        .await
        .unwrap();
    give_totems(store, player, 16).await;
}

async fn totems(store: &PgStore, player: Uuid) -> i64 {
    sqlx::query_scalar(
        "SELECT COALESCE(SUM(quantity), 0)::BIGINT FROM item_stacks \
          WHERE player_id = $1 AND definition_key = $2",
    )
    .bind(player)
    .bind(TOTEM_KEY)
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
