//! Guessr Streak Solo (Spec §93.15): answer until the first miss, settled once at the end.
//!
//! PROPOSED: all families are mixed. Each question allows one guess within 60 s; a correct answer
//! continues the run and a wrong or late answer ends it. Difficulty follows the streak (0-4 Easy,
//! 5-9 Normal, 10-14 Hard, 15+ Expert) with no repeats; if a tier has run out the next unused item
//! of the language is used, and a run that exhausts the language pack ends as a completed run.
//! The reward is `min(6000, 300 x C + 500 x floor(C / 5))` Money base for C correct answers, paid
//! once at the terminal through the shared Minigame envelope. A rewarded Streak start has a 10 min
//! start-to-start cooldown, consumed even by an aborted run. There are no reveals.

use graphite_content::packs::{PackItem, guessr_items};
use graphite_core::{DomainRng, OperationId, RootSeed};
use graphite_progression::lock_account_xp_settlement_context;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{Postgres, Row, Transaction};
use thiserror::Error;
use uuid::Uuid;

use crate::content_retirement::retired;
use crate::guessr_solo::GuessrLanguage;
use crate::minigame_envelope::{
    EnvelopeError, MinigameRewardV1, SoloGame, pay_minigame_reward, solo_game_live, solo_start_wait,
};
use crate::request_operation::{
    RequestOperationError, RequestResolution, finalize_request_operation, lock_request_operation,
};

