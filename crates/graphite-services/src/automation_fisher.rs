//! Auto Fisher trips (Spec §43).
//!
//! PROPOSED, fail-closed scope: only +0 ordinary Rods with any Rod enchant; over-capability fish are
//! lost (so Sharp Hook has nothing to act on). Radar applies its junk and treasure weights and its size bias. Active Rare, Quality and Sturdy Bait are used up from the Item Bag, one per cast up to
//! Bait Storage; School and Treasure Bait apply too. Strength widens the
//! capability limit; the line-break hazard never applies because over-capability fish are lost.
//! AEXP is 45% of manual play at three casts per 30 s, i.e. 27/20 of the manual fish value.

use graphite_core::{DomainRng, OperationId, RootSeed};
use graphite_items::{
    StackConsumptionMutationRequest, StackDeliveryMutationRequest,
    apply_stack_consumption_mutation, apply_stack_delivery_mutation, catch_bag_capacity_grams,
    catch_bag_used_grams,
};
use graphite_progression::{
    ActivityXpMutationKind, ActivityXpMutationRequest, apply_activity_xp_mutation,
    lock_activity_xp_settlement_context,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{Postgres, Row, Transaction};
use uuid::Uuid;

use crate::automation_trip::track_level;
use crate::fishing_book_delivery::deliver_direct_book;
use crate::fishing_fish_candidate::fish_candidate;
use crate::fishing_leveled_kernels::branch_factors_permille;
use crate::request_operation::{
    RequestResolution, child_operation, close_child_operation, finalize_request_operation,
    lock_request_operation,
};
use crate::{
    AutomationError, AutomationTrack, CanonicalEnchant, EquipmentTier, EquippedFishingRodKind,
    FishingArea, FishingCatchBranch, FishingDirectBookCandidateV1,
    FishingFishInstanceDeliveryRequestV1, FishingNonFishRollError, FishingResolvedNonFishOutcomeV1,
    ManualFishingAexpOutcome, ManualFishingRngContext, ManualFishingUnmodifiedCapabilityPreviewV1,
    MinerTripReceiptV1, bait_rack_capacity_policy, bridge_canonical_fish_weight_v1,
    deliver_fishing_fish_instance_v1, fishing_payload_policy, fishing_species_policy,
    manual_fishing_base_fish_cast_aexp, manual_fishing_base_outcome_aexp,
    manual_fishing_base_treasure_cast_aexp, preview_manual_composed_fish_capability_v1,
    resolve_manual_fishing_direct_book_candidate_v1,
    resolve_manual_fishing_multi_treasure_count_v1, resolve_manual_fishing_multicatch_count_v1,
    resolve_manual_fishing_non_fish_outcome_v1, resolve_manual_fishing_school_bait_quantity_v1,
};

const CAST_MILLIS: i64 = 30_000;
/// Bounds one Collect transaction; the rest stays stored for the next one.
const MAX_FISH_PER_COLLECT: usize = 100;

pub(crate) const FISHING_AREAS: [(FishingArea, &str); 6] = [
    (FishingArea::StarterPool, "STARTER_POOL"),
    (FishingArea::River, "RIVER"),
    (FishingArea::Lake, "LAKE"),
    (FishingArea::Coast, "COAST"),
    (FishingArea::DeepSea, "DEEP_SEA"),
    (FishingArea::Abyss, "ABYSS"),
];

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct FisherCollectReceiptV1 {
    pub operation_id: Uuid,
    pub player_id: Uuid,
    pub activity_xp: i64,
    pub delivered: i64,
    /// Fish still stored on the machine because the CatchBag is full or the batch limit was hit.
    pub remaining: i64,
}

struct FisherPlan {
    levels: serde_json::Value,
    tool: Uuid,
    area: FishingArea,
    tier: EquipmentTier,
    upgrade_level: i64,
    durability: i64,
    enchants: RodEnchants,
    cast_millis: i64,
    millis_per_coal: i64,
    max_casts: i64,
}

/// Locks the machine with its Rod and refuses a trip that cannot leave.
async fn plan_fisher(
    tx: &mut Transaction<'_, Postgres>,
    player_id: Uuid,
    area_index: u8,
) -> Result<FisherPlan, AutomationError> {
    let &(area, area_code) = FISHING_AREAS
        .get(usize::from(area_index))
        .ok_or(AutomationError::DepthLocked)?;
    let machine = sqlx::query(
        "SELECT levels, fuel_coal, tool_item_id FROM automation_machines \
          WHERE player_id = $1 AND machine = 'FISHER' FOR UPDATE",
    )
    .bind(player_id)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(AutomationError::NotUnlocked)?;
    let levels: serde_json::Value = machine.try_get("levels")?;
    if area_index > 0 {
        let unlocked: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM player_fishing_area_unlocks WHERE player_id = $1 AND area = $2)",
        )
        .bind(player_id)
        .bind(area_code)
        .fetch_one(&mut **tx)
        .await?;
        if !unlocked {
            return Err(AutomationError::DepthLocked);
        }
    }
    let busy: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM automation_trips WHERE player_id = $1 AND machine = 'FISHER')",
    )
    .bind(player_id)
    .fetch_one(&mut **tx)
    .await?;
    if busy {
        return Err(AutomationError::TripActive);
    }
    let tool: Uuid = machine
        .try_get::<Option<Uuid>, _>("tool_item_id")?
        .ok_or(AutomationError::NoTool)?;
    let rod: Option<(serde_json::Value, bool, i64, i64, Option<serde_json::Value>)> = sqlx::query_as(
        "SELECT d.data, i.is_starter, CASE WHEN i.is_starter THEN $3 ELSE i.current_durability END, \
                LEAST(COALESCE(x.upgrade_level, 0), 1000)::BIGINT, \n                (SELECT jsonb_object_agg(e.enchant_key, e.level) FROM item_instance_embedded_enchants e \n                  WHERE e.item_instance_id = i.id) \n           FROM item_instances i \
           JOIN item_definition_versions d ON d.key = i.definition_key AND d.version = i.definition_version \
           LEFT JOIN item_instance_equipment_structural_state x ON x.item_instance_id = i.id \
          WHERE i.id = $1 AND i.owner_player_id = $2 AND i.location = 'AUTOMATION_SLOT' \
            AND (i.is_starter OR (d.is_ordinary_equipment AND x.item_instance_id IS NOT NULL \
                 AND NOT i.is_broken AND i.current_durability > 0)) \
          FOR UPDATE OF i",
    )
    .bind(tool)
    .bind(player_id)
    .bind(crate::automation_trip::UNBREAKABLE)
    .fetch_optional(&mut **tx)
    .await?;
    let (data, starter, durability, upgrade_level, enchants) =
        rod.ok_or(AutomationError::UnsupportedTool)?;
    // It never wears out, so outside the Starter Pool it would fish without any upkeep.
    if starter && area != FishingArea::StarterPool {
        return Err(AutomationError::StarterRodOutsidePool);
    }
    let enchants = rod_enchants(enchants.as_ref()).ok_or(AutomationError::UnsupportedTool)?;
    // Lure is 1.5% action speed per level; automation never casts faster than every 24 s.
    let cast_millis = (CAST_MILLIS * 1_000 / (1_000 + 15 * enchants.lure)).max(24_000);
    let tier = crate::fishing_rod_state::ordinary_rod_tier_from_definition(&data)
        .ok_or(AutomationError::UnsupportedTool)?;

    let coal = i64::from(machine.try_get::<i32, _>("fuel_coal")?);
    let millis_per_coal = 720_000 + 4_608 * track_level(&levels, AutomationTrack::Fuel);
    let max_casts = coal * millis_per_coal / cast_millis;
    if max_casts == 0 {
        return Err(AutomationError::NoFuel);
    }
    Ok(FisherPlan {
        levels,
        tool,
        area,
        tier,
        upgrade_level,
        durability,
        enchants,
        cast_millis,
        millis_per_coal,
        max_casts,
    })
}

