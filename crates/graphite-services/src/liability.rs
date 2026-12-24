//! Recoverable deficits (Spec §4.5). A clawback that found too little leaves a liability in
//! `player_balances.liability`, and repayment takes the whole Wallet up to what is owed.
//!
//! PROPOSED: repayment runs before and after each command and from the maintenance worker, also for
//! frozen accounts. Bank Money is not taken; it is repaid once it reaches the Wallet.

use graphite_core::OperationId;
use sqlx::{PgPool, Postgres, Transaction};
use thiserror::Error;
use uuid::Uuid;

use crate::request_operation::{RequestOperationError, child_operation, close_child_operation};

#[derive(Debug, Error)]
pub enum LiabilityError {
    #[error("Discord snowflake is outside the signed database range")]
    SnowflakeOutOfRange,
    #[error(transparent)]
    Operation(#[from] RequestOperationError),
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),
}

/// Repays what the player's Wallet allows now. Returns the amount; 0 when nothing is due.
pub async fn repay_liability_v1(
    pool: &PgPool,
    discord_user_id: u64,
) -> Result<i64, LiabilityError> {
    let actor = i64::try_from(discord_user_id).map_err(|_| LiabilityError::SnowflakeOutOfRange)?;
    let owing: Option<Uuid> = sqlx::query_scalar(
        "SELECT p.id FROM players p JOIN player_balances b ON b.player_id = p.id \
          WHERE p.discord_user_id = $1 AND p.status <> 'DELETED' \
            AND b.liability > 0 AND b.wallet > 0",
    )
    .bind(actor)
    .fetch_optional(pool)
    .await?;
    match owing {
        Some(player_id) => repay(pool, player_id).await,
        None => Ok(0),
    }
}

/// The worker's sweep. Returns how many players repaid something.
pub async fn repay_due_liabilities_v1(pool: &PgPool) -> Result<u64, LiabilityError> {
    let due: Vec<Uuid> = sqlx::query_scalar(
        "SELECT b.player_id FROM player_balances b JOIN players p ON p.id = b.player_id \
          WHERE b.liability > 0 AND b.wallet > 0 AND p.status <> 'DELETED' LIMIT 100",
    )
    .fetch_all(pool)
    .await?;
    let mut repaid = 0;
    let mut failure = None;
    for player_id in due {
        match repay(pool, player_id).await {
            Ok(paid) => repaid += u64::from(paid > 0),
            // One broken account must not stop the others.
            Err(error) => {
                failure.get_or_insert(error);
            }
        }
    }
    failure.map_or(Ok(repaid), Err)
}

/// Decides from the locked balances, so a repeat finds less to pay and never pays twice.
async fn repay(pool: &PgPool, player_id: Uuid) -> Result<i64, LiabilityError> {
    let mut tx = pool.begin().await?;
    let balances: Option<(i64, i64)> = sqlx::query_as(
        "SELECT b.wallet, b.liability FROM players p \
           JOIN player_balances b ON b.player_id = p.id \
          WHERE p.id = $1 AND p.status <> 'DELETED' FOR NO KEY UPDATE OF p, b",
    )
    .bind(player_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((wallet, owed)) = balances else {
        return Ok(0);
    };
    let paid = wallet.min(owed);
    if paid <= 0 {
        return Ok(0);
    }
    let key = format!("liability:{}", OperationId::new().as_uuid());
    let operation_id = child_operation(&mut tx, player_id, "LIABILITY_REPAYMENT", &key).await?;
    sqlx::query(
        "UPDATE player_balances SET wallet = wallet - $2, liability = liability - $2, \
         updated_at = now() WHERE player_id = $1",
    )
    .bind(player_id)
    .bind(paid)
    .execute(&mut *tx)
    .await?;
    let transaction_id = OperationId::new().as_uuid();
    sqlx::query(
        "INSERT INTO ledger_transactions (id, operation_id, kind, provenance) \
         VALUES ($1, $2, 'LIABILITY_REPAYMENT', '{}'::jsonb)",
    )
    .bind(transaction_id)
    .bind(operation_id)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO ledger_postings (transaction_id, sequence, player_id, account_kind, amount) \
         VALUES ($1, 0, $2, 'WALLET', -$3), ($1, 1, $2, 'LIABILITY', $3)",
    )
    .bind(transaction_id)
    .bind(player_id)
    .bind(paid)
    .execute(&mut *tx)
    .await?;
    record_liability_event(&mut tx, player_id, operation_id, -paid, owed - paid).await?;
    sqlx::query("SELECT graphite_notify($1, 'ECONOMY', 'LIABILITY_REPAID', $2, '{}', $3, TRUE)")
        .bind(player_id)
        .bind(format!("repaid:{operation_id}"))
        .bind(paid)
        .execute(&mut *tx)
        .await?;
    close_child_operation(&mut tx, operation_id, player_id, "liability.repaid").await?;
    tx.commit().await?;
    Ok(paid)
}

pub(crate) async fn record_liability_event(
    tx: &mut Transaction<'_, Postgres>,
    player_id: Uuid,
    operation_id: Uuid,
    delta: i64,
    outstanding_after: i64,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO liability_events (operation_id, player_id, delta, outstanding_after) \
         VALUES ($1, $2, $3, $4)",
    )
    .bind(operation_id)
    .bind(player_id)
    .bind(delta)
    .bind(outstanding_after)
    .execute(&mut **tx)
    .await?;
    Ok(())
}
