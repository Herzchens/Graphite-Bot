//! `/master`: the EXP Shop's Master I book, its upgrade to Master II, and the full repair they hold
//! (Spec equipment §9, §16). Every price is Activity EXP.
//!
//! The book is applied with `/enchant` like any other. One use restores all durability at once and
//! takes one level: II becomes I, I disappears. A Nuke burnout lasts only for the trip that caused
//! it, and gear is never inside a trip between commands, so nothing here can meet one.

use blake3::Hasher;
use graphite_core::CanonicalEnchant;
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

use crate::fishing_book_delivery::issue_finished_book;
use crate::request_operation::{
    RequestOperationError, RequestResolution, finalize_request_operation, lock_request_operation,
};
use crate::soulbind_state::{raise_soulbind_paid_appraisal, soulbind_paid_appraisal};
use crate::upgrade_attempt::spend_enchant_level;
use crate::{
    FishingDirectBookDeliveryError, MASTER_I_PURCHASE_AEXP, MASTER_II_UPGRADE_AEXP,
    OrdinaryEquipmentEnhancedResolverError, SoulBindPolicyError,
    lock_owned_ordinary_equipment_enhanced_appraisal, preview_soulbind_top_up,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MasterAction {
    /// Buys a Master I book.
    Buy,
    /// Raises the Master I on an item to Master II. A SoulBound item also owes a Money top-up, which
    /// must be confirmed.
    Upgrade {
        item_id: Uuid,
        confirmed_top_up: i64,
    },
    /// Spends one charge on a full repair.
    Repair { item_id: Uuid },
}

#[derive(Debug, Error)]
pub enum MasterError {
    #[error("that gear is not in your Tool Locker or equipped, or it has no Master enchant")]
    ItemUnavailable,
    #[error("that item already has Master II")]
    AlreadyMasterTwo,
    #[error("that item is not damaged")]
    NotDamaged,
    #[error("this SoulBound item owes a {money} Money top-up; add `{money}` to confirm")]
    TopUpRequired { money: i64 },
    #[error(transparent)]
    Appraisal(#[from] OrdinaryEquipmentEnhancedResolverError),
    #[error(transparent)]
    SoulBind(#[from] SoulBindPolicyError),
    #[error(transparent)]
    Wallet(#[from] WalletSpendError),
    #[error(transparent)]
    ActivityXp(#[from] ActivityXpError),
    #[error(transparent)]
    Book(#[from] FishingDirectBookDeliveryError),
    #[error("Discord snowflake is outside the signed database range")]
    SnowflakeOutOfRange,
    #[error(transparent)]
    Operation(#[from] RequestOperationError),
    #[error("serialization failed: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("database error: {0}")]
    Database(Box<sqlx::Error>),
}

impl From<sqlx::Error> for MasterError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(Box::new(error))
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct MasterReceiptV1 {
    pub operation_id: Uuid,
    pub player_id: Uuid,
    pub item_id: Option<Uuid>,
    /// The bought book.
    pub book_id: Option<Uuid>,
    pub book_pending: bool,
    /// Master level left on the item.
    pub level: u8,
    pub activity_xp_spent: i64,
    pub durability_restored: i64,
}

pub async fn commit_master_request_v1(
    mut tx: Transaction<'_, Postgres>,
    discord_user_id: u64,
    external_request_key: &str,
    action: MasterAction,
) -> Result<MasterReceiptV1, MasterError> {
    let actor = i64::try_from(discord_user_id).map_err(|_| MasterError::SnowflakeOutOfRange)?;
    let mut hasher = Hasher::new();
    hasher.update(b"graphite:master:v1");
    hasher.update(format!("{action:?}").as_bytes());
    let (operation_id, player_id) = match lock_request_operation::<MasterReceiptV1>(
        &mut tx,
        actor,
        external_request_key,
        "MASTER_ENCHANT",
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
    // Lock order: operation -> balance -> progression -> player -> items.
    lock_new_wallet_spend_context(&mut tx, operation_id, player_id).await?;
    lock_activity_xp_settlement_context(&mut tx, operation_id, player_id).await?;
    sqlx::query("SELECT 1 FROM players WHERE id = $1 FOR NO KEY UPDATE")
        .bind(player_id)
        .execute(&mut *tx)
        .await?;
    let mut receipt = MasterReceiptV1 {
        operation_id,
        player_id,
        item_id: None,
        book_id: None,
        book_pending: false,
        level: 0,
        activity_xp_spent: 0,
        durability_restored: 0,
    };
    match action {
        MasterAction::Buy => {
            spend_activity_xp(&mut tx, operation_id, player_id, MASTER_I_PURCHASE_AEXP).await?;
            let delivery = issue_finished_book(
                &mut tx,
                operation_id,
                player_id,
                "exp_shop:master".to_owned(),
                (CanonicalEnchant::Master, 1),
                "EXP_SHOP",
                json!({"activity_xp": MASTER_I_PURCHASE_AEXP}),
            )
            .await?;
            receipt.book_id = Some(delivery.item_instance_id);
            receipt.book_pending = delivery.pending;
            receipt.activity_xp_spent = MASTER_I_PURCHASE_AEXP;
        }
        MasterAction::Upgrade {
            item_id,
            confirmed_top_up,
        } => {
            if lock_master_level(&mut tx, player_id, item_id).await? != 1 {
                return Err(MasterError::AlreadyMasterTwo);
            }
            let before =
                lock_owned_ordinary_equipment_enhanced_appraisal(&mut tx, player_id, item_id)
                    .await?
                    .enhanced_canonical_appraisal;
            sqlx::query(
                "UPDATE item_instance_embedded_enchants SET level = 2 \
                  WHERE item_instance_id = $1 AND enchant_key = $2",
            )
            .bind(item_id)
            .bind(CanonicalEnchant::Master.persisted_key())
            .execute(&mut *tx)
            .await?;
            if let Some(paid) = soulbind_paid_appraisal(&mut tx, item_id, before).await? {
                let after =
                    lock_owned_ordinary_equipment_enhanced_appraisal(&mut tx, player_id, item_id)
                        .await?
                        .enhanced_canonical_appraisal;
                let top_up = preview_soulbind_top_up(paid, after)?.money_charge;
                if top_up != confirmed_top_up {
                    // Returning drops the transaction, so the level above is rolled back.
                    return Err(MasterError::TopUpRequired { money: top_up });
                }
                raise_soulbind_paid_appraisal(&mut tx, item_id, after).await?;
                if top_up > 0 {
                    apply_wallet_spend(
                        &mut tx,
                        &WalletSpendRequest {
                            operation_id,
                            player_id,
                            amount: top_up,
                            source: "SOULBIND_TOP_UP".to_owned(),
                            provenance: json!({"item_id": item_id}),
                        },
                    )
                    .await?;
                }
            }
            spend_activity_xp(&mut tx, operation_id, player_id, MASTER_II_UPGRADE_AEXP).await?;
            receipt.item_id = Some(item_id);
            receipt.level = 2;
            receipt.activity_xp_spent = MASTER_II_UPGRADE_AEXP;
        }
        MasterAction::Repair { item_id } => {
            let level = lock_master_level(&mut tx, player_id, item_id).await?;
            let (current, maximum): (Option<i64>, Option<i64>) = sqlx::query_as(
                "SELECT current_durability, max_durability FROM item_instances WHERE id = $1",
            )
            .bind(item_id)
            .fetch_one(&mut *tx)
            .await?;
            let missing = maximum
                .zip(current)
                .map_or(0, |(maximum, current)| maximum - current);
            if missing <= 0 {
                return Err(MasterError::NotDamaged);
            }
            sqlx::query(
                "UPDATE item_instances SET current_durability = max_durability, is_broken = FALSE \
                  WHERE id = $1",
            )
            .bind(item_id)
            .execute(&mut *tx)
            .await?;
            spend_enchant_level(&mut tx, item_id, CanonicalEnchant::Master, level).await?;
            receipt.item_id = Some(item_id);
            receipt.level = level - 1;
            receipt.durability_restored = missing;
        }
    }
    finalize_request_operation(
        &mut tx,
        operation_id,
        player_id,
        "master.changed",
        &serde_json::to_value(&receipt)?,
    )
    .await?;
    tx.commit().await?;
    Ok(receipt)
}

/// Locks an own item outside any job and returns its Master level.
async fn lock_master_level(
    tx: &mut Transaction<'_, Postgres>,
    player_id: Uuid,
    item_id: Uuid,
) -> Result<u8, MasterError> {
    let level: Option<i16> = sqlx::query_scalar(
        "SELECT e.level FROM item_instances i \
           JOIN item_instance_embedded_enchants e ON e.item_instance_id = i.id AND e.enchant_key = $3 \
          WHERE i.id = $1 AND i.owner_player_id = $2 AND i.location IN ('TOOL_LOCKER', 'EQUIPPED') \
          FOR UPDATE OF i, e",
    )
    .bind(item_id)
    .bind(player_id)
    .bind(CanonicalEnchant::Master.persisted_key())
    .fetch_optional(&mut **tx)
    .await?;
    level
        .and_then(|level| u8::try_from(level).ok())
        .filter(|level| (1..=2).contains(level))
        .ok_or(MasterError::ItemUnavailable)
}

async fn spend_activity_xp(
    tx: &mut Transaction<'_, Postgres>,
    operation_id: Uuid,
    player_id: Uuid,
    amount: i64,
) -> Result<(), MasterError> {
    apply_activity_xp_mutation(
        tx,
        &ActivityXpMutationRequest {
            operation_id,
            player_id,
            mutation_key: "master:aexp".to_owned(),
            kind: ActivityXpMutationKind::Spend,
            amount,
            source: "EXP_SHOP".to_owned(),
            provenance: json!({"product": "MASTER"}),
        },
    )
    .await?;
    Ok(())
}
