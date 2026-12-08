//! Math Rush Solo (Spec §93.16) and the shared Minigame reward envelope (Spec §93.7).
//!
//! PROPOSED: only the arithmetic profile; the performance index is `correct - mistakes / 2` with
//! Bronze/Silver/Gold/Elite at 5/10/15/20; a finished run is settled by the player's next Minigame
//! input. Verification bursts and reward holds are not implemented.

use graphite_core::{DomainRng, OperationId, RootSeed};
use graphite_progression::lock_account_xp_settlement_context;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{Postgres, Row, Transaction};
use thiserror::Error;
use uuid::Uuid;

use crate::minigame_envelope::{EnvelopeError, pay_minigame_reward};
use crate::request_operation::{
    RequestOperationError, RequestResolution, finalize_request_operation, lock_request_operation,
};

const RUN_SECONDS: i32 = 60;
const START_COOLDOWN_SECONDS: i64 = 90;
const ANSWER_FLOOR_MILLIS: i32 = 400;
const SKIP_DELAY_MILLIS: i32 = 2_000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MathRushInput {
    Start,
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
    #[error("too fast; wait a moment")]
    TooFast,
    #[error("invalid stored Math Rush state")]
    InvalidStoredState,
    #[error("finish your Wordle board first")]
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

/// `(statement, answer)` of problem `index`. The answer is chosen before the statement is built.
fn problem(seed: RootSeed, player_id: Uuid, index: i32) -> Result<(String, i64), MathRushError> {
    let domain = format!("minigame.math.v1.{index}");
    let mut rng = DomainRng::derive(seed, OperationId::from_uuid(player_id), &domain);
    let mut below = |bound: u64| {
        rng.sample_uniform_below(bound)
            .ok()
            .and_then(|value| i64::try_from(value).ok())
            .ok_or(MathRushError::InvalidStoredState)
    };
    Ok(match below(3)? {
        0 => {
            let (left, right) = (10 + below(90)?, 10 + below(90)?);
            (format!("{left} + {right}"), left + right)
        }
        1 => {
            let (answer, right) = (10 + below(90)?, 10 + below(90)?);
            (format!("{} - {right}", answer + right), answer)
        }
        _ => {
            let (left, right) = (3 + below(10)?, 3 + below(17)?);
            (format!("{left} × {right}"), left * right)
        }
    })
}

/// Base Money of a finished run.
fn base_money(correct: i32, mistakes: i32) -> i64 {
    match correct - mistakes / 2 {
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
        MathRushInput::Start => "start".to_owned(),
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
        "SELECT seed, problem, correct, mistakes, \
                CEIL(EXTRACT(EPOCH FROM (deadline - clock_timestamp())))::BIGINT AS seconds_left, \
                next_input_at > clock_timestamp() AS early \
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
        (MathRushInput::Start, Some(_)) => return Err(MathRushError::RunLive),
        (MathRushInput::Start, None) => {
            let busy: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM minigame_wordle_runs \
                  WHERE player_id = $1 AND expires_at > clock_timestamp())",
            )
            .bind(player_id)
            .fetch_one(&mut *tx)
            .await?;
            if busy {
                return Err(MathRushError::OtherGameLive);
            }
            let wait: i64 = sqlx::query_scalar(
                "SELECT GREATEST(0, \
                        COALESCE(CEIL($2 - EXTRACT(EPOCH FROM (clock_timestamp() - paid_start_at))), 0), \
                        COALESCE(CEIL(30 - EXTRACT(EPOCH FROM (clock_timestamp() - wordle_start_at))), 0) \
                    )::BIGINT FROM minigame_budgets WHERE player_id = $1",
            )
            .bind(player_id)
            .bind(START_COOLDOWN_SECONDS)
            .fetch_one(&mut *tx)
            .await?;
            // A just-settled result must not be rolled back by a cooldown refusal.
            if wait > 0 && receipt.finished.is_none() {
                return Err(MathRushError::Cooldown(wait));
            }
            if wait == 0 {
                let seed: Vec<u8> =
                    sqlx::query_scalar("SELECT rng_root FROM operations WHERE id = $1")
                        .bind(operation_id)
                        .fetch_one(&mut *tx)
                        .await?;
                sqlx::query(
                    "INSERT INTO minigame_math_runs (player_id, seed, deadline, next_input_at) \
                     VALUES ($1, $2, clock_timestamp() + make_interval(secs => $3), \
                             clock_timestamp())",
                )
                .bind(player_id)
                .bind(&seed)
                .bind(f64::from(RUN_SECONDS))
                .execute(&mut *tx)
                .await?;
                sqlx::query(
                    "UPDATE minigame_budgets SET paid_start_at = clock_timestamp() \
                      WHERE player_id = $1",
                )
                .bind(player_id)
                .execute(&mut *tx)
                .await?;
                receipt.problem = Some(problem(root(seed)?, player_id, 0)?.0);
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
            let index: i32 = row.try_get("problem")?;
            let (mut next, mut correct, mut mistakes) = (index, 0, 0);
            let delay = if let MathRushInput::Answer(answer) = input {
                let right = problem(seed, player_id, index)?.1 == answer;
                receipt.accepted = Some(right);
                if right {
                    next += 1;
                    correct = 1;
                } else {
                    mistakes = 1;
                }
                ANSWER_FLOOR_MILLIS
            } else {
                next += 1;
                SKIP_DELAY_MILLIS
            };
            sqlx::query(
                "UPDATE minigame_math_runs SET problem = $2, correct = correct + $3, \
                        mistakes = mistakes + $4, \
                        next_input_at = clock_timestamp() + make_interval(secs => $5) \
                  WHERE player_id = $1",
            )
            .bind(player_id)
            .bind(next)
            .bind(correct)
            .bind(mistakes)
            .bind(f64::from(delay) / 1_000.0)
            .execute(&mut *tx)
            .await?;
            receipt.problem = Some(problem(seed, player_id, next)?.0);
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
    correct: i32,
    mistakes: i32,
) -> Result<MathRushResultV1, MathRushError> {
    let provenance = json!({"game": "MATH_RUSH", "correct": correct, "mistakes": mistakes});
    let reward = pay_minigame_reward(
        tx,
        operation_id,
        player_id,
        wallet,
        base_money(correct, mistakes),
        provenance,
    )
    .await?;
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
    })
}

#[cfg(test)]
mod tests {
    use super::{base_money, problem};
    use graphite_core::RootSeed;
    use uuid::Uuid;

    #[test]
    fn performance_bands_follow_the_frozen_money_table() {
        let paid = [4, 5, 10, 15, 20, 40].map(|correct| base_money(correct, 0));
        assert_eq!(paid, [0, 400, 700, 1_000, 1_250, 1_250]);
        assert_eq!(base_money(10, 2), 400);
    }

    #[test]
    fn problems_are_reproducible_and_state_their_own_answer() {
        let seed = RootSeed::from_bytes([7; 32]);
        for index in 0..200 {
            let (text, answer) = problem(seed, Uuid::nil(), index).unwrap();
            assert_eq!(problem(seed, Uuid::nil(), index).unwrap().1, answer);
            let parts: Vec<_> = text.split(' ').collect();
            let (left, right): (i64, i64) = (parts[0].parse().unwrap(), parts[2].parse().unwrap());
            let solved = match parts[1] {
                "+" => left + right,
                "-" => left - right,
                _ => left * right,
            };
            assert_eq!(solved, answer);
        }
    }
}