/// `(casts, Coal, seconds, Rod wear)` that a trip can use at most.
pub(crate) async fn preview_fisher(
    tx: &mut Transaction<'_, Postgres>,
    player_id: Uuid,
    area_index: u8,
) -> Result<(i64, i64, i64, Option<i64>), AutomationError> {
    let plan = plan_fisher(tx, player_id, area_index).await?;
    let casts = plan.max_casts.min(plan.durability);
    Ok((
        casts,
        (casts * plan.cast_millis + plan.millis_per_coal - 1) / plan.millis_per_coal,
        casts * plan.cast_millis / 1_000,
        (plan.durability < crate::automation_trip::UNBREAKABLE).then_some(casts),
    ))
}

pub(crate) async fn start_fisher(
    tx: &mut Transaction<'_, Postgres>,
    operation_id: Uuid,
    player_id: Uuid,
    area_index: u8,
) -> Result<MinerTripReceiptV1, AutomationError> {
    let FisherPlan {
        levels,
        tool,
        area,
        tier,
        upgrade_level,
        durability,
        enchants,
        cast_millis,
        millis_per_coal,
        max_casts,
    } = plan_fisher(tx, player_id, area_index).await?;
    let level = |track: AutomationTrack| track_level(&levels, track);
    let RodEnchants {
        unbreaking,
        strengthen,
        luck,
        multi_treasure,
        mending,
        treasure,
        luck_of_the_sea,
        multicatch,
        bait_rack,
        ..
    } = enchants;
    let capacity_grams = (150 + 10 * level(AutomationTrack::Storage)) * 1_000;
    let pool_cap = 3_000 + 160 * level(AutomationTrack::ExperiencePool);
    let strength = level(AutomationTrack::Strength);
    let radar = 1.0 - (-(level(AutomationTrack::Radar) as f64) / 65.0).exp();
    let gold_rod = tier == EquipmentTier::Gold;
    // Base 176 fish / 17 junk / 7 treasure, per thousand. Radar moves junk by up to -35% and
    // treasure by up to +55%, and adds to what the enchants, the bait and a Gold Rod do.
    let branch_weights = |treasure_bait: bool| -> Result<[u64; 3], AutomationError> {
        let [fish, junk, found] =
            branch_factors_permille(treasure, luck_of_the_sea, treasure_bait, gold_rod)
                .map_err(|_| AutomationError::UnsupportedTool)?;
        Ok([
            176 * fish,
            17 * junk.saturating_sub((350.0 * radar).round() as u64),
            7 * (found + (550.0 * radar).round() as u64),
        ])
    };
    let (plain_weights, baited_weights) = (branch_weights(false)?, branch_weights(true)?);

    let root: Vec<u8> = sqlx::query_scalar("SELECT rng_root FROM operations WHERE id = $1")
        .bind(operation_id)
        .fetch_one(&mut **tx)
        .await?;
    let root = RootSeed::from_bytes(
        root.try_into()
            .map_err(|_| AutomationError::InvalidStoredState)?,
    );
    let operation = OperationId::from_uuid(operation_id);
    // `(key, units this trip may use)` for each supported active bait.
    let storage = 120 + 12 * level(AutomationTrack::BaitStorage);
    let baits: Vec<(String, i64)> = sqlx::query_as(
        "SELECT a.definition_key, LEAST(COALESCE(SUM(s.quantity), 0), $2)::BIGINT \
           FROM player_active_fishing_baits a \
           LEFT JOIN item_stacks s ON s.player_id = a.player_id \
            AND s.definition_key = a.definition_key AND s.location = 'ITEM_BAG' \
          WHERE a.player_id = $1 AND a.bait_kind IN ('QUALITY', 'RARE', 'STURDY', 'SCHOOL', 'TREASURE') \
          GROUP BY a.definition_key ORDER BY a.definition_key",
    )
    .bind(player_id)
    .bind(storage)
    .fetch_all(&mut **tx)
    .await?;
    let capacity =
        bait_rack_capacity_policy(bait_rack).map_err(|_| AutomationError::UnsupportedTool)?;
    if baits.len() > usize::from(capacity.active_bait_category_slots) {
        return Err(AutomationError::TooManyBaits);
    }
    let (mut casts, mut grams, mut manual_aexp, mut wear) = (0_i64, 0_i64, 0_i64, 0_i64);
    let mut fish = Vec::<FishingFishInstanceDeliveryRequestV1>::new();
    let mut items = std::collections::BTreeMap::<&str, i64>::new();
    let mut books = Vec::<FishingDirectBookCandidateV1>::new();
    while casts < max_casts
        && wear < durability
        && grams < capacity_grams
        && manual_aexp * 27 / 20 < pool_cap
    {
        let baited = |key: &str| {
            baits
                .iter()
                .any(|(active, units)| active == key && casts < *units)
        };
        let rare = baited("fishing.bait.rare");
        let quality = baited("fishing.bait.quality");
        let sturdy = baited("fishing.bait.sturdy");
        let school = baited("fishing.bait.school");
        let cast_weights = if baited("fishing.bait.treasure") {
            baited_weights
        } else {
            plain_weights
        };
        let domain = format!("automation.fisher.v1.{casts}.branch");
        let branch = DomainRng::derive(root, operation, &domain).sample_weighted(&cast_weights)?;
        // Unbreaking ignores each cast's wear with 2% chance per level.
        let domain = format!("automation.fisher.v1.{casts}.unbreaking");
        if DomainRng::derive(root, operation, &domain).sample_uniform_below(50)? >= unbreaking {
            wear += 1;
        }
        // Each cast gets its own deterministic Fishing RNG identity.
        let mut hasher = blake3::Hasher::new();
        hasher.update(operation_id.as_bytes());
        hasher.update(&casts.to_le_bytes());
        let mut identity = [0_u8; 16];
        identity.copy_from_slice(&hasher.finalize().as_bytes()[..16]);
        let rng = ManualFishingRngContext::derived(root, Uuid::from_bytes(identity));
        casts += 1;
        if branch != 0 {
            let (kind, outcome_aexp) = if branch == 1 {
                (
                    FishingCatchBranch::Junk,
                    ManualFishingAexpOutcome::LandedJunk,
                )
            } else {
                (
                    FishingCatchBranch::Treasure,
                    ManualFishingAexpOutcome::LandedTreasure,
                )
            };
            let payloads =
                match resolve_manual_fishing_non_fish_outcome_v1(rng, kind, multi_treasure) {
                    Ok(FishingResolvedNonFishOutcomeV1::Junk { payload }) => vec![payload],
                    Ok(FishingResolvedNonFishOutcomeV1::Treasure { payloads, .. }) => payloads,
                    Err(FishingNonFishRollError::EnchantBookRequiresDedicatedResolver) => {
                        let count = match multi_treasure {
                            Some(level) => {
                                resolve_manual_fishing_multi_treasure_count_v1(rng, level)
                                    .map_err(|_| AutomationError::UnsupportedTool)?
                            }
                            None => 1,
                        };
                        for treasure_slot in 0..count {
                            books.push(
                                resolve_manual_fishing_direct_book_candidate_v1(rng, treasure_slot)
                                    .map_err(|_| AutomationError::InvalidStoredState)?,
                            );
                        }
                        manual_aexp += manual_fishing_base_treasure_cast_aexp(count)
                            .map_err(|_| AutomationError::InvalidStoredState)?;
                        continue;
                    }
                    Err(_) => return Err(AutomationError::InvalidStoredState),
                };
            // Several treasures share the manual per-cast AEXP cap.
            let outcome_aexp = if branch == 1 {
                manual_fishing_base_outcome_aexp(outcome_aexp).unwrap_or(0)
            } else {
                u8::try_from(payloads.len())
                    .ok()
                    .and_then(|count| manual_fishing_base_treasure_cast_aexp(count).ok())
                    .ok_or(AutomationError::InvalidStoredState)?
            };
            for payload in payloads {
                let policy = fishing_payload_policy(payload);
                *items.entry(policy.item_definition_key).or_insert(0) += i64::from(policy.quantity);
            }
            manual_aexp += outcome_aexp;
            continue;
        }
        // Multicatch, then School Bait on that count; the line carries all fish together.
        let mut count = match multicatch {
            Some(level) => {
                resolve_manual_fishing_multicatch_count_v1(rng, level)
                    .map_err(|_| AutomationError::UnsupportedTool)?
                    .fish_count
            }
            None => 1,
        };
        if school {
            count = resolve_manual_fishing_school_bait_quantity_v1(rng, count)
                .map_err(|_| AutomationError::InvalidStoredState)?
                .quantity
                .final_fish_count();
        }
        let mut caught = Vec::with_capacity(usize::from(count));
        for slot in 0..count {
            // Radar moves up to 15% of the catch into the heavier half of its size distribution.
            let domain = format!("automation.fisher.v1.{}.size.{slot}", casts - 1);
            let large = DomainRng::derive(root, operation, &domain).sample_uniform_below(10_000)?
                < (1_500.0 * radar).round() as u64;
            caught.push(
                fish_candidate(
                    rng,
                    area,
                    slot,
                    luck_of_the_sea,
                    rare,
                    quality,
                    luck,
                    gold_rod,
                    large,
                )
                .map_err(|_| AutomationError::InvalidStoredState)?,
            );
        }
        let numerics: Vec<_> = caught.iter().map(|fish| fish.numeric).collect();
        let capability = preview_manual_composed_fish_capability_v1(
            area,
            EquippedFishingRodKind::Ordinary { tier },
            &numerics,
            strengthen,
            sturdy,
            None,
            u64::try_from(upgrade_level).map_err(|_| AutomationError::InvalidStoredState)?,
        )
        .map_err(|_| AutomationError::UnsupportedTool)?;
        // Strength raises effective line strength by 0.4% per level.
        if let ManualFishingUnmodifiedCapabilityPreviewV1::OverCapPending { ratio, .. } = capability
            && !holds(ratio.numerator(), ratio.denominator(), strength)
        {
            continue;
        }
        let mut weight = 0;
        for fish in &caught {
            weight += fish_grams(fish)?;
        }
        if grams + weight > capacity_grams {
            break;
        }
        grams += weight;
        let rarities: Vec<_> = numerics
            .iter()
            .map(|numeric| fishing_species_policy(numeric.species).rarity)
            .collect();
        manual_aexp += manual_fishing_base_fish_cast_aexp(&rarities)
            .map_err(|_| AutomationError::InvalidStoredState)?;
        // Stored with slot 0: Collect delivers every fish through its own operation.
        fish.extend(caught.into_iter().map(|mut fish| {
            fish.fish_slot = 0;
            fish
        }));
    }
    let activity_xp =
        crate::automation_trip::settle_tool(tx, tool, wear, mending, manual_aexp * 27 / 20).await?;
    for (key, units) in &baits {
        let used = casts.min(*units);
        if used == 0 {
            continue;
        }
        apply_stack_consumption_mutation(
            tx,
            &StackConsumptionMutationRequest {
                operation_id,
                player_id,
                mutation_key: format!("automation:bait:{key}"),
                definition_key: key.clone(),
                definition_version: 1,
                quantity: used,
                source: "AUTO_FISHER".to_owned(),
                provenance: json!({"activity": "FISHING", "mode": "AUTOMATION"}),
            },
        )
        .await
        .map_err(AutomationError::Consume)?;
    }
    let coal_used = (casts * cast_millis + millis_per_coal - 1) / millis_per_coal;
    sqlx::query(
        "UPDATE automation_machines SET fuel_coal = fuel_coal - $2 \
          WHERE player_id = $1 AND machine = 'FISHER'",
    )
    .bind(player_id)
    .bind(i32::try_from(coal_used).map_err(|_| AutomationError::HopperLimit)?)
    .execute(&mut **tx)
    .await?;
    let runtime_seconds = casts * cast_millis / 1_000;
    crate::automation_trip::insert_trip(
        tx,
        player_id,
        "FISHER",
        area_index,
        runtime_seconds,
        json!(fish),
        activity_xp.min(pool_cap),
    )
    .await?;
    sqlx::query(
        "UPDATE automation_trips SET items = $2, books = $3 \
          WHERE player_id = $1 AND machine = 'FISHER'",
    )
    .bind(player_id)
    .bind(json!(items))
    .bind(json!(books))
    .execute(&mut **tx)
    .await?;
    Ok(MinerTripReceiptV1 {
        operation_id,
        player_id,
        cycles: casts,
        coal_used,
        runtime_seconds,
    })
}

