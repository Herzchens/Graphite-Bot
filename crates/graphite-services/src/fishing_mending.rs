use graphite_progression::{
    ActivityXpError, ActivityXpMutationKind, ActivityXpMutationReceipt, ActivityXpMutationRequest,
    apply_activity_xp_mutation,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{Postgres, Transaction};
use thiserror::Error;
use uuid::Uuid;

use crate::equipment_policy::EquipmentSlot;
use crate::{
    AppliedFishingRodDurabilityState, MendingContext, MendingPolicyError,
    resolve_mending_from_new_aexp,
};

const MENDING_APPLIED_MUTATION_KEY: &str = "fishing:rod:mending";
const MENDING_EVENT_KIND: &str = "FISHING_ROD_MENDING_APPLIED";
const MENDING_SPEND_MUTATION_KEY: &str = "fishing:rod:mending:aexp";
const MENDING_SOURCE: &str = "MANUAL_FISHING_MENDING";

/// Persisted proof of one manual Mending I restoration.
///
/// Newly earned Activity EXP (`newly_earned_aexp`) was already granted to the pool by the cast's
/// progression settlement; Mending then spends exactly `aexp_consumed` of it, so the net credit is
/// `aexp_credited` and previously accumulated Activity EXP is never touched (consumed never exceeds
/// the amount just granted).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ManualFishingMendingReceiptV1 {
    pub event_id: Uuid,
    pub operation_id: Uuid,
    pub player_id: Uuid,
    pub item_instance_id: Uuid,
    pub newly_earned_aexp: i64,
    pub aexp_consumed: i64,
    pub aexp_credited: i64,
    pub durability_before: u32,
    pub durability_restored: u32,
    pub durability_after: u32,
    pub max_durability: u32,
    pub aexp_spend: ActivityXpMutationReceipt,
}

#[derive(Debug, Error)]
pub enum ManualFishingMendingError {
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),
    #[error(transparent)]
    Policy(#[from] MendingPolicyError),
    #[error(transparent)]
    ActivityXp(#[from] ActivityXpError),
    #[error("Mending requires an ordinary Fishing Rod durability state")]
    RequiresOrdinaryRod,
    #[error("the locked Fishing Rod durability row changed before Mending could restore it")]
    LockedStateMismatch,
    #[error("Mending receipt serialization failed: {0}")]
    Serialization(#[from] serde_json::Error),
}

/// Applies manual Mending I after the cast's single wear event and Activity EXP grant.
///
/// Restoration is `min(missing, floor(newly_earned_aexp / 5))`; a rod destroyed by the cast
/// (resulting durability 0) is never restored. Returns `None` when nothing can be bought.
pub(crate) async fn apply_manual_fishing_mending_v1(
    tx: &mut Transaction<'_, Postgres>,
    operation_id: Uuid,
    player_id: Uuid,
    durability: &AppliedFishingRodDurabilityState,
    newly_earned_aexp: i64,
) -> Result<Option<ManualFishingMendingReceiptV1>, ManualFishingMendingError> {
    let AppliedFishingRodDurabilityState::Ordinary {
        item_instance_id,
        preview,
        ..
    } = durability
    else {
        return Err(ManualFishingMendingError::RequiresOrdinaryRod);
    };
    if preview.resulting_durability == 0 {
        return Ok(None);
    }
    let missing = i64::from(
        preview
            .max_durability
            .saturating_sub(preview.resulting_durability),
    );
    let settlement = resolve_mending_from_new_aexp(
        EquipmentSlot::FishingRod,
        MendingContext::Manual,
        missing,
        newly_earned_aexp,
        false,
    )?;
    if settlement.preview.durability_to_restore == 0 {
        return Ok(None);
    }
    let restored = u32::try_from(settlement.preview.durability_to_restore)
        .map_err(|_| MendingPolicyError::ArithmeticOverflow)?;
    let after = preview.resulting_durability + restored;

    let updated = sqlx::query(
        r#"
        UPDATE item_instances
           SET current_durability = $1
         WHERE id = $2
           AND owner_player_id = $3
           AND location = 'EQUIPPED'
           AND current_durability = $4
           AND max_durability = $5
           AND is_broken = FALSE
        "#,
    )
    .bind(i64::from(after))
    .bind(item_instance_id)
    .bind(player_id)
    .bind(i64::from(preview.resulting_durability))
    .bind(i64::from(preview.max_durability))
    .execute(&mut **tx)
    .await?;
    if updated.rows_affected() != 1 {
        return Err(ManualFishingMendingError::LockedStateMismatch);
    }

    let aexp_spend = apply_activity_xp_mutation(
        tx,
        &ActivityXpMutationRequest {
            operation_id,
            player_id,
            mutation_key: MENDING_SPEND_MUTATION_KEY.to_owned(),
            kind: ActivityXpMutationKind::Spend,
            amount: settlement.aexp_consumed,
            source: MENDING_SOURCE.to_owned(),
            provenance: json!({
                "activity": "FISHING",
                "mode": "MANUAL",
                "durabilityRestored": restored,
                "newlyEarnedAexp": newly_earned_aexp,
            }),
        },
    )
    .await?;

    let receipt = ManualFishingMendingReceiptV1 {
        event_id: Uuid::now_v7(),
        operation_id,
        player_id,
        item_instance_id: *item_instance_id,
        newly_earned_aexp,
        aexp_consumed: settlement.aexp_consumed,
        aexp_credited: settlement.aexp_credited,
        durability_before: preview.resulting_durability,
        durability_restored: restored,
        durability_after: after,
        max_durability: preview.max_durability,
        aexp_spend,
    };
    sqlx::query(
        "INSERT INTO asset_events (id, operation_id, mutation_key, player_id, event_kind, payload) VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(receipt.event_id)
    .bind(operation_id)
    .bind(MENDING_APPLIED_MUTATION_KEY)
    .bind(player_id)
    .bind(MENDING_EVENT_KIND)
    .bind(serde_json::to_value(&receipt)?)
    .execute(&mut **tx)
    .await?;
    Ok(Some(receipt))
}
