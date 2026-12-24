//! Direct Trade sessions for Money, stackable registry resources and equipment (Spec §57, Appendix A).
//!
//! Each player has at most one open session. Offers are intentions until a side locks, which moves
//! its Money into ledger ESCROW and its items into the session. Any edit releases every lock and
//! bumps the revision; confirmations name the exact revision. The second confirmation settles
//! atomically with a fee of 2.5% of the larger canonical side value, split in proportion to side
//! values. Cancel and timeout return escrow. A locked side blocks death-risk mining.

use blake3::Hasher;
use graphite_core::{Money, OperationId};
use graphite_items::{
    StackConsumptionMutationError, StackConsumptionMutationRequest, StackDeliveryMutationError,
    StackDeliveryMutationRequest, apply_stack_consumption_mutation, apply_stack_delivery_mutation,
};
use graphite_progression::account_level;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{PgPool, Postgres, Row, Transaction};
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
use crate::{PAY_MIN_ACCOUNT_AGE_SECONDS, PAY_MIN_ACCOUNT_LEVEL};

pub const TRADE_FEE_BP: u32 = 250;
pub const TRADE_TIMEOUT_SECONDS: i32 = 900;
pub const TRADE_MAX_ITEM_KINDS: i64 = 10;
const POLICY_VERSION: i32 = 1;
const STACK_DEFINITION_VERSION: i32 = 1;

