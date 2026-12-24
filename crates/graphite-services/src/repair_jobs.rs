//! Live Repair (Spec §40): a timed full repair of one owned, unequipped ordinary item.
//!
//! The item leaves the Tool Locker for the job. Claiming restores full durability; cancelling returns
//! the item unchanged with 80% of the materials and no Money or Activity EXP. The spec fixes costs
//! and refunds but no duration, so the duration is PROPOSED: the tier's Forge time scaled by the
//! missing durability fraction, at least one minute.

use blake3::Hasher;
use graphite_core::{CanonicalEnchant, DomainRng, OperationId, RngError, RootSeed};
use graphite_economy::{
    WalletSpendError, WalletSpendRequest, apply_wallet_spend, lock_new_wallet_spend_context,
};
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
    RequestOperationError, RequestResolution, finalize_request_operation, lock_request_operation,
    operation_seed,
};
use crate::{
    GrindingPolicyError, MOSAIC_DRAW_SCALE_PPM, MosaicPolicyError,
    OrdinaryEquipmentRecraftResolverError, REPAIR_TIME_REDUCTION_BUCKET_CAP_BPS, RepairMathError,
    forge_material_key, grinding_repair_modifier, lock_owned_ordinary_equipment_recraft_appraisal,
    mosaic_refund_policy, preview_fresh_ordinary_forge, preview_full_repair, repair_cancel_refund,
    resolve_mosaic_refund_units,
};

const POLICY_VERSION: i32 = 1;
const SERVICE_KIND: &str = "REPAIR";
const MINIMUM_SECONDS: i64 = 60;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RepairAction {
    /// `confirmed_money_cost` must equal the current quote, otherwise the quote is returned as an error.
    Start {
        item_id: Uuid,
        confirmed_money_cost: i64,
    },
    Claim,
    Cancel {
        item_id: Uuid,
    },
}

