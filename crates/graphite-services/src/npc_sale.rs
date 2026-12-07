//! `/sell`: NPC liquidation of system-sellable Item Bag stacks (Spec §63, frozen price registry).
//!
//! The NPC buys at the active registry's `npc_buy_price` (always below the Shop sell price, so no
//! risk-free arbitrage). Only items whose registry row allows liquidation can be sold; the stack is
//! consumed and Wallet credited in one request-keyed, replayable transaction with one ledger leg
//! against SYSTEM. No Money Reward buff, event or discount applies to NPC liquidation.

use blake3::Hasher;
use graphite_core::{OperationId, RootSeed};
use graphite_items::{
    StackConsumptionMutationError, StackConsumptionMutationRequest,
    apply_stack_consumption_mutation,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{Postgres, Row, Transaction};
use thiserror::Error;
use uuid::Uuid;

pub const NPC_SALE_OPERATION_KIND: &str = "NPC_SALE";
pub const NPC_SALE_OPERATION_POLICY_VERSION: i32 = 1;
const STACK_DEFINITION_VERSION: i32 = 1;
const LEDGER_KIND: &str = "NPC_SALE";
const OUTBOX_TOPIC: &str = "npc_sale.committed";

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct NpcSaleReceiptV1 {
    pub operation_id: Uuid,
    pub player_id: Uuid,
    pub content_key: String,
    pub quantity: i64,
    pub unit_price: i64,
    pub total: i64,
    pub wallet_after: i64,
}

#[derive(Debug, Error)]
pub enum NpcSaleError {
    #[error("quantity must be positive")]
    InvalidQuantity,
    #[error("the NPC does not buy this item")]
    NotLiquidatable,
    #[error("you do not hold any of this item in your Item Bag")]
    NothingToSell,
    #[error("you hold {available} but asked to sell {requested}")]
    InsufficientStack { available: i64, requested: i64 },
    #[error("your account does not exist")]
    PlayerNotFound,
    #[error("your account is not active ({0})")]
    AccountNotActive(String),
    #[error("Discord snowflake is outside the signed database range")]
    SnowflakeOutOfRange,
    #[error("external request key was reused with different sale provenance")]
    IdempotencyConflict,
    #[error("stored sale operation is not a valid committed receipt")]
    StoredOperationIntegrityMismatch,
    #[error("stored sale operation RNG root is malformed")]
    InvalidStoredRngRoot,
    #[error("arithmetic overflow")]
    Overflow,
    #[error(transparent)]
    Stack(#[from] StackConsumptionMutationError),
    #[error("serialization failed: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("database error: {0}")]
    Database(Box<sqlx::Error>),
}

impl From<sqlx::Error> for NpcSaleError {
    fn from(value: sqlx::Error) -> Self {
        Self::Database(Box::new(value))
    }
}

/// `quantity = None` sells the whole stack.
#[must_use]
pub fn npc_sale_request_hash_v1(content_key: &str, quantity: Option<i64>) -> [u8; 32] {
    let mut hasher = Hasher::new();
    hasher.update(b"graphite.operation.npc-sale.v1\0");
    hasher.update(content_key.as_bytes());
    hasher.update(&[0]);
    match quantity {
        Some(value) => {
            hasher.update(&[1]);
            hasher.update(&value.to_be_bytes());
        }
        None => {
            hasher.update(&[0]);
        }
    }
    *hasher.finalize().as_bytes()
}

pub async fn commit_npc_sale_request_v1(
    mut tx: Transaction<'_, Postgres>,
    discord_user_id: u64,
    external_request_key: &str,
    item_text: &str,
    quantity: Option<i64>,
) -> Result<NpcSaleReceiptV1, NpcSaleError> {
    if quantity.is_some_and(|value| value <= 0) {
        return Err(NpcSaleError::InvalidQuantity);
    }
    // Accept the exact content key or the registry display name (case-insensitive).
    let normalized = item_text.trim().to_ascii_lowercase();
    let content_key: String = sqlx::query_scalar(
        "SELECT c.content_key FROM active_content_registry a            JOIN content_catalog_entries c ON c.policy_version = a.version           WHERE c.content_key = $1 OR lower(c.display_name) = $1           ORDER BY (c.content_key = $1) DESC, c.content_key LIMIT 1",
    )
    .bind(&normalized)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(NpcSaleError::NotLiquidatable)?;
    let content_key = content_key.as_str();
    let actor = i64::try_from(discord_user_id).map_err(|_| NpcSaleError::SnowflakeOutOfRange)?;
    let request_hash = npc_sale_request_hash_v1(content_key, quantity);
    let (operation_id, player_id) =
        match lock_operation(&mut tx, actor, external_request_key, &request_hash).await? {
            Resolution::Replay(receipt) => {
                tx.commit().await?;
                return Ok(receipt);
            }
            Resolution::Pending {
                operation_id,
                player_id,
            } => (operation_id, player_id),
        };

    let unit_price: i64 = sqlx::query_scalar(
        "SELECT p.npc_buy_price FROM active_content_registry a \
           JOIN npc_price_entries p ON p.policy_version = a.version \
          WHERE p.content_key = $1 AND p.npc_liquidation_allowed",
    )
    .bind(content_key)
    .fetch_optional(&mut *tx)
    .await?
    .flatten()
    .ok_or(NpcSaleError::NotLiquidatable)?;

    // Lock order: balance row, then the item stack (via the consumption primitive).
    let balance = sqlx::query(
        "SELECT p.status, b.wallet FROM players p JOIN player_balances b ON b.player_id = p.id \
          WHERE p.id = $1 FOR UPDATE OF p, b",
    )
    .bind(player_id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(NpcSaleError::PlayerNotFound)?;
    let status: String = balance.try_get("status")?;
    if status != "ACTIVE" {
        return Err(NpcSaleError::AccountNotActive(status));
    }
    let wallet: i64 = balance.try_get("wallet")?;

    let held: i64 = sqlx::query_scalar(
        "SELECT quantity FROM item_stacks WHERE player_id = $1 AND definition_key = $2 \
            AND definition_version = $3 AND location = 'ITEM_BAG' FOR UPDATE",
    )
    .bind(player_id)
    .bind(content_key)
    .bind(STACK_DEFINITION_VERSION)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(NpcSaleError::NothingToSell)?;
    let sold = quantity.unwrap_or(held);
    if sold > held {
        return Err(NpcSaleError::InsufficientStack {
            available: held,
            requested: sold,
        });
    }
    let total = unit_price.checked_mul(sold).ok_or(NpcSaleError::Overflow)?;
    let wallet_after = wallet.checked_add(total).ok_or(NpcSaleError::Overflow)?;

    apply_stack_consumption_mutation(
        &mut tx,
        &StackConsumptionMutationRequest {
            operation_id,
            player_id,
            mutation_key: "npc_sale:stack".to_owned(),
            definition_key: content_key.to_owned(),
            definition_version: STACK_DEFINITION_VERSION,
            quantity: sold,
            source: "NPC_SALE".to_owned(),
            provenance: json!({"unit_price": unit_price}),
        },
    )
    .await?;
    sqlx::query("UPDATE player_balances SET wallet = $1, updated_at = now() WHERE player_id = $2")
        .bind(wallet_after)
        .bind(player_id)
        .execute(&mut *tx)
        .await?;
    let ledger_id = OperationId::new().as_uuid();
    sqlx::query(
        "INSERT INTO ledger_transactions (id, operation_id, kind, provenance) VALUES ($1, $2, $3, $4)",
    )
    .bind(ledger_id)
    .bind(operation_id)
    .bind(LEDGER_KIND)
    .bind(json!({"content_key": content_key, "quantity": sold, "unit_price": unit_price}))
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

    let receipt = NpcSaleReceiptV1 {
        operation_id,
        player_id,
        content_key: content_key.to_owned(),
        quantity: sold,
        unit_price,
        total,
        wallet_after,
    };
    let payload = serde_json::to_value(&receipt)?;
    let updated = sqlx::query(
        "UPDATE operations SET state = 'COMMITTED', result = $1, committed_at = clock_timestamp() \
         WHERE id = $2 AND player_id = $3 AND state = 'PENDING'",
    )
    .bind(payload.clone())
    .bind(operation_id)
    .bind(player_id)
    .execute(&mut *tx)
    .await?;
    if updated.rows_affected() != 1 {
        return Err(NpcSaleError::StoredOperationIntegrityMismatch);
    }
    sqlx::query(
        "INSERT INTO outbox_events (id, operation_id, topic, payload) VALUES ($1, $2, $3, $4) \
         ON CONFLICT (operation_id, topic) DO NOTHING",
    )
    .bind(OperationId::new().as_uuid())
    .bind(operation_id)
    .bind(OUTBOX_TOPIC)
    .bind(payload)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(receipt)
}

enum Resolution {
    Replay(NpcSaleReceiptV1),
    Pending { operation_id: Uuid, player_id: Uuid },
}

async fn lock_operation(
    tx: &mut Transaction<'_, Postgres>,
    actor: i64,
    key: &str,
    request_hash: &[u8; 32],
) -> Result<Resolution, NpcSaleError> {
    const SELECT: &str = "SELECT id, actor_discord_user_id, player_id, kind, state, policy_version, \
         request_hash, result FROM operations WHERE external_request_key = $1 FOR UPDATE";
    let mut row = sqlx::query(SELECT)
        .bind(key)
        .fetch_optional(&mut **tx)
        .await?;
    if row.is_none() {
        let player_id: Uuid = sqlx::query_scalar(
            "SELECT id FROM players WHERE discord_user_id = $1 AND status <> 'DELETED'",
        )
        .bind(actor)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(NpcSaleError::PlayerNotFound)?;
        sqlx::query(
            "INSERT INTO operations (id, external_request_key, actor_discord_user_id, player_id, \
             kind, state, policy_version, request_hash, rng_root) \
             VALUES ($1, $2, $3, $4, $5, 'PENDING', $6, $7, $8) ON CONFLICT (external_request_key) DO NOTHING",
        )
        .bind(OperationId::new().as_uuid())
        .bind(key)
        .bind(actor)
        .bind(player_id)
        .bind(NPC_SALE_OPERATION_KIND)
        .bind(NPC_SALE_OPERATION_POLICY_VERSION)
        .bind(request_hash.as_slice())
        .bind(RootSeed::generate().as_bytes().as_slice())
        .execute(&mut **tx)
        .await?;
        row = sqlx::query(SELECT)
            .bind(key)
            .fetch_optional(&mut **tx)
            .await?;
    }
    let row = row.ok_or(NpcSaleError::IdempotencyConflict)?;
    let operation_id: Uuid = row.try_get("id")?;
    let stored_player: Option<Uuid> = row.try_get("player_id")?;
    let stored_hash: Vec<u8> = row.try_get("request_hash")?;
    let kind: String = row.try_get("kind")?;
    let policy_version: i32 = row.try_get("policy_version")?;
    let stored_actor: i64 = row.try_get("actor_discord_user_id")?;
    if stored_actor != actor
        || kind != NPC_SALE_OPERATION_KIND
        || policy_version != NPC_SALE_OPERATION_POLICY_VERSION
        || stored_hash.as_slice() != request_hash.as_slice()
    {
        return Err(NpcSaleError::IdempotencyConflict);
    }
    let player_id = stored_player.ok_or(NpcSaleError::StoredOperationIntegrityMismatch)?;
    let state: String = row.try_get("state")?;
    if state == "COMMITTED" {
        let value: Option<serde_json::Value> = row.try_get("result")?;
        let receipt: NpcSaleReceiptV1 =
            serde_json::from_value(value.ok_or(NpcSaleError::StoredOperationIntegrityMismatch)?)?;
        if receipt.operation_id != operation_id || receipt.player_id != player_id {
            return Err(NpcSaleError::StoredOperationIntegrityMismatch);
        }
        return Ok(Resolution::Replay(receipt));
    }
    if state != "PENDING" {
        return Err(NpcSaleError::StoredOperationIntegrityMismatch);
    }
    Ok(Resolution::Pending {
        operation_id,
        player_id,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_hash_separates_item_and_quantity_modes() {
        let all = npc_sale_request_hash_v1("resource.coal", None);
        assert_ne!(all, npc_sale_request_hash_v1("resource.coal", Some(1)));
        assert_ne!(all, npc_sale_request_hash_v1("resource.stone", None));
        assert_ne!(
            npc_sale_request_hash_v1("resource.coal", Some(1)),
            npc_sale_request_hash_v1("resource.coal", Some(2))
        );
    }
}
