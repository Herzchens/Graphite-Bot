//! Daily Wordle (Spec §93.12): one deterministic board per account and Asia/Bangkok day, paying
//! 2,500 base Money once on a solve from the Daily singleton pool.
//!
//! PROPOSED: the secret is a pure function of the account id and the day (versioned `v1`), drawn
//! from the five-letter common words. A board idle for 10 minutes expires and uses up the day.
//! Daily pays Money only: the spec gives no Daily EXP, so none is granted. Daily does not take part
//! in the one-live-Solo-game rule or the Solo start cooldowns.

use graphite_content::words::is_english_word;
use graphite_progression::lock_account_xp_settlement_context;
use serde_json::json;
use sqlx::{Postgres, Row, Transaction};

use crate::minigame_envelope::pay_daily_reward;
use crate::minigame_records::record_game;
use crate::request_operation::{
    RequestResolution, finalize_request_operation, lock_request_operation, operation_seed,
};
use crate::wordle_solo::wordle_solutions_in_use;
use crate::wordle_solo::{
    WordleError, WordleInput, WordleReceiptV1, WordleStatus, check_hard, marks,
};

const DAILY_MONEY: i64 = 2_500;
const MAX_GUESSES: usize = 6;

/// The word of a new board. It is stored with the board, so a day's answer never changes, and it
/// comes from the opening request's private random root, so nobody can work it out beforehand.
fn daily_secret(seed: &[u8; 32]) -> Option<&'static str> {
    let words = wordle_solutions_in_use();
    let hash = blake3::keyed_hash(seed, b"graphite.daily-wordle.v2");
    let bytes: [u8; 8] = hash.as_bytes()[..8].try_into().ok()?;
    let count = u64::try_from(words.len()).ok().filter(|count| *count > 0)?;
    words
        .get(usize::try_from(u64::from_le_bytes(bytes) % count).ok()?)
        .copied()
}

fn status_of(code: &str) -> Result<WordleStatus, WordleError> {
    match code {
        "ACTIVE" => Ok(WordleStatus::Active),
        "SOLVED" => Ok(WordleStatus::Solved),
        "FAILED" => Ok(WordleStatus::Failed),
        "EXPIRED" => Ok(WordleStatus::Expired),
        _ => Err(WordleError::InvalidStoredState),
    }
}

