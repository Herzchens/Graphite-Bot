//! `/bait` (Spec §77.13): shows the player's bait and chooses which categories each cast uses.
//! The command's shape is PROPOSED; the rules live in `fishing_bait_state`.

use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Postgres, Transaction};
use thiserror::Error;
use uuid::Uuid;

use crate::request_operation::{
    RequestOperationError, RequestResolution, finalize_request_operation, lock_request_operation,
};
use crate::{
    FishingBait, FishingBaitStateError, fishing_bait_item_definition_key,
    replace_active_fishing_baits,
};

const OPERATION_KIND: &str = "FISHING_BAIT_SELECTION";

pub const ALL_FISHING_BAITS: [FishingBait; 5] = [
    FishingBait::School,
    FishingBait::Quality,
    FishingBait::Rare,
    FishingBait::Treasure,
    FishingBait::Sturdy,
];

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct BaitSelectionReceiptV1 {
    pub operation_id: Uuid,
    pub player_id: Uuid,
    pub active: Vec<FishingBait>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BaitStatus {
    pub bait: FishingBait,
    pub owned: i64,
    pub active: bool,
}

#[derive(Debug, Error)]
pub enum BaitSelectionError {
    #[error("Discord snowflake is outside the signed database range")]
    SnowflakeOutOfRange,
    #[error(transparent)]
    Operation(#[from] RequestOperationError),
    #[error(transparent)]
    State(#[from] FishingBaitStateError),
    #[error("serialization failed: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),
}

/// Units held and whether each bait is active, in catalog order.
pub async fn bait_status_v1(
    pool: &PgPool,
    discord_user_id: u64,
) -> Result<Vec<BaitStatus>, BaitSelectionError> {
    let actor =
        i64::try_from(discord_user_id).map_err(|_| BaitSelectionError::SnowflakeOutOfRange)?;
    let mut status = Vec::with_capacity(ALL_FISHING_BAITS.len());
    for bait in ALL_FISHING_BAITS {
        let (owned, active): (i64, bool) = sqlx::query_as(
            "SELECT COALESCE((SELECT SUM(s.quantity)::BIGINT FROM item_stacks s \
                       WHERE s.player_id = p.id AND s.location = 'ITEM_BAG' \
                         AND s.definition_key = $2), 0), \
                    EXISTS(SELECT 1 FROM player_active_fishing_baits a \
                            WHERE a.player_id = p.id AND a.definition_key = $2) \
               FROM players p WHERE p.discord_user_id = $1 AND p.status <> 'DELETED'",
        )
        .bind(actor)
        .bind(fishing_bait_item_definition_key(bait))
        .fetch_optional(pool)
        .await?
        .ok_or(RequestOperationError::PlayerNotFound)?;
        status.push(BaitStatus {
            bait,
            owned,
            active,
        });
    }
    Ok(status)
}

/// Baits a cast switched off because the player had run out of them.
pub async fn detached_baits_v1(
    pool: &PgPool,
    cast_operation_id: Uuid,
) -> Result<Vec<FishingBait>, BaitSelectionError> {
    let detached: Option<serde_json::Value> = sqlx::query_scalar(
        "SELECT payload -> 'auto_detached' FROM asset_events \
          WHERE operation_id = $1 AND mutation_key = $2",
    )
    .bind(cast_operation_id)
    .bind(crate::fishing_bait_state::CAST_SETTLEMENT_MUTATION_KEY)
    .fetch_optional(pool)
    .await?;
    Ok(detached.map_or_else(|| Ok(Vec::new()), serde_json::from_value)?)
}

/// Replaces the active selection; an empty list turns bait off.
pub async fn commit_bait_selection_request_v1(
    mut tx: Transaction<'_, Postgres>,
    discord_user_id: u64,
    external_request_key: &str,
    baits: &[FishingBait],
) -> Result<BaitSelectionReceiptV1, BaitSelectionError> {
    let actor =
        i64::try_from(discord_user_id).map_err(|_| BaitSelectionError::SnowflakeOutOfRange)?;
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"graphite.operation.bait-selection.v1");
    for bait in baits {
        hasher.update(fishing_bait_item_definition_key(*bait).as_bytes());
        hasher.update(&[0]);
    }
    let (operation_id, player_id) = match lock_request_operation::<BaitSelectionReceiptV1>(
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
    replace_active_fishing_baits(&mut tx, operation_id, player_id, baits).await?;
    let receipt = BaitSelectionReceiptV1 {
        operation_id,
        player_id,
        active: baits.to_vec(),
    };
    finalize_request_operation(
        &mut tx,
        operation_id,
        player_id,
        "fishing_bait_selection.changed",
        &serde_json::to_value(&receipt)?,
    )
    .await?;
    tx.commit().await?;
    Ok(receipt)
}
