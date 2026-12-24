//! Minigame reward hold (Spec §93.6): while an account is under review, ordinary Minigame Money and
//! EXP are stored instead of paid, then paid exactly once or voided by [`held_rewards_resolve_v1`].
//!
//! PROPOSED: "under review" is any unreleased, unexpired case in the Automation, Account, Economy or
//! Exploit scope (Chat does not affect Minigames). A passed verification satisfies a
//! VERIFY_REQUIRED Automation/Account case, as it does for Automation. A GUILTY verdict (or account
//! deletion) voids; a release, expiry or NOT GUILTY pays. The envelope budgets stay spent either
//! way, and the Activity EXP event bonus is the one in force when the reward was earned.

use graphite_core::OperationId;
use graphite_progression::{
    AccountXpSettlementRequest, ActivityXpMutationKind, ActivityXpMutationRequest,
    apply_account_xp_settlement_with_deferred_ledger, apply_activity_xp_mutation,
    lock_account_xp_settlement_context,
};
use serde_json::{Value, json};
use sqlx::{PgPool, Postgres, Row, Transaction};
use uuid::Uuid;

use crate::minigame_envelope::{EnvelopeError, MinigameRewardV1, credit_wallet};
use crate::request_operation::{child_operation, close_child_operation};

/// `$1` is the Discord ID. A case that currently holds rewards.
macro_rules! holding_case {
    () => {
        "EXISTS(SELECT 1 FROM enforcement_cases c WHERE c.discord_user_id = $1 \
            AND c.scope IN ('AUTOMATION', 'ACCOUNT', 'ECONOMY', 'EXPLOIT') \
            AND c.released_at IS NULL \
            AND (c.expires_at IS NULL OR c.expires_at > clock_timestamp()) \
            AND NOT (c.level = 'VERIFY_REQUIRED' AND c.verdict <> 'GUILTY' \
                AND c.scope IN ('AUTOMATION', 'ACCOUNT') \
                AND EXISTS(SELECT 1 FROM account_verifications v WHERE v.discord_user_id = $1 \
                    AND v.scope = 'AUTOMATION' AND v.verified_until > clock_timestamp())))"
    };
}

/// What should happen to each held reward right now: `VOID`, `HOLD` or `RELEASE`.
macro_rules! fates {
    () => {
        "SELECT h.id, h.player_id, h.created_at, CASE \
             WHEN p.status = 'DELETED' THEN 'VOID' \
             WHEN EXISTS(SELECT 1 FROM enforcement_cases g \
                  WHERE g.discord_user_id = p.discord_user_id AND g.verdict = 'GUILTY' \
                    AND g.scope IN ('AUTOMATION', 'ACCOUNT', 'ECONOMY', 'EXPLOIT') \
                    AND (g.verdict_at >= h.created_at OR (g.released_at IS NULL \
                        AND (g.expires_at IS NULL OR g.expires_at > clock_timestamp())))) \
                 THEN 'VOID' \
             WHEN EXISTS(SELECT 1 FROM enforcement_cases c \
                  WHERE c.discord_user_id = p.discord_user_id \
                    AND c.scope IN ('AUTOMATION', 'ACCOUNT', 'ECONOMY', 'EXPLOIT') \
                    AND c.released_at IS NULL \
                    AND (c.expires_at IS NULL OR c.expires_at > clock_timestamp()) \
                    AND NOT (c.level = 'VERIFY_REQUIRED' AND c.scope IN ('AUTOMATION', 'ACCOUNT') \
                        AND EXISTS(SELECT 1 FROM account_verifications v \
                             WHERE v.discord_user_id = p.discord_user_id \
                               AND v.scope = 'AUTOMATION' \
                               AND v.verified_until > clock_timestamp()))) \
                 THEN 'HOLD' \
             ELSE 'RELEASE' END AS fate \
           FROM minigame_held_rewards h JOIN players p ON p.id = h.player_id \
          WHERE h.state = 'HELD'"
    };
}

/// Stores `reward` instead of paying it if the account is under review; returns whether it did.
pub(crate) async fn hold_if_under_review(
    tx: &mut Transaction<'_, Postgres>,
    operation_id: Uuid,
    player_id: Uuid,
    reward: MinigameRewardV1,
    provenance: &Value,
) -> Result<bool, EnvelopeError> {
    if reward.money == 0 && reward.activity_xp == 0 && reward.account_xp == 0 {
        return Ok(false);
    }
    let discord: i64 = sqlx::query_scalar("SELECT discord_user_id FROM players WHERE id = $1")
        .bind(player_id)
        .fetch_one(&mut **tx)
        .await?;
    let held: bool = sqlx::query_scalar(concat!("SELECT ", holding_case!()))
        .bind(discord)
        .fetch_one(&mut **tx)
        .await?;
    if held {
        sqlx::query(
            "INSERT INTO minigame_held_rewards (id, operation_id, player_id, money, activity_xp, \
                    account_xp, provenance) VALUES ($1, $2, $3, $4, $5, $6, $7)",
        )
        .bind(OperationId::new().as_uuid())
        .bind(operation_id)
        .bind(player_id)
        .bind(reward.money)
        .bind(reward.activity_xp)
        .bind(reward.account_xp)
        .bind(provenance)
        .execute(&mut **tx)
        .await?;
    }
    Ok(held)
}

