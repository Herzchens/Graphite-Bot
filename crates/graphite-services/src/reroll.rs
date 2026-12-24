//! `/reroll`: a blacksmith consumes the item's Carving I to draw a new Creation Roll (Spec equipment
//! §9, §16).
//!
//! PROPOSED, since the spec fixes only what Carving and Empowering are for:
//! - the fee is 3% of the item's enhanced appraisal, rounded up, at least 100 Money;
//! - the new roll replaces the old one even when it is worse;
//! - Empowering tilts the draw: a roll `q` has weight `1 + 0.2 x level x q`, so a Perfect roll weighs
//!   three times a worst roll at Level X and is never guaranteed.

use blake3::Hasher;
use graphite_core::{CanonicalEnchant, DomainRng, OperationId, RngError, RootSeed};
use graphite_economy::{
    WalletSpendError, WalletSpendRequest, apply_wallet_spend, lock_new_wallet_spend_context,
    spendable_money,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{Postgres, Transaction};
use thiserror::Error;
use uuid::Uuid;

use crate::percentage_fee::checked_ceil_percentage;
use crate::request_operation::{
    RequestOperationError, RequestResolution, finalize_request_operation, lock_request_operation,
    operation_seed,
};
use crate::soulbind_state::{raise_soulbind_paid_appraisal, soulbind_paid_appraisal};
use crate::upgrade_attempt::spend_enchant_level;
use crate::{
    CanonicalEquipmentAppraisalError, CreationRoll, OrdinaryEquipmentEnhancedResolverError,
    SoulBindPolicyError, compose_canonical_equipment_appraisal,
    lock_owned_ordinary_equipment_enhanced_appraisal, preview_soulbind_top_up,
};

const FEE_PERCENT: u8 = 3;
const MINIMUM_FEE: i64 = 100;
const ROLL_SCALE: u64 = 1_000_000;

#[derive(Debug, Error)]
pub enum RerollError {
    #[error("that gear is not in your Tool Locker or equipped, or it has no Carving enchant")]
    ItemUnavailable,
    #[error(
        "rerolling costs up to {money} Money and uses up Carving; the current roll is {roll_percent:.2}% and the new one may be worse. Confirm with {money}"
    )]
    Quote { money: i64, roll_percent: f64 },
    #[error("you need {needed} Money in your Wallet")]
    InsufficientMoney { needed: i64 },
    #[error("arithmetic overflow")]
    Overflow,
    #[error(transparent)]
    Appraisal(#[from] OrdinaryEquipmentEnhancedResolverError),
    #[error(transparent)]
    Composition(#[from] CanonicalEquipmentAppraisalError),
    #[error(transparent)]
    SoulBind(#[from] SoulBindPolicyError),
    #[error(transparent)]
    Wallet(#[from] WalletSpendError),
    #[error(transparent)]
    Rng(#[from] RngError),
    #[error("Discord snowflake is outside the signed database range")]
    SnowflakeOutOfRange,
    #[error(transparent)]
    Operation(#[from] RequestOperationError),
    #[error("serialization failed: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("database error: {0}")]
    Database(Box<sqlx::Error>),
}

impl From<sqlx::Error> for RerollError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(Box::new(error))
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RerollReceiptV1 {
    pub operation_id: Uuid,
    pub player_id: Uuid,
    pub item_id: Uuid,
    /// Creation Rolls in millionths.
    pub old_roll: u32,
    pub new_roll: u32,
    pub money_spent: i64,
}

pub async fn commit_reroll_request_v1(
    mut tx: Transaction<'_, Postgres>,
    discord_user_id: u64,
    external_request_key: &str,
    item_id: Uuid,
    confirmed_money: i64,
) -> Result<RerollReceiptV1, RerollError> {
    let actor = i64::try_from(discord_user_id).map_err(|_| RerollError::SnowflakeOutOfRange)?;
    let mut hasher = Hasher::new();
    hasher.update(b"graphite:reroll:v1");
    hasher.update(item_id.as_bytes());
    hasher.update(&confirmed_money.to_le_bytes());
    let (operation_id, player_id) = match lock_request_operation::<RerollReceiptV1>(
        &mut tx,
        actor,
        external_request_key,
        "STAT_REROLL",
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
    // Lock order: operation -> balance -> player -> items.
    lock_new_wallet_spend_context(&mut tx, operation_id, player_id).await?;
    sqlx::query("SELECT 1 FROM players WHERE id = $1 FOR NO KEY UPDATE")
        .bind(player_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "SELECT 1 FROM item_instances i \
           JOIN item_instance_embedded_enchants e ON e.item_instance_id = i.id AND e.enchant_key = $3 \
          WHERE i.id = $1 AND i.owner_player_id = $2 AND i.location IN ('TOOL_LOCKER', 'EQUIPPED') \
          FOR UPDATE OF i, e",
    )
    .bind(item_id)
    .bind(player_id)
    .bind(CanonicalEnchant::Carving.persisted_key())
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(RerollError::ItemUnavailable)?;
    let before =
        lock_owned_ordinary_equipment_enhanced_appraisal(&mut tx, player_id, item_id).await?;
    let level = |wanted: CanonicalEnchant| {
        before
            .embedded_enchants
            .iter()
            .find(|state| state.enchant == wanted)
            .map_or(0, |state| state.level)
    };
    let carving = level(CanonicalEnchant::Carving);
    let empowering = level(CanonicalEnchant::Empowering);
    let fee = checked_ceil_percentage(before.enhanced_canonical_appraisal, FEE_PERCENT)
        .ok_or(RerollError::Overflow)?
        .max(MINIMUM_FEE);
    // A SoulBound item owes the top-up on what it actually gains; the player confirms the most it can
    // be, so a lucky roll is never undone for lack of Money.
    let paid =
        soulbind_paid_appraisal(&mut tx, item_id, before.enhanced_canonical_appraisal).await?;
    let most = if let Some(paid) = paid {
        let perfect = compose_canonical_equipment_appraisal(
            before.recraft.base_appraisal,
            CreationRoll::ONE,
            before.recraft.upgrade_level,
            before.embedded_enchant_value,
        )?
        .enhanced_canonical_appraisal;
        preview_soulbind_top_up(paid, perfect)?.money_charge
    } else {
        0
    };
    let maximum = fee.checked_add(most).ok_or(RerollError::Overflow)?;
    let old = before.recraft.creation_roll;
    let old_roll =
        u128::from(old.numerator()) * u128::from(ROLL_SCALE) / u128::from(old.denominator());
    let old_roll = u32::try_from(old_roll).map_err(|_| RerollError::Overflow)?;
    if confirmed_money != maximum {
        return Err(RerollError::Quote {
            money: maximum,
            roll_percent: f64::from(old_roll) / 10_000.0,
        });
    }
    let wallet: i64 = sqlx::query_scalar("SELECT wallet FROM player_balances WHERE player_id = $1")
        .bind(player_id)
        .fetch_one(&mut *tx)
        .await?;
    if wallet < maximum && spendable_money(&mut tx, player_id).await? < maximum {
        return Err(RerollError::InsufficientMoney { needed: maximum });
    }

    let mut rng = DomainRng::derive(
        RootSeed::from_bytes(operation_seed(&mut tx, operation_id).await?),
        OperationId::from_uuid(operation_id),
        "equipment.reroll.v1",
    );
    let new_roll = tilted_roll(empowering, |bound| rng.sample_uniform_below(bound))?;
    let stored = CreationRoll::new(new_roll, ROLL_SCALE).map_err(|_| RerollError::Overflow)?;
    // The Creation Roll is immutable for every other writer; this names the one item whose roll may
    // change, until this transaction ends (migration 0090).
    sqlx::query("SELECT set_config('graphite.reroll_item', $1::TEXT, TRUE)")
        .bind(item_id.to_string())
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "UPDATE item_instance_equipment_structural_state \
            SET creation_roll_numerator = $2, creation_roll_denominator = $3 \
          WHERE item_instance_id = $1",
    )
    .bind(item_id)
    .bind(i64::try_from(stored.numerator()).map_err(|_| RerollError::Overflow)?)
    .bind(i64::try_from(stored.denominator()).map_err(|_| RerollError::Overflow)?)
    .execute(&mut *tx)
    .await?;
    spend_enchant_level(&mut tx, item_id, CanonicalEnchant::Carving, carving).await?;
    let mut money_spent = fee;
    if let Some(paid) = paid {
        let after = lock_owned_ordinary_equipment_enhanced_appraisal(&mut tx, player_id, item_id)
            .await?
            .enhanced_canonical_appraisal;
        money_spent += preview_soulbind_top_up(paid, after)?.money_charge;
        raise_soulbind_paid_appraisal(&mut tx, item_id, after).await?;
    }
    apply_wallet_spend(
        &mut tx,
        &WalletSpendRequest {
            operation_id,
            player_id,
            amount: money_spent,
            source: "STAT_REROLL".to_owned(),
            provenance: json!({"item_id": item_id, "fee": fee}),
        },
    )
    .await?;
    let receipt = RerollReceiptV1 {
        operation_id,
        player_id,
        item_id,
        old_roll,
        new_roll: u32::try_from(new_roll).map_err(|_| RerollError::Overflow)?,
        money_spent,
    };
    finalize_request_operation(
        &mut tx,
        operation_id,
        player_id,
        "equipment.rerolled",
        &serde_json::to_value(&receipt)?,
    )
    .await?;
    tx.commit().await?;
    Ok(receipt)
}

/// A Creation Roll in millionths, 1..=1,000,000, drawn by rejection so the tilt is exact.
fn tilted_roll<E>(empowering: u8, mut below: impl FnMut(u64) -> Result<u64, E>) -> Result<u64, E> {
    let tilt = 2 * u64::from(empowering.min(10));
    loop {
        let roll = below(ROLL_SCALE)? + 1;
        if tilt == 0 || below((10 + tilt) * ROLL_SCALE)? < 10 * ROLL_SCALE + tilt * roll {
            return Ok(roll);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empowering_tilts_the_roll_without_guaranteeing_it() {
        let mean = |level| {
            let mut rng = DomainRng::derive(
                RootSeed::from_bytes([7; 32]),
                OperationId::from_uuid(Uuid::from_u128(1)),
                "test",
            );
            let rolls: Vec<u64> = (0..40_000)
                .map(|_| tilted_roll(level, |bound| rng.sample_uniform_below(bound)).unwrap())
                .collect();
            assert!(rolls.iter().all(|roll| (1..=ROLL_SCALE).contains(roll)));
            assert!(rolls.iter().any(|roll| *roll < ROLL_SCALE / 10));
            rolls.iter().sum::<u64>() as f64 / rolls.len() as f64 / ROLL_SCALE as f64
        };
        // Means of the densities 1 and (1 + 2q) / 2.
        assert!((mean(0) - 0.5).abs() < 0.01);
        assert!((mean(10) - 7.0 / 12.0).abs() < 0.01);
    }
}