#[derive(Debug, Error)]
pub enum RepairError {
    #[error(
        "repair costs {money} Money, {activity_xp} AEXP and {units} x {material}; confirm with {money}"
    )]
    Quote {
        money: i64,
        activity_xp: i64,
        units: i64,
        material: &'static str,
    },
    #[error(
        "unequip the item into the Tool Locker first; only gear that wears down can be repaired"
    )]
    ItemUnavailable,
    #[error("no finished repair to claim")]
    NothingReady,
    #[error("that item has no running repair")]
    NoSuchJob,
    #[error("Discord snowflake is outside the signed database range")]
    SnowflakeOutOfRange,
    #[error(transparent)]
    Appraisal(#[from] OrdinaryEquipmentRecraftResolverError),
    #[error(transparent)]
    Math(#[from] RepairMathError),
    #[error(transparent)]
    Grinding(#[from] GrindingPolicyError),
    #[error(transparent)]
    Mosaic(#[from] MosaicPolicyError),
    #[error(transparent)]
    Rng(#[from] RngError),
    #[error(transparent)]
    Operation(#[from] RequestOperationError),
    #[error(transparent)]
    Events(#[from] crate::events::EventError),
    #[error(transparent)]
    Wallet(#[from] WalletSpendError),
    #[error(transparent)]
    ActivityXp(#[from] ActivityXpError),
    #[error(transparent)]
    Material(#[from] StackConsumptionMutationError),
    #[error(transparent)]
    Refund(#[from] StackDeliveryMutationError),
    #[error("serialization failed: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("database error: {0}")]
    Database(Box<sqlx::Error>),
}

impl From<sqlx::Error> for RepairError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(Box::new(error))
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RepairReceiptV1 {
    pub operation_id: Uuid,
    pub player_id: Uuid,
    /// Items started, claimed or cancelled.
    pub item_ids: Vec<Uuid>,
    /// Set when a repair was started.
    pub ready_at_unix: Option<i64>,
    /// Materials returned by a cancellation, or by Mosaic on a claim.
    pub refunded_units: i64,
}

pub async fn commit_repair_request_v1(
    mut tx: Transaction<'_, Postgres>,
    discord_user_id: u64,
    external_request_key: &str,
    action: RepairAction,
) -> Result<RepairReceiptV1, RepairError> {
    let actor = i64::try_from(discord_user_id).map_err(|_| RepairError::SnowflakeOutOfRange)?;
    let mut hasher = Hasher::new();
    hasher.update(b"graphite:repair:v1");
    match action {
        RepairAction::Start { item_id, .. } => hasher.update(b"start").update(item_id.as_bytes()),
        RepairAction::Claim => hasher.update(b"claim"),
        RepairAction::Cancel { item_id } => hasher.update(b"cancel").update(item_id.as_bytes()),
    };
    let (operation_id, player_id) = match lock_request_operation::<RepairReceiptV1>(
        &mut tx,
        actor,
        external_request_key,
        "REPAIR",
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
    let mut receipt = RepairReceiptV1 {
        operation_id,
        player_id,
        item_ids: Vec::new(),
        ready_at_unix: None,
        refunded_units: 0,
    };
    match action {
        RepairAction::Start {
            item_id,
            confirmed_money_cost,
        } => {
            receipt.ready_at_unix = Some(
                start(
                    &mut tx,
                    operation_id,
                    player_id,
                    item_id,
                    confirmed_money_cost,
                )
                .await?,
            );
            receipt.item_ids.push(item_id);
        }
        RepairAction::Claim => {
            (receipt.item_ids, receipt.refunded_units) =
                claim(&mut tx, operation_id, player_id).await?;
        }
        RepairAction::Cancel { item_id } => {
            receipt.refunded_units = cancel(&mut tx, operation_id, player_id, item_id).await?;
            receipt.item_ids.push(item_id);
        }
    }
    finalize_request_operation(
        &mut tx,
        operation_id,
        player_id,
        "repair.changed",
        &serde_json::to_value(&receipt)?,
    )
    .await?;
    tx.commit().await?;
    Ok(receipt)
}

async fn start(
    tx: &mut Transaction<'_, Postgres>,
    operation_id: Uuid,
    player_id: Uuid,
    item_id: Uuid,
    confirmed_money_cost: i64,
) -> Result<i64, RepairError> {
    // Lock order: operation -> balance -> progression -> items.
    lock_new_wallet_spend_context(tx, operation_id, player_id).await?;
    sqlx::query("SELECT 1 FROM player_progression WHERE player_id = $1 FOR UPDATE")
        .bind(player_id)
        .execute(&mut **tx)
        .await?;
    let item = sqlx::query(
        "SELECT current_durability, max_durability, is_starter FROM item_instances \
          WHERE id = $1 AND owner_player_id = $2 AND location = 'TOOL_LOCKER' \
            AND is_repairable FOR UPDATE",
    )
    .bind(item_id)
    .bind(player_id)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(RepairError::ItemUnavailable)?;
    let (Some(current), Some(maximum)) = (
        item.try_get::<Option<i64>, _>("current_durability")?,
        item.try_get::<Option<i64>, _>("max_durability")?,
    ) else {
        return Err(RepairError::ItemUnavailable);
    };
    let quote = if item.try_get("is_starter")? {
        starter_armor_quote(current, maximum)?
    } else {
        ordinary_quote(tx, player_id, item_id, current, maximum).await?
    };
    let material = quote.material;
    if confirmed_money_cost != quote.money {
        return Err(RepairError::Quote {
            money: quote.money,
            activity_xp: quote.activity_xp,
            units: quote.units,
            material,
        });
    }
    let seconds = quote.seconds;
    let grinding = enchant_level(tx, item_id, CanonicalEnchant::Grinding).await?;
    // Rebirth shortens repairs by up to 10% (Spec §50); the job keeps what it had when it started.
    let rebirths: i64 = sqlx::query_scalar("SELECT rebirth_count FROM players WHERE id = $1")
        .bind(player_id)
        .fetch_one(&mut **tx)
        .await?;
    let reduction = graphite_progression::rebirth_repair_reduction_ppm(
        u64::try_from(rebirths).unwrap_or_default(),
    )
    .unwrap_or_default();
    let reduction = (reduction + grinding_ppm(grinding)?)
        .min(i64::from(REPAIR_TIME_REDUCTION_BUCKET_CAP_BPS) * 100);
    let seconds = (seconds * (1_000_000 - reduction) + 999_999) / 1_000_000;
    // A job-speed event in force now stays with this job.
    let seconds = crate::events::job_duration(tx, seconds).await?;
    let provenance = json!({"item_id": item_id});
    apply_wallet_spend(
        tx,
        &WalletSpendRequest {
            operation_id,
            player_id,
            amount: quote.money,
            source: "REPAIR".to_owned(),
            provenance: provenance.clone(),
        },
    )
    .await?;
    if quote.activity_xp > 0 {
        apply_activity_xp_mutation(
            tx,
            &ActivityXpMutationRequest {
                operation_id,
                player_id,
                mutation_key: "repair:aexp".to_owned(),
                kind: ActivityXpMutationKind::Spend,
                amount: quote.activity_xp,
                source: "REPAIR".to_owned(),
                provenance: provenance.clone(),
            },
        )
        .await?;
    }
    apply_stack_consumption_mutation(
        tx,
        &StackConsumptionMutationRequest {
            operation_id,
            player_id,
            mutation_key: "repair:material".to_owned(),
            definition_key: material.to_owned(),
            definition_version: 1,
            quantity: quote.units,
            source: "REPAIR".to_owned(),
            provenance,
        },
    )
    .await?;
    sqlx::query("UPDATE item_instances SET location = 'JOB_RESERVATION' WHERE id = $1")
        .bind(item_id)
        .execute(&mut **tx)
        .await?;
    let job_id = OperationId::new().as_uuid();
    sqlx::query(
        "INSERT INTO service_jobs (id, operation_id, player_id, service_kind, policy_version, state) \
         VALUES ($1, $2, $3, $4, $5, 'RUNNING')",
    )
    .bind(job_id)
    .bind(operation_id)
    .bind(player_id)
    .bind(SERVICE_KIND)
    .bind(POLICY_VERSION)
    .execute(&mut **tx)
    .await?;
    Ok(sqlx::query_scalar(
        "INSERT INTO repair_jobs (job_id, item_instance_id, material_key, material_units, ready_at) \
         VALUES ($1, $2, $3, $4, now() + make_interval(secs => $5)) \
         RETURNING EXTRACT(EPOCH FROM ready_at)::BIGINT",
    )
    .bind(job_id)
    .bind(item_id)
    .bind(material)
    .bind(quote.units)
    .bind(seconds as f64)
    .fetch_one(&mut **tx)
    .await?)
}

async fn enchant_level(
    tx: &mut Transaction<'_, Postgres>,
    item_id: Uuid,
    enchant: CanonicalEnchant,
) -> Result<u8, sqlx::Error> {
    let level: Option<i16> = sqlx::query_scalar(
        "SELECT level FROM item_instance_embedded_enchants \
          WHERE item_instance_id = $1 AND enchant_key = $2",
    )
    .bind(item_id)
    .bind(enchant.persisted_key())
    .fetch_optional(&mut **tx)
    .await?;
    Ok(level
        .and_then(|level| u8::try_from(level).ok())
        .unwrap_or(0))
}

/// Material and time saved by Grinding; none at level 0.
fn grinding_ppm(level: u8) -> Result<i64, GrindingPolicyError> {
    if level == 0 {
        return Ok(0);
    }
    Ok(i64::from(grinding_repair_modifier(level)?.material_reduction_basis_points) * 100)
}

struct RepairQuote {
    money: i64,
    activity_xp: i64,
    units: i64,
    material: &'static str,
    seconds: i64,
}

async fn ordinary_quote(
    tx: &mut Transaction<'_, Postgres>,
    player_id: Uuid,
    item_id: Uuid,
    current: i64,
    maximum: i64,
) -> Result<RepairQuote, RepairError> {
    let appraisal = lock_owned_ordinary_equipment_recraft_appraisal(tx, player_id, item_id).await?;
    let preview = preview_full_repair(
        appraisal.tier,
        appraisal.slot,
        current,
        maximum,
        appraisal.recraft_appraisal,
    )?;
    // PROPOSED: promoted tiers have no fresh recipe and reuse Obsidian's duration basis.
    let duration_tier = match appraisal.tier {
        crate::EquipmentTier::Netherite | crate::EquipmentTier::Graphite => {
            crate::EquipmentTier::Obsidian
        }
        tier => tier,
    };
    let forge_seconds = preview_fresh_ordinary_forge(duration_tier, crate::EquipmentSlot::Sword)
        .map_err(|_| RepairError::ItemUnavailable)?
        .duration_seconds;
    let seconds =
        ((forge_seconds * preview.missing_durability + maximum - 1) / maximum).max(MINIMUM_SECONDS);
    // Grinding saves material but never Money. PROPOSED: rounded up, so at least one unit is used.
    let grinding = grinding_ppm(enchant_level(tx, item_id, CanonicalEnchant::Grinding).await?)?;
    Ok(RepairQuote {
        money: preview.money_cost,
        activity_xp: preview.activity_xp_cost,
        units: (preview.material_units * (1_000_000 - grinding) + 999_999) / 1_000_000,
        material: forge_material_key(preview.material).ok_or(RepairError::ItemUnavailable)?,
        seconds,
    })
}

/// Starter Leather armor has no appraisal to price a repair from. PROPOSED: one Leather per missing
/// Integrity point plus the 100 Money minimum, so a new player can always mend it.
fn starter_armor_quote(current: i64, maximum: i64) -> Result<RepairQuote, RepairError> {
    if current >= maximum {
        return Err(RepairMathError::NoMissingDurability.into());
    }
    Ok(RepairQuote {
        money: 100,
        activity_xp: 0,
        units: maximum - current,
        material: "resource.leather",
        seconds: MINIMUM_SECONDS,
    })
}

async fn claim(
    tx: &mut Transaction<'_, Postgres>,
    operation_id: Uuid,
    player_id: Uuid,
) -> Result<(Vec<Uuid>, i64), RepairError> {
    // A concurrent claim or cancel blocks here, then no longer sees the finished rows.
    let jobs: Vec<(Uuid, Uuid, Uuid, String, i64)> = sqlx::query_as(
        "SELECT j.id, j.operation_id, r.item_instance_id, r.material_key, r.material_units \
           FROM service_jobs j JOIN repair_jobs r ON r.job_id = j.id \
          WHERE j.player_id = $1 AND j.service_kind = $2 AND j.state = 'RUNNING' AND r.ready_at <= now() \
          ORDER BY j.id FOR UPDATE OF j",
    )
    .bind(player_id)
    .bind(SERVICE_KIND)
    .fetch_all(&mut **tx)
    .await?;
    if jobs.is_empty() {
        return Err(RepairError::NothingReady);
    }
    let mut items = Vec::with_capacity(jobs.len());
    let mut refunded = 0;
    for (job_id, start_operation_id, item_id, material, units) in jobs {
        // The refund was fixed when the repair started, so claiming again cannot reroll it.
        let mosaic = enchant_level(tx, item_id, CanonicalEnchant::Mosaic).await?;
        let refund = mosaic_refund(tx, start_operation_id, mosaic, units).await?;
        if refund > 0 {
            apply_stack_delivery_mutation(
                tx,
                &StackDeliveryMutationRequest {
                    operation_id,
                    player_id,
                    mutation_key: format!("repair:mosaic:{job_id}"),
                    definition_key: material,
                    definition_version: 1,
                    quantity: refund,
                    source: "MOSAIC".to_owned(),
                    provenance: json!({"item_id": item_id, "units": units}),
                },
            )
            .await?;
            refunded += refund;
        }
        sqlx::query(
            "UPDATE item_instances SET location = 'TOOL_LOCKER', current_durability = max_durability, \
             is_broken = FALSE WHERE id = $1 AND location = 'JOB_RESERVATION'",
        )
        .bind(item_id)
        .execute(&mut **tx)
        .await?;
        close_job(tx, job_id, "COMPLETED").await?;
        items.push(item_id);
    }
    Ok((items, refunded))
}

/// Units Mosaic gives back: each one independently, drawn from the seed of the repair's own start.
async fn mosaic_refund(
    tx: &mut Transaction<'_, Postgres>,
    start_operation_id: Uuid,
    level: u8,
    units: i64,
) -> Result<i64, RepairError> {
    if level == 0 {
        return Ok(0);
    }
    let policy = mosaic_refund_policy(level)?;
    let mut rng = DomainRng::derive(
        RootSeed::from_bytes(operation_seed(tx, start_operation_id).await?),
        OperationId::from_uuid(start_operation_id),
        "repair.mosaic.v1",
    );
    let mut draws = Vec::new();
    for _ in 0..units {
        let draw = rng.sample_uniform_below(u64::from(MOSAIC_DRAW_SCALE_PPM))?;
        draws.push(u32::try_from(draw).unwrap_or(MOSAIC_DRAW_SCALE_PPM));
    }
    let refunded = resolve_mosaic_refund_units(policy, &draws)?;
    Ok(i64::try_from(refunded).unwrap_or(units))
}

async fn cancel(
    tx: &mut Transaction<'_, Postgres>,
    operation_id: Uuid,
    player_id: Uuid,
    item_id: Uuid,
) -> Result<i64, RepairError> {
    let job: Option<(Uuid, String, i64)> = sqlx::query_as(
        "SELECT j.id, r.material_key, r.material_units FROM service_jobs j \
           JOIN repair_jobs r ON r.job_id = j.id \
          WHERE j.player_id = $1 AND j.service_kind = $2 AND j.state = 'RUNNING' \
            AND r.item_instance_id = $3 FOR UPDATE OF j",
    )
    .bind(player_id)
    .bind(SERVICE_KIND)
    .bind(item_id)
    .fetch_optional(&mut **tx)
    .await?;
    let (job_id, material, units) = job.ok_or(RepairError::NoSuchJob)?;
    let refund = repair_cancel_refund(units)?.material_units;
    if refund > 0 {
        apply_stack_delivery_mutation(
            tx,
            &StackDeliveryMutationRequest {
                operation_id,
                player_id,
                mutation_key: "repair:refund".to_owned(),
                definition_key: material,
                definition_version: 1,
                quantity: refund,
                source: "REPAIR_CANCEL".to_owned(),
                provenance: json!({"item_id": item_id}),
            },
        )
        .await?;
    }
    sqlx::query("UPDATE item_instances SET location = 'TOOL_LOCKER' WHERE id = $1 AND location = 'JOB_RESERVATION'")
        .bind(item_id)
        .execute(&mut **tx)
        .await?;
    close_job(tx, job_id, "CANCELLED").await?;
    Ok(refund)
}

async fn close_job(
    tx: &mut Transaction<'_, Postgres>,
    job_id: Uuid,
    state: &str,
) -> Result<(), RepairError> {
    sqlx::query("UPDATE service_jobs SET state = $2, updated_at = now() WHERE id = $1")
        .bind(job_id)
        .bind(state)
        .execute(&mut **tx)
        .await?;
    Ok(())
}
