//! Daily Guessr (Spec §93.15): five flag challenges per account and Asia/Bangkok day, paying up to
//! 4,000 base Money once from the Daily singleton pool.
//!
//! PROPOSED: the set is a pure function of account, day and language (versioned `v1`): one item
//! per slot with difficulty Easy, Easy, Normal, Hard, Expert, no repeats. Each question allows one
//! guess within 60 s; a wrong or late answer scores zero for that question and play moves on, and an
//! idle board is settled by its owner's next input (late questions all count as wrong). The score is
//! the number of correct answers and pays `800 x score` base Money (0 to 4,000) once, at the end of
//! the board. A board never settled in its own day is forfeited. Daily pays Money only and does not
//! take part in the one-live-Solo-game rule or the Solo start cooldowns.

use graphite_content::packs::{PackItem, guessr_items};
use graphite_progression::lock_account_xp_settlement_context;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{Postgres, Row, Transaction};
use uuid::Uuid;

use crate::guessr_solo::GuessrLanguage;
use crate::guessr_streak::{StreakError, StreakInput, StreakStatus, StreakVerdict};
use crate::minigame_envelope::{MinigameRewardV1, pay_daily_reward};
use crate::request_operation::{
    RequestResolution, finalize_request_operation, lock_request_operation,
};

const ROUNDS: usize = 5;
const SECONDS: i64 = 60;
const MONEY_PER_CORRECT: i64 = 800;
const TIERS: [&str; ROUNDS] = ["EASY", "EASY", "NORMAL", "HARD", "EXPERT"];

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct DailyGuessrReceiptV1 {
    pub operation_id: Uuid,
    pub player_id: Uuid,
    pub status: StreakStatus,
    /// One-based number of the question being asked (the last one once the board is over).
    pub round: i16,
    pub correct: i16,
    pub prompt: String,
    pub seconds: i64,
    pub previous: Option<StreakVerdict>,
    pub reward: Option<MinigameRewardV1>,
}

/// Base Money of a finished board with `correct` right answers.
const fn daily_money(correct: i64) -> i64 {
    MONEY_PER_CORRECT * correct
}

/// The five item ids of a board: deterministic in (player, day, language), no repeats.
fn daily_items(player_id: Uuid, day: &str, lang: &str) -> Option<Vec<&'static PackItem>> {
    let mut chosen: Vec<&'static PackItem> = Vec::with_capacity(ROUNDS);
    for (slot, tier) in TIERS.iter().enumerate() {
        let fresh = |item: &&PackItem| item.lang == lang && !chosen.iter().any(|c| c.id == item.id);
        let mut pool: Vec<&'static PackItem> = guessr_items()
            .iter()
            .filter(fresh)
            .filter(|item| item.difficulty == *tier)
            .collect();
        if pool.is_empty() {
            pool = guessr_items().iter().filter(fresh).collect();
        }
        let hash = blake3::hash(
            format!("graphite.daily-guessr.v1:{player_id}:{day}:{lang}:{slot}").as_bytes(),
        );
        let bytes: [u8; 8] = hash.as_bytes()[..8].try_into().ok()?;
        let count = u64::try_from(pool.len()).ok().filter(|count| *count > 0)?;
        let index = usize::try_from(u64::from_le_bytes(bytes) % count).ok()?;
        chosen.push(*pool.get(index)?);
    }
    Some(chosen)
}

fn find_item(id: &str) -> Option<&'static PackItem> {
    guessr_items().iter().find(|item| item.id == id)
}

