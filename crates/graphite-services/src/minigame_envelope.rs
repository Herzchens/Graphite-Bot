//! Shared ordinary Minigame reward envelope (Spec §93.7).

use graphite_core::OperationId;
use graphite_progression::{
    AccountXpSettlementRequest, ActivityXpMutationKind, ActivityXpMutationRequest,
    apply_account_xp_settlement_with_deferred_ledger, apply_activity_xp_mutation,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{Postgres, Row, Transaction};
use thiserror::Error;
use uuid::Uuid;

use crate::reward_hold::hold_if_under_review;

const MONEY_CAPACITY_MILLIS: i64 = 10_000_000;
const MONEY_DAILY_CAP: i64 = 300_000;
const AEXP_CAPACITY_MILLIS: i64 = 800_000;
const AEXP_POINT_MILLIS: i64 = 20_000;
const AEXP_DAILY_CAP: i64 = 1_200;
const ACCOUNT_XP_DAILY_CAP: i64 = 300;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct MinigameRewardV1 {
    pub money: i64,
    pub activity_xp: i64,
    pub account_xp: i64,
    /// Not paid yet: the account is under review.
    #[serde(default)]
    pub held: bool,
}

#[derive(Debug, Error)]
pub enum EnvelopeError {
    #[error("reward settlement overflowed")]
    Overflow,
    #[error("progression settlement failed: {0}")]
    Progression(String),
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

/// Reserves `base` Money and its EXP from the player's buckets and credits the Wallet. The caller
/// holds the balance lock and has ensured the `minigame_budgets` row.
pub(crate) async fn pay_minigame_reward(
    tx: &mut Transaction<'_, Postgres>,
    operation_id: Uuid,
    player_id: Uuid,
    wallet: i64,
    base: i64,
    provenance: Value,
) -> Result<MinigameRewardV1, EnvelopeError> {
    // Refill both buckets and roll the Asia/Bangkok day over.
    let budget = sqlx::query(
        "UPDATE minigame_budgets b SET \
            money_millis = LEAST($2, b.money_millis + t.elapsed * 25 / 2), \
            aexp_millis = LEAST($3, b.aexp_millis + t.elapsed), \
            refilled_at = t.at, \
            money_today = CASE WHEN b.day = t.today THEN b.money_today ELSE 0 END, \
            aexp_today = CASE WHEN b.day = t.today THEN b.aexp_today ELSE 0 END, \
            account_xp_today = CASE WHEN b.day = t.today THEN b.account_xp_today ELSE 0 END, \
            day = t.today \
         FROM (SELECT at, (at AT TIME ZONE 'Asia/Bangkok')::date AS today, \
                      GREATEST(0, FLOOR(EXTRACT(EPOCH FROM (at - refilled_at)) * 1000))::BIGINT \
                        AS elapsed \
                 FROM minigame_budgets, LATERAL (SELECT clock_timestamp() AS at) AS now_at \
                WHERE player_id = $1) AS t \
         WHERE b.player_id = $1 \
         RETURNING b.money_millis, b.aexp_millis, b.money_today, b.aexp_today, \
                   b.account_xp_today, \
                   (b.account_xp_at IS NULL OR b.account_xp_at <= t.at - interval '60 seconds') \
                     AS account_xp_open",
    )
    .bind(player_id)
    .bind(MONEY_CAPACITY_MILLIS)
    .bind(AEXP_CAPACITY_MILLIS)
    .fetch_one(&mut **tx)
    .await?;
    // The whole base reward is reserved or nothing is paid.
    let money = if base > 0
        && budget.try_get::<i64, _>("money_millis")? >= base * 1_000
        && budget.try_get::<i64, _>("money_today")? + base <= MONEY_DAILY_CAP
    {
        base
    } else {
        0
    };
    let activity_xp = ((money + 299) / 300)
        .min(budget.try_get::<i64, _>("aexp_millis")? / AEXP_POINT_MILLIS)
        .min(AEXP_DAILY_CAP - budget.try_get::<i64, _>("aexp_today")?)
        .max(0);
    let account_xp = i64::from(
        money > 0
            && budget.try_get::<bool, _>("account_xp_open")?
            && budget.try_get::<i64, _>("account_xp_today")? < ACCOUNT_XP_DAILY_CAP,
    );
    sqlx::query(
        "UPDATE minigame_budgets SET money_millis = money_millis - $2 * 1000, \
                money_today = money_today + $2, aexp_millis = aexp_millis - $3 * $4, \
                aexp_today = aexp_today + $3, account_xp_today = account_xp_today + $5, \
                account_xp_at = CASE WHEN $5 > 0 THEN clock_timestamp() ELSE account_xp_at END \
          WHERE player_id = $1",
    )
    .bind(player_id)
    .bind(money)
    .bind(activity_xp)
    .bind(AEXP_POINT_MILLIS)
    .bind(account_xp)
    .execute(&mut **tx)
    .await?;
    let bonus = crate::events::activity_xp_gain_bonus(tx, player_id)
        .await
        .map_err(|error| EnvelopeError::Progression(error.to_string()))?;
    let activity_xp = crate::apply_modifier_bonus(activity_xp, bonus.applied_bp)
        .map_err(|error| EnvelopeError::Progression(error.to_string()))?;
    let mut reward = MinigameRewardV1 {
        money,
        activity_xp,
        account_xp,
        held: false,
    };
    reward.held = hold_if_under_review(tx, operation_id, player_id, reward, &provenance).await?;
    if reward.held {
        return Ok(reward);
    }
    let level_money = if account_xp > 0 {
        apply_account_xp_settlement_with_deferred_ledger(
            tx,
            &AccountXpSettlementRequest {
                operation_id,
                player_id,
                amount: account_xp,
                source: "MINIGAME".to_owned(),
                provenance: provenance.clone(),
            },
        )
        .await
        .map_err(|error| EnvelopeError::Progression(error.to_string()))?
        .level_money_reward
    } else {
        0
    };
    if activity_xp > 0 {
        apply_activity_xp_mutation(
            tx,
            &ActivityXpMutationRequest {
                operation_id,
                player_id,
                mutation_key: "minigame:aexp".to_owned(),
                kind: ActivityXpMutationKind::Grant,
                amount: activity_xp,
                source: "MINIGAME".to_owned(),
                provenance: provenance.clone(),
            },
        )
        .await
        .map_err(|error| EnvelopeError::Progression(error.to_string()))?;
    }
    let net = money
        .checked_add(level_money)
        .ok_or(EnvelopeError::Overflow)?;
    credit_wallet(tx, operation_id, player_id, wallet, net, provenance).await?;
    Ok(reward)
}

/// Credits `net` Money to the Wallet with its single `MINIGAME_REWARD` ledger transaction.
pub(crate) async fn credit_wallet(
    tx: &mut Transaction<'_, Postgres>,
    operation_id: Uuid,
    player_id: Uuid,
    wallet: i64,
    net: i64,
    provenance: Value,
) -> Result<(), EnvelopeError> {
    if net > 0 {
        let wallet_after = wallet.checked_add(net).ok_or(EnvelopeError::Overflow)?;
        sqlx::query(
            "UPDATE player_balances SET wallet = $1, updated_at = now() WHERE player_id = $2",
        )
        .bind(wallet_after)
        .bind(player_id)
        .execute(&mut **tx)
        .await?;
        let ledger_id = OperationId::new().as_uuid();
        sqlx::query(
            "INSERT INTO ledger_transactions (id, operation_id, kind, provenance) \
             VALUES ($1, $2, 'MINIGAME_REWARD', $3)",
        )
        .bind(ledger_id)
        .bind(operation_id)
        .bind(provenance)
        .execute(&mut **tx)
        .await?;
        sqlx::query(
            "INSERT INTO ledger_postings (transaction_id, sequence, player_id, account_kind, amount) \
             VALUES ($1, 0, $2, 'WALLET', $3), ($1, 1, NULL, 'SYSTEM', $4)",
        )
        .bind(ledger_id)
        .bind(player_id)
        .bind(net)
        .bind(-net)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

/// Pays a Daily mode's base Money straight from the Daily singleton pool: it neither reads nor
/// spends the ordinary hourly bucket. The caller guarantees one payout per account, game and day.
pub(crate) async fn pay_daily_reward(
    tx: &mut Transaction<'_, Postgres>,
    operation_id: Uuid,
    player_id: Uuid,
    wallet: i64,
    base: i64,
    provenance: Value,
) -> Result<MinigameRewardV1, EnvelopeError> {
    let mut reward = MinigameRewardV1 {
        money: base,
        activity_xp: 0,
        account_xp: 0,
        held: false,
    };
    reward.held = hold_if_under_review(tx, operation_id, player_id, reward, &provenance).await?;
    if !reward.held {
        credit_wallet(tx, operation_id, player_id, wallet, base, provenance).await?;
    }
    Ok(reward)
}

/// Serialises "is this user already playing?" between Solo starts and multiplayer seats, so that
/// starting one of each at the same moment cannot pass both checks (§93.3 rule 1).
pub(crate) async fn lock_minigame_seat(
    tx: &mut Transaction<'_, Postgres>,
    discord_user_id: i64,
) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('minigame-seat:' || $1::text, 0))")
        .bind(discord_user_id)
        .execute(&mut **tx)
        .await
        .map(|_| ())
}

/// Whether this player is already in a Minigame: a live Solo run or a seat in a match.
pub(crate) async fn solo_game_live(
    tx: &mut Transaction<'_, Postgres>,
    player_id: Uuid,
) -> Result<bool, sqlx::Error> {
    let discord_user_id: i64 =
        sqlx::query_scalar("SELECT discord_user_id FROM players WHERE id = $1")
            .bind(player_id)
            .fetch_one(&mut **tx)
            .await?;
    lock_minigame_seat(tx, discord_user_id).await?;
    let seated: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM minigame_player_leases WHERE discord_user_id = $1)",
    )
    .bind(discord_user_id)
    .fetch_one(&mut **tx)
    .await?;
    Ok(seated || solo_run_live(tx, player_id).await?)
}

