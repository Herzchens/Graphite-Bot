//! Wordle-style Solo (Spec §93.12): English, five letters, six guesses.
//!
//! PROPOSED: secrets are drawn uniformly from the curated solutions; an abandoned board is closed by
//! the next Wordle input. Hard Mode pays the same.

use graphite_content::words::{is_english_word, wordle_solutions};
use graphite_core::{DomainRng, OperationId, RootSeed};
use graphite_progression::lock_account_xp_settlement_context;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{Postgres, Row, Transaction};
use thiserror::Error;
use uuid::Uuid;

use crate::content_retirement::retired_named;
use crate::minigame_envelope::{
    EnvelopeError, MinigameRewardV1, SoloGame, pay_minigame_reward, solo_game_live, solo_start_wait,
};
use crate::minigame_records::record_game;
use crate::request_operation::{
    RequestOperationError, RequestResolution, finalize_request_operation, lock_request_operation,
};

const SOLVE_MONEY: [i64; 6] = [1_800, 1_500, 1_200, 1_000, 850, 700];

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WordleInput {
    Start { hard: bool },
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
    #[error("finish your other game first")]
    OtherGameLive,
    #[error("the next rewarded board opens in {0} seconds")]
    Cooldown(i64),
    #[error("too fast; wait a moment")]
    TooFast,
    #[error("that is not a five-letter word I know (no guess used)")]
    UnknownWord,
    #[error("Hard Mode: letter {0} must stay {1} (no guess used)")]
    HardPlace(usize, char),
    #[error("Hard Mode: your guess must contain {0} (no guess used)")]
    HardLetter(char),
    #[error("you already tried that (no guess used)")]
    Repeated,
    #[error("today's Daily Wordle is already finished; come back tomorrow")]
    DailyDone,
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
pub(crate) fn marks(secret: &str, guess: &str) -> String {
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

/// The solution words not retired by an operator.
pub(crate) fn wordle_solutions_in_use() -> Vec<&'static str> {
    wordle_solutions()
        .iter()
        .copied()
        .filter(|word| !retired_named("wordle", word))
        .collect()
}

/// Hard Mode: every revealed letter must be used again, and a placed one in its place.
pub(crate) fn check_hard(secret: &str, guesses: &[String], guess: &str) -> Result<(), WordleError> {
    let count = |word: &str, letter: char| word.chars().filter(|other| *other == letter).count();
    for earlier in guesses {
        let marks = marks(secret, earlier);
        let revealed: Vec<(char, char)> = earlier.chars().zip(marks.chars()).collect();
        for (index, (letter, mark)) in revealed.iter().enumerate() {
            if *mark == 'G' && guess.chars().nth(index) != Some(*letter) {
                return Err(WordleError::HardPlace(
                    index + 1,
                    letter.to_ascii_uppercase(),
                ));
            }
        }
        for (letter, _) in revealed.iter().filter(|(_, mark)| *mark != '-') {
            let known = revealed
                .iter()
                .filter(|(other, mark)| other == letter && *mark != '-')
                .count();
            if count(guess, *letter) < known {
                return Err(WordleError::HardLetter(letter.to_ascii_uppercase()));
            }
        }
    }
    Ok(())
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
        WordleInput::Start { hard: false } => "start".to_owned(),
        WordleInput::Start { hard: true } => "start:hard".to_owned(),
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
        "SELECT secret, guesses, hard, expires_at <= clock_timestamp() AS expired, \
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
        (WordleInput::Start { .. }, Some(_)) if !expired => return Err(WordleError::BoardOpen),
        (WordleInput::Start { hard }, _) => start(&mut tx, operation_id, player_id, hard).await?,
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
            if row.try_get("hard")? {
                check_hard(&secret, &guesses, &guess)?;
            }
            guesses.push(guess.clone());
            receipt.board = guesses
                .iter()
                .map(|word| (word.clone(), marks(&secret, word)))
                .collect();
            if guess == secret || guesses.len() == SOLVE_MONEY.len() {
                record_game(&mut tx, player_id, "wordle", guess == secret, None).await?;
            }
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
    hard: bool,
) -> Result<(), WordleError> {
    if solo_game_live(tx, player_id).await? {
        return Err(WordleError::OtherGameLive);
    }
    let wait = solo_start_wait(tx, player_id, SoloGame::Wordle).await?;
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
    let secrets = wordle_solutions_in_use();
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
        "INSERT INTO minigame_wordle_runs (player_id, secret, hard, expires_at, next_input_at) \
         VALUES ($1, $2, $3, clock_timestamp() + interval '10 minutes', clock_timestamp()) \
         ON CONFLICT (player_id) DO UPDATE SET secret = EXCLUDED.secret, guesses = '{}', hard = EXCLUDED.hard, \
             expires_at = EXCLUDED.expires_at, next_input_at = EXCLUDED.next_input_at",
    )
    .bind(player_id)
    .bind(secrets[index])
    .bind(hard)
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
    use super::{WordleError, check_hard, marks};

    #[test]
    fn hard_mode_keeps_placed_and_revealed_letters() {
        let tried = ["crate".to_owned()];
        // The secret "caper": c is placed; r, a and e are elsewhere.
        assert!(check_hard("caper", &tried, "caper").is_ok());
        assert!(matches!(
            check_hard("caper", &tried, "racer"),
            Err(WordleError::HardPlace(1, 'C'))
        ));
        assert!(matches!(
            check_hard("caper", &tried, "chair"),
            Err(WordleError::HardLetter('E'))
        ));
        assert!(check_hard("caper", &[], "zebra").is_ok());
    }

    #[test]
    fn duplicate_letters_are_counted_as_a_multiset() {
        assert_eq!(marks("crane", "crane"), "GGGGG");
        assert_eq!(marks("abbey", "bobby"), "Y-G-G");
        assert_eq!(marks("crane", "eerie"), "--Y-G");
    }
}
