//! `/buy`: Normal Shop purchase of registry items (Spec §63, frozen price registry).
//!
//! `WIDE_OR_PER_USER` stock is unbounded. `WEEKLY_LIMITED` stock has a per-player cap of
//! [`SHOP_WEEKLY_ITEM_BUDGET`] Money worth of each item (at least one unit) per Asia/Bangkok week;
//! the spec names no numbers, so the cap is PROPOSED and there is no global stock. Price is the registry `shop_sell_price`; Wallet is charged by
//! the canonical Wallet-spend primitive (one ledger leg) and the item is delivered through the
//! stack-delivery primitive (a full bag routes to the pending-overflow rules).

use blake3::Hasher;
use graphite_economy::{WalletSpendError, WalletSpendRequest, apply_wallet_spend};
use graphite_items::{
    StackDeliveryMutationError, StackDeliveryMutationRequest, apply_stack_delivery_mutation,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{PgPool, Postgres, Transaction};
use thiserror::Error;
use uuid::Uuid;

use crate::enchant_book::enchant_is_composed;
use crate::fishing_book_delivery::issue_finished_book;
use crate::request_operation::{
    RequestOperationError, RequestResolution, finalize_request_operation, lock_request_operation,
};
use crate::{
    CanonicalEnchant, FishingDirectBookDeliveryError, canonical_book_appraisal,
    enchant_catalog_policy,
};

pub const BLANK_ENCHANT_BOOK_KEY: &str = "enchant.book.blank";
const BOOK_KEY_PREFIX: &str = "enchant.book.";
pub const SHOP_BUY_OPERATION_KIND: &str = "SHOP_BUY";
pub const SHOP_BUY_OPERATION_POLICY_VERSION: i32 = 1;
/// PROPOSED weekly Money worth of each limited item one player may buy.
pub const SHOP_WEEKLY_ITEM_BUDGET: i64 = 100_000;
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
    /// The Enchant Book that was bought, if it was one.
    #[serde(default)]
    pub book_id: Option<Uuid>,
}

