//! Live `/combine`: two same-enchant, same-level books become one book a level higher, using the
//! frozen base table. Extra Activity EXP and Enchant Catalyst boosts and the Day/Night mutation are
//! not composed.
//!
//! Money, Activity EXP and (on failure) books are sunk once the attempt commits, so the player must
//! confirm the exact Money fee first.

use blake3::Hasher;
use graphite_core::{CanonicalEnchant, DomainRng, OperationId, RngError, RootSeed};
use graphite_economy::{
    WalletSpendError, WalletSpendRequest, apply_wallet_spend, lock_new_wallet_spend_context,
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
    EnchantCombineBasePolicyError, EnchantCombineFailureConsumption,
    canonical_enchant_max_resulting_level, standard_enchant_combine_base_policy,
};

#[derive(Debug, Error)]
pub enum EnchantCombineError {
    #[error("both books must be distinct, unprotected books in your Item Bag")]
    BookUnavailable,
    #[error("the books must carry the same enchant at the same level")]
    Mismatch,
    #[error("this enchant cannot be combined past its current level")]
    AtCeiling,
    #[error(
        "this attempt costs {money} Money and {activity_exp} Activity EXP with {success_percent}% success; repeat with the Money fee to confirm"
    )]
    ConfirmationRequired {
        money: i64,
        activity_exp: i64,
        success_percent: u16,
    },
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

pub async fn commit_enchant_combine_request_v1(
    mut tx: Transaction<'_, Postgres>,
    discord_user_id: u64,
    external_request_key: &str,
    first_book_id: Uuid,
    second_book_id: Uuid,
    confirmed_money: i64,
) -> Result<EnchantCombineReceiptV1, EnchantCombineError> {
    let actor =
        i64::try_from(discord_user_id).map_err(|_| EnchantCombineError::SnowflakeOutOfRange)?;
    let mut hasher = Hasher::new();
    hasher.update(b"graphite:enchant-combine:v1");
    hasher.update(first_book_id.as_bytes());
    hasher.update(second_book_id.as_bytes());
    hasher.update(&confirmed_money.to_le_bytes());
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
    if enchant_key != other_key || level != other_level {
        return Err(EnchantCombineError::Mismatch);
    }
    let enchant = CanonicalEnchant::from_persisted_key(enchant_key)
        .ok_or(EnchantCombineError::BookUnavailable)?;
    let target_level = u8::try_from(*level)
        .ok()
        .and_then(|level| level.checked_add(1))
        .ok_or(EnchantCombineError::AtCeiling)?;
    // Master II is upgrade-only from Master I.
    if enchant == CanonicalEnchant::Master
        || target_level > canonical_enchant_max_resulting_level(enchant)
    {
        return Err(EnchantCombineError::AtCeiling);
    }
    let policy = standard_enchant_combine_base_policy(target_level)?;
    if confirmed_money != policy.money_fee {
        return Err(EnchantCombineError::ConfirmationRequired {
            money: policy.money_fee,
            activity_exp: policy.activity_exp_fee,
            success_percent: policy.base_success_basis_points / 100,
        });
    }
    let provenance = json!({"enchant": enchant_key, "target_level": target_level});
    apply_wallet_spend(
        &mut tx,
        &WalletSpendRequest {
            operation_id,
            player_id,
            amount: policy.money_fee,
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
            amount: policy.activity_exp_fee,
            source: "ENCHANT_COMBINE".to_owned(),
            provenance,
        },
    )
    .await?;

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
    let succeeded =
        sample("enchant.combine.v1.success", 10_000)? < u64::from(policy.base_success_basis_points);
    let inputs = [books[0].0, books[1].0];
    let destroyed = if succeeded {
        inputs.to_vec()
    } else {
        let both = match policy.failure_consumption {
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
        enchant_key: enchant_key.clone(),
        target_level,
        money_fee: policy.money_fee,
        activity_exp_fee: policy.activity_exp_fee,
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
