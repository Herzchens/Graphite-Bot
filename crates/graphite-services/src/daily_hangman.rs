//! Daily Hangman (Spec §93.13): one deterministic board per account and Asia/Bangkok day, paying
//! 2,500 base Money once on a solve from the Daily singleton pool.
//!
//! PROPOSED: the secret is a pure function of the account id and the day (versioned `v1`) over the
//! Normal secrets of Hangman Solo. A board idle for 10 minutes expires and uses up the day. Daily pays
//! Money only and ignores the Solo live-game rule and cooldowns, as Daily Wordle does.

use graphite_progression::lock_account_xp_settlement_context;
use serde_json::json;
use sqlx::{Postgres, Row, Transaction};

use crate::hangman_solo::{
    HangmanDifficulty, HangmanError, HangmanInput, HangmanReceiptV1, HangmanStatus, MAX_MISTAKES,
    pick_secret, plain, shown,
};
use crate::minigame_envelope::pay_daily_reward;
use crate::minigame_records::record_game;
use crate::request_operation::{
    RequestResolution, finalize_request_operation, lock_request_operation, operation_seed,
};

const DAILY_MONEY: i64 = 2_500;

/// The word of a new board. It is stored with the board, so a day's answer never changes, and it
/// comes from the opening request's private random root, so nobody can work it out beforehand.
fn daily_secret(seed: &[u8; 32]) -> Option<(&'static str, &'static str)> {
    let hash = blake3::keyed_hash(seed, b"graphite.daily-hangman.v3");
    let mut parts = hash.as_bytes().as_chunks::<8>().0.iter();
    pick_secret(HangmanDifficulty::Normal, |bound| {
        let bytes = *parts.next()?;
        usize::try_from(u64::from_le_bytes(bytes) % u64::try_from(bound).ok()?).ok()
    })
}

fn status_of(code: &str) -> Result<HangmanStatus, HangmanError> {
    match code {
        "ACTIVE" => Ok(HangmanStatus::Active),
        "SOLVED" => Ok(HangmanStatus::Solved),
        "FAILED" => Ok(HangmanStatus::Failed),
        "EXPIRED" => Ok(HangmanStatus::Expired),
        _ => Err(HangmanError::InvalidStoredState),
    }
}

