//! Guessr Solo (Spec §93.15): one-round "name the flag", rewarded on the shared Minigame envelope.
//!
//! PROPOSED: only the Flag family exists (pack data is Wikidata country flags). A round has a single
//! guess, so a wrong answer ends it with no reward and flags cannot be brute-forced by retrying.
//! Reward base is the difficulty anchor (Easy 600, Normal 900, Hard 1,200, Expert 1,500) reduced by
//! 15% of the base per reveal down to a 40% floor, rounded to the nearest 50. The spec's score-band
//! factor has no meaning for an exact-match answer, so a correct answer uses factor 1.00. Daily
//! Guessr, Streak and the multiplayer modes are not implemented.

use graphite_content::packs::{PackItem, guessr_items};
use graphite_core::{DomainRng, OperationId, RootSeed};
use graphite_progression::lock_account_xp_settlement_context;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{Postgres, Row, Transaction};
use thiserror::Error;
use uuid::Uuid;

use crate::content_retirement::retired;
use crate::minigame_envelope::{
    EnvelopeError, MinigameRewardV1, SoloGame, pay_minigame_reward, solo_game_live, solo_start_wait,
};
use crate::request_operation::{
    RequestOperationError, RequestResolution, finalize_request_operation, lock_request_operation,
};

const MAX_REVEALS: i16 = 4;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GuessrLanguage {
    English,
    Vietnamese,
}

