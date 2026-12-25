//! Manual `/mine` expedition (Mining v1 + Combat v1).
//!
//! Scope is deliberately fail-closed: Starter gear and ordinary gear carrying only composed enchants (Gold side-grade
//! tools excluded) are supported, and the Nether
//! depths stay locked until the Portal unlock exists. Surface has no encounter and costs nothing;
//! deeper Overworld depths charge the exact operating cost, run the encounter phase, and settle
//! ore, kill rewards and Wallet in one transaction (spec §23, §77.3, §77.9). True death voids the
//! provisional ore and rewards, burns Wallet, loses Activity EXP and destroys inventory (§37).

use blake3::Hasher;
use graphite_core::{DomainRng, OperationId, RngError, RootSeed};
use graphite_economy::{LockedWalletSpendContext, WalletSpendError, lock_new_wallet_spend_context};
use graphite_items::{
    StackConsumptionMutationError, StackConsumptionMutationRequest, StackDeliveryMutationError,
    StackDeliveryMutationRequest, apply_stack_consumption_mutation, apply_stack_delivery_mutation,
};
use graphite_progression::{
    AccountXpSettlementError, AccountXpSettlementRequest, ActivityXpError, ActivityXpMutationKind,
    ActivityXpMutationRequest, ProgressionMathError, activity_progress,
    activity_total_xp_for_level, activity_xp_to_next, apply_account_xp_settlement,
    apply_account_xp_settlement_with_deferred_ledger, apply_activity_xp_mutation,
    lock_account_xp_settlement_context, lock_activity_xp_settlement_context,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{Postgres, Row, Transaction};
use thiserror::Error;
use uuid::Uuid;

use crate::enchant_book::enchant_is_composed;
use crate::fishing_book_delivery::issue_finished_book;
use crate::forge_jobs::issue_equipment;
use crate::manual_mining_combat::SOULBIND_RUNE_KEY;
use crate::player_settings::{TotemPolicy, player_settings};
use crate::{ActionSpeedBonus, CanonicalEnchant};
use crate::{
    ArmorEffects, ArmorPieceState, ChestPrices, EncounterBias, EquipmentTier,
    ExpeditionCombatError, FishingDirectBookDeliveryError, KillRewardTotals, KitInput,
    MAX_LIVE_UPGRADE_LEVEL, MENDING_MANUAL_AEXP_PER_DURABILITY,
    MINING_SPECIAL_PROC_PROBABILITY_SCALE_PPM, ManualActionCooldownError, ManualActionKind,
    ManualMiningEncounterV1, ManualMiningOutcome, MiningCapabilityError, MiningDeathError,
    MiningDepth, MiningGeologyError, MiningPressurePolicyError, MiningPressureStateError,
    MiningSpecialProcPolicyError, NUKE_MAX_BLAST_PHYSICAL_BLOCKS, SurvivalKit, SurvivalUse,
    SwordEffects, apply_mining_disturbance, enforce_and_arm_manual_action_cooldown,
    fortune_extra_material_pressure_contribution, guardian_activity_level_loss,
    lock_recovered_mining_pressure, manual_mine_fish_cooldown_policy, manual_mining_base_aexp,
    mining_nuke_proc_policy, mining_operating_cost_policy, mining_pickaxe_allows_resource,
    mining_pressure_weighted_natural_rows, mining_trench_proc_policy,
    physical_block_pressure_contribution, run_expedition_combat, settle_kill_rewards,
    settle_true_death_inventory, true_death_aexp_loss, true_death_wallet_burn, upgraded_main_stat,
};

pub const MANUAL_MINING_OPERATION_KIND: &str = "MANUAL_MINING";
pub const MANUAL_MINING_OPERATION_POLICY_VERSION: i32 = 1;
pub const MANUAL_MINING_ACCOUNT_XP_REWARD: i64 = 2;
const STARTER_PICKAXE_KEY: &str = "equipment.pickaxe.wood.starter";
const STACK_DEFINITION_VERSION: i32 = 1;
/// The random stream that decides whether a Nuke goes off.
pub const MANUAL_MINING_NUKE_DOMAIN: &str = "mining.manual.v1.nuke";
pub const TOTEM_KEY: &str = "utility.totem";
const TERMINAL_MUTATION_KEY: &str = "manual_mining:terminal";
const TERMINAL_EVENT_KIND: &str = "MANUAL_MINING_EXPEDITION_COMMITTED";
const TERMINAL_OUTBOX_TOPIC: &str = "manual_mining.expedition.committed";
const AEXP_MUTATION_KEY: &str = "mining:aexp";

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ManualMiningDropV1 {
    pub content_key: String,
    pub quantity: i64,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct ManualMiningReceiptV1 {
    pub operation_id: Uuid,
    pub player_id: Uuid,
    pub depth_index: u8,
    pub roll_count: u8,
    pub pressure_before_scaled: u64,
    pub pressure_after_scaled: u64,
    pub drops: Vec<ManualMiningDropV1>,
    pub base_activity_xp: i64,
    pub cooldown_millis: u32,
    #[serde(default)]
    pub outcome: ManualMiningOutcome,
    #[serde(default)]
    pub operating_cost: i64,
    #[serde(default)]
    pub encounters: Vec<ManualMiningEncounterV1>,
    #[serde(default)]
    pub kill_money: i64,
    #[serde(default)]
    pub kill_activity_xp: i64,
    #[serde(default)]
    pub monster_drops: Vec<ManualMiningDropV1>,
    #[serde(default)]
    pub chest_grades: Vec<String>,
    /// Enchant Books and equipment from Mob Chests, described with their item numbers.
    #[serde(default)]
    pub chest_items: Vec<String>,
    /// Threat Signature of the trip, 0-100.
    #[serde(default)]
    pub threat: u8,
    #[serde(default)]
    pub wallet_burn: i64,
    #[serde(default)]
    pub activity_xp_lost: i64,
    #[serde(default)]
    pub destroyed_item_stacks: u32,
    #[serde(default)]
    pub destroyed_books: u32,
    #[serde(default)]
    pub destroyed_trash: u32,
    #[serde(default)]
    pub destroyed_catch_lots: u32,
    #[serde(default)]
    pub survival: SurvivalUse,
    /// Activity EXP that Mending turned into durability.
    #[serde(default)]
    pub mending_xp: i64,
    #[serde(default)]
    pub trench_blocks: u32,
    /// Blocks a Nuke blew up; the Pickaxe is Broken afterwards.
    #[serde(default)]
    pub nuke_blast: Option<u32>,
    /// The deeper depth a cave collapse moved the trip to.
    #[serde(default)]
    pub collapsed_to: Option<u8>,
}

#[derive(Debug, Error)]
pub enum ManualMiningError {
    #[error(
        "your Item Bag is full and earlier items still wait for space; sell something, or get more slots with `/storage`"
    )]
    ItemBagFull,
    #[error(transparent)]
    Event(#[from] crate::EventError),
    #[error(transparent)]
    Modifier(#[from] crate::ModifierError),
    #[error("the Nether is locked; build a portal with `/forge portal` (10 Obsidian)")]
    NetherLocked,
    #[error("cancel your locked trade before a death-risk expedition")]
    LockedTradeEscrow,
    #[error("this Sword (Gold, enchanted or +N) is not supported by Mining yet")]
    UnsupportedSword,
    #[error("enchanted or +N armor is not supported by Mining yet")]
    UnsupportedArmor,
    #[error("Guardian, Nine Life and Phoenix cannot be worn together; take one of them off")]
    ConflictingSurvival,
    #[error("this Pickaxe (Gold, enchanted or +N) is not supported by Mining yet")]
    UnsupportedPickaxe,
    #[error("manual mining requires an equipped {0}")]
    MissingEquipment(&'static str),
    #[error("equipped {0} is broken and cannot start a manual expedition")]
    BrokenEquipment(&'static str),
    #[error("equipped item state is inconsistent with its definition")]
    EquipmentIntegrityMismatch,
    #[error("no eligible resource remains for the equipped Pickaxe")]
    NoEligibleResource,
    #[error("player does not exist")]
    PlayerNotFound,
    #[error("Discord snowflake is outside the signed database range")]
    SnowflakeOutOfRange,
    #[error("external request key was reused with different Mining request provenance")]
    IdempotencyConflict,
    #[error("stored Mining operation is not a valid committed receipt")]
    StoredOperationIntegrityMismatch,
    #[error("stored Mining operation RNG root is malformed")]
    InvalidStoredRngRoot,
    #[error(transparent)]
    Cooldown(#[from] ManualActionCooldownError),
    #[error(transparent)]
    Pressure(#[from] MiningPressureStateError),
    #[error(transparent)]
    Geology(#[from] MiningGeologyError),
    #[error(transparent)]
    Capability(#[from] MiningCapabilityError),
    #[error(transparent)]
    Rng(#[from] RngError),
    #[error(transparent)]
    Wallet(#[from] WalletSpendError),
    #[error(transparent)]
    Combat(#[from] ExpeditionCombatError),
    #[error(transparent)]
    Death(#[from] MiningDeathError),
    #[error("Wallet has {available} Money but the expedition costs {required}")]
    InsufficientOperatingCost { available: i64, required: i64 },
    #[error(transparent)]
    Stack(#[from] StackDeliveryMutationError),
    #[error(transparent)]
    Book(#[from] FishingDirectBookDeliveryError),
    #[error(transparent)]
    Totem(#[from] StackConsumptionMutationError),
    #[error(transparent)]
    Level(#[from] ProgressionMathError),
    #[error(transparent)]
    SpecialProc(#[from] MiningSpecialProcPolicyError),
    #[error(transparent)]
    PressurePolicy(#[from] MiningPressurePolicyError),
    #[error(transparent)]
    AccountXp(#[from] AccountXpSettlementError),
    #[error(transparent)]
    ActivityXp(#[from] ActivityXpError),
    #[error("action-speed policy failed")]
    ActionSpeed,
    #[error("serialization failed: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("database error: {0}")]
    Database(Box<sqlx::Error>),
}

impl From<sqlx::Error> for ManualMiningError {
    fn from(value: sqlx::Error) -> Self {
        Self::Database(Box::new(value))
    }
}

#[must_use]
pub fn manual_mining_request_hash_v1(depth: MiningDepth) -> [u8; 32] {
    let mut hasher = Hasher::new();
    hasher.update(b"graphite.operation.manual-mining.v1\0");
    hasher.update(&[depth.index()]);
    *hasher.finalize().as_bytes()
}

/// Resolves or commits one manual `/mine` request keyed by `external_request_key`.
///
/// A COMMITTED request replays its stored receipt after validating actor, kind, policy version and
/// the domain-separated request hash. Any error means the caller must drop the transaction: cooldown,
/// pressure, deliveries, progression and the operation row are one atomic unit.
pub async fn commit_manual_mining_request_v1(
    mut tx: Transaction<'_, Postgres>,
    discord_user_id: u64,
    external_request_key: &str,
    depth: MiningDepth,
) -> Result<ManualMiningReceiptV1, ManualMiningError> {
    let combat_enabled = depth != MiningDepth::Surface;
    let actor =
        i64::try_from(discord_user_id).map_err(|_| ManualMiningError::SnowflakeOutOfRange)?;
    let request_hash = manual_mining_request_hash_v1(depth);

    let (operation_id, player_id, root) =
        match lock_operation(&mut tx, actor, external_request_key, &request_hash).await? {
            Resolution::Replay(receipt) => {
                tx.commit().await?;
                return Ok(*receipt);
            }
            Resolution::Pending {
                operation_id,
                player_id,
                root,
            } => (operation_id, player_id, root),
        };

    if depth.index() >= MiningDepth::NetherFringe.index()
        && !crate::nether_portal::nether_unlocked(&mut tx, player_id).await?
    {
        return Err(ManualMiningError::NetherLocked);
    }

    // Lock order: operation -> balance -> progression -> items.
    let operating_cost = mining_operating_cost_policy(depth)
        .money_per_expedition
        .get();
    let wallet = if combat_enabled {
        let LockedWalletSpendContext { wallet, .. } =
            lock_new_wallet_spend_context(&mut tx, operation_id, player_id).await?;
        if wallet < operating_cost {
            return Err(ManualMiningError::InsufficientOperatingCost {
                available: wallet,
                required: operating_cost,
            });
        }
        // Escrowed assets would survive death, so a locked trade blocks the expedition. The
        // balance lock above serializes this against locking a trade side.
        let escrowed: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM trade_offers o JOIN trade_sessions s ON s.id = o.session_id \
              WHERE o.player_id = $1 AND o.locked AND s.state = 'OPEN')",
        )
        .bind(player_id)
        .fetch_one(&mut *tx)
        .await?;
        if escrowed {
            return Err(ManualMiningError::LockedTradeEscrow);
        }
        wallet
    } else {
        0
    };
    lock_account_xp_settlement_context(&mut tx, operation_id, player_id).await?;
    let activity_context =
        lock_activity_xp_settlement_context(&mut tx, operation_id, player_id).await?;

    if crate::pending_claim::item_bag_overflows(&mut tx, player_id).await? {
        return Err(ManualMiningError::ItemBagFull);
    }

    let kit = preflight_equipment(&mut tx, player_id, combat_enabled).await?;
    let roll_range = kit.roll_range;

    let gold_pickaxe = kit.pickaxe_tier == EquipmentTier::Gold;
    let mut speed = Vec::new();
    if gold_pickaxe {
        // Gold Pickaxe: +10% mining action speed.
        speed.push(ActionSpeedBonus::new(1, 10).map_err(|_| ManualMiningError::ActionSpeed)?);
    }
    let settings = player_settings(&mut tx, player_id).await?;
    let walker = kit.walker_level(settings.is_day);
    if walker > 0 {
        // Day Walker X / Night Walker X: +5% mining speed during that half of the local day.
        speed.push(
            ActionSpeedBonus::new(u64::from(walker), 200)
                .map_err(|_| ManualMiningError::ActionSpeed)?,
        );
    }
    if kit.efficiency > 0 {
        // Efficiency X: +15% mining action-speed rating.
        speed.push(
            ActionSpeedBonus::new(3 * u64::from(kit.efficiency), 200)
                .map_err(|_| ManualMiningError::ActionSpeed)?,
        );
    }
    // Active events share the capped action-speed bucket (Spec §65); evaluated at commit time.
    let speed_event =
        crate::event_bonus_v1(&mut tx, crate::ModifierFamily::ActionSpeed, false).await?;
    if speed_event.applied_bp > 0 {
        speed.push(
            ActionSpeedBonus::new(speed_event.applied_bp.unsigned_abs(), 10_000)
                .map_err(|_| ManualMiningError::ActionSpeed)?,
        );
    }
    let cooldown =
        manual_mine_fish_cooldown_policy(&speed).map_err(|_| ManualMiningError::ActionSpeed)?;
    enforce_and_arm_manual_action_cooldown(
        &mut tx,
        operation_id,
        player_id,
        ManualActionKind::Mine,
        cooldown.cooldown_millis,
    )
    .await?;

    let operation = OperationId::from_uuid(operation_id);
    let pressure = lock_recovered_mining_pressure(&mut tx, player_id, depth).await?;
    let (roll_min, roll_max) = roll_range;
    let span = u64::from(roll_max - roll_min) + 1;
    let roll_count = u8::try_from(
        u64::from(roll_min)
            + DomainRng::derive(root, operation, "mining.manual.v1.roll_count")
                .sample_uniform_below(span)?,
    )
    .map_err(|_| ManualMiningError::EquipmentIntegrityMismatch)?;
    // Day Walker X / Night Walker X: +10% rolls; the fraction becomes one more roll by chance.
    let roll_count = if walker > 0 {
        let extra = u64::from(roll_count) * u64::from(walker);
        let chance = DomainRng::derive(root, operation, "mining.manual.v1.walker")
            .sample_uniform_below(100)?;
        u8::try_from(u64::from(roll_count) + extra / 100 + u64::from(chance < extra % 100))
            .map_err(|_| ManualMiningError::EquipmentIntegrityMismatch)?
    } else {
        roll_count
    };

    let rows: Vec<_> = mining_pressure_weighted_natural_rows(depth, pressure)?
        .into_iter()
        .filter_map(
            |row| match mining_pickaxe_allows_resource(kit.pickaxe_tier, row.content_key) {
                Ok(true) => Some(Ok(row)),
                Ok(false) => None,
                Err(error) => Some(Err(error)),
            },
        )
        .collect::<Result<_, _>>()?;
    if rows.is_empty() {
        return Err(ManualMiningError::NoEligibleResource);
    }
    // Gold Pickaxe: +20% relative rare-find weight; Treasure X: +60%. They add up (PROPOSED: gems and
    // Ancient Debris are the special pool).
    let rare_percent = 100 + 20 * u64::from(gold_pickaxe) + 6 * u64::from(kit.treasure);
    let weights: Vec<u64> = rows
        .iter()
        .map(|row| {
            let rare = row.content_key.starts_with("resource.gem.")
                || row.content_key == "resource.ancient_debris";
            row.weight
                .saturating_mul(if rare { rare_percent } else { 100 })
        })
        .collect();
    // Extra blocks draw from the same table but never trigger Trench or Nuke themselves, and give
    // no Activity EXP (PROPOSED).
    let trench_blocks = kit.trench_blocks(root, operation, roll_count)?;
    // PROPOSED: Surface stays the guaranteed safe tutorial area, so a Nuke never goes off there.
    let nuke_blast = if combat_enabled {
        kit.nuke_blast(root, operation)?
    } else {
        None
    };
    let blocks = u32::from(roll_count) + trench_blocks + nuke_blast.unwrap_or(0);
    let mut totals: std::collections::BTreeMap<&'static str, i64> =
        std::collections::BTreeMap::new();
    for roll in 0..blocks {
        let domain = format!("mining.manual.v1.roll.{roll}.resource");
        let index = DomainRng::derive(root, operation, &domain).sample_weighted(&weights)?;
        *totals.entry(rows[index].content_key).or_insert(0) += 1;
    }

    apply_fortune(&mut totals, kit.fortune, root, operation)?;
    let fortune_units = totals.values().sum::<i64>() - i64::from(blocks);

    let after = apply_mining_disturbance(
        &mut tx,
        player_id,
        depth,
        physical_block_pressure_contribution(u64::from(blocks)).checked_add(
            fortune_extra_material_pressure_contribution(fortune_units.unsigned_abs()),
        )?,
    )
    .await?;

    // Average roll times actions a minute.
    let blocks_per_minute =
        (u32::from(roll_min) + u32::from(roll_max)) * 30_000 / cooldown.cooldown_millis.max(1);
    let combat = if combat_enabled {
        let totems = lock_totems(&mut tx, player_id).await?;
        let escape = settings.totem_policy == TotemPolicy::Escape;
        Some(run_expedition_combat(
            root,
            operation_id,
            depth,
            kit.combat_input(totems, escape, nuke_blast, blocks_per_minute),
        )?)
    } else {
        None
    };
    // After a cave collapse the fights and their rewards belong to the deeper depth.
    let combat_depth = combat.as_ref().map_or(depth, |combat| combat.depth);
    let outcome = combat
        .as_ref()
        .map_or(ManualMiningOutcome::Settled, |combat| combat.outcome);
    let died = outcome == ManualMiningOutcome::TrueDeath;
    // Only a normal return keeps the trip's ore, EXP and monster rewards.
    let returned = outcome == ManualMiningOutcome::Settled;
    let rewards = match (&combat, returned) {
        (Some(combat), true) => {
            let prices = if combat.kills.is_empty() {
                ChestPrices::new()
            } else {
                chest_prices(&mut tx).await?
            };
            settle_kill_rewards(
                root,
                operation_id,
                combat_depth,
                kit.looting,
                &combat.kills,
                &prices,
            )?
        }
        _ => KillRewardTotals::default(),
    };

    let sword_turns = combat.as_ref().map_or(0, |combat| {
        combat
            .encounters
            .iter()
            .map(|encounter| i64::from(encounter.turns) + i64::from(encounter.bonus_hits))
            .sum()
    });
    kit.persist_tool_wear(&mut tx, sword_turns, root, operation)
        .await?;
    if let Some(combat) = &combat {
        kit.persist_armor(&mut tx, player_id, &combat.armor_after)
            .await?;
        if combat.survival.totems > 0 {
            apply_stack_consumption_mutation(
                &mut tx,
                &StackConsumptionMutationRequest {
                    operation_id,
                    player_id,
                    mutation_key: "mining:totem".to_owned(),
                    definition_key: TOTEM_KEY.to_owned(),
                    definition_version: STACK_DEFINITION_VERSION,
                    quantity: i64::from(combat.survival.totems),
                    source: "MANUAL_MINING_TOTEM".to_owned(),
                    provenance: json!({"activity": "MINING", "depth": depth.index()}),
                },
            )
            .await?;
        }
        if nuke_blast.is_some() {
            kit.destroy_pickaxe(&mut tx).await?;
        }
        kit.persist_survival(&mut tx, combat.survival).await?;
        if returned {
            kit.soul_grind(&mut tx, combat.kills.len(), root, operation)
                .await?;
        }
        if outcome == ManualMiningOutcome::GuardianSaved {
            break_equipped_gear(&mut tx, player_id).await?;
        }
    }

    let mut drops: Vec<ManualMiningDropV1> = if !returned {
        Vec::new()
    } else {
        totals
            .into_iter()
            .map(|(content_key, quantity)| ManualMiningDropV1 {
                content_key: content_key.to_owned(),
                quantity,
            })
            .collect()
    };
    apply_smelt(&mut tx, &mut drops, kit.smelt, root, operation).await?;
    for drop in &drops {
        apply_stack_delivery_mutation(
            &mut tx,
            &StackDeliveryMutationRequest {
                operation_id,
                player_id,
                mutation_key: format!("mining:drop:{}", drop.content_key),
                definition_key: drop.content_key.clone(),
                definition_version: STACK_DEFINITION_VERSION,
                quantity: drop.quantity,
                source: "MANUAL_MINING".to_owned(),
                provenance: json!({"activity": "MINING", "mode": "MANUAL", "depth": depth.index()}),
            },
        )
        .await?;
    }
    // The Rune is Rebirth-gated endgame loot; earlier accounts receive nothing in its place.
    let rebirths: i64 = sqlx::query_scalar("SELECT rebirth_count FROM players WHERE id = $1")
        .bind(player_id)
        .fetch_one(&mut *tx)
        .await?;
    let monster_drops: Vec<ManualMiningDropV1> = rewards
        .drops
        .iter()
        .filter(|(content_key, _)| rebirths > 0 || content_key != SOULBIND_RUNE_KEY)
        .map(|(content_key, quantity)| ManualMiningDropV1 {
            content_key: content_key.clone(),
            quantity: *quantity,
        })
        .collect();
    for drop in &monster_drops {
        apply_stack_delivery_mutation(
            &mut tx,
            &StackDeliveryMutationRequest {
                operation_id,
                player_id,
                mutation_key: format!("mining:monster:{}", drop.content_key),
                definition_key: drop.content_key.clone(),
                definition_version: STACK_DEFINITION_VERSION,
                quantity: drop.quantity,
                source: "MANUAL_MINING_KILL".to_owned(),
                provenance: json!({"activity": "MINING", "depth": depth.index()}),
            },
        )
        .await?;
    }

    let mut chest_items = Vec::with_capacity(rewards.books.len() + rewards.gear.len());
    for (index, (key, level)) in rewards.books.iter().enumerate() {
        let enchant = CanonicalEnchant::from_persisted_key(key)
            .ok_or(ManualMiningError::EquipmentIntegrityMismatch)?;
        let book = issue_finished_book(
            &mut tx,
            operation_id,
            player_id,
            format!("mining:chest:book:{index}"),
            (enchant, *level),
            "MOB_CHEST",
            json!({"depth": combat_depth.index()}),
        )
        .await?;
        chest_items.push(format!(
            "{} {level} `{}`",
            crate::spaced(enchant),
            book.item_instance_id
        ));
    }
    for (definition_key, roll) in &rewards.gear {
        let item_id = issue_equipment(
            &mut tx,
            operation_id,
            player_id,
            definition_key,
            1,
            i64::from(*roll),
        )
        .await?;
        chest_items.push(format!("{definition_key} `{item_id}`"));
    }

    let mut mending_xp = 0;
    let mut wallet_burn = 0;
    let mut level_money = 0;
    let (mut activity_xp_lost, mut destroyed_item_stacks, mut destroyed_catch_lots) = (0, 0, 0);
    let (mut destroyed_books, mut destroyed_trash) = (0, 0);
    let base_activity_xp = if !returned {
        0
    } else {
        manual_mining_base_aexp(depth, u64::from(roll_count))
    };
    let provenance = json!({"activity": "MINING", "mode": "MANUAL", "depth": depth.index(), "rolls": roll_count});
    if died {
        let wallet_after_cost = wallet - operating_cost;
        wallet_burn = true_death_wallet_burn(wallet_after_cost);
        activity_xp_lost = true_death_aexp_loss(activity_context.activity_xp_points);
        if activity_xp_lost > 0 {
            apply_activity_xp_mutation(
                &mut tx,
                &ActivityXpMutationRequest {
                    operation_id,
                    player_id,
                    mutation_key: "mining:death:aexp".to_owned(),
                    kind: ActivityXpMutationKind::Loss,
                    amount: activity_xp_lost,
                    source: "MANUAL_MINING_TRUE_DEATH".to_owned(),
                    provenance: provenance.clone(),
                },
            )
            .await?;
        }
        let loss = settle_true_death_inventory(&mut tx, operation_id, player_id, root).await?;
        destroyed_item_stacks = u32::try_from(loss.destroyed_stacks.len()).unwrap_or(u32::MAX);
        destroyed_books = loss.destroyed_books;
        destroyed_trash = loss.destroyed_trash;
        destroyed_catch_lots = loss.destroyed_catch_lots;
    } else if outcome == ManualMiningOutcome::GuardianSaved {
        activity_xp_lost = guardian_aexp_loss(activity_context.activity_xp_points)?;
        if activity_xp_lost > 0 {
            apply_activity_xp_mutation(
                &mut tx,
                &ActivityXpMutationRequest {
                    operation_id,
                    player_id,
                    mutation_key: "mining:guardian:aexp".to_owned(),
                    kind: ActivityXpMutationKind::Loss,
                    amount: activity_xp_lost,
                    source: "MANUAL_MINING_GUARDIAN".to_owned(),
                    provenance: provenance.clone(),
                },
            )
            .await?;
        }
    } else if returned {
        let request = AccountXpSettlementRequest {
            operation_id,
            player_id,
            amount: MANUAL_MINING_ACCOUNT_XP_REWARD + rewards.account_xp,
            source: "MANUAL_MINING".to_owned(),
            provenance: provenance.clone(),
        };
        // Charged expeditions own one combined ledger leg, so the level reward joins it.
        if combat_enabled {
            level_money = apply_account_xp_settlement_with_deferred_ledger(&mut tx, &request)
                .await?
                .level_money_reward;
        } else {
            apply_account_xp_settlement(&mut tx, &request).await?;
        }
        let aexp_event = crate::events::activity_xp_gain_bonus(&mut tx, player_id).await?;
        let earned = crate::apply_modifier_bonus(
            base_activity_xp + rewards.activity_xp,
            aexp_event.applied_bp,
        )?;
        apply_activity_xp_mutation(
            &mut tx,
            &ActivityXpMutationRequest {
                operation_id,
                player_id,
                mutation_key: AEXP_MUTATION_KEY.to_owned(),
                kind: ActivityXpMutationKind::Grant,
                amount: earned,
                source: "MANUAL_MINING".to_owned(),
                provenance: provenance.clone(),
            },
        )
        .await?;
        mending_xp = kit.mend(&mut tx, earned).await?;
        if mending_xp > 0 {
            apply_activity_xp_mutation(
                &mut tx,
                &ActivityXpMutationRequest {
                    operation_id,
                    player_id,
                    mutation_key: "mining:mending:aexp".to_owned(),
                    kind: ActivityXpMutationKind::Spend,
                    amount: mending_xp,
                    source: "MANUAL_MINING_MENDING".to_owned(),
                    provenance: provenance.clone(),
                },
            )
            .await?;
        }
    }
    if combat_enabled {
        settle_wallet_leg(
            &mut tx,
            operation_id,
            player_id,
            wallet,
            -operating_cost + rewards.money - wallet_burn + level_money,
            &json!({"cost": operating_cost, "kill_money": rewards.money, "burn": wallet_burn, "level_reward": level_money, "outcome": format!("{:?}", combat.as_ref().map(|c| c.outcome))}),
        )
        .await?;
    }

    let threat = combat.as_ref().map_or(0, |combat| combat.threat);
    let receipt = ManualMiningReceiptV1 {
        operation_id,
        player_id,
        depth_index: depth.index(),
        roll_count,
        pressure_before_scaled: pressure.scaled(),
        pressure_after_scaled: after.scaled(),
        drops,
        base_activity_xp,
        cooldown_millis: cooldown.cooldown_millis,
        outcome,
        survival: combat
            .as_ref()
            .map(|combat| combat.survival)
            .unwrap_or_default(),
        mending_xp,
        trench_blocks,
        nuke_blast,
        collapsed_to: (combat_depth != depth).then(|| combat_depth.index()),
        operating_cost,
        encounters: combat.map(|combat| combat.encounters).unwrap_or_default(),
        kill_money: rewards.money,
        kill_activity_xp: rewards.activity_xp,
        monster_drops,
        chest_grades: rewards.chest_grades,
        chest_items,
        threat,
        wallet_burn,
        activity_xp_lost,
        destroyed_item_stacks,
        destroyed_books,
        destroyed_trash,
        destroyed_catch_lots,
    };
    finalize(&mut tx, &receipt).await?;
    tx.commit().await?;
    Ok(receipt)
}

/// Canonical appraisals of the active registry.
pub(crate) async fn chest_prices(
    tx: &mut Transaction<'_, Postgres>,
) -> Result<ChestPrices, sqlx::Error> {
    let rows: Vec<(String, i64)> = sqlx::query_as(
        "SELECT p.content_key, p.canonical_appraisal FROM active_content_registry a \
           JOIN npc_price_entries p ON p.policy_version = a.version \
          WHERE p.canonical_appraisal IS NOT NULL",
    )
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows.into_iter().collect())
}

enum Resolution {
    Replay(Box<ManualMiningReceiptV1>),
    Pending {
        operation_id: Uuid,
        player_id: Uuid,
        root: RootSeed,
    },
}

async fn lock_operation(
    tx: &mut Transaction<'_, Postgres>,
    actor: i64,
    key: &str,
    request_hash: &[u8; 32],
) -> Result<Resolution, ManualMiningError> {
    const SELECT: &str = "SELECT id, actor_discord_user_id, player_id, kind, state, policy_version, \
         request_hash, rng_root, result FROM operations WHERE external_request_key = $1 FOR UPDATE";
    let mut row = sqlx::query(SELECT)
        .bind(key)
        .fetch_optional(&mut **tx)
        .await?;
    if row.is_none() {
        let player_id: Uuid = sqlx::query_scalar(
            "SELECT id FROM players WHERE discord_user_id = $1 AND status <> 'DELETED'",
        )
        .bind(actor)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(ManualMiningError::PlayerNotFound)?;
        sqlx::query(
            "INSERT INTO operations (id, external_request_key, actor_discord_user_id, player_id, \
             kind, state, policy_version, request_hash, rng_root) \
             VALUES ($1, $2, $3, $4, $5, 'PENDING', $6, $7, $8) ON CONFLICT (external_request_key) DO NOTHING",
        )
        .bind(OperationId::new().as_uuid())
        .bind(key)
        .bind(actor)
        .bind(player_id)
        .bind(MANUAL_MINING_OPERATION_KIND)
        .bind(MANUAL_MINING_OPERATION_POLICY_VERSION)
        .bind(request_hash.as_slice())
        .bind(RootSeed::generate().as_bytes().as_slice())
        .execute(&mut **tx)
        .await?;
        row = sqlx::query(SELECT)
            .bind(key)
            .fetch_optional(&mut **tx)
            .await?;
    }
    let row = row.ok_or(ManualMiningError::IdempotencyConflict)?;
    let operation_id: Uuid = row.try_get("id")?;
    let stored_player: Option<Uuid> = row.try_get("player_id")?;
    let stored_hash: Vec<u8> = row.try_get("request_hash")?;
    let kind: String = row.try_get("kind")?;
    let policy_version: i32 = row.try_get("policy_version")?;
    let stored_actor: i64 = row.try_get("actor_discord_user_id")?;
    if stored_actor != actor
        || kind != MANUAL_MINING_OPERATION_KIND
        || policy_version != MANUAL_MINING_OPERATION_POLICY_VERSION
        || stored_hash.as_slice() != request_hash.as_slice()
    {
        return Err(ManualMiningError::IdempotencyConflict);
    }
    let player_id = stored_player.ok_or(ManualMiningError::StoredOperationIntegrityMismatch)?;
    let state: String = row.try_get("state")?;
    if state == "COMMITTED" {
        let value: Option<serde_json::Value> = row.try_get("result")?;
        let receipt: ManualMiningReceiptV1 = serde_json::from_value(
            value.ok_or(ManualMiningError::StoredOperationIntegrityMismatch)?,
        )?;
        if receipt.operation_id != operation_id || receipt.player_id != player_id {
            return Err(ManualMiningError::StoredOperationIntegrityMismatch);
        }
        return Ok(Resolution::Replay(Box::new(receipt)));
    }
    if state != "PENDING" {
        return Err(ManualMiningError::StoredOperationIntegrityMismatch);
    }
    let root: Vec<u8> = row.try_get("rng_root")?;
    let bytes: [u8; 32] = root
        .try_into()
        .map_err(|_| ManualMiningError::InvalidStoredRngRoot)?;
    Ok(Resolution::Pending {
        operation_id,
        player_id,
        root: RootSeed::from_bytes(bytes),
    })
}

fn upgraded_stat(base: u32, level: u64) -> Result<u32, ManualMiningError> {
    upgraded_main_stat(base, level).map_err(|_| ManualMiningError::EquipmentIntegrityMismatch)
}

fn upgraded_roll(base: u8, level: u64) -> Result<u8, ManualMiningError> {
    u8::try_from(upgraded_stat(u32::from(base), level)?)
        .map_err(|_| ManualMiningError::EquipmentIntegrityMismatch)
}

/// The enchants of one item, or `None` when Mining does not compose one of them.
#[derive(Clone, Debug, Default)]
struct EnchantLevels(Vec<(CanonicalEnchant, u8)>);

impl EnchantLevels {
    fn read(category: &str, enchants: Option<&serde_json::Value>) -> Option<Self> {
        let Some(enchants) = enchants else {
            return Some(Self::default());
        };
        enchants
            .as_object()?
            .iter()
            .map(|(key, level)| {
                let enchant = CanonicalEnchant::from_persisted_key(key)
                    .filter(|enchant| enchant_is_composed(category, *enchant))?;
                let level = u8::try_from(level.as_u64()?)
                    .ok()
                    .filter(|level| *level <= 10)?;
                Some((enchant, level))
            })
            .collect::<Option<_>>()
            .map(Self)
    }

    fn get(&self, enchant: CanonicalEnchant) -> u8 {
        self.0
            .iter()
            .find(|(key, _)| *key == enchant)
            .map_or(0, |(_, level)| *level)
    }
}

/// Activity EXP that Guardian takes: the points down to the lower level with the same share of
/// progress inside the level.
fn guardian_aexp_loss(points: i64) -> Result<i64, ProgressionMathError> {
    let progress = activity_progress(points)?;
    let level = u32::try_from(progress.level).unwrap_or(u32::MAX);
    let target = progress.level - u64::from(guardian_activity_level_loss(level));
    let into = i128::from(progress.points_into_level) * i128::from(activity_xp_to_next(target)?)
        / i128::from(progress.points_for_next_level);
    let into = i64::try_from(into).map_err(|_| ProgressionMathError::ArithmeticOverflow)?;
    Ok(points - activity_total_xp_for_level(target)? - into)
}

/// Totems in the Item Bag, locked until the expedition commits.
async fn lock_totems(
    tx: &mut Transaction<'_, Postgres>,
    player_id: Uuid,
) -> Result<u32, sqlx::Error> {
    let quantity: Option<i64> = sqlx::query_scalar(
        "SELECT quantity FROM item_stacks WHERE player_id = $1 AND definition_key = $2 \
            AND definition_version = $3 AND location = 'ITEM_BAG' FOR UPDATE",
    )
    .bind(player_id)
    .bind(TOTEM_KEY)
    .bind(STACK_DEFINITION_VERSION)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(u32::try_from(quantity.unwrap_or(0)).unwrap_or(0))
}

/// Guardian keeps every equipped item, Broken.
async fn break_equipped_gear(
    tx: &mut Transaction<'_, Postgres>,
    player_id: Uuid,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE item_instances SET current_durability = 0, is_broken = TRUE \
          WHERE owner_player_id = $1 AND location = 'EQUIPPED' AND NOT is_unbreakable \
            AND max_durability IS NOT NULL",
    )
    .bind(player_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Fortune X: +20% expected quantity of ordinary ore, without extra wear, pressure or EXP.
pub(crate) fn apply_fortune(
    totals: &mut std::collections::BTreeMap<&'static str, i64>,
    level: u8,
    root: RootSeed,
    operation: OperationId,
) -> Result<(), RngError> {
    for (key, quantity) in totals.iter_mut() {
        if !is_fortune_ore(key) {
            continue;
        }
        // 2% per level = level/50; the remainder becomes one bonus unit by chance.
        let scaled = *quantity * i64::from(level);
        let domain = format!("mining.manual.v1.fortune.{key}");
        let bonus = DomainRng::derive(root, operation, &domain).sample_uniform_below(50)?
            < u64::try_from(scaled % 50).unwrap_or(0);
        *quantity += scaled / 50 + i64::from(bonus);
    }
    Ok(())
}

fn is_fortune_ore(key: &str) -> bool {
    key.starts_with("resource.ore.")
        || matches!(
            key,
            "resource.coal"
                | "resource.bauxite"
                | "resource.lapis"
                | "resource.redstone"
                | "resource.quartz.nether"
        )
}

/// Smelt X: each raw ore unit has a 20% chance (2% per level) to arrive as its ingot, with no fuel,
/// time or Smelting EXP.
pub(crate) async fn apply_smelt(
    tx: &mut Transaction<'_, Postgres>,
    drops: &mut Vec<ManualMiningDropV1>,
    level: u8,
    root: RootSeed,
    operation: OperationId,
) -> Result<(), ManualMiningError> {
    if level == 0 {
        return Ok(());
    }
    // One-to-one recipes only; Ancient Debris is a special drop and stays raw.
    let recipes: Vec<(String, String)> = sqlx::query_as(
        "SELECT i.content_key, r.output_content_key FROM active_content_registry a \
           JOIN content_recipes r ON r.policy_version = a.version AND r.recipe_kind = 'SMELT' \
           JOIN content_recipe_inputs i ON i.policy_version = r.policy_version \
            AND i.recipe_key = r.recipe_key \
          WHERE r.output_quantity = 1 AND i.quantity = 1 \
            AND i.content_key <> 'resource.ancient_debris'",
    )
    .fetch_all(&mut **tx)
    .await?;
    let mut ingots = std::collections::BTreeMap::<String, i64>::new();
    for drop in drops.iter_mut() {
        let Some((_, output)) = recipes.iter().find(|(input, _)| *input == drop.content_key) else {
            continue;
        };
        let mut smelted = 0;
        for unit in 0..drop.quantity {
            let domain = format!("mining.manual.v1.smelt.{}.{unit}", drop.content_key);
            if DomainRng::derive(root, operation, &domain).sample_uniform_below(50)?
                < u64::from(level)
            {
                smelted += 1;
            }
        }
        if smelted > 0 {
            drop.quantity -= smelted;
            *ingots.entry(output.clone()).or_insert(0) += smelted;
        }
    }
    drops.retain(|drop| drop.quantity > 0);
    drops.extend(
        ingots
            .into_iter()
            .map(|(content_key, quantity)| ManualMiningDropV1 {
                content_key,
                quantity,
            }),
    );
    Ok(())
}

/// Half-up `value × (denominator + step × level) / denominator`.
fn enchanted_stat(value: u32, level: u8, step: u32, denominator: u32) -> u32 {
    let scaled = u64::from(value) * u64::from(denominator + step * u32::from(level));
    u32::try_from((scaled + u64::from(denominator / 2)) / u64::from(denominator))
        .unwrap_or(u32::MAX)
}

/// Equipment facts the expedition needs, captured while the slots are locked.
/// Ordinary tiers composed by this slice: `(tier, Pickaxe rolls, Sword damage)`. Gold side-grade
/// effects are composed below; only the enchants in `enchant_is_composed` are composed.
fn ordinary_tool_stats(tier: &str) -> Option<(EquipmentTier, (u8, u8), u32)> {
    use EquipmentTier as T;
    Some(match tier {
        "WOOD" => (T::Wood, (1, 5), 3),
        "STONE" => (T::Stone, (2, 6), 4),
        "COPPER" => (T::Copper, (4, 8), 5),
        "GOLD" => (T::Gold, (12, 18), 8),
        "IRON" => (T::Iron, (6, 10), 7),
        "DIAMOND" => (T::Diamond, (9, 14), 10),
        "OBSIDIAN" => (T::Obsidian, (12, 18), 14),
        "NETHERITE" => (T::Netherite, (15, 22), 19),
        "GRAPHITE" => (T::Graphite, (18, 26), 25),
        _ => return None,
    })
}

pub(crate) struct AutomationPickaxe {
    pub tier: EquipmentTier,
    pub rolls: (u8, u8),
    pub fortune: u8,
    pub smelt: u8,
    pub unbreaking: u8,
    pub durability: i64,
    pub mending: bool,
}

/// Locks the Pickaxe installed in a machine and reads it with the manual stat rules; `None` when it
/// is broken or carries anything Mining does not compose.
pub(crate) async fn automation_pickaxe(
    tx: &mut Transaction<'_, Postgres>,
    player_id: Uuid,
    item_id: Uuid,
) -> Result<Option<AutomationPickaxe>, sqlx::Error> {
    let row = sqlx::query(
        "SELECT i.current_durability, i.is_broken, i.is_starter, d.data, \
                (SELECT jsonb_object_agg(e.enchant_key, e.level) FROM item_instance_embedded_enchants e \
                  WHERE e.item_instance_id = i.id) AS enchants, \
                (SELECT LEAST(x.upgrade_level, 1000)::BIGINT FROM item_instance_equipment_structural_state x \
                  WHERE x.item_instance_id = i.id) AS upgrade_level \
           FROM item_instances i \
           JOIN item_definition_versions d ON d.key = i.definition_key AND d.version = i.definition_version \
          WHERE i.id = $1 AND i.owner_player_id = $2 AND i.location = 'AUTOMATION_SLOT' \
            AND (i.is_starter OR d.is_ordinary_equipment) FOR UPDATE OF i",
    )
    .bind(item_id)
    .bind(player_id)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let starter: bool = row.try_get("is_starter")?;
    let enchants: Option<serde_json::Value> = row.try_get("enchants")?;
    let level = row
        .try_get::<Option<i64>, _>("upgrade_level")?
        .or(starter.then_some(0))
        .and_then(|level| u64::try_from(level).ok())
        .filter(|level| *level <= MAX_LIVE_UPGRADE_LEVEL);
    let data: serde_json::Value = row.try_get("data")?;
    // A starter tool never wears: Coal alone ends its trip.
    let durability = if starter {
        Some(crate::automation_trip::UNBREAKABLE)
    } else {
        row.try_get("current_durability")?
    };
    let stats = data
        .get("tier")
        .and_then(serde_json::Value::as_str)
        .and_then(ordinary_tool_stats);
    let (Some(enchants), Some(level), Some((tier, rolls, _))) = (
        EnchantLevels::read("PICKAXE", enchants.as_ref()),
        level,
        stats,
    ) else {
        return Ok(None);
    };
    let efficiency = enchants.get(CanonicalEnchant::Efficiency);
    let Some(durability) = durability.filter(|left| *left > 0) else {
        return Ok(None);
    };
    if row.try_get("is_broken")? {
        return Ok(None);
    }
    let roll = |base: u8| {
        upgraded_roll(base, level).ok().and_then(|upgraded| {
            u8::try_from(enchanted_stat(u32::from(upgraded), efficiency, 5, 100)).ok()
        })
    };
    Ok(roll(rolls.0)
        .zip(roll(rolls.1))
        .map(|rolls| AutomationPickaxe {
            tier,
            rolls,
            fortune: enchants.get(CanonicalEnchant::Fortune),
            smelt: enchants.get(CanonicalEnchant::Smelt),
            unbreaking: enchants.get(CanonicalEnchant::Unbreaking),
            durability,
            mending: enchants.get(CanonicalEnchant::Mending) > 0,
        }))
}

struct ExpeditionKit {
    pickaxe_tier: EquipmentTier,
    /// Ordinary tools that wear; `None` for the unbreakable Starter.
    worn_pickaxe: Option<Uuid>,
    worn_sword: Option<Uuid>,
    roll_range: (u8, u8),
    sword_damage: u32,
    sword_level: u64,
    petrify: bool,
    efficiency: u8,
    fortune: u8,
    smelt: u8,
    pickaxe_unbreaking: u8,
    sword_unbreaking: u8,
    treasure: u8,
    trench: u8,
    nuke: u8,
    pickaxe_durability: u32,
    looting: u8,
    sword: SwordEffects,
    armor: [Option<ArmorPiece>; 4],
    /// Items with Mending I, in the order they are mended (PROPOSED: tools first).
    mending: Vec<Uuid>,
}

#[derive(Clone, Debug)]
struct ArmorPiece {
    id: Uuid,
    state: ArmorPieceState,
    /// Empty for a Broken piece, which gives nothing (§24).
    enchants: EnchantLevels,
}

impl ExpeditionKit {
    /// PROPOSED wear: one Pickaxe durability per expedition, one Sword durability per combat turn.
    async fn persist_tool_wear(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        sword_turns: i64,
        root: RootSeed,
        operation: OperationId,
    ) -> Result<(), ManualMiningError> {
        for (item, events, unbreaking, name) in [
            (self.worn_pickaxe, 1, self.pickaxe_unbreaking, "pickaxe"),
            (self.worn_sword, sword_turns, self.sword_unbreaking, "sword"),
        ] {
            // Unbreaking X ignores each durability event with 20% chance (2% per level).
            let mut wear = events;
            if unbreaking > 0 {
                for event in 0..events {
                    let domain = format!("mining.manual.v1.{name}.unbreaking.{event}");
                    if DomainRng::derive(root, operation, &domain).sample_uniform_below(50)?
                        < u64::from(unbreaking)
                    {
                        wear -= 1;
                    }
                }
            }
            let Some(item) = item.filter(|_| wear > 0) else {
                continue;
            };
            sqlx::query(
                "UPDATE item_instances SET current_durability = GREATEST(current_durability - $2, 0), \
                 is_broken = current_durability <= $2 WHERE id = $1 AND location = 'EQUIPPED'",
            )
            .bind(item)
            .bind(wear)
            .execute(&mut **tx)
            .await?;
        }
        Ok(())
    }

    fn armor_sum(&self, enchant: CanonicalEnchant) -> u8 {
        self.armor
            .iter()
            .flatten()
            .map(|piece| piece.enchants.get(enchant))
            .sum()
    }

    fn armor_best(&self, enchant: CanonicalEnchant) -> u8 {
        self.armor
            .iter()
            .flatten()
            .map(|piece| piece.enchants.get(enchant))
            .max()
            .unwrap_or(0)
    }

    fn walker_level(&self, is_day: bool) -> u8 {
        self.armor_best(if is_day {
            CanonicalEnchant::DayWalker
        } else {
            CanonicalEnchant::NightWalker
        })
    }

    /// Trench: each natural roll may add eight blocks, at most once per trip.
    fn trench_blocks(
        &self,
        root: RootSeed,
        operation: OperationId,
        rolls: u8,
    ) -> Result<u32, ManualMiningError> {
        if self.trench == 0 {
            return Ok(0);
        }
        let policy = mining_trench_proc_policy(self.trench)?;
        let mut rng = DomainRng::derive(root, operation, "mining.manual.v1.trench");
        for _ in 0..rolls {
            if rng.sample_uniform_below(u64::from(MINING_SPECIAL_PROC_PROBABILITY_SCALE_PPM))?
                < u64::from(policy.proc_probability_ppm_per_natural_roll)
            {
                return Ok(u32::from(policy.extra_physical_blocks_on_proc));
            }
        }
        Ok(0)
    }

    /// Nuke: one check per trip. The blast is as large as the Pickaxe's remaining durability, up
    /// to 100 blocks.
    fn nuke_blast(
        &self,
        root: RootSeed,
        operation: OperationId,
    ) -> Result<Option<u32>, ManualMiningError> {
        if self.nuke == 0 {
            return Ok(None);
        }
        let policy = mining_nuke_proc_policy(self.nuke)?;
        let fired = DomainRng::derive(root, operation, MANUAL_MINING_NUKE_DOMAIN)
            .sample_uniform_below(u64::from(MINING_SPECIAL_PROC_PROBABILITY_SCALE_PPM))?
            < u64::from(policy.proc_probability_ppm_per_manual_mine);
        Ok(fired.then(|| self.pickaxe_durability.min(NUKE_MAX_BLAST_PHYSICAL_BLOCKS)))
    }

    /// A Nuke ignores Unbreaking. The Broken Pickaxe is also out of reach of Mending this trip.
    async fn destroy_pickaxe(
        &self,
        tx: &mut Transaction<'_, Postgres>,
    ) -> Result<(), ManualMiningError> {
        sqlx::query(
            "UPDATE item_instances SET current_durability = 0, is_broken = TRUE \
              WHERE id = $1 AND location = 'EQUIPPED'",
        )
        .bind(self.worn_pickaxe)
        .execute(&mut **tx)
        .await?;
        Ok(())
    }

    fn combat_input(
        &self,
        totems: u32,
        escape_after_totem: bool,
        nuke_blast: Option<u32>,
        blocks_per_minute: u32,
    ) -> KitInput {
        use CanonicalEnchant as E;
        KitInput {
            sword_damage: self.sword_damage,
            sword_level: self.sword_level,
            petrify: self.petrify,
            protection_levels: u32::from(self.armor_sum(E::Protection)),
            dodge_level: self.armor_best(E::Dodge),
            sword: self.sword,
            set: ArmorEffects {
                thorn: self.armor_sum(E::Thorn),
                reinforce: self.armor_best(E::Reinforce),
                angel: self.armor_best(E::Angel),
                evil: self.armor_best(E::Evil),
            },
            bias: EncounterBias {
                cat: self.armor_best(E::Cat),
                dog: self.armor_best(E::Dog),
                shadow_walker: self.armor_best(E::ShadowWalker),
            },
            survival: SurvivalKit {
                nine_life: self.armor_sum(E::NineLife),
                phoenix: self.armor_best(E::Phoenix) > 0,
                guardian: self.armor_best(E::Guardian),
                totems,
                escape_after_totem,
            },
            nuke_blast,
            blocks_per_minute,
            armor: [0, 1, 2, 3].map(|index| self.armor[index].as_ref().map(|piece| piece.state)),
        }
    }

    /// A survival enchant loses one level when it saves the player; at level 0 it is gone.
    async fn persist_survival(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        used: SurvivalUse,
    ) -> Result<(), ManualMiningError> {
        for (used, enchant) in [
            (used.nine_life, CanonicalEnchant::NineLife),
            (used.phoenix, CanonicalEnchant::Phoenix),
            (used.guardian, CanonicalEnchant::Guardian),
        ] {
            if !used {
                continue;
            }
            // Nine Life is a set total: the piece with the highest level pays (PROPOSED).
            let best = self.armor_best(enchant);
            let piece = self
                .armor
                .iter()
                .flatten()
                .find(|piece| piece.enchants.get(enchant) == best)
                .ok_or(ManualMiningError::EquipmentIntegrityMismatch)?;
            let changed = sqlx::query(if best > 1 {
                "UPDATE item_instance_embedded_enchants SET level = level - 1 \
                  WHERE item_instance_id = $1 AND enchant_key = $2"
            } else {
                "DELETE FROM item_instance_embedded_enchants \
                  WHERE item_instance_id = $1 AND enchant_key = $2"
            })
            .bind(piece.id)
            .bind(enchant.persisted_key())
            .execute(&mut **tx)
            .await?;
            if changed.rows_affected() != 1 {
                return Err(ManualMiningError::EquipmentIntegrityMismatch);
            }
        }
        Ok(())
    }

    /// SoulGrind: every defeated monster may restore half of a worn piece, once per trip.
    async fn soul_grind(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        souls: usize,
        root: RootSeed,
        operation: OperationId,
    ) -> Result<(), ManualMiningError> {
        for piece in self.armor.iter().flatten() {
            let level = piece.enchants.get(CanonicalEnchant::SoulGrind);
            if level == 0 || souls == 0 {
                continue;
            }
            let (current, max): (i64, i64) = sqlx::query_as(
                "SELECT COALESCE(current_durability, 0), COALESCE(max_durability, 0) \
                   FROM item_instances WHERE id = $1",
            )
            .bind(piece.id)
            .fetch_one(&mut **tx)
            .await?;
            let missing = u64::try_from(max - current).unwrap_or(0);
            if current == 0 || missing == 0 {
                continue;
            }
            // 0.05% per level, times the missing share of durability.
            let range = 2_000 * u64::try_from(max).unwrap_or(1);
            let domain = format!("mining.manual.v1.soulgrind.{}", piece.state.piece_index);
            let mut rng = DomainRng::derive(root, operation, &domain);
            for _ in 0..souls {
                if rng.sample_uniform_below(range)? < u64::from(level) * missing {
                    sqlx::query(
                        "UPDATE item_instances SET current_durability = \
                                LEAST(max_durability, current_durability + max_durability / 2) \
                          WHERE id = $1",
                    )
                    .bind(piece.id)
                    .execute(&mut **tx)
                    .await?;
                    break;
                }
            }
        }
        Ok(())
    }

    /// Mending I turns newly earned Activity EXP into durability and returns what it spent.
    async fn mend(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        earned: i64,
    ) -> Result<i64, ManualMiningError> {
        let mut spent = 0;
        for item in &self.mending {
            let affordable = (earned - spent) / MENDING_MANUAL_AEXP_PER_DURABILITY;
            if affordable == 0 {
                break;
            }
            let restored: Option<i64> = sqlx::query_scalar(
                "UPDATE item_instances i \
                    SET current_durability = LEAST(i.max_durability, i.current_durability + $2) \
                   FROM (SELECT id, current_durability FROM item_instances WHERE id = $1) before \
                  WHERE i.id = before.id AND NOT i.is_broken \
                    AND i.current_durability < i.max_durability \
                 RETURNING i.current_durability - before.current_durability",
            )
            .bind(item)
            .bind(affordable)
            .fetch_optional(&mut **tx)
            .await?;
            spent += restored.unwrap_or(0) * MENDING_MANUAL_AEXP_PER_DURABILITY;
        }
        Ok(spent)
    }

    /// Writes post-fight integrity back; a piece at 0 is Broken (it keeps its slot).
    async fn persist_armor(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        player_id: Uuid,
        after: &[ArmorPieceState],
    ) -> Result<(), ManualMiningError> {
        for ArmorPiece {
            id: item_id,
            state: before,
            ..
        } in self.armor.iter().flatten()
        {
            let Some(state) = after
                .iter()
                .find(|piece| piece.piece_index == before.piece_index)
            else {
                continue;
            };
            if state.integrity == before.integrity {
                continue;
            }
            sqlx::query(
                "UPDATE item_instances SET current_durability = $1, is_broken = ($1 = 0) \
                  WHERE id = $2 AND owner_player_id = $3 AND location = 'EQUIPPED'",
            )
            .bind(i64::from(state.integrity))
            .bind(item_id)
            .bind(player_id)
            .execute(&mut **tx)
            .await?;
        }
        Ok(())
    }
}

const ARMOR_SLOTS: [&str; 4] = ["ARMOR_HELMET", "ARMOR_CHEST", "ARMOR_LEGS", "ARMOR_BOOTS"];

/// Locks the required equipment slots and captures the Pickaxe roll range and combat kit.
///
/// PROPOSED: the "Armor" requirement is satisfied by at least one equipped armor piece; broken
/// armor is accepted (spec §24: it provides 0 protection and never auto-falls back). Gear with an
/// enchant Mining does not compose is refused (fail closed).
async fn preflight_equipment(
    tx: &mut Transaction<'_, Postgres>,
    player_id: Uuid,
    combat: bool,
) -> Result<ExpeditionKit, ManualMiningError> {
    let rows = sqlx::query(
        "SELECT s.slot, i.id, i.definition_key, i.definition_version, i.is_starter, i.is_unbreakable, \
                i.is_broken, i.location, i.current_durability, d.data, \
                d.is_ordinary_equipment, \
                (SELECT jsonb_object_agg(e.enchant_key, e.level) FROM item_instance_embedded_enchants e \
                  WHERE e.item_instance_id = i.id) AS enchants, \
                (SELECT LEAST(x.upgrade_level, 1000)::BIGINT FROM item_instance_equipment_structural_state x \
                  WHERE x.item_instance_id = i.id) AS upgrade_level \
           FROM equipment_slots s \
           JOIN item_instances i ON i.id = s.item_instance_id AND i.owner_player_id = s.player_id \
           JOIN item_definition_versions d ON d.key = i.definition_key AND d.version = i.definition_version \
          WHERE s.player_id = $1 FOR UPDATE OF s, i",
    )
    .bind(player_id)
    .fetch_all(&mut **tx)
    .await?;

    let mut pickaxe = None;
    let mut worn_pickaxe = None;
    let mut worn_sword = None;
    let mut sword_damage = None;
    let mut sword_level = 0;
    let mut petrify = false;
    let mut treasure = 0;
    let mut trench = 0;
    let mut nuke = 0;
    let mut pickaxe_durability = 0;
    let mut looting = 0;
    let mut sword = SwordEffects::default();
    let mut mending = Vec::new();
    let mut efficiency = 0;
    let mut fortune = 0;
    let mut smelt = 0;
    let mut pickaxe_unbreaking = 0;
    let mut sword_unbreaking = 0;
    let mut rod = false;
    let mut armor: [Option<ArmorPiece>; 4] = [const { None }; 4];
    let mut armor_seen = false;
    for row in &rows {
        let slot: String = row.try_get("slot")?;
        let location: String = row.try_get("location")?;
        if location != "EQUIPPED" {
            return Err(ManualMiningError::EquipmentIntegrityMismatch);
        }
        let is_broken: bool = row.try_get("is_broken")?;
        let unbreakable: bool = row.try_get("is_unbreakable")?;
        let starter: bool = row.try_get("is_starter")?;
        let is_ordinary: bool = row.try_get("is_ordinary_equipment")?;
        let enchants: Option<serde_json::Value> = row.try_get("enchants")?;
        let level: Option<i64> = row.try_get("upgrade_level")?;
        // Armor carries its +N in `max_durability`, which is its Integrity.
        let level = level.and_then(|level| u64::try_from(level).ok());
        let category = match slot.as_str() {
            "PICKAXE" | "SWORD" => slot.as_str(),
            _ => "ARMOR",
        };
        let composed = EnchantLevels::read(category, enchants.as_ref());
        let tool_level = level
            .filter(|level| is_ordinary && composed.is_some() && *level <= MAX_LIVE_UPGRADE_LEVEL);
        let item_id: Uuid = row.try_get("id")?;
        let levels = composed.unwrap_or_default();

        let data: serde_json::Value = row.try_get("data")?;
        let ordinary = data
            .get("tier")
            .and_then(serde_json::Value::as_str)
            .filter(|_| tool_level.is_some())
            .and_then(ordinary_tool_stats);
        match slot.as_str() {
            "PICKAXE" => {
                let key: String = row.try_get("definition_key")?;
                if let Some((tier, rolls, _)) = ordinary {
                    if is_broken {
                        return Err(ManualMiningError::BrokenEquipment("Pickaxe"));
                    }
                    worn_pickaxe = Some(item_id);
                    let level = tool_level.unwrap_or(0);
                    efficiency = levels.get(CanonicalEnchant::Efficiency);
                    fortune = levels.get(CanonicalEnchant::Fortune);
                    smelt = levels.get(CanonicalEnchant::Smelt);
                    treasure = levels.get(CanonicalEnchant::PickaxeTreasure);
                    trench = levels.get(CanonicalEnchant::Trench);
                    nuke = levels.get(CanonicalEnchant::Nuke);
                    pickaxe_durability = row
                        .try_get::<Option<i64>, _>("current_durability")?
                        .and_then(|left| u32::try_from(left).ok())
                        .ok_or(ManualMiningError::EquipmentIntegrityMismatch)?;
                    pickaxe_unbreaking = levels.get(CanonicalEnchant::Unbreaking);
                    if levels.get(CanonicalEnchant::Mending) > 0 {
                        mending.push((0, item_id));
                    }
                    // Efficiency X: +50% roll range, applied after +N.
                    let roll = |base: u8| {
                        let upgraded = u32::from(upgraded_roll(base, level)?);
                        u8::try_from(enchanted_stat(upgraded, efficiency, 5, 100))
                            .map_err(|_| ManualMiningError::EquipmentIntegrityMismatch)
                    };
                    pickaxe = Some((tier, (roll(rolls.0)?, roll(rolls.1)?)));
                    continue;
                }
                if key != STARTER_PICKAXE_KEY || !starter || !unbreakable || is_broken {
                    return Err(ManualMiningError::UnsupportedPickaxe);
                }
                let read = |name: &str| {
                    data.get(name)
                        .and_then(serde_json::Value::as_u64)
                        .and_then(|v| u8::try_from(v).ok())
                };
                let (min, max) = read("roll_min")
                    .zip(read("roll_max"))
                    .filter(|(min, max)| *min >= 1 && min <= max)
                    .ok_or(ManualMiningError::EquipmentIntegrityMismatch)?;
                pickaxe = Some((EquipmentTier::Wood, (min, max)));
            }
            "SWORD" => {
                if is_broken && !unbreakable {
                    return Err(ManualMiningError::BrokenEquipment("Sword"));
                }
                if let Some((tier, _, damage)) = ordinary {
                    petrify = tier == EquipmentTier::Gold;
                    worn_sword = Some(item_id);
                    sword_level = tool_level.unwrap_or(0);
                    sword_unbreaking = levels.get(CanonicalEnchant::Unbreaking);
                    looting = levels.get(CanonicalEnchant::Looting);
                    sword = SwordEffects {
                        smite: levels.get(CanonicalEnchant::Smite),
                        bane: levels.get(CanonicalEnchant::BaneOfArthropods),
                        sweeping: levels.get(CanonicalEnchant::SweepingEdge),
                        fire: levels.get(CanonicalEnchant::FireAspect),
                        freezing: levels.get(CanonicalEnchant::Freezing),
                        bleeding: levels.get(CanonicalEnchant::Bleeding),
                        knockback: levels.get(CanonicalEnchant::Knockback),
                        devour: levels.get(CanonicalEnchant::Devour),
                        execution: levels.get(CanonicalEnchant::Execution),
                        annihilation: levels.get(CanonicalEnchant::Annihilation),
                        blood_frenzy: levels.get(CanonicalEnchant::BloodFrenzy),
                        armor_piercing: levels.get(CanonicalEnchant::ArmorPiercing),
                        piercing: levels.get(CanonicalEnchant::Piercing),
                    };
                    if levels.get(CanonicalEnchant::Mending) > 0 {
                        mending.push((1, item_id));
                    }
                    // Sharpness X: +25% direct main damage, applied after +N.
                    sword_damage = Some(enchanted_stat(
                        upgraded_stat(damage, sword_level)?,
                        levels.get(CanonicalEnchant::Sharpness),
                        25,
                        1000,
                    ));
                    continue;
                }
                if combat && !(starter && unbreakable) {
                    return Err(ManualMiningError::UnsupportedSword);
                }
                sword_damage = Some(
                    data.get("base_damage")
                        .and_then(serde_json::Value::as_u64)
                        .and_then(|v| u32::try_from(v).ok())
                        .filter(|v| *v >= 1)
                        .ok_or(ManualMiningError::EquipmentIntegrityMismatch)?,
                );
            }
            "FISHING_ROD" => {
                if is_broken && !unbreakable {
                    return Err(ManualMiningError::BrokenEquipment("Fishing Rod"));
                }
                rod = true;
            }
            other => {
                if let Some(index) = ARMOR_SLOTS.iter().position(|name| *name == other) {
                    armor_seen = true;
                    if combat && !starter && tool_level.is_none() {
                        return Err(ManualMiningError::UnsupportedArmor);
                    }
                    let durability: Option<i64> = row.try_get("current_durability")?;
                    let integrity = if is_broken {
                        0
                    } else {
                        u32::try_from(durability.unwrap_or(0))
                            .map_err(|_| ManualMiningError::EquipmentIntegrityMismatch)?
                    };
                    if levels.get(CanonicalEnchant::Mending) > 0 {
                        mending.push((2 + index, item_id));
                    }
                    armor[index] = Some(ArmorPiece {
                        id: item_id,
                        state: ArmorPieceState {
                            piece_index: u8::try_from(index).expect("four slots"),
                            integrity,
                            unbreaking_level: levels.get(CanonicalEnchant::Unbreaking),
                            carry_ppm: 0,
                        },
                        enchants: if is_broken {
                            EnchantLevels::default()
                        } else {
                            levels
                        },
                    });
                }
            }
        }
    }
    let sword_damage = sword_damage.ok_or(ManualMiningError::MissingEquipment("Sword"))?;
    if !rod {
        return Err(ManualMiningError::MissingEquipment("Fishing Rod"));
    }
    if !armor_seen {
        return Err(ManualMiningError::MissingEquipment("Armor"));
    }
    let (pickaxe_tier, roll_range) =
        pickaxe.ok_or(ManualMiningError::MissingEquipment("Pickaxe"))?;
    let worn = |enchant| {
        armor
            .iter()
            .flatten()
            .any(|piece| piece.enchants.get(enchant) > 0)
    };
    let survival_families = [
        CanonicalEnchant::NineLife,
        CanonicalEnchant::Phoenix,
        CanonicalEnchant::Guardian,
    ];
    if combat
        && survival_families
            .into_iter()
            .filter(|&enchant| worn(enchant))
            .count()
            > 1
    {
        return Err(ManualMiningError::ConflictingSurvival);
    }
    mending.sort_unstable();
    Ok(ExpeditionKit {
        pickaxe_tier,
        worn_pickaxe,
        worn_sword,
        roll_range,
        sword_damage,
        sword_level,
        petrify,
        efficiency,
        fortune,
        smelt,
        pickaxe_unbreaking,
        sword_unbreaking,
        treasure,
        trench,
        nuke,
        pickaxe_durability,
        looting,
        sword,
        armor,
        mending: mending.into_iter().map(|(_, item)| item).collect(),
    })
}

/// Settles the operation's single ledger transaction as one net Wallet leg against SYSTEM.
/// Zero net (cost exactly offset by rewards) writes no posting because a posting cannot be 0.
async fn settle_wallet_leg(
    tx: &mut Transaction<'_, Postgres>,
    operation_id: Uuid,
    player_id: Uuid,
    wallet_before: i64,
    net: i64,
    components: &serde_json::Value,
) -> Result<(), ManualMiningError> {
    let wallet_after = wallet_before
        .checked_add(net)
        .filter(|value| *value >= 0)
        .ok_or(ManualMiningError::InsufficientOperatingCost {
            available: wallet_before,
            required: -net,
        })?;
    sqlx::query("UPDATE player_balances SET wallet = $1, updated_at = now() WHERE player_id = $2")
        .bind(wallet_after)
        .bind(player_id)
        .execute(&mut **tx)
        .await?;
    // The balance is always written (a deferred level reward may already have touched it), but a
    // zero net has no legal posting.
    if net == 0 {
        return Ok(());
    }
    let ledger_id = OperationId::new().as_uuid();
    sqlx::query(
        "INSERT INTO ledger_transactions (id, operation_id, kind, provenance) VALUES ($1, $2, 'MANUAL_MINING_EXPEDITION', $3)",
    )
    .bind(ledger_id)
    .bind(operation_id)
    .bind(json!({
        "wallet_before": wallet_before,
        "wallet_after": wallet_after,
        "net": net,
        "components": components,
    }))
    .execute(&mut **tx)
    .await?;
    for (sequence, owner, account, amount) in [
        (0_i16, Some(player_id), "WALLET", net),
        (1, None, "SYSTEM", -net),
    ] {
        sqlx::query(
            "INSERT INTO ledger_postings (transaction_id, sequence, player_id, account_kind, amount) VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(ledger_id)
        .bind(sequence)
        .bind(owner)
        .bind(account)
        .bind(amount)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

async fn finalize(
    tx: &mut Transaction<'_, Postgres>,
    receipt: &ManualMiningReceiptV1,
) -> Result<(), ManualMiningError> {
    let payload = serde_json::to_value(receipt)?;
    sqlx::query(
        "INSERT INTO asset_events (id, operation_id, mutation_key, player_id, event_kind, payload) \
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(OperationId::new().as_uuid())
    .bind(receipt.operation_id)
    .bind(TERMINAL_MUTATION_KEY)
    .bind(receipt.player_id)
    .bind(TERMINAL_EVENT_KIND)
    .bind(payload.clone())
    .execute(&mut **tx)
    .await?;
    let updated = sqlx::query(
        "UPDATE operations SET state = 'COMMITTED', result = $1, committed_at = clock_timestamp() \
         WHERE id = $2 AND player_id = $3 AND state = 'PENDING'",
    )
    .bind(payload.clone())
    .bind(receipt.operation_id)
    .bind(receipt.player_id)
    .execute(&mut **tx)
    .await?;
    if updated.rows_affected() != 1 {
        return Err(ManualMiningError::StoredOperationIntegrityMismatch);
    }
    sqlx::query(
        "INSERT INTO outbox_events (id, operation_id, topic, payload) VALUES ($1, $2, $3, $4) \
         ON CONFLICT (operation_id, topic) DO NOTHING",
    )
    .bind(OperationId::new().as_uuid())
    .bind(receipt.operation_id)
    .bind(TERMINAL_OUTBOX_TOPIC)
    .bind(payload)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_hash_is_domain_separated_per_depth() {
        assert_ne!(
            manual_mining_request_hash_v1(MiningDepth::Surface),
            manual_mining_request_hash_v1(MiningDepth::Shallow)
        );
    }
}

#[cfg(test)]
mod fortune_tests {
    use super::*;

    #[test]
    fn fortune_adds_twenty_percent_to_ore_only() {
        let mut totals = std::collections::BTreeMap::from([
            ("resource.ore.iron", 100),
            ("resource.stone", 100),
            ("resource.gem.diamond", 100),
        ]);
        apply_fortune(&mut totals, 10, RootSeed::generate(), OperationId::new()).unwrap();
        assert_eq!(totals["resource.ore.iron"], 120);
        assert_eq!(totals["resource.stone"], 100);
        assert_eq!(totals["resource.gem.diamond"], 100);
    }
}

#[cfg(test)]
mod smelt_tests {
    use super::*;

    #[tokio::test]
    async fn smelt_moves_some_ore_to_ingots_and_leaves_other_drops() {
        let Ok(url) = std::env::var("DATABASE_URL") else {
            return;
        };
        let store = graphite_store::PgStore::connect(&url).await.unwrap();
        store.migrate().await.unwrap();
        let mut tx = store.pool().begin().await.unwrap();
        let drop = |key: &str| ManualMiningDropV1 {
            content_key: key.to_owned(),
            quantity: 1000,
        };
        let mut drops = vec![drop("resource.ore.iron"), drop("resource.ancient_debris")];
        apply_smelt(
            &mut tx,
            &mut drops,
            10,
            RootSeed::generate(),
            OperationId::new(),
        )
        .await
        .unwrap();
        let quantity = |key: &str| {
            drops
                .iter()
                .find(|drop| drop.content_key == key)
                .map_or(0, |drop| drop.quantity)
        };
        let ingots = quantity("resource.ingot.iron");
        assert!((100..300).contains(&ingots), "{ingots}");
        assert_eq!(quantity("resource.ore.iron") + ingots, 1000);
        assert_eq!(quantity("resource.ancient_debris"), 1000);
    }
}

#[cfg(test)]
mod enchanted_stat_tests {
    use super::*;

    #[test]
    fn level_ten_multipliers_round_half_up() {
        // Sharpness X: +25%; Efficiency X: +50% roll range.
        assert_eq!(enchanted_stat(10, 10, 25, 1000), 13);
        assert_eq!(enchanted_stat(25, 10, 25, 1000), 31);
        assert_eq!(enchanted_stat(7, 0, 25, 1000), 7);
        assert_eq!(enchanted_stat(9, 10, 5, 100), 14);
    }
}

#[cfg(test)]
mod guardian_tests {
    use super::*;

    #[test]
    fn guardian_takes_a_fifth_of_the_levels_and_keeps_the_progress_inside_one() {
        assert_eq!(guardian_aexp_loss(0).unwrap(), 0);
        // Level 50 with half of the next level done drops to level 40, still half done.
        let half = activity_xp_to_next(50).unwrap() / 2;
        let points = activity_total_xp_for_level(50).unwrap() + half;
        let after = activity_progress(points - guardian_aexp_loss(points).unwrap()).unwrap();
        assert_eq!(after.level, 40);
        let share = after.points_into_level * 100 / after.points_for_next_level;
        assert!((49..=50).contains(&share), "{share}");
        // Never more than 50 levels.
        let points = activity_total_xp_for_level(1_000).unwrap();
        let after = activity_progress(points - guardian_aexp_loss(points).unwrap()).unwrap();
        assert_eq!(after.level, 950);
    }
}
