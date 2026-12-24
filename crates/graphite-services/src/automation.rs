//! Auto Miner / Auto Fisher unlock and track upgrades (Spec Part IX §43).
//!
//! Machines are permanent per-account entities bought with spendable Activity EXP. Each track level
//! costs `ceil100(B * L^P)`; the frozen constants are far enough from any rounding boundary that
//! `f64` evaluation is exact (the tests pin the spec's cumulative totals). A purchase is confirmed
//! with the exact previewed cost. Trips are not implemented: starting one requires CAPTCHA/risk
//! verification, which does not exist yet.

use blake3::Hasher;
use graphite_progression::{
    ActivityXpError, ActivityXpMutationKind, ActivityXpMutationRequest, apply_activity_xp_mutation,
    lock_activity_xp_settlement_context,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{PgPool, Postgres, Row, Transaction};
use thiserror::Error;
use uuid::Uuid;

use graphite_items::{
    StackConsumptionMutationError, StackConsumptionMutationRequest, StackDeliveryMutationError,
    StackDeliveryMutationRequest, apply_stack_consumption_mutation, apply_stack_delivery_mutation,
};

use crate::request_operation::{
    RequestOperationError, RequestResolution, finalize_request_operation, lock_request_operation,
};

const POLICY_VERSION: i32 = 1;
/// Both machines burn Coal only and hold at most this many.
pub const AUTOMATION_HOPPER_CAPACITY: i64 = 32;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Machine {
    Miner,
    Fisher,
}

impl Machine {
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::Miner => "MINER",
            Self::Fisher => "FISHER",
        }
    }

    #[must_use]
    pub const fn unlock_cost(self) -> i64 {
        match self {
            Self::Miner => 15_000,
            Self::Fisher => 12_000,
        }
    }

    #[must_use]
    pub const fn tracks(self) -> &'static [AutomationTrack] {
        use AutomationTrack::*;
        match self {
            Self::Miner => &[Storage, Radar, ExperiencePool, Fuel, Drill, DeepSeek],
            Self::Fisher => &[BaitStorage, Storage, Radar, ExperiencePool, Fuel, Strength],
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AutomationTrack {
    BaitStorage,
    Storage,
    Radar,
    ExperiencePool,
    Fuel,
    Strength,
    Drill,
    DeepSeek,
}

impl AutomationTrack {
    /// Command spelling and stored code.
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::BaitStorage => "bait",
            Self::Storage => "storage",
            Self::Radar => "radar",
            Self::ExperiencePool => "pool",
            Self::Fuel => "fuel",
            Self::Strength => "strength",
            Self::Drill => "drill",
            Self::DeepSeek => "deepseek",
        }
    }

    /// `(max level, B, P)`.
    #[must_use]
    pub const fn curve(self) -> (u16, f64, f64) {
        match self {
            Self::BaitStorage => (80, 15.0003, 1.45),
            Self::Storage => (100, 28.1935, 1.45),
            Self::Radar => (200, 21.6674, 1.60),
            Self::ExperiencePool => (100, 28.2631, 1.50),
            Self::Fuel | Self::Strength => (100, 33.9019, 1.55),
            Self::Drill => (100, 57.6073, 1.65),
            Self::DeepSeek => (50, 133.4964, 1.60),
        }
    }

    /// Cost of buying `level` (from `level - 1`); `None` outside `1..=max`.
    #[must_use]
    pub fn level_cost(self, level: u16) -> Option<i64> {
        let (max, base, power) = self.curve();
        if level == 0 || level > max {
            return None;
        }
        Some((base * f64::from(level).powf(power) / 100.0).ceil() as i64 * 100)
    }
}