const SECONDS: i64 = 60;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum StreakInput {
    Start(GuessrLanguage),
    Answer(String),
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum StreakStatus {
    Active,
    Over,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct StreakVerdict {
    pub correct: bool,
    pub answer: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct StreakReceiptV1 {
    pub operation_id: Uuid,
    pub player_id: Uuid,
    pub status: StreakStatus,
    pub correct: i16,
    pub prompt: String,
    pub seconds: i64,
    pub previous: Option<StreakVerdict>,
    pub reward: Option<MinigameRewardV1>,
    /// Correct answers of an earlier streak that ran out of time; `reward` is then its reward.
    #[serde(default)]
    pub timed_out: Option<i16>,
}

#[derive(Debug, Error)]
pub enum StreakError {
    #[error("your account does not exist")]
    PlayerNotFound,
    #[error("you have no Streak run; start one first")]
    NoRun,
    #[error("today's Daily Guessr is finished; come back tomorrow")]
    DailyDone,
    #[error("a Streak run is already open")]
    RunOpen,
    #[error("finish your other game first")]
    OtherGameLive,
    #[error("the next rewarded Streak opens in {0} seconds")]
    Cooldown(i64),
    #[error("too fast; wait a moment")]
    TooFast,
    #[error("the content pack has no questions for that language")]
    EmptyPool,
    #[error("invalid stored Streak state")]
    InvalidStoredState,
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

/// Base Money of a finished run with `correct` right answers.
const fn streak_money(correct: i64) -> i64 {
    let base = 300 * correct + 500 * (correct / 5);
    if base > 6_000 { 6_000 } else { base }
}

const fn tier(correct: i16) -> &'static str {
    match correct {
        0..=4 => "EASY",
        5..=9 => "NORMAL",
        10..=14 => "HARD",
        _ => "EXPERT",
    }
}

fn find_item(id: &str) -> Option<&'static PackItem> {
    guessr_items().iter().find(|item| item.id == id)
}

/// Picks the next unused item for the streak position, or `None` when the pack is exhausted.
async fn pick_item(
    tx: &mut Transaction<'_, Postgres>,
    operation_id: Uuid,
    lang: &str,
    correct: i16,
    used: &[String],
) -> Result<Option<&'static PackItem>, StreakError> {
    let unused =
        |item: &&PackItem| item.lang == lang && !used.contains(&item.id) && !retired(&item.id);
    let mut pool: Vec<&'static PackItem> = guessr_items()
        .iter()
        .filter(unused)
        .filter(|item| item.difficulty == tier(correct))
        .collect();
    if pool.is_empty() {
        pool = guessr_items().iter().filter(unused).collect();
    }
    if pool.is_empty() {
        return Ok(None);
    }
    let root: Vec<u8> = sqlx::query_scalar("SELECT rng_root FROM operations WHERE id = $1")
        .bind(operation_id)
        .fetch_one(&mut **tx)
        .await?;
    let root = RootSeed::from_bytes(
        root.try_into()
            .map_err(|_| StreakError::InvalidStoredState)?,
    );
    let index = DomainRng::derive(
        root,
        OperationId::from_uuid(operation_id),
        "minigame.guessr.streak.v1",
    )
    .sample_uniform_below(u64::try_from(pool.len()).map_err(|_| StreakError::InvalidStoredState)?)
    .ok()
    .and_then(|index| usize::try_from(index).ok())
    .ok_or(StreakError::InvalidStoredState)?;
    Ok(Some(pool[index]))
}

async fn pay_streak(
    tx: &mut Transaction<'_, Postgres>,
    operation_id: Uuid,
    player_id: Uuid,
    wallet: i64,
    correct: i16,
) -> Result<Option<MinigameRewardV1>, StreakError> {
    let base = streak_money(i64::from(correct));
    if base == 0 {
        return Ok(None);
    }
    let provenance = json!({"game": "GUESSR_STREAK", "correct": correct});
    Ok(Some(
        pay_minigame_reward(tx, operation_id, player_id, wallet, base, provenance).await?,
    ))
}

/// Handles one Streak input in a single request-keyed transaction.
pub async fn commit_guessr_streak_request_v1(
    mut tx: Transaction<'_, Postgres>,
    discord_user_id: u64,
    external_request_key: &str,
    input: StreakInput,
) -> Result<StreakReceiptV1, StreakError> {
    let actor = i64::try_from(discord_user_id).map_err(|_| StreakError::PlayerNotFound)?;
    let request = match &input {
        StreakInput::Start(language) => format!("start:{language:?}"),
        StreakInput::Answer(answer) => format!("answer:{answer}"),
    };
    let hash = blake3::hash(format!("graphite.operation.guessr.streak.v1:{request}").as_bytes());
    let (operation_id, player_id) = match lock_request_operation::<StreakReceiptV1>(
        &mut tx,
        actor,
        external_request_key,
        "MINIGAME_GUESSR_STREAK",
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
    let context = lock_account_xp_settlement_context(&mut tx, operation_id, player_id)
        .await
        .map_err(|error| StreakError::Progression(error.to_string()))?;
    sqlx::query("INSERT INTO minigame_budgets (player_id) VALUES ($1) ON CONFLICT DO NOTHING")
        .bind(player_id)
        .execute(&mut *tx)
        .await?;
    let row = sqlx::query(
        "SELECT lang, correct, used, current_id, expires_at <= clock_timestamp() AS expired, \
         next_input_at > clock_timestamp() AS early \
         FROM minigame_guessr_streaks WHERE player_id = $1 FOR UPDATE",
    )
    .bind(player_id)
    .fetch_optional(&mut *tx)
    .await?;
    let expired = match &row {
        Some(row) => row.try_get::<bool, _>("expired")?,
        None => false,
    };
    let mut receipt = StreakReceiptV1 {
        operation_id,
        player_id,
        status: StreakStatus::Active,
        correct: 0,
        prompt: String::new(),
        seconds: SECONDS,
        previous: None,
        reward: None,
        timed_out: None,
    };
    match (input, row) {
        (StreakInput::Start(_), Some(_)) if !expired => return Err(StreakError::RunOpen),
        (StreakInput::Start(language), ended) => {
            if solo_game_live(&mut tx, player_id).await? {
                return Err(StreakError::OtherGameLive);
            }
            let wait = solo_start_wait(&mut tx, player_id, SoloGame::GuessrStreak).await?;
            if wait > 0 {
                return Err(StreakError::Cooldown(wait));
            }
            let lang = match language {
                GuessrLanguage::English => "en",
                GuessrLanguage::Vietnamese => "vi",
            };
            let item = pick_item(&mut tx, operation_id, lang, 0, &[])
                .await?
                .ok_or(StreakError::EmptyPool)?;
            // The last streak ran out of time with nobody answering: it still pays what it earned.
            if let Some(ended) = ended {
                let correct = ended.try_get("correct")?;
                receipt.timed_out = Some(correct);
                receipt.reward =
                    pay_streak(&mut tx, operation_id, player_id, context.wallet, correct).await?;
            }
            sqlx::query(
                "INSERT INTO minigame_guessr_streaks \
                 (player_id, lang, current_id, used, expires_at, next_input_at) \
                 VALUES ($1, $2, $3, ARRAY[$3::text], \
                         clock_timestamp() + interval '60 seconds', clock_timestamp()) \
                 ON CONFLICT (player_id) DO UPDATE SET lang = EXCLUDED.lang, correct = 0, \
                 current_id = EXCLUDED.current_id, used = EXCLUDED.used, \
                 expires_at = EXCLUDED.expires_at, next_input_at = EXCLUDED.next_input_at",
            )
            .bind(player_id)
            .bind(lang)
            .bind(&item.id)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "UPDATE minigame_budgets SET guessr_streak_start_at = clock_timestamp() \
                 WHERE player_id = $1",
            )
            .bind(player_id)
            .execute(&mut *tx)
            .await?;
            receipt.prompt = item.question();
        }
        (StreakInput::Answer(_), None) => return Err(StreakError::NoRun),
        (StreakInput::Answer(text), Some(row)) => {
            if !expired && row.try_get::<bool, _>("early")? {
                return Err(StreakError::TooFast);
            }
            let item = find_item(&row.try_get::<String, _>("current_id")?)
                .ok_or(StreakError::InvalidStoredState)?;
            let correct_before: i16 = row.try_get("correct")?;
            let right = !expired && item.accepts(&text);
            let correct = correct_before + i16::from(right);
            receipt.correct = correct;
            receipt.previous = Some(StreakVerdict {
                correct: right,
                answer: item.answer.clone(),
            });
            let mut used: Vec<String> = row.try_get("used")?;
            let next = if right {
                let lang: String = row.try_get("lang")?;
                pick_item(&mut tx, operation_id, &lang, correct, &used).await?
            } else {
                None
            };
            if let Some(next) = next {
                used.push(next.id.clone());
                sqlx::query(
                    "UPDATE minigame_guessr_streaks SET correct = $2, current_id = $3, used = $4, \
                     expires_at = clock_timestamp() + interval '60 seconds', \
                     next_input_at = clock_timestamp() + interval '750 milliseconds' \
                     WHERE player_id = $1",
                )
                .bind(player_id)
                .bind(correct)
                .bind(&next.id)
                .bind(&used)
                .execute(&mut *tx)
                .await?;
                receipt.prompt = next.question();
            } else {
                receipt.status = StreakStatus::Over;
                receipt.reward =
                    pay_streak(&mut tx, operation_id, player_id, context.wallet, correct).await?;
                sqlx::query("DELETE FROM minigame_guessr_streaks WHERE player_id = $1")
                    .bind(player_id)
                    .execute(&mut *tx)
                    .await?;
            }
        }
    }
    finalize_request_operation(
        &mut tx,
        operation_id,
        player_id,
        "minigame.guessr.streak",
        &serde_json::to_value(&receipt)?,
    )
    .await?;
    tx.commit().await?;
    Ok(receipt)
}

#[cfg(test)]
mod tests {
    use super::{streak_money, tier};

    #[test]
    fn money_follows_the_frozen_streak_formula_and_caps_at_six_thousand() {
        assert_eq!(
            [0, 1, 4, 5, 10, 19, 20, 21, 40].map(streak_money),
            [0, 300, 1_200, 2_000, 4_000, 6_000, 6_000, 6_000, 6_000]
        );
        // 300 x 17 + 500 x 3 = 6,600 is above the cap.
        assert_eq!(streak_money(17), 6_000);
        // 300 x 15 + 500 x 3 = 6,000 exactly.
        assert_eq!(streak_money(15), 6_000);
        assert_eq!(streak_money(14), 5_200);
    }

    #[test]
    fn difficulty_climbs_with_the_streak() {
        assert_eq!(
            [0, 4, 5, 9, 10, 14, 15, 30].map(tier),
            [
                "EASY", "EASY", "NORMAL", "NORMAL", "HARD", "HARD", "EXPERT", "EXPERT"
            ]
        );
    }
}
