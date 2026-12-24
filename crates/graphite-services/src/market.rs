//! Fixed-price player Market for stackable registry resources and equipment (Spec §56).
//!
//! Listing moves units out of the Item Bag into the listing (escrow) and charges a non-refundable
//! 0.25% fee on canonical appraisal. Buying fills partially, pays the seller's Wallet from the
//! buyer's Wallet with one ledger transaction and delivers to the buyer. Cancelling charges 8/4/1%
//! of the remaining appraisal by listing age, after a one-hour lock, and never within ten minutes of
//! a death-risk expedition; expired listings return without fee. Market prices are never used as
//! appraisal. Duration, rounding and the price ceiling are PROPOSED (`docs/PLAN_DEVIATIONS.md`).
//! Equipment is listed whole by its item number; fish never change hands (Spec §20).

use blake3::Hasher;
use graphite_core::{Money, OperationId};
use graphite_economy::{WalletSpendError, WalletSpendRequest, apply_wallet_spend, spendable_money};
use graphite_items::{
    StackConsumptionMutationError, StackConsumptionMutationRequest, StackDeliveryMutationError,
    StackDeliveryMutationRequest, apply_stack_consumption_mutation, apply_stack_delivery_mutation,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{PgPool, Postgres, Row, Transaction, postgres::PgRow};
use thiserror::Error;
use uuid::Uuid;

use crate::request_operation::{
    RequestOperationError, RequestResolution, child_operation, close_child_operation,
    finalize_request_operation, lock_request_operation,
};
use crate::unique_transfer::{
    Escrow, UniqueTransferError, deliver_from_escrow, lock_transferable, move_to_escrow,
    parse_item_id, return_from_escrow,
};

pub const MARKET_OPERATION_POLICY_VERSION: i32 = 1;
pub const MARKET_LISTING_FEE_BP: u32 = 25;
/// What the Market takes of every sale (Appendix A: 2.25%).
const MARKET_SALE_FEE_BP: u32 = 225;
pub const MARKET_LISTING_DURATION_HOURS: i32 = 168;
pub const MARKET_MAX_PRICE_APPRAISAL_MULTIPLE: i64 = 10;
pub const MARKET_MAX_ACTIVE_LISTINGS: i64 = 20;
const STACK_DEFINITION_VERSION: i32 = 1;
const CANCEL_LOCK_SECONDS: i64 = 3_600;
const RELIST_COOLDOWN_SECONDS: i32 = 1_800;
const EXPEDITION_LOCK_SECONDS: i32 = 600;

#[derive(Debug, Error)]
pub enum MarketError {
    #[error(
        "your Item Bag is full and earlier items still wait for space; sell something, or get more slots with `/storage`"
    )]
    ItemBagFull,
    #[error("your account does not exist")]
    PlayerNotFound,
    #[error("your account (or the seller's) is not active")]
    AccountNotActive,
    #[error("that item cannot be listed on the Market")]
    NotListable,
    #[error("quantity and price must be positive")]
    InvalidAmount,
    #[error("the unit price may be at most {max} Money for this item")]
    PriceAboveCeiling { max: i64 },
    #[error("you already have the maximum number of active listings")]
    TooManyListings,
    #[error("you cancelled this item recently; relisting is possible in {seconds}s")]
    RelistCooldown { seconds: i64 },
    #[error("that listing is not available")]
    ListingUnavailable,
    #[error("you cannot buy your own listing")]
    SelfBuy,
    #[error("only {available} units are left")]
    NotEnoughListed { available: i64 },
    #[error("this listing cannot be cancelled for another {seconds}s")]
    CancelLocked { seconds: i64 },
    #[error("listings cannot be cancelled within 10 minutes of a mining expedition")]
    RecentExpedition,
    #[error("you need {required} Money in your Wallet but have {available}")]
    InsufficientWallet { available: i64, required: i64 },
    #[error("Discord snowflake is outside the signed database range")]
    SnowflakeOutOfRange,
    #[error("arithmetic overflow")]
    Overflow,
    #[error(transparent)]
    Operation(#[from] RequestOperationError),
    #[error(transparent)]
    Wallet(#[from] WalletSpendError),
    #[error(transparent)]
    Consumption(#[from] StackConsumptionMutationError),
    #[error("equipment is listed one at a time")]
    OneAtATime,
    #[error(transparent)]
    Delivery(#[from] StackDeliveryMutationError),
    #[error(transparent)]
    Unique(#[from] UniqueTransferError),
    #[error("serialization failed: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("database error: {0}")]
    Database(Box<sqlx::Error>),
}

impl From<sqlx::Error> for MarketError {
    fn from(value: sqlx::Error) -> Self {
        Self::Database(Box::new(value))
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct MarketListReceiptV1 {
    pub operation_id: Uuid,
    pub player_id: Uuid,
    pub number: i64,
    pub content_key: String,
    pub quantity: i64,
    pub unit_price: i64,
    pub fee: i64,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct MarketBuyReceiptV1 {
    pub operation_id: Uuid,
    pub player_id: Uuid,
    pub number: i64,
    pub content_key: String,
    pub quantity: i64,
    pub total: i64,
    pub wallet_after: i64,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct MarketCancelReceiptV1 {
    pub operation_id: Uuid,
    pub player_id: Uuid,
    pub number: i64,
    pub content_key: String,
    pub returned: i64,
    pub fee: i64,
    pub expired: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MarketListingView {
    pub number: i64,
    pub content_key: String,
    /// Level, roll, enchants and durability of a listed piece of equipment.
    pub label: Option<String>,
    pub quantity_remaining: i64,
    pub unit_price: i64,
    pub own: bool,
    pub expired: bool,
}

/// Cancellation fee rate by listing age.
#[must_use]
pub const fn market_cancel_fee_bp(age_seconds: i64) -> u32 {
    if age_seconds < 24 * 3_600 {
        800
    } else if age_seconds < 72 * 3_600 {
        400
    } else {
        100
    }
}

fn fee(unit_appraisal: i64, quantity: i64, basis_points: u32) -> Result<i64, MarketError> {
    let value = unit_appraisal
        .checked_mul(quantity)
        .ok_or(MarketError::Overflow)?;
    Money::new(value)
        .ok()
        .and_then(|money| money.ceil_basis_points(basis_points).ok())
        .map(Money::get)
        .ok_or(MarketError::Overflow)
}

/// The fee on a sale, paid from what the buyer paid and rounded up. The seller of even one Money
/// receives something.
fn sale_fee(total: i64) -> Result<i64, MarketError> {
    Ok(fee(total, 1, MARKET_SALE_FEE_BP)?.min(total.saturating_sub(1)))
}

fn request_hash(kind: &str, parts: &[&[u8]]) -> [u8; 32] {
    let mut hasher = Hasher::new();
    hasher.update(b"graphite.operation.market.v1\0");
    hasher.update(kind.as_bytes());
    for part in parts {
        hasher.update(&(part.len() as u64).to_be_bytes());
        hasher.update(part);
    }
    *hasher.finalize().as_bytes()
}

fn actor_of(discord_user_id: u64) -> Result<i64, MarketError> {
    i64::try_from(discord_user_id).map_err(|_| MarketError::SnowflakeOutOfRange)
}

/// Locks player and balance rows in id order and returns `(id, active, wallet)`.
///
/// `FOR NO KEY UPDATE` on purpose: each buyer already holds a key-share lock on its own player row
/// through its `operations` foreign key, so `FOR UPDATE` deadlocks two simultaneous cross-buys.
async fn lock_balances(
    tx: &mut Transaction<'_, Postgres>,
    players: &[Uuid],
) -> Result<Vec<(Uuid, bool, i64)>, MarketError> {
    let rows = sqlx::query(
        "SELECT p.id, p.status, b.wallet FROM players p JOIN player_balances b ON b.player_id = p.id \
          WHERE p.id = ANY($1) ORDER BY p.id FOR NO KEY UPDATE OF p, b",
    )
    .bind(players)
    .fetch_all(&mut **tx)
    .await?;
    rows.iter()
        .map(|row| {
            Ok((
                row.try_get("id")?,
                row.try_get::<String, _>("status")? == "ACTIVE",
                row.try_get("wallet")?,
            ))
        })
        .collect()
}

async fn charge(
    tx: &mut Transaction<'_, Postgres>,
    operation_id: Uuid,
    player_id: Uuid,
    wallet: i64,
    amount: i64,
    source: &str,
) -> Result<(), MarketError> {
    if amount == 0 {
        return Ok(());
    }
    if wallet < amount && spendable_money(tx, player_id).await? < amount {
        return Err(MarketError::InsufficientWallet {
            available: wallet,
            required: amount,
        });
    }
    apply_wallet_spend(
        tx,
        &WalletSpendRequest {
            operation_id,
            player_id,
            amount,
            source: source.to_owned(),
            provenance: json!({"market": source}),
        },
    )
    .await?;
    Ok(())
}

/// What a listing holds, resolved once per request.
struct Goods {
    content_key: String,
    definition_version: i32,
    appraisal: i64,
    label: Option<String>,
}

pub async fn commit_market_list_request_v1(
    mut tx: Transaction<'_, Postgres>,
    discord_user_id: u64,
    external_request_key: &str,
    item_text: &str,
    quantity: i64,
    unit_price: i64,
) -> Result<MarketListReceiptV1, MarketError> {
    if quantity <= 0 || unit_price <= 0 {
        return Err(MarketError::InvalidAmount);
    }
    let item_id = parse_item_id(item_text);
    if item_id.is_some() && quantity != 1 {
        return Err(MarketError::OneAtATime);
    }
    let content_key: String = match item_id {
        Some(id) => id.to_string(),
        None => sqlx::query_scalar(
            "SELECT c.content_key FROM active_content_registry a \
               JOIN content_catalog_entries c ON c.policy_version = a.version \
              WHERE c.content_key = $1 OR lower(c.display_name) = $1 \
              ORDER BY (c.content_key = $1) DESC, c.content_key LIMIT 1",
        )
        .bind(item_text.trim().to_ascii_lowercase())
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(MarketError::NotListable)?,
    };
    let hash = request_hash(
        "list",
        &[
            content_key.as_bytes(),
            &quantity.to_be_bytes(),
            &unit_price.to_be_bytes(),
        ],
    );
    let (operation_id, player_id) = match lock_request_operation::<MarketListReceiptV1>(
        &mut tx,
        actor_of(discord_user_id)?,
        external_request_key,
        "MARKET_LIST",
        MARKET_OPERATION_POLICY_VERSION,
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
    // Lock order: balance, then listings, then the item stack.
    let balances = lock_balances(&mut tx, &[player_id]).await?;
    let &(_, active, wallet) = balances.first().ok_or(MarketError::PlayerNotFound)?;
    if !active {
        return Err(MarketError::AccountNotActive);
    }
    let listed: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM market_listings WHERE seller_id = $1 AND state = 'ACTIVE'",
    )
    .bind(player_id)
    .fetch_one(&mut *tx)
    .await?;
    if listed >= MARKET_MAX_ACTIVE_LISTINGS {
        return Err(MarketError::TooManyListings);
    }
    let goods = match item_id {
        Some(id) => {
            let item = lock_transferable(&mut tx, player_id, id).await?;
            Goods {
                content_key: item.definition_key,
                definition_version: item.definition_version,
                appraisal: item.appraisal,
                label: Some(item.label),
            }
        }
        None => Goods {
            // Only stackable definitions with a canonical appraisal are listable: fees need it.
            appraisal: sqlx::query_scalar(
                "SELECT p.canonical_appraisal FROM active_content_registry a \
                   JOIN npc_price_entries p ON p.policy_version = a.version \
                   JOIN item_definition_versions d ON d.key = p.content_key AND d.version = $2 AND d.stackable \
                  WHERE p.content_key = $1 AND p.canonical_appraisal > 0",
            )
            .bind(&content_key)
            .bind(STACK_DEFINITION_VERSION)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(MarketError::NotListable)?,
            content_key,
            definition_version: STACK_DEFINITION_VERSION,
            label: None,
        },
    };
    let max = goods
        .appraisal
        .saturating_mul(MARKET_MAX_PRICE_APPRAISAL_MULTIPLE);
    if unit_price > max {
        return Err(MarketError::PriceAboveCeiling { max });
    }
    let cooldown: Option<i64> = sqlx::query_scalar(
        "SELECT CEIL(EXTRACT(EPOCH FROM (MAX(closed_at) + make_interval(secs => $3) - clock_timestamp())))::BIGINT \
           FROM market_listings WHERE seller_id = $1 AND state = 'CANCELLED' \
            AND CASE WHEN $4::UUID IS NULL THEN definition_key = $2 ELSE item_instance_id = $4 END",
    )
    .bind(player_id)
    .bind(&goods.content_key)
    .bind(f64::from(RELIST_COOLDOWN_SECONDS))
    .bind(item_id)
    .fetch_one(&mut *tx)
    .await?;
    if let Some(seconds) = cooldown.filter(|seconds| *seconds > 0) {
        return Err(MarketError::RelistCooldown { seconds });
    }
    let listing_fee = fee(goods.appraisal, quantity, MARKET_LISTING_FEE_BP)?;
    charge(
        &mut tx,
        operation_id,
        player_id,
        wallet,
        listing_fee,
        "MARKET_LISTING_FEE",
    )
    .await?;
    match item_id {
        Some(id) => move_to_escrow(&mut tx, player_id, id, Escrow::Market).await?,
        None => {
            apply_stack_consumption_mutation(
                &mut tx,
                &StackConsumptionMutationRequest {
                    operation_id,
                    player_id,
                    mutation_key: "market:escrow".to_owned(),
                    definition_key: goods.content_key.clone(),
                    definition_version: goods.definition_version,
                    quantity,
                    source: "MARKET_ESCROW".to_owned(),
                    provenance: json!({"unit_price": unit_price}),
                },
            )
            .await?;
        }
    }
    let number: i64 = sqlx::query_scalar(
        "INSERT INTO market_listings (id, seller_id, definition_key, definition_version, \
         quantity_remaining, unit_price, unit_appraisal, expires_at, item_instance_id, label) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, clock_timestamp() + make_interval(hours => $8), $9, $10) \
         RETURNING number",
    )
    .bind(OperationId::new().as_uuid())
    .bind(player_id)
    .bind(&goods.content_key)
    .bind(goods.definition_version)
    .bind(quantity)
    .bind(unit_price)
    .bind(goods.appraisal)
    .bind(MARKET_LISTING_DURATION_HOURS)
    .bind(item_id)
    .bind(&goods.label)
    .fetch_one(&mut *tx)
    .await?;
    let receipt = MarketListReceiptV1 {
        operation_id,
        player_id,
        number,
        content_key: goods.content_key,
        quantity,
        unit_price,
        fee: listing_fee,
    };
    finalize_request_operation(
        &mut tx,
        operation_id,
        player_id,
        "market.listed",
        &serde_json::to_value(&receipt)?,
    )
    .await?;
    tx.commit().await?;
    Ok(receipt)
}

pub async fn commit_market_buy_request_v1(
    mut tx: Transaction<'_, Postgres>,
    discord_user_id: u64,
    external_request_key: &str,
    number: i64,
    quantity: i64,
) -> Result<MarketBuyReceiptV1, MarketError> {
    if quantity <= 0 {
        return Err(MarketError::InvalidAmount);
    }
    let hash = request_hash("buy", &[&number.to_be_bytes(), &quantity.to_be_bytes()]);
    let (operation_id, player_id) = match lock_request_operation::<MarketBuyReceiptV1>(
        &mut tx,
        actor_of(discord_user_id)?,
        external_request_key,
        "MARKET_BUY",
        MARKET_OPERATION_POLICY_VERSION,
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
    // The seller is immutable, so it can be read before locking to order the balance locks.
    let seller_id: Uuid =
        sqlx::query_scalar("SELECT seller_id FROM market_listings WHERE number = $1")
            .bind(number)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(MarketError::ListingUnavailable)?;
    if seller_id == player_id {
        return Err(MarketError::SelfBuy);
    }
    let balances = lock_balances(&mut tx, &[player_id, seller_id]).await?;
    if balances.len() != 2 || balances.iter().any(|(_, active, _)| !active) {
        return Err(MarketError::AccountNotActive);
    }
    let wallet = balances
        .iter()
        .find(|(id, _, _)| *id == player_id)
        .map(|(_, _, wallet)| *wallet)
        .ok_or(MarketError::PlayerNotFound)?;
    if crate::pending_claim::item_bag_overflows(&mut tx, player_id).await? {
        return Err(MarketError::ItemBagFull);
    }
    let listing = sqlx::query(
        "SELECT id, definition_key, definition_version, quantity_remaining, unit_price, item_instance_id \
           FROM market_listings WHERE number = $1 AND state = 'ACTIVE' AND expires_at > clock_timestamp() \
          FOR UPDATE",
    )
    .bind(number)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(MarketError::ListingUnavailable)?;
    let listing_id: Uuid = listing.try_get("id")?;
    let content_key: String = listing.try_get("definition_key")?;
    let available: i64 = listing.try_get("quantity_remaining")?;
    if quantity > available {
        return Err(MarketError::NotEnoughListed { available });
    }
    let total = listing
        .try_get::<i64, _>("unit_price")?
        .checked_mul(quantity)
        .ok_or(MarketError::Overflow)?;
    if wallet < total {
        return Err(MarketError::InsufficientWallet {
            available: wallet,
            required: total,
        });
    }
    let fee = sale_fee(total)?;
    let proceeds = total - fee;
    for (id, delta) in [(player_id, -total), (seller_id, proceeds)] {
        sqlx::query(
            "UPDATE player_balances SET wallet = wallet + $2, updated_at = now() WHERE player_id = $1",
        )
        .bind(id)
        .bind(delta)
        .execute(&mut *tx)
        .await?;
    }
    let ledger_id = OperationId::new().as_uuid();
    sqlx::query(
        "INSERT INTO ledger_transactions (id, operation_id, kind, provenance) VALUES ($1, $2, 'MARKET_SALE', $3)",
    )
    .bind(ledger_id)
    .bind(operation_id)
    .bind(json!({"listing": number, "quantity": quantity, "total": total, "fee": fee}))
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO ledger_postings (transaction_id, sequence, player_id, account_kind, amount) \
         VALUES ($1, 0, $2, 'WALLET', $3), ($1, 1, $4, 'WALLET', $5)",
    )
    .bind(ledger_id)
    .bind(player_id)
    .bind(-total)
    .bind(seller_id)
    .bind(proceeds)
    .execute(&mut *tx)
    .await?;
    if fee > 0 {
        sqlx::query(
            "INSERT INTO ledger_postings (transaction_id, sequence, account_kind, amount) \
             VALUES ($1, 2, 'SYSTEM', $2)",
        )
        .bind(ledger_id)
        .bind(fee)
        .execute(&mut *tx)
        .await?;
    }
    sqlx::query(
        "UPDATE market_listings SET quantity_remaining = quantity_remaining - $2, \
           state = CASE WHEN quantity_remaining = $2 THEN 'SOLD' ELSE state END, \
           closed_at = CASE WHEN quantity_remaining = $2 THEN clock_timestamp() END \
         WHERE id = $1",
    )
    .bind(listing_id)
    .bind(quantity)
    .execute(&mut *tx)
    .await?;
    if let Some(item_id) = listing.try_get::<Option<Uuid>, _>("item_instance_id")? {
        deliver_from_escrow(
            &mut tx,
            operation_id,
            item_id,
            Escrow::Market,
            seller_id,
            player_id,
        )
        .await?;
    } else {
        apply_stack_delivery_mutation(
            &mut tx,
            &StackDeliveryMutationRequest {
                operation_id,
                player_id,
                mutation_key: "market:delivery".to_owned(),
                definition_key: content_key.clone(),
                definition_version: listing.try_get("definition_version")?,
                quantity,
                source: "MARKET_BUY".to_owned(),
                provenance: json!({"listing": number}),
            },
        )
        .await?;
    }
    let receipt = MarketBuyReceiptV1 {
        operation_id,
        player_id,
        number,
        content_key,
        quantity,
        total,
        wallet_after: wallet - total,
    };
    finalize_request_operation(
        &mut tx,
        operation_id,
        player_id,
        "market.bought",
        &serde_json::to_value(&receipt)?,
    )
    .await?;
    tx.commit().await?;
    Ok(receipt)
}

/// Cancels an own active listing, or reclaims an expired one without fee or lock.
pub async fn commit_market_cancel_request_v1(
    mut tx: Transaction<'_, Postgres>,
    discord_user_id: u64,
    external_request_key: &str,
    number: i64,
) -> Result<MarketCancelReceiptV1, MarketError> {
    let hash = request_hash("cancel", &[&number.to_be_bytes()]);
    let (operation_id, player_id) = match lock_request_operation::<MarketCancelReceiptV1>(
        &mut tx,
        actor_of(discord_user_id)?,
        external_request_key,
        "MARKET_CANCEL",
        MARKET_OPERATION_POLICY_VERSION,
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
    let balances = lock_balances(&mut tx, &[player_id]).await?;
    let &(_, active, wallet) = balances.first().ok_or(MarketError::PlayerNotFound)?;
    if !active {
        return Err(MarketError::AccountNotActive);
    }
    let listing = sqlx::query(
        "SELECT id, definition_key, definition_version, quantity_remaining, unit_appraisal, item_instance_id, \
                expires_at <= clock_timestamp() AS expired, \
                FLOOR(EXTRACT(EPOCH FROM (clock_timestamp() - created_at)))::BIGINT AS age_seconds \
           FROM market_listings WHERE number = $1 AND seller_id = $2 AND state = 'ACTIVE' FOR UPDATE",
    )
    .bind(number)
    .bind(player_id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(MarketError::ListingUnavailable)?;
    let expired: bool = listing.try_get("expired")?;
    let quantity: i64 = listing.try_get("quantity_remaining")?;
    let content_key: String = listing.try_get("definition_key")?;
    let mut cancel_fee = 0;
    if !expired {
        let age: i64 = listing.try_get("age_seconds")?;
        if age < CANCEL_LOCK_SECONDS {
            return Err(MarketError::CancelLocked {
                seconds: CANCEL_LOCK_SECONDS - age,
            });
        }
        // Surface expeditions carry no death risk.
        let recent: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM operations WHERE player_id = $1 AND kind = 'MANUAL_MINING' \
               AND state = 'COMMITTED' AND committed_at > clock_timestamp() - make_interval(secs => $2) \
               AND (result->>'depth_index')::INT > 0)",
        )
        .bind(player_id)
        .bind(f64::from(EXPEDITION_LOCK_SECONDS))
        .fetch_one(&mut *tx)
        .await?;
        if recent {
            return Err(MarketError::RecentExpedition);
        }
        cancel_fee = fee(
            listing.try_get("unit_appraisal")?,
            quantity,
            market_cancel_fee_bp(age),
        )?;
        charge(
            &mut tx,
            operation_id,
            player_id,
            wallet,
            cancel_fee,
            "MARKET_CANCEL_FEE",
        )
        .await?;
    }
    return_listing(
        &mut tx,
        operation_id,
        player_id,
        number,
        if expired { "RETURNED" } else { "CANCELLED" },
        &listing,
    )
    .await?;
    let receipt = MarketCancelReceiptV1 {
        operation_id,
        player_id,
        number,
        content_key,
        returned: quantity,
        fee: cancel_fee,
        expired,
    };
    finalize_request_operation(
        &mut tx,
        operation_id,
        player_id,
        "market.cancelled",
        &serde_json::to_value(&receipt)?,
    )
    .await?;
    tx.commit().await?;
    Ok(receipt)
}

/// Closes a locked listing and hands its remaining stock back to the seller.
async fn return_listing(
    tx: &mut Transaction<'_, Postgres>,
    operation_id: Uuid,
    seller_id: Uuid,
    number: i64,
    state: &str,
    listing: &PgRow,
) -> Result<(), MarketError> {
    sqlx::query(
        "UPDATE market_listings SET quantity_remaining = 0, state = $2, closed_at = clock_timestamp() \
          WHERE id = $1",
    )
    .bind(listing.try_get::<Uuid, _>("id")?)
    .bind(state)
    .execute(&mut **tx)
    .await?;
    if let Some(item_id) = listing.try_get::<Option<Uuid>, _>("item_instance_id")? {
        return_from_escrow(tx, operation_id, item_id, Escrow::Market, seller_id).await?;
        return Ok(());
    }
    apply_stack_delivery_mutation(
        tx,
        &StackDeliveryMutationRequest {
            operation_id,
            player_id: seller_id,
            mutation_key: "market:return".to_owned(),
            definition_key: listing.try_get("definition_key")?,
            definition_version: listing.try_get("definition_version")?,
            quantity: listing.try_get("quantity_remaining")?,
            source: "MARKET_RETURN".to_owned(),
            provenance: json!({"listing": number}),
        },
    )
    .await?;
    Ok(())
}

/// Returns the stock of every expired listing to its seller without a fee. One listing that cannot
/// be returned does not hold up the others; the first error is reported at the end.
pub async fn return_expired_listings_v1(pool: &PgPool) -> Result<u32, MarketError> {
    let due: Vec<(i64, Uuid)> = sqlx::query_as(
        "SELECT number, seller_id FROM market_listings \
          WHERE state = 'ACTIVE' AND expires_at <= clock_timestamp() ORDER BY number",
    )
    .fetch_all(pool)
    .await?;
    let mut returned = 0;
    let mut failure = None;
    for (number, seller_id) in due {
        match return_expired_listing(pool, number, seller_id).await {
            Ok(done) => returned += u32::from(done),
            Err(error) => {
                failure.get_or_insert(error);
            }
        }
    }
    failure.map_or(Ok(returned), Err)
}

async fn return_expired_listing(
    pool: &PgPool,
    number: i64,
    seller_id: Uuid,
) -> Result<bool, MarketError> {
    let mut tx = pool.begin().await?;
    // Balance before listing, as every other Market request.
    lock_balances(&mut tx, &[seller_id]).await?;
    let listing = sqlx::query(
        "SELECT id, definition_key, definition_version, quantity_remaining, item_instance_id \
           FROM market_listings \
          WHERE number = $1 AND state = 'ACTIVE' AND expires_at <= clock_timestamp() FOR UPDATE",
    )
    .bind(number)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(listing) = listing else {
        return Ok(false);
    };
    let key = format!("market:expired:{number}");
    let operation_id = child_operation(&mut tx, seller_id, "MARKET_RETURN", &key).await?;
    return_listing(
        &mut tx,
        operation_id,
        seller_id,
        number,
        "RETURNED",
        &listing,
    )
    .await?;
    close_child_operation(&mut tx, operation_id, seller_id, "market.returned").await?;
    tx.commit().await?;
    Ok(true)
}

/// Without an item: the caller's own open listings. With one: the cheapest buyable listings of it.
/// Equipment matches when its description has every word, so "iron sword" and "sharpness" both work.
pub async fn browse_market(
    pool: &PgPool,
    discord_user_id: u64,
    item_text: Option<&str>,
) -> Result<Vec<MarketListingView>, MarketError> {
    let player_id: Uuid = sqlx::query_scalar(
        "SELECT id FROM players WHERE discord_user_id = $1 AND status <> 'DELETED'",
    )
    .bind(actor_of(discord_user_id)?)
    .fetch_optional(pool)
    .await?
    .ok_or(MarketError::PlayerNotFound)?;
    let rows = sqlx::query(
        "SELECT l.number, l.definition_key, l.label, l.quantity_remaining, l.unit_price, \
                l.seller_id = $1 AS own, l.expires_at <= now() AS expired \
           FROM market_listings l JOIN players s ON s.id = l.seller_id \
          WHERE l.state = 'ACTIVE' AND CASE WHEN $2::TEXT IS NULL THEN l.seller_id = $1 \
                ELSE s.status = 'ACTIVE' AND l.expires_at > now() AND CASE \
                    WHEN l.item_instance_id IS NULL THEN l.definition_key IN ( \
                        SELECT c.content_key FROM active_content_registry a \
                          JOIN content_catalog_entries c ON c.policy_version = a.version \
                         WHERE c.content_key = $2 OR lower(c.display_name) = $2) \
                    ELSE NOT EXISTS (SELECT 1 FROM regexp_split_to_table($2, '\\s+') word \
                                      WHERE strpos(lower(l.label), word) = 0) END END \
          ORDER BY l.unit_price, l.number LIMIT 20",
    )
    .bind(player_id)
    .bind(item_text.map(|text| text.trim().to_ascii_lowercase()))
    .fetch_all(pool)
    .await?;
    rows.iter()
        .map(|row| {
            Ok(MarketListingView {
                number: row.try_get("number")?,
                content_key: row.try_get("definition_key")?,
                label: row.try_get("label")?,
                quantity_remaining: row.try_get("quantity_remaining")?,
                unit_price: row.try_get("unit_price")?,
                own: row.try_get("own")?,
                expired: row.try_get("expired")?,
            })
        })
        .collect()
}

/// One committed sale, seen from one of its two sides.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MarketDealView {
    pub number: i64,
    pub content_key: String,
    pub label: Option<String>,
    pub quantity: i64,
    pub total: i64,
    pub bought: bool,
    /// Unix seconds.
    pub at: i64,
}

/// The caller's latest purchases and sales. It never names the other side, and prices in it are
/// never used for appraisal.
pub async fn market_history_v1(
    pool: &PgPool,
    discord_user_id: u64,
) -> Result<Vec<MarketDealView>, MarketError> {
    let player_id: Uuid = sqlx::query_scalar(
        "SELECT id FROM players WHERE discord_user_id = $1 AND status <> 'DELETED'",
    )
    .bind(actor_of(discord_user_id)?)
    .fetch_optional(pool)
    .await?
    .ok_or(MarketError::PlayerNotFound)?;
    let rows = sqlx::query(
        "SELECT l.number, l.definition_key, l.label, (t.provenance->>'quantity')::BIGINT AS quantity, \
                abs(p.amount) AS total, p.amount < 0 AS bought, \
                FLOOR(EXTRACT(EPOCH FROM t.created_at))::BIGINT AS at \
           FROM ledger_postings p JOIN ledger_transactions t ON t.id = p.transaction_id \
           JOIN market_listings l ON l.number = (t.provenance->>'listing')::BIGINT \
          WHERE p.player_id = $1 AND t.kind = 'MARKET_SALE' \
          ORDER BY t.created_at DESC, l.number DESC LIMIT 15",
    )
    .bind(player_id)
    .fetch_all(pool)
    .await?;
    rows.iter()
        .map(|row| {
            Ok(MarketDealView {
                number: row.try_get("number")?,
                content_key: row.try_get("definition_key")?,
                label: row.try_get("label")?,
                quantity: row.try_get("quantity")?,
                total: row.try_get("total")?,
                bought: row.try_get("bought")?,
                at: row.try_get("at")?,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancel_fee_steps_down_with_age_and_rounds_up() {
        assert_eq!(market_cancel_fee_bp(3_600), 800);
        assert_eq!(market_cancel_fee_bp(24 * 3_600), 400);
        assert_eq!(market_cancel_fee_bp(72 * 3_600), 100);
        assert_eq!(fee(1, 1, MARKET_LISTING_FEE_BP).unwrap(), 1);
        assert_eq!(fee(400, 1_000, MARKET_LISTING_FEE_BP).unwrap(), 1_000);
        for (total, taken) in [
            (1, 0),
            (2, 1),
            (44, 1),
            (45, 2),
            (400, 9),
            (1_000_000, 22_500),
        ] {
            assert_eq!(sale_fee(total).unwrap(), taken, "{total}");
        }
        assert!(fee(i64::MAX, 2, 800).is_err());
    }
}