/// Handles one Daily Hangman input (`Start` opens or shows today's board) in one transaction.
pub async fn commit_daily_hangman_request_v1(
    mut tx: Transaction<'_, Postgres>,
    discord_user_id: u64,
    external_request_key: &str,
    input: HangmanInput,
) -> Result<HangmanReceiptV1, HangmanError> {
    let actor = i64::try_from(discord_user_id).map_err(|_| HangmanError::PlayerNotFound)?;
    let request = match &input {
        HangmanInput::Start(_) => "start".to_owned(),
        HangmanInput::Letter(letter) => format!("letter:{letter}"),
        HangmanInput::Answer(answer) => format!("answer:{answer}"),
    };
    let hash = blake3::hash(format!("graphite.operation.daily-hangman.v1:{request}").as_bytes());
    let (operation_id, player_id) = match lock_request_operation::<HangmanReceiptV1>(
        &mut tx,
        actor,
        external_request_key,
        "MINIGAME_DAILY_HANGMAN",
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
        .map_err(|error| HangmanError::Progression(error.to_string()))?;
    let day: String =
        sqlx::query_scalar("SELECT ((clock_timestamp() AT TIME ZONE 'Asia/Bangkok')::date)::text")
            .fetch_one(&mut *tx)
            .await?;
    let select = "SELECT secret, category, letters, wrong_answers, status, \
                  last_input_at + interval '10 minutes' <= clock_timestamp() AS expired, \
                  last_input_at + interval '750 milliseconds' > clock_timestamp() AS early \
             FROM minigame_daily_hangman WHERE player_id = $1 AND day = $2::date FOR UPDATE";
    let mut row = sqlx::query(select)
        .bind(player_id)
        .bind(&day)
        .fetch_optional(&mut *tx)
        .await?;
    if row.is_none() && matches!(input, HangmanInput::Start(_)) {
        let (category, secret) = daily_secret(&operation_seed(&mut tx, operation_id).await?)
            .ok_or(HangmanError::InvalidStoredState)?;
        sqlx::query(
            "INSERT INTO minigame_daily_hangman (player_id, day, secret, category, last_input_at) \
             VALUES ($1, $2::date, $3, $4, clock_timestamp() - interval '1 second')",
        )
        .bind(player_id)
        .bind(&day)
        .bind(secret)
        .bind(category)
        .execute(&mut *tx)
        .await?;
        row = sqlx::query(select)
            .bind(player_id)
            .bind(&day)
            .fetch_optional(&mut *tx)
            .await?;
    }
    let row = row.ok_or(HangmanError::NoBoard)?;
    let secret: String = row.try_get("secret")?;
    let mut letters: String = row.try_get("letters")?;
    let mut wrong: Vec<String> = row.try_get("wrong_answers")?;
    let mut status = status_of(&row.try_get::<String, _>("status")?)?;
    let mut reward = None;
    let mistakes = |letters: &str, wrong: &[String]| {
        wrong.len()
            + letters
                .chars()
                .filter(|letter| !secret.contains(*letter))
                .count()
    };
    let guessing = !matches!(input, HangmanInput::Start(_));
    if status == HangmanStatus::Active && row.try_get::<bool, _>("expired")? {
        status = HangmanStatus::Expired;
    } else if status == HangmanStatus::Active && guessing {
        if row.try_get::<bool, _>("early")? {
            return Err(HangmanError::TooFast);
        }
        let mut solved = false;
        match input {
            HangmanInput::Letter(letter) => {
                if letters.contains(letter) {
                    return Err(HangmanError::Repeated);
                }
                letters.push(letter);
                solved = !shown(&secret, &letters).contains('_');
            }
            HangmanInput::Answer(answer) => {
                let answer = plain(&answer);
                if wrong.contains(&answer) {
                    return Err(HangmanError::Repeated);
                }
                if answer == plain(&secret) {
                    solved = true;
                } else {
                    wrong.push(answer);
                }
            }
            HangmanInput::Start(_) => {}
        }
        if solved {
            status = HangmanStatus::Solved;
            reward = Some(
                pay_daily_reward(
                    &mut tx,
                    operation_id,
                    player_id,
                    context.wallet,
                    DAILY_MONEY,
                    json!({"game": "DAILY_HANGMAN", "day": day}),
                )
                .await?,
            );
        } else if mistakes(&letters, &wrong) >= MAX_MISTAKES {
            status = HangmanStatus::Failed;
        }
        if status != HangmanStatus::Active {
            let solved = status == HangmanStatus::Solved;
            record_game(&mut tx, player_id, "hangman.daily", solved, None).await?;
        }
    } else if status != HangmanStatus::Active && guessing {
        return Err(HangmanError::DailyDone);
    }
    let code = match status {
        HangmanStatus::Active => "ACTIVE",
        HangmanStatus::Solved => "SOLVED",
        HangmanStatus::Failed => "FAILED",
        HangmanStatus::Expired => "EXPIRED",
    };
    sqlx::query(
        "UPDATE minigame_daily_hangman SET letters = $3, wrong_answers = $4, status = $5, \
                last_input_at = CASE WHEN $6 THEN clock_timestamp() ELSE last_input_at END \
          WHERE player_id = $1 AND day = $2::date",
    )
    .bind(player_id)
    .bind(&day)
    .bind(&letters)
    .bind(&wrong)
    .bind(code)
    .bind(guessing && status != HangmanStatus::Expired)
    .execute(&mut *tx)
    .await?;
    let receipt = HangmanReceiptV1 {
        operation_id,
        player_id,
        status,
        shown: if status == HangmanStatus::Solved {
            secret.clone()
        } else {
            shown(&secret, &letters)
        },
        category: row.try_get("category")?,
        letters: letters.clone(),
        mistakes: mistakes(&letters, &wrong),
        secret: matches!(status, HangmanStatus::Failed | HangmanStatus::Expired)
            .then_some(secret.clone()),
        reward,
    };
    finalize_request_operation(
        &mut tx,
        operation_id,
        player_id,
        "minigame.daily_hangman",
        &serde_json::to_value(&receipt)?,
    )
    .await?;
    tx.commit().await?;
    Ok(receipt)
}

#[cfg(test)]
mod tests {
    use super::daily_secret;

    #[test]
    fn the_secret_follows_the_private_seed() {
        let first = daily_secret(&[7; 32]);
        assert!(first.is_some());
        assert_eq!(first, daily_secret(&[7; 32]));
        assert!((8..30).any(|seed| daily_secret(&[seed; 32]) != first));
    }
}
