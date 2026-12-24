//! Live +N attempts for ordinary gear (Spec §13, §77.6).
//!
//! One confirmed attempt consumes Money, Activity EXP, reinforcement material and the chosen
//! Protection Orb whether it succeeds or not. It draws success (raised by Sparkling), then the
//! downgrade, then the two things that can stop a downgrade: the Orb first, Stabilize second.
//! Stabilize loses a level only when it is the one that stopped it. The item is never destroyed.
//!
//! PROPOSED: armor's main stat is its Integrity, so `max_durability` follows +N and the current
//! Integrity keeps its percentage; a Rod's main stat is line strength.

use blake3::Hasher;
use graphite_economy::{
    WalletSpendError, WalletSpendRequest, apply_wallet_spend, lock_new_wallet_spend_context,
    spendable_money,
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
use crate::soulbind_state::{raise_soulbind_paid_appraisal, soulbind_paid_appraisal};
use crate::{
    CanonicalEnchant, CanonicalEquipmentAppraisalError, OrdinaryEquipmentEnhancedResolverError,
    ProtectionOrbTier, ResolvedUpgradeLevelTransition, SoulBindPolicyError, UpgradeAexpError,
    UpgradeAttemptCostError, UpgradeLevelStateWriterError, UpgradeOutcomePolicyError,
    UpgradeProbability, compose_canonical_equipment_appraisal, compose_downgrade_after_prevention,
    forge_material_key, lock_owned_ordinary_equipment_enhanced_appraisal, preview_soulbind_top_up,
    preview_sparkling_upgrade_success, preview_stabilize_downgrade_prevention,
    preview_upgrade_attempt_resource_cost, upgrade_aexp, upgrade_base_outcome_policy,
    write_resolved_upgrade_level_transition_to_owned_ordinary_equipment,
};

/// PROPOSED technical ceiling: the last row of the spec's crit table. The chance of a single step
/// there is below one in 10^13, so no player meets it.
pub const MAX_LIVE_UPGRADE_LEVEL: u64 = 50;

/// The Item Bag key of a Protection Orb.
#[must_use]
pub const fn protection_orb_key(tier: ProtectionOrbTier) -> &'static str {
    match tier {
        ProtectionOrbTier::Low => "orb.protection.low",
        ProtectionOrbTier::Medium => "orb.protection.medium",
        ProtectionOrbTier::High => "orb.protection.high",
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UpgradeAttemptAction {
    pub item_id: Uuid,
    /// Both come from the quote; a mismatch returns a fresh quote and charges nothing.
    pub confirmed_target_level: u64,
    pub confirmed_money_cost: i64,
    /// Consumed by the attempt whatever the outcome.
    pub orb: Option<ProtectionOrbTier>,
}

#[derive(Debug, Error)]
pub enum UpgradeAttemptError {
    #[error(
        "target +{target}: {success} success, {downgrade} downgrade on failure. It costs {money} Money, {activity_xp} AEXP and {units} x {material}; confirm with {target} {money}{orb}"
    )]
    Quote {
        target: u64,
        money: i64,
        activity_xp: u64,
        units: u64,
        material: &'static str,
        success: String,
        downgrade: String,
        /// The word that repeats the quoted Orb: without it the attempt would run unprotected.
        orb: &'static str,
    },
    #[error("a failed attempt at this level cannot downgrade the item, so the Orb would be wasted")]
    OrbUseless,
    #[error("only ordinary gear in the Tool Locker can be upgraded")]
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

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum DowngradePrevention {
    ProtectionOrb,
    /// Stabilize also lost one level.
    Stabilize,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct UpgradeAttemptReceiptV1 {
    pub operation_id: Uuid,
    pub player_id: Uuid,
    pub item_id: Uuid,
    pub target_level: u64,
    pub succeeded: bool,
    pub downgraded: bool,
    /// A downgrade came up and this stopped it.
    #[serde(default)]
    pub downgrade_prevented_by: Option<DowngradePrevention>,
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
          FOR UPDATE OF i",
    )
    .bind(item_id)
    .bind(player_id)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(UpgradeAttemptError::ItemUnavailable)?;
    let enhanced = lock_owned_ordinary_equipment_enhanced_appraisal(tx, player_id, item_id).await?;
    let appraisal = enhanced.recraft;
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
    let paid = soulbind_paid_appraisal(tx, item_id, enhanced.enhanced_canonical_appraisal).await?;
    let raised = compose_canonical_equipment_appraisal(
        appraisal.base_appraisal,
        appraisal.creation_roll,
        target,
        enhanced.embedded_enchant_value,
    )?
    .enhanced_canonical_appraisal;
    let top_up = match paid {
        Some(paid) => preview_soulbind_top_up(paid, raised)?.money_charge,
        None => 0,
    };
    let enchant_level = |wanted: CanonicalEnchant| {
        enhanced
            .embedded_enchants
            .iter()
            .find(|state| state.enchant == wanted)
            .map_or(0, |state| state.level)
    };
    let policy = upgrade_base_outcome_policy(target)?;
    let success = preview_sparkling_upgrade_success(
        target,
        u64::from(enchant_level(CanonicalEnchant::Sparkling)),
    )?
    .adjusted_success;
    let stabilize = enchant_level(CanonicalEnchant::Stabilize);
    if action.orb.is_some() && policy.downgrade_if_failure.is_zero() {
        return Err(UpgradeAttemptError::OrbUseless);
    }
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
            success: percent(success),
            downgrade: percent(compose_downgrade_after_prevention(
                policy.downgrade_if_failure,
                action.orb,
                u64::from(stabilize),
            )?),
            orb: match action.orb {
                None => "",
                Some(ProtectionOrbTier::Low) => " low",
                Some(ProtectionOrbTier::Medium) => " medium",
                Some(ProtectionOrbTier::High) => " high",
            },
        });
    }

    if wallet < maximum && spendable_money(tx, player_id).await? < maximum {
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

    if let Some(orb) = action.orb {
        apply_stack_consumption_mutation(
            tx,
            &StackConsumptionMutationRequest {
                operation_id,
                player_id,
                mutation_key: "upgrade:orb".to_owned(),
                definition_key: protection_orb_key(orb).to_owned(),
                definition_version: 1,
                quantity: 1,
                source: "UPGRADE".to_owned(),
                provenance: json!({"item_id": item_id, "target": target}),
            },
        )
        .await?;
    }
    let rng_root: Vec<u8> = sqlx::query_scalar("SELECT rng_root FROM operations WHERE id = $1")
        .bind(operation_id)
        .fetch_one(&mut **tx)
        .await?;
    let succeeded = draw(&rng_root, b"success", success);
    let falls = !succeeded && draw(&rng_root, b"downgrade", policy.downgrade_if_failure);
    let downgrade_prevented_by = if !falls {
        None
    } else if action.orb.is_some_and(|orb| {
        draw_percent(
            &rng_root,
            b"orb",
            u64::from(orb.downgrade_prevention_percent()),
        )
    }) {
        Some(DowngradePrevention::ProtectionOrb)
    } else if draw(
        &rng_root,
        b"stabilize",
        preview_stabilize_downgrade_prevention(u64::from(stabilize)).downgrade_prevention,
    ) {
        spend_enchant_level(tx, item_id, CanonicalEnchant::Stabilize, stabilize).await?;
        Some(DowngradePrevention::Stabilize)
    } else {
        None
    };
    let downgraded = falls && downgrade_prevented_by.is_none();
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
    if succeeded && paid.is_some() {
        raise_soulbind_paid_appraisal(tx, item_id, raised).await?;
    }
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
        downgrade_prevented_by,
        new_level,
        money_spent,
    })
}