/// Handles one Daily Guessr input (`Start` opens or shows today's board) in one transaction.
pub async fn commit_daily_guessr_request_v1(
    mut tx: Transaction<'_, Postgres>,
    discord_user_id: u64,
    external_request_key: &str,
    input: StreakInput,
) -> Result<DailyGuessrReceiptV1, StreakError> {
    let actor = i64::try_from(discord_user_id).map_err(|_| StreakError::PlayerNotFound)?;
    let request = match &input {
        StreakInput::Start(language) => format!("start:{language:?}"),
        StreakInput::Answer(answer) => format!("answer:{answer}"),
    };
    let hash = blake3::hash(format!("graphite.operation.daily-guessr.v1:{request}").as_bytes());
    let (operation_id, player_id) = match lock_request_operation::<DailyGuessrReceiptV1>(
        &mut tx,
        actor,
        external_request_key,
        "MINIGAME_DAILY_GUESSR",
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
    let day: String =
        sqlx::query_scalar("SELECT ((clock_timestamp() AT TIME ZONE 'Asia/Bangkok')::date)::text")
            .fetch_one(&mut *tx)
            .await?;
    let mut row = sqlx::query(
        "SELECT lang, items, round, correct, status, \
                expires_at <= clock_timestamp() AS expired, \
                next_input_at > clock_timestamp() AS early \
           FROM minigame_daily_guessr WHERE player_id = $1 AND day = $2::date FOR UPDATE",
    )
    .bind(player_id)
    .bind(&day)
    .fetch_optional(&mut *tx)
    .await?;
    if row.is_none()
        && let StreakInput::Start(language) = &input
    {
        let lang = match language {
            GuessrLanguage::English => "en",
            GuessrLanguage::Vietnamese => "vi",
        };
        let items = daily_items(player_id, &day, lang).ok_or(StreakError::EmptyPool)?;
        let ids: Vec<String> = items.iter().map(|item| item.id.clone()).collect();
        sqlx::query(
            "INSERT INTO minigame_daily_guessr \
             (player_id, day, lang, items, expires_at, next_input_at) \
             VALUES ($1, $2::date, $3, $4, clock_timestamp() + interval '60 seconds', \
                     clock_timestamp())",
        )
        .bind(player_id)
        .bind(&day)
        .bind(lang)
        .bind(&ids)
        .execute(&mut *tx)
        .await?;
        row = sqlx::query(
            "SELECT lang, items, round, correct, status, FALSE AS expired, FALSE AS early \
               FROM minigame_daily_guessr WHERE player_id = $1 AND day = $2::date",
        )
        .bind(player_id)
        .bind(&day)
        .fetch_optional(&mut *tx)
        .await?;
    }
    let row = row.ok_or(StreakError::NoRun)?;
    let items: Vec<String> = row.try_get("items")?;
    let round: i16 = row.try_get("round")?;
    let mut correct: i16 = row.try_get("correct")?;
    let done = row.try_get::<String, _>("status")? != "ACTIVE";
    let expired = row.try_get::<bool, _>("expired")?;
    let current = |round: i16| {
        usize::try_from(round)
            .ok()
            .and_then(|round| items.get(round))
            .and_then(|id| find_item(id))
            .ok_or(StreakError::InvalidStoredState)
    };
    let mut receipt = DailyGuessrReceiptV1 {
        operation_id,
        player_id,
        status: StreakStatus::Active,
        round: round + 1,
        correct,
        prompt: String::new(),
        seconds: SECONDS,
        previous: None,
        reward: None,
    };
    if done {
        if matches!(input, StreakInput::Answer(_)) {
            return Err(StreakError::DailyDone);
        }
        receipt.status = StreakStatus::Over;
        receipt.round = i16::try_from(ROUNDS).map_err(|_| StreakError::InvalidStoredState)?;
    } else if matches!(input, StreakInput::Start(_)) && !expired {
        receipt.prompt.clone_from(&current(round)?.prompt);
    } else {
        // An answer, or a start that finds the open question late: settle what is due.
        let item = current(round)?;
        let mut next_round = round;
        let mut finished = expired && matches!(input, StreakInput::Start(_));
        if let StreakInput::Answer(text) = &input {
            if !expired && row.try_get::<bool, _>("early")? {
                return Err(StreakError::TooFast);
            }
            let right = !expired && item.accepts(text);
            correct += i16::from(right);
            next_round += 1;
            receipt.previous = Some(StreakVerdict {
                correct: right,
                answer: item.answer.clone(),
            });
            // A late answer abandons the rest of the board as wrong.
            finished = expired || usize::try_from(next_round).is_ok_and(|n| n >= ROUNDS);
        }
        receipt.correct = correct;
        if finished {
            receipt.status = StreakStatus::Over;
            receipt.round = i16::try_from(ROUNDS).map_err(|_| StreakError::InvalidStoredState)?;
            let base = daily_money(i64::from(correct));
            if base > 0 {
                receipt.reward = Some(
                    pay_daily_reward(
                        &mut tx,
                        operation_id,
                        player_id,
                        context.wallet,
                        base,
                        json!({"game": "DAILY_GUESSR", "day": day, "correct": correct}),
                    )
                    .await?,
                );
            }
            sqlx::query(
                "UPDATE minigame_daily_guessr SET round = $3, correct = $4, status = 'DONE' \
                 WHERE player_id = $1 AND day = $2::date",
            )
            .bind(player_id)
            .bind(&day)
            .bind(i16::try_from(ROUNDS).map_err(|_| StreakError::InvalidStoredState)?)
            .bind(correct)
            .execute(&mut *tx)
            .await?;
        } else {
            receipt.round = next_round + 1;
            receipt.prompt.clone_from(&current(next_round)?.prompt);
            sqlx::query(
                "UPDATE minigame_daily_guessr SET round = $3, correct = $4, \
                 expires_at = clock_timestamp() + interval '60 seconds', \
                 next_input_at = clock_timestamp() + interval '750 milliseconds' \
                 WHERE player_id = $1 AND day = $2::date",
            )
            .bind(player_id)
            .bind(&day)
            .bind(next_round)
            .bind(correct)
            .execute(&mut *tx)
            .await?;
        }
    }
    finalize_request_operation(
        &mut tx,
        operation_id,
        player_id,
        "minigame.daily_guessr",
        &serde_json::to_value(&receipt)?,
    )
    .await?;
    tx.commit().await?;
    Ok(receipt)
}

#[cfg(test)]
mod tests {
    use super::{daily_items, daily_money};
    use uuid::Uuid;

    #[test]
    fn the_board_is_fixed_per_account_day_and_language_with_no_repeats() {
        let player = Uuid::from_u128(9);
        let first = daily_items(player, "2026-12-10", "en").unwrap();
        let ids = |items: &[&graphite_content::packs::PackItem]| {
            items.iter().map(|item| item.id.clone()).collect::<Vec<_>>()
        };
        assert_eq!(first.len(), 5);
        assert_eq!(
            ids(&first),
            ids(&daily_items(player, "2026-12-10", "en").unwrap())
        );
        let mut unique = ids(&first);
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), 5);
        assert!(first.iter().all(|item| item.lang == "en"));
        let other_days = (11..=28)
            .filter(|day| {
                ids(&daily_items(player, &format!("2026-12-{day}"), "en").unwrap()) != ids(&first)
            })
            .count();
        assert!(other_days > 0);
    }

    #[test]
    fn money_is_linear_in_the_score_and_peaks_at_four_thousand() {
        assert_eq!([0, 1, 3, 5].map(daily_money), [0, 800, 2_400, 4_000]);
    }
}
