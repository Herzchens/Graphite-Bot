//! Live +N attempts for ordinary Swords and Pickaxes (Spec §13, §77.6).
//!
//! One confirmed attempt consumes Money, Activity EXP and reinforcement material whether it succeeds
//! or not, draws success and then downgrade from the operation RNG root, and never destroys the item.
//! Protection Orb has no acquisition source and enchanted gear is not accepted, so neither Orbs,
//! Sparkling nor Stabilize are composed.

use blake3::Hasher;
use graphite_economy::{
    WalletSpendError, WalletSpendRequest, apply_wallet_spend, lock_new_wallet_spend_context,
};
use graphite_items::{
    StackConsumptionMutationError, StackConsumptionMutationRequest,
    apply_stack_consumption_mutation,
};
use graphite_progression::{
    ActivityXpError, ActivityXpMutationKind, ActivityXpMutationRequest, apply_activity_xp_mutation,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{Postgres, Transaction};
use thiserror::Error;
use uuid::Uuid;

use crate::request_operation::{
    RequestOperationError, RequestResolution, finalize_request_operation, lock_request_operation,
};
use crate::soulbind_state::is_soulbound;
use crate::{
    CanonicalEquipmentAppraisalError, EquipmentSlot, OrdinaryEquipmentEnhancedResolverError,
    ResolvedUpgradeLevelTransition, SoulBindPolicyError, UpgradeAexpError, UpgradeAttemptCostError,
    UpgradeLevelStateWriterError, UpgradeOutcomePolicyError, UpgradeProbability,
    compose_canonical_equipment_appraisal, forge_material_key,
    lock_owned_ordinary_equipment_enhanced_appraisal, preview_soulbind_top_up,
    preview_upgrade_attempt_resource_cost, upgrade_aexp, upgrade_base_outcome_policy,
    write_resolved_upgrade_level_transition_to_owned_ordinary_equipment,
};

/// PROPOSED live ceiling: the spec's crit table is only self-consistent through +20.
pub const MAX_LIVE_UPGRADE_LEVEL: u64 = 20;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UpgradeAttemptAction {
    pub item_id: Uuid,
    /// Both come from the quote; a mismatch returns a fresh quote and charges nothing.
    pub confirmed_target_level: u64,
    pub confirmed_money_cost: i64,
}

#[derive(Debug, Error)]
pub enum UpgradeAttemptError {
    #[error(
        "target +{target} costs {money} Money, {activity_xp} AEXP and {units} x {material}; confirm with {target} {money}"
    )]
    Quote {
        target: u64,
        money: i64,
        activity_xp: u64,
        units: u64,
        material: &'static str,
    },
    #[error(
        "only an ordinary Sword or Pickaxe with supported enchants in the Tool Locker can be upgraded"
    )]
    ItemUnavailable,
    #[error("you need {needed} Money in your Wallet")]
    InsufficientMoney { needed: i64 },
    #[error(transparent)]
    SoulBind(#[from] SoulBindPolicyError),
    #[error(transparent)]
    Composition(#[from] CanonicalEquipmentAppraisalError),
    #[error("+{MAX_LIVE_UPGRADE_LEVEL} is the current upgrade ceiling")]
    AtCeiling,
    #[error("Discord snowflake is outside the signed database range")]
    SnowflakeOutOfRange,
    #[error(transparent)]
    Operation(#[from] RequestOperationError),
    #[error(transparent)]
    Appraisal(#[from] OrdinaryEquipmentEnhancedResolverError),
    #[error(transparent)]
    Cost(#[from] UpgradeAttemptCostError),
    #[error(transparent)]
    Aexp(#[from] UpgradeAexpError),
    #[error(transparent)]
    Outcome(#[from] UpgradeOutcomePolicyError),
    #[error(transparent)]
    Writer(#[from] UpgradeLevelStateWriterError),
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

impl From<sqlx::Error> for UpgradeAttemptError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(Box::new(error))
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct UpgradeAttemptReceiptV1 {
    pub operation_id: Uuid,
    pub player_id: Uuid,
    pub item_id: Uuid,
    pub target_level: u64,
    pub succeeded: bool,
    pub downgraded: bool,
    pub new_level: u64,
    pub money_spent: i64,
}

pub async fn commit_upgrade_attempt_request_v1(
    mut tx: Transaction<'_, Postgres>,
    discord_user_id: u64,
    external_request_key: &str,
    action: UpgradeAttemptAction,
) -> Result<UpgradeAttemptReceiptV1, UpgradeAttemptError> {
    let actor =
        i64::try_from(discord_user_id).map_err(|_| UpgradeAttemptError::SnowflakeOutOfRange)?;
    let mut hasher = Hasher::new();
    hasher.update(b"graphite:upgrade:v1");
    hasher.update(format!("{action:?}").as_bytes());
    let (operation_id, player_id) = match lock_request_operation::<UpgradeAttemptReceiptV1>(
        &mut tx,
        actor,
        external_request_key,
        "UPGRADE",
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
    let receipt = attempt(&mut tx, operation_id, player_id, action).await?;
    finalize_request_operation(
        &mut tx,
        operation_id,
        player_id,
        "upgrade.attempted",
        &serde_json::to_value(&receipt)?,
    )
    .await?;
    tx.commit().await?;
    Ok(receipt)
}

async fn attempt(
    tx: &mut Transaction<'_, Postgres>,
    operation_id: Uuid,
    player_id: Uuid,
    action: UpgradeAttemptAction,
) -> Result<UpgradeAttemptReceiptV1, UpgradeAttemptError> {
    // Lock order: operation -> balance -> progression -> items.
    lock_new_wallet_spend_context(tx, operation_id, player_id).await?;
    sqlx::query("SELECT 1 FROM player_progression WHERE player_id = $1 FOR UPDATE")
        .bind(player_id)
        .execute(&mut **tx)
        .await?;
    let item_id = action.item_id;
    sqlx::query(
        "SELECT 1 FROM item_instances i \
          WHERE i.id = $1 AND i.owner_player_id = $2 AND i.location = 'TOOL_LOCKER' \
            AND NOT i.is_starter \
            AND NOT EXISTS (SELECT 1 FROM item_instance_embedded_enchants e \
                             WHERE e.item_instance_id = i.id \
                               AND e.enchant_key NOT IN ('SHARPNESS', 'EFFICIENCY', 'FORTUNE', 'SMELT', 'UNBREAKING')) \
          FOR UPDATE OF i",
    )
    .bind(item_id)
    .bind(player_id)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(UpgradeAttemptError::ItemUnavailable)?;
    let enhanced = lock_owned_ordinary_equipment_enhanced_appraisal(tx, player_id, item_id).await?;
    let appraisal = enhanced.recraft;
    // Only tiers and slots whose +N stats Mining composes.
    if !matches!(
        appraisal.slot,
        EquipmentSlot::Sword | EquipmentSlot::Pickaxe
    ) {
        return Err(UpgradeAttemptError::ItemUnavailable);
    }
    let current = appraisal.upgrade_level;
    if current >= MAX_LIVE_UPGRADE_LEVEL {
        return Err(UpgradeAttemptError::AtCeiling);
    }
    let target = current + 1;
    let cost = preview_upgrade_attempt_resource_cost(appraisal.tier, appraisal.slot, None, target)?;
    let xp = upgrade_aexp(u32::try_from(target).map_err(|_| UpgradeAttemptError::AtCeiling)?)?
        .activity_xp;
    let material = forge_material_key(cost.reinforcement_material)
        .ok_or(UpgradeAttemptError::ItemUnavailable)?;
    // A SoulBound item owes the top-up only if the attempt succeeds, but the player must confirm and
    // be able to pay the maximum, so success can never be rolled back for lack of Money.
    let top_up = if is_soulbound(tx, item_id).await? {
        let raised = compose_canonical_equipment_appraisal(
            appraisal.base_appraisal,
            appraisal.creation_roll,
            target,
            enhanced.embedded_enchant_value,
        )?;
        preview_soulbind_top_up(
            enhanced.enhanced_canonical_appraisal,
            raised.enhanced_canonical_appraisal,
        )?
        .money_charge
    } else {
        0
    };
    let maximum = cost
        .money_cost
        .checked_add(top_up)
        .ok_or(UpgradeAttemptError::AtCeiling)?;
    let wallet: i64 = sqlx::query_scalar("SELECT wallet FROM player_balances WHERE player_id = $1")
        .bind(player_id)
        .fetch_one(&mut **tx)
        .await?;
    if action.confirmed_target_level != target || action.confirmed_money_cost != maximum {
        return Err(UpgradeAttemptError::Quote {
            target,
            money: maximum,
            activity_xp: xp,
            units: cost.reinforcement_units,
            material,
        });
    }

    if wallet < maximum {
        return Err(UpgradeAttemptError::InsufficientMoney { needed: maximum });
    }
    let provenance = json!({"item_id": item_id, "target": target});
    apply_activity_xp_mutation(
        tx,
        &ActivityXpMutationRequest {
            operation_id,
            player_id,
            mutation_key: "upgrade:aexp".to_owned(),
            kind: ActivityXpMutationKind::Spend,
            amount: i64::try_from(xp).map_err(|_| UpgradeAttemptError::AtCeiling)?,
            source: "UPGRADE".to_owned(),
            provenance: provenance.clone(),
        },
    )
    .await?;
    apply_stack_consumption_mutation(
        tx,
        &StackConsumptionMutationRequest {
            operation_id,
            player_id,
            mutation_key: "upgrade:material".to_owned(),
            definition_key: material.to_owned(),
            definition_version: 1,
            quantity: i64::try_from(cost.reinforcement_units)
                .map_err(|_| UpgradeAttemptError::AtCeiling)?,
            source: "UPGRADE".to_owned(),
            provenance,
        },
    )
    .await?;

    let rng_root: Vec<u8> = sqlx::query_scalar("SELECT rng_root FROM operations WHERE id = $1")
        .bind(operation_id)
        .fetch_one(&mut **tx)
        .await?;
    let policy = upgrade_base_outcome_policy(target)?;
    let succeeded = draw(&rng_root, b"success", policy.success);
    let downgraded = !succeeded && draw(&rng_root, b"downgrade", policy.downgrade_if_failure);
    let transition = if succeeded {
        Some(ResolvedUpgradeLevelTransition::AdvanceOne)
    } else if downgraded {
        Some(ResolvedUpgradeLevelTransition::DowngradeOne)
    } else {
        None
    };
    let new_level = match transition {
        Some(transition) => {
            write_resolved_upgrade_level_transition_to_owned_ordinary_equipment(
                tx, player_id, item_id, current, transition,
            )
            .await?
            .new_upgrade_level
        }
        None => current,
    };
    let money_spent = cost.money_cost + if succeeded { top_up } else { 0 };
    if money_spent > 0 {
        apply_wallet_spend(
            tx,
            &WalletSpendRequest {
                operation_id,
                player_id,
                amount: money_spent,
                source: "UPGRADE".to_owned(),
                provenance: json!({"item_id": item_id, "target": target, "top_up": top_up}),
            },
        )
        .await?;
    }
    Ok(UpgradeAttemptReceiptV1 {
        operation_id,
        player_id,
        item_id,
        target_level: target,
        succeeded,
        downgraded,
        new_level,
        money_spent,
    })
}

/// Exact Bernoulli draw: rejection sampling over the operation's RNG root.
fn draw(rng_root: &[u8], domain: &[u8], probability: UpgradeProbability) -> bool {
    let mut hasher = Hasher::new();
    hasher.update(b"graphite:upgrade:outcome:v1");
    hasher.update(domain);
    hasher.update(rng_root);
    let mut stream = hasher.finalize_xof();
    let denominator = probability.denominator();
    let limit = u128::MAX - u128::MAX % denominator;
    loop {
        let mut bytes = [0_u8; 16];
        stream.fill(&mut bytes);
        let value = u128::from_le_bytes(bytes);
        if value < limit {
            return value % denominator < probability.numerator();
        }
    }
}