/// Handles one Daily Wordle input (`Start` opens or shows today's board) in one transaction.
pub async fn commit_daily_wordle_request_v1(
    mut tx: Transaction<'_, Postgres>,
    discord_user_id: u64,
    external_request_key: &str,
    input: WordleInput,
) -> Result<WordleReceiptV1, WordleError> {
    let actor = i64::try_from(discord_user_id).map_err(|_| WordleError::PlayerNotFound)?;
    let request = match &input {
        WordleInput::Start { hard: false } => "start".to_owned(),
        WordleInput::Start { hard: true } => "start:hard".to_owned(),
        WordleInput::Guess(word) => format!("guess:{word}"),
    };
    let hash = blake3::hash(format!("graphite.operation.daily-wordle.v1:{request}").as_bytes());
    let (operation_id, player_id) = match lock_request_operation::<WordleReceiptV1>(
        &mut tx,
        actor,
        external_request_key,
        "MINIGAME_DAILY_WORDLE",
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
        .map_err(|error| WordleError::Progression(error.to_string()))?;
    let day: String =
        sqlx::query_scalar("SELECT ((clock_timestamp() AT TIME ZONE 'Asia/Bangkok')::date)::text")
            .fetch_one(&mut *tx)
            .await?;
    let mut row = sqlx::query(
        "SELECT secret, guesses, hard, status, \
                last_input_at + interval '10 minutes' <= clock_timestamp() AS expired, \
                last_input_at + interval '750 milliseconds' > clock_timestamp() AS early \
           FROM minigame_daily_wordle WHERE player_id = $1 AND day = $2::date FOR UPDATE",
    )
    .bind(player_id)
    .bind(&day)
    .fetch_optional(&mut *tx)
    .await?;
    if row.is_none() && matches!(input, WordleInput::Start { .. }) {
        let secret = daily_secret(&operation_seed(&mut tx, operation_id).await?)
            .ok_or(WordleError::InvalidStoredState)?;
        sqlx::query(
            "INSERT INTO minigame_daily_wordle (player_id, day, secret, last_input_at) \n             VALUES ($1, $2::date, $3, clock_timestamp() - interval '1 second')",
        )
        .bind(player_id)
        .bind(&day)
        .bind(secret)
        .execute(&mut *tx)
        .await?;
        row = sqlx::query(
            "SELECT secret, guesses, hard, status, FALSE AS expired, FALSE AS early \
               FROM minigame_daily_wordle WHERE player_id = $1 AND day = $2::date",
        )
        .bind(player_id)
        .bind(&day)
        .fetch_optional(&mut *tx)
        .await?;
    }
    let row = row.ok_or(WordleError::NoBoard)?;
    let secret: String = row.try_get("secret")?;
    let mut guesses: Vec<String> = row.try_get("guesses")?;
    let mut status = status_of(&row.try_get::<String, _>("status")?)?;
    let mut reward = None;
    // Hard Mode can be chosen until the first guess.
    let hard = row.try_get::<bool, _>("hard")?
        || (guesses.is_empty() && matches!(input, WordleInput::Start { hard: true }));
    if status == WordleStatus::Active && row.try_get::<bool, _>("expired")? {
        status = WordleStatus::Expired;
    } else if status == WordleStatus::Active
        && let WordleInput::Guess(guess) = &input
    {
        if row.try_get::<bool, _>("early")? {
            return Err(WordleError::TooFast);
        }
        if guess.len() != 5 || !is_english_word(guess) {
            return Err(WordleError::UnknownWord);
        }
        if guesses.contains(guess) {
            return Err(WordleError::Repeated);
        }
        if hard {
            check_hard(&secret, &guesses, guess)?;
        }
        guesses.push(guess.clone());
        if *guess == secret {
            status = WordleStatus::Solved;
            reward = Some(
                pay_daily_reward(
                    &mut tx,
                    operation_id,
                    player_id,
                    context.wallet,
                    DAILY_MONEY,
                    json!({"game": "DAILY_WORDLE", "day": day, "guesses": guesses.len()}),
                )
                .await?,
            );
        } else if guesses.len() == MAX_GUESSES {
            status = WordleStatus::Failed;
        }
        if status != WordleStatus::Active {
            let solved = status == WordleStatus::Solved;
            record_game(&mut tx, player_id, "wordle.daily", solved, None).await?;
        }
    } else if status != WordleStatus::Active && matches!(input, WordleInput::Guess(_)) {
        return Err(WordleError::DailyDone);
    }
    let code = match status {
        WordleStatus::Active => "ACTIVE",
        WordleStatus::Solved => "SOLVED",
        WordleStatus::Failed => "FAILED",
        WordleStatus::Expired => "EXPIRED",
    };
    sqlx::query(
        "UPDATE minigame_daily_wordle SET guesses = $3, status = $4, hard = $6, \
                last_input_at = CASE WHEN $5 THEN clock_timestamp() ELSE last_input_at END \
          WHERE player_id = $1 AND day = $2::date",
    )
    .bind(player_id)
    .bind(&day)
    .bind(&guesses)
    .bind(code)
    .bind(matches!(input, WordleInput::Guess(_)) && status != WordleStatus::Expired)
    .bind(hard)
    .execute(&mut *tx)
    .await?;
    let receipt = WordleReceiptV1 {
        operation_id,
        player_id,
        status,
        board: guesses
            .iter()
            .map(|word| (word.clone(), marks(&secret, word)))
            .collect(),
        secret: matches!(status, WordleStatus::Failed | WordleStatus::Expired).then_some(secret),
        reward,
    };
    finalize_request_operation(
        &mut tx,
        operation_id,
        player_id,
        "minigame.daily_wordle",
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
        assert!(first.is_some_and(|word| word.len() == 5));
        assert_eq!(first, daily_secret(&[7; 32]));
        assert!((8..30).any(|seed| daily_secret(&[seed; 32]) != first));
    }
}