/// Rod enchant levels the machine composes.
#[derive(Debug, Default, Eq, PartialEq)]
struct RodEnchants {
    lure: i64,
    unbreaking: u64,
    strengthen: Option<u8>,
    luck: Option<u8>,
    multi_treasure: Option<u8>,
    mending: bool,
    treasure: Option<u8>,
    luck_of_the_sea: Option<u8>,
    multicatch: Option<u8>,
    bait_rack: Option<u8>,
}

/// `None` for any other enchant.
fn rod_enchants(enchants: Option<&serde_json::Value>) -> Option<RodEnchants> {
    let mut levels = RodEnchants::default();
    let Some(enchants) = enchants else {
        return Some(levels);
    };
    for (key, level) in enchants.as_object()? {
        let level = level.as_u64().filter(|level| *level <= 10)?;
        match CanonicalEnchant::from_persisted_key(key)? {
            CanonicalEnchant::Lure => levels.lure = i64::try_from(level).ok()?,
            CanonicalEnchant::Unbreaking => levels.unbreaking = level,
            CanonicalEnchant::Strengthen => levels.strengthen = Some(u8::try_from(level).ok()?),
            CanonicalEnchant::Luck => levels.luck = Some(u8::try_from(level).ok()?),
            CanonicalEnchant::MultiTreasure => {
                levels.multi_treasure = Some(u8::try_from(level).ok()?);
            }
            CanonicalEnchant::Mending => levels.mending = true,
            CanonicalEnchant::FishingRodTreasure => {
                levels.treasure = Some(u8::try_from(level).ok()?)
            }
            CanonicalEnchant::LuckOfTheSea => {
                levels.luck_of_the_sea = Some(u8::try_from(level).ok()?);
            }
            CanonicalEnchant::Multicatch => levels.multicatch = Some(u8::try_from(level).ok()?),
            CanonicalEnchant::BaitRack => levels.bait_rack = Some(u8::try_from(level).ok()?),
            // Only changes the over-capability catch chance; the machine loses those fish.
            CanonicalEnchant::SharpHook => {}
            // Used by upgrades, repairs and stat rerolls only.
            CanonicalEnchant::Stabilize
            | CanonicalEnchant::Sparkling
            | CanonicalEnchant::Empowering
            | CanonicalEnchant::Grinding
            | CanonicalEnchant::Mosaic
            | CanonicalEnchant::Carving
            | CanonicalEnchant::Master => {}
            _ => return None,
        }
    }
    Some(levels)
}