#[derive(Debug, Error)]
pub enum TradeError {
    #[error("both players need a registered, active account")]
    PlayerUnavailable,
    #[error("you cannot trade with yourself")]
    SelfTrade,
    #[error("one of you already has an open trade")]
    AlreadyTrading,
    #[error("you have no open trade")]
    NoOpenTrade,
    #[error("that trade timed out; cancel it to release escrow")]
    Expired,
    #[error("the offer changed; review revision {current} and confirm that")]
    StaleRevision { current: i32 },
    #[error("both sides must lock before confirming")]
    NotBothLocked,
    #[error("your side is already locked")]
    AlreadyLocked,
    #[error("that item cannot be traded")]
    NotTradeable,
    #[error("amounts must not be negative")]
    InvalidAmount,
    #[error("a side may hold at most {TRADE_MAX_ITEM_KINDS} different items")]
    TooManyItems,
    #[error("accounts younger than 72h or below level 10 cannot send Money")]
    FreshAccountGate,
    #[error("a trade needs something offered by at least one side")]
    EmptyTrade,
    #[error("you need {required} Money in your Wallet but have {available}")]
    InsufficientWallet { available: i64, required: i64 },
    #[error("Discord snowflake is outside the signed database range")]
    SnowflakeOutOfRange,
    #[error("arithmetic overflow")]
    Overflow,
    #[error(transparent)]
    Operation(#[from] RequestOperationError),
    #[error(transparent)]
    Consumption(#[from] StackConsumptionMutationError),
    #[error("equipment is offered one at a time")]
    OneAtATime,
    #[error("{0} changed since you offered it; offer it again so your partner sees it")]
    OfferedItemChanged(String),
    #[error(transparent)]
    Delivery(#[from] StackDeliveryMutationError),
    #[error(transparent)]
    Unique(#[from] UniqueTransferError),
    #[error("serialization failed: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("database error: {0}")]
    Database(Box<sqlx::Error>),
}

impl From<sqlx::Error> for TradeError {
    fn from(value: sqlx::Error) -> Self {
        Self::Database(Box::new(value))
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TradeAction {
    Open {
        partner_discord_user_id: u64,
    },
    /// Sets (not adds) the offered Money.
    Money(i64),
    /// Sets the offered quantity of one item; zero removes it. Equipment is named by its number.
    Item {
        item: String,
        quantity: i64,
    },
    Lock,
    Confirm {
        revision: i32,
    },
    Cancel,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct TradeReceiptV1 {
    pub operation_id: Uuid,
    pub player_id: Uuid,
    pub session_id: Uuid,
    pub revision: i32,
    pub committed: bool,
    pub cancelled: bool,
    /// The actor's share of the fee when this operation settled the trade.
    pub fee: i64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TradeSideView {
    pub discord_user_id: u64,
    pub money: i64,
    pub items: Vec<(String, i64)>,
    pub locked: bool,
    pub confirmed: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TradeView {
    pub revision: i32,
    pub expired: bool,
    pub sides: Vec<TradeSideView>,
}

/// Total fee and its split `(total, first_share, second_share)` for two canonical side values.
pub fn trade_fee_split(first: i64, second: i64) -> Result<(i64, i64, i64), TradeError> {
    let total = Money::new(first.max(second))
        .ok()
        .and_then(|money| money.ceil_basis_points(TRADE_FEE_BP).ok())
        .map(Money::get)
        .ok_or(TradeError::Overflow)?;
    let sum = i128::from(first) + i128::from(second);
    if sum == 0 {
        return Ok((0, 0, 0));
    }
    let share = i64::try_from(i128::from(total) * i128::from(first) / sum)
        .map_err(|_| TradeError::Overflow)?;
    Ok((total, share, total - share))
}

fn request_hash(action: &TradeAction) -> [u8; 32] {
    let mut hasher = Hasher::new();
    hasher.update(b"graphite.operation.trade.v1\0");
    hasher.update(format!("{action:?}").as_bytes());
    *hasher.finalize().as_bytes()
}

struct Session {
    id: Uuid,
    revision: i32,
    expired: bool,
    other: Uuid,
}

struct Offer {
    player_id: Uuid,
    money: i64,
    locked: bool,
    confirmed: bool,
}

async fn lock_players(
    tx: &mut Transaction<'_, Postgres>,
    players: &[Uuid],
) -> Result<(), TradeError> {
    // NO KEY UPDATE: operation rows already key-share lock their own player.
    let rows = sqlx::query(
        "SELECT p.status FROM players p JOIN player_balances b ON b.player_id = p.id \
          WHERE p.id = ANY($1) ORDER BY p.id FOR NO KEY UPDATE OF p, b",
    )
    .bind(players)
    .fetch_all(&mut **tx)
    .await?;
    if rows.len() != players.len() {
        return Err(TradeError::PlayerUnavailable);
    }
    for row in rows {
        if row.try_get::<String, _>("status")? != "ACTIVE" {
            return Err(TradeError::PlayerUnavailable);
        }
    }
    Ok(())
}

async fn open_session_of(
    tx: &mut Transaction<'_, Postgres>,
    player_id: Uuid,
) -> Result<Option<Session>, TradeError> {
    let row = sqlx::query(
        "SELECT id, revision, expires_at <= clock_timestamp() AS expired, \
                CASE WHEN initiator_id = $1 THEN partner_id ELSE initiator_id END AS other \
           FROM trade_sessions WHERE state = 'OPEN' AND (initiator_id = $1 OR partner_id = $1)",
    )
    .bind(player_id)
    .fetch_optional(&mut **tx)
    .await?;
    row.map(|row| {
        Ok(Session {
            id: row.try_get("id")?,
            revision: row.try_get("revision")?,
            expired: row.try_get("expired")?,
            other: row.try_get("other")?,
        })
    })
    .transpose()
}

async fn offers(
    tx: &mut Transaction<'_, Postgres>,
    session_id: Uuid,
) -> Result<Vec<Offer>, TradeError> {
    let rows = sqlx::query(
        "SELECT player_id, money, locked, confirmed FROM trade_offers \
          WHERE session_id = $1 ORDER BY player_id FOR UPDATE",
    )
    .bind(session_id)
    .fetch_all(&mut **tx)
    .await?;
    rows.iter()
        .map(|row| {
            Ok(Offer {
                player_id: row.try_get("player_id")?,
                money: row.try_get("money")?,
                locked: row.try_get("locked")?,
                confirmed: row.try_get("confirmed")?,
            })
        })
        .collect()
}

/// `(definition_key, version, quantity, unit_appraisal)`.
async fn items(
    tx: &mut Transaction<'_, Postgres>,
    session_id: Uuid,
    player_id: Uuid,
) -> Result<Vec<(String, i32, i64, i64)>, TradeError> {
    Ok(sqlx::query_as(
        "SELECT definition_key, definition_version, quantity, unit_appraisal FROM trade_offer_items \
          WHERE session_id = $1 AND player_id = $2 ORDER BY definition_key",
    )
    .bind(session_id)
    .bind(player_id)
    .fetch_all(&mut **tx)
    .await?)
}

struct OfferedUnique {
    item_id: Uuid,
    label: String,
    appraisal: i64,
}

async fn uniques(
    tx: &mut Transaction<'_, Postgres>,
    session_id: Uuid,
    player_id: Uuid,
) -> Result<Vec<OfferedUnique>, TradeError> {
    let rows: Vec<(Uuid, String, i64)> = sqlx::query_as(
        "SELECT item_instance_id, label, appraisal FROM trade_offer_uniques \
          WHERE session_id = $1 AND player_id = $2 ORDER BY item_instance_id",
    )
    .bind(session_id)
    .bind(player_id)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(item_id, label, appraisal)| OfferedUnique {
            item_id,
            label,
            appraisal,
        })
        .collect())
}

async fn deliver(
    tx: &mut Transaction<'_, Postgres>,
    player_id: Uuid,
    key: String,
    definition_key: String,
    definition_version: i32,
    quantity: i64,
) -> Result<(), TradeError> {
    let operation_id = child_operation(tx, player_id, "TRADE_SETTLEMENT", &key).await?;
    apply_stack_delivery_mutation(
        tx,
        &StackDeliveryMutationRequest {
            operation_id,
            player_id,
            mutation_key: "trade:delivery".to_owned(),
            definition_key,
            definition_version,
            quantity,
            source: "TRADE".to_owned(),
            provenance: json!({"settlement": key}),
        },
    )
    .await?;
    close_child_operation(tx, operation_id, player_id, "trade.settled").await?;
    Ok(())
}

async fn post_ledger(
    tx: &mut Transaction<'_, Postgres>,
    operation_id: Uuid,
    kind: &str,
    postings: &[(Option<Uuid>, &str, i64)],
) -> Result<(), TradeError> {
    let postings: Vec<_> = postings.iter().filter(|posting| posting.2 != 0).collect();
    if postings.is_empty() {
        return Ok(());
    }
    let ledger_id = OperationId::new().as_uuid();
    sqlx::query(
        "INSERT INTO ledger_transactions (id, operation_id, kind, provenance) VALUES ($1, $2, $3, '{}')",
    )
    .bind(ledger_id)
    .bind(operation_id)
    .bind(kind)
    .execute(&mut **tx)
    .await?;
    for (sequence, (player, account, amount)) in postings.into_iter().enumerate() {
        sqlx::query(
            "INSERT INTO ledger_postings (transaction_id, sequence, player_id, account_kind, amount) \
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(ledger_id)
        .bind(i16::try_from(sequence).map_err(|_| TradeError::Overflow)?)
        .bind(player)
        .bind(account)
        .bind(amount)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

async fn add_wallet(
    tx: &mut Transaction<'_, Postgres>,
    player_id: Uuid,
    delta: i64,
) -> Result<(), TradeError> {
    sqlx::query(
        "UPDATE player_balances SET wallet = wallet + $2, updated_at = now() WHERE player_id = $1",
    )
    .bind(player_id)
    .bind(delta)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Returns every locked side's escrow and clears locks and confirmations.
async fn release(tx: &mut Transaction<'_, Postgres>, session: &Session) -> Result<(), TradeError> {
    let nonce = OperationId::new().as_uuid();
    for offer in offers(tx, session.id).await? {
        if !offer.locked {
            continue;
        }
        let key = format!("trade:{}:release:{nonce}:{}", session.id, offer.player_id);
        if offer.money > 0 {
            let operation_id =
                child_operation(tx, offer.player_id, "TRADE_SETTLEMENT", &key).await?;
            add_wallet(tx, offer.player_id, offer.money).await?;
            post_ledger(
                tx,
                operation_id,
                "TRADE_RELEASE",
                &[
                    (Some(offer.player_id), "ESCROW", -offer.money),
                    (Some(offer.player_id), "WALLET", offer.money),
                ],
            )
            .await?;
            close_child_operation(tx, operation_id, offer.player_id, "trade.settled").await?;
        }
        for (definition_key, version, quantity, _) in items(tx, session.id, offer.player_id).await?
        {
            let item_key = format!("{key}:{definition_key}");
            deliver(
                tx,
                offer.player_id,
                item_key,
                definition_key,
                version,
                quantity,
            )
            .await?;
        }
        for unique in uniques(tx, session.id, offer.player_id).await? {
            let (item, owner) = (unique.item_id, offer.player_id);
            let item_key = format!("{key}:{item}");
            let operation_id = child_operation(tx, owner, "TRADE_SETTLEMENT", &item_key).await?;
            return_from_escrow(tx, operation_id, item, Escrow::Trade, owner).await?;
            close_child_operation(tx, operation_id, owner, "trade.settled").await?;
        }
    }
    sqlx::query("UPDATE trade_offers SET locked = false, confirmed = false WHERE session_id = $1")
        .bind(session.id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Releases locks, bumps the revision and restarts the timeout after an offer edit.
async fn edited(
    tx: &mut Transaction<'_, Postgres>,
    session: &mut Session,
) -> Result<(), TradeError> {
    release(tx, session).await?;
    session.revision = sqlx::query_scalar(
        "UPDATE trade_sessions SET revision = revision + 1, \
           expires_at = clock_timestamp() + make_interval(secs => $2) WHERE id = $1 RETURNING revision",
    )
    .bind(session.id)
    .bind(f64::from(TRADE_TIMEOUT_SECONDS))
    .fetch_one(&mut **tx)
    .await?;
    Ok(())
}

async fn close(
    tx: &mut Transaction<'_, Postgres>,
    session_id: Uuid,
    state: &str,
) -> Result<(), TradeError> {
    sqlx::query(
        "UPDATE trade_sessions SET state = $2, closed_at = clock_timestamp() WHERE id = $1",
    )
    .bind(session_id)
    .bind(state)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn require_may_send_money(
    tx: &mut Transaction<'_, Postgres>,
    player_id: Uuid,
) -> Result<(), TradeError> {
    let (rebirth, age_seconds, account_xp): (i64, i64, i64) = sqlx::query_as(
        "SELECT p.rebirth_count, FLOOR(EXTRACT(EPOCH FROM (clock_timestamp() - p.created_at)))::BIGINT, \
                g.account_xp FROM players p JOIN player_progression g ON g.player_id = p.id WHERE p.id = $1",
    )
    .bind(player_id)
    .fetch_one(&mut **tx)
    .await?;
    let level = account_level(account_xp).map_err(|_| TradeError::Overflow)?;
    if rebirth == 0 && (age_seconds < PAY_MIN_ACCOUNT_AGE_SECONDS || level < PAY_MIN_ACCOUNT_LEVEL)
    {
        return Err(TradeError::FreshAccountGate);
    }
    Ok(())
}

/// Moves the actor's offer into escrow.
async fn lock_side(
    tx: &mut Transaction<'_, Postgres>,
    session: &Session,
    operation_id: Uuid,
    player_id: Uuid,
) -> Result<(), TradeError> {
    let offer = offers(tx, session.id)
        .await?
        .into_iter()
        .find(|offer| offer.player_id == player_id)
        .ok_or(TradeError::NoOpenTrade)?;
    if offer.locked {
        return Err(TradeError::AlreadyLocked);
    }
    if offer.money > 0 {
        require_may_send_money(tx, player_id).await?;
        let wallet: i64 =
            sqlx::query_scalar("SELECT wallet FROM player_balances WHERE player_id = $1")
                .bind(player_id)
                .fetch_one(&mut **tx)
                .await?;
        if wallet < offer.money {
            return Err(TradeError::InsufficientWallet {
                available: wallet,
                required: offer.money,
            });
        }
        add_wallet(tx, player_id, -offer.money).await?;
        post_ledger(
            tx,
            operation_id,
            "TRADE_ESCROW",
            &[
                (Some(player_id), "WALLET", -offer.money),
                (Some(player_id), "ESCROW", offer.money),
            ],
        )
        .await?;
    }
    for (definition_key, definition_version, quantity, _) in
        items(tx, session.id, player_id).await?
    {
        apply_stack_consumption_mutation(
            tx,
            &StackConsumptionMutationRequest {
                operation_id,
                player_id,
                mutation_key: format!("trade:escrow:{definition_key}"),
                definition_key,
                definition_version,
                quantity,
                source: "TRADE_ESCROW".to_owned(),
                provenance: json!({"session": session.id}),
            },
        )
        .await?;
    }
    for offered in uniques(tx, session.id, player_id).await? {
        // The partner confirms the description, so it must still be true once the item is locked.
        let item = lock_transferable(tx, player_id, offered.item_id).await?;
        if item.label != offered.label || item.appraisal != offered.appraisal {
            return Err(TradeError::OfferedItemChanged(offered.label));
        }
        move_to_escrow(tx, player_id, offered.item_id, Escrow::Trade).await?;
    }
    sqlx::query("UPDATE trade_offers SET locked = true WHERE session_id = $1 AND player_id = $2")
        .bind(session.id)
        .bind(player_id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Records the actor's confirmation and settles when both sides confirmed. Returns
/// `(committed, actor_fee)`.
async fn confirm(
    tx: &mut Transaction<'_, Postgres>,
    session: &Session,
    operation_id: Uuid,
    player_id: Uuid,
) -> Result<(bool, i64), TradeError> {
    let sides = offers(tx, session.id).await?;
    if sides.len() != 2 || sides.iter().any(|side| !side.locked) {
        return Err(TradeError::NotBothLocked);
    }
    sqlx::query(
        "UPDATE trade_offers SET confirmed = true WHERE session_id = $1 AND player_id = $2",
    )
    .bind(session.id)
    .bind(player_id)
    .execute(&mut **tx)
    .await?;
    if sides
        .iter()
        .any(|side| side.player_id != player_id && !side.confirmed)
    {
        return Ok((false, 0));
    }
    let mut goods = Vec::with_capacity(2);
    let mut values = Vec::with_capacity(2);
    for side in &sides {
        let offered = items(tx, session.id, side.player_id).await?;
        let mut value = side.money;
        for (_, _, quantity, appraisal) in &offered {
            value = appraisal
                .checked_mul(*quantity)
                .and_then(|worth| value.checked_add(worth))
                .ok_or(TradeError::Overflow)?;
        }
        let gear = uniques(tx, session.id, side.player_id).await?;
        for unique in &gear {
            value = value
                .checked_add(unique.appraisal)
                .ok_or(TradeError::Overflow)?;
        }
        values.push(value);
        goods.push((offered, gear));
    }
    if values.iter().all(|value| *value == 0) {
        return Err(TradeError::EmptyTrade);
    }
    let (total_fee, first_fee, second_fee) = trade_fee_split(values[0], values[1])?;
    let fees = [first_fee, second_fee];
    let mut postings = Vec::with_capacity(7);
    for index in 0..2 {
        let (side, other) = (&sides[index], &sides[1 - index]);
        let wallet: i64 =
            sqlx::query_scalar("SELECT wallet FROM player_balances WHERE player_id = $1")
                .bind(side.player_id)
                .fetch_one(&mut **tx)
                .await?;
        let delta = other
            .money
            .checked_sub(fees[index])
            .ok_or(TradeError::Overflow)?;
        if wallet.checked_add(delta).ok_or(TradeError::Overflow)? < 0 {
            return Err(TradeError::InsufficientWallet {
                available: wallet,
                required: fees[index],
            });
        }
        add_wallet(tx, side.player_id, delta).await?;
        postings.push((Some(side.player_id), "ESCROW", -side.money));
        postings.push((Some(side.player_id), "WALLET", delta));
    }
    postings.push((None, "SYSTEM", total_fee));
    post_ledger(tx, operation_id, "TRADE_SETTLEMENT", &postings).await?;
    for (index, (offered, gear)) in goods.into_iter().enumerate() {
        let recipient = sides[1 - index].player_id;
        for unique in gear {
            deliver_from_escrow(
                tx,
                operation_id,
                unique.item_id,
                Escrow::Trade,
                sides[index].player_id,
                recipient,
            )
            .await?;
        }
        for (definition_key, version, quantity, _) in offered {
            let key = format!("trade:{}:commit:{recipient}:{definition_key}", session.id);
            deliver(tx, recipient, key, definition_key, version, quantity).await?;
        }
    }
    close(tx, session.id, "COMMITTED").await?;
    let actor_fee = if sides[0].player_id == player_id {
        first_fee
    } else {
        second_fee
    };
    Ok((true, actor_fee))
}

async fn set_item(
    tx: &mut Transaction<'_, Postgres>,
    session_id: Uuid,
    player_id: Uuid,
    item: &str,
    quantity: i64,
) -> Result<(), TradeError> {
    if let Some(item_id) = parse_item_id(item) {
        set_unique(tx, session_id, player_id, item_id, quantity).await?;
        return require_few_kinds(tx, session_id, player_id).await;
    }
    let (content_key, appraisal): (String, i64) = sqlx::query_as(
        "SELECT c.content_key, p.canonical_appraisal FROM active_content_registry a \
           JOIN content_catalog_entries c ON c.policy_version = a.version \
           JOIN npc_price_entries p ON p.policy_version = a.version AND p.content_key = c.content_key \
           JOIN item_definition_versions d ON d.key = c.content_key AND d.version = $2 AND d.stackable \
          WHERE (c.content_key = $1 OR lower(c.display_name) = $1) AND p.canonical_appraisal > 0 \
          ORDER BY (c.content_key = $1) DESC, c.content_key LIMIT 1",
    )
    .bind(item.trim().to_ascii_lowercase())
    .bind(STACK_DEFINITION_VERSION)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(TradeError::NotTradeable)?;
    if quantity == 0 {
        sqlx::query(
            "DELETE FROM trade_offer_items WHERE session_id = $1 AND player_id = $2 AND definition_key = $3",
        )
        .bind(session_id)
        .bind(player_id)
        .bind(content_key)
        .execute(&mut **tx)
        .await?;
        return Ok(());
    }
    sqlx::query(
        "INSERT INTO trade_offer_items (session_id, player_id, definition_key, definition_version, \
         quantity, unit_appraisal) VALUES ($1, $2, $3, $4, $5, $6) \
         ON CONFLICT (session_id, player_id, definition_key) \
         DO UPDATE SET quantity = EXCLUDED.quantity, unit_appraisal = EXCLUDED.unit_appraisal",
    )
    .bind(session_id)
    .bind(player_id)
    .bind(content_key)
    .bind(STACK_DEFINITION_VERSION)
    .bind(quantity)
    .bind(appraisal)
    .execute(&mut **tx)
    .await?;
    require_few_kinds(tx, session_id, player_id).await
}

async fn set_unique(
    tx: &mut Transaction<'_, Postgres>,
    session_id: Uuid,
    player_id: Uuid,
    item_id: Uuid,
    quantity: i64,
) -> Result<(), TradeError> {
    if quantity > 1 {
        return Err(TradeError::OneAtATime);
    }
    sqlx::query(
        "DELETE FROM trade_offer_uniques \
          WHERE session_id = $1 AND player_id = $2 AND item_instance_id = $3",
    )
    .bind(session_id)
    .bind(player_id)
    .bind(item_id)
    .execute(&mut **tx)
    .await?;
    if quantity == 0 {
        return Ok(());
    }
    let item = lock_transferable(tx, player_id, item_id).await?;
    sqlx::query(
        "INSERT INTO trade_offer_uniques (session_id, player_id, item_instance_id, label, appraisal) \
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(session_id)
    .bind(player_id)
    .bind(item_id)
    .bind(item.label)
    .bind(item.appraisal)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn require_few_kinds(
    tx: &mut Transaction<'_, Postgres>,
    session_id: Uuid,
    player_id: Uuid,
) -> Result<(), TradeError> {
    let kinds: i64 = sqlx::query_scalar(
        "SELECT (SELECT COUNT(*) FROM trade_offer_items WHERE session_id = $1 AND player_id = $2) \
              + (SELECT COUNT(*) FROM trade_offer_uniques WHERE session_id = $1 AND player_id = $2)",
    )
    .bind(session_id)
    .bind(player_id)
    .fetch_one(&mut **tx)
    .await?;
    if kinds > TRADE_MAX_ITEM_KINDS {
        return Err(TradeError::TooManyItems);
    }
    Ok(())
}

pub async fn commit_trade_request_v1(
    mut tx: Transaction<'_, Postgres>,
    discord_user_id: u64,
    external_request_key: &str,
    action: &TradeAction,
) -> Result<TradeReceiptV1, TradeError> {
    let actor = i64::try_from(discord_user_id).map_err(|_| TradeError::SnowflakeOutOfRange)?;
    let (operation_id, player_id) = match lock_request_operation::<TradeReceiptV1>(
        &mut tx,
        actor,
        external_request_key,
        "TRADE",
        POLICY_VERSION,
        &request_hash(action),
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

    let (mut committed, mut cancelled, mut fee) = (false, false, 0);
    let session = if let TradeAction::Open {
        partner_discord_user_id,
    } = action
    {
        let partner =
            i64::try_from(*partner_discord_user_id).map_err(|_| TradeError::SnowflakeOutOfRange)?;
        if partner == actor {
            return Err(TradeError::SelfTrade);
        }
        let partner_id: Uuid = sqlx::query_scalar(
            "SELECT id FROM players WHERE discord_user_id = $1 AND status <> 'DELETED'",
        )
        .bind(partner)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(TradeError::PlayerUnavailable)?;
        // Both player locks serialize concurrent opens, enforcing one open session each.
        lock_players(&mut tx, &[player_id, partner_id]).await?;
        if open_session_of(&mut tx, player_id).await?.is_some()
            || open_session_of(&mut tx, partner_id).await?.is_some()
        {
            return Err(TradeError::AlreadyTrading);
        }
        let session_id = OperationId::new().as_uuid();
        sqlx::query(
            "INSERT INTO trade_sessions (id, initiator_id, partner_id, expires_at) \
             VALUES ($1, $2, $3, clock_timestamp() + make_interval(secs => $4))",
        )
        .bind(session_id)
        .bind(player_id)
        .bind(partner_id)
        .bind(f64::from(TRADE_TIMEOUT_SECONDS))
        .execute(&mut *tx)
        .await?;
        sqlx::query("INSERT INTO trade_offers (session_id, player_id) VALUES ($1, $2), ($1, $3)")
            .bind(session_id)
            .bind(player_id)
            .bind(partner_id)
            .execute(&mut *tx)
            .await?;
        Session {
            id: session_id,
            revision: 1,
            expired: false,
            other: partner_id,
        }
    } else {
        let found = open_session_of(&mut tx, player_id)
            .await?
            .ok_or(TradeError::NoOpenTrade)?;
        lock_players(&mut tx, &[player_id, found.other]).await?;
        // Re-read under the locks: the session may have closed or changed meanwhile.
        let mut session = open_session_of(&mut tx, player_id)
            .await?
            .filter(|session| session.id == found.id)
            .ok_or(TradeError::NoOpenTrade)?;
        if session.expired && *action != TradeAction::Cancel {
            return Err(TradeError::Expired);
        }
        match action {
            TradeAction::Open { .. } => return Err(TradeError::AlreadyTrading),
            TradeAction::Money(amount) => {
                if *amount < 0 {
                    return Err(TradeError::InvalidAmount);
                }
                if *amount > 0 {
                    require_may_send_money(&mut tx, player_id).await?;
                }
                edited(&mut tx, &mut session).await?;
                sqlx::query(
                    "UPDATE trade_offers SET money = $3 WHERE session_id = $1 AND player_id = $2",
                )
                .bind(session.id)
                .bind(player_id)
                .bind(amount)
                .execute(&mut *tx)
                .await?;
            }
            TradeAction::Item { item, quantity } => {
                if *quantity < 0 {
                    return Err(TradeError::InvalidAmount);
                }
                edited(&mut tx, &mut session).await?;
                set_item(&mut tx, session.id, player_id, item, *quantity).await?;
            }
            TradeAction::Lock => lock_side(&mut tx, &session, operation_id, player_id).await?,
            TradeAction::Confirm { revision } => {
                if *revision != session.revision {
                    return Err(TradeError::StaleRevision {
                        current: session.revision,
                    });
                }
                (committed, fee) = confirm(&mut tx, &session, operation_id, player_id).await?;
            }
            TradeAction::Cancel => {
                release(&mut tx, &session).await?;
                close(&mut tx, session.id, "CANCELLED").await?;
                cancelled = true;
            }
        }
        session
    };
    let receipt = TradeReceiptV1 {
        operation_id,
        player_id,
        session_id: session.id,
        revision: session.revision,
        committed,
        cancelled,
        fee,
    };
    finalize_request_operation(
        &mut tx,
        operation_id,
        player_id,
        "trade.updated",
        &serde_json::to_value(&receipt)?,
    )
    .await?;
    tx.commit().await?;
    Ok(receipt)
}

/// Cancels timed-out sessions and returns their escrow. A session that cannot be released (for
/// example a frozen participant) stays open and is retried on the next sweep.
pub async fn expire_trades(pool: &PgPool) -> Result<u32, TradeError> {
    let due: Vec<(Uuid, Uuid, Uuid)> = sqlx::query_as(
        "SELECT id, initiator_id, partner_id FROM trade_sessions \
          WHERE state = 'OPEN' AND expires_at <= now() ORDER BY expires_at LIMIT 100",
    )
    .fetch_all(pool)
    .await?;
    let mut expired = 0;
    for (id, initiator, partner) in due {
        let mut tx = pool.begin().await?;
        if lock_players(&mut tx, &[initiator, partner]).await.is_err() {
            continue;
        }
        let Some(session) = open_session_of(&mut tx, initiator)
            .await?
            .filter(|session| session.id == id && session.expired)
        else {
            continue;
        };
        if release(&mut tx, &session).await.is_err() {
            continue;
        }
        close(&mut tx, id, "CANCELLED").await?;
        tx.commit().await?;
        expired += 1;
    }
    Ok(expired)
}

/// The caller's open trade, if any.
pub async fn load_trade(
    pool: &PgPool,
    discord_user_id: u64,
) -> Result<Option<TradeView>, TradeError> {
    let actor = i64::try_from(discord_user_id).map_err(|_| TradeError::SnowflakeOutOfRange)?;
    let rows = sqlx::query(
        "SELECT s.revision, s.expires_at <= now() AS expired, p.discord_user_id, o.money, o.locked, \
                o.confirmed, \
                ARRAY(SELECT definition_key FROM trade_offer_items i WHERE i.session_id = s.id \
                       AND i.player_id = o.player_id ORDER BY definition_key) AS keys, \
                ARRAY(SELECT quantity FROM trade_offer_items i WHERE i.session_id = s.id \
                       AND i.player_id = o.player_id ORDER BY definition_key) AS quantities, \
                ARRAY(SELECT label FROM trade_offer_uniques u WHERE u.session_id = s.id \
                       AND u.player_id = o.player_id ORDER BY u.item_instance_id) AS labels \
           FROM players me \
           JOIN trade_sessions s ON s.state = 'OPEN' AND me.id IN (s.initiator_id, s.partner_id) \
           JOIN trade_offers o ON o.session_id = s.id \
           JOIN players p ON p.id = o.player_id \
          WHERE me.discord_user_id = $1 ORDER BY o.player_id <> s.initiator_id",
    )
    .bind(actor)
    .fetch_all(pool)
    .await?;
    let Some(first) = rows.first() else {
        return Ok(None);
    };
    let (revision, expired) = (first.try_get("revision")?, first.try_get("expired")?);
    let sides = rows
        .iter()
        .map(|row| {
            let keys: Vec<String> = row.try_get("keys")?;
            let quantities: Vec<i64> = row.try_get("quantities")?;
            let labels: Vec<String> = row.try_get("labels")?;
            Ok(TradeSideView {
                discord_user_id: u64::try_from(row.try_get::<i64, _>("discord_user_id")?)
                    .map_err(|_| TradeError::SnowflakeOutOfRange)?,
                money: row.try_get("money")?,
                items: keys
                    .into_iter()
                    .zip(quantities)
                    .chain(labels.into_iter().map(|label| (label, 1)))
                    .collect(),
                locked: row.try_get("locked")?,
                confirmed: row.try_get("confirmed")?,
            })
        })
        .collect::<Result<Vec<_>, TradeError>>()?;
    Ok(Some(TradeView {
        revision,
        expired,
        sides,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fee_is_on_the_larger_side_and_split_proportionally() {
        assert_eq!(trade_fee_split(1_000, 0).unwrap(), (25, 25, 0));
        assert_eq!(trade_fee_split(0, 1_000).unwrap(), (25, 0, 25));
        assert_eq!(trade_fee_split(300, 100).unwrap(), (8, 6, 2));
        assert_eq!(trade_fee_split(1, 1).unwrap(), (1, 0, 1));
        assert_eq!(trade_fee_split(0, 0).unwrap(), (0, 0, 0));
    }
}
