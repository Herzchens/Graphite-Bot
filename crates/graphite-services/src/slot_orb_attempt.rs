//! Live `/slot`: one Slot Orb attempt on the next locked slot of a family.
//!
//! An Orb in the Item Bag is used first; without one it is bought at the point of use. The player
//! confirms the Orb base price (if any) plus the application fee, and both are spent whether or not the unlock succeeds. Slot capacity is not part of the
//! appraisal, so a SoulBound item owes no top-up.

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

use crate::request_operation::{
    RequestOperationError, RequestResolution, finalize_request_operation, lock_request_operation,
};
use crate::{
    OrdinarySlotOrbPreflightResolverError, OrdinarySlotOrbStateWriterError, SlotOrbFamily,
    SlotOrbUnlock, lock_preview_slot_orb_attempt_for_owned_ordinary_equipment,
    write_successful_slot_orb_unlock_to_owned_ordinary_equipment,
};

#[derive(Debug, Error)]
pub enum SlotOrbAttemptError {
    #[error("the gear must be yours, in the Tool Locker or equipped")]
    ItemUnavailable,
    #[error("every slot of this family is already unlocked")]
    FamilyComplete,
    #[error(
        "unlocking slot #{slot} costs {money} Money (Orb plus fee) with {success_percent}% success; repeat with that amount to confirm"
    )]
    ConfirmationRequired {
        slot: u8,
        money: i64,
        success_percent: u32,
    },
    #[error(transparent)]
    Preflight(#[from] OrdinarySlotOrbPreflightResolverError),
    #[error(transparent)]
    Write(#[from] OrdinarySlotOrbStateWriterError),
    #[error(transparent)]
    Wallet(#[from] WalletSpendError),
    #[error(transparent)]
    Orb(#[from] StackConsumptionMutationError),
    #[error(transparent)]
    Rng(#[from] RngError),
    #[error("stored operation RNG root is invalid")]
    InvalidStoredRngRoot,
    #[error("Discord snowflake is outside the signed database range")]
    SnowflakeOutOfRange,
    #[error("arithmetic overflow")]
    Overflow,
    #[error(transparent)]
    Operation(#[from] RequestOperationError),
    #[error("serialization failed: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("database error: {0}")]
    Database(Box<sqlx::Error>),
}

impl From<sqlx::Error> for SlotOrbAttemptError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(Box::new(error))
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SlotOrbAttemptReceiptV1 {
    pub operation_id: Uuid,
    pub player_id: Uuid,
    pub item_id: Uuid,
    pub slot: u8,
    pub succeeded: bool,
    pub money_spent: i64,
}

pub async fn commit_slot_orb_attempt_request_v1(
    mut tx: Transaction<'_, Postgres>,
    discord_user_id: u64,
    external_request_key: &str,
    item_id: Uuid,
    family: SlotOrbFamily,
    confirmed_money: i64,
) -> Result<SlotOrbAttemptReceiptV1, SlotOrbAttemptError> {
    let actor =
        i64::try_from(discord_user_id).map_err(|_| SlotOrbAttemptError::SnowflakeOutOfRange)?;
    let mut hasher = Hasher::new();
    hasher.update(b"graphite:slot-orb:v1");
    hasher.update(item_id.as_bytes());
    hasher.update(&[u8::from(family == SlotOrbFamily::SpecialUniversal)]);
    hasher.update(&confirmed_money.to_le_bytes());
    let (operation_id, player_id) = match lock_request_operation::<SlotOrbAttemptReceiptV1>(
        &mut tx,
        actor,
        external_request_key,
        "SLOT_ORB_ATTEMPT",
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
    // Lock order: operation -> balance -> player/items.
    lock_new_wallet_spend_context(&mut tx, operation_id, player_id).await?;
    sqlx::query("SELECT 1 FROM players WHERE id = $1 FOR NO KEY UPDATE")
        .bind(player_id)
        .execute(&mut *tx)
        .await?;
    let capacity: Option<(i16, i16)> = sqlx::query_as(
        "SELECT x.normal_enchant_slot_capacity, x.special_enchant_slot_capacity \
           FROM item_instances i \
           JOIN item_instance_equipment_structural_state x ON x.item_instance_id = i.id \
          WHERE i.id = $1 AND i.owner_player_id = $2 AND i.location IN ('TOOL_LOCKER', 'EQUIPPED') \
          FOR UPDATE OF i, x",
    )
    .bind(item_id)
    .bind(player_id)
    .fetch_optional(&mut *tx)
    .await?;
    let (normal, special) = capacity.ok_or(SlotOrbAttemptError::ItemUnavailable)?;
    use SlotOrbUnlock as U;
    let unlock = match (family, normal, special) {
        (SlotOrbFamily::NormalClass, 4, _) => U::Normal5,
        (SlotOrbFamily::NormalClass, 5, _) => U::Normal6,
        (SlotOrbFamily::SpecialUniversal, _, 3) => U::Special4,
        (SlotOrbFamily::SpecialUniversal, _, 4) => U::Special5,
        (SlotOrbFamily::SpecialUniversal, _, 5) => U::Special6,
        _ => return Err(SlotOrbAttemptError::FamilyComplete),
    };
    let preview = lock_preview_slot_orb_attempt_for_owned_ordinary_equipment(
        &mut tx, player_id, item_id, unlock,
    )
    .await?;
    let policy = preview.policy;
    // An Orb already in the Item Bag replaces the one the price would buy.
    let orb_key = match family {
        SlotOrbFamily::NormalClass => "orb.slot.normal",
        SlotOrbFamily::SpecialUniversal => "orb.slot.special",
    };
    let holds_orb: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM item_stacks WHERE player_id = $1 AND definition_key = $2 \
            AND location = 'ITEM_BAG' AND quantity > 0)",
    )
    .bind(player_id)
    .bind(orb_key)
    .fetch_one(&mut *tx)
    .await?;
    let orb_price = if holds_orb { 0 } else { policy.orb_base_price };
    let money = orb_price
        .checked_add(preview.application_fee)
        .ok_or(SlotOrbAttemptError::Overflow)?;
    if confirmed_money != money {
        return Err(SlotOrbAttemptError::ConfirmationRequired {
            slot: policy.target_slot_number,
            money,
            success_percent: policy.success.numerator() * 100 / policy.success.denominator(),
        });
    }
    // Spend before drawing, so an unaffordable attempt never reveals an outcome.
    apply_wallet_spend(
        &mut tx,
        &WalletSpendRequest {
            operation_id,
            player_id,
            amount: money,
            source: "SLOT_ORB".to_owned(),
            provenance: json!({"item_id": item_id, "slot": policy.target_slot_number}),
        },
    )
    .await?;
    if holds_orb {
        apply_stack_consumption_mutation(
            &mut tx,
            &StackConsumptionMutationRequest {
                operation_id,
                player_id,
                mutation_key: "slot-orb:orb".to_owned(),
                definition_key: orb_key.to_owned(),
                definition_version: 1,
                quantity: 1,
                source: "SLOT_ORB".to_owned(),
                provenance: json!({"item_id": item_id, "slot": policy.target_slot_number}),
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
            .map_err(|_| SlotOrbAttemptError::InvalidStoredRngRoot)?,
    );
    let succeeded = DomainRng::derive(
        root,
        OperationId::from_uuid(operation_id),
        "slot_orb.v1.success",
    )
    .sample_uniform_below(u64::from(policy.success.denominator()))?
        < u64::from(policy.success.numerator());
    if succeeded {
        write_successful_slot_orb_unlock_to_owned_ordinary_equipment(
            &mut tx, player_id, item_id, unlock,
        )
        .await?;
    }
    let receipt = SlotOrbAttemptReceiptV1 {
        operation_id,
        player_id,
        item_id,
        slot: policy.target_slot_number,
        succeeded,
        money_spent: money,
    };
    sqlx::query(
        "INSERT INTO asset_events (id, operation_id, player_id, event_kind, payload) \
         VALUES ($1, $2, $3, 'SLOT_ORB_ATTEMPTED', $4)",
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
        "slot_orb.attempted",
        &serde_json::to_value(&receipt)?,
    )
    .await?;
    tx.commit().await?;
    Ok(receipt)
}
