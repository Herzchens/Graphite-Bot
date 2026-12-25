//! `/pay`: one-way Wallet transfer between registered players (Spec §58, 0% fee).
//!
//! Gates and limits are exact source values: fresh accounts need 72 h of age and Account Level 10
//! (waived after at least one Rebirth); the rolling 24 h outbound principal cap is
//! `min(10,000,000, 50,000 + 5,000 * (200 * Rebirth + AccountLevel))`; successful pays are spaced by
//! 5 s and limited to 30 per rolling hour. There is no memo, anonymous mode or fee.

use blake3::Hasher;
use graphite_core::{OperationId, RootSeed};
use graphite_progression::account_level;
use serde::{Deserialize, Serialize};
use sqlx::{Postgres, Row, Transaction};
use thiserror::Error;
use uuid::Uuid;

pub const PAY_OPERATION_KIND: &str = "PAY";
pub const PAY_OPERATION_POLICY_VERSION: i32 = 1;
pub const PAY_MIN_ACCOUNT_AGE_SECONDS: i64 = 72 * 3_600;
pub const PAY_MIN_ACCOUNT_LEVEL: u16 = 10;
pub const PAY_HARD_CAP_24H: i64 = 10_000_000;
pub const PAY_BASE_CAP_24H: i64 = 50_000;
pub const PAY_CAP_PER_PROGRESS_POINT: i64 = 5_000;
pub const PAY_COOLDOWN_MILLIS: i64 = 5_000;
pub const PAY_MAX_PER_HOUR: i64 = 30;
const LEDGER_KIND: &str = "PAY_TRANSFER";
const OUTBOX_TOPIC: &str = "pay.transfer.committed";

