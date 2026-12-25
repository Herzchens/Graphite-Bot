//! `/enchant remove`: the paid NPC service that takes one enchant off a piece of gear, optionally
//! trying to save it into a Blank Enchant Book (Spec §42).
//!
//! PROPOSED: the fee is 20% of the enchant's canonical book appraisal, which already scales with its
//! class and level, and a recovery succeeds half of the time. Every embedded enchant is removable.
//! Several enchants are removed one request at a time.

use blake3::Hasher;
use graphite_core::{DomainRng, OperationId, RngError, RootSeed};
use graphite_economy::{
    WalletSpendError, WalletSpendRequest, apply_wallet_spend, lock_new_wallet_spend_context,
};
use graphite_items::{
    StackConsumptionMutationError, StackConsumptionMutationRequest,
    apply_stack_consumption_mutation,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{Postgres, Transaction};
use thiserror::Error;
use uuid::Uuid;

use crate::fishing_book_delivery::issue_finished_book;
use crate::request_operation::{
    RequestOperationError, RequestResolution, finalize_request_operation, lock_request_operation,
    operation_seed,
};
use crate::shop_buy::BLANK_ENCHANT_BOOK_KEY;
use crate::{
    CanonicalEnchant, EnchantAppraisalError, EnchantRecoveryTerminalOutcome, EnchantRemovalMode,
    EnchantRemovalPolicyError, EnchantRemovalStateWriterError, FishingDirectBookDeliveryError,
    canonical_book_appraisal, enchant_catalog_policy,
    removal_terminal_policy_after_removability_check,
    write_exact_enchant_removal_after_removability_check,
};

const OPERATION_KIND: &str = "ENCHANT_REMOVE";
const FEE_PERCENT: i64 = 20;
const RECOVERY_PERCENT: u64 = 50;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct EnchantRemovalReceiptV1 {
    pub operation_id: Uuid,
    pub player_id: Uuid,
    pub item_id: Uuid,
    pub enchant_key: String,
    pub level: u8,
    pub money_fee: i64,
    pub used_blank_book: bool,
    pub recovered_book_id: Option<Uuid>,
}

#[derive(Debug, Error)]
pub enum EnchantRemovalError {
    #[error("that gear is not in your Tool Locker or equipped, or it has no such enchant")]
    NotFound,
    #[error(
        "removing {} {level} costs {money} Money; add `confirm {money}`",
        crate::spaced(enchant)
    )]
    Quote {
        enchant: CanonicalEnchant,
        level: u8,
        money: i64,
    },
    #[error("Discord snowflake is outside the signed database range")]
    SnowflakeOutOfRange,
    #[error(transparent)]
    Operation(#[from] RequestOperationError),
    #[error(transparent)]
    Appraisal(#[from] EnchantAppraisalError),
    #[error(transparent)]
    Policy(#[from] EnchantRemovalPolicyError),
    #[error(transparent)]
    Remove(#[from] EnchantRemovalStateWriterError),
    #[error(transparent)]
    Money(#[from] WalletSpendError),
    #[error("you need a Blank Enchant Book: {0}")]
    BlankBook(#[from] StackConsumptionMutationError),
    #[error(transparent)]
    Book(#[from] FishingDirectBookDeliveryError),
    #[error(transparent)]
    Rng(#[from] RngError),
    #[error("serialization failed: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("database error: {0}")]
    Database(Box<sqlx::Error>),
}

impl From<sqlx::Error> for EnchantRemovalError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(Box::new(error))
    }
}

/// The NPC fee for taking one enchant off, whether or not a Blank Book is used.
pub fn enchant_removal_fee(
    enchant: CanonicalEnchant,
    level: u8,
) -> Result<i64, EnchantAppraisalError> {
    let class = enchant_catalog_policy(enchant).appraisal_class;
    Ok(canonical_book_appraisal(class, level)?.value * FEE_PERCENT / 100)
}

pub async fn commit_enchant_removal_request_v1(
    mut tx: Transaction<'_, Postgres>,
    discord_user_id: u64,
    external_request_key: &str,
    item_id: Uuid,
    enchant: CanonicalEnchant,
    recover: bool,
    confirmed_fee: i64,
) -> Result<EnchantRemovalReceiptV1, EnchantRemovalError> {
    let actor =
        i64::try_from(discord_user_id).map_err(|_| EnchantRemovalError::SnowflakeOutOfRange)?;
    let enchant_key = enchant.persisted_key();
    let mut hasher = Hasher::new_derive_key("graphite.operation.enchant-remove.v1");
    hasher.update(item_id.as_bytes());
    hasher.update(&[u8::from(recover)]);
    hasher.update(&confirmed_fee.to_le_bytes());
    hasher.update(enchant_key.as_bytes());
    let (operation_id, player_id) = match lock_request_operation::<EnchantRemovalReceiptV1>(
        &mut tx,
        actor,
        external_request_key,
        OPERATION_KIND,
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
    // Lock order: operation -> balance -> player -> items, as applying a book does.
    lock_new_wallet_spend_context(&mut tx, operation_id, player_id).await?;
    sqlx::query("SELECT 1 FROM players WHERE id = $1 FOR NO KEY UPDATE")
        .bind(player_id)
        .execute(&mut *tx)
        .await?;
    let level: Option<i16> = sqlx::query_scalar(
        "SELECT e.level FROM item_instances i \
           JOIN item_instance_embedded_enchants e ON e.item_instance_id = i.id \
          WHERE i.id = $1 AND i.owner_player_id = $2 AND e.enchant_key = $3 \
            AND i.location IN ('TOOL_LOCKER', 'EQUIPPED') FOR UPDATE OF i",
    )
    .bind(item_id)
    .bind(player_id)
    .bind(enchant_key)
    .fetch_optional(&mut *tx)
    .await?;
    let level = level
        .and_then(|level| u8::try_from(level).ok())
        .ok_or(EnchantRemovalError::NotFound)?;
    let money_fee = enchant_removal_fee(enchant, level)?;
    if confirmed_fee != money_fee {
        return Err(EnchantRemovalError::Quote {
            enchant,
            level,
            money: money_fee,
        });
    }
    let mode = if recover {
        let mut rng = DomainRng::derive(
            RootSeed::from_bytes(operation_seed(&mut tx, operation_id).await?),
            OperationId::from_uuid(operation_id),
            "enchant.recovery.v1",
        );
        EnchantRemovalMode::RecoverWithBlankBook {
            outcome: if rng.sample_uniform_below(100)? < RECOVERY_PERCENT {
                EnchantRecoveryTerminalOutcome::Success
            } else {
                EnchantRecoveryTerminalOutcome::Failure
            },
        }
    } else {
        EnchantRemovalMode::RemoveOnly
    };
    let outcome = removal_terminal_policy_after_removability_check(enchant, level, mode)?;
    let provenance = json!({"item_id": item_id, "enchant": enchant_key, "level": level});
    apply_wallet_spend(
        &mut tx,
        &WalletSpendRequest {
            operation_id,
            player_id,
            amount: money_fee,
            source: OPERATION_KIND.to_owned(),
            provenance: provenance.clone(),
        },
    )
    .await?;
    write_exact_enchant_removal_after_removability_check(
        &mut tx, player_id, item_id, enchant, level,
    )
    .await?;
    if recover {
        apply_stack_consumption_mutation(
            &mut tx,
            &StackConsumptionMutationRequest {
                operation_id,
                player_id,
                mutation_key: "enchant:blank-book".to_owned(),
                definition_key: BLANK_ENCHANT_BOOK_KEY.to_owned(),
                definition_version: 1,
                quantity: 1,
                source: OPERATION_KIND.to_owned(),
                provenance: provenance.clone(),
            },
        )
        .await?;
    }
    let recovered_book_id = match outcome.recovered_book {
        Some(book) => Some(
            issue_finished_book(
                &mut tx,
                operation_id,
                player_id,
                "enchant:recovered-book".to_owned(),
                (book.enchant, book.level),
                OPERATION_KIND,
                provenance.clone(),
            )
            .await?
            .item_instance_id,
        ),
        None => None,
    };
    let receipt = EnchantRemovalReceiptV1 {
        operation_id,
        player_id,
        item_id,
        enchant_key: enchant_key.to_owned(),
        level,
        money_fee,
        used_blank_book: recover,
        recovered_book_id,
    };
    sqlx::query(
        "INSERT INTO asset_events (id, operation_id, player_id, event_kind, payload) \
         VALUES ($1, $2, $3, 'ENCHANT_REMOVED', $4)",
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
        "enchant.removed",
        &serde_json::to_value(&receipt)?,
    )
    .await?;
    tx.commit().await?;
    Ok(receipt)
}