/// Takes one level off an embedded enchant, removing it below Level I. The caller holds the item lock.
pub(crate) async fn spend_enchant_level(
    tx: &mut Transaction<'_, Postgres>,
    item_id: Uuid,
    enchant: CanonicalEnchant,
    level: u8,
) -> Result<(), sqlx::Error> {
    let done = if level > 1 {
        sqlx::query(
            "UPDATE item_instance_embedded_enchants SET level = level - 1 \
              WHERE item_instance_id = $1 AND enchant_key = $2 AND level = $3",
        )
    } else {
        sqlx::query(
            "DELETE FROM item_instance_embedded_enchants \
              WHERE item_instance_id = $1 AND enchant_key = $2 AND level = $3",
        )
    }
    .bind(item_id)
    .bind(enchant.persisted_key())
    .bind(i16::from(level))
    .execute(&mut **tx)
    .await?;
    if done.rows_affected() == 1 {
        Ok(())
    } else {
        Err(sqlx::Error::RowNotFound)
    }
}

/// "12.5%", with enough digits for the smallest chances.
fn percent(probability: UpgradeProbability) -> String {
    let value = probability.numerator() as f64 * 100.0 / probability.denominator() as f64;
    if value == 0.0 || value >= 0.01 {
        let text = format!("{value:.2}");
        format!("{}%", text.trim_end_matches('0').trim_end_matches('.'))
    } else {
        format!("{value:.1e}%")
    }
}

fn draw_percent(rng_root: &[u8], domain: &[u8], percent: u64) -> bool {
    draw_fraction(rng_root, domain, u128::from(percent), 100)
}

/// Exact Bernoulli draw: rejection sampling over the operation's RNG root.
fn draw(rng_root: &[u8], domain: &[u8], probability: UpgradeProbability) -> bool {
    draw_fraction(
        rng_root,
        domain,
        probability.numerator(),
        probability.denominator(),
    )
}

fn draw_fraction(rng_root: &[u8], domain: &[u8], numerator: u128, denominator: u128) -> bool {
    let mut hasher = Hasher::new();
    hasher.update(b"graphite:upgrade:outcome:v1");
    hasher.update(domain);
    hasher.update(rng_root);
    let mut stream = hasher.finalize_xof();
    let limit = u128::MAX - u128::MAX % denominator;
    loop {
        let mut bytes = [0_u8; 16];
        stream.fill(&mut bytes);
        let value = u128::from_le_bytes(bytes);
        if value < limit {
            return value % denominator < numerator;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::UpgradeAttemptError;

    #[test]
    fn a_quote_with_an_orb_is_confirmed_with_the_orb() {
        let quote = |orb| {
            UpgradeAttemptError::Quote {
                target: 21,
                money: 500,
                activity_xp: 1,
                units: 1,
                material: "x",
                success: String::new(),
                downgrade: String::new(),
                orb,
            }
            .to_string()
        };
        assert!(quote(" high").ends_with("confirm with 21 500 high"));
        assert!(quote("").ends_with("confirm with 21 500"));
    }
}
