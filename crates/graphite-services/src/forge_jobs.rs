//! Live ordinary Forge (Spec §41): a timed, guaranteed craft of a new +0 ItemInstance.
//!
//! Starting charges Money, Activity EXP and materials atomically and fixes the Creation Roll
//! (uniform over 1..=1,000,000 millionths, derived from the operation RNG root). Claiming delivers
//! every finished job to the Tool Locker exactly once. Cancellation is not offered because no
//! ordinary-Forge cancellation rule is frozen.

use blake3::Hasher;
use graphite_core::OperationId;
use graphite_economy::{WalletSpendError, WalletSpendRequest, apply_wallet_spend};
use graphite_items::{
    StackConsumptionMutationError, StackConsumptionMutationRequest,
    apply_stack_consumption_mutation,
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
};
use crate::{
    EnchantSlotCapacity, EquipmentMaterial, EquipmentSlot, EquipmentTier,
    FreshOrdinaryForgePolicyError, FreshOrdinaryForgePreview, preview_fresh_ordinary_forge,
};

const POLICY_VERSION: i32 = 1;
const SERVICE_KIND: &str = "FORGE";
const CREATION_ROLL_SCALE: u64 = 1_000_000;

#[derive(Debug, Error)]
pub enum ForgeError {
    #[error("that tier and slot cannot be forged")]
    UnsupportedRecipe,
    #[error("confirm by repeating the exact Money cost {required}")]
    ConfirmationMismatch { required: i64 },
    #[error("no finished Forge job to claim")]
    NothingReady,
    #[error("Discord snowflake is outside the signed database range")]
    SnowflakeOutOfRange,
    #[error(transparent)]
    Policy(#[from] FreshOrdinaryForgePolicyError),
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
    #[error("serialization failed: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("database error: {0}")]
    Database(Box<sqlx::Error>),
}

impl From<sqlx::Error> for ForgeError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(Box::new(error))
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ForgeStartReceiptV1 {
    pub operation_id: Uuid,
    pub player_id: Uuid,
    pub job_id: Uuid,
    pub definition_key: String,
    pub money_cost: i64,
    pub activity_xp_cost: i64,
    pub ready_at_unix: i64,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ForgedItemV1 {
    pub item_instance_id: Uuid,
    pub definition_key: String,
    pub creation_roll: i32,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ForgeClaimReceiptV1 {
    pub operation_id: Uuid,
    pub player_id: Uuid,
    pub items: Vec<ForgedItemV1>,
}

/// One forgeable target: cost and duration, output definition and `(item key, quantity)` materials.
#[derive(Clone, Debug)]
pub struct ForgeRecipe {
    pub cost: FreshOrdinaryForgePreview,
    pub definition_key: String,
    pub materials: Vec<(&'static str, i64)>,
}

pub fn forge_recipe(tier: EquipmentTier, slot: EquipmentSlot) -> Result<ForgeRecipe, ForgeError> {
    use EquipmentSlot as S;
    use EquipmentTier as T;
    let recipe = preview_fresh_ordinary_forge(tier, slot)?;
    let tier_name = match tier {
        T::Wood => "wood",
        T::Stone => "stone",
        T::Copper => "copper",
        T::Gold => "gold",
        T::Iron => "iron",
        T::Diamond => "diamond",
        T::Obsidian => "obsidian",
        _ => return Err(ForgeError::UnsupportedRecipe),
    };
    let definition = match slot {
        S::Sword => format!("equipment.sword.{tier_name}"),
        S::Pickaxe => format!("equipment.pickaxe.{tier_name}"),
        S::FishingRod => format!("equipment.rod.{tier_name}"),
        // There is no Wood, Stone or Gold armor.
        _ if matches!(tier, T::Wood | T::Stone | T::Gold) => {
            return Err(ForgeError::UnsupportedRecipe);
        }
        S::Helmet => format!("equipment.armor.{tier_name}.helmet"),
        S::Chestplate => format!("equipment.armor.{tier_name}.chest"),
        S::Leggings => format!("equipment.armor.{tier_name}.legs"),
        S::Boots => format!("equipment.armor.{tier_name}.boots"),
    };
    let primary =
        forge_material_key(recipe.primary_material).ok_or(ForgeError::UnsupportedRecipe)?;
    let mut materials = vec![(primary, recipe.primary_material_units)];
    if recipe.auxiliary_wood_logs > 0 {
        if primary == "resource.wood.log" {
            materials[0].1 += recipe.auxiliary_wood_logs;
        } else {
            materials.push(("resource.wood.log", recipe.auxiliary_wood_logs));
        }
    }
    Ok(ForgeRecipe {
        cost: recipe,
        definition_key: definition,
        materials,
    })
}

/// The stackable item that supplies an ordinary equipment material.
pub fn forge_material_key(material: EquipmentMaterial) -> Option<&'static str> {
    Some(match material {
        EquipmentMaterial::WoodLog => "resource.wood.log",
        EquipmentMaterial::Stone => "resource.stone",
        EquipmentMaterial::CopperIngot => "resource.ingot.copper",
        EquipmentMaterial::GoldIngot => "resource.ingot.gold",
        EquipmentMaterial::IronIngot => "resource.ingot.iron",
        EquipmentMaterial::Diamond => "resource.gem.diamond",
        EquipmentMaterial::Obsidian => "resource.obsidian",
        EquipmentMaterial::NetheriteScrap => "resource.netherite_scrap",
        EquipmentMaterial::GraphiteLayer => "material.graphite_layer",
        _ => return None,
    })
}

fn creation_roll(rng_root: &[u8]) -> i32 {
    let mut hasher = Hasher::new();
    hasher.update(b"graphite:forge:creation-roll:v1");
    hasher.update(rng_root);
    let mut stream = hasher.finalize_xof();
    // Rejection sampling keeps the roll exactly uniform.
    let limit = u64::MAX - u64::MAX % CREATION_ROLL_SCALE;
    loop {
        let mut bytes = [0_u8; 8];
        stream.fill(&mut bytes);
        let value = u64::from_le_bytes(bytes);
        if value < limit {
            return (value % CREATION_ROLL_SCALE) as i32 + 1;
        }
    }
}

fn request_hash(domain: &str, detail: &str) -> [u8; 32] {
    let mut hasher = Hasher::new();
    hasher.update(domain.as_bytes());
    hasher.update(detail.as_bytes());
    *hasher.finalize().as_bytes()
}

pub async fn commit_forge_start_request_v1(
    mut tx: Transaction<'_, Postgres>,
    discord_user_id: u64,
    external_request_key: &str,
    tier: EquipmentTier,
    slot: EquipmentSlot,
    confirmed_money_cost: i64,
) -> Result<ForgeStartReceiptV1, ForgeError> {
    let actor = i64::try_from(discord_user_id).map_err(|_| ForgeError::SnowflakeOutOfRange)?;
    let ForgeRecipe {
        cost: recipe,
        definition_key,
        materials,
    } = forge_recipe(tier, slot)?;
    let (operation_id, player_id) = match lock_request_operation::<ForgeStartReceiptV1>(
        &mut tx,
        actor,
        external_request_key,
        "FORGE_START",
        POLICY_VERSION,
        &request_hash("graphite:forge:start:v1", &definition_key),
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
    if confirmed_money_cost != recipe.money_cost {
        return Err(ForgeError::ConfirmationMismatch {
            required: recipe.money_cost,
        });
    }
    let provenance = json!({"definition_key": definition_key});
    apply_wallet_spend(
        &mut tx,
        &WalletSpendRequest {
            operation_id,
            player_id,
            amount: recipe.money_cost,
            source: "FORGE_START".to_owned(),
            provenance: provenance.clone(),
        },
    )
    .await?;
    if recipe.activity_xp_cost > 0 {
        apply_activity_xp_mutation(
            &mut tx,
            &ActivityXpMutationRequest {
                operation_id,
                player_id,
                mutation_key: "forge:aexp".to_owned(),
                kind: ActivityXpMutationKind::Spend,
                amount: recipe.activity_xp_cost,
                source: "FORGE_START".to_owned(),
                provenance: provenance.clone(),
            },
        )
        .await?;
    }
    for (material, quantity) in materials {
        apply_stack_consumption_mutation(
            &mut tx,
            &StackConsumptionMutationRequest {
                operation_id,
                player_id,
                mutation_key: format!("forge:material:{material}"),
                definition_key: material.to_owned(),
                definition_version: 1,
                quantity,
                source: "FORGE_START".to_owned(),
                provenance: provenance.clone(),
            },
        )
        .await?;
    }
    let rng_root: Vec<u8> = sqlx::query_scalar("SELECT rng_root FROM operations WHERE id = $1")
        .bind(operation_id)
        .fetch_one(&mut *tx)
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
    .execute(&mut *tx)
    .await?;
    let seconds = crate::events::job_duration(&mut tx, recipe.duration_seconds).await?;
    let ready_at_unix: i64 = sqlx::query_scalar(
        "INSERT INTO forge_jobs (job_id, definition_key, definition_version, creation_roll, ready_at) \
         VALUES ($1, $2, 1, $3, now() + make_interval(secs => $4)) \
         RETURNING EXTRACT(EPOCH FROM ready_at)::BIGINT",
    )
    .bind(job_id)
    .bind(&definition_key)
    .bind(creation_roll(&rng_root))
    .bind(seconds as f64)
    .fetch_one(&mut *tx)
    .await?;
    let receipt = ForgeStartReceiptV1 {
        operation_id,
        player_id,
        job_id,
        definition_key,
        money_cost: recipe.money_cost,
        activity_xp_cost: recipe.activity_xp_cost,
        ready_at_unix,
    };
    finalize_request_operation(
        &mut tx,
        operation_id,
        player_id,
        "forge.started",
        &serde_json::to_value(&receipt)?,
    )
    .await?;
    tx.commit().await?;
    Ok(receipt)
}

/// Puts a new +0 piece of ordinary equipment into the Tool Locker. `roll` is in millionths.
pub(crate) async fn issue_equipment(
    tx: &mut Transaction<'_, Postgres>,
    operation_id: Uuid,
    player_id: Uuid,
    definition_key: &str,
    definition_version: i32,
    roll: i64,
) -> Result<Uuid, sqlx::Error> {
    let capacity = EnchantSlotCapacity::native();
    let item_id = OperationId::new().as_uuid();
    let issued = sqlx::query(
        "INSERT INTO item_instances (id, definition_key, definition_version, owner_player_id, \
         created_by_operation_id, location, current_durability, max_durability) \
         SELECT $1, d.key, d.version, $4, $5, 'TOOL_LOCKER', x.durability, x.durability \
           FROM item_definition_versions d \
          CROSS JOIN LATERAL (SELECT (d.data->>'ordinary_durability')::BIGINT AS durability) x \
          WHERE d.key = $2 AND d.version = $3 AND x.durability IS NOT NULL",
    )
    .bind(item_id)
    .bind(definition_key)
    .bind(definition_version)
    .bind(player_id)
    .bind(operation_id)
    .execute(&mut **tx)
    .await?;
    if issued.rows_affected() != 1 {
        return Err(sqlx::Error::RowNotFound);
    }
    // The roll is persisted as a reduced rational.
    sqlx::query(
        "INSERT INTO item_instance_equipment_structural_state (item_instance_id, \
         creation_roll_numerator, creation_roll_denominator, upgrade_level, \
         normal_enchant_slot_capacity, special_enchant_slot_capacity) \
         VALUES ($1, $2::NUMERIC / gcd($2::BIGINT, $3::BIGINT), $3::NUMERIC / gcd($2::BIGINT, $3::BIGINT), 0, $4, $5)",
    )
    .bind(item_id)
    .bind(roll)
    .bind(CREATION_ROLL_SCALE as i64)
    .bind(i16::from(capacity.normal_class))
    .bind(i16::from(capacity.special_universal))
    .execute(&mut **tx)
    .await?;
    Ok(item_id)
}

pub async fn commit_forge_claim_request_v1(
    mut tx: Transaction<'_, Postgres>,
    discord_user_id: u64,
    external_request_key: &str,
) -> Result<ForgeClaimReceiptV1, ForgeError> {
    let actor = i64::try_from(discord_user_id).map_err(|_| ForgeError::SnowflakeOutOfRange)?;
    let (operation_id, player_id) = match lock_request_operation::<ForgeClaimReceiptV1>(
        &mut tx,
        actor,
        external_request_key,
        "FORGE_CLAIM",
        POLICY_VERSION,
        &request_hash("graphite:forge:claim:v1", ""),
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
    // A concurrent claim blocks here, then no longer sees the completed rows.
    let jobs = sqlx::query(
        "SELECT j.id, f.definition_key, f.definition_version, f.creation_roll \
           FROM service_jobs j JOIN forge_jobs f ON f.job_id = j.id \
          WHERE j.player_id = $1 AND j.service_kind = $2 AND j.state = 'RUNNING' AND f.ready_at <= now() \
          ORDER BY j.id FOR UPDATE OF j",
    )
    .bind(player_id)
    .bind(SERVICE_KIND)
    .fetch_all(&mut *tx)
    .await?;
    if jobs.is_empty() {
        return Err(ForgeError::NothingReady);
    }
    let mut items = Vec::with_capacity(jobs.len());
    for job in jobs {
        let job_id: Uuid = job.try_get("id")?;
        let definition_key: String = job.try_get("definition_key")?;
        let roll: i32 = job.try_get("creation_roll")?;
        let item_id = issue_equipment(
            &mut tx,
            operation_id,
            player_id,
            &definition_key,
            job.try_get("definition_version")?,
            i64::from(roll),
        )
        .await?;
        sqlx::query("UPDATE forge_jobs SET item_instance_id = $2 WHERE job_id = $1")
            .bind(job_id)
            .bind(item_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "UPDATE service_jobs SET state = 'COMPLETED', updated_at = now() WHERE id = $1",
        )
        .bind(job_id)
        .execute(&mut *tx)
        .await?;
        items.push(ForgedItemV1 {
            item_instance_id: item_id,
            definition_key,
            creation_roll: roll,
        });
    }
    let receipt = ForgeClaimReceiptV1 {
        operation_id,
        player_id,
        items,
    };
    sqlx::query(
        "INSERT INTO asset_events (id, operation_id, player_id, event_kind, payload) \
         VALUES ($1, $2, $3, 'FORGE_ITEMS_DELIVERED', $4)",
    )
    .bind(OperationId::new().as_uuid())
    .bind(operation_id)
    .bind(player_id)
    .bind(serde_json::to_value(&receipt)?)
    .execute(&mut *tx)
    .await?;
    finalize_request_operation(
        &mut tx,
        operation_id,
        player_id,
        "forge.claimed",
        &serde_json::to_value(&receipt)?,
    )
    .await?;
    tx.commit().await?;
    Ok(receipt)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creation_roll_is_deterministic_in_range_and_spread() {
        let rolls: Vec<i32> = (0..=255_u8)
            .map(|seed| creation_roll(&[seed; 32]))
            .collect();
        assert!(rolls.iter().all(|roll| (1..=1_000_000).contains(roll)));
        assert_eq!(creation_roll(&[7; 32]), rolls[7]);
        let mean = rolls.iter().map(|&roll| i64::from(roll)).sum::<i64>() / 256;
        assert!((400_000..600_000).contains(&mean), "mean {mean}");
    }
}