#[derive(Debug, Error)]
pub enum ShopBuyError {
    #[error(
        "your Item Bag is full and earlier items still wait for space; sell something, or get more slots with `/storage`"
    )]
    ItemBagFull,
    #[error("quantity must be within 1..={SHOP_BUY_MAX_QUANTITY}")]
    InvalidQuantity,
    #[error("the Shop does not sell this item")]
    NotForSale,
    #[error("weekly limit for this item reached; {remaining} left until Monday 00:00 GMT+7")]
    WeeklyLimit { remaining: i64 },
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
    #[error(transparent)]
    Book(#[from] FishingDirectBookDeliveryError),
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

/// Reads "luck of the sea" or a stored key such as "LUCK_OF_THE_SEA".
#[must_use]
pub fn parse_enchant_name(text: &str) -> Option<CanonicalEnchant> {
    let words: Vec<&str> = text.split(['_', ' ']).filter(|w| !w.is_empty()).collect();
    CanonicalEnchant::from_persisted_key(&words.join("_").to_ascii_uppercase())
}

/// The Normal Shop price of an Enchant Book: its canonical appraisal, Levels I-V only (Spec Shop
/// books). `None` for loot-only enchants and for enchants no live activity uses yet.
#[must_use]
pub fn shop_book_price(enchant: CanonicalEnchant, level: u8) -> Option<i64> {
    let policy = enchant_catalog_policy(enchant);
    let sold = (1..=policy.normal_shop_max_book_level?).contains(&level)
        && ["ARMOR", "SWORD", "PICKAXE", "FISHING_ROD"]
            .into_iter()
            .any(|category| enchant_is_composed(category, enchant));
    if !sold {
        return None;
    }
    Some(
        canonical_book_appraisal(policy.appraisal_class, level)
            .ok()?
            .value,
    )
}

/// Everything the Shop sells except Enchant Books: name, price and whether it is weekly limited.
pub async fn shop_goods_v1(pool: &PgPool) -> Result<Vec<(String, i64, bool)>, sqlx::Error> {
    sqlx::query_as(
        "SELECT c.display_name, p.shop_sell_price, p.shop_stock_policy = 'WEEKLY_LIMITED' \
           FROM active_content_registry a \
           JOIN content_catalog_entries c ON c.policy_version = a.version \
           JOIN npc_price_entries p ON p.policy_version = c.policy_version \
            AND p.content_key = c.content_key \
          WHERE p.normal_shop_allowed ORDER BY p.shop_sell_price, c.display_name",
    )
    .fetch_all(pool)
    .await
}

/// The enchants the Shop sells books of, as players write them.
#[must_use]
pub fn shop_book_names() -> Vec<String> {
    CanonicalEnchant::ALL
        .into_iter()
        .filter(|enchant| shop_book_price(*enchant, 1).is_some())
        .map(|enchant| {
            enchant
                .persisted_key()
                .replace('_', " ")
                .to_ascii_lowercase()
        })
        .collect()
}

/// Reads "Efficiency II", "efficiency 2" or a stored book key.
fn parse_shop_book(text: &str) -> Option<(CanonicalEnchant, u8)> {
    let text = text.strip_prefix(BOOK_KEY_PREFIX).unwrap_or(text);
    let (name, level) = text.rsplit_once(['.', ' '])?;
    let level = match level {
        "i" | "1" => 1,
        "ii" | "2" => 2,
        "iii" | "3" => 3,
        "iv" | "4" => 4,
        "v" | "5" => 5,
        _ => return None,
    };
    Some((
        parse_enchant_name(name.trim().trim_end_matches(" book"))?,
        level,
    ))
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
    let book = parse_shop_book(&normalized).filter(|_| row.is_none());
    let (content_key, unit_price, stock_policy) = match (row, book) {
        (Some((key, price, policy)), _) => (key, price, policy),
        // PROPOSED: books are weekly limited like other scarce stock, which allows one of each
        // enchant and level a week at these prices.
        (None, Some((enchant, level))) => (
            format!(
                "{BOOK_KEY_PREFIX}{}.{level}",
                enchant.persisted_key().to_ascii_lowercase()
            ),
            shop_book_price(enchant, level),
            "WEEKLY_LIMITED".to_owned(),
        ),
        (None, None) => return Err(ShopBuyError::NotForSale),
    };
    let unit_price = unit_price.ok_or(ShopBuyError::NotForSale)?;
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
    // Both checks run after the Wallet spend took the balance lock, so concurrent buys cannot both
    // pass. A rejected purchase drops the transaction, undoing the spend.
    if crate::pending_claim::item_bag_overflows(&mut tx, player_id).await? {
        return Err(ShopBuyError::ItemBagFull);
    }
    if stock_policy != "WIDE_OR_PER_USER" {
        let bought: i64 = sqlx::query_scalar(
            "SELECT COALESCE(SUM((result->>'quantity')::BIGINT), 0)::BIGINT FROM operations \
              WHERE player_id = $1 AND kind = $2 AND state = 'COMMITTED' \
                AND result->>'content_key' = $3 AND committed_at >= \
                    date_trunc('week', now() AT TIME ZONE 'Asia/Bangkok') AT TIME ZONE 'Asia/Bangkok'",
        )
        .bind(player_id)
        .bind(SHOP_BUY_OPERATION_KIND)
        .bind(&content_key)
        .fetch_one(&mut *tx)
        .await?;
        let remaining = (SHOP_WEEKLY_ITEM_BUDGET / unit_price.max(1)).max(1) - bought;
        if quantity > remaining {
            return Err(ShopBuyError::WeeklyLimit {
                remaining: remaining.max(0),
            });
        }
    }
    let mut book_id = None;
    let delivered_pending = match book {
        Some(book) => {
            let mut pending = false;
            for index in 0..quantity {
                let delivery = issue_finished_book(
                    &mut tx,
                    operation_id,
                    player_id,
                    format!("shop_buy:book:{index}"),
                    book,
                    SHOP_BUY_OPERATION_KIND,
                    json!({"unit_price": unit_price}),
                )
                .await?;
                pending |= delivery.pending;
                book_id = Some(delivery.item_instance_id);
            }
            pending
        }
        None => {
            apply_stack_delivery_mutation(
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
            .await?
            .pending
        }
    };
    let receipt = ShopBuyReceiptV1 {
        operation_id,
        player_id,
        content_key,
        quantity,
        unit_price,
        total,
        wallet_after: spend.wallet_after,
        delivered_pending,
        book_id,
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
    fn books_cost_their_level_multiple_and_loot_only_books_are_not_sold() {
        use CanonicalEnchant as E;
        assert_eq!(
            [1, 2, 3, 4, 5, 6].map(|level| shop_book_price(E::Efficiency, level)),
            [
                Some(60_000),
                Some(105_000),
                Some(180_000),
                Some(315_000),
                Some(540_000),
                None
            ]
        );
        assert_eq!(shop_book_price(E::BaitRack, 4), None);
        assert_eq!(shop_book_price(E::Mending, 1), None);
        assert_eq!(shop_book_price(E::Master, 1), None);
        assert_eq!(shop_book_price(E::Stabilize, 1), Some(120_000));
        assert_eq!(
            parse_shop_book("luck of the sea iii"),
            Some((E::LuckOfTheSea, 3))
        );
        assert_eq!(
            parse_shop_book("enchant.book.efficiency.2"),
            Some((E::Efficiency, 2))
        );
        assert_eq!(parse_shop_book("efficiency vi"), None);
    }

    #[test]
    fn request_hash_separates_item_and_quantity() {
        let base = shop_buy_request_hash_v1("resource.coal", 1);
        assert_ne!(base, shop_buy_request_hash_v1("resource.coal", 2));
        assert_ne!(base, shop_buy_request_hash_v1("resource.stone", 1));
    }
}
