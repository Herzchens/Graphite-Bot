//! Wordle-style Solo (Spec §93.12): English, five letters, six guesses.
//!
//! PROPOSED: secrets are drawn uniformly from the five-letter common words; an abandoned board is
//! closed by the next Wordle input. Hard Mode, Daily, Co-op and Race are not implemented.

use graphite_content::words::{common_english_words, is_english_word};
use graphite_core::{DomainRng, OperationId, RootSeed};
use graphite_progression::lock_account_xp_settlement_context;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{Postgres, Row, Transaction};
use thiserror::Error;
use uuid::Uuid;

use crate::minigame_envelope::{EnvelopeError, MinigameRewardV1, pay_minigame_reward};
use crate::request_operation::{
    RequestOperationError, RequestResolution, finalize_request_operation, lock_request_operation,
};

const SOLVE_MONEY: [i64; 6] = [1_800, 1_500, 1_200, 1_000, 850, 700];

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WordleInput {
    Start,
    Guess(String),
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum WordleStatus {
    Active,
    Solved,
    Failed,
    Expired,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct WordleReceiptV1 {
    pub operation_id: Uuid,
    pub player_id: Uuid,
    pub status: WordleStatus,
    /// `(guess, marks)`; marks are `G` (placed), `Y` (elsewhere) and `-`.
    pub board: Vec<(String, String)>,
    /// Revealed only once the board is lost.
    pub secret: Option<String>,
    pub reward: Option<MinigameRewardV1>,
}

#[derive(Debug, Error)]
pub enum WordleError {
    #[error("your account does not exist")]
    PlayerNotFound,
    #[error("you have no Wordle board; start one first")]
    NoBoard,
    #[error("a board is already open")]
    BoardOpen,
    #[error("finish your Math Rush run first")]
    OtherGameLive,
    #[error("the next rewarded board opens in {0} seconds")]
    Cooldown(i64),
    #[error("too fast; wait a moment")]
    TooFast,
    #[error("that is not a five-letter word I know (no guess used)")]
    UnknownWord,
    #[error("you already tried that (no guess used)")]
    Repeated,
    #[error("invalid stored Wordle state")]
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

/// Marks a five-letter guess; each secret letter satisfies at most one position.
fn marks(secret: &str, guess: &str) -> String {
    let secret = secret.as_bytes();
    let guess = guess.as_bytes();
    let mut out = [b'-'; 5];
    let mut unmatched = [0_u8; 26];
    for index in 0..5 {
        if guess[index] == secret[index] {
            out[index] = b'G';
        } else {
            unmatched[usize::from(secret[index] - b'a')] += 1;
        }
    }
    for index in 0..5 {
        let left = &mut unmatched[usize::from(guess[index] - b'a')];
        if out[index] != b'G' && *left > 0 {
            out[index] = b'Y';
            *left -= 1;
        }
    }
    out.iter().map(|mark| char::from(*mark)).collect()
}

/// Handles one Wordle input in a single request-keyed transaction.
pub async fn commit_wordle_request_v1(
    mut tx: Transaction<'_, Postgres>,
    discord_user_id: u64,
    external_request_key: &str,
    input: WordleInput,
) -> Result<WordleReceiptV1, WordleError> {
    let actor = i64::try_from(discord_user_id).map_err(|_| WordleError::PlayerNotFound)?;
    let request = match &input {
        WordleInput::Start => "start".to_owned(),
        WordleInput::Guess(word) => format!("guess:{word}"),
    };
    let hash = blake3::hash(format!("graphite.operation.wordle.v1:{request}").as_bytes());
    let (operation_id, player_id) = match lock_request_operation::<WordleReceiptV1>(
        &mut tx,
        actor,
        external_request_key,
        "MINIGAME_WORDLE",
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
        .map_err(|error| WordleError::Progression(error.to_string()))?;
    sqlx::query("INSERT INTO minigame_budgets (player_id) VALUES ($1) ON CONFLICT DO NOTHING")
        .bind(player_id)
        .execute(&mut *tx)
        .await?;
    let row = sqlx::query(
        "SELECT secret, guesses, expires_at <= clock_timestamp() AS expired, \
                next_input_at > clock_timestamp() AS early \
           FROM minigame_wordle_runs WHERE player_id = $1 FOR UPDATE",
    )
    .bind(player_id)
    .fetch_optional(&mut *tx)
    .await?;
    let mut receipt = WordleReceiptV1 {
        operation_id,
        player_id,
        status: WordleStatus::Active,
        board: Vec::new(),
        secret: None,
        reward: None,
    };
    let expired = match &row {
        Some(row) => row.try_get::<bool, _>("expired")?,
        None => false,
    };
    match (input, row) {
        (WordleInput::Start, Some(_)) if !expired => return Err(WordleError::BoardOpen),
        (WordleInput::Start, _) => start(&mut tx, operation_id, player_id).await?,
        (WordleInput::Guess(_), None) => return Err(WordleError::NoBoard),
        (WordleInput::Guess(_), Some(row)) if expired => {
            receipt.status = WordleStatus::Expired;
            receipt.secret = Some(row.try_get("secret")?);
            close(&mut tx, player_id).await?;
        }
        (WordleInput::Guess(guess), Some(row)) => {
            if row.try_get::<bool, _>("early")? {
                return Err(WordleError::TooFast);
            }
            if guess.len() != 5 || !is_english_word(&guess) {
                return Err(WordleError::UnknownWord);
            }
            let secret: String = row.try_get("secret")?;
            let mut guesses: Vec<String> = row.try_get("guesses")?;
            if guesses.contains(&guess) {
                return Err(WordleError::Repeated);
            }
            guesses.push(guess.clone());
            receipt.board = guesses
                .iter()
                .map(|word| (word.clone(), marks(&secret, word)))
                .collect();
            if guess == secret {
                receipt.status = WordleStatus::Solved;
                let base = *SOLVE_MONEY
                    .get(guesses.len() - 1)
                    .ok_or(WordleError::InvalidStoredState)?;
                receipt.reward = Some(
                    pay_minigame_reward(
                        &mut tx,
                        operation_id,
                        player_id,
                        context.wallet,
                        base,
                        json!({"game": "WORDLE", "guesses": guesses.len()}),
                    )
                    .await?,
                );
                close(&mut tx, player_id).await?;
            } else if guesses.len() == SOLVE_MONEY.len() {
                receipt.status = WordleStatus::Failed;
                receipt.secret = Some(secret);
                close(&mut tx, player_id).await?;
            } else {
                sqlx::query(
                    "UPDATE minigame_wordle_runs SET guesses = $2, \
                            expires_at = clock_timestamp() + interval '10 minutes', \
                            next_input_at = clock_timestamp() + interval '750 milliseconds' \
                      WHERE player_id = $1",
                )
                .bind(player_id)
                .bind(&guesses)
                .execute(&mut *tx)
                .await?;
            }
        }
    }
    finalize_request_operation(
        &mut tx,
        operation_id,
        player_id,
        "minigame.wordle",
        &serde_json::to_value(&receipt)?,
    )
    .await?;
    tx.commit().await?;
    Ok(receipt)
}

async fn close(tx: &mut Transaction<'_, Postgres>, player_id: Uuid) -> Result<(), WordleError> {
    sqlx::query("DELETE FROM minigame_wordle_runs WHERE player_id = $1")
        .bind(player_id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Commits a new secret together with its start cooldown.
async fn start(
    tx: &mut Transaction<'_, Postgres>,
    operation_id: Uuid,
    player_id: Uuid,
) -> Result<(), WordleError> {
    let busy: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM minigame_math_runs \
          WHERE player_id = $1 AND deadline > clock_timestamp())",
    )
    .bind(player_id)
    .fetch_one(&mut **tx)
    .await?;
    if busy {
        return Err(WordleError::OtherGameLive);
    }
    // Own 90 s cooldown plus the 30 s cross-game guard.
    let wait: i64 = sqlx::query_scalar(
        "SELECT GREATEST(0, \
            COALESCE(CEIL(90 - EXTRACT(EPOCH FROM (clock_timestamp() - wordle_start_at))), 0), \
            COALESCE(CEIL(30 - EXTRACT(EPOCH FROM (clock_timestamp() - paid_start_at))), 0) \
        )::BIGINT FROM minigame_budgets WHERE player_id = $1",
    )
    .bind(player_id)
    .fetch_one(&mut **tx)
    .await?;
    if wait > 0 {
        return Err(WordleError::Cooldown(wait));
    }
    let root: Vec<u8> = sqlx::query_scalar("SELECT rng_root FROM operations WHERE id = $1")
        .bind(operation_id)
        .fetch_one(&mut **tx)
        .await?;
    let root = RootSeed::from_bytes(
        root.try_into()
            .map_err(|_| WordleError::InvalidStoredState)?,
    );
    let secrets: Vec<&str> = common_english_words()
        .iter()
        .copied()
        .filter(|word| word.len() == 5)
        .collect();
    let index = DomainRng::derive(
        root,
        OperationId::from_uuid(operation_id),
        "minigame.wordle.v1",
    )
    .sample_uniform_below(
        u64::try_from(secrets.len()).map_err(|_| WordleError::InvalidStoredState)?,
    )
    .ok()
    .and_then(|index| usize::try_from(index).ok())
    .ok_or(WordleError::InvalidStoredState)?;
    sqlx::query(
        "INSERT INTO minigame_wordle_runs (player_id, secret, expires_at, next_input_at) \
         VALUES ($1, $2, clock_timestamp() + interval '10 minutes', clock_timestamp()) \
         ON CONFLICT (player_id) DO UPDATE SET secret = EXCLUDED.secret, guesses = '{}', \
             expires_at = EXCLUDED.expires_at, next_input_at = EXCLUDED.next_input_at",
    )
    .bind(player_id)
    .bind(secrets[index])
    .execute(&mut **tx)
    .await?;
    sqlx::query(
        "UPDATE minigame_budgets SET wordle_start_at = clock_timestamp() WHERE player_id = $1",
    )
    .bind(player_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::marks;

    #[test]
    fn duplicate_letters_are_counted_as_a_multiset() {
        assert_eq!(marks("crane", "crane"), "GGGGG");
        assert_eq!(marks("abbey", "bobby"), "Y-G-G");
        assert_eq!(marks("crane", "eerie"), "--Y-G");
    }
}
