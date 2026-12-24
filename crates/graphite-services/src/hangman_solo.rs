//! Hangman Solo (Spec §93.13): English, six mistakes.
//!
//! PROPOSED: a category is drawn first and then one of its secrets, so a long category is not more
//! likely. Difficulty of a categorised secret follows its number of different letters (Easy 8+,
//! Normal 6-7, Hard up to 5); common words go by length (Easy 9-12, Normal 6-8, Hard 4-5). An
//! abandoned board is closed by the next Hangman input.

use graphite_content::hangman::hangman_secrets;
use graphite_content::words::common_english_words;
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

pub(crate) const MAX_MISTAKES: usize = 6;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HangmanDifficulty {
    Easy,
    Normal,
    Hard,
}

impl HangmanDifficulty {
    const fn code(self) -> i16 {
        match self {
            Self::Easy => 0,
            Self::Normal => 1,
            Self::Hard => 2,
        }
    }

    const fn lengths(self) -> std::ops::RangeInclusive<usize> {
        match self {
            Self::Easy => 9..=12,
            Self::Normal => 6..=8,
            Self::Hard => 4..=5,
        }
    }

    fn fits(self, secret: &str) -> bool {
        let letters: std::collections::HashSet<char> =
            secret.chars().filter(char::is_ascii_lowercase).collect();
        match self {
            Self::Easy => letters.len() >= 8,
            Self::Normal => (6..=7).contains(&letters.len()),
            Self::Hard => letters.len() <= 5,
        }
    }
}

const COMMON_WORDS: &str = "Common words";

/// Draws `(category, secret)`; `below` returns a uniform number under its argument.
pub(crate) fn pick_secret(
    difficulty: HangmanDifficulty,
    mut below: impl FnMut(usize) -> Option<usize>,
) -> Option<(&'static str, &'static str)> {
    let mut pools: Vec<(&str, Vec<&str>)> = vec![(
        COMMON_WORDS,
        common_english_words()
            .iter()
            .copied()
            .filter(|word| difficulty.lengths().contains(&word.len()))
            .filter(|word| !retired_named("hangman", word))
            .collect(),
    )];
    for secret in hangman_secrets()
        .iter()
        .filter(|secret| difficulty.fits(secret.text) && !retired_named("hangman", secret.text))
    {
        match pools.last_mut() {
            Some((category, pool)) if *category == secret.category => pool.push(secret.text),
            _ => pools.push((secret.category, vec![secret.text])),
        }
    }
    let (category, pool) = pools.get(below(pools.len())?)?;
    Some((category, pool.get(below(pool.len())?)?))
}

