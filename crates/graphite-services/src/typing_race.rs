//! Typing Race Solo (Spec §93.14): copy a prompt exactly before its deadline.
//!
//! PROPOSED: prompts are LOCAL_GENERATED from the bundled lexicons (random common English words or
//! Vietnamese two-syllable words), not curated passages, so no record placement exists. Length is
//! counted in NFC scalar values rather than graphemes. The shown prompt carries an invisible
//! zero-width space after every fourth character as defence in depth against copy-paste; the
//! canonical answer is the visible text and the validator never strips those characters. Only NFC
//! normalization and outer-whitespace trimming are allowed. One submission closes the run (a wrong
//! one fails it). Rewards are flat per class: no WPM scaling, no hold or ban (Anti-cheat is not
//! built). Co-op relay, Room race and other languages are not implemented.

use graphite_content::words::{common_english_words, vietnamese_words};
use graphite_core::{DomainRng, OperationId, RootSeed};
use graphite_progression::lock_account_xp_settlement_context;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{Postgres, Row, Transaction};
use thiserror::Error;
use unicode_normalization::UnicodeNormalization;
use uuid::Uuid;

use crate::minigame_envelope::{
    EnvelopeError, MinigameRewardV1, SoloGame, pay_minigame_reward, solo_game_live, solo_start_wait,
};
use crate::minigame_records::record_game;
use crate::request_operation::{
    RequestOperationError, RequestResolution, finalize_request_operation, lock_request_operation,
};

const ZERO_WIDTH_SPACE: char = '\u{200B}';

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum TypingClass {
    Sprint,
    Standard,
    Endurance,
}

impl TypingClass {
    pub(crate) const fn code(self) -> i16 {
        match self {
            Self::Sprint => 0,
            Self::Standard => 1,
            Self::Endurance => 2,
        }
    }

    /// (minimum length, maximum length, deadline seconds, base Money).
    pub(crate) const fn profile(self) -> (usize, usize, i32, i64) {
        match self {
            Self::Sprint => (35, 60, 45, 500),
            Self::Standard => (90, 140, 90, 950),
            Self::Endurance => (180, 260, 180, 1_400),
        }
    }

