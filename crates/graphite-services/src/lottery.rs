//! The standard Lottery (Spec §4.6). One round at a time, shared by every server: 10 slots of
//! 10,000 Money, at most two per account, drawn five minutes after the first ticket or as soon as
//! every slot is sold. One uniformly random slot pays 98,000 Money; unsold slots belong to the house.

use graphite_core::{DomainRng, OperationId, RngError, RootSeed};
use graphite_economy::{
    WalletSpendError, WalletSpendRequest, apply_wallet_spend, lock_new_wallet_spend_context,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{PgPool, Postgres, Transaction};
use thiserror::Error;
use uuid::Uuid;

use crate::request_operation::{
    RequestOperationError, RequestResolution, child_operation, close_child_operation,
    finalize_request_operation, lock_request_operation,
};

const OPERATION_KIND: &str = "LOTTERY_TICKET";
const PRIZE_KIND: &str = "LOTTERY_PRIZE";
pub const LOTTERY_SLOTS: i64 = 10;
pub const LOTTERY_TICKET_PRICE: i64 = 10_000;
pub const LOTTERY_TICKETS_PER_PLAYER: i64 = 2;
pub const LOTTERY_PRIZE: i64 = 98_000;
/// The most the house may add to one round. The worst case is a single real ticket winning, and the
/// build fails if the prize ever outgrows the reserve, so no round can open without it.
pub const LOTTERY_RESERVE: i64 = 90_000;
const _: () = assert!(LOTTERY_PRIZE - LOTTERY_TICKET_PRICE <= LOTTERY_RESERVE);

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct LotteryTicketReceiptV1 {
    pub operation_id: Uuid,
    pub player_id: Uuid,
    pub round_no: i64,
    /// Zero-based slots bought by this purchase.
    pub slots: Vec<i16>,
    pub wallet_after: i64,
    pub closes_at_unix: i64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LotteryView {
    pub round_no: i64,
    pub sold: i64,
    pub yours: i64,
    pub closes_at_unix: i64,
}

/// A drawn round to announce in every channel where a ticket was bought.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LotteryResult {
    pub round_no: i64,
    pub winning_slot: i16,
    /// `None` when a house ticket won.
    pub winner_discord_user_id: Option<u64>,
    pub channels: Vec<u64>,
}

#[derive(Debug, Error)]
pub enum LotteryError {
    #[error("buy one or two tickets")]
    InvalidQuantity,
    #[error("you can hold at most two tickets in a round and already have {0}")]
    PlayerLimit(i64),
    #[error("only {0} tickets are left in this round")]
    SoldOut(i64),
    #[error("this round is being drawn; try again in a few seconds")]
    Drawing,
    #[error("Discord snowflake is outside the signed database range")]
    SnowflakeOutOfRange,
    #[error(transparent)]
    Operation(#[from] RequestOperationError),
    #[error(transparent)]
    Money(#[from] WalletSpendError),
    #[error(transparent)]
    Rng(#[from] RngError),
    #[error("stored Lottery state is invalid")]
    InvalidState,
    #[error("serialization failed: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),
}

fn snowflake(id: u64) -> Result<i64, LotteryError> {
    i64::try_from(id).map_err(|_| LotteryError::SnowflakeOutOfRange)
}

pub async fn lottery_view_v1(
    pool: &PgPool,
    discord_user_id: u64,
) -> Result<Option<LotteryView>, LotteryError> {
    let row: Option<(i64, i64, i64, i64)> = sqlx::query_as(
        "SELECT r.round_no, count(t.slot), \
                count(t.slot) FILTER (WHERE p.discord_user_id = $1), \
                EXTRACT(EPOCH FROM r.closes_at)::BIGINT \
           FROM lottery_rounds r \
           LEFT JOIN lottery_tickets t ON t.round_no = r.round_no \
           LEFT JOIN players p ON p.id = t.player_id \
          WHERE r.state = 'OPEN' GROUP BY r.round_no",
    )
    .bind(snowflake(discord_user_id)?)
    .fetch_optional(pool)
    .await?;
    Ok(
        row.map(|(round_no, sold, yours, closes_at_unix)| LotteryView {
            round_no,
            sold,
            yours,
            closes_at_unix,
        }),
    )
}

/// Buys tickets in the open round, opening one if there is none.
pub async fn commit_lottery_ticket_request_v1(
    mut tx: Transaction<'_, Postgres>,
    discord_user_id: u64,
    external_request_key: &str,
    channel_id: Option<u64>,
    quantity: i64,
) -> Result<LotteryTicketReceiptV1, LotteryError> {
    if !(1..=LOTTERY_TICKETS_PER_PLAYER).contains(&quantity) {
        return Err(LotteryError::InvalidQuantity);
    }
    let mut hasher = blake3::Hasher::new_derive_key("graphite.operation.lottery-ticket.v1");
    hasher.update(&quantity.to_le_bytes());
    let (operation_id, player_id) = match lock_request_operation::<LotteryTicketReceiptV1>(
        &mut tx,
        snowflake(discord_user_id)?,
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
    // Balance before round, here and in the settlement.
    lock_new_wallet_spend_context(&mut tx, operation_id, player_id).await?;
    sqlx::query("INSERT INTO lottery_rounds (rng_root) VALUES ($1) ON CONFLICT DO NOTHING")
        .bind(RootSeed::generate().as_bytes().as_slice())
        .execute(&mut *tx)
        .await?;
    let (round_no, closed, closes_at_unix): (i64, bool, i64) = sqlx::query_as(
        "SELECT round_no, closes_at <= clock_timestamp(), EXTRACT(EPOCH FROM closes_at)::BIGINT \
           FROM lottery_rounds WHERE state = 'OPEN' FOR UPDATE",
    )
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(LotteryError::Drawing)?;
    if closed {
        return Err(LotteryError::Drawing);
    }
    let (sold, yours): (i64, i64) = sqlx::query_as(
        "SELECT count(*), count(*) FILTER (WHERE player_id = $2) \
           FROM lottery_tickets WHERE round_no = $1",
    )
    .bind(round_no)
    .bind(player_id)
    .fetch_one(&mut *tx)
    .await?;
    if yours + quantity > LOTTERY_TICKETS_PER_PLAYER {
        return Err(LotteryError::PlayerLimit(yours));
    }
    if sold + quantity > LOTTERY_SLOTS {
        return Err(LotteryError::SoldOut(LOTTERY_SLOTS - sold));
    }
    let spend = apply_wallet_spend(
        &mut tx,
        &WalletSpendRequest {
            operation_id,
            player_id,
            amount: LOTTERY_TICKET_PRICE * quantity,
            source: OPERATION_KIND.to_owned(),
            provenance: json!({"round_no": round_no, "tickets": quantity}),
        },
    )
    .await?;
    // Slots fill in order; the draw is uniform over them, so the order gives nobody an edge.
    let slots: Vec<i16> = sqlx::query_scalar(
        "INSERT INTO lottery_tickets (round_no, slot, player_id, operation_id, channel_id) \
         SELECT $1, slot, $4, $5, $6 FROM generate_series($2, $3) AS slot RETURNING slot",
    )
    .bind(round_no)
    .bind(sold)
    .bind(sold + quantity - 1)
    .bind(player_id)
    .bind(operation_id)
    .bind(channel_id.map(snowflake).transpose()?)
    .fetch_all(&mut *tx)
    .await?;
    if sold + quantity == LOTTERY_SLOTS {
        sqlx::query("UPDATE lottery_rounds SET closes_at = clock_timestamp() WHERE round_no = $1")
            .bind(round_no)
            .execute(&mut *tx)
            .await?;
    }
    let receipt = LotteryTicketReceiptV1 {
        operation_id,
        player_id,
        round_no,
        slots,
        wallet_after: spend.wallet_after,
        closes_at_unix,
    };
    finalize_request_operation(
        &mut tx,
        operation_id,
        player_id,
        "lottery.ticket_bought",
        &serde_json::to_value(&receipt)?,
    )
    .await?;
    tx.commit().await?;
    Ok(receipt)
}

/// Draws the open round if its window is over.
pub async fn lottery_sweep_v1(pool: &PgPool) -> Result<Option<LotteryResult>, LotteryError> {
    let round: Option<(i64, Vec<u8>)> = sqlx::query_as(
        "SELECT round_no, rng_root FROM lottery_rounds \
          WHERE state = 'OPEN' AND closes_at <= clock_timestamp()",
    )
    .fetch_optional(pool)
    .await?;
    let Some((round_no, root)) = round else {
        return Ok(None);
    };
    let winning_slot = winning_slot(round_no, root)?;
    let mut tx = pool.begin().await?;
    let winner = ticket_holder(&mut tx, round_no, winning_slot).await?;
    if let Some((player_id, _)) = winner {
        // The account first, as in account deletion.
        sqlx::query(
            "SELECT 1 FROM players p JOIN player_balances b ON b.player_id = p.id \
              WHERE p.id = $1 FOR NO KEY UPDATE OF p, b",
        )
        .bind(player_id)
        .execute(&mut *tx)
        .await?;
    }
    let settled = sqlx::query(
        "UPDATE lottery_rounds SET state = 'SETTLED', winning_slot = $2, \
                settled_at = clock_timestamp() WHERE round_no = $1 AND state = 'OPEN'",
    )
    .bind(round_no)
    .bind(winning_slot)
    .execute(&mut *tx)
    .await?;
    // Another sweep settled it, or a purchase that began inside the window committed after the
    // first read. In the second case the next sweep sees the final tickets.
    if settled.rows_affected() != 1
        || ticket_holder(&mut tx, round_no, winning_slot).await? != winner
    {
        return Ok(None);
    }
    let (real_tickets, channels): (i64, Vec<i64>) = sqlx::query_as(
        "SELECT count(*), COALESCE(array_agg(DISTINCT channel_id) \
                FILTER (WHERE channel_id IS NOT NULL), '{}') \
           FROM lottery_tickets WHERE round_no = $1",
    )
    .bind(round_no)
    .fetch_one(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO lottery_tickets (round_no, slot) \
         SELECT $1, slot FROM generate_series($2, $3) AS slot",
    )
    .bind(round_no)
    .bind(real_tickets)
    .bind(LOTTERY_SLOTS - 1)
    .execute(&mut *tx)
    .await?;
    if let Some((player_id, _)) = winner {
        pay(&mut tx, round_no, player_id, real_tickets).await?;
    }
    tx.commit().await?;
    Ok(Some(LotteryResult {
        round_no,
        winning_slot,
        winner_discord_user_id: winner.map(|(_, user)| user.unsigned_abs()),
        channels: channels.into_iter().map(i64::unsigned_abs).collect(),
    }))
}

fn winning_slot(round_no: i64, root: Vec<u8>) -> Result<i16, LotteryError> {
    let root: [u8; 32] = root.try_into().map_err(|_| LotteryError::InvalidState)?;
    let mut rng = DomainRng::derive(
        RootSeed::from_bytes(root),
        OperationId::from_uuid(Uuid::from_u128(u128::from(round_no.unsigned_abs()))),
        "lottery.winning-slot.v1",
    );
    let slot = rng.sample_uniform_below(LOTTERY_SLOTS.unsigned_abs())?;
    i16::try_from(slot).map_err(|_| LotteryError::InvalidState)
}

/// The ticket of a deleted account counts as a house ticket.
async fn ticket_holder(
    tx: &mut Transaction<'_, Postgres>,
    round_no: i64,
    slot: i16,
) -> Result<Option<(Uuid, i64)>, sqlx::Error> {
    sqlx::query_as(
        "SELECT p.id, p.discord_user_id FROM lottery_tickets t JOIN players p ON p.id = t.player_id \
          WHERE t.round_no = $1 AND t.slot = $2 AND p.status <> 'DELETED'",
    )
    .bind(round_no)
    .bind(slot)
    .fetch_optional(&mut **tx)
    .await
}

/// The real stakes and the house subsidy stay apart in the ledger.
async fn pay(
    tx: &mut Transaction<'_, Postgres>,
    round_no: i64,
    player_id: Uuid,
    real_tickets: i64,
) -> Result<(), LotteryError> {
    let from_stakes = LOTTERY_PRIZE.min(real_tickets * LOTTERY_TICKET_PRICE);
    let subsidy = LOTTERY_PRIZE - from_stakes;
    let key = format!("lottery:round:{round_no}");
    let operation_id = child_operation(tx, player_id, PRIZE_KIND, &key).await?;
    sqlx::query(
        "UPDATE player_balances SET wallet = wallet + $2, updated_at = now() WHERE player_id = $1",
    )
    .bind(player_id)
    .bind(LOTTERY_PRIZE)
    .execute(&mut **tx)
    .await?;
    let ledger_id = OperationId::new().as_uuid();
    sqlx::query(
        "INSERT INTO ledger_transactions (id, operation_id, kind, provenance) VALUES ($1, $2, $3, $4)",
    )
    .bind(ledger_id)
    .bind(operation_id)
    .bind(PRIZE_KIND)
    .bind(json!({
        "round_no": round_no,
        "real_tickets": real_tickets,
        "LOTTERY_STAKES": from_stakes,
        "LOTTERY_HOUSE_SUBSIDY": subsidy,
    }))
    .execute(&mut **tx)
    .await?;
    sqlx::query(
        "INSERT INTO ledger_postings \
             (transaction_id, sequence, player_id, account_kind, amount, metadata) \
         SELECT $1, sequence, player_id, account_kind, amount, metadata FROM (VALUES \
             (0::SMALLINT, $2::UUID, 'WALLET', $3::BIGINT, '{}'::JSONB), \
             (1::SMALLINT, NULL, 'SYSTEM', -$4::BIGINT, '{\"source\": \"LOTTERY_STAKES\"}'), \
             (2::SMALLINT, NULL, 'SYSTEM', -$5::BIGINT, '{\"source\": \"LOTTERY_HOUSE_SUBSIDY\"}') \
         ) AS posting (sequence, player_id, account_kind, amount, metadata) WHERE amount <> 0",
    )
    .bind(ledger_id)
    .bind(player_id)
    .bind(LOTTERY_PRIZE)
    .bind(from_stakes)
    .bind(subsidy)
    .execute(&mut **tx)
    .await?;
    close_child_operation(tx, operation_id, player_id, "lottery.prize_paid").await?;
    Ok(())
}