#[derive(Debug, Error)]
pub enum AutomationError {
    #[error(
        "your Item Bag is full and earlier items still wait for space; sell something, or get more slots with `/storage`"
    )]
    ItemBagFull,
    #[error("your account does not exist")]
    PlayerNotFound,
    #[error("that machine is not unlocked yet")]
    NotUnlocked,
    #[error("the hopper holds 0 to {AUTOMATION_HOPPER_CAPACITY} Coal")]
    HopperLimit,
    #[error(transparent)]
    Consume(#[from] StackConsumptionMutationError),
    #[error(transparent)]
    Deliver(#[from] StackDeliveryMutationError),
    #[error("the machine needs your own ordinary {0} from the Tool Locker")]
    ToolUnavailable(&'static str),
    #[error("your DeepSeek level does not reach that depth")]
    DepthLocked,
    #[error("a trip is already out; collect it first")]
    TripActive,
    #[error("this Rod cannot carry that many active baits; turn some off first")]
    TooManyBaits,
    #[error("there is no trip to collect")]
    NoTrip,
    #[error("the trip returns in {0} seconds")]
    StillRunning(i64),
    #[error("load Coal into the hopper first")]
    NoFuel,
    #[error("the installed Pickaxe is broken or has an effect the machine cannot use")]
    UnsupportedTool,
    #[error("wrong or expired answer; request a new challenge")]
    ChallengeFailed,
    #[error(transparent)]
    Pressure(#[from] crate::MiningPressureStateError),
    #[error(transparent)]
    Geology(#[from] crate::MiningGeologyError),
    #[error(transparent)]
    Capability(#[from] crate::MiningCapabilityError),
    #[error(transparent)]
    Rng(#[from] graphite_core::RngError),
    #[error("fish delivery failed: {0}")]
    FishDelivery(String),
    #[error("the Enchant Book could not be delivered: {0}")]
    BookDelivery(String),
    #[error("the starter Rod only fishes in the Starter Pool")]
    StarterRodOutsidePool,
    #[error("the machine has no tool installed")]
    NoTool,
    #[error("that machine is already unlocked")]
    AlreadyUnlocked,
    #[error("that machine has no such upgrade")]
    UnknownTrack,
    #[error("that upgrade is already at its maximum or the level count is invalid")]
    LevelOutOfRange,
    #[error("you cannot afford a level: {required} AEXP needed, {available} available")]
    InsufficientActivityXp { available: i64, required: i64 },
    #[error("the price is {cost} AEXP; confirm that exact amount")]
    CostChanged { cost: i64 },
    #[error("Discord snowflake is outside the signed database range")]
    SnowflakeOutOfRange,
    #[error("stored automation state is invalid")]
    InvalidStoredState,
    #[error(transparent)]
    Operation(#[from] RequestOperationError),
    #[error(transparent)]
    ActivityXp(#[from] ActivityXpError),
    #[error("serialization failed: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("database error: {0}")]
    Database(Box<sqlx::Error>),
}

impl From<sqlx::Error> for AutomationError {
    fn from(value: sqlx::Error) -> Self {
        Self::Database(Box::new(value))
    }
}

/// What to buy: the machine itself, or levels of one track (`None` = as many as affordable).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AutomationPurchase {
    Unlock,
    Upgrade {
        track: AutomationTrack,
        levels: Option<u16>,
    },
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct AutomationQuote {
    pub level_before: u16,
    pub level_after: u16,
    pub cost: i64,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct AutomationReceiptV1 {
    pub operation_id: Uuid,
    pub player_id: Uuid,
    pub quote: AutomationQuote,
    pub activity_xp_after: i64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MachineView {
    pub tool_item_id: Option<Uuid>,
    pub fuel_coal: i32,
    pub unlocked: bool,
    pub activity_xp_points: i64,
    pub levels: Vec<(AutomationTrack, u16)>,
    /// Target index and return time of the trip that is out or waiting to be collected.
    pub trip: Option<(u8, i64)>,
}

/// Prices a purchase from the current level and budget. `levels = None` takes every consecutive
/// level the budget covers.
pub fn quote_purchase(
    machine: Machine,
    purchase: AutomationPurchase,
    unlocked: bool,
    current_level: u16,
    budget: i64,
) -> Result<AutomationQuote, AutomationError> {
    let quote = match purchase {
        AutomationPurchase::Unlock => {
            if unlocked {
                return Err(AutomationError::AlreadyUnlocked);
            }
            AutomationQuote {
                level_before: 0,
                level_after: 0,
                cost: machine.unlock_cost(),
            }
        }
        AutomationPurchase::Upgrade { track, levels } => {
            if !machine.tracks().contains(&track) {
                return Err(AutomationError::UnknownTrack);
            }
            if !unlocked {
                return Err(AutomationError::NotUnlocked);
            }
            let max = track.curve().0;
            let target = match levels {
                Some(0) => return Err(AutomationError::LevelOutOfRange),
                Some(count) => current_level
                    .checked_add(count)
                    .filter(|target| *target <= max)
                    .ok_or(AutomationError::LevelOutOfRange)?,
                None if current_level >= max => return Err(AutomationError::LevelOutOfRange),
                None => max,
            };
            let (mut level_after, mut cost) = (current_level, 0_i64);
            for level in current_level + 1..=target {
                let next = cost
                    + track
                        .level_cost(level)
                        .ok_or(AutomationError::LevelOutOfRange)?;
                if levels.is_none() && next > budget && level_after > current_level {
                    break;
                }
                cost = next;
                level_after = level;
                if levels.is_none() && cost > budget {
                    break;
                }
            }
            AutomationQuote {
                level_before: current_level,
                level_after,
                cost,
            }
        }
    };
    if quote.cost > budget {
        return Err(AutomationError::InsufficientActivityXp {
            available: budget,
            required: quote.cost,
        });
    }
    Ok(quote)
}

fn track_of(purchase: AutomationPurchase) -> Option<AutomationTrack> {
    match purchase {
        AutomationPurchase::Unlock => None,
        AutomationPurchase::Upgrade { track, .. } => Some(track),
    }
}

async fn state(
    tx: &mut Transaction<'_, Postgres>,
    player_id: Uuid,
    machine: Machine,
    track: Option<AutomationTrack>,
) -> Result<(bool, u16), AutomationError> {
    let row = sqlx::query(
        "SELECT COALESCE((levels->>$3)::INT, 0) AS level FROM automation_machines \
          WHERE player_id = $1 AND machine = $2 FOR UPDATE",
    )
    .bind(player_id)
    .bind(machine.code())
    .bind(track.map_or("", AutomationTrack::code))
    .fetch_optional(&mut **tx)
    .await?;
    match row {
        None => Ok((false, 0)),
        Some(row) => Ok((
            true,
            u16::try_from(row.try_get::<i32, _>("level")?)
                .map_err(|_| AutomationError::InvalidStoredState)?,
        )),
    }
}

/// Buys `purchase`. Without `confirmed_cost` nothing is changed and the quote is returned as
/// `CostChanged`; a confirmation succeeds only for the exact current price.
pub async fn commit_automation_purchase_v1(
    mut tx: Transaction<'_, Postgres>,
    discord_user_id: u64,
    external_request_key: &str,
    machine: Machine,
    purchase: AutomationPurchase,
    confirmed_cost: i64,
) -> Result<AutomationReceiptV1, AutomationError> {
    let actor = i64::try_from(discord_user_id).map_err(|_| AutomationError::SnowflakeOutOfRange)?;
    let mut hasher = Hasher::new();
    hasher.update(b"graphite.operation.automation.v1\0");
    hasher.update(format!("{machine:?}/{purchase:?}/{confirmed_cost}").as_bytes());
    let (operation_id, player_id) = match lock_request_operation::<AutomationReceiptV1>(
        &mut tx,
        actor,
        external_request_key,
        "AUTOMATION_PURCHASE",
        POLICY_VERSION,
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
    // The progression lock serializes concurrent purchases before machine rows are read.
    let context = lock_activity_xp_settlement_context(&mut tx, operation_id, player_id).await?;
    let (unlocked, level) = state(&mut tx, player_id, machine, track_of(purchase)).await?;
    let quote = quote_purchase(
        machine,
        purchase,
        unlocked,
        level,
        context.activity_xp_points,
    )?;
    if quote.cost != confirmed_cost {
        return Err(AutomationError::CostChanged { cost: quote.cost });
    }
    let spent = apply_activity_xp_mutation(
        &mut tx,
        &ActivityXpMutationRequest {
            operation_id,
            player_id,
            mutation_key: "automation:purchase".to_owned(),
            kind: ActivityXpMutationKind::Spend,
            amount: quote.cost,
            source: "AUTOMATION".to_owned(),
            provenance: json!({"machine": machine.code(), "purchase": format!("{purchase:?}")}),
        },
    )
    .await?;
    match track_of(purchase) {
        None => {
            sqlx::query("INSERT INTO automation_machines (player_id, machine) VALUES ($1, $2)")
                .bind(player_id)
                .bind(machine.code())
                .execute(&mut *tx)
                .await?;
        }
        Some(track) => {
            sqlx::query(
                "UPDATE automation_machines SET levels = jsonb_set(levels, ARRAY[$3], to_jsonb($4::INT)) \
                  WHERE player_id = $1 AND machine = $2",
            )
            .bind(player_id)
            .bind(machine.code())
            .bind(track.code())
            .bind(i32::from(quote.level_after))
            .execute(&mut *tx)
            .await?;
        }
    }
    let receipt = AutomationReceiptV1 {
        operation_id,
        player_id,
        quote,
        activity_xp_after: spent.after.points,
    };
    finalize_request_operation(
        &mut tx,
        operation_id,
        player_id,
        "automation.purchased",
        &serde_json::to_value(&receipt)?,
    )
    .await?;
    tx.commit().await?;
    Ok(receipt)
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct AutomationFuelReceiptV1 {
    pub operation_id: Uuid,
    pub player_id: Uuid,
    pub coal_after: i64,
}

/// Moves Coal between the Item Bag and a hopper: positive `delta` loads, negative takes back.
pub async fn commit_automation_fuel_request_v1(
    mut tx: Transaction<'_, Postgres>,
    discord_user_id: u64,
    external_request_key: &str,
    machine: Machine,
    delta: i64,
) -> Result<AutomationFuelReceiptV1, AutomationError> {
    let actor = i64::try_from(discord_user_id).map_err(|_| AutomationError::SnowflakeOutOfRange)?;
    let mut hasher = Hasher::new();
    hasher.update(b"graphite.operation.automation-fuel.v1\0");
    hasher.update(format!("{machine:?}/{delta}").as_bytes());
    let (operation_id, player_id) = match lock_request_operation::<AutomationFuelReceiptV1>(
        &mut tx,
        actor,
        external_request_key,
        "AUTOMATION_FUEL",
        POLICY_VERSION,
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
    // Same first lock as purchases, then the machine row, then items.
    lock_activity_xp_settlement_context(&mut tx, operation_id, player_id).await?;
    let held: i32 = sqlx::query_scalar(
        "SELECT fuel_coal FROM automation_machines WHERE player_id = $1 AND machine = $2 FOR UPDATE",
    )
    .bind(player_id)
    .bind(machine.code())
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(AutomationError::NotUnlocked)?;
    let coal_after = i64::from(held)
        .checked_add(delta)
        .filter(|after| delta != 0 && (0..=AUTOMATION_HOPPER_CAPACITY).contains(after))
        .ok_or(AutomationError::HopperLimit)?;
    let provenance = json!({"machine": machine.code()});
    if delta > 0 {
        apply_stack_consumption_mutation(
            &mut tx,
            &StackConsumptionMutationRequest {
                operation_id,
                player_id,
                mutation_key: "automation:fuel".to_owned(),
                definition_key: "resource.coal".to_owned(),
                definition_version: 1,
                quantity: delta,
                source: "AUTOMATION_FUEL".to_owned(),
                provenance,
            },
        )
        .await?;
    } else {
        apply_stack_delivery_mutation(
            &mut tx,
            &StackDeliveryMutationRequest {
                operation_id,
                player_id,
                mutation_key: "automation:fuel".to_owned(),
                definition_key: "resource.coal".to_owned(),
                definition_version: 1,
                quantity: -delta,
                source: "AUTOMATION_FUEL".to_owned(),
                provenance,
            },
        )
        .await?;
    }
    sqlx::query(
        "UPDATE automation_machines SET fuel_coal = $3 WHERE player_id = $1 AND machine = $2",
    )
    .bind(player_id)
    .bind(machine.code())
    .bind(i32::try_from(coal_after).map_err(|_| AutomationError::HopperLimit)?)
    .execute(&mut *tx)
    .await?;
    let receipt = AutomationFuelReceiptV1 {
        operation_id,
        player_id,
        coal_after,
    };
    finalize_request_operation(
        &mut tx,
        operation_id,
        player_id,
        "automation.fueled",
        &serde_json::to_value(&receipt)?,
    )
    .await?;
    tx.commit().await?;
    Ok(receipt)
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct AutomationToolReceiptV1 {
    pub operation_id: Uuid,
    pub player_id: Uuid,
    pub installed: Option<Uuid>,
    /// Returned to the Tool Locker.
    pub removed: Option<Uuid>,
}

/// Installs `item_id` (swapping out any current tool) or, with `None`, removes the tool.
pub async fn commit_automation_tool_request_v1(
    mut tx: Transaction<'_, Postgres>,
    discord_user_id: u64,
    external_request_key: &str,
    machine: Machine,
    item_id: Option<Uuid>,
) -> Result<AutomationToolReceiptV1, AutomationError> {
    let actor = i64::try_from(discord_user_id).map_err(|_| AutomationError::SnowflakeOutOfRange)?;
    let mut hasher = Hasher::new();
    hasher.update(b"graphite.operation.automation-tool.v1\0");
    hasher.update(format!("{machine:?}/{item_id:?}").as_bytes());
    let (operation_id, player_id) = match lock_request_operation::<AutomationToolReceiptV1>(
        &mut tx,
        actor,
        external_request_key,
        "AUTOMATION_TOOL",
        POLICY_VERSION,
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
    // Same first lock as purchases and fuel, then the player (as equip does), machine and items.
    lock_activity_xp_settlement_context(&mut tx, operation_id, player_id).await?;
    sqlx::query("SELECT 1 FROM players WHERE id = $1 FOR NO KEY UPDATE")
        .bind(player_id)
        .execute(&mut *tx)
        .await?;
    let removed: Option<Uuid> = sqlx::query_scalar(
        "SELECT tool_item_id FROM automation_machines \
          WHERE player_id = $1 AND machine = $2 FOR UPDATE",
    )
    .bind(player_id)
    .bind(machine.code())
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(AutomationError::NotUnlocked)?;
    let busy: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM automation_trips WHERE player_id = $1 AND machine = $2)",
    )
    .bind(player_id)
    .bind(machine.code())
    .fetch_one(&mut *tx)
    .await?;
    if busy {
        return Err(AutomationError::TripActive);
    }
    if item_id.is_none() && removed.is_none() {
        return Err(AutomationError::NoTool);
    }
    if let Some(item_id) = item_id {
        let (category, name) = match machine {
            Machine::Miner => ("PICKAXE", "Pickaxe"),
            Machine::Fisher => ("FISHING_ROD", "Fishing Rod"),
        };
        let moved = sqlx::query(
            "UPDATE item_instances i SET location = 'AUTOMATION_SLOT' \
               FROM item_definition_versions d \
              WHERE d.key = i.definition_key AND d.version = i.definition_version \
                AND i.id = $1 AND i.owner_player_id = $2 AND i.location = 'TOOL_LOCKER' \
                AND (i.is_starter OR d.is_ordinary_equipment) AND d.category = $3",
        )
        .bind(item_id)
        .bind(player_id)
        .bind(category)
        .execute(&mut *tx)
        .await?;
        if moved.rows_affected() != 1 {
            return Err(AutomationError::ToolUnavailable(name));
        }
    }
    if let Some(removed) = removed {
        sqlx::query(
            "UPDATE item_instances SET location = 'TOOL_LOCKER' \
              WHERE id = $1 AND location = 'AUTOMATION_SLOT'",
        )
        .bind(removed)
        .execute(&mut *tx)
        .await?;
    }
    sqlx::query(
        "UPDATE automation_machines SET tool_item_id = $3 WHERE player_id = $1 AND machine = $2",
    )
    .bind(player_id)
    .bind(machine.code())
    .bind(item_id)
    .execute(&mut *tx)
    .await?;
    let receipt = AutomationToolReceiptV1 {
        operation_id,
        player_id,
        installed: item_id,
        removed,
    };
    sqlx::query(
        "INSERT INTO asset_events (id, operation_id, player_id, event_kind, payload) \
         VALUES ($1, $2, $3, 'AUTOMATION_TOOL_CHANGED', $4)",
    )
    .bind(graphite_core::OperationId::new().as_uuid())
    .bind(operation_id)
    .bind(player_id)
    .bind(json!(&receipt))
    .execute(&mut *tx)
    .await?;
    finalize_request_operation(
        &mut tx,
        operation_id,
        player_id,
        "automation.tool_changed",
        &serde_json::to_value(&receipt)?,
    )
    .await?;
    tx.commit().await?;
    Ok(receipt)
}

pub async fn load_machine(
    pool: &PgPool,
    discord_user_id: u64,
    machine: Machine,
) -> Result<MachineView, AutomationError> {
    let actor = i64::try_from(discord_user_id).map_err(|_| AutomationError::SnowflakeOutOfRange)?;
    let row = sqlx::query(
        "SELECT g.activity_xp_points, m.levels, m.fuel_coal, m.tool_item_id, t.depth_index, \
                CEIL(EXTRACT(EPOCH FROM t.ends_at))::BIGINT AS ends_at FROM players p \
           JOIN player_progression g ON g.player_id = p.id \
           LEFT JOIN automation_machines m ON m.player_id = p.id AND m.machine = $2 \
           LEFT JOIN automation_trips t ON t.player_id = p.id AND t.machine = $2 \
          WHERE p.discord_user_id = $1 AND p.status <> 'DELETED'",
    )
    .bind(actor)
    .bind(machine.code())
    .fetch_optional(pool)
    .await?
    .ok_or(AutomationError::PlayerNotFound)?;
    let levels: Option<serde_json::Value> = row.try_get("levels")?;
    let trip = row
        .try_get::<Option<i16>, _>("depth_index")?
        .zip(row.try_get::<Option<i64>, _>("ends_at")?)
        .map(|(target, ends_at)| u8::try_from(target).map(|target| (target, ends_at)))
        .transpose()
        .map_err(|_| AutomationError::InvalidStoredState)?;
    Ok(MachineView {
        trip,
        unlocked: levels.is_some(),
        tool_item_id: row.try_get("tool_item_id")?,
        fuel_coal: row.try_get::<Option<i32>, _>("fuel_coal")?.unwrap_or(0),
        activity_xp_points: row.try_get("activity_xp_points")?,
        levels: machine
            .tracks()
            .iter()
            .map(|track| {
                let level = levels
                    .as_ref()
                    .and_then(|levels| levels.get(track.code()))
                    .and_then(serde_json::Value::as_u64)
                    .and_then(|level| u16::try_from(level).ok())
                    .unwrap_or(0);
                (*track, level)
            })
            .collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_investment_matches_the_frozen_totals() {
        let total = |track: AutomationTrack| {
            (1..=track.curve().0)
                .map(|level| track.level_cost(level).unwrap())
                .sum::<i64>()
        };
        use AutomationTrack::*;
        let expected = [
            (BaitStorage, 290_000),
            (Storage, 930_000),
            (Radar, 8_070_000),
            (ExperiencePool, 1_150_000),
            (Fuel, 1_700_000),
            (Strength, 1_700_000),
            (Drill, 4_400_000),
            (DeepSeek, 1_380_000),
        ];
        for (track, sum) in expected {
            assert_eq!(total(track), sum, "{track:?}");
        }
        for (machine, sum) in [(Machine::Fisher, 13_852_000), (Machine::Miner, 17_645_000)] {
            let all: i64 = machine.tracks().iter().map(|track| total(*track)).sum();
            assert_eq!(all + machine.unlock_cost(), sum);
        }
    }

    #[test]
    fn quotes_buy_exact_counts_or_everything_affordable() {
        let upgrade = |levels| AutomationPurchase::Upgrade {
            track: AutomationTrack::Radar,
            levels,
        };
        let first = AutomationTrack::Radar.level_cost(1).unwrap();
        let two = first + AutomationTrack::Radar.level_cost(2).unwrap();
        let all = quote_purchase(Machine::Miner, upgrade(None), true, 0, two + 50).unwrap();
        assert_eq!((all.level_after, all.cost), (2, two));
        assert!(matches!(
            quote_purchase(Machine::Miner, upgrade(None), true, 0, first - 1),
            Err(AutomationError::InsufficientActivityXp { .. })
        ));
        assert!(matches!(
            quote_purchase(Machine::Miner, upgrade(Some(1)), true, 200, i64::MAX),
            Err(AutomationError::LevelOutOfRange)
        ));
        assert!(matches!(
            quote_purchase(Machine::Fisher, upgrade(Some(1)), false, 0, i64::MAX),
            Err(AutomationError::NotUnlocked)
        ));
        assert!(matches!(
            quote_purchase(
                Machine::Fisher,
                AutomationPurchase::Upgrade {
                    track: AutomationTrack::Drill,
                    levels: Some(1)
                },
                true,
                0,
                i64::MAX
            ),
            Err(AutomationError::UnknownTrack)
        ));
    }
}
