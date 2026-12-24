//! Math Rush Solo (Spec §93.16) and the shared Minigame reward envelope (Spec §93.7).
//!
//! PROPOSED: the performance index is `correct - mistakes / 2` times the weight of the profile, with
//! Bronze/Silver/Gold/Elite at 5/10/15/20; a finished run is settled by the player's next Minigame
//! input. Eight right answers in a row, each within 1.5 s of its problem appearing, ask for one
//! `g verify` question before the next rewarded run; it is no evidence, holds no reward and opens
//! no case. Reward holds are in `reward_hold`.

use graphite_core::RootSeed;
use graphite_progression::lock_account_xp_settlement_context;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{Postgres, Row, Transaction};
use thiserror::Error;
use uuid::Uuid;

use crate::math_problems::{MathProfile, problem};
use crate::minigame_envelope::{
    EnvelopeError, SoloGame, pay_minigame_reward, solo_game_live, solo_start_wait,
};
use crate::minigame_records::record_game;
use crate::request_operation::{
    RequestOperationError, RequestResolution, finalize_request_operation, lock_request_operation,
};

const RUN_SECONDS: i32 = 60;
const ANSWER_FLOOR_MILLIS: i32 = 400;
const SKIP_DELAY_MILLIS: i32 = 2_000;
const FAST_ANSWER_MILLIS: i64 = 1_500;
const FAST_STREAK: i32 = 8;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MathRushInput {
    Start(MathProfile),
    Answer(i64),
    Skip,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct MathRushResultV1 {
    pub correct: i32,
    pub mistakes: i32,
    pub money: i64,
    pub activity_xp: i64,
    pub account_xp: i64,
    #[serde(default)]
    pub held: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct MathRushReceiptV1 {
    pub operation_id: Uuid,
    pub player_id: Uuid,
    /// Set when this input found the previous run over and settled it.
    pub finished: Option<MathRushResultV1>,
    /// Whether the submitted answer was right; `None` for Start, Skip and finished runs.
    pub accepted: Option<bool>,
    pub problem: Option<String>,
    pub seconds_left: i64,
}

#[derive(Debug, Error)]
pub enum MathRushError {
    #[error("your account does not exist")]
    PlayerNotFound,
    #[error("you have no Math Rush run; start one first")]
    NoRun,
    #[error("a run is already live")]
    RunLive,
    #[error("the next rewarded run opens in {0} seconds")]
    Cooldown(i64),
    #[error("quick streak: answer one short question with `g verify` before the next run")]
    VerifyFirst,
    #[error("too fast; wait a moment")]
    TooFast,
    #[error("invalid stored Math Rush state")]
    InvalidStoredState,
    #[error("finish your other game first")]
    OtherGameLive,
    #[error(transparent)]
    Reward(#[from] EnvelopeError),
    #[error(transparent)]
    Operation(#[from] RequestOperationError),
    #[error("progression settlement failed: {0}")]
    Progression(String),
    #[error(transparent)]
    Database(#[from] sqlx::Error),
    #[error(transparent)]
    Serialization(#[from] serde_json::Error),
}

/// Base Money of a finished run.
fn base_money(profile: MathProfile, correct: i32, mistakes: i32) -> i64 {
    match (correct - mistakes / 2) * profile.weight() / 10 {
        20.. => 1_250,
        15.. => 1_000,
        10.. => 700,
        5.. => 400,
        _ => 0,
    }
}

/// Handles one Math Rush input in a single request-keyed transaction.
pub async fn commit_math_rush_request_v1(
    mut tx: Transaction<'_, Postgres>,
    discord_user_id: u64,
    external_request_key: &str,
    input: MathRushInput,
) -> Result<MathRushReceiptV1, MathRushError> {
    let actor = i64::try_from(discord_user_id).map_err(|_| MathRushError::PlayerNotFound)?;
    let request = match input {
        MathRushInput::Start(MathProfile::Arithmetic) => "start".to_owned(),
        MathRushInput::Start(profile) => format!("start:{}", profile.name()),
        MathRushInput::Answer(answer) => format!("answer:{answer}"),
        MathRushInput::Skip => "skip".to_owned(),
    };
    let hash = blake3::hash(format!("graphite.operation.math-rush.v1:{request}").as_bytes());
    let (operation_id, player_id) = match lock_request_operation::<MathRushReceiptV1>(
        &mut tx,
        actor,
        external_request_key,
        "MINIGAME_MATH_RUSH",
        1,
        hash.as_bytes(),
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
    // Balance and progression first (canonical order); this also serializes one player's inputs.
    let context = lock_account_xp_settlement_context(&mut tx, operation_id, player_id)
        .await
        .map_err(|error| MathRushError::Progression(error.to_string()))?;
    sqlx::query("INSERT INTO minigame_budgets (player_id) VALUES ($1) ON CONFLICT DO NOTHING")
        .bind(player_id)
        .execute(&mut *tx)
        .await?;
    let run = sqlx::query(
        "SELECT seed, profile, problem, correct, mistakes, \
                CEIL(EXTRACT(EPOCH FROM (deadline - clock_timestamp())))::BIGINT AS seconds_left, \
                next_input_at > clock_timestamp() AS early, fast_streak, \
                FLOOR(EXTRACT(EPOCH FROM (clock_timestamp() - shown_at)) * 1000)::BIGINT AS shown_ms \
           FROM minigame_math_runs WHERE player_id = $1 FOR UPDATE",
    )
    .bind(player_id)
    .fetch_optional(&mut *tx)
    .await?;

    let mut finished = None;
    let mut live = None;
    if let Some(row) = run {
        let seconds_left: i64 = row.try_get("seconds_left")?;
        if seconds_left > 0 {
            live = Some(row);
        } else {
            let result = settle(
                &mut tx,
                operation_id,
                player_id,
                context.wallet,
                stored_profile(&row)?,
                row.try_get("correct")?,
                row.try_get("mistakes")?,
            )
            .await?;
            finished = Some(result);
        }
    }

    let mut receipt = MathRushReceiptV1 {
        operation_id,
        player_id,
        finished,
        accepted: None,
        problem: None,
        seconds_left: 0,
    };
    match (input, live) {
        (MathRushInput::Start(_), Some(_)) => return Err(MathRushError::RunLive),
        (MathRushInput::Start(profile), None) => {
            if solo_game_live(&mut tx, player_id).await? {
                return Err(MathRushError::OtherGameLive);
            }
            let wait = solo_start_wait(&mut tx, player_id, SoloGame::Math).await?;
            let unverified = verification_due(&mut tx, player_id, actor).await?;
            // A just-settled result must not be rolled back by a refusal.
            if receipt.finished.is_none() {
                if unverified {
                    return Err(MathRushError::VerifyFirst);
                }
                if wait > 0 {
                    return Err(MathRushError::Cooldown(wait));
                }
            }
            if wait == 0 && !unverified {
                let seed: Vec<u8> =
                    sqlx::query_scalar("SELECT rng_root FROM operations WHERE id = $1")
                        .bind(operation_id)
                        .fetch_one(&mut *tx)
                        .await?;
                sqlx::query(
                    "INSERT INTO minigame_math_runs (player_id, seed, deadline, next_input_at, \
                             profile) \
                     VALUES ($1, $2, clock_timestamp() + make_interval(secs => $3), \
                             clock_timestamp(), $4)",
                )
                .bind(player_id)
                .bind(&seed)
                .bind(f64::from(RUN_SECONDS))
                .bind(profile.code())
                .execute(&mut *tx)
                .await?;
                sqlx::query(
                    "UPDATE minigame_budgets SET paid_start_at = clock_timestamp() \
                      WHERE player_id = $1",
                )
                .bind(player_id)
                .execute(&mut *tx)
                .await?;
                receipt.problem = Some(problem(profile, root(seed)?, player_id, 0)?.0);
                receipt.seconds_left = i64::from(RUN_SECONDS);
            }
        }
        (_, None) => {
            if receipt.finished.is_none() {
                return Err(MathRushError::NoRun);
            }
        }
        (input, Some(row)) => {
            if row.try_get::<bool, _>("early")? {
                return Err(MathRushError::TooFast);
            }
            let seed = root(row.try_get("seed")?)?;
            let profile = stored_profile(&row)?;
            let index: i32 = row.try_get("problem")?;
            let (mut next, mut correct, mut mistakes) = (index, 0, 0);
            let mut streak: i32 = row.try_get("fast_streak")?;
            let shown_ms: i64 = row.try_get("shown_ms")?;
            let delay = if let MathRushInput::Answer(answer) = input {
                let right = problem(profile, seed, player_id, index)?.1 == answer;
                receipt.accepted = Some(right);
                if right {
                    next += 1;
                    correct = 1;
                } else {
                    mistakes = 1;
                }
                streak = if right && shown_ms < FAST_ANSWER_MILLIS {
                    streak.saturating_add(1)
                } else {
                    0
                };
                ANSWER_FLOOR_MILLIS
            } else {
                next += 1;
                SKIP_DELAY_MILLIS
            };
            sqlx::query(
                "UPDATE minigame_math_runs SET problem = $2, correct = correct + $3, \
                        mistakes = mistakes + $4, \
                        next_input_at = clock_timestamp() + make_interval(secs => $5), \
                        shown_at = CASE WHEN $2 = problem THEN shown_at ELSE clock_timestamp() END, \
                        fast_streak = $6 \
                  WHERE player_id = $1",
            )
            .bind(player_id)
            .bind(next)
            .bind(correct)
            .bind(mistakes)
            .bind(f64::from(delay) / 1_000.0)
            .bind(streak)
            .execute(&mut *tx)
            .await?;
            if streak >= FAST_STREAK {
                sqlx::query(
                    "UPDATE minigame_budgets SET math_check_since = \
                            COALESCE(math_check_since, clock_timestamp()) WHERE player_id = $1",
                )
                .bind(player_id)
                .execute(&mut *tx)
                .await?;
            }
            receipt.problem = Some(problem(profile, seed, player_id, next)?.0);
            receipt.seconds_left = row.try_get("seconds_left")?;
        }
    }
    finalize_request_operation(
        &mut tx,
        operation_id,
        player_id,
        "minigame.math_rush",
        &serde_json::to_value(&receipt)?,
    )
    .await?;
    tx.commit().await?;
    Ok(receipt)
}

/// Whether a quick streak still waits for a passed verification question; clears it once passed.
async fn verification_due(
    tx: &mut Transaction<'_, Postgres>,
    player_id: Uuid,
    discord_user_id: i64,
) -> Result<bool, sqlx::Error> {
    sqlx::query(
        "UPDATE minigame_budgets b SET math_check_since = NULL WHERE player_id = $1 \
            AND EXISTS (SELECT 1 FROM verification_challenges c WHERE c.discord_user_id = $2 \
                  AND c.state = 'PASSED' AND c.created_at > b.math_check_since)",
    )
    .bind(player_id)
    .bind(discord_user_id)
    .execute(&mut **tx)
    .await?;
    sqlx::query_scalar(
        "SELECT math_check_since IS NOT NULL FROM minigame_budgets WHERE player_id = $1",
    )
    .bind(player_id)
    .fetch_one(&mut **tx)
    .await
}

fn stored_profile(row: &sqlx::postgres::PgRow) -> Result<MathProfile, MathRushError> {
    MathProfile::from_code(row.try_get("profile")?).ok_or(MathRushError::InvalidStoredState)
}

fn root(seed: Vec<u8>) -> Result<RootSeed, MathRushError> {
    seed.try_into()
        .map(RootSeed::from_bytes)
        .map_err(|_| MathRushError::InvalidStoredState)
}

/// Pays a finished run from the shared envelope and removes it.
async fn settle(
    tx: &mut Transaction<'_, Postgres>,
    operation_id: Uuid,
    player_id: Uuid,
    wallet: i64,
    profile: MathProfile,
    correct: i32,
    mistakes: i32,
) -> Result<MathRushResultV1, MathRushError> {
    let money = base_money(profile, correct, mistakes);
    let game = format!("math.{}", profile.name());
    record_game(tx, player_id, &game, money > 0, Some(i64::from(correct))).await?;
    let provenance = json!({"game": "MATH_RUSH", "profile": profile.name(), "correct": correct, "mistakes": mistakes});
    let reward =
        pay_minigame_reward(tx, operation_id, player_id, wallet, money, provenance).await?;
    sqlx::query("DELETE FROM minigame_math_runs WHERE player_id = $1")
        .bind(player_id)
        .execute(&mut **tx)
        .await?;
    Ok(MathRushResultV1 {
        correct,
        mistakes,
        money: reward.money,
        activity_xp: reward.activity_xp,
        account_xp: reward.account_xp,
        held: reward.held,
    })
}

#[cfg(test)]
mod tests {
    use super::base_money;
    use crate::math_problems::MathProfile;

    #[test]
    fn performance_bands_follow_the_frozen_money_table() {
        let plain = MathProfile::Arithmetic;
        let paid = [4, 5, 10, 15, 20, 40].map(|correct| base_money(plain, correct, 0));
        assert_eq!(paid, [0, 400, 700, 1_000, 1_250, 1_250]);
        assert_eq!(base_money(plain, 10, 2), 400);
        assert_eq!(base_money(MathProfile::Systems, 10, 0), 1_250);
        assert_eq!(base_money(MathProfile::Systems, 10, 30), 0);
    }
}
