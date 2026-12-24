//! `/sell catch`: NPC liquidation of every FishInstance in the Catch Bag (Spec §63, Fishing §77.10).
//!
//! Each fish carries its immutable `npc_value_money` (species base value x weight/size/variant
//! factors resolved at catch time), so the NPC pays exactly that stored value; rarity is already in
//! the base value. Sold fish leave the bag (`DESTROYED` location keeps the row and history) and
//! Wallet is credited by one balanced ledger leg against SYSTEM, replayable by request key.
//! Non-fish Catch Bag lots (junk/treasure/books) are not liquidated here.

use blake3::Hasher;
use graphite_core::OperationId;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{Postgres, Row, Transaction};
use thiserror::Error;
use uuid::Uuid;

use crate::request_operation::{
    RequestOperationError, RequestResolution, finalize_request_operation, lock_request_operation,
};

pub const CATCH_SALE_OPERATION_KIND: &str = "CATCH_SALE";
pub const CATCH_SALE_OPERATION_POLICY_VERSION: i32 = 1;
const OUTBOX_TOPIC: &str = "catch_sale.committed";

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct CatchSaleReceiptV1 {
    pub operation_id: Uuid,
    pub player_id: Uuid,
    pub fish_sold: u32,
    pub total: i64,
    pub wallet_after: i64,
}

#[derive(Debug, Error)]
pub enum CatchSaleError {
    #[error("you have no fish in your Catch Bag to sell")]
    NothingToSell,
    #[error("your account is not active ({0})")]
    AccountNotActive(String),
    #[error("a stored fish value is invalid")]
    InvalidStoredValue,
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

impl From<sqlx::Error> for CatchSaleError {
    fn from(value: sqlx::Error) -> Self {
        Self::Database(Box::new(value))
    }
}

#[must_use]
pub fn catch_sale_request_hash_v1() -> [u8; 32] {
    let mut hasher = Hasher::new();
    hasher.update(b"graphite.operation.catch-sale.v1\0");
    *hasher.finalize().as_bytes()
}

pub async fn commit_catch_sale_request_v1(
    mut tx: Transaction<'_, Postgres>,
    discord_user_id: u64,
    external_request_key: &str,
) -> Result<CatchSaleReceiptV1, CatchSaleError> {
    let actor = i64::try_from(discord_user_id).map_err(|_| CatchSaleError::SnowflakeOutOfRange)?;
    let (operation_id, player_id) = match lock_request_operation::<CatchSaleReceiptV1>(
        &mut tx,
        actor,
        external_request_key,
        CATCH_SALE_OPERATION_KIND,
        CATCH_SALE_OPERATION_POLICY_VERSION,
        &catch_sale_request_hash_v1(),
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

    // Lock order: balance row, then the fish instances (ordered by id).
    let balance = sqlx::query(
        "SELECT p.status, b.wallet FROM players p JOIN player_balances b ON b.player_id = p.id \
          WHERE p.id = $1 FOR NO KEY UPDATE OF p, b",
    )
    .bind(player_id)
    .fetch_one(&mut *tx)
    .await?;
    let status: String = balance.try_get("status")?;
    if status != "ACTIVE" {
        return Err(CatchSaleError::AccountNotActive(status));
    }
    let wallet: i64 = balance.try_get("wallet")?;

    let fish = sqlx::query(
        "SELECT i.id, i.state FROM item_instances i \
           JOIN item_definition_versions d ON d.key = i.definition_key AND d.version = i.definition_version \
          WHERE i.owner_player_id = $1 AND i.location = 'CATCH_BAG' AND d.category = 'FISH' \
            AND NOT i.is_favorite AND NOT i.is_protected \
          ORDER BY i.id FOR UPDATE OF i",
    )
    .bind(player_id)
    .fetch_all(&mut *tx)
    .await?;
    if fish.is_empty() {
        return Err(CatchSaleError::NothingToSell);
    }
    let mut total = 0_i64;
    let mut ids = Vec::with_capacity(fish.len());
    for row in &fish {
        let state: serde_json::Value = row.try_get("state")?;
        let value = state
            .get("npc_value_money")
            .and_then(serde_json::Value::as_i64)
            .filter(|value| *value > 0)
            .ok_or(CatchSaleError::InvalidStoredValue)?;
        total = total.checked_add(value).ok_or(CatchSaleError::Overflow)?;
        ids.push(row.try_get::<Uuid, _>("id")?);
    }
    let wallet_after = wallet.checked_add(total).ok_or(CatchSaleError::Overflow)?;

    sqlx::query("UPDATE item_instances SET location = 'DESTROYED' WHERE id = ANY($1)")
        .bind(&ids)
        .execute(&mut *tx)
        .await?;
    sqlx::query("UPDATE player_balances SET wallet = $1, updated_at = now() WHERE player_id = $2")
        .bind(wallet_after)
        .bind(player_id)
        .execute(&mut *tx)
        .await?;
    let ledger_id = OperationId::new().as_uuid();
    sqlx::query(
        "INSERT INTO ledger_transactions (id, operation_id, kind, provenance) VALUES ($1, $2, 'CATCH_SALE', $3)",
    )
    .bind(ledger_id)
    .bind(operation_id)
    .bind(json!({"fish_sold": ids.len(), "total": total, "item_instance_ids": ids}))
    .execute(&mut *tx)
    .await?;
    for (sequence, owner, account, amount) in [
        (0_i16, Some(player_id), "WALLET", total),
        (1, None, "SYSTEM", -total),
    ] {
        sqlx::query(
            "INSERT INTO ledger_postings (transaction_id, sequence, player_id, account_kind, amount) \
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(ledger_id)
        .bind(sequence)
        .bind(owner)
        .bind(account)
        .bind(amount)
        .execute(&mut *tx)
        .await?;
    }
    let receipt = CatchSaleReceiptV1 {
        operation_id,
        player_id,
        fish_sold: u32::try_from(ids.len()).map_err(|_| CatchSaleError::Overflow)?,
        total,
        wallet_after,
    };
    finalize_request_operation(
        &mut tx,
        operation_id,
        player_id,
        OUTBOX_TOPIC,
        &serde_json::to_value(&receipt)?,
    )
    .await?;
    tx.commit().await?;
    Ok(receipt)
}