/// Pays or voids every held reward whose review has ended; returns how many were settled.
pub async fn held_rewards_resolve_v1(pool: &PgPool) -> Result<usize, EnvelopeError> {
    let due: Vec<(Uuid, Uuid)> = sqlx::query_as(concat!(
        "SELECT id, player_id FROM (",
        fates!(),
        ") f WHERE fate <> 'HOLD' ORDER BY created_at LIMIT 100"
    ))
    .fetch_all(pool)
    .await?;
    let mut settled = 0;
    let mut failure = None;
    for (held_id, player_id) in due {
        // One reward that cannot be settled must not hold up the others.
        match resolve(pool, held_id, player_id).await {
            Ok(done) => settled += usize::from(done),
            Err(error) => failure = Some(error),
        }
    }
    failure.map_or(Ok(settled), Err)
}

fn progression(error: impl std::fmt::Display) -> EnvelopeError {
    EnvelopeError::Progression(error.to_string())
}

async fn resolve(pool: &PgPool, held_id: Uuid, player_id: Uuid) -> Result<bool, EnvelopeError> {
    let mut tx = pool.begin().await?;
    // Player and balance first; the held row is checked again under its own lock.
    sqlx::query("SELECT 1 FROM players WHERE id = $1 FOR NO KEY UPDATE")
        .bind(player_id)
        .execute(&mut *tx)
        .await?;
    let Some(row) = sqlx::query(
        "SELECT money, activity_xp, account_xp, provenance FROM minigame_held_rewards \
          WHERE id = $1 AND state = 'HELD' FOR UPDATE",
    )
    .bind(held_id)
    .fetch_optional(&mut *tx)
    .await?
    else {
        return Ok(false);
    };
    let fate: String =
        sqlx::query_scalar(concat!("SELECT fate FROM (", fates!(), ") f WHERE id = $1"))
            .bind(held_id)
            .fetch_one(&mut *tx)
            .await?;
    let money: i64 = row.try_get("money")?;
    let (state, kind) = match fate.as_str() {
        "RELEASE" => {
            pay(
                &mut tx,
                held_id,
                player_id,
                MinigameRewardV1 {
                    money,
                    activity_xp: row.try_get("activity_xp")?,
                    account_xp: row.try_get("account_xp")?,
                    held: false,
                },
                row.try_get("provenance")?,
            )
            .await?;
            ("RELEASED", "REWARD_RELEASED")
        }
        "VOID" => ("VOIDED", "REWARD_VOIDED"),
        _ => return Ok(false),
    };
    sqlx::query(
        "UPDATE minigame_held_rewards SET state = $2, resolved_at = clock_timestamp() \
          WHERE id = $1",
    )
    .bind(held_id)
    .bind(state)
    .execute(&mut *tx)
    .await?;
    crate::notifications::notify(
        &mut tx,
        player_id,
        "ECONOMY",
        kind,
        &format!("minigame-hold:{held_id}"),
        json!({}),
        money,
    )
    .await?;
    tx.commit().await?;
    Ok(true)
}

/// Pays a released reward under its own operation, with at most one ledger transaction.
async fn pay(
    tx: &mut Transaction<'_, Postgres>,
    held_id: Uuid,
    player_id: Uuid,
    reward: MinigameRewardV1,
    provenance: Value,
) -> Result<(), EnvelopeError> {
    let operation_id = child_operation(
        tx,
        player_id,
        "MINIGAME_REWARD_RELEASE",
        &format!("minigame-hold:{held_id}"),
    )
    .await
    .map_err(progression)?;
    let context = lock_account_xp_settlement_context(tx, operation_id, player_id)
        .await
        .map_err(progression)?;
    let level_money = if reward.account_xp > 0 {
        apply_account_xp_settlement_with_deferred_ledger(
            tx,
            &AccountXpSettlementRequest {
                operation_id,
                player_id,
                amount: reward.account_xp,
                source: "MINIGAME".to_owned(),
                provenance: provenance.clone(),
            },
        )
        .await
        .map_err(progression)?
        .level_money_reward
    } else {
        0
    };
    if reward.activity_xp > 0 {
        apply_activity_xp_mutation(
            tx,
            &ActivityXpMutationRequest {
                operation_id,
                player_id,
                mutation_key: "minigame:aexp".to_owned(),
                kind: ActivityXpMutationKind::Grant,
                amount: reward.activity_xp,
                source: "MINIGAME".to_owned(),
                provenance: provenance.clone(),
            },
        )
        .await
        .map_err(progression)?;
    }
    let net = reward
        .money
        .checked_add(level_money)
        .ok_or(EnvelopeError::Overflow)?;
    credit_wallet(tx, operation_id, player_id, context.wallet, net, provenance).await?;
    close_child_operation(tx, operation_id, player_id, "minigame.reward_released")
        .await
        .map_err(progression)?;
    Ok(())
}
