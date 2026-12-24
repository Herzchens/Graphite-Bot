//! Delivers what is waiting for storage space (Spec §9): overflow rows are created by many
//! activities and nothing else ever moves them, so this runs whenever a player opens a bag, fishes
//! or sells. Catches, unique items and stacks each move oldest first as far as they fit.

use graphite_items::{
    StackDeliveryMutationError, UniqueItemBagDeliveryMutationError, claim_pending_stack_deliveries,
    claim_pending_unique_item_bag_deliveries,
};
use sqlx::{PgPool, Postgres, Transaction};
use thiserror::Error;
use uuid::Uuid;

use crate::request_operation::{RequestOperationError, child_operation, close_child_operation};
use crate::{FishingFishInstanceDeliveryError, claim_pending_fishing_catches_v1};

#[derive(Debug, Error)]
pub enum PendingClaimError {
    #[error("Discord snowflake is outside the signed database range")]
    SnowflakeOutOfRange,
    #[error(transparent)]
    Operation(#[from] RequestOperationError),
    #[error(transparent)]
    Catch(#[from] FishingFishInstanceDeliveryError),
    #[error(transparent)]
    Unique(#[from] UniqueItemBagDeliveryMutationError),
    #[error(transparent)]
    Stack(#[from] StackDeliveryMutationError),
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),
}

/// Whether something from an earlier operation still waits for Item Bag space.
///
/// Waiting items are out of reach of a true death and take no slot, so whatever brings in new goods
/// is refused until they fit (Spec §9: overflow is bounded, same-output actions may be blocked).
/// The caller holds the player's balance row.
pub(crate) async fn item_bag_overflows(
    tx: &mut Transaction<'_, Postgres>,
    player_id: Uuid,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM pending_asset_deliveries \
          WHERE player_id = $1 AND state = 'PENDING' AND desired_location = 'ITEM_BAG')",
    )
    .bind(player_id)
    .fetch_one(&mut **tx)
    .await
}

/// Moves what fits into the player's bags and returns how many units moved.
///
/// Accounts that do not exist, are not ACTIVE or have nothing pending are left alone.
pub async fn claim_pending_deliveries_v1(
    pool: &PgPool,
    discord_user_id: u64,
) -> Result<i64, PendingClaimError> {
    let actor =
        i64::try_from(discord_user_id).map_err(|_| PendingClaimError::SnowflakeOutOfRange)?;
    let waiting: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM players p WHERE discord_user_id = $1 AND status = 'ACTIVE' \
            AND EXISTS (SELECT 1 FROM pending_asset_deliveries d \
                         WHERE d.player_id = p.id AND d.state = 'PENDING')",
    )
    .bind(actor)
    .fetch_optional(pool)
    .await?;
    let Some(player_id) = waiting else {
        return Ok(0);
    };

    let mut tx = pool.begin().await?;
    let key = format!("pending-claim:{}", Uuid::now_v7());
    let operation_id = child_operation(&mut tx, player_id, "PENDING_DELIVERY_CLAIM", &key).await?;
    let catches = claim_pending_fishing_catches_v1(&mut tx, operation_id, player_id).await?;
    let uniques =
        claim_pending_unique_item_bag_deliveries(&mut tx, operation_id, player_id).await?;
    let stacked = claim_pending_stack_deliveries(&mut tx, operation_id, player_id).await?;
    let singles = i64::try_from(catches.claimed.len() + uniques.claimed.len()).unwrap_or(i64::MAX);
    let moved = stacked.saturating_add(singles);
    if moved == 0 {
        // Nothing fits yet: leave no operation or audit rows behind.
        tx.rollback().await?;
        return Ok(0);
    }
    close_child_operation(
        &mut tx,
        operation_id,
        player_id,
        "pending_delivery_claim.committed",
    )
    .await?;
    tx.commit().await?;
    Ok(moved)
}
