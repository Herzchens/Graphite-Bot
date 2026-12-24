//! Live `/combine`: two same-enchant, same-level books become one book a level higher; a Day Walker
//! and a Night Walker book of one level mutate into a Shadow Walker book of that level (Spec §77.14).
//!
//! Extra Activity EXP and one Enchant Catalyst raise the chance. Money, all Activity EXP, the
//! Catalyst and (on failure) books are sunk once the attempt commits, so the player must confirm the
//! exact Money fee first.
//!
//! PROPOSED: `exp` is evaluated in 18-digit fixed point; the 95% cap applies only to attempts that
//! can fail, so a boost that cannot help is refused rather than wasted; the Shadow Walker II mutation,
//! whose failure row contradicts itself, destroys one book like Level I.

use blake3::Hasher;
use graphite_core::{CanonicalEnchant, DomainRng, OperationId, RngError, RootSeed};
use graphite_economy::{
    WalletSpendError, WalletSpendRequest, apply_wallet_spend, lock_new_wallet_spend_context,
};
use graphite_items::{
    StackConsumptionMutationError, StackConsumptionMutationRequest,
    apply_stack_consumption_mutation,
};
use graphite_progression::{
    ActivityXpError, ActivityXpMutationKind, ActivityXpMutationRequest, apply_activity_xp_mutation,
    lock_activity_xp_settlement_context,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{Postgres, Transaction};
use thiserror::Error;
use uuid::Uuid;

use crate::request_operation::{
    RequestOperationError, RequestResolution, finalize_request_operation, lock_request_operation,
};
use crate::{
    ENCHANT_COMBINE_ABSOLUTE_SUCCESS_CAP_BPS, ENCHANT_COMBINE_CATALYST_MULTIPLIER_BPS,
    ENCHANT_COMBINE_MULTIPLIER_CAP_BPS, EnchantCombineBasePolicyError,
    EnchantCombineFailureConsumption, ShadowWalkerMutationFailurePolicy,
    ShadowWalkerMutationPolicyError, canonical_enchant_max_resulting_level,
    shadow_walker_mutation_base_policy, standard_enchant_combine_base_policy,
};

pub const ENCHANT_CATALYST_KEY: &str = "orb.enchant_catalyst";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EnchantCombineAction {
    pub first_book_id: Uuid,
    pub second_book_id: Uuid,
    /// Comes from the quote; a mismatch returns a fresh quote and charges nothing.
    pub confirmed_money: i64,
    /// On top of the base Activity EXP fee, at most eight times that fee.
    pub extra_activity_exp: i64,
    pub catalyst: bool,
}

#[derive(Debug, Error)]
pub enum EnchantCombineError {
    #[error("both books must be distinct, unprotected books in your Item Bag")]
    BookUnavailable,
    #[error("the books must carry the same enchant at the same level")]
    Mismatch,
    #[error("this enchant cannot be combined past its current level")]
    AtCeiling,
    #[error(
        "this attempt costs {money} Money and {activity_exp} Activity EXP with {success_percent:.2}% success; repeat with the Money fee to confirm"
    )]
    ConfirmationRequired {
        money: i64,
        activity_exp: i64,
        success_percent: f64,
    },
    #[error("extra Activity EXP must be between 0 and {0} for these books")]
    ExtraActivityExp(i64),
    #[error("this attempt is already as likely as it can get; a boost would be wasted")]
    BoostUseless,
    #[error(transparent)]
    Mutation(#[from] ShadowWalkerMutationPolicyError),
    #[error(transparent)]
    Catalyst(#[from] StackConsumptionMutationError),
    #[error(transparent)]
    Policy(#[from] EnchantCombineBasePolicyError),
    #[error(transparent)]
    Wallet(#[from] WalletSpendError),
    #[error(transparent)]
    ActivityXp(#[from] ActivityXpError),
    #[error(transparent)]
    Rng(#[from] RngError),
    #[error("stored operation RNG root is invalid")]
    InvalidStoredRngRoot,
    #[error("Discord snowflake is outside the signed database range")]
    SnowflakeOutOfRange,
    #[error(transparent)]
    Operation(#[from] RequestOperationError),
    #[error("serialization failed: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("database error: {0}")]
    Database(Box<sqlx::Error>),
}

impl From<sqlx::Error> for EnchantCombineError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(Box::new(error))
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct EnchantCombineReceiptV1 {
    pub operation_id: Uuid,
    pub player_id: Uuid,
    pub enchant_key: String,
    pub target_level: u8,
    pub money_fee: i64,
    pub activity_exp_fee: i64,
    /// The new book on success.
    pub result_book_id: Option<Uuid>,
    pub destroyed_book_ids: Vec<Uuid>,
}

/// What two books can become, before boosts.
struct Attempt {
    output: CanonicalEnchant,
    output_level: u8,
    base_success_ppm: u32,
    money_fee: i64,
    activity_exp_fee: i64,
    extra_activity_exp_cap: i64,
    failure_consumption: EnchantCombineFailureConsumption,
}

impl Attempt {
    fn resolve(
        first: CanonicalEnchant,
        second: CanonicalEnchant,
        level: u8,
    ) -> Result<Self, EnchantCombineError> {
        use CanonicalEnchant as E;
        if matches!(
            (first, second),
            (E::DayWalker, E::NightWalker) | (E::NightWalker, E::DayWalker)
        ) {
            let policy = shadow_walker_mutation_base_policy(level)?;
            return Ok(Self {
                output: policy.output,
                output_level: policy.output_level,
                base_success_ppm: u32::from(policy.base_success_basis_points) * 100,
                money_fee: policy.money_fee,
                activity_exp_fee: policy.activity_exp_fee,
                extra_activity_exp_cap: policy.extra_aexp_ui_cap,
                failure_consumption: match policy.failure_policy {
                    ShadowWalkerMutationFailurePolicy::Defined(rule) => rule,
                    ShadowWalkerMutationFailurePolicy::UndefinedForLevelII => {
                        EnchantCombineFailureConsumption::DestroyOneUniform
                    }
                },
            });
        }
        if first != second {
            return Err(EnchantCombineError::Mismatch);
        }
        let target_level = level.checked_add(1).ok_or(EnchantCombineError::AtCeiling)?;
        // Master II is upgrade-only from Master I.
        if first == E::Master || target_level > canonical_enchant_max_resulting_level(first) {
            return Err(EnchantCombineError::AtCeiling);
        }
        let policy = standard_enchant_combine_base_policy(target_level)?;
        Ok(Self {
            output: first,
            output_level: target_level,
            base_success_ppm: u32::from(policy.base_success_basis_points) * 100,
            money_fee: policy.money_fee,
            activity_exp_fee: policy.activity_exp_fee,
            extra_activity_exp_cap: policy.extra_aexp_ui_cap,
            failure_consumption: policy.failure_consumption,
        })
    }
}

/// `min(95%, base x min(1.80, AEXPBoost x CatalystBoost))` in parts per million, rounded half up.
fn boosted_success_ppm(
    attempt: &Attempt,
    extra_activity_exp: i64,
    catalyst: bool,
) -> Result<u32, EnchantCombineError> {
    if !(0..=attempt.extra_activity_exp_cap).contains(&extra_activity_exp) {
        return Err(EnchantCombineError::ExtraActivityExp(
            attempt.extra_activity_exp_cap,
        ));
    }
    if extra_activity_exp == 0 && !catalyst {
        return Ok(attempt.base_success_ppm);
    }
    let cap = u32::from(ENCHANT_COMBINE_ABSOLUTE_SUCCESS_CAP_BPS) * 100;
    if attempt.base_success_ppm >= cap {
        return Err(EnchantCombineError::BoostUseless);
    }
    let extra = u128::try_from(extra_activity_exp).expect("checked non-negative");
    let fee = u128::try_from(attempt.activity_exp_fee.max(1)).expect("positive fee");
    let gain = FIXED_ONE - exp_neg(extra * FIXED_ONE / (2 * fee));
    let mut multiplier = FIXED_ONE + gain * 3 / 10;
    if catalyst {
        multiplier = multiplier * u128::from(ENCHANT_COMBINE_CATALYST_MULTIPLIER_BPS) / 10_000;
    }
    let multiplier =
        multiplier.min(FIXED_ONE * u128::from(ENCHANT_COMBINE_MULTIPLIER_CAP_BPS) / 10_000);
    let ppm = (u128::from(attempt.base_success_ppm) * multiplier + FIXED_ONE / 2) / FIXED_ONE;
    Ok(u32::try_from(ppm).unwrap_or(cap).min(cap))
}

const FIXED_ONE: u128 = 1_000_000_000_000_000_000;

/// `exp(-x)` for a fixed-point `x`, identical on every platform: a Taylor series on `x / 16`, squared
/// four times.
fn exp_neg(x: u128) -> u128 {
    let reduced = x / 16;
    if reduced >= FIXED_ONE {
        return 0;
    }
    let (mut positive, mut negative) = (FIXED_ONE, 0);
    let mut term = FIXED_ONE;
    for n in 1..=20 {
        term = term * reduced / FIXED_ONE / n;
        if n % 2 == 1 {
            negative += term;
        } else {
            positive += term;
        }
    }
    let mut result = positive - negative;
    for _ in 0..4 {
        result = result * result / FIXED_ONE;
    }
    result
}

pub async fn commit_enchant_combine_request_v1(
    mut tx: Transaction<'_, Postgres>,
    discord_user_id: u64,
    external_request_key: &str,
    action: EnchantCombineAction,
) -> Result<EnchantCombineReceiptV1, EnchantCombineError> {
    let EnchantCombineAction {
        first_book_id,
        second_book_id,
        confirmed_money,
        extra_activity_exp,
        catalyst,
    } = action;
    let actor =
        i64::try_from(discord_user_id).map_err(|_| EnchantCombineError::SnowflakeOutOfRange)?;
    let mut hasher = Hasher::new();
    hasher.update(b"graphite:enchant-combine:v1");
    hasher.update(first_book_id.as_bytes());
    hasher.update(second_book_id.as_bytes());
    hasher.update(&confirmed_money.to_le_bytes());
    if extra_activity_exp != 0 || catalyst {
        hasher.update(&extra_activity_exp.to_le_bytes());
        hasher.update(&[u8::from(catalyst)]);
    }
    let (operation_id, player_id) = match lock_request_operation::<EnchantCombineReceiptV1>(
        &mut tx,
        actor,
        external_request_key,
        "ENCHANT_COMBINE",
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
    if first_book_id == second_book_id {
        return Err(EnchantCombineError::BookUnavailable);
    }
    // Lock order: operation -> balance -> progression -> items.
    lock_new_wallet_spend_context(&mut tx, operation_id, player_id).await?;
    lock_activity_xp_settlement_context(&mut tx, operation_id, player_id).await?;
    let books: Vec<(Uuid, String, i16)> = sqlx::query_as(
        "SELECT i.id, k.enchant_key, k.level FROM item_instances i \
           JOIN item_instance_finished_enchant_books k ON k.item_instance_id = i.id \
          WHERE i.id IN ($1, $2) AND i.owner_player_id = $3 AND i.location = 'ITEM_BAG' \
            AND NOT i.is_favorite AND NOT i.is_protected \
          ORDER BY i.id FOR UPDATE OF i",
    )
    .bind(first_book_id)
    .bind(second_book_id)
    .bind(player_id)
    .fetch_all(&mut *tx)
    .await?;
    let [(_, enchant_key, level), (_, other_key, other_level)] = books.as_slice() else {
        return Err(EnchantCombineError::BookUnavailable);
    };
    let level = u8::try_from(*level).map_err(|_| EnchantCombineError::BookUnavailable)?;
    if i16::from(level) != *other_level {
        return Err(EnchantCombineError::Mismatch);
    }
    let read = |key: &str| {
        CanonicalEnchant::from_persisted_key(key).ok_or(EnchantCombineError::BookUnavailable)
    };
    let attempt = Attempt::resolve(read(enchant_key)?, read(other_key)?, level)?;
    let success_ppm = boosted_success_ppm(&attempt, extra_activity_exp, catalyst)?;
    let activity_exp_fee = attempt.activity_exp_fee + extra_activity_exp;
    if confirmed_money != attempt.money_fee {
        return Err(EnchantCombineError::ConfirmationRequired {
            money: attempt.money_fee,
            activity_exp: activity_exp_fee,
            success_percent: f64::from(success_ppm) / 10_000.0,
        });
    }
    let enchant_key = attempt.output.persisted_key();
    let target_level = attempt.output_level;
    let provenance = json!({
        "enchant": enchant_key, "target_level": target_level,
        "extra_activity_exp": extra_activity_exp, "catalyst": catalyst,
    });
    apply_wallet_spend(
        &mut tx,
        &WalletSpendRequest {
            operation_id,
            player_id,
            amount: attempt.money_fee,
            source: "ENCHANT_COMBINE".to_owned(),
            provenance: provenance.clone(),
        },
    )
    .await?;
    apply_activity_xp_mutation(
        &mut tx,
        &ActivityXpMutationRequest {
            operation_id,
            player_id,
            mutation_key: "enchant-combine:aexp".to_owned(),
            kind: ActivityXpMutationKind::Spend,
            amount: activity_exp_fee,
            source: "ENCHANT_COMBINE".to_owned(),
            provenance: provenance.clone(),
        },
    )
    .await?;
    if catalyst {
        apply_stack_consumption_mutation(
            &mut tx,
            &StackConsumptionMutationRequest {
                operation_id,
                player_id,
                mutation_key: "enchant-combine:catalyst".to_owned(),
                definition_key: ENCHANT_CATALYST_KEY.to_owned(),
                definition_version: 1,
                quantity: 1,
                source: "ENCHANT_COMBINE".to_owned(),
                provenance,
            },
        )
        .await?;
    }

    let root: Vec<u8> = sqlx::query_scalar("SELECT rng_root FROM operations WHERE id = $1")
        .bind(operation_id)
        .fetch_one(&mut *tx)
        .await?;
    let root = RootSeed::from_bytes(
        root.try_into()
            .map_err(|_| EnchantCombineError::InvalidStoredRngRoot)?,
    );
    let sample = |domain: &str, bound: u64| {
        DomainRng::derive(root, OperationId::from_uuid(operation_id), domain)
            .sample_uniform_below(bound)
    };
    let succeeded = sample("enchant.combine.v1.success", 1_000_000)? < u64::from(success_ppm);
    let inputs = [books[0].0, books[1].0];
    let destroyed = if succeeded {
        inputs.to_vec()
    } else {
        let both = match attempt.failure_consumption {
            EnchantCombineFailureConsumption::WeightedOneOrBoth {
                destroy_both_basis_points,
                ..
            } => {
                sample("enchant.combine.v1.failure_count", 10_000)?
                    < u64::from(destroy_both_basis_points)
            }
            _ => false,
        };
        if both {
            inputs.to_vec()
        } else {
            let index = usize::from(sample("enchant.combine.v1.failure_book", 2)? == 1);
            vec![inputs[index]]
        }
    };

    let result_book_id = if succeeded {
        let id = Uuid::now_v7();
        // The result is as restricted as the more restricted input.
        sqlx::query(
            "INSERT INTO item_instances (id, definition_key, definition_version, owner_player_id, \
             created_by_operation_id, location, is_account_bound, is_tradeable, is_sellable, \
             is_discardable, is_enchantable, is_upgradeable, is_unbreakable, is_repairable) \
             SELECT $1, min(definition_key), min(definition_version), $2, $3, 'ITEM_BAG', \
                    bool_or(is_account_bound), bool_and(is_tradeable), bool_and(is_sellable), \
                    bool_and(is_discardable), FALSE, FALSE, FALSE, FALSE \
               FROM item_instances WHERE id IN ($4, $5)",
        )
        .bind(id)
        .bind(player_id)
        .bind(operation_id)
        .bind(inputs[0])
        .bind(inputs[1])
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO item_instance_finished_enchant_books (item_instance_id, enchant_key, level) \
             VALUES ($1, $2, $3)",
        )
        .bind(id)
        .bind(enchant_key)
        .bind(i16::from(target_level))
        .execute(&mut *tx)
        .await?;
        Some(id)
    } else {
        None
    };
    for book in &destroyed {
        sqlx::query("UPDATE item_instances SET location = 'DESTROYED' WHERE id = $1")
            .bind(book)
            .execute(&mut *tx)
            .await?;
    }

    let receipt = EnchantCombineReceiptV1 {
        operation_id,
        player_id,
        enchant_key: enchant_key.to_owned(),
        target_level,
        money_fee: attempt.money_fee,
        activity_exp_fee,
        result_book_id,
        destroyed_book_ids: destroyed,
    };
    sqlx::query(
        "INSERT INTO asset_events (id, operation_id, player_id, event_kind, payload) \
         VALUES ($1, $2, $3, 'ENCHANT_BOOKS_COMBINED', $4)",
    )
    .bind(OperationId::new().as_uuid())
    .bind(operation_id)
    .bind(player_id)
    .bind(json!(&receipt))
    .execute(&mut *tx)
    .await?;
    finalize_request_operation(
        &mut tx,
        operation_id,
        player_id,
        "enchant.combined",
        &serde_json::to_value(&receipt)?,
    )
    .await?;
    tx.commit().await?;
    Ok(receipt)
}

#[cfg(test)]
mod tests {
    use super::*;
    use CanonicalEnchant as E;

    #[test]
    fn the_fixed_point_exponential_matches_the_real_one() {
        for step in 0..=80_u32 {
            let x = f64::from(step) / 20.0;
            let fixed = exp_neg(u128::from(step) * FIXED_ONE / 20) as f64 / FIXED_ONE as f64;
            assert!((fixed - (-x).exp()).abs() < 1e-12, "{x}: {fixed}");
        }
        assert_eq!(exp_neg(FIXED_ONE * 16), 0);
    }

    #[test]
    fn boosts_follow_the_formula_and_both_caps() {
        let ten = Attempt::resolve(E::Efficiency, E::Efficiency, 9).unwrap();
        let ppm = |extra, catalyst| boosted_success_ppm(&ten, extra, catalyst).unwrap();
        assert_eq!(ppm(0, false), 120_000);
        assert_eq!(ppm(0, true), 162_000);
        // 8F extra: 1 + 0.3 x (1 - e^-4) = 1.29450531.
        assert_eq!(ppm(200_000, false), 155_341);
        // 1.29450531 x 1.35 = 1.74758 stays under the 1.80 cap.
        assert_eq!(ppm(200_000, true), 209_710);
        assert!(matches!(
            boosted_success_ppm(&ten, 200_001, false),
            Err(EnchantCombineError::ExtraActivityExp(200_000))
        ));
        let five = Attempt::resolve(E::Efficiency, E::Efficiency, 4).unwrap();
        assert_eq!(boosted_success_ppm(&five, 0, true).unwrap(), 950_000);
        for level in [1, 2] {
            let sure = Attempt::resolve(E::Efficiency, E::Efficiency, level).unwrap();
            assert!(matches!(
                boosted_success_ppm(&sure, 0, true),
                Err(EnchantCombineError::BoostUseless)
            ));
        }
    }

    #[test]
    fn walkers_mutate_at_their_own_level_and_nothing_else_mixes() {
        let two = Attempt::resolve(E::NightWalker, E::DayWalker, 2).unwrap();
        assert_eq!(
            (two.output, two.output_level, two.base_success_ppm),
            (E::ShadowWalker, 2, 250_000)
        );
        assert_eq!(
            two.failure_consumption,
            EnchantCombineFailureConsumption::DestroyOneUniform
        );
        assert!(matches!(
            Attempt::resolve(E::DayWalker, E::Sharpness, 2),
            Err(EnchantCombineError::Mismatch)
        ));
        assert!(matches!(
            Attempt::resolve(E::Master, E::Master, 1),
            Err(EnchantCombineError::AtCeiling)
        ));
    }
}
