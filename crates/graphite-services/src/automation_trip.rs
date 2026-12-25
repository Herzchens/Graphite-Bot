//! Automation Start and Auto Miner trips (Spec §43, §73).
//!
//! PROPOSED: the whole trip is resolved at Start (fuel, wear and pressure are paid up front, with
//! no pressure recovery inside the trip) and delivered at Collect once the runtime has passed, so
//! nothing can be recalled or re-rolled. AEXP is 45% of manual play at 12 actions per 120 s with the
//! same rolls, i.e. 27/25 of the manual base per work unit. A
//! Drill proc finishes the rest of the trip instantly: that is the only reading under which the
//! spec's Lv100 figures (+15% throughput, -2.25% yield) hold.

use blake3::Hasher;
use graphite_core::{DomainRng, OperationId, RootSeed};
use graphite_items::{
    StackDeliveryMutationError, StackDeliveryMutationRequest, apply_stack_delivery_mutation,
};
use graphite_progression::{
    ActivityXpMutationKind, ActivityXpMutationRequest, apply_activity_xp_mutation,
    lock_activity_xp_settlement_context,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{PgPool, Postgres, Row, Transaction};
use uuid::Uuid;

use crate::manual_mining::{
    AutomationPickaxe, ManualMiningDropV1, apply_fortune, apply_smelt, automation_pickaxe,
};
use crate::request_operation::{
    RequestResolution, finalize_request_operation, lock_request_operation,
};
use crate::{
    ALL_MINING_DEPTHS, AutomationError, AutomationTrack, EquipmentTier, Machine,
    MiningCapabilityClass, MiningNaturalRowClass, apply_mining_disturbance,
    lock_recovered_mining_pressure, manual_mining_base_aexp, mining_natural_row_class,
    mining_pickaxe_allows_resource, mining_pickaxe_max_capability,
    mining_pressure_weighted_natural_rows, physical_block_pressure_contribution,
};

const CYCLE_MILLIS: i64 = 120_000;
const UNITS_PER_CYCLE: u32 = 5;
const STACK_CAP: i64 = 64;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct MinerTripReceiptV1 {
    pub operation_id: Uuid,
    pub player_id: Uuid,
    pub cycles: i64,
    pub coal_used: i64,
    pub runtime_seconds: i64,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct MinerCollectReceiptV1 {
    pub operation_id: Uuid,
    pub player_id: Uuid,
    pub activity_xp: i64,
    pub drops: Vec<(String, i64)>,
}

/// What a Start at `target` would use at most; storage or the Experience Pool can end it earlier.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AutomationStartPreviewV1 {
    /// Mining depth or fishing area index.
    pub target: u8,
    pub cycles: i64,
    pub coal: i64,
    pub runtime_seconds: i64,
    /// `None` for the starter Rod, which never wears out.
    pub wear: Option<i64>,
    /// Auto Miner only.
    pub mine: Option<MinerStartPreviewV1>,
    pub challenge: (u8, u8),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MinerStartPreviewV1 {
    pub deepest: u8,
    pub capability: MiningCapabilityClass,
    /// Ore density left in the selected depth, in percent.
    pub density_percent: u8,
}

/// The target of a Start that names none: the open challenge's when it is being answered, else the
/// one used last (Spec §43).
pub async fn automation_target_v1(
    pool: &PgPool,
    discord_user_id: u64,
    machine: Machine,
    answering: bool,
) -> Result<u8, AutomationError> {
    let actor = i64::try_from(discord_user_id).map_err(|_| AutomationError::SnowflakeOutOfRange)?;
    let target: Option<i16> = sqlx::query_scalar(
        "SELECT COALESCE(CASE WHEN $3 THEN c.depth_index END, m.target_index) FROM players p \
           JOIN automation_machines m ON m.player_id = p.id AND m.machine = $2 \
           LEFT JOIN automation_challenges c ON c.player_id = p.id \
          WHERE p.discord_user_id = $1",
    )
    .bind(actor)
    .bind(machine.code())
    .bind(answering)
    .fetch_optional(pool)
    .await?;
    u8::try_from(target.ok_or(AutomationError::NotUnlocked)?)
        .map_err(|_| AutomationError::InvalidStoredState)
}

/// Checks a Start without spending anything and, when it is possible, issues its challenge.
pub async fn preview_automation_start_v1(
    pool: &PgPool,
    discord_user_id: u64,
    machine: Machine,
    target: u8,
) -> Result<AutomationStartPreviewV1, AutomationError> {
    let actor = i64::try_from(discord_user_id).map_err(|_| AutomationError::SnowflakeOutOfRange)?;
    let mut tx = pool.begin().await?;
    // Account first, like a Start.
    let player_id: Uuid = sqlx::query_scalar(
        "SELECT id FROM players WHERE discord_user_id = $1 AND status = 'ACTIVE' FOR NO KEY UPDATE",
    )
    .bind(actor)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(AutomationError::PlayerNotFound)?;
    let (cycles, coal, runtime_seconds, wear, mine) = match machine {
        Machine::Miner => {
            let depth = miner_depth(target)?;
            let plan = plan_miner(&mut tx, player_id, depth).await?;
            let pressure = lock_recovered_mining_pressure(&mut tx, player_id, depth).await?;
            let cycles = plan.projected();
            (
                cycles,
                (cycles * CYCLE_MILLIS + plan.millis_per_coal - 1) / plan.millis_per_coal,
                cycles * CYCLE_MILLIS / 1_000,
                Some(
                    plan.pickaxe
                        .durability
                        .min(cycles * i64::from(UNITS_PER_CYCLE)),
                ),
                Some(MinerStartPreviewV1 {
                    deepest: plan.deepest(),
                    capability: mining_pickaxe_max_capability(plan.pickaxe.tier)?,
                    density_percent: pressure.band().density_percent,
                }),
            )
        }
        Machine::Fisher => {
            let (casts, coal, seconds, wear) =
                crate::automation_fisher::preview_fisher(&mut tx, player_id, target).await?;
            (casts, coal, seconds, wear, None)
        }
    };
    let challenge = store_challenge(&mut tx, player_id, target).await?;
    tx.commit().await?;
    Ok(AutomationStartPreviewV1 {
        target,
        cycles,
        coal,
        runtime_seconds,
        wear,
        mine,
        challenge,
    })
}

async fn store_challenge(
    tx: &mut Transaction<'_, Postgres>,
    player_id: Uuid,
    target: u8,
) -> Result<(u8, u8), AutomationError> {
    let seed = *RootSeed::generate().as_bytes();
    let (left, right) = (10 + seed[0] % 90, 10 + seed[1] % 90);
    sqlx::query(
        "INSERT INTO automation_challenges (player_id, depth_index, answer, expires_at) \
         VALUES ($1, $2, $3, clock_timestamp() + interval '2 minutes') \
         ON CONFLICT (player_id) DO UPDATE SET depth_index = EXCLUDED.depth_index, \
           answer = EXCLUDED.answer, expires_at = EXCLUDED.expires_at",
    )
    .bind(player_id)
    .bind(i16::from(target))
    .bind(i32::from(left) + i32::from(right))
    .execute(&mut **tx)
    .await?;
    Ok((left, right))
}

fn miner_depth(index: u8) -> Result<crate::MiningDepth, AutomationError> {
    ALL_MINING_DEPTHS
        .get(usize::from(index))
        .copied()
        .filter(|depth| depth.index() <= 10)
        .ok_or(AutomationError::DepthLocked)
}

/// Issues a fresh arithmetic challenge for a Start at `depth_index`; replaces any earlier one.
pub async fn issue_miner_challenge(
    pool: &PgPool,
    discord_user_id: u64,
    depth_index: u8,
) -> Result<(u8, u8), AutomationError> {
    let actor = i64::try_from(discord_user_id).map_err(|_| AutomationError::SnowflakeOutOfRange)?;
    let mut tx = pool.begin().await?;
    let player_id: Uuid = sqlx::query_scalar(
        "SELECT id FROM players WHERE discord_user_id = $1 AND status = 'ACTIVE' FOR KEY SHARE",
    )
    .bind(actor)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(AutomationError::PlayerNotFound)?;
    let challenge = store_challenge(&mut tx, player_id, depth_index).await?;
    tx.commit().await?;
    Ok(challenge)
}

/// Verifies the challenge and resolves one trip. A wrong answer consumes the challenge.
pub async fn commit_automation_start_v1(
    pool: &PgPool,
    discord_user_id: u64,
    external_request_key: &str,
    machine: Machine,
    depth_index: u8,
    answer: i32,
) -> Result<MinerTripReceiptV1, AutomationError> {
    let actor = i64::try_from(discord_user_id).map_err(|_| AutomationError::SnowflakeOutOfRange)?;
    let mut tx = pool.begin().await?;
    let mut hasher = Hasher::new();
    hasher.update(b"graphite.operation.automation-start.v1\0");
    hasher.update(format!("{machine:?}/{depth_index}/{answer}").as_bytes());
    let (operation_id, player_id) = match lock_request_operation::<MinerTripReceiptV1>(
        &mut tx,
        actor,
        external_request_key,
        "AUTOMATION_START",
        1,
        hasher.finalize().as_bytes(),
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
    let passed = sqlx::query(
        "DELETE FROM automation_challenges WHERE player_id = $1 AND depth_index = $2 \
            AND answer = $3 AND expires_at > clock_timestamp()",
    )
    .bind(player_id)
    .bind(i16::from(depth_index))
    .bind(answer)
    .execute(&mut *tx)
    .await?;
    if passed.rows_affected() != 1 {
        tx.rollback().await?;
        sqlx::query("DELETE FROM automation_challenges WHERE player_id = $1")
            .bind(player_id)
            .execute(pool)
            .await?;
        return Err(AutomationError::ChallengeFailed);
    }
    let receipt = match machine {
        Machine::Miner => {
            start(&mut tx, operation_id, player_id, miner_depth(depth_index)?).await?
        }
        Machine::Fisher => {
            crate::automation_fisher::start_fisher(&mut tx, operation_id, player_id, depth_index)
                .await?
        }
    };
    sqlx::query(
        "UPDATE automation_machines SET target_index = $3 WHERE player_id = $1 AND machine = $2",
    )
    .bind(player_id)
    .bind(machine.code())
    .bind(i16::from(depth_index))
    .execute(&mut *tx)
    .await?;
    finalize_request_operation(
        &mut tx,
        operation_id,
        player_id,
        "automation.started",
        &serde_json::to_value(&receipt)?,
    )
    .await?;
    tx.commit().await?;
    Ok(receipt)
}

struct MinerPlan {
    levels: serde_json::Value,
    tool: Uuid,
    pickaxe: AutomationPickaxe,
    millis_per_coal: i64,
    max_cycles: i64,
}

impl MinerPlan {
    fn level(&self, track: AutomationTrack) -> i64 {
        track_level(&self.levels, track)
    }

    fn deepest(&self) -> u8 {
        u8::try_from(self.level(AutomationTrack::DeepSeek) / 5).unwrap_or(0)
    }

    /// The cycles that fuel and the Pickaxe allow.
    fn projected(&self) -> i64 {
        self.max_cycles
            .min((self.pickaxe.durability + 4) / i64::from(UNITS_PER_CYCLE))
    }
}

pub(crate) fn track_level(levels: &serde_json::Value, track: AutomationTrack) -> i64 {
    levels
        .get(track.code())
        .and_then(serde_json::Value::as_i64)
        .unwrap_or(0)
}

/// Locks the machine with its Pickaxe and refuses a trip that cannot leave.
async fn plan_miner(
    tx: &mut Transaction<'_, Postgres>,
    player_id: Uuid,
    depth: crate::MiningDepth,
) -> Result<MinerPlan, AutomationError> {
    let machine = sqlx::query(
        "SELECT levels, fuel_coal, tool_item_id FROM automation_machines \
          WHERE player_id = $1 AND machine = 'MINER' FOR UPDATE",
    )
    .bind(player_id)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(AutomationError::NotUnlocked)?;
    let levels: serde_json::Value = machine.try_get("levels")?;
    let level = |track: AutomationTrack| track_level(&levels, track);
    if i64::from(depth.index()) > level(AutomationTrack::DeepSeek) / 5 {
        return Err(AutomationError::DepthLocked);
    }
    let busy: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM automation_trips WHERE player_id = $1 AND machine = 'MINER')",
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
    let pickaxe = automation_pickaxe(tx, player_id, tool)
        .await?
        .ok_or(AutomationError::UnsupportedTool)?;
    let coal = i64::from(machine.try_get::<i32, _>("fuel_coal")?);
    let millis_per_coal = 600_000 + 3_840 * level(AutomationTrack::Fuel);
    let max_cycles = coal * millis_per_coal / CYCLE_MILLIS;
    if max_cycles == 0 {
        return Err(AutomationError::NoFuel);
    }
    Ok(MinerPlan {
        levels,
        tool,
        pickaxe,
        millis_per_coal,
        max_cycles,
    })
}

async fn start(
    tx: &mut Transaction<'_, Postgres>,
    operation_id: Uuid,
    player_id: Uuid,
    depth: crate::MiningDepth,
) -> Result<MinerTripReceiptV1, AutomationError> {
    let plan = plan_miner(tx, player_id, depth).await?;
    let projected = plan.projected();
    let level = |track: AutomationTrack| plan.level(track);
    let MinerPlan {
        tool,
        ref pickaxe,
        millis_per_coal,
        max_cycles,
        ..
    } = plan;
    let slots = 12 + level(AutomationTrack::Storage) * 2 / 5;
    let pool_cap = 4_000 + 200 * level(AutomationTrack::ExperiencePool);
    let radar = 1.0 - (-(level(AutomationTrack::Radar) as f64) / 70.0).exp();
    // Per-mille keeps the weight sum inside u64.
    let ore_permille = 1_000 + (350.0 * radar).round() as u64;

    let root: Vec<u8> = sqlx::query_scalar("SELECT rng_root FROM operations WHERE id = $1")
        .bind(operation_id)
        .fetch_one(&mut **tx)
        .await?;
    let root = RootSeed::from_bytes(
        root.try_into()
            .map_err(|_| AutomationError::InvalidStoredState)?,
    );
    let operation = OperationId::from_uuid(operation_id);
    let draw = |domain: String, below: u64| {
        DomainRng::derive(root, operation, &domain).sample_uniform_below(below)
    };

    let mut pressure = lock_recovered_mining_pressure(tx, player_id, depth).await?;
    let mut totals = std::collections::BTreeMap::<&'static str, i64>::new();
    let (mut cycles, mut wear, mut blocks, mut manual_aexp) = (0_i64, 0_i64, 0_u64, 0_i64);
    let (roll_min, roll_max) = pickaxe.rolls;
    // One Drill check per trip, 25% into the projected runtime: min(20%, 0.2% per level).
    let drill = level(AutomationTrack::Drill).min(100);
    let drill_from = (draw("automation.miner.v1.drill".to_owned(), 500)?
        < u64::try_from(drill).unwrap_or(0))
    .then_some((projected + 3) / 4);
    'trip: while cycles < max_cycles {
        for unit in 0..UNITS_PER_CYCLE {
            let tag = format!("automation.miner.v1.{cycles}.{unit}");
            let rolls = u64::from(roll_min)
                + draw(format!("{tag}.count"), u64::from(roll_max - roll_min) + 1)?;
            let mut keys = Vec::new();
            let mut weights = Vec::new();
            for row in mining_pressure_weighted_natural_rows(depth, pressure)? {
                if !mining_pickaxe_allows_resource(pickaxe.tier, row.content_key)? {
                    continue;
                }
                let radar_permille = match mining_natural_row_class(row.content_key) {
                    MiningNaturalRowClass::OrdinaryOre => ore_permille,
                    _ => 1_000,
                };
                let rare = row.content_key.starts_with("resource.gem.");
                let gold = match pickaxe.tier {
                    EquipmentTier::Gold if rare => 6,
                    EquipmentTier::Gold => 5,
                    _ => 1,
                };
                keys.push(row.content_key);
                weights.push(
                    row.weight
                        .saturating_mul(radar_permille)
                        .saturating_mul(gold),
                );
            }
            if keys.is_empty() {
                return Err(AutomationError::UnsupportedTool);
            }
            // After a proc each roll and its AEXP survive at 60% + 0.25% per level.
            let drilled = drill_from.is_some_and(|from| cycles >= from);
            let mut kept = 0;
            for roll in 0..rolls {
                if drilled
                    && draw(format!("{tag}.{roll}.drill"), 400)?
                        >= 240 + u64::try_from(drill).unwrap_or(0)
                {
                    continue;
                }
                kept += 1;
                let index = DomainRng::derive(root, operation, &format!("{tag}.{roll}"))
                    .sample_weighted(&weights)?;
                *totals.entry(keys[index]).or_insert(0) += 1;
            }
            blocks += rolls;
            manual_aexp += manual_mining_base_aexp(depth, kept);
            pressure = pressure.disturbed(depth, physical_block_pressure_contribution(rolls))?;
            // Unbreaking ignores each durability event with 2% chance per level.
            if draw(format!("{tag}.unbreaking"), 50)? >= u64::from(pickaxe.unbreaking) {
                wear += 1;
                if wear >= pickaxe.durability {
                    cycles += 1;
                    break 'trip;
                }
            }
        }
        cycles += 1;
        // Stop before the next cycle once storage or the Experience Pool is full. Fortune and
        // Smelt run at the end, so their worst case is reserved here.
        let used: i64 = totals
            .values()
            .map(|quantity| {
                let most = quantity + (quantity * i64::from(pickaxe.fortune) + 49) / 50;
                (most + STACK_CAP - 1) / STACK_CAP + i64::from(pickaxe.smelt > 0)
            })
            .sum();
        if used >= slots || manual_aexp * 27 / 25 >= pool_cap {
            break;
        }
    }
    let mined: i64 = totals.values().sum();
    apply_fortune(&mut totals, pickaxe.fortune, root, operation)?;
    let fortune_units = totals.values().sum::<i64>() - mined;
    let mut drops: Vec<ManualMiningDropV1> = totals
        .into_iter()
        .map(|(content_key, quantity)| ManualMiningDropV1 {
            content_key: content_key.to_owned(),
            quantity,
        })
        .collect();
    apply_smelt(tx, &mut drops, pickaxe.smelt, root, operation)
        .await
        .map_err(|_| AutomationError::InvalidStoredState)?;
    apply_mining_disturbance(
        tx,
        player_id,
        depth,
        physical_block_pressure_contribution(blocks)
            .checked_add(crate::fortune_extra_material_pressure_contribution(
                fortune_units.unsigned_abs(),
            ))
            .map_err(|_| AutomationError::InvalidStoredState)?,
    )
    .await?;
    let activity_xp = settle_tool(tx, tool, wear, pickaxe.mending, manual_aexp * 27 / 25).await?;
    let drill_from = drill_from.filter(|from| *from < cycles);
    let coal_used =
        (burn_millis(cycles, drill_from, drill) + millis_per_coal - 1) / millis_per_coal;
    sqlx::query(
        "UPDATE automation_machines SET fuel_coal = fuel_coal - $2 \
          WHERE player_id = $1 AND machine = 'MINER'",
    )
    .bind(player_id)
    .bind(i32::try_from(coal_used).map_err(|_| AutomationError::HopperLimit)?)
    .execute(&mut **tx)
    .await?;
    let runtime_seconds = drill_from.unwrap_or(cycles) * CYCLE_MILLIS / 1_000;
    insert_trip(
        tx,
        player_id,
        "MINER",
        depth.index(),
        runtime_seconds,
        json!(drops),
        activity_xp.min(pool_cap),
    )
    .await?;
    Ok(MinerTripReceiptV1 {
        operation_id,
        player_id,
        cycles,
        coal_used,
        runtime_seconds,
    })
}

/// AEXP removed from a trip whose rate is `own` while it overlaps a trip of rate `other` for
/// `overlap` seconds. Both nominal rates are 45% of manual, so the account-wide 70% cap of the
/// higher manual rate is `14/9` of the higher nominal rate, shared proportionally.
fn overlap_cut(own: f64, other: f64, overlap: i64) -> i64 {
    let total = own + other;
    if total <= 0.0 {
        return 0;
    }
    let factor = (own.max(other) * 14.0 / 9.0 / total).min(1.0);
    (own * overlap as f64 * (1.0 - factor)).ceil() as i64
}

/// Stores a resolved trip, applying the two-machine AEXP cap against a still-running trip.
pub(crate) async fn insert_trip(
    tx: &mut Transaction<'_, Postgres>,
    player_id: Uuid,
    machine: &str,
    index: u8,
    seconds: i64,
    drops: serde_json::Value,
    mut activity_xp: i64,
) -> Result<(), AutomationError> {
    let other: Option<(i64, i64, i64)> = sqlx::query_as(
        "SELECT activity_xp, duration_seconds, \
                GREATEST(0, FLOOR(EXTRACT(EPOCH FROM (ends_at - clock_timestamp()))))::BIGINT \
           FROM automation_trips WHERE player_id = $1 AND machine <> $2 FOR UPDATE",
    )
    .bind(player_id)
    .bind(machine)
    .fetch_optional(&mut **tx)
    .await?;
    if let Some((other_xp, other_seconds, left)) = other
        && left > 0
        && other_seconds > 0
        && seconds > 0
    {
        let own_rate = activity_xp as f64 / seconds as f64;
        let other_rate = other_xp as f64 / other_seconds as f64;
        let overlap = left.min(seconds);
        activity_xp = (activity_xp - overlap_cut(own_rate, other_rate, overlap)).max(0);
        sqlx::query(
            "UPDATE automation_trips SET activity_xp = GREATEST(activity_xp - $3, 0) \
              WHERE player_id = $1 AND machine <> $2",
        )
        .bind(player_id)
        .bind(machine)
        .bind(overlap_cut(other_rate, own_rate, overlap))
        .execute(&mut **tx)
        .await?;
    }
    sqlx::query(
        "INSERT INTO automation_trips (player_id, machine, depth_index, ends_at, drops, activity_xp, duration_seconds) \
         VALUES ($1, $2, $3, clock_timestamp() + make_interval(secs => $4), $5, $6, $7)",
    )
    .bind(player_id)
    .bind(machine)
    .bind(i16::from(index))
    .bind(seconds as f64)
    .bind(drops)
    .bind(activity_xp)
    .bind(seconds)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// The durability a trip plans with for a starter tool; far above any trip's wear.
pub(crate) const UNBREAKABLE: i64 = 1 << 40;

/// Applies a trip's wear. Mending then buys durability back at 8 AEXP each, before the Experience
/// Pool; returns the AEXP left for the pool.
pub(crate) async fn settle_tool(
    tx: &mut Transaction<'_, Postgres>,
    tool: Uuid,
    wear: i64,
    mending: bool,
    activity_xp: i64,
) -> Result<i64, AutomationError> {
    let durability: Option<(i64, i64)> = sqlx::query_as(
        "SELECT current_durability::BIGINT, max_durability::BIGINT FROM item_instances \
          WHERE id = $1 AND NOT is_starter FOR UPDATE",
    )
    .bind(tool)
    .fetch_optional(&mut **tx)
    .await?;
    let Some((current, max)) = durability else {
        return Ok(activity_xp);
    };
    let (left, activity_xp) = mended(current, max, wear, mending, activity_xp);
    sqlx::query(
        "UPDATE item_instances SET current_durability = $2, is_broken = ($2 = 0) WHERE id = $1",
    )
    .bind(tool)
    .bind(left)
    .execute(&mut **tx)
    .await?;
    Ok(activity_xp)
}

/// `(durability after, AEXP left)`.
fn mended(current: i64, max: i64, wear: i64, mending: bool, activity_xp: i64) -> (i64, i64) {
    let worn = (current - wear).max(0);
    let repair = if mending {
        (max - worn).max(0).min(activity_xp / 8)
    } else {
        0
    };
    (worn + repair, activity_xp - repair * 8)
}

/// Fuel burn in milliseconds; cycles after a Drill proc burn `100% - 0.2% per level`.
fn burn_millis(cycles: i64, drill_from: Option<i64>, drill: i64) -> i64 {
    let full = drill_from.unwrap_or(cycles);
    full * CYCLE_MILLIS + (cycles - full) * CYCLE_MILLIS * (500 - drill) / 500
}

/// Delivers a returned trip exactly once.
pub async fn commit_miner_collect_v1(
    mut tx: Transaction<'_, Postgres>,
    discord_user_id: u64,
    external_request_key: &str,
) -> Result<MinerCollectReceiptV1, AutomationError> {
    let actor = i64::try_from(discord_user_id).map_err(|_| AutomationError::SnowflakeOutOfRange)?;
    let (operation_id, player_id) = match lock_request_operation::<MinerCollectReceiptV1>(
        &mut tx,
        actor,
        external_request_key,
        "AUTOMATION_COLLECT",
        1,
        blake3::hash(b"graphite.operation.automation-collect.v1").as_bytes(),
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
    let trip: Option<(serde_json::Value, i64, i64)> = sqlx::query_as(
        "SELECT drops, activity_xp, \
                GREATEST(0, CEIL(EXTRACT(EPOCH FROM (ends_at - clock_timestamp()))))::BIGINT \
           FROM automation_trips WHERE player_id = $1 AND machine = 'MINER' FOR UPDATE",
    )
    .bind(player_id)
    .fetch_optional(&mut *tx)
    .await?;
    let (drops, activity_xp, remaining) = trip.ok_or(AutomationError::NoTrip)?;
    if remaining > 0 {
        return Err(AutomationError::StillRunning(remaining));
    }
    let drops: Vec<ManualMiningDropV1> = serde_json::from_value(drops)?;
    for drop in &drops {
        apply_stack_delivery_mutation(
            &mut tx,
            &StackDeliveryMutationRequest {
                operation_id,
                player_id,
                mutation_key: format!("automation:drop:{}", drop.content_key),
                definition_key: drop.content_key.clone(),
                definition_version: 1,
                quantity: drop.quantity,
                source: "AUTO_MINER".to_owned(),
                provenance: json!({"activity": "MINING", "mode": "AUTOMATION"}),
            },
        )
        .await
        .map_err(|error: StackDeliveryMutationError| AutomationError::Deliver(error))?;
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
                source: "AUTO_MINER".to_owned(),
                provenance: json!({"activity": "MINING", "mode": "AUTOMATION"}),
            },
        )
        .await?;
    }
    sqlx::query("DELETE FROM automation_trips WHERE player_id = $1 AND machine = 'MINER'")
        .bind(player_id)
        .execute(&mut *tx)
        .await?;
    let receipt = MinerCollectReceiptV1 {
        operation_id,
        player_id,
        activity_xp,
        drops: drops
            .into_iter()
            .map(|drop| (drop.content_key, drop.quantity))
            .collect(),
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
    use super::{burn_millis, mended, overlap_cut};

    #[test]
    fn mending_buys_back_durability_at_eight_activity_xp() {
        assert_eq!(mended(10, 10, 4, false, 100), (6, 100));
        assert_eq!(mended(10, 10, 4, true, 100), (10, 68));
        assert_eq!(mended(10, 10, 10, true, 20), (2, 4));
    }

    #[test]
    fn two_machines_share_seventy_percent_of_the_higher_manual_rate() {
        // Equal nominal rates 45 + 45 are cut to 70 in total: 10 each per second.
        assert_eq!(overlap_cut(45.0, 45.0, 90), 900);
        // A much slower partner does not bind the cap.
        assert_eq!(overlap_cut(45.0, 9.0, 90), 0);
    }

    #[test]
    fn drill_saves_fuel_only_after_the_proc() {
        assert_eq!(burn_millis(100, None, 100), 12_000_000);
        // 25 full cycles, then 75 at 80%.
        assert_eq!(burn_millis(100, Some(25), 100), 3_000_000 + 7_200_000);
    }
}