/// Whether any Solo run of this player is still live.
pub(crate) async fn solo_run_live(
    tx: &mut Transaction<'_, Postgres>,
    player_id: Uuid,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM minigame_math_runs \
         WHERE player_id = $1 AND deadline > clock_timestamp()) \
         OR EXISTS(SELECT 1 FROM minigame_wordle_runs \
         WHERE player_id = $1 AND expires_at > clock_timestamp()) \
         OR EXISTS(SELECT 1 FROM minigame_hangman_runs \
         WHERE player_id = $1 AND expires_at > clock_timestamp()) \
         OR EXISTS(SELECT 1 FROM minigame_typing_runs \
         WHERE player_id = $1 AND deadline > clock_timestamp()) \
         OR EXISTS(SELECT 1 FROM minigame_guessr_streaks \
         WHERE player_id = $1 AND expires_at > clock_timestamp()) \
         OR EXISTS(SELECT 1 FROM minigame_guessr_runs \
         WHERE player_id = $1 AND expires_at > clock_timestamp()) \
         OR EXISTS(SELECT 1 FROM minigame_trivia_runs \
         WHERE player_id = $1 AND active AND deadline > clock_timestamp())",
    )
    .bind(player_id)
    .fetch_one(&mut **tx)
    .await
}

#[derive(Clone, Copy)]
pub(crate) enum SoloGame {
    Math,
    Wordle,
    Hangman,
    Typing,
    Guessr,
    GuessrStreak,
}

