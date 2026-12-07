//! `/buy`: Normal Shop purchase of wide-stock registry items (Spec §63, frozen price registry).
//!
//! Only `WIDE_OR_PER_USER` stock is sold: it is "effectively unbounded or per-user supplied". Items
//! with `WEEKLY_LIMITED` stock need a global weekly stock and per-player cap whose numbers the spec
//! does not give, so they fail closed. Price is the registry `shop_sell_price`; Wallet is charged by
//! the canonical Wallet-spend primitive (one ledger leg) and the item is delivered through the
//! stack-delivery primitive (a full bag routes to the pending-overflow rules).

use blake3::Hasher;
use graphite_economy::{WalletSpendError, WalletSpendRequest, apply_wallet_spend};
use graphite_items::{
    StackDeliveryMutationError, StackDeliveryMutationRequest, apply_stack_delivery_mutation,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{Postgres, Transaction};
use thiserror::Error;
use uuid::Uuid;

use crate::request_operation::{
    RequestOperationError, RequestResolution, finalize_request_operation, lock_request_operation,
};

pub const SHOP_BUY_OPERATION_KIND: &str = "SHOP_BUY";
pub const SHOP_BUY_OPERATION_POLICY_VERSION: i32 = 1;
/// PROPOSED per-request ceiling (the spec defines none); keeps one receipt bounded.
pub const SHOP_BUY_MAX_QUANTITY: i64 = 1_000;
const STACK_DEFINITION_VERSION: i32 = 1;
const OUTBOX_TOPIC: &str = "shop_buy.committed";

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ShopBuyReceiptV1 {
    pub operation_id: Uuid,
    pub player_id: Uuid,
    pub content_key: String,
    pub quantity: i64,
    pub unit_price: i64,
    pub total: i64,
    pub wallet_after: i64,
    pub delivered_pending: bool,
}

#[derive(Debug, Error)]
pub enum ShopBuyError {
    #[error("quantity must be within 1..={SHOP_BUY_MAX_QUANTITY}")]
    InvalidQuantity,
    #[error("the Shop does not sell this item")]
    NotForSale,
    #[error("this item has limited weekly stock, which is not available yet")]
    LimitedStockUnavailable,
    #[error("Discord snowflake is outside the signed database range")]
    SnowflakeOutOfRange,
    #[error("arithmetic overflow")]
    Overflow,
    #[error(transparent)]
    Operation(#[from] RequestOperationError),
    #[error(transparent)]
    Wallet(#[from] WalletSpendError),
    #[error(transparent)]
    Stack(#[from] StackDeliveryMutationError),
    #[error("serialization failed: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("database error: {0}")]
    Database(Box<sqlx::Error>),
}

impl From<sqlx::Error> for ShopBuyError {
    fn from(value: sqlx::Error) -> Self {
        Self::Database(Box::new(value))
    }
}

#[must_use]
pub fn shop_buy_request_hash_v1(content_key: &str, quantity: i64) -> [u8; 32] {
    let mut hasher = Hasher::new();
    hasher.update(b"graphite.operation.shop-buy.v1\0");
    hasher.update(content_key.as_bytes());
    hasher.update(&[0]);
    hasher.update(&quantity.to_be_bytes());
    *hasher.finalize().as_bytes()
}

pub async fn commit_shop_buy_request_v1(
    mut tx: Transaction<'_, Postgres>,
    discord_user_id: u64,
    external_request_key: &str,
    item_text: &str,
    quantity: i64,
) -> Result<ShopBuyReceiptV1, ShopBuyError> {
    if !(1..=SHOP_BUY_MAX_QUANTITY).contains(&quantity) {
        return Err(ShopBuyError::InvalidQuantity);
    }
    let actor = i64::try_from(discord_user_id).map_err(|_| ShopBuyError::SnowflakeOutOfRange)?;
    let normalized = item_text.trim().to_ascii_lowercase();
    let row: Option<(String, Option<i64>, String)> = sqlx::query_as(
        "SELECT c.content_key, p.shop_sell_price, p.shop_stock_policy \
           FROM active_content_registry a \
           JOIN content_catalog_entries c ON c.policy_version = a.version \
           JOIN npc_price_entries p ON p.policy_version = c.policy_version \
            AND p.content_key = c.content_key \
          WHERE (c.content_key = $1 OR lower(c.display_name) = $1) AND p.normal_shop_allowed \
          ORDER BY (c.content_key = $1) DESC, c.content_key LIMIT 1",
    )
    .bind(&normalized)
    .fetch_optional(&mut *tx)
    .await?;
    let (content_key, unit_price, stock_policy) = row.ok_or(ShopBuyError::NotForSale)?;
    let unit_price = unit_price.ok_or(ShopBuyError::NotForSale)?;
    if stock_policy != "WIDE_OR_PER_USER" {
        return Err(ShopBuyError::LimitedStockUnavailable);
    }
    let request_hash = shop_buy_request_hash_v1(&content_key, quantity);
    let (operation_id, player_id) = match lock_request_operation::<ShopBuyReceiptV1>(
        &mut tx,
        actor,
        external_request_key,
        SHOP_BUY_OPERATION_KIND,
        SHOP_BUY_OPERATION_POLICY_VERSION,
        &request_hash,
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

    let total = unit_price
        .checked_mul(quantity)
        .ok_or(ShopBuyError::Overflow)?;
    let spend = apply_wallet_spend(
        &mut tx,
        &WalletSpendRequest {
            operation_id,
            player_id,
            amount: total,
            source: "SHOP_BUY".to_owned(),
            provenance: json!({"content_key": content_key, "quantity": quantity, "unit_price": unit_price}),
        },
    )
    .await?;
    let delivery = apply_stack_delivery_mutation(
        &mut tx,
        &StackDeliveryMutationRequest {
            operation_id,
            player_id,
            mutation_key: "shop_buy:stack".to_owned(),
            definition_key: content_key.clone(),
            definition_version: STACK_DEFINITION_VERSION,
            quantity,
            source: "SHOP_BUY".to_owned(),
            provenance: json!({"unit_price": unit_price}),
        },
    )
    .await?;
    let receipt = ShopBuyReceiptV1 {
        operation_id,
        player_id,
        content_key,
        quantity,
        unit_price,
        total,
        wallet_after: spend.wallet_after,
        delivered_pending: delivery.pending,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_hash_separates_item_and_quantity() {
        let base = shop_buy_request_hash_v1("resource.coal", 1);
        assert_ne!(base, shop_buy_request_hash_v1("resource.coal", 2));
        assert_ne!(base, shop_buy_request_hash_v1("resource.stone", 1));
    }
}