/// Whether a load/strength ratio of `numerator/denominator` fits `1 + 0.004 * level`.
fn holds(numerator: u128, denominator: u128, level: i64) -> bool {
    let limit = 250 + u128::try_from(level).unwrap_or(0);
    numerator.saturating_mul(250) <= denominator.saturating_mul(limit)
}

fn fish_grams(fish: &FishingFishInstanceDeliveryRequestV1) -> Result<i64, AutomationError> {
    bridge_canonical_fish_weight_v1(fish.numeric.weight_scaled_grams())
        .ok()
        .and_then(|bridge| i64::try_from(bridge.catch_bag_weight_grams).ok())
        .ok_or(AutomationError::InvalidStoredState)
}

/// Moves returned fish into the CatchBag while they fit and pays the trip AEXP once.
pub async fn commit_fisher_collect_v1(
    mut tx: Transaction<'_, Postgres>,
    discord_user_id: u64,
    external_request_key: &str,
) -> Result<FisherCollectReceiptV1, AutomationError> {
    let actor = i64::try_from(discord_user_id).map_err(|_| AutomationError::SnowflakeOutOfRange)?;
    let (operation_id, player_id) = match lock_request_operation::<FisherCollectReceiptV1>(
        &mut tx,
        actor,
        external_request_key,
        "AUTOMATION_FISHER_COLLECT",
        1,
        blake3::hash(b"graphite.operation.automation-fisher-collect.v1").as_bytes(),
    )
    .await?
    {
        RequestResolution::Replay(receipt) => {
            tx.commit().await?;
            return Ok(receipt);
        }
        RequestResolution::Pending {
            operation_id,
            player_id,
        } => (operation_id, player_id),
    };
    lock_activity_xp_settlement_context(&mut tx, operation_id, player_id).await?;
    if crate::pending_claim::item_bag_overflows(&mut tx, player_id).await? {
        return Err(AutomationError::ItemBagFull);
    }
    let trip: Option<(serde_json::Value, i64, i64, serde_json::Value, serde_json::Value)> = sqlx::query_as(
        "SELECT drops, activity_xp, \
                GREATEST(0, CEIL(EXTRACT(EPOCH FROM (ends_at - clock_timestamp()))))::BIGINT, items, books \
           FROM automation_trips WHERE player_id = $1 AND machine = 'FISHER' FOR UPDATE",
    )
    .bind(player_id)
    .fetch_optional(&mut *tx)
    .await?;
    let (stored, activity_xp, wait, items, books) = trip.ok_or(AutomationError::NoTrip)?;
    if wait > 0 {
        return Err(AutomationError::StillRunning(wait));
    }
    let mut fish: Vec<FishingFishInstanceDeliveryRequestV1> = serde_json::from_value(stored)?;
    let level: i32 = sqlx::query_scalar(
        "SELECT catch_bag_level::INT FROM player_storage_profiles WHERE player_id = $1 FOR UPDATE",
    )
    .bind(player_id)
    .fetch_one(&mut *tx)
    .await?;
    let capacity = catch_bag_capacity_grams(i64::from(level))
        .map_err(|_| AutomationError::InvalidStoredState)?;
    let mut delivered = 0;
    while delivered < MAX_FISH_PER_COLLECT {
        let Some(next) = fish.get(delivered) else {
            break;
        };
        let used = catch_bag_used_grams(&mut tx, player_id)
            .await
            .map_err(|_| AutomationError::InvalidStoredState)?;
        if i128::from(used) + i128::from(fish_grams(next)?) > i128::from(capacity) {
            break;
        }
        let key = format!("automation:{operation_id}:fish:{delivered}");
        let child = child_operation(&mut tx, player_id, "AUTOMATION_FISH", &key).await?;
        deliver_fishing_fish_instance_v1(&mut tx, child, player_id, *next)
            .await
            .map_err(|error| AutomationError::FishDelivery(error.to_string()))?;
        close_child_operation(&mut tx, child, player_id, "automation.fish_delivered").await?;
        delivered += 1;
    }
    fish.drain(..delivered);
    let items: std::collections::BTreeMap<String, i64> = serde_json::from_value(items)?;
    for (key, quantity) in &items {
        apply_stack_delivery_mutation(
            &mut tx,
            &StackDeliveryMutationRequest {
                operation_id,
                player_id,
                mutation_key: format!("automation:item:{key}"),
                definition_key: key.clone(),
                definition_version: 1,
                quantity: *quantity,
                source: "AUTO_FISHER".to_owned(),
                provenance: json!({"activity": "FISHING", "mode": "AUTOMATION"}),
            },
        )
        .await?;
    }
    let books: Vec<FishingDirectBookCandidateV1> = serde_json::from_value(books)?;
    for (index, candidate) in books.into_iter().enumerate() {
        let key = format!("automation:{operation_id}:book:{index}");
        let child = child_operation(&mut tx, player_id, "AUTOMATION_BOOK", &key).await?;
        deliver_direct_book(&mut tx, child, player_id, candidate, "AUTOMATION")
            .await
            .map_err(|error| AutomationError::BookDelivery(error.to_string()))?;
        close_child_operation(&mut tx, child, player_id, "automation.book_delivered").await?;
    }
    if activity_xp > 0 {
        apply_activity_xp_mutation(
            &mut tx,
            &ActivityXpMutationRequest {
                operation_id,
                player_id,
                mutation_key: "automation:aexp".to_owned(),
                kind: ActivityXpMutationKind::Grant,
                amount: activity_xp,
                source: "AUTO_FISHER".to_owned(),
                provenance: json!({"activity": "FISHING", "mode": "AUTOMATION"}),
            },
        )
        .await?;
    }
    let statement = if fish.is_empty() {
        "DELETE FROM automation_trips WHERE player_id = $1 AND machine = 'FISHER' AND $2::JSONB IS NOT NULL"
    } else {
        "UPDATE automation_trips SET drops = $2, activity_xp = 0, items = '{}'::jsonb, books = '[]'::jsonb WHERE player_id = $1 AND machine = 'FISHER'"
    };
    sqlx::query(statement)
        .bind(player_id)
        .bind(json!(fish))
        .execute(&mut *tx)
        .await?;
    let receipt = FisherCollectReceiptV1 {
        operation_id,
        player_id,
        activity_xp,
        delivered: i64::try_from(delivered).unwrap_or(0),
        remaining: i64::try_from(fish.len()).unwrap_or(0),
    };
    finalize_request_operation(
        &mut tx,
        operation_id,
        player_id,
        "automation.collected",
        &serde_json::to_value(&receipt)?,
    )
    .await?;
    tx.commit().await?;
    Ok(receipt)
}