/// Lowercase letters with single spaces, so that case and punctuation do not matter.
pub(crate) fn plain(answer: &str) -> String {
    let letters: String = answer
        .to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric() || c.is_whitespace())
        .collect();
    letters.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum HangmanInput {
    Start(HangmanDifficulty),
    Letter(char),
    Answer(String),
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum HangmanStatus {
    Active,
    Solved,
    Failed,
    Expired,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct HangmanReceiptV1 {
    pub operation_id: Uuid,
    pub player_id: Uuid,
    pub status: HangmanStatus,
    /// The secret with unrevealed letters as `_`.
    pub shown: String,
    #[serde(default)]
    pub category: String,
    pub letters: String,
    pub mistakes: usize,
    /// Revealed only once the board is lost.
    pub secret: Option<String>,
    pub reward: Option<MinigameRewardV1>,
}

#[derive(Debug, Error)]
pub enum HangmanError {
    #[error("your account does not exist")]
    PlayerNotFound,
    #[error("you have no Hangman board; start one first")]
    NoBoard,
    #[error("a board is already open")]
    BoardOpen,
    #[error("finish your other game first")]
    OtherGameLive,
    #[error("the next rewarded board opens in {0} seconds")]
    Cooldown(i64),
    #[error("too fast; wait a moment")]
    TooFast,
    #[error("you already tried that (no mistake added)")]
    Repeated,
    #[error("today's Daily Hangman is already finished; come back tomorrow")]
    DailyDone,
    #[error("invalid stored Hangman state")]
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

/// Base Money of a solve: the difficulty anchor times mistake quality, to the nearest 50.
fn solve_money(difficulty: i16, mistakes: usize) -> i64 {
    let anchor = [650_i64, 850, 1_100][usize::from(difficulty.clamp(0, 2).unsigned_abs())];
    let percent = match mistakes {
        0..=1 => 115,
        2..=3 => 100,
        _ => 85,
    };
    (anchor * percent + 2_500) / 5_000 * 50
}

pub(crate) fn shown(secret: &str, letters: &str) -> String {
    secret
        .chars()
        .map(|letter| {
            if !letter.is_alphabetic() || letters.contains(letter) {
                letter
            } else {
                '_'
            }
        })
        .collect()
}

/// Handles one Hangman input in a single request-keyed transaction.
pub async fn commit_hangman_request_v1(
    mut tx: Transaction<'_, Postgres>,
    discord_user_id: u64,
    external_request_key: &str,
    input: HangmanInput,
) -> Result<HangmanReceiptV1, HangmanError> {
    let actor = i64::try_from(discord_user_id).map_err(|_| HangmanError::PlayerNotFound)?;
    let request = match &input {
        HangmanInput::Start(difficulty) => format!("start:{}", difficulty.code()),
        HangmanInput::Letter(letter) => format!("letter:{letter}"),
        HangmanInput::Answer(answer) => format!("answer:{answer}"),
    };
    let hash = blake3::hash(format!("graphite.operation.hangman.v1:{request}").as_bytes());
    let (operation_id, player_id) = match lock_request_operation::<HangmanReceiptV1>(
        &mut tx,
        actor,
        external_request_key,
        "MINIGAME_HANGMAN",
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
        .map_err(|error| HangmanError::Progression(error.to_string()))?;
    sqlx::query("INSERT INTO minigame_budgets (player_id) VALUES ($1) ON CONFLICT DO NOTHING")
        .bind(player_id)
        .execute(&mut *tx)
        .await?;
    let row = sqlx::query(
        "SELECT secret, category, difficulty, letters, wrong_answers, \
         expires_at <= clock_timestamp() AS expired, \
         next_input_at > clock_timestamp() AS early \
         FROM minigame_hangman_runs WHERE player_id = $1 FOR UPDATE",
    )
    .bind(player_id)
    .fetch_optional(&mut *tx)
    .await?;
    let expired = match &row {
        Some(row) => row.try_get::<bool, _>("expired")?,
        None => false,
    };
    let mut receipt = HangmanReceiptV1 {
        operation_id,
        player_id,
        status: HangmanStatus::Active,
        shown: String::new(),
        category: String::new(),
        letters: String::new(),
        mistakes: 0,
        secret: None,
        reward: None,
    };
    match (input, row) {
        (HangmanInput::Start(_), Some(_)) if !expired => return Err(HangmanError::BoardOpen),
        (HangmanInput::Start(difficulty), _) => {
            let (category, secret) = start(&mut tx, operation_id, player_id, difficulty).await?;
            category.clone_into(&mut receipt.category);
            receipt.shown = shown(secret, "");
        }
        (_, None) => return Err(HangmanError::NoBoard),
        (_, Some(row)) if expired => {
            receipt.status = HangmanStatus::Expired;
            receipt.secret = Some(row.try_get("secret")?);
            close(&mut tx, player_id).await?;
        }
        (guess, Some(row)) => {
            if row.try_get::<bool, _>("early")? {
                return Err(HangmanError::TooFast);
            }
            let secret: String = row.try_get("secret")?;
            receipt.category = row.try_get("category")?;
            let difficulty: i16 = row.try_get("difficulty")?;
            let mut letters: String = row.try_get("letters")?;
            let mut wrong: Vec<String> = row.try_get("wrong_answers")?;
            let mut solved = false;
            match guess {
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
                HangmanInput::Start(_) => return Err(HangmanError::InvalidStoredState),
            }
            receipt.mistakes = wrong.len()
                + letters
                    .chars()
                    .filter(|letter| !secret.contains(*letter))
                    .count();
            receipt.shown = if solved {
                secret.clone()
            } else {
                shown(&secret, &letters)
            };
            receipt.letters.clone_from(&letters);
            if solved || receipt.mistakes >= MAX_MISTAKES {
                record_game(&mut tx, player_id, "hangman", solved, None).await?;
            }
            if solved {
                receipt.status = HangmanStatus::Solved;
                receipt.reward = Some(
                    pay_minigame_reward(
                        &mut tx,
                        operation_id,
                        player_id,
                        context.wallet,
                        solve_money(difficulty, receipt.mistakes),
                        json!({"game": "HANGMAN", "mistakes": receipt.mistakes}),
                    )
                    .await?,
                );
                close(&mut tx, player_id).await?;
            } else if receipt.mistakes >= MAX_MISTAKES {
                receipt.status = HangmanStatus::Failed;
                receipt.secret = Some(secret);
                close(&mut tx, player_id).await?;
            } else {
                // The 5 min expiry is a hard limit from the start, so guesses do not extend it.
                sqlx::query(
                    "UPDATE minigame_hangman_runs SET letters = $2, wrong_answers = $3, \
         next_input_at = clock_timestamp() + interval '750 milliseconds' \
         WHERE player_id = $1",
                )
                .bind(player_id)
                .bind(&letters)
                .bind(&wrong)
                .execute(&mut *tx)
                .await?;
            }
        }
    }
    finalize_request_operation(
        &mut tx,
        operation_id,
        player_id,
        "minigame.hangman",
        &serde_json::to_value(&receipt)?,
    )
    .await?;
    tx.commit().await?;
    Ok(receipt)
}

async fn close(tx: &mut Transaction<'_, Postgres>, player_id: Uuid) -> Result<(), HangmanError> {
    sqlx::query("DELETE FROM minigame_hangman_runs WHERE player_id = $1")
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
    difficulty: HangmanDifficulty,
) -> Result<(&'static str, &'static str), HangmanError> {
    if solo_game_live(tx, player_id).await? {
        return Err(HangmanError::OtherGameLive);
    }
    let wait = solo_start_wait(tx, player_id, SoloGame::Hangman).await?;
    if wait > 0 {
        return Err(HangmanError::Cooldown(wait));
    }
    let root: Vec<u8> = sqlx::query_scalar("SELECT rng_root FROM operations WHERE id = $1")
        .bind(operation_id)
        .fetch_one(&mut **tx)
        .await?;
    let root = RootSeed::from_bytes(
        root.try_into()
            .map_err(|_| HangmanError::InvalidStoredState)?,
    );
    let mut rng = DomainRng::derive(
        root,
        OperationId::from_uuid(operation_id),
        "minigame.hangman.v2",
    );
    let (category, secret) = pick_secret(difficulty, |bound| {
        let index = rng.sample_uniform_below(u64::try_from(bound).ok()?).ok()?;
        usize::try_from(index).ok()
    })
    .ok_or(HangmanError::InvalidStoredState)?;
    sqlx::query(
        "INSERT INTO minigame_hangman_runs \
         (player_id, secret, difficulty, category, expires_at, next_input_at) \
         VALUES ($1, $2, $3, $4, clock_timestamp() + interval '5 minutes', clock_timestamp()) \
         ON CONFLICT (player_id) DO UPDATE SET secret = EXCLUDED.secret, letters = '', \
         category = EXCLUDED.category, \
         wrong_answers = '{}', difficulty = EXCLUDED.difficulty, \
         expires_at = EXCLUDED.expires_at, next_input_at = EXCLUDED.next_input_at",
    )
    .bind(player_id)
    .bind(secret)
    .bind(difficulty.code())
    .bind(category)
    .execute(&mut **tx)
    .await?;
    sqlx::query(
        "UPDATE minigame_budgets SET hangman_start_at = clock_timestamp() WHERE player_id = $1",
    )
    .bind(player_id)
    .execute(&mut **tx)
    .await?;
    Ok((category, secret))
}

#[cfg(test)]
mod tests {
    use super::{HangmanDifficulty, pick_secret, plain, shown, solve_money};

    #[test]
    fn every_difficulty_draws_from_many_categories() {
        for difficulty in [
            HangmanDifficulty::Easy,
            HangmanDifficulty::Normal,
            HangmanDifficulty::Hard,
        ] {
            let categories: std::collections::HashSet<&str> = (0..64)
                .filter_map(|pool| {
                    let mut draws = [pool, 0].into_iter();
                    pick_secret(difficulty, |bound| draws.next().map(|n| n % bound))
                })
                .map(|(category, _)| category)
                .collect();
            assert!(categories.len() >= 8, "{difficulty:?}: {categories:?}");
        }
    }

    #[test]
    fn phrases_show_their_spaces_and_accept_any_punctuation() {
        assert_eq!(shown("don't stop", "o"), "_o_'_ __o_");
        assert_eq!(plain("  Don’t   STOP! "), plain("don't stop"));
    }

    #[test]
    fn money_follows_difficulty_and_mistake_quality() {
        assert_eq!([0, 2, 4].map(|m| solve_money(0, m)), [750, 650, 550]);
        assert_eq!([0, 2, 4].map(|m| solve_money(1, m)), [1_000, 850, 700]);
        assert_eq!([0, 2, 4].map(|m| solve_money(2, m)), [1_250, 1_100, 950]);
    }

    #[test]
    fn one_letter_reveals_every_occurrence() {
        assert_eq!(shown("banana", "a"), "_a_a_a");
    }
}
