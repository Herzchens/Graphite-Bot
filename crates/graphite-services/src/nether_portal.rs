//! `/forge portal` (Spec §28): 10 Obsidian unlock the Nether once, permanently, for the account.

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

pub const NETHER_PORTAL_OBSIDIAN: i64 = 10;
const OPERATION_KIND: &str = "NETHER_PORTAL";
const OBSIDIAN: &str = "resource.obsidian";

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct NetherPortalReceiptV1 {
    pub operation_id: Uuid,
    pub player_id: Uuid,
    pub obsidian_spent: i64,
}

#[derive(Debug, Error)]
pub enum NetherPortalError {
    #[error("your account has already unlocked the Nether")]
    AlreadyUnlocked,
    #[error("Discord snowflake is outside the signed database range")]
    SnowflakeOutOfRange,
    #[error(transparent)]
    Operation(#[from] RequestOperationError),
    #[error(transparent)]
    Obsidian(#[from] StackConsumptionMutationError),
    #[error("serialization failed: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),
}

/// Consumes the Obsidian and unlocks the Nether in one idempotent operation.
pub async fn commit_nether_portal_request_v1(
    mut tx: Transaction<'_, Postgres>,
    discord_user_id: u64,
    external_request_key: &str,
) -> Result<NetherPortalReceiptV1, NetherPortalError> {
    let actor =
        i64::try_from(discord_user_id).map_err(|_| NetherPortalError::SnowflakeOutOfRange)?;
    let hash = *blake3::hash(b"graphite.operation.nether-portal.v1").as_bytes();
    let (operation_id, player_id) = match lock_request_operation::<NetherPortalReceiptV1>(
        &mut tx,
        actor,
        external_request_key,
        OPERATION_KIND,
        1,
        &hash,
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
    // Setting the flag first takes the player lock, so two portals cannot both be paid for. A
    // rejection below drops the transaction and with it the unlock.
    let unlocked = sqlx::query(
        "UPDATE players SET nether_unlocked_at = clock_timestamp() \
          WHERE id = $1 AND nether_unlocked_at IS NULL",
    )
    .bind(player_id)
    .execute(&mut *tx)
    .await?;
    if unlocked.rows_affected() != 1 {
        return Err(NetherPortalError::AlreadyUnlocked);
    }
    apply_stack_consumption_mutation(
        &mut tx,
        &StackConsumptionMutationRequest {
            operation_id,
            player_id,
            mutation_key: "nether-portal:obsidian".to_owned(),
            definition_key: OBSIDIAN.to_owned(),
            definition_version: 1,
            quantity: NETHER_PORTAL_OBSIDIAN,
            source: OPERATION_KIND.to_owned(),
            provenance: json!({"unlock": "NETHER"}),
        },
    )
    .await?;
    let receipt = NetherPortalReceiptV1 {
        operation_id,
        player_id,
        obsidian_spent: NETHER_PORTAL_OBSIDIAN,
    };
    finalize_request_operation(
        &mut tx,
        operation_id,
        player_id,
        "nether_portal.unlocked",
        &serde_json::to_value(&receipt)?,
    )
    .await?;
    tx.commit().await?;
    Ok(receipt)
}

pub(crate) async fn nether_unlocked(
    tx: &mut Transaction<'_, Postgres>,
    player_id: Uuid,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("SELECT nether_unlocked_at IS NOT NULL FROM players WHERE id = $1")
        .bind(player_id)
        .fetch_one(&mut **tx)
        .await
}