    pub(crate) fn from_code(code: i16) -> Option<Self> {
        match code {
            0 => Some(Self::Sprint),
            1 => Some(Self::Standard),
            2 => Some(Self::Endurance),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TypingLanguage {
    English,
    Vietnamese,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TypingInput {
    Start(TypingLanguage, TypingClass),
    Submit(String),
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum TypingStatus {
    Active,
    Solved,
    Failed,
    Expired,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct TypingReceiptV1 {
    pub operation_id: Uuid,
    pub player_id: Uuid,
    pub status: TypingStatus,
    /// The prompt to display, with its copy-poison characters, only when a run starts.
    pub prompt: Option<String>,
    pub seconds: i32,
    pub reward: Option<MinigameRewardV1>,
    /// Words of five characters per minute, and the best so far in this language and class.
    #[serde(default)]
    pub wpm: Option<(i64, i64)>,
}

#[derive(Debug, Error)]
pub enum TypingError {
    #[error("your account does not exist")]
    PlayerNotFound,
    #[error("you have no Typing Race running; start one first")]
    NoRun,
    #[error("a Typing Race is already running")]
    RunOpen,
    #[error("finish your other game first")]
    OtherGameLive,
    #[error("the next rewarded Typing Race opens in {0} seconds")]
    Cooldown(i64),
    #[error("invalid stored Typing Race state")]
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

/// Builds a prompt of `min..=max` characters from random lexicon entries.
pub(crate) fn generate_prompt(
    rng: &mut DomainRng,
    language: TypingLanguage,
    min: usize,
    max: usize,
) -> Option<String> {
    let pool: Vec<&str> = match language {
        TypingLanguage::English => common_english_words().to_vec(),
        TypingLanguage::Vietnamese => vietnamese_words().to_vec(),
    };
    let count = u64::try_from(pool.len()).ok().filter(|count| *count > 0)?;
    for _ in 0..200 {
        let mut text = String::new();
        for _ in 0..200 {
            let word = pool[usize::try_from(rng.sample_uniform_below(count).ok()?).ok()?];
            let extra = word.chars().count() + usize::from(!text.is_empty());
            if text.chars().count() + extra > max {
                continue;
            }
            if !text.is_empty() {
                text.push(' ');
            }
            text.push_str(word);
            if text.chars().count() >= min {
                break;
            }
        }
        let text: String = text.nfc().collect();
        if (min..=max).contains(&text.chars().count()) {
            return Some(text);
        }
    }
    None
}

/// The visible text with a zero-width space after every fourth character.
pub(crate) fn poisoned(text: &str) -> String {
    let mut out = String::new();
    for (index, letter) in text.chars().enumerate() {
        out.push(letter);
        if index % 4 == 3 {
            out.push(ZERO_WIDTH_SPACE);
        }
    }
    out
}

pub(crate) fn matches_canonical(canonical: &str, submission: &str) -> bool {
    submission.nfc().collect::<String>().trim() == canonical
}

/// The standard measure: five characters are one word.
#[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
pub(crate) fn words_per_minute(characters: usize, seconds: f64) -> i64 {
    (characters as f64 * 12.0 / seconds.max(0.1)).round() as i64
}

pub async fn commit_typing_request_v1(
    mut tx: Transaction<'_, Postgres>,
    discord_user_id: u64,
    external_request_key: &str,
    input: TypingInput,
) -> Result<TypingReceiptV1, TypingError> {
    let actor = i64::try_from(discord_user_id).map_err(|_| TypingError::PlayerNotFound)?;
    let request = match &input {
        TypingInput::Start(language, class) => {
            format!(
                "start:{}:{}",
                matches!(language, TypingLanguage::English),
                class.code()
            )
        }
        TypingInput::Submit(text) => format!("submit:{text}"),
    };
    let hash = blake3::hash(format!("graphite.operation.typing.v1:{request}").as_bytes());
    let (operation_id, player_id) = match lock_request_operation::<TypingReceiptV1>(
        &mut tx,
        actor,
        external_request_key,
        "MINIGAME_TYPING",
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
        .map_err(|error| TypingError::Progression(error.to_string()))?;
    sqlx::query("INSERT INTO minigame_budgets (player_id) VALUES ($1) ON CONFLICT DO NOTHING")
        .bind(player_id)
        .execute(&mut *tx)
        .await?;
    let row = sqlx::query(
        "SELECT class, language, canonical, deadline <= clock_timestamp() AS expired, \
                EXTRACT(EPOCH FROM (deadline - clock_timestamp()))::DOUBLE PRECISION AS left \
           FROM minigame_typing_runs WHERE player_id = $1 FOR UPDATE",
    )
    .bind(player_id)
    .fetch_optional(&mut *tx)
    .await?;
    let mut receipt = TypingReceiptV1 {
        operation_id,
        player_id,
        status: TypingStatus::Active,
        prompt: None,
        seconds: 0,
        reward: None,
        wpm: None,
    };
    let expired = match &row {
        Some(row) => row.try_get::<bool, _>("expired")?,
        None => false,
    };
    match (input, row) {
        (TypingInput::Start(..), Some(_)) if !expired => return Err(TypingError::RunOpen),
        (TypingInput::Start(language, class), _) => {
            if solo_game_live(&mut tx, player_id).await? {
                return Err(TypingError::OtherGameLive);
            }
            let wait = solo_start_wait(&mut tx, player_id, SoloGame::Typing).await?;
            if wait > 0 {
                return Err(TypingError::Cooldown(wait));
            }
            let root: Vec<u8> = sqlx::query_scalar("SELECT rng_root FROM operations WHERE id = $1")
                .bind(operation_id)
                .fetch_one(&mut *tx)
                .await?;
            let root = RootSeed::from_bytes(
                root.try_into()
                    .map_err(|_| TypingError::InvalidStoredState)?,
            );
            let (min, max, seconds, _) = class.profile();
            let mut rng = DomainRng::derive(
                root,
                OperationId::from_uuid(operation_id),
                "minigame.typing.v1",
            );
            let text = generate_prompt(&mut rng, language, min, max)
                .ok_or(TypingError::InvalidStoredState)?;
            sqlx::query(
                "INSERT INTO minigame_typing_runs (player_id, class, canonical, deadline, language) \
                 VALUES ($1, $2, $3, clock_timestamp() + $4 * interval '1 second', $5) \
                 ON CONFLICT (player_id) DO UPDATE SET class = EXCLUDED.class, \
                     canonical = EXCLUDED.canonical, deadline = EXCLUDED.deadline, \
                     language = EXCLUDED.language",
            )
            .bind(player_id)
            .bind(class.code())
            .bind(&text)
            .bind(seconds)
            .bind(if language == TypingLanguage::English {
                "EN"
            } else {
                "VI"
            })
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "UPDATE minigame_budgets SET typing_start_at = clock_timestamp() \
                  WHERE player_id = $1",
            )
            .bind(player_id)
            .execute(&mut *tx)
            .await?;
            receipt.prompt = Some(poisoned(&text));
            receipt.seconds = seconds;
        }
        (TypingInput::Submit(_), None) => return Err(TypingError::NoRun),
        (TypingInput::Submit(_), Some(_)) if expired => {
            receipt.status = TypingStatus::Expired;
            close(&mut tx, player_id).await?;
        }
        (TypingInput::Submit(text), Some(row)) => {
            let canonical: String = row.try_get("canonical")?;
            let class = TypingClass::from_code(row.try_get("class")?)
                .ok_or(TypingError::InvalidStoredState)?;
            let exact = matches_canonical(&canonical, &text);
            let speed = exact.then(|| {
                let seconds = f64::from(class.profile().2) - row.get::<f64, _>("left");
                words_per_minute(canonical.chars().count(), seconds)
            });
            let game = format!(
                "typing.{}.{}",
                row.try_get::<String, _>("language")?.to_lowercase(),
                class.code()
            );
            let best = record_game(&mut tx, player_id, &game, exact, speed).await?;
            receipt.wpm = speed.zip(best);
            if exact {
                receipt.status = TypingStatus::Solved;
                receipt.reward = Some(
                    pay_minigame_reward(
                        &mut tx,
                        operation_id,
                        player_id,
                        context.wallet,
                        class.profile().3,
                        json!({"game": "TYPING", "class": class.code()}),
                    )
                    .await?,
                );
            } else {
                receipt.status = TypingStatus::Failed;
            }
            close(&mut tx, player_id).await?;
        }
    }
    finalize_request_operation(
        &mut tx,
        operation_id,
        player_id,
        "minigame.typing",
        &serde_json::to_value(&receipt)?,
    )
    .await?;
    tx.commit().await?;
    Ok(receipt)
}

async fn close(tx: &mut Transaction<'_, Postgres>, player_id: Uuid) -> Result<(), TypingError> {
    sqlx::query("DELETE FROM minigame_typing_runs WHERE player_id = $1")
        .bind(player_id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        TypingClass, TypingLanguage, ZERO_WIDTH_SPACE, generate_prompt, matches_canonical, poisoned,
    };
    use graphite_core::{DomainRng, OperationId, RootSeed};

    #[test]
    fn prompts_fit_their_class_in_both_languages() {
        for class in [
            TypingClass::Sprint,
            TypingClass::Standard,
            TypingClass::Endurance,
        ] {
            let (min, max, _, _) = class.profile();
            for language in [TypingLanguage::English, TypingLanguage::Vietnamese] {
                let mut rng =
                    DomainRng::derive(RootSeed::generate(), OperationId::new(), "test.typing");
                let text = generate_prompt(&mut rng, language, min, max).unwrap();
                assert!((min..=max).contains(&text.chars().count()), "{text}");
            }
        }
    }

    #[test]
    fn copy_poison_never_validates() {
        let text = "the quick brown fox";
        let shown = poisoned(text);
        assert!(shown.contains(ZERO_WIDTH_SPACE));
        assert!(!matches_canonical(text, &shown));
        assert!(matches_canonical(text, "  the quick brown fox \n"));
        assert!(!matches_canonical(text, "The quick brown fox"));
        assert!(!matches_canonical(text, "the  quick brown fox"));
    }
}
