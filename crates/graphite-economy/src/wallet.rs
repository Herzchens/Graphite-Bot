use graphite_core::OperationId;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{Postgres, Row, Transaction};
use thiserror::Error;
use uuid::Uuid;

use crate::bank::{BankError, WithdrawalSource};

const WALLET_SPEND_POLICY_VERSION: i32 = 1;
const WALLET_SPEND_LEDGER_KIND: &str = "WALLET_SPEND";

/// The Bank withdrawal made inside a Wallet spend by the player's `auto_pull` setting.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct BankPull {
    pub gross_amount: i64,
    pub fee_amount: i64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LockedWalletSpendContext {
    pub operation_id: Uuid,
    pub player_id: Uuid,
    pub wallet: i64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WalletSpendRequest {
    pub operation_id: Uuid,
    pub player_id: Uuid,
    pub amount: i64,
    pub source: String,
    pub provenance: Value,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct WalletSpendReceipt {
    pub ledger_transaction_id: Uuid,
    pub operation_id: Uuid,
    pub player_id: Uuid,
    pub amount: i64,
    pub source: String,
    pub wallet_before: i64,
    pub wallet_after: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bank_pull: Option<BankPull>,
}

#[derive(Debug, Error)]
pub enum WalletSpendError {
    #[error("database error: {0}")]
    Database(Box<sqlx::Error>),
    #[error("Wallet spend amount must be a positive integer")]
    InvalidAmount,
    #[error("Wallet spend source must not be empty")]
    InvalidSource,
    #[error("Wallet spend provenance must be a non-empty JSON object")]
    InvalidProvenance,
    #[error("player does not exist")]
    PlayerNotFound,
    #[error("Wallet spending requires an ACTIVE account; current status is {0}")]
    AccountFrozen(String),
    #[error("owning operation does not exist")]
    OperationNotFound,
    #[error("owning operation targets a different player")]
    OperationPlayerMismatch,
    #[error("owning operation cannot accept a new Wallet spend in state {0}")]
    OperationTerminal(String),
    #[error("Wallet has {available} Money but {requested} is required")]
    InsufficientWallet { available: i64, requested: i64 },
    #[error("the owning operation already has a different monetary ledger mutation")]
    MutationConflict,
    #[error("stored Wallet spend ledger state is invalid: {0}")]
    InvalidStoredSpend(String),
    #[error("Wallet arithmetic exceeded the supported persistence range")]
    ArithmeticOverflow,
    #[error(transparent)]
    Bank(Box<BankError>),
}

impl From<BankError> for WalletSpendError {
    fn from(value: BankError) -> Self {
        Self::Bank(Box::new(value))
    }
}

impl From<sqlx::Error> for WalletSpendError {
    fn from(value: sqlx::Error) -> Self {
        Self::Database(Box::new(value))
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
struct WalletSpendLedgerProvenance {
    wallet_spend_policy_version: i32,
    source: String,
    request_provenance: Value,
    receipt: WalletSpendReceipt,
}

/// Acquires the canonical locks needed before a caller resolves a later Wallet-denominated
/// service cost whose amount is not known until item/service state has been locked.
///
/// Lock order is `operation -> player/balance`. The returned value is a snapshot, not the lock
/// owner: PostgreSQL retains the row locks on the supplied transaction until commit/rollback.
/// Callers may then acquire item/service locks and finally invoke [`apply_wallet_spend`] in the
/// same transaction without creating an `item -> balance` lock-order inversion.
///
/// This boundary is for a *new* monetary mutation only. The owning operation must still be
/// `PENDING` and must not already own a ledger transaction. Replay of a completed Wallet spend is
/// handled by [`apply_wallet_spend`] itself; a higher-level committed operation should be replayed
/// by its operation owner before re-entering a new-settlement path.
pub async fn lock_new_wallet_spend_context(
    tx: &mut Transaction<'_, Postgres>,
    operation_id: Uuid,
    player_id: Uuid,
) -> Result<LockedWalletSpendContext, WalletSpendError> {
    let (operation_player_id, operation_state) = lock_wallet_operation(tx, operation_id).await?;
    ensure_operation_player(operation_player_id, player_id)?;
    if operation_state != "PENDING" {
        return Err(WalletSpendError::OperationTerminal(operation_state));
    }
    if lock_existing_ledger(tx, operation_id).await?.is_some() {
        return Err(WalletSpendError::MutationConflict);
    }

    let wallet = lock_active_balance(tx, player_id).await?.wallet;
    Ok(LockedWalletSpendContext {
        operation_id,
        player_id,
        wallet,
    })
}

/// The most [`apply_wallet_spend`] can take now: the Wallet, plus what an auto-pull could add. Takes
/// the same player and balance locks, so callers that price a cost first check against this.
pub async fn spendable_money(
    tx: &mut Transaction<'_, Postgres>,
    player_id: Uuid,
) -> Result<i64, WalletSpendError> {
    let balance = lock_active_balance(tx, player_id).await?;
    if !balance.auto_pull {
        return Ok(balance.wallet);
    }
    let source = WithdrawalSource::lock(tx, player_id, balance.bank).await?;
    Ok(balance.wallet.saturating_add(source.max_net()?))
}

/// Atomically settles one already-resolved Wallet-only Money sink inside an owning
/// gameplay/service transaction.
///
/// The caller must resolve and own `request.operation_id` first. Lock order is
/// `operation -> player/balance`; later item/service locks may follow in the same
/// transaction. When a caller must resolve the spend amount from mutable item/service state, it
/// should call [`lock_new_wallet_spend_context`] first so balance ownership precedes those later
/// locks. The operation remains `PENDING` and outbox settlement remains the responsibility of the
/// owning lifecycle.
///
/// When the Wallet is short and the player turned `auto_pull` on (Spec §5.1), the missing net
/// amount is withdrawn from the Bank through the same fee-aware path as `/bank withdraw`, in the
/// same ledger transaction, and the player is notified. PROPOSED: the minimum withdrawal still
/// applies (the surplus stays in the Wallet), and no pull happens while a liability is owed.
/// Otherwise this fails closed with [`WalletSpendError::InsufficientWallet`].
///
/// The current ledger schema permits exactly one `ledger_transactions` row per
/// operation. This function therefore owns that operation's monetary ledger row and
/// is replay-idempotent by `operation_id`. A future lifecycle with multiple monetary
/// legs must compose those legs into one balanced ledger transaction (or first
/// evidence and migrate a different schema) rather than calling this primitive more
/// than once with different input.
pub async fn apply_wallet_spend(
    tx: &mut Transaction<'_, Postgres>,
    request: &WalletSpendRequest,
) -> Result<WalletSpendReceipt, WalletSpendError> {
    validate_request(request)?;

    let (operation_player_id, operation_state) =
        lock_wallet_operation(tx, request.operation_id).await?;
    ensure_operation_player(operation_player_id, request.player_id)?;

    if let Some(row) = lock_existing_ledger(tx, request.operation_id).await? {
        return replay_wallet_spend(tx, row, request).await;
    }

    if operation_state != "PENDING" {
        return Err(WalletSpendError::OperationTerminal(operation_state));
    }

    let balance = lock_active_balance(tx, request.player_id).await?;
    let wallet_before = balance.wallet;
    let bank_pull = if wallet_before < request.amount {
        Some(pull_from_bank(tx, request, &balance).await?)
    } else {
        None
    };
    let (pulled_gross, pulled_net) = match bank_pull {
        Some(pull) => (pull.gross_amount, pull.net_amount()?),
        None => (0, 0),
    };
    let wallet_after = wallet_before
        .checked_add(pulled_net)
        .and_then(|wallet| wallet.checked_sub(request.amount))
        .ok_or(WalletSpendError::ArithmeticOverflow)?;

    let balance_update = sqlx::query(
        "UPDATE player_balances SET wallet = $1, bank = $2, updated_at = now() WHERE player_id = $3",
    )
    .bind(wallet_after)
    .bind(balance.bank - pulled_gross)
    .bind(request.player_id)
    .execute(&mut **tx)
    .await?;
    if balance_update.rows_affected() != 1 {
        return Err(WalletSpendError::PlayerNotFound);
    }

    let receipt = WalletSpendReceipt {
        ledger_transaction_id: OperationId::new().as_uuid(),
        operation_id: request.operation_id,
        player_id: request.player_id,
        amount: request.amount,
        source: request.source.clone(),
        wallet_before,
        wallet_after,
        bank_pull,
    };
    let ledger_provenance = WalletSpendLedgerProvenance {
        wallet_spend_policy_version: WALLET_SPEND_POLICY_VERSION,
        source: request.source.clone(),
        request_provenance: request.provenance.clone(),
        receipt: receipt.clone(),
    };
    let ledger_provenance = serde_json::to_value(ledger_provenance).map_err(|error| {
        WalletSpendError::InvalidStoredSpend(format!("failed to serialize provenance: {error}"))
    })?;

    sqlx::query(
        "INSERT INTO ledger_transactions (id, operation_id, kind, provenance) VALUES ($1, $2, $3, $4)",
    )
    .bind(receipt.ledger_transaction_id)
    .bind(request.operation_id)
    .bind(WALLET_SPEND_LEDGER_KIND)
    .bind(ledger_provenance)
    .execute(&mut **tx)
    .await?;

    for (sequence, (player_id, account, amount)) in (0_i16..).zip(expected_postings(&receipt)?) {
        insert_posting(
            tx,
            receipt.ledger_transaction_id,
            sequence,
            player_id,
            account,
            amount,
        )
        .await?;
    }

    Ok(receipt)
}

impl BankPull {
    fn net_amount(self) -> Result<i64, WalletSpendError> {
        self.gross_amount
            .checked_sub(self.fee_amount)
            .filter(|net| *net > 0 && self.fee_amount >= 0)
            .ok_or(WalletSpendError::ArithmeticOverflow)
    }
}

/// Withdraws what the spend is short of and queues the notice. The caller updates the balances and
/// writes the postings.
async fn pull_from_bank(
    tx: &mut Transaction<'_, Postgres>,
    request: &WalletSpendRequest,
    balance: &LockedBalance,
) -> Result<BankPull, WalletSpendError> {
    let insufficient = WalletSpendError::InsufficientWallet {
        available: balance.wallet,
        requested: request.amount,
    };
    if !balance.auto_pull {
        return Err(insufficient);
    }
    let source = WithdrawalSource::lock(tx, request.player_id, balance.bank).await?;
    let Some(gross_amount) = source.gross_for_net(request.amount - balance.wallet)? else {
        return Err(insufficient);
    };
    let fee_amount = source
        .withdraw(tx, request.operation_id, gross_amount)
        .await?;
    sqlx::query(
        "SELECT graphite_notify($1, 'ECONOMY', 'BANK_AUTO_PULL', $2, \
         jsonb_build_object('fee', $3::BIGINT), $4)",
    )
    .bind(request.player_id)
    .bind(format!("auto-pull:{}", request.operation_id))
    .bind(fee_amount)
    .bind(gross_amount)
    .execute(&mut **tx)
    .await?;
    Ok(BankPull {
        gross_amount,
        fee_amount,
    })
}

type Posting = (Option<Uuid>, &'static str, i64);

/// The spend itself, then the Bank pull's legs if there was one.
fn expected_postings(receipt: &WalletSpendReceipt) -> Result<Vec<Posting>, WalletSpendError> {
    let player = Some(receipt.player_id);
    let mut postings = vec![
        (player, "WALLET", -receipt.amount),
        (None, "SYSTEM", receipt.amount),
    ];
    if let Some(pull) = receipt.bank_pull {
        postings.push((player, "BANK", -pull.gross_amount));
        postings.push((player, "WALLET", pull.net_amount()?));
        if pull.fee_amount > 0 {
            postings.push((None, "SYSTEM", pull.fee_amount));
        }
    }
    Ok(postings)
}

fn validate_request(request: &WalletSpendRequest) -> Result<(), WalletSpendError> {
    if request.amount <= 0 {
        return Err(WalletSpendError::InvalidAmount);
    }
    if request.source.trim().is_empty() {
        return Err(WalletSpendError::InvalidSource);
    }
    let Value::Object(fields) = &request.provenance else {
        return Err(WalletSpendError::InvalidProvenance);
    };
    if fields.is_empty() {
        return Err(WalletSpendError::InvalidProvenance);
    }
    Ok(())
}

async fn lock_wallet_operation(
    tx: &mut Transaction<'_, Postgres>,
    operation_id: Uuid,
) -> Result<(Option<Uuid>, String), WalletSpendError> {
    let operation = sqlx::query("SELECT player_id, state FROM operations WHERE id = $1 FOR UPDATE")
        .bind(operation_id)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(WalletSpendError::OperationNotFound)?;
    Ok((operation.try_get("player_id")?, operation.try_get("state")?))
}

fn ensure_operation_player(
    operation_player_id: Option<Uuid>,
    player_id: Uuid,
) -> Result<(), WalletSpendError> {
    if operation_player_id.is_some_and(|stored| stored != player_id) {
        return Err(WalletSpendError::OperationPlayerMismatch);
    }
    Ok(())
}

async fn lock_existing_ledger(
    tx: &mut Transaction<'_, Postgres>,
    operation_id: Uuid,
) -> Result<Option<sqlx::postgres::PgRow>, WalletSpendError> {
    Ok(sqlx::query(
        r#"
        SELECT id, kind, provenance
          FROM ledger_transactions
         WHERE operation_id = $1
         FOR UPDATE
        "#,
    )
    .bind(operation_id)
    .fetch_optional(&mut **tx)
    .await?)
}

struct LockedBalance {
    wallet: i64,
    bank: i64,
    /// The setting is on and nothing is owed.
    auto_pull: bool,
}

async fn lock_active_balance(
    tx: &mut Transaction<'_, Postgres>,
    player_id: Uuid,
) -> Result<LockedBalance, WalletSpendError> {
    let player = sqlx::query(
        r#"
        SELECT p.status, b.wallet, b.bank,
               b.liability = 0 AND COALESCE(
                   (SELECT s.auto_pull FROM player_settings s WHERE s.player_id = p.id),
                   FALSE) AS auto_pull
          FROM players p
          JOIN player_balances b ON b.player_id = p.id
         WHERE p.id = $1
           AND p.status <> 'DELETED'
         FOR NO KEY UPDATE OF p, b
        "#,
    )
    .bind(player_id)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(WalletSpendError::PlayerNotFound)?;
    let status: String = player.try_get("status")?;
    if status != "ACTIVE" {
        return Err(WalletSpendError::AccountFrozen(status));
    }
    Ok(LockedBalance {
        wallet: player.try_get("wallet")?,
        bank: player.try_get("bank")?,
        auto_pull: player.try_get("auto_pull")?,
    })
}

async fn replay_wallet_spend(
    tx: &mut Transaction<'_, Postgres>,
    row: sqlx::postgres::PgRow,
    request: &WalletSpendRequest,
) -> Result<WalletSpendReceipt, WalletSpendError> {
    let stored_transaction_id: Uuid = row.try_get("id")?;
    let stored_kind: String = row.try_get("kind")?;
    if stored_kind != WALLET_SPEND_LEDGER_KIND {
        return Err(WalletSpendError::MutationConflict);
    }

    let provenance: Value = row.try_get("provenance")?;
    let stored: WalletSpendLedgerProvenance =
        serde_json::from_value(provenance).map_err(|error| {
            WalletSpendError::InvalidStoredSpend(format!("invalid provenance payload: {error}"))
        })?;
    if stored.wallet_spend_policy_version != WALLET_SPEND_POLICY_VERSION
        || stored_transaction_id != stored.receipt.ledger_transaction_id
        || stored.receipt.operation_id != request.operation_id
        || stored.receipt.player_id != request.player_id
        || stored.receipt.amount != request.amount
        || stored.receipt.source != request.source
        || stored.source != request.source
        || stored.request_provenance != request.provenance
    {
        return Err(WalletSpendError::MutationConflict);
    }
    let pulled = match stored.receipt.bank_pull {
        Some(pull) => pull.net_amount()?,
        None => 0,
    };
    let after = stored
        .receipt
        .wallet_before
        .checked_add(pulled)
        .and_then(|wallet| wallet.checked_sub(stored.receipt.amount))
        .ok_or(WalletSpendError::ArithmeticOverflow)?;
    // A pull only happens when the Wallet was short, and no other spend may overdraw it.
    if stored.receipt.wallet_after != after
        || after < 0
        || (stored.receipt.wallet_before < stored.receipt.amount)
            != stored.receipt.bank_pull.is_some()
    {
        return Err(WalletSpendError::InvalidStoredSpend(
            "receipt Wallet arithmetic does not reconcile".to_owned(),
        ));
    }

    validate_postings(tx, &stored.receipt).await?;
    Ok(stored.receipt)
}

async fn validate_postings(
    tx: &mut Transaction<'_, Postgres>,
    receipt: &WalletSpendReceipt,
) -> Result<(), WalletSpendError> {
    let rows = sqlx::query(
        r#"
        SELECT sequence, player_id, account_kind, amount
          FROM ledger_postings
         WHERE transaction_id = $1
         ORDER BY sequence ASC
        "#,
    )
    .bind(receipt.ledger_transaction_id)
    .fetch_all(&mut **tx)
    .await?;
    let expected = expected_postings(receipt)?;
    if rows.len() != expected.len() {
        return Err(WalletSpendError::InvalidStoredSpend(
            "unexpected number of ledger postings".to_owned(),
        ));
    }
    for ((sequence, row), (player, account, amount)) in (0_i16..).zip(&rows).zip(expected) {
        if row.try_get::<i16, _>("sequence")? != sequence
            || row.try_get::<Option<Uuid>, _>("player_id")? != player
            || row.try_get::<String, _>("account_kind")? != account
            || row.try_get::<i64, _>("amount")? != amount
        {
            return Err(WalletSpendError::InvalidStoredSpend(
                "a ledger posting does not match the stored receipt".to_owned(),
            ));
        }
    }

    Ok(())
}

async fn insert_posting(
    tx: &mut Transaction<'_, Postgres>,
    transaction_id: Uuid,
    sequence: i16,
    player_id: Option<Uuid>,
    account_kind: &str,
    amount: i64,
) -> Result<(), WalletSpendError> {
    sqlx::query(
        "INSERT INTO ledger_postings (transaction_id, sequence, player_id, account_kind, amount) VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(transaction_id)
    .bind(sequence)
    .bind(player_id)
    .bind(account_kind)
    .bind(amount)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn request() -> WalletSpendRequest {
        WalletSpendRequest {
            operation_id: Uuid::nil(),
            player_id: Uuid::nil(),
            amount: 1,
            source: "TEST_SERVICE_COST".to_owned(),
            provenance: json!({"origin":"unit_test"}),
        }
    }

    #[test]
    fn request_requires_positive_amount_source_and_provenance() {
        let mut input = request();
        input.amount = 0;
        assert!(matches!(
            validate_request(&input),
            Err(WalletSpendError::InvalidAmount)
        ));

        let mut input = request();
        input.source.clear();
        assert!(matches!(
            validate_request(&input),
            Err(WalletSpendError::InvalidSource)
        ));

        let mut input = request();
        input.provenance = json!({});
        assert!(matches!(
            validate_request(&input),
            Err(WalletSpendError::InvalidProvenance)
        ));
    }
}