impl GuessrLanguage {
    pub(crate) const fn code(self) -> &'static str {
        match self {
            Self::English => "en",
            Self::Vietnamese => "vi",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GuessrDifficulty {
    Easy,
    Normal,
    Hard,
    Expert,
}

impl GuessrDifficulty {
    pub(crate) const fn code(self) -> &'static str {
        match self {
            Self::Easy => "EASY",
            Self::Normal => "NORMAL",
            Self::Hard => "HARD",
            Self::Expert => "EXPERT",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum GuessrInput {
    Start(GuessrLanguage, GuessrDifficulty),
    Reveal,
    Answer(String),
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum GuessrStatus {
    Active,
    Correct,
    Wrong,
    Expired,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct GuessrReceiptV1 {
    pub operation_id: Uuid,
    pub player_id: Uuid,
    pub status: GuessrStatus,
    pub prompt: String,
    pub hint: String,
    pub reveals: i16,
    pub seconds: i64,
    pub answer: Option<String>,
    pub reward: Option<MinigameRewardV1>,
}

#[derive(Debug, Error)]
pub enum GuessrError {
    #[error("your account does not exist")]
    PlayerNotFound,
    #[error("you have no Guessr round; start one first")]
    NoRound,
    #[error("a round is already open")]
    RoundOpen,
    #[error("finish your other game first")]
    OtherGameLive,
    #[error("the next rewarded round opens in {0} seconds")]
    Cooldown(i64),
    #[error("too fast; wait a moment")]
    TooFast,
    #[error("no more reveals")]
    NoMoreReveals,
    #[error("the content pack has no flag for that choice")]
    EmptyPool,
    #[error("invalid stored Guessr state")]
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

const SECONDS: i64 = 60;

fn anchor(difficulty: &str) -> i64 {
    match difficulty {
        "EASY" => 600,
        "NORMAL" => 900,
        "HARD" => 1_200,
        _ => 1_500,
    }
}

/// Base Money of a correct answer after reveals, to the nearest 50.
fn reward_base(difficulty: &str, reveals: i16) -> i64 {
    let percent = (100 - 15 * i64::from(reveals)).max(40);
    (anchor(difficulty) * percent + 2_500) / 5_000 * 50
}

/// The hint grows with each reveal: first the letter pattern, then leading letters.
fn hint(answer: &str, reveals: i16) -> String {
    if reveals == 0 {
        return String::new();
    }
    let lead = usize::try_from(reveals - 1).unwrap_or(0);
    let mut letters = 0;
    answer
        .chars()
        .map(|ch| {
            if ch.is_whitespace() || !ch.is_alphanumeric() {
                ch
            } else {
                letters += 1;
                if letters <= lead { ch } else { '_' }
            }
        })
        .collect()
}

fn find_item(id: &str) -> Option<&'static PackItem> {
    guessr_items().iter().find(|item| item.id == id)
}

/// Handles one Guessr Solo input in a single request-keyed transaction.
pub async fn commit_guessr_request_v1(
    mut tx: Transaction<'_, Postgres>,
    discord_user_id: u64,
    external_request_key: &str,
    input: GuessrInput,
) -> Result<GuessrReceiptV1, GuessrError> {
    let actor = i64::try_from(discord_user_id).map_err(|_| GuessrError::PlayerNotFound)?;
    let request = match &input {
        GuessrInput::Start(language, difficulty) => {
            format!("start:{}:{}", language.code(), difficulty.code())
        }
        GuessrInput::Reveal => "reveal".to_owned(),
        GuessrInput::Answer(answer) => format!("answer:{answer}"),
    };
    let hash = blake3::hash(format!("graphite.operation.guessr.v1:{request}").as_bytes());
    let (operation_id, player_id) = match lock_request_operation::<GuessrReceiptV1>(
        &mut tx,
        actor,
        external_request_key,
        "MINIGAME_GUESSR",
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
        .map_err(|error| GuessrError::Progression(error.to_string()))?;
    sqlx::query("INSERT INTO minigame_budgets (player_id) VALUES ($1) ON CONFLICT DO NOTHING")
        .bind(player_id)
        .execute(&mut *tx)
        .await?;
    let row = sqlx::query(
        "SELECT item_id, reveals, expires_at <= clock_timestamp() AS expired, \
         next_input_at > clock_timestamp() AS early \
         FROM minigame_guessr_runs WHERE player_id = $1 FOR UPDATE",
    )
    .bind(player_id)
    .fetch_optional(&mut *tx)
    .await?;
    let expired = match &row {
        Some(row) => row.try_get::<bool, _>("expired")?,
        None => false,
    };
    let mut receipt = GuessrReceiptV1 {
        operation_id,
        player_id,
        status: GuessrStatus::Active,
        prompt: String::new(),
        hint: String::new(),
        reveals: 0,
        seconds: SECONDS,
        answer: None,
        reward: None,
    };
    match (input, row) {
        (GuessrInput::Start(..), Some(_)) if !expired => return Err(GuessrError::RoundOpen),
        (GuessrInput::Start(language, difficulty), _) => {
            let item = start(&mut tx, operation_id, player_id, language, difficulty).await?;
            receipt.prompt.clone_from(&item.prompt);
        }
        (_, None) => return Err(GuessrError::NoRound),
        (_, Some(row)) if expired => {
            let item = find_item(&row.try_get::<String, _>("item_id")?)
                .ok_or(GuessrError::InvalidStoredState)?;
            receipt.status = GuessrStatus::Expired;
            receipt.prompt.clone_from(&item.prompt);
            receipt.answer = Some(item.answer.clone());
            close(&mut tx, player_id).await?;
        }
        (input, Some(row)) => {
            if row.try_get::<bool, _>("early")? {
                return Err(GuessrError::TooFast);
            }
            let item = find_item(&row.try_get::<String, _>("item_id")?)
                .ok_or(GuessrError::InvalidStoredState)?;
            let mut reveals: i16 = row.try_get("reveals")?;
            receipt.prompt.clone_from(&item.prompt);
            match input {
                GuessrInput::Reveal => {
                    if reveals >= MAX_REVEALS {
                        return Err(GuessrError::NoMoreReveals);
                    }
                    reveals += 1;
                    sqlx::query(
                        "UPDATE minigame_guessr_runs SET reveals = $2, \
                         next_input_at = clock_timestamp() + interval '750 milliseconds' \
                         WHERE player_id = $1",
                    )
                    .bind(player_id)
                    .bind(reveals)
                    .execute(&mut *tx)
                    .await?;
                }
                GuessrInput::Answer(text) => {
                    receipt.answer = Some(item.answer.clone());
                    if item.accepts(&text) {
                        receipt.status = GuessrStatus::Correct;
                        receipt.reward = Some(
                            pay_minigame_reward(
                                &mut tx,
                                operation_id,
                                player_id,
                                context.wallet,
                                reward_base(&item.difficulty, reveals),
                                json!({"game": "GUESSR", "reveals": reveals}),
                            )
                            .await?,
                        );
                    } else {
                        receipt.status = GuessrStatus::Wrong;
                    }
                    close(&mut tx, player_id).await?;
                }
                GuessrInput::Start(..) => return Err(GuessrError::InvalidStoredState),
            }
            receipt.reveals = reveals;
            if receipt.status == GuessrStatus::Active {
                receipt.hint = hint(&item.answer, reveals);
            }
        }
    }
    finalize_request_operation(
        &mut tx,
        operation_id,
        player_id,
        "minigame.guessr",
        &serde_json::to_value(&receipt)?,
    )
    .await?;
    tx.commit().await?;
    Ok(receipt)
}

async fn close(tx: &mut Transaction<'_, Postgres>, player_id: Uuid) -> Result<(), GuessrError> {
    sqlx::query("DELETE FROM minigame_guessr_runs WHERE player_id = $1")
        .bind(player_id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Commits a new round together with its start cooldown.
async fn start(
    tx: &mut Transaction<'_, Postgres>,
    operation_id: Uuid,
    player_id: Uuid,
    language: GuessrLanguage,
    difficulty: GuessrDifficulty,
) -> Result<&'static PackItem, GuessrError> {
    if solo_game_live(tx, player_id).await? {
        return Err(GuessrError::OtherGameLive);
    }
    let wait = solo_start_wait(tx, player_id, SoloGame::Guessr).await?;
    if wait > 0 {
        return Err(GuessrError::Cooldown(wait));
    }
    let root: Vec<u8> = sqlx::query_scalar("SELECT rng_root FROM operations WHERE id = $1")
        .bind(operation_id)
        .fetch_one(&mut **tx)
        .await?;
    let root = RootSeed::from_bytes(
        root.try_into()
            .map_err(|_| GuessrError::InvalidStoredState)?,
    );
    let pool: Vec<&'static PackItem> = guessr_items()
        .iter()
        .filter(|item| item.lang == language.code() && item.difficulty == difficulty.code())
        .filter(|item| !retired(&item.id))
        .collect();
    if pool.is_empty() {
        return Err(GuessrError::EmptyPool);
    }
    let index = DomainRng::derive(
        root,
        OperationId::from_uuid(operation_id),
        "minigame.guessr.v1",
    )
    .sample_uniform_below(u64::try_from(pool.len()).map_err(|_| GuessrError::InvalidStoredState)?)
    .ok()
    .and_then(|index| usize::try_from(index).ok())
    .ok_or(GuessrError::InvalidStoredState)?;
    let item = pool[index];
    sqlx::query(
        "INSERT INTO minigame_guessr_runs (player_id, item_id, expires_at, next_input_at) \
         VALUES ($1, $2, clock_timestamp() + interval '60 seconds', clock_timestamp()) \
         ON CONFLICT (player_id) DO UPDATE SET item_id = EXCLUDED.item_id, reveals = 0, \
         expires_at = EXCLUDED.expires_at, next_input_at = EXCLUDED.next_input_at",
    )
    .bind(player_id)
    .bind(&item.id)
    .execute(&mut **tx)
    .await?;
    sqlx::query(
        "UPDATE minigame_budgets SET guessr_start_at = clock_timestamp() WHERE player_id = $1",
    )
    .bind(player_id)
    .execute(&mut **tx)
    .await?;
    Ok(item)
}

#[cfg(test)]
mod tests {
    use super::{hint, reward_base};

    #[test]
    fn reveals_reduce_the_base_by_fifteen_percent_down_to_forty() {
        assert_eq!(
            [0, 1, 2, 3, 4].map(|reveals| reward_base("NORMAL", reveals)),
            [900, 750, 650, 500, 350]
        );
        assert_eq!(reward_base("EASY", 0), 600);
        assert_eq!(reward_base("EXPERT", 4), 600);
        assert_eq!(reward_base("EXPERT", 9), 600, "floor is 40%");
    }

    #[test]
    fn hints_show_the_pattern_then_leading_letters() {
        assert_eq!(hint("Bờ Biển Ngà", 0), "");
        assert_eq!(hint("Bờ Biển Ngà", 1), "__ ____ ___");
        assert_eq!(hint("Bờ Biển Ngà", 3), "Bờ ____ ___");
        assert_eq!(hint("Kenya", 4), "Ken__");
    }
}
