//! Live ordinary Smelting (Spec §40): 20 seconds per input (less under a job-speed event), whole-item fuel, one input and one fuel
//! kind per job, unlimited parallel jobs.
//!
//! Starting reserves the raw input and the fuel that can actually be burned. Claiming settles one job:
//! finished output plus 1 Activity EXP per 8 units. Stopping early delivers completed output, returns
//! unprocessed raw and never-opened fuel, and loses residual heat. A Hard Freeze
//! moves `started_at` forward (`pause_hard_frozen_jobs_v1`).

use blake3::Hasher;
use graphite_core::OperationId;
use graphite_items::{
    StackConsumptionMutationError, StackConsumptionMutationRequest, StackDeliveryMutationError,
    StackDeliveryMutationRequest, apply_stack_consumption_mutation, apply_stack_delivery_mutation,
};
use graphite_progression::{
    ActivityXpError, ActivityXpMutationKind, ActivityXpMutationRequest, apply_activity_xp_mutation,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{Postgres, Row, Transaction};
use thiserror::Error;
use uuid::Uuid;

use crate::request_operation::{
    RequestOperationError, RequestResolution, child_operation, close_child_operation,
    finalize_request_operation, lock_request_operation,
};
use crate::{
    ORDINARY_SMELT_SECONDS_PER_UNIT, SmeltFuelKind, SmeltingMathError,
    preview_single_fuel_smelting, smelting_aexp_progress, stop_smelting,
};

pub const SMELT_MAX_UNITS_PER_JOB: i64 = 64;
const SERVICE_KIND: &str = "SMELT";

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SmeltAction {
    Start {
        input_key: String,
        units: i64,
        fuel: SmeltFuelKind,
    },
    /// Settles the oldest finished job.
    Claim,
    /// Stops the oldest unfinished job.
    Stop,
}

#[derive(Debug, Error)]
pub enum SmeltError {
    #[error("quantity must be within 1..={SMELT_MAX_UNITS_PER_JOB}")]
    InvalidQuantity,
    #[error("that item has no smelting recipe")]
    NoRecipe,
    #[error("you have no fuel of that kind")]
    NoFuel,
    #[error("no matching smelting job")]
    NoJob,
    #[error("Discord snowflake is outside the signed database range")]
    SnowflakeOutOfRange,
    #[error(transparent)]
    Math(#[from] SmeltingMathError),
    #[error(transparent)]
    Operation(#[from] RequestOperationError),
    #[error(transparent)]
    Input(#[from] StackConsumptionMutationError),
    #[error(transparent)]
    Output(#[from] StackDeliveryMutationError),
    #[error(transparent)]
    ActivityXp(#[from] ActivityXpError),
    #[error(transparent)]
    Events(#[from] crate::events::EventError),
    #[error(transparent)]
    Modifier(#[from] crate::modifier_registry::ModifierError),
    #[error("serialization failed: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("database error: {0}")]
    Database(Box<sqlx::Error>),
}

impl From<sqlx::Error> for SmeltError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(Box::new(error))
    }
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct SmeltReceiptV1 {
    pub operation_id: Uuid,
    pub player_id: Uuid,
    pub output_key: String,
    /// Units accepted by a start, or completed by a claim/stop.
    pub units: i64,
    pub returned_raw: i64,
    pub returned_fuel: i64,
    pub activity_xp: i64,
    pub ready_at_unix: Option<i64>,
}

const fn fuel_key(fuel: SmeltFuelKind) -> (&'static str, &'static str) {
    match fuel {
        SmeltFuelKind::Coal => ("resource.coal", "COAL"),
        SmeltFuelKind::WoodLog => ("resource.wood.log", "WOOD_LOG"),
    }
}

pub async fn commit_smelt_request_v1(
    mut tx: Transaction<'_, Postgres>,
    discord_user_id: u64,
    external_request_key: &str,
    action: &SmeltAction,
) -> Result<SmeltReceiptV1, SmeltError> {
    let actor = i64::try_from(discord_user_id).map_err(|_| SmeltError::SnowflakeOutOfRange)?;
    let mut hasher = Hasher::new();
    hasher.update(b"graphite:smelt:v1");
    hasher.update(format!("{action:?}").as_bytes());
    let (operation_id, player_id) = match lock_request_operation::<SmeltReceiptV1>(
        &mut tx,
        actor,
        external_request_key,
        "SMELT",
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
    let mut receipt = SmeltReceiptV1 {
        operation_id,
        player_id,
        ..SmeltReceiptV1::default()
    };
    match action {
        SmeltAction::Start {
            input_key,
            units,
            fuel,
        } => start(&mut tx, &mut receipt, input_key, *units, *fuel).await?,
        SmeltAction::Claim => settle(&mut tx, &mut receipt, true).await?,
        SmeltAction::Stop => settle(&mut tx, &mut receipt, false).await?,
    }
    finalize_request_operation(
        &mut tx,
        operation_id,
        player_id,
        "smelt.changed",
        &serde_json::to_value(&receipt)?,
    )
    .await?;
    tx.commit().await?;
    Ok(receipt)
}

async fn held(
    tx: &mut Transaction<'_, Postgres>,
    player_id: Uuid,
    key: &str,
) -> Result<i64, SmeltError> {
    Ok(sqlx::query_scalar(
        "SELECT COALESCE(SUM(quantity), 0)::BIGINT FROM item_stacks \
          WHERE player_id = $1 AND definition_key = $2 AND location = 'ITEM_BAG'",
    )
    .bind(player_id)
    .bind(key)
    .fetch_one(&mut **tx)
    .await?)
}

async fn consume(
    tx: &mut Transaction<'_, Postgres>,
    receipt: &SmeltReceiptV1,
    key: &str,
    quantity: i64,
    mutation_key: &str,
) -> Result<(), SmeltError> {
    apply_stack_consumption_mutation(
        tx,
        &StackConsumptionMutationRequest {
            operation_id: receipt.operation_id,
            player_id: receipt.player_id,
            mutation_key: mutation_key.to_owned(),
            definition_key: key.to_owned(),
            definition_version: 1,
            quantity,
            source: "SMELT".to_owned(),
            provenance: json!({"action": mutation_key}),
        },
    )
    .await?;
    Ok(())
}

async fn start(
    tx: &mut Transaction<'_, Postgres>,
    receipt: &mut SmeltReceiptV1,
    input_key: &str,
    units: i64,
    fuel: SmeltFuelKind,
) -> Result<(), SmeltError> {
    if !(1..=SMELT_MAX_UNITS_PER_JOB).contains(&units) {
        return Err(SmeltError::InvalidQuantity);
    }
    let output_key: String = sqlx::query_scalar(
        "SELECT r.output_content_key FROM active_content_registry a \
           JOIN content_recipes r ON r.policy_version = a.version AND r.recipe_kind = 'SMELT' \
           JOIN content_recipe_inputs i ON i.policy_version = r.policy_version \
            AND i.recipe_key = r.recipe_key WHERE i.content_key = $1 LIMIT 1",
    )
    .bind(input_key)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(SmeltError::NoRecipe)?;
    let (fuel_item, fuel_name) = fuel_key(fuel);
    let preview = preview_single_fuel_smelting(
        units,
        held(tx, receipt.player_id, input_key).await?,
        fuel,
        held(tx, receipt.player_id, fuel_item).await?,
    )?;
    if !preview.confirmable {
        return Err(SmeltError::NoFuel);
    }
    consume(
        tx,
        receipt,
        input_key,
        preview.processable_units,
        "smelt:input",
    )
    .await?;
    consume(
        tx,
        receipt,
        fuel_item,
        preview.fuel_items_to_reserve,
        "smelt:fuel",
    )
    .await?;
    let job_id = OperationId::new().as_uuid();
    sqlx::query(
        "INSERT INTO service_jobs (id, operation_id, player_id, service_kind, policy_version, state) \
         VALUES ($1, $2, $3, $4, 1, 'RUNNING')",
    )
    .bind(job_id)
    .bind(receipt.operation_id)
    .bind(receipt.player_id)
    .bind(SERVICE_KIND)
    .execute(&mut **tx)
    .await?;
    // Modifiers in force now stay with this job.
    let unit_millis =
        crate::events::job_duration(tx, ORDINARY_SMELT_SECONDS_PER_UNIT * 1_000).await?;
    let aexp_bonus = crate::events::activity_xp_gain_bonus(tx, receipt.player_id)
        .await?
        .applied_bp;
    let ready: i64 = sqlx::query_scalar(
        "INSERT INTO smelt_jobs (job_id, input_key, output_key, fuel_kind, fuel_items, units, \
                unit_millis, aexp_bonus_bp) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8) \
         RETURNING CEIL(EXTRACT(EPOCH FROM started_at) + units * unit_millis / 1000.0)::BIGINT",
    )
    .bind(job_id)
    .bind(input_key)
    .bind(&output_key)
    .bind(fuel_name)
    .bind(preview.fuel_items_to_reserve)
    .bind(preview.processable_units)
    .bind(unit_millis)
    .bind(i32::try_from(aexp_bonus).unwrap_or_default())
    .fetch_one(&mut **tx)
    .await?;
    receipt.output_key = output_key;
    receipt.units = preview.processable_units;
    receipt.ready_at_unix = Some(ready);
    Ok(())
}

async fn settle(
    tx: &mut Transaction<'_, Postgres>,
    receipt: &mut SmeltReceiptV1,
    finished: bool,
) -> Result<(), SmeltError> {
    // The player row serializes this player's settlements, so a job cannot settle twice.
    sqlx::query("SELECT 1 FROM players WHERE id = $1 FOR NO KEY UPDATE")
        .bind(receipt.player_id)
        .execute(&mut **tx)
        .await?;
    let job = sqlx::query(
        "SELECT j.id, s.input_key, s.output_key, s.fuel_kind, s.fuel_items, s.units, \
                s.aexp_bonus_bp, \
                FLOOR(EXTRACT(EPOCH FROM (now() - s.started_at)) * 1000 / s.unit_millis)::BIGINT \
                    AS elapsed_units \
           FROM service_jobs j JOIN smelt_jobs s ON s.job_id = j.id \
          WHERE j.player_id = $1 AND j.service_kind = $2 AND j.state = 'RUNNING' \
            AND (s.started_at + make_interval(secs => s.units * s.unit_millis / 1000.0) <= now()) \
                = $3 \
          ORDER BY s.started_at, j.id LIMIT 1 FOR UPDATE OF j",
    )
    .bind(receipt.player_id)
    .bind(SERVICE_KIND)
    .bind(finished)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(SmeltError::NoJob)?;
    let job_id: Uuid = job.try_get("id")?;
    let input_key: String = job.try_get("input_key")?;
    let output_key: String = job.try_get("output_key")?;
    let units: i64 = job.try_get("units")?;
    let fuel = if job.try_get::<String, _>("fuel_kind")? == "COAL" {
        SmeltFuelKind::Coal
    } else {
        SmeltFuelKind::WoodLog
    };
    let completed = if finished {
        units
    } else {
        job.try_get::<i64, _>("elapsed_units")?.clamp(0, units)
    };
    // Rebuild the accepted job exactly: its units and the whole fuel reserved for them.
    let preview = preview_single_fuel_smelting(units, units, fuel, job.try_get("fuel_items")?)?;
    let stopped = stop_smelting(&preview, completed)?;
    receipt.units = completed;
    receipt.returned_raw = stopped.remaining_accepted_units;
    receipt.returned_fuel = stopped.returnable_whole_fuel_items;
    receipt.activity_xp = crate::apply_modifier_bonus(
        smelting_aexp_progress(0, completed, false)?.newly_awarded_activity_xp,
        i64::from(job.try_get::<i32, _>("aexp_bonus_bp")?),
    )?;
    receipt.output_key = output_key.clone();

    if receipt.activity_xp > 0 {
        apply_activity_xp_mutation(
            tx,
            &ActivityXpMutationRequest {
                operation_id: receipt.operation_id,
                player_id: receipt.player_id,
                mutation_key: "smelt:aexp".to_owned(),
                kind: ActivityXpMutationKind::Grant,
                amount: receipt.activity_xp,
                source: "SMELT".to_owned(),
                provenance: json!({"job_id": job_id}),
            },
        )
        .await?;
    }
    // One operation can hold only one pending delivery, so each returned stack gets its own.
    for (item, quantity, role) in [
        (output_key.as_str(), completed, "output"),
        (input_key.as_str(), receipt.returned_raw, "raw"),
        (fuel_key(fuel).0, receipt.returned_fuel, "fuel"),
    ] {
        if quantity == 0 {
            continue;
        }
        let key = format!("smelt:{job_id}:{role}");
        let child = child_operation(tx, receipt.player_id, "SMELT_SETTLEMENT", &key).await?;
        apply_stack_delivery_mutation(
            tx,
            &StackDeliveryMutationRequest {
                operation_id: child,
                player_id: receipt.player_id,
                mutation_key: "smelt:delivery".to_owned(),
                definition_key: item.to_owned(),
                definition_version: 1,
                quantity,
                source: "SMELT".to_owned(),
                provenance: json!({"job_id": job_id}),
            },
        )
        .await?;
        close_child_operation(tx, child, receipt.player_id, "smelt.delivered").await?;
    }
    sqlx::query("UPDATE service_jobs SET state = $2, updated_at = now() WHERE id = $1")
        .bind(job_id)
        .bind(if finished { "COMPLETED" } else { "CANCELLED" })
        .execute(&mut **tx)
        .await?;
    Ok(())
}