/// Seconds until `game` may start: its own start-to-start cooldown and the 30 s cross-game guard.
pub(crate) async fn solo_start_wait(
    tx: &mut Transaction<'_, Postgres>,
    player_id: Uuid,
    game: SoloGame,
) -> Result<i64, sqlx::Error> {
    let (math, wordle, hangman, typing, guessr, streak) = match game {
        SoloGame::Math => (90, 30, 30, 30, 30, 30),
        SoloGame::Wordle => (30, 90, 30, 30, 30, 30),
        SoloGame::Hangman => (30, 30, 75, 30, 30, 30),
        SoloGame::Typing => (30, 30, 30, 90, 30, 30),
        SoloGame::Guessr => (30, 30, 30, 30, 90, 30),
        SoloGame::GuessrStreak => (30, 30, 30, 30, 30, 600),
    };
    sqlx::query_scalar(
        "SELECT GREATEST(0, \
         COALESCE(CEIL($2 - EXTRACT(EPOCH FROM (clock_timestamp() - paid_start_at))), 0), \
         COALESCE(CEIL($3 - EXTRACT(EPOCH FROM (clock_timestamp() - wordle_start_at))), 0), \
         COALESCE(CEIL($4 - EXTRACT(EPOCH FROM (clock_timestamp() - hangman_start_at))), 0), \
         COALESCE(CEIL($5 - EXTRACT(EPOCH FROM (clock_timestamp() - typing_start_at))), 0), \
         COALESCE(CEIL($6 - EXTRACT(EPOCH FROM (clock_timestamp() - guessr_start_at))), 0), \
         COALESCE(CEIL($7 - EXTRACT(EPOCH FROM (clock_timestamp() - guessr_streak_start_at))), 0) \
         )::BIGINT FROM minigame_budgets WHERE player_id = $1",
    )
    .bind(player_id)
    .bind(i64::from(math))
    .bind(i64::from(wordle))
    .bind(i64::from(hangman))
    .bind(i64::from(typing))
    .bind(i64::from(guessr))
    .bind(i64::from(streak))
    .fetch_one(&mut **tx)
    .await
}