/// `PayCap24h = min(10,000,000, 50,000 + 5,000 * (200 * Rebirth + AccountLevel))`.
#[must_use]
pub fn pay_cap_24h(rebirth_count: u64, account_level: u16) -> i64 {
    let progress = rebirth_count
        .saturating_mul(200)
        .saturating_add(u64::from(account_level));
    let progress = i64::try_from(progress).unwrap_or(i64::MAX);
    PAY_BASE_CAP_24H
        .saturating_add(PAY_CAP_PER_PROGRESS_POINT.saturating_mul(progress))
        .min(PAY_HARD_CAP_24H)
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct PayReceiptV1 {
    pub operation_id: Uuid,
    pub sender_id: Uuid,
    pub recipient_id: Uuid,
    pub amount: i64,
    pub sender_wallet_after: i64,
}

#[derive(Debug, Error)]
pub enum PayError {
    #[error("amount must be positive")]
    InvalidAmount,
    #[error("you cannot pay yourself")]
    SelfPay,
    #[error("the recipient is not registered")]
    RecipientNotRegistered,
    #[error("your account does not exist")]
    SenderNotFound,
    #[error("an account involved in this payment is not active ({0})")]
    AccountNotActive(String),
    #[error("insufficient Wallet: available {available}, requested {requested}")]
    InsufficientWallet { available: i64, requested: i64 },
    #[error("outbound payments require a 72h-old account at Account Level 10 (or one Rebirth)")]
    FreshAccountGate,
    #[error("wait another {} s", crate::seconds(u64::try_from(*remaining_millis).unwrap_or(0)))]
    Cooldown { remaining_millis: i64 },
    #[error("hourly limit of 30 successful pays reached")]
    HourlyLimit,
    #[error("24h outbound cap {cap} exceeded: already sent {sent}, requested {requested}")]
    DailyCap { cap: i64, sent: i64, requested: i64 },
    #[error("Discord snowflake is outside the signed database range")]
    SnowflakeOutOfRange,
    #[error("external request key was reused with different pay provenance")]
    IdempotencyConflict,
    #[error("stored pay operation is not a valid committed receipt")]
    StoredOperationIntegrityMismatch,
    #[error("stored pay operation RNG root is malformed")]
    InvalidStoredRngRoot,
    #[error("progression state is invalid")]
    Progression,
    #[error("arithmetic overflow")]
    Overflow,
    #[error("serialization failed: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("database error: {0}")]
    Database(Box<sqlx::Error>),
}

impl From<sqlx::Error> for PayError {
    fn from(value: sqlx::Error) -> Self {
        Self::Database(Box::new(value))
    }
}

#[must_use]
pub fn pay_request_hash_v1(recipient_discord_user_id: u64, amount: i64) -> [u8; 32] {
    let mut hasher = Hasher::new();
    hasher.update(b"graphite.operation.pay.v1\0");
    hasher.update(&recipient_discord_user_id.to_be_bytes());
    hasher.update(&amount.to_be_bytes());
    *hasher.finalize().as_bytes()
}

/// Commits (or replays) one `/pay` in the caller-supplied transaction. Any error means the
/// transaction must be dropped: nothing is persisted.
pub async fn commit_pay_request_v1(
    mut tx: Transaction<'_, Postgres>,
    sender_discord_user_id: u64,
    external_request_key: &str,
    recipient_discord_user_id: u64,
    amount: i64,
) -> Result<PayReceiptV1, PayError> {
    if amount <= 0 {
        return Err(PayError::InvalidAmount);
    }
    if sender_discord_user_id == recipient_discord_user_id {
        return Err(PayError::SelfPay);
    }
    let sender_discord =
        i64::try_from(sender_discord_user_id).map_err(|_| PayError::SnowflakeOutOfRange)?;
    let recipient_discord =
        i64::try_from(recipient_discord_user_id).map_err(|_| PayError::SnowflakeOutOfRange)?;
    let request_hash = pay_request_hash_v1(recipient_discord_user_id, amount);

    let (operation_id, sender_id) =
        match lock_operation(&mut tx, sender_discord, external_request_key, &request_hash).await? {
            Resolution::Replay(receipt) => {
                tx.commit().await?;
                return Ok(receipt);
            }
            Resolution::Pending {
                operation_id,
                player_id,
            } => (operation_id, player_id),
        };

    let recipient_id: Uuid = sqlx::query_scalar(
        "SELECT id FROM players WHERE discord_user_id = $1 AND status <> 'DELETED'",
    )
    .bind(recipient_discord)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(PayError::RecipientNotRegistered)?;

    // Lock both balances in a canonical id order so two opposite pays cannot deadlock.
    // NO KEY UPDATE: each sender already key-share locks its own player row through the
    // `operations` foreign key, which `FOR UPDATE` would conflict with.
    let rows = sqlx::query(
        "SELECT p.id, p.status, p.rebirth_count, b.wallet, \
                FLOOR(EXTRACT(EPOCH FROM (clock_timestamp() - p.created_at)))::BIGINT AS age_seconds \
           FROM players p JOIN player_balances b ON b.player_id = p.id \
          WHERE p.id = ANY($1) ORDER BY p.id FOR NO KEY UPDATE OF p, b",
    )
    .bind(vec![sender_id, recipient_id])
    .fetch_all(&mut *tx)
    .await?;
    let mut sender = None;
    for row in &rows {
        let id: Uuid = row.try_get("id")?;
        let status: String = row.try_get("status")?;
        if status != "ACTIVE" {
            return Err(PayError::AccountNotActive(status));
        }
        if id == sender_id {
            let rebirth: i64 = row.try_get("rebirth_count")?;
            let wallet: i64 = row.try_get("wallet")?;
            let age: i64 = row.try_get("age_seconds")?;
            sender = Some((rebirth, wallet, age));
        }
    }
    if rows.len() != 2 {
        return Err(PayError::RecipientNotRegistered);
    }
    let (rebirth, wallet, age_seconds) = sender.ok_or(PayError::SenderNotFound)?;
    if wallet < amount {
        return Err(PayError::InsufficientWallet {
            available: wallet,
            requested: amount,
        });
    }

    let account_xp: i64 =
        sqlx::query_scalar("SELECT account_xp FROM player_progression WHERE player_id = $1")
            .bind(sender_id)
            .fetch_one(&mut *tx)
            .await?;
    let level = account_level(account_xp).map_err(|_| PayError::Progression)?;
    let rebirth = u64::try_from(rebirth).map_err(|_| PayError::Progression)?;
    if rebirth == 0 && (age_seconds < PAY_MIN_ACCOUNT_AGE_SECONDS || level < PAY_MIN_ACCOUNT_LEVEL)
    {
        return Err(PayError::FreshAccountGate);
    }

    let (sent_24h, last_millis_ago, last_hour_count): (i64, Option<i64>, i64) = sqlx::query_as(
        "SELECT COALESCE(SUM(amount), 0)::BIGINT, \
                FLOOR(EXTRACT(EPOCH FROM (clock_timestamp() - MAX(created_at))) * 1000)::BIGINT, \
                COUNT(*) FILTER (WHERE created_at > clock_timestamp() - interval '1 hour')::BIGINT \
           FROM player_pay_transfers \
          WHERE sender_id = $1 AND created_at > clock_timestamp() - interval '24 hours'",
    )
    .bind(sender_id)
    .fetch_one(&mut *tx)
    .await?;
    if let Some(elapsed) = last_millis_ago
        && elapsed < PAY_COOLDOWN_MILLIS
    {
        return Err(PayError::Cooldown {
            remaining_millis: PAY_COOLDOWN_MILLIS - elapsed,
        });
    }
    if last_hour_count >= PAY_MAX_PER_HOUR {
        return Err(PayError::HourlyLimit);
    }
    let cap = pay_cap_24h(rebirth, level);
    if sent_24h.checked_add(amount).ok_or(PayError::Overflow)? > cap {
        return Err(PayError::DailyCap {
            cap,
            sent: sent_24h,
            requested: amount,
        });
    }

    sqlx::query(
        "UPDATE player_balances SET wallet = wallet - $2, updated_at = now() WHERE player_id = $1",
    )
    .bind(sender_id)
    .bind(amount)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE player_balances SET wallet = wallet + $2, updated_at = now() WHERE player_id = $1",
    )
    .bind(recipient_id)
    .bind(amount)
    .execute(&mut *tx)
    .await?;

    let ledger_id = OperationId::new().as_uuid();
    sqlx::query(
        "INSERT INTO ledger_transactions (id, operation_id, kind, provenance) VALUES ($1, $2, $3, $4)",
    )
    .bind(ledger_id)
    .bind(operation_id)
    .bind(LEDGER_KIND)
    .bind(serde_json::json!({"fee": 0, "amount": amount}))
    .execute(&mut *tx)
    .await?;
    for (sequence, player, delta) in [(0_i16, sender_id, -amount), (1, recipient_id, amount)] {
        sqlx::query(
            "INSERT INTO ledger_postings (transaction_id, sequence, player_id, account_kind, amount) \
             VALUES ($1, $2, $3, 'WALLET', $4)",
        )
        .bind(ledger_id)
        .bind(sequence)
        .bind(player)
        .bind(delta)
        .execute(&mut *tx)
        .await?;
    }
    sqlx::query(
        "INSERT INTO player_pay_transfers (operation_id, sender_id, recipient_id, amount) VALUES ($1, $2, $3, $4)",
    )
    .bind(operation_id)
    .bind(sender_id)
    .bind(recipient_id)
    .bind(amount)
    .execute(&mut *tx)
    .await?;

    let receipt = PayReceiptV1 {
        operation_id,
        sender_id,
        recipient_id,
        amount,
        sender_wallet_after: wallet - amount,
    };
    let payload = serde_json::to_value(&receipt)?;
    let updated = sqlx::query(
        "UPDATE operations SET state = 'COMMITTED', result = $1, committed_at = clock_timestamp() \
         WHERE id = $2 AND player_id = $3 AND state = 'PENDING'",
    )
    .bind(payload.clone())
    .bind(operation_id)
    .bind(sender_id)
    .execute(&mut *tx)
    .await?;
    if updated.rows_affected() != 1 {
        return Err(PayError::StoredOperationIntegrityMismatch);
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
    Replay(PayReceiptV1),
    Pending { operation_id: Uuid, player_id: Uuid },
}

async fn lock_operation(
    tx: &mut Transaction<'_, Postgres>,
    actor: i64,
    key: &str,
    request_hash: &[u8; 32],
) -> Result<Resolution, PayError> {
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
        .ok_or(PayError::SenderNotFound)?;
        sqlx::query(
            "INSERT INTO operations (id, external_request_key, actor_discord_user_id, player_id, \
             kind, state, policy_version, request_hash, rng_root) \
             VALUES ($1, $2, $3, $4, $5, 'PENDING', $6, $7, $8) ON CONFLICT (external_request_key) DO NOTHING",
        )
        .bind(OperationId::new().as_uuid())
        .bind(key)
        .bind(actor)
        .bind(player_id)
        .bind(PAY_OPERATION_KIND)
        .bind(PAY_OPERATION_POLICY_VERSION)
        .bind(request_hash.as_slice())
        .bind(RootSeed::generate().as_bytes().as_slice())
        .execute(&mut **tx)
        .await?;
        row = sqlx::query(SELECT)
            .bind(key)
            .fetch_optional(&mut **tx)
            .await?;
    }
    let row = row.ok_or(PayError::IdempotencyConflict)?;
    let operation_id: Uuid = row.try_get("id")?;
    let stored_player: Option<Uuid> = row.try_get("player_id")?;
    let stored_hash: Vec<u8> = row.try_get("request_hash")?;
    let kind: String = row.try_get("kind")?;
    let policy_version: i32 = row.try_get("policy_version")?;
    let stored_actor: Option<i64> = row.try_get("actor_discord_user_id")?;
    if stored_actor != Some(actor)
        || kind != PAY_OPERATION_KIND
        || policy_version != PAY_OPERATION_POLICY_VERSION
        || stored_hash.as_slice() != request_hash.as_slice()
    {
        return Err(PayError::IdempotencyConflict);
    }
    let player_id = stored_player.ok_or(PayError::StoredOperationIntegrityMismatch)?;
    let state: String = row.try_get("state")?;
    if state == "COMMITTED" {
        let value: Option<serde_json::Value> = row.try_get("result")?;
        let receipt: PayReceiptV1 =
            serde_json::from_value(value.ok_or(PayError::StoredOperationIntegrityMismatch)?)?;
        if receipt.operation_id != operation_id || receipt.sender_id != player_id {
            return Err(PayError::StoredOperationIntegrityMismatch);
        }
        return Ok(Resolution::Replay(receipt));
    }
    if state != "PENDING" {
        return Err(PayError::StoredOperationIntegrityMismatch);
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
    fn cap_matches_the_documented_examples() {
        assert_eq!(pay_cap_24h(0, 10), 100_000);
        assert_eq!(pay_cap_24h(0, 50), 300_000);
        assert_eq!(pay_cap_24h(0, 100), 550_000);
        assert_eq!(pay_cap_24h(0, 200), 1_050_000);
        assert_eq!(pay_cap_24h(1, 1), 1_055_000);
        assert_eq!(pay_cap_24h(5, 1), 5_055_000);
        assert_eq!(pay_cap_24h(1_000, 200), PAY_HARD_CAP_24H);
        assert_eq!(pay_cap_24h(u64::MAX, u16::MAX), PAY_HARD_CAP_24H);
    }

    #[test]
    fn request_hash_binds_recipient_and_amount() {
        assert_ne!(pay_request_hash_v1(1, 10), pay_request_hash_v1(2, 10));
        assert_ne!(pay_request_hash_v1(1, 10), pay_request_hash_v1(1, 11));
    }
}
