//! Operator rollback of one committed operation (Spec §4.5 and §75): its Money, its Activity EXP
//! and the assets it delivered that are still where it put them. History is never edited; the
//! rollback is its own operation with compensating entries. A preview does the same work and rolls
//! it back, so it shows exactly what confirming would do.
//!
//! PROPOSED: each player's Wallet and Bank change is undone net. A debit is refunded to the Wallet,
//! a credit is clawed back from the Wallet, then Bank lots, and the rest is owed. Bank moves,
//! rollbacks, repayments, account deletion, Market, Trade, Lottery, escrow and running jobs are
//! refused. Assets that moved on are listed for review and open an enforcement case; consumed
//! inputs and Account XP are not restored.

use std::collections::BTreeMap;

use graphite_core::{OperationId, RootSeed};
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Postgres, Transaction};
use thiserror::Error;
use uuid::Uuid;

use crate::enforcement::{CaseError, open_case};
use crate::integrity_policy::RiskDimension;
use crate::liability::record_liability_event;
use crate::notifications::notify;

const OPERATION_KIND: &str = "OPERATOR_ROLLBACK";
const POLICY_VERSION: i32 = 1;
/// Where an item may be destroyed; anywhere else it is equipped, escrowed, in use or gone.
const RECLAIMABLE_LOCATIONS: [&str; 6] = [
    "TOOL_LOCKER",
    "ITEM_BAG",
    "CATCH_BAG",
    "TEMP_OVERFLOW",
    "PROCESSING_OUTPUT",
    "AQUARIUM",
];

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct RollbackPlayer {
    pub player_id: Uuid,
    /// Not stored, so deleting an account leaves no Discord ID behind in the receipt.
    #[serde(skip)]
    pub discord_user_id: u64,
    pub wallet_taken: i64,
    pub bank_taken: i64,
    pub owed: i64,
    pub refunded: i64,
    pub activity_xp_taken: i64,
    pub items_destroyed: Vec<String>,
    pub stacks_taken: Vec<String>,
    pub needs_review: Vec<String>,
    pub case_no: Option<i64>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RollbackReceiptV1 {
    pub operation_id: Uuid,
    pub source_operation_id: Uuid,
    pub source_kind: String,
    pub players: Vec<RollbackPlayer>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RollbackOutcome {
    /// Nothing was written.
    Preview(RollbackReceiptV1),
    Done(RollbackReceiptV1),
    AlreadyDone(RollbackReceiptV1),
}

#[derive(Debug, Error)]
pub enum RollbackError {
    #[error("there is no such operation")]
    UnknownOperation,
    #[error("only a committed operation can be rolled back")]
    NotCommitted,
    #[error("{0} cannot be rolled back")]
    Irreversible(String),
    #[error("that operation left nothing to reverse")]
    NothingToReverse,
    #[error("a rollback needs a reason of 1-500 characters")]
    BadReason,
    #[error("Discord snowflake is outside the signed database range")]
    SnowflakeOutOfRange,
    #[error("Bank state is inconsistent: {0}")]
    Bank(#[from] graphite_economy::BankError),
    #[error(transparent)]
    Case(#[from] CaseError),
    #[error("stored rollback is invalid: {0}")]
    Stored(#[from] serde_json::Error),
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),
}

fn reversible(kind: &str) -> bool {
    !matches!(
        kind,
        "BANK_DEPOSIT"
            | "BANK_WITHDRAW"
            | "ACCOUNT_DELETION"
            | "CATCH_EXTRACTION"
            | "LIABILITY_REPAYMENT"
            | OPERATION_KIND
    ) && !["MARKET", "TRADE", "LOTTERY"]
        .iter()
        .any(|family| kind.starts_with(family))
}

/// Previews without a `reason`; with one, performs the rollback once.
pub async fn rollback_operation_v1(
    pool: &PgPool,
    operator: u64,
    source: Uuid,
    reason: Option<&str>,
) -> Result<RollbackOutcome, RollbackError> {
    let operator = i64::try_from(operator).map_err(|_| RollbackError::SnowflakeOutOfRange)?;
    let reason = reason.map(str::trim);
    if reason.is_some_and(|text| text.is_empty() || text.chars().count() > 500) {
        return Err(RollbackError::BadReason);
    }
    let mut tx = pool.begin().await?;
    // The source row lock makes two rollbacks of one operation take turns.
    let (kind, state, actor_player): (String, String, Option<Uuid>) =
        sqlx::query_as("SELECT kind, state, player_id FROM operations WHERE id = $1 FOR UPDATE")
            .bind(source)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(RollbackError::UnknownOperation)?;
    let stored: Option<serde_json::Value> = sqlx::query_scalar(
        "SELECT receipt FROM operation_rollbacks WHERE source_operation_id = $1",
    )
    .bind(source)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some(stored) = stored {
        let mut receipt: RollbackReceiptV1 = serde_json::from_value(stored)?;
        for player in &mut receipt.players {
            player.discord_user_id = discord_id(&mut tx, player.player_id).await?;
        }
        return Ok(RollbackOutcome::AlreadyDone(receipt));
    }
    if state != "COMMITTED" {
        return Err(RollbackError::NotCommitted);
    }
    if !reversible(&kind) {
        return Err(RollbackError::Irreversible(kind));
    }
    let running: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM service_jobs WHERE operation_id = $1 AND state = 'RUNNING')",
    )
    .bind(source)
    .fetch_one(&mut *tx)
    .await?;
    if running {
        return Err(RollbackError::Irreversible(
            "a job that is still running".to_owned(),
        ));
    }

    let operation_id = OperationId::new().as_uuid();
    let hash = blake3::hash(format!("graphite.operation.rollback.v1:{source}").as_bytes());
    sqlx::query(
        "INSERT INTO operations (id, external_request_key, actor_discord_user_id, player_id, \
         kind, state, policy_version, request_hash, rng_root) \
         VALUES ($1, $2, $3, $4, $5, 'PENDING', $6, $7, $8)",
    )
    .bind(operation_id)
    .bind(format!("rollback:{source}"))
    .bind(operator)
    // Set at the end: a reference to the player now would take a share lock ahead of the ordered
    // player locks below.
    .bind(None::<Uuid>)
    .bind(OPERATION_KIND)
    .bind(POLICY_VERSION)
    .bind(hash.as_bytes().as_slice())
    .bind(RootSeed::generate().as_bytes().as_slice())
    .execute(&mut *tx)
    .await?;

    let money = money_changes(&mut tx, source, &kind).await?;
    let experience: Vec<(Uuid, i64)> = sqlx::query_as(
        "SELECT player_id, SUM((payload->'receipt'->>'amount')::BIGINT)::BIGINT \
           FROM progression_events \
          WHERE operation_id = $1 AND event_kind = 'ACTIVITY_XP_GRANTED' GROUP BY player_id",
    )
    .bind(source)
    .fetch_all(&mut *tx)
    .await?;
    let items: Vec<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM item_instances WHERE created_by_operation_id = $1 ORDER BY id",
    )
    .bind(source)
    .fetch_all(&mut *tx)
    .await?;
    let stack_owners: Vec<Uuid> = sqlx::query_scalar(
        "SELECT DISTINCT player_id FROM asset_events WHERE operation_id = $1 AND event_kind IN \
         ('STACK_DELIVERED', 'STACK_SUBDELIVERY_DELIVERED', 'STACK_SUBDELIVERY_PENDING') \
         UNION SELECT player_id FROM pending_asset_deliveries \
          WHERE operation_id = $1 AND state = 'PENDING' \
         UNION SELECT player_id FROM catch_lots WHERE operation_id = $1",
    )
    .bind(source)
    .fetch_all(&mut *tx)
    .await?;

    let mut players: BTreeMap<Uuid, RollbackPlayer> = money
        .keys()
        .copied()
        .chain(experience.iter().map(|(player, _)| *player))
        .chain(stack_owners.iter().copied())
        .chain(actor_player.filter(|_| !items.is_empty()))
        .map(|player_id| {
            (
                player_id,
                RollbackPlayer {
                    player_id,
                    ..RollbackPlayer::default()
                },
            )
        })
        .collect();
    if players.is_empty() {
        return Err(RollbackError::NothingToReverse);
    }
    // Player locks in id order, before any other row.
    let mut gone = Vec::new();
    for player in players.values_mut() {
        let (status, discord): (String, i64) = sqlx::query_as(
            "SELECT p.status, p.discord_user_id FROM players p \
               JOIN player_balances b ON b.player_id = p.id WHERE p.id = $1 FOR NO KEY UPDATE OF p, b",
        )
        .bind(player.player_id)
        .fetch_one(&mut *tx)
        .await?;
        player.discord_user_id = u64::try_from(discord).unwrap_or_default();
        if status == "DELETED" {
            gone.push(player.player_id);
            player
                .needs_review
                .push("the account was deleted; nothing was changed".to_owned());
        }
    }

    reverse_money(&mut tx, operation_id, source, &money, &gone, &mut players).await?;
    for (player_id, granted) in experience {
        if let Some(player) = players.get_mut(&player_id)
            && !gone.contains(&player_id)
        {
            take_experience(&mut tx, operation_id, source, granted, player).await?;
        }
    }
    for (item_id,) in items {
        if let Some(owner) = actor_player
            && let Some(player) = players.get_mut(&owner)
            && !gone.contains(&owner)
        {
            destroy_item(&mut tx, operation_id, item_id, player).await?;
        }
    }
    take_stacks(&mut tx, operation_id, source, &gone, &mut players).await?;
    take_catch_lots(&mut tx, operation_id, source, &gone, &mut players).await?;

    let mut receipt = RollbackReceiptV1 {
        operation_id,
        source_operation_id: source,
        source_kind: kind,
        players: players.into_values().collect(),
    };
    let Some(reason) = reason else {
        tx.rollback().await?;
        return Ok(RollbackOutcome::Preview(receipt));
    };

    for player in &mut receipt.players {
        if gone.contains(&player.player_id) {
            continue;
        }
        if !player.needs_review.is_empty() {
            let case = open_case(
                &mut *tx,
                u64::try_from(operator).unwrap_or_default(),
                player.discord_user_id,
                RiskDimension::Exploit,
                &format!("Rollback of operation {source} left assets to review"),
            )
            .await?;
            player.case_no = Some(case.case_no);
        }
        notify(
            &mut tx,
            player.player_id,
            "SYSTEM",
            "ROLLBACK",
            &format!("rollback:{source}"),
            serde_json::json!({
                "taken": player.wallet_taken + player.bank_taken,
                "refunded": player.refunded,
                "owed": player.owed,
            }),
            0,
        )
        .await?;
    }
    let value = serde_json::to_value(&receipt)?;
    sqlx::query(
        "INSERT INTO operation_rollbacks \
         (source_operation_id, operation_id, operator_discord_user_id, reason, receipt) \
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(source)
    .bind(operation_id)
    .bind(operator)
    .bind(reason)
    .bind(&value)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE operations SET state = 'COMMITTED', result = $2, player_id = $3, \
                committed_at = clock_timestamp() WHERE id = $1",
    )
    .bind(operation_id)
    .bind(value)
    .bind(actor_player)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(RollbackOutcome::Done(receipt))
}

async fn discord_id(
    tx: &mut Transaction<'_, Postgres>,
    player_id: Uuid,
) -> Result<u64, sqlx::Error> {
    let id: i64 = sqlx::query_scalar("SELECT discord_user_id FROM players WHERE id = $1")
        .bind(player_id)
        .fetch_one(&mut **tx)
        .await?;
    Ok(u64::try_from(id).unwrap_or_default())
}

/// What the operation added to each player's Wallet and Bank together.
async fn money_changes(
    tx: &mut Transaction<'_, Postgres>,
    source: Uuid,
    kind: &str,
) -> Result<BTreeMap<Uuid, i64>, RollbackError> {
    let rows: Vec<(Uuid, bool, i64)> = sqlx::query_as(
        "SELECT l.player_id, l.account_kind IN ('WALLET', 'BANK') AS money, \
                SUM(l.amount)::BIGINT \
           FROM ledger_postings l JOIN ledger_transactions t ON t.id = l.transaction_id \
          WHERE t.operation_id = $1 AND l.player_id IS NOT NULL GROUP BY 1, 2",
    )
    .bind(source)
    .fetch_all(&mut **tx)
    .await?;
    if rows.iter().any(|(_, money, _)| !money) {
        return Err(RollbackError::Irreversible(format!(
            "{kind} with escrow or debt entries"
        )));
    }
    Ok(rows
        .into_iter()
        .filter(|(_, _, amount)| *amount != 0)
        .map(|(player, _, amount)| (player, amount))
        .collect())
}

async fn reverse_money(
    tx: &mut Transaction<'_, Postgres>,
    operation_id: Uuid,
    source: Uuid,
    money: &BTreeMap<Uuid, i64>,
    gone: &[Uuid],
    players: &mut BTreeMap<Uuid, RollbackPlayer>,
) -> Result<(), RollbackError> {
    let mut postings: Vec<(Option<Uuid>, &str, i64)> = Vec::new();
    for (&player_id, &amount) in money {
        let Some(player) = players.get_mut(&player_id) else {
            continue;
        };
        if gone.contains(&player_id) {
            continue;
        }
        if amount < 0 {
            player.refunded = amount.saturating_neg();
            sqlx::query(
                "UPDATE player_balances SET wallet = wallet + $2, updated_at = now() \
                  WHERE player_id = $1",
            )
            .bind(player_id)
            .bind(player.refunded)
            .execute(&mut **tx)
            .await?;
            postings.push((Some(player_id), "WALLET", player.refunded));
            continue;
        }
        let taken = graphite_economy::claw_back_money(tx, player_id, amount).await?;
        player.wallet_taken = taken.wallet;
        player.bank_taken = taken.bank;
        player.owed = taken.shortfall;
        postings.push((Some(player_id), "WALLET", -taken.wallet));
        postings.push((Some(player_id), "BANK", -taken.bank));
        if taken.shortfall > 0 {
            let outstanding: i64 = sqlx::query_scalar(
                "UPDATE player_balances SET liability = liability + $2, updated_at = now() \
                  WHERE player_id = $1 RETURNING liability",
            )
            .bind(player_id)
            .bind(taken.shortfall)
            .fetch_one(&mut **tx)
            .await?;
            record_liability_event(tx, player_id, operation_id, taken.shortfall, outstanding)
                .await?;
            postings.push((Some(player_id), "LIABILITY", -taken.shortfall));
        }
    }
    postings.retain(|posting| posting.2 != 0);
    if postings.is_empty() {
        return Ok(());
    }
    let balance = postings
        .iter()
        .try_fold(0_i64, |sum, posting| sum.checked_add(posting.2))
        .and_then(i64::checked_neg)
        .ok_or_else(|| RollbackError::Irreversible("an amount out of range".to_owned()))?;
    if balance != 0 {
        postings.push((None, "SYSTEM", balance));
    }
    let transaction_id = OperationId::new().as_uuid();
    sqlx::query(
        "INSERT INTO ledger_transactions (id, operation_id, kind, provenance) \
         VALUES ($1, $2, $3, $4)",
    )
    .bind(transaction_id)
    .bind(operation_id)
    .bind(OPERATION_KIND)
    .bind(serde_json::json!({"source_operation_id": source}))
    .execute(&mut **tx)
    .await?;
    for (sequence, (player_id, account, amount)) in (0_i16..).zip(postings) {
        sqlx::query(
            "INSERT INTO ledger_postings (transaction_id, sequence, player_id, account_kind, \
             amount) VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(transaction_id)
        .bind(sequence)
        .bind(player_id)
        .bind(account)
        .bind(amount)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

async fn take_experience(
    tx: &mut Transaction<'_, Postgres>,
    operation_id: Uuid,
    source: Uuid,
    granted: i64,
    player: &mut RollbackPlayer,
) -> Result<(), sqlx::Error> {
    let held: i64 = sqlx::query_scalar(
        "SELECT activity_xp_points FROM player_progression WHERE player_id = $1 FOR UPDATE",
    )
    .bind(player.player_id)
    .fetch_one(&mut **tx)
    .await?;
    let taken = granted.min(held);
    if taken <= 0 {
        return Ok(());
    }
    sqlx::query(
        "UPDATE player_progression SET activity_xp_points = activity_xp_points - $2, \
         updated_at = now() WHERE player_id = $1",
    )
    .bind(player.player_id)
    .bind(taken)
    .execute(&mut **tx)
    .await?;
    sqlx::query(
        "INSERT INTO progression_events (id, operation_id, mutation_key, player_id, event_kind, \
         payload) VALUES ($1, $2, $3, $4, 'ACTIVITY_XP_LOST', $5)",
    )
    .bind(OperationId::new().as_uuid())
    .bind(operation_id)
    .bind(format!("rollback:{}", player.player_id))
    .bind(player.player_id)
    .bind(serde_json::json!({
        "receipt": {"amount": taken},
        "provenance": {"source_operation_id": source},
    }))
    .execute(&mut **tx)
    .await?;
    player.activity_xp_taken = taken;
    Ok(())
}

async fn destroy_item(
    tx: &mut Transaction<'_, Postgres>,
    operation_id: Uuid,
    item_id: Uuid,
    player: &mut RollbackPlayer,
) -> Result<(), sqlx::Error> {
    let (key, owner, location, favorite): (String, Uuid, String, bool) = sqlx::query_as(
        "SELECT definition_key, owner_player_id, location, is_favorite \
           FROM item_instances WHERE id = $1 FOR UPDATE",
    )
    .bind(item_id)
    .fetch_one(&mut **tx)
    .await?;
    let kept = if owner != player.player_id {
        Some("belongs to someone else now")
    } else if location == "DESTROYED" {
        Some("was already sold or used")
    } else if favorite {
        Some("is a favorite")
    } else if !RECLAIMABLE_LOCATIONS.contains(&location.as_str()) {
        Some("is equipped or in use")
    } else {
        None
    };
    if let Some(why) = kept {
        player.needs_review.push(format!("{key} `{item_id}` {why}"));
        return Ok(());
    }
    sqlx::query("UPDATE item_instances SET location = 'DESTROYED' WHERE id = $1")
        .bind(item_id)
        .execute(&mut **tx)
        .await?;
    sqlx::query(
        "UPDATE pending_asset_deliveries SET state = 'CANCELLED', resolved_at = now() \
          WHERE item_instance_id = $1 AND state = 'PENDING'",
    )
    .bind(item_id)
    .execute(&mut **tx)
    .await?;
    asset_event(
        tx,
        operation_id,
        player.player_id,
        &format!("rollback:{item_id}"),
        "ITEM_ROLLED_BACK",
        serde_json::json!({"item_instance_id": item_id}),
    )
    .await?;
    player.items_destroyed.push(format!("{key} `{item_id}`"));
    Ok(())
}

/// Cancels what was still pending, then takes what arrived from the Item Bag, as far as it is there.
async fn take_stacks(
    tx: &mut Transaction<'_, Postgres>,
    operation_id: Uuid,
    source: Uuid,
    gone: &[Uuid],
    players: &mut BTreeMap<Uuid, RollbackPlayer>,
) -> Result<(), sqlx::Error> {
    let delivered: Vec<(Uuid, String, i32, i64)> = sqlx::query_as(
        "SELECT player_id, entry->>'definition_key', (entry->>'definition_version')::INT, \
                SUM((entry->>'quantity')::BIGINT)::BIGINT \
           FROM (SELECT player_id, COALESCE(payload->'receipt', payload) AS entry \
                   FROM asset_events WHERE operation_id = $1 AND event_kind IN \
                   ('STACK_DELIVERED', 'STACK_SUBDELIVERY_DELIVERED', 'STACK_SUBDELIVERY_PENDING')) d \
          GROUP BY 1, 2, 3 ORDER BY 1, 2, 3",
    )
    .bind(source)
    .fetch_all(&mut **tx)
    .await?;
    let cancelled: Vec<(Uuid, String, i32, i64)> = sqlx::query_as(
        "WITH gone AS ( \
             UPDATE pending_asset_deliveries SET state = 'CANCELLED', resolved_at = now() \
              WHERE operation_id = $1 AND state = 'PENDING' AND item_instance_id IS NULL \
                AND NOT (player_id = ANY($2)) \
             RETURNING player_id, definition_key, definition_version, quantity) \
         SELECT player_id, definition_key, definition_version, SUM(quantity)::BIGINT \
           FROM gone GROUP BY 1, 2, 3",
    )
    .bind(source)
    .bind(gone)
    .fetch_all(&mut **tx)
    .await?;
    for (player_id, key, _, quantity) in &cancelled {
        if let Some(player) = players.get_mut(player_id) {
            player
                .stacks_taken
                .push(format!("{quantity} x {key} (not yet delivered)"));
        }
    }
    for (index, (player_id, key, version, quantity)) in delivered.into_iter().enumerate() {
        let Some(player) = players.get_mut(&player_id) else {
            continue;
        };
        if gone.contains(&player_id) {
            continue;
        }
        let pending = cancelled
            .iter()
            .find(|row| row.0 == player_id && row.1 == key && row.2 == version)
            .map_or(0, |row| row.3);
        let wanted = quantity.saturating_sub(pending).max(0);
        let held: i64 = sqlx::query_scalar(
            "SELECT quantity FROM item_stacks WHERE player_id = $1 AND definition_key = $2 \
               AND definition_version = $3 AND location = 'ITEM_BAG' FOR UPDATE",
        )
        .bind(player_id)
        .bind(&key)
        .bind(version)
        .fetch_optional(&mut **tx)
        .await?
        .unwrap_or(0);
        let taken = wanted.min(held);
        if wanted > taken {
            player.needs_review.push(format!(
                "{} x {key} is no longer in the Item Bag",
                wanted - taken
            ));
        }
        if taken == 0 {
            continue;
        }
        let change = if taken == held {
            "DELETE FROM item_stacks WHERE player_id = $1 AND definition_key = $2 \
               AND definition_version = $3 AND location = 'ITEM_BAG' AND quantity = $4"
        } else {
            "UPDATE item_stacks SET quantity = quantity - $4, updated_at = now() \
              WHERE player_id = $1 AND definition_key = $2 AND definition_version = $3 \
                AND location = 'ITEM_BAG'"
        };
        sqlx::query(change)
            .bind(player_id)
            .bind(&key)
            .bind(version)
            .bind(taken)
            .execute(&mut **tx)
            .await?;
        asset_event(
            tx,
            operation_id,
            player_id,
            &format!("rollback:stack:{index}"),
            "STACK_ROLLED_BACK",
            serde_json::json!({
                "definition_key": key,
                "definition_version": version,
                "quantity": taken,
            }),
        )
        .await?;
        player.stacks_taken.push(format!("{taken} x {key}"));
    }
    Ok(())
}

/// Junk and treasure still in the Catch Bag is destroyed; an extracted lot is somewhere else now.
async fn take_catch_lots(
    tx: &mut Transaction<'_, Postgres>,
    operation_id: Uuid,
    source: Uuid,
    gone: &[Uuid],
    players: &mut BTreeMap<Uuid, RollbackPlayer>,
) -> Result<(), sqlx::Error> {
    let lots: Vec<(Uuid, Uuid, String, i64, String)> = sqlx::query_as(
        "SELECT id, player_id, definition_key, quantity, location FROM catch_lots \
          WHERE operation_id = $1 ORDER BY id FOR UPDATE",
    )
    .bind(source)
    .fetch_all(&mut **tx)
    .await?;
    for (lot, player_id, key, quantity, location) in lots {
        let Some(player) = players.get_mut(&player_id) else {
            continue;
        };
        if gone.contains(&player_id) {
            continue;
        }
        if location != "CATCH_BAG" {
            player
                .needs_review
                .push(format!("{quantity} x {key} is no longer in the Catch Bag"));
            continue;
        }
        sqlx::query("UPDATE catch_lots SET location = 'DESTROYED' WHERE id = $1")
            .bind(lot)
            .execute(&mut **tx)
            .await?;
        asset_event(
            tx,
            operation_id,
            player_id,
            &format!("rollback:lot:{lot}"),
            "CATCH_LOT_ROLLED_BACK",
            serde_json::json!({"catch_lot_id": lot, "definition_key": key, "quantity": quantity}),
        )
        .await?;
        player.stacks_taken.push(format!("{quantity} x {key}"));
    }
    Ok(())
}

async fn asset_event(
    tx: &mut Transaction<'_, Postgres>,
    operation_id: Uuid,
    player_id: Uuid,
    mutation_key: &str,
    kind: &str,
    payload: serde_json::Value,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO asset_events (id, operation_id, mutation_key, player_id, event_kind, \
         payload) VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(OperationId::new().as_uuid())
    .bind(operation_id)
    .bind(mutation_key)
    .bind(player_id)
    .bind(kind)
    .bind(payload)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moves_between_players_and_bank_are_not_reversible() {
        for kind in [
            "BANK_WITHDRAW",
            "MARKET_BUY",
            "TRADE_SETTLEMENT",
            "LOTTERY_TICKET",
            OPERATION_KIND,
        ] {
            assert!(!reversible(kind), "{kind}");
        }
        assert!(reversible("PAY"));
        assert!(reversible("SHOP_BUY"));
    }
}