#[cfg(test)]
mod tests {
    use super::{RodEnchants, holds, rod_enchants};

    #[test]
    fn only_composed_rod_enchants_are_accepted() {
        use crate::CanonicalEnchant as E;
        let rod = |enchant: E| serde_json::json!({enchant.persisted_key(): 3});
        let read = |enchant| rod_enchants(Some(&rod(enchant)));
        assert_eq!(read(E::Lure).map(|levels| levels.lure), Some(3));
        assert_eq!(
            read(E::Strengthen).and_then(|levels| levels.strengthen),
            Some(3)
        );
        assert_eq!(read(E::Luck).and_then(|levels| levels.luck), Some(3));
        assert_eq!(
            read(E::MultiTreasure).and_then(|levels| levels.multi_treasure),
            Some(3)
        );
        assert_eq!(
            read(E::Multicatch).and_then(|levels| levels.multicatch),
            Some(3)
        );
        assert_eq!(
            read(E::BaitRack).and_then(|levels| levels.bait_rack),
            Some(3)
        );
        assert_eq!(read(E::SharpHook), Some(RodEnchants::default()));
        assert_eq!(read(E::Sharpness), None);
        assert_eq!(rod_enchants(None), Some(RodEnchants::default()));
    }

    #[test]
    fn strength_widens_the_capability_limit_by_point_four_percent_per_level() {
        assert!(holds(1, 1, 0));
        assert!(!holds(1_001, 1_000, 0));
        assert!(holds(14, 10, 100));
        assert!(!holds(1_401, 1_000, 100));
    }
}
