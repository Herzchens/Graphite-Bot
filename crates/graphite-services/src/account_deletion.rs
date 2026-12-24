//! Account deletion (Spec §2.4): burns everything the account owns, removes its gameplay state,
//! replaces its Discord ID in the records that must stay, and starts the 14-day cooldown.

use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Postgres, Transaction};
use thiserror::Error;
use uuid::Uuid;

use crate::request_operation::{
    RequestOperationError, RequestResolution, finalize_request_operation, lock_request_operation,
};

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct AccountDeletionReceiptV1 {
    pub operation_id: Uuid,
    /// When the same person may register again.
    pub register_again_at_unix: i64,
}

#[derive(Debug, Error)]
pub enum AccountDeletionError {
    #[error("finish or cancel your open trade first")]
    OpenTrade,
    #[error("leave your running game first")]
    RunningGame,
    #[error("transfer or disband your Clan first; it still has other members")]
    ClanOwner,
    #[error("your account has an open case; it can be deleted after the case is closed")]
    OpenCase,
    #[error("Discord snowflake is outside the signed database range")]
    SnowflakeOutOfRange,
    #[error(transparent)]
    Operation(#[from] RequestOperationError),
    #[error("serialization failed: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),
}

/// `identity_hmac` is the keyed fingerprint registration checks; the marker is all that remains of
/// the Discord identity, and [`expire_deletion_cooldowns_v1`] removes it after 14 days.
pub async fn commit_account_deletion_v1(
    mut tx: Transaction<'_, Postgres>,
    discord_user_id: u64,
    external_request_key: &str,
    identity_hmac: &[u8; 32],
) -> Result<AccountDeletionReceiptV1, AccountDeletionError> {
    let actor =
        i64::try_from(discord_user_id).map_err(|_| AccountDeletionError::SnowflakeOutOfRange)?;
    let hash = *blake3::hash(b"graphite.operation.account-deletion.v1").as_bytes();
    // Before the operation row: its foreign key takes a shared lock on the player, and two deletions
    // that both hold it could never upgrade.
    sqlx::query("SELECT 1 FROM players WHERE discord_user_id = $1 FOR UPDATE")
        .bind(actor)
        .execute(&mut *tx)
        .await?;
    let (operation_id, player_id) = match lock_request_operation::<AccountDeletionReceiptV1>(
        &mut tx,
        actor,
        external_request_key,
        "ACCOUNT_DELETION",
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
    let (trade, game, clan, case): (bool, bool, bool, bool) = sqlx::query_as(
        "SELECT EXISTS(SELECT 1 FROM trade_sessions WHERE state = 'OPEN' \
                          AND $1 IN (initiator_id, partner_id)), \
                EXISTS(SELECT 1 FROM minigame_player_leases WHERE discord_user_id = $2), \
                EXISTS(SELECT 1 FROM clan_members me JOIN clan_members other \
                          ON other.clan_id = me.clan_id AND other.player_id <> me.player_id \
                        WHERE me.player_id = $1 AND me.role = 'OWNER'), \
                EXISTS(SELECT 1 FROM enforcement_cases WHERE discord_user_id = $2 \
                          AND released_at IS NULL \
                          AND (expires_at IS NULL OR expires_at > clock_timestamp()))",
    )
    .bind(player_id)
    .bind(actor)
    .fetch_one(&mut *tx)
    .await?;
    for (blocked, error) in [
        (case, AccountDeletionError::OpenCase),
        (trade, AccountDeletionError::OpenTrade),
        (game, AccountDeletionError::RunningGame),
        (clan, AccountDeletionError::ClanOwner),
    ] {
        if blocked {
            return Err(error);
        }
    }
    let register_again_at_unix: i64 =
        sqlx::query_scalar("SELECT EXTRACT(EPOCH FROM graphite_delete_player($1, $2, $3))::BIGINT")
            .bind(player_id)
            .bind(operation_id)
            .bind(identity_hmac.as_slice())
            .fetch_one(&mut *tx)
            .await?;
    sqlx::query("DELETE FROM minigame_records WHERE player_id = $1")
        .bind(player_id)
        .execute(&mut *tx)
        .await?;
    let receipt = AccountDeletionReceiptV1 {
        operation_id,
        register_again_at_unix,
    };
    finalize_request_operation(
        &mut tx,
        operation_id,
        player_id,
        "account.deleted",
        &serde_json::to_value(&receipt)?,
    )
    .await?;
    tx.commit().await?;
    Ok(receipt)
}

/// Deletes the markers of people who may register again.
pub async fn expire_deletion_cooldowns_v1(pool: &PgPool) -> Result<u64, sqlx::Error> {
    Ok(
        sqlx::query("DELETE FROM deletion_cooldowns WHERE expires_at <= now()")
            .execute(pool)
            .await?
            .rows_affected(),
    )
}
