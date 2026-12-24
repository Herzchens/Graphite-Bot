//! Trivia Solo (Spec §93.10): practice play with zero Money, AEXP and Account XP.
//!
//! PROPOSED: questions come from the embedded content packs; the player picks language,
//! difficulty and 1-20 questions; a wrong or late answer reveals the canonical answer and moves to
//! the next question. Deadlines are 45 s Easy/Normal and 60 s Hard/Expert. The 10 s start floor and
//! the one-active-solo-game rule apply. Ambient, Co-op, Room and Team Trivia are not implemented.

use graphite_content::packs::{PackItem, trivia_items};
use graphite_core::{DomainRng, OperationId, RootSeed};
use serde::{Deserialize, Serialize};
use sqlx::{Postgres, Row, Transaction};
use thiserror::Error;
use uuid::Uuid;

use crate::content_retirement::retired;
use crate::minigame_envelope::solo_game_live;
use crate::request_operation::{
    RequestOperationError, RequestResolution, finalize_request_operation, lock_request_operation,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TriviaLanguage {
    English,
    Vietnamese,
}

impl TriviaLanguage {
    pub(crate) const fn code(self) -> &'static str {
        match self {
            Self::English => "en",
            Self::Vietnamese => "vi",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TriviaDifficulty {
    Easy,
    Normal,
    Hard,
    Expert,
}

impl TriviaDifficulty {
    pub(crate) const fn code(self) -> &'static str {
        match self {
            Self::Easy => "EASY",
            Self::Normal => "NORMAL",
            Self::Hard => "HARD",
            Self::Expert => "EXPERT",
        }
    }
}

/// The topics present in the pack, such as `geography-capital`, plus their leading words.
#[must_use]
pub fn trivia_topics() -> Vec<String> {
    let mut topics = std::collections::BTreeSet::new();
    for item in trivia_items() {
        let slug = slug(&item.family);
        if let Some((category, _)) = slug.split_once('-') {
            topics.insert(category.to_owned());
        }
        topics.insert(slug);
    }
    topics.into_iter().collect()
}

fn slug(family: &str) -> String {
    family.to_ascii_lowercase().replace('_', "-")
}

/// Whether an item of `family` belongs to the chosen topic; no topic means any.
pub(crate) fn in_topic(family: &str, topic: Option<&str>) -> bool {
    topic.is_none_or(|topic| {
        let slug = slug(family);
        slug.strip_prefix(topic)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('-'))
    })
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TriviaInput {
    Start {
        language: TriviaLanguage,
        difficulty: TriviaDifficulty,
        questions: u8,
        /// One of `trivia_topics`; any topic when absent.
        topic: Option<String>,
    },
    Answer(String),
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum TriviaStatus {
    Asked,
    Finished,
    Expired,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct TriviaQuestion {
    pub prompt: String,
    pub difficulty: String,
    pub number: i16,
    pub seconds: i64,
}

/// What happened to the previous question.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct TriviaVerdict {
    pub correct: bool,
    pub answer: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct TriviaReceiptV1 {
    pub operation_id: Uuid,
    pub player_id: Uuid,
    pub status: TriviaStatus,
    pub previous: Option<TriviaVerdict>,
    pub question: Option<TriviaQuestion>,
    pub correct: i16,
    pub total: i16,
}

#[derive(Debug, Error)]
pub enum TriviaError {
    #[error("player not found")]
    PlayerNotFound,
    #[error("a Trivia run is already open; answer it with `g mg answer <text>`")]
    RunOpen,
    #[error("no open Trivia run")]
    NoRun,
    #[error("wait {0} s before starting another Trivia run")]
    TooFast(i64),
    #[error("another solo Minigame is still live")]
    OtherGameLive,
    #[error("Trivia needs 1 to 20 questions")]
    QuestionCount,
    #[error("the content pack has no questions for that choice")]
    EmptyPool,
    #[error("unknown topic; choose one of: {0}")]
    UnknownTopic(String),
    #[error("invalid stored Trivia state")]
    InvalidStoredState,
    #[error(transparent)]
    Operation(#[from] RequestOperationError),
    #[error(transparent)]
    Database(#[from] sqlx::Error),
    #[error(transparent)]
    Serialization(#[from] serde_json::Error),
}

const fn seconds_for(difficulty: &str) -> i32 {
    match difficulty.as_bytes() {
        b"HARD" | b"EXPERT" => 60,
        _ => 45,
    }
}

fn find_item(id: &str) -> Option<&'static PackItem> {
    trivia_items().iter().find(|item| item.id == id)
}

fn question_of(item: &PackItem, number: i16) -> TriviaQuestion {
    TriviaQuestion {
        prompt: item.prompt.clone(),
        difficulty: item.difficulty.clone(),
        number,
        seconds: i64::from(seconds_for(&item.difficulty)),
    }
}

/// Picks the next unused item for the run, deterministically from the operation seed.
async fn pick_item(
    tx: &mut Transaction<'_, Postgres>,
    operation_id: Uuid,
    lang: &str,
    difficulty: &str,
    used: &[String],
    topic: Option<&str>,
) -> Result<&'static PackItem, TriviaError> {
    let root: Vec<u8> = sqlx::query_scalar("SELECT rng_root FROM operations WHERE id = $1")
        .bind(operation_id)
        .fetch_one(&mut **tx)
        .await?;
    let root = RootSeed::from_bytes(
        root.try_into()
            .map_err(|_| TriviaError::InvalidStoredState)?,
    );
    let fresh = |item: &&PackItem| {
        item.lang == lang
            && !used.contains(&item.id)
            && !retired(&item.id)
            && in_topic(&item.family, topic)
    };
    let mut pool: Vec<&'static PackItem> = trivia_items()
        .iter()
        .filter(fresh)
        .filter(|item| item.difficulty == difficulty)
        .collect();
    // A narrow topic can run out of one difficulty; it stays on topic.
    if pool.is_empty() && topic.is_some() {
        pool = trivia_items().iter().filter(fresh).collect();
    }
    if pool.is_empty() {
        return Err(TriviaError::EmptyPool);
    }
    let index = DomainRng::derive(
        root,
        OperationId::from_uuid(operation_id),
        "minigame.trivia.v1",
    )
    .sample_uniform_below(u64::try_from(pool.len()).map_err(|_| TriviaError::InvalidStoredState)?)
    .ok()
    .and_then(|index| usize::try_from(index).ok())
    .ok_or(TriviaError::InvalidStoredState)?;
    Ok(pool[index])
}

/// Handles one Trivia Solo input in a single request-keyed transaction.
pub async fn commit_trivia_request_v1(
    mut tx: Transaction<'_, Postgres>,
    discord_user_id: u64,
    external_request_key: &str,
    input: TriviaInput,
) -> Result<TriviaReceiptV1, TriviaError> {
    let actor = i64::try_from(discord_user_id).map_err(|_| TriviaError::PlayerNotFound)?;
    let request = match &input {
        TriviaInput::Start {
            language,
            difficulty,
            questions,
            topic,
        } => format!(
            "start:{}:{}:{questions}{}",
            language.code(),
            difficulty.code(),
            topic
                .as_ref()
                .map_or_else(String::new, |topic| format!(":{topic}"))
        ),
        TriviaInput::Answer(answer) => format!("answer:{answer}"),
    };
    let hash = blake3::hash(format!("graphite.operation.trivia.v1:{request}").as_bytes());
    let (operation_id, player_id) = match lock_request_operation::<TriviaReceiptV1>(
        &mut tx,
        actor,
        external_request_key,
        "MINIGAME_TRIVIA",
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
    let row = sqlx::query(
        "SELECT active, lang, difficulty, topic, total, answered, correct, current_id, used, \
         deadline <= clock_timestamp() AS expired, \
         GREATEST(0, CEIL(10 - EXTRACT(EPOCH FROM (clock_timestamp() - started_at))))::BIGINT \
           AS floor_wait \
         FROM minigame_trivia_runs WHERE player_id = $1 FOR UPDATE",
    )
    .bind(player_id)
    .fetch_optional(&mut *tx)
    .await?;
    let mut receipt = TriviaReceiptV1 {
        operation_id,
        player_id,
        status: TriviaStatus::Asked,
        previous: None,
        question: None,
        correct: 0,
        total: 0,
    };
    match (input, row) {
        (
            TriviaInput::Start {
                language,
                difficulty,
                questions,
                topic,
            },
            existing,
        ) => {
            if let Some(topic) = &topic {
                let topics = trivia_topics();
                if !topics.contains(topic) {
                    return Err(TriviaError::UnknownTopic(topics.join(", ")));
                }
            }
            if !(1..=20).contains(&questions) {
                return Err(TriviaError::QuestionCount);
            }
            if let Some(row) = &existing {
                if row.try_get::<bool, _>("active")? && !row.try_get::<bool, _>("expired")? {
                    return Err(TriviaError::RunOpen);
                }
                let wait: i64 = row.try_get("floor_wait")?;
                if wait > 0 {
                    return Err(TriviaError::TooFast(wait));
                }
            }
            if solo_game_live(&mut tx, player_id).await? {
                return Err(TriviaError::OtherGameLive);
            }
            let item = pick_item(
                &mut tx,
                operation_id,
                language.code(),
                difficulty.code(),
                &[],
                topic.as_deref(),
            )
            .await?;
            sqlx::query(
                "INSERT INTO minigame_trivia_runs \
                 (player_id, active, lang, difficulty, total, current_id, used, deadline, \
                  started_at, topic) \
                 VALUES ($1, TRUE, $2, $3, $4, $5, ARRAY[$5::text], \
                         clock_timestamp() + make_interval(secs => $6), clock_timestamp(), $7) \
                 ON CONFLICT (player_id) DO UPDATE SET active = TRUE, lang = EXCLUDED.lang, \
                 difficulty = EXCLUDED.difficulty, total = EXCLUDED.total, answered = 0, \
                 correct = 0, current_id = EXCLUDED.current_id, used = EXCLUDED.used, \
                 deadline = EXCLUDED.deadline, started_at = EXCLUDED.started_at, \
                 topic = EXCLUDED.topic",
            )
            .bind(player_id)
            .bind(language.code())
            .bind(difficulty.code())
            .bind(i16::from(questions))
            .bind(&item.id)
            .bind(f64::from(seconds_for(&item.difficulty)))
            .bind(topic)
            .execute(&mut *tx)
            .await?;
            receipt.total = i16::from(questions);
            receipt.question = Some(question_of(item, 1));
        }
        (TriviaInput::Answer(_), row)
            if row
                .as_ref()
                .is_none_or(|row| !row.try_get::<bool, _>("active").unwrap_or(false)) =>
        {
            return Err(TriviaError::NoRun);
        }
        (TriviaInput::Answer(text), Some(row)) => {
            let current: String = row.try_get("current_id")?;
            let item = find_item(&current).ok_or(TriviaError::InvalidStoredState)?;
            let expired: bool = row.try_get("expired")?;
            let correct_now = !expired && item.accepts(&text);
            let total: i16 = row.try_get("total")?;
            let answered = row.try_get::<i16, _>("answered")? + 1;
            let correct = row.try_get::<i16, _>("correct")? + i16::from(correct_now);
            let used: Vec<String> = row.try_get("used")?;
            receipt.previous = Some(TriviaVerdict {
                correct: correct_now,
                answer: item.answer.clone(),
            });
            receipt.total = total;
            receipt.correct = correct;
            if expired || answered >= total {
                receipt.status = if expired {
                    TriviaStatus::Expired
                } else {
                    TriviaStatus::Finished
                };
                sqlx::query(
                    "UPDATE minigame_trivia_runs SET active = FALSE, answered = $2, correct = $3 \
                     WHERE player_id = $1",
                )
                .bind(player_id)
                .bind(answered)
                .bind(correct)
                .execute(&mut *tx)
                .await?;
            } else {
                let lang: String = row.try_get("lang")?;
                let difficulty: String = row.try_get("difficulty")?;
                let topic: Option<String> = row.try_get("topic")?;
                let next = pick_item(
                    &mut tx,
                    operation_id,
                    &lang,
                    &difficulty,
                    &used,
                    topic.as_deref(),
                )
                .await?;
                sqlx::query(
                    "UPDATE minigame_trivia_runs SET answered = $2, correct = $3, \
                     current_id = $4, used = array_append(used, $4), \
                     deadline = clock_timestamp() + make_interval(secs => $5) \
                     WHERE player_id = $1",
                )
                .bind(player_id)
                .bind(answered)
                .bind(correct)
                .bind(&next.id)
                .bind(f64::from(seconds_for(&next.difficulty)))
                .execute(&mut *tx)
                .await?;
                receipt.question = Some(question_of(next, answered + 1));
            }
        }
        (TriviaInput::Answer(_), None) => return Err(TriviaError::NoRun),
    }
    finalize_request_operation(
        &mut tx,
        operation_id,
        player_id,
        "minigame.trivia",
        &serde_json::to_value(&receipt)?,
    )
    .await?;
    tx.commit().await?;
    Ok(receipt)
}

#[cfg(test)]
mod tests {
    use super::{in_topic, seconds_for, trivia_topics};

    #[test]
    fn a_topic_covers_its_families_and_only_those() {
        let topics = trivia_topics();
        assert!(topics.iter().any(|topic| topic == "chemistry"));
        assert!(in_topic("CHEMISTRY_NUMBER", Some("chemistry")));
        assert!(in_topic("CHEMISTRY_NUMBER", Some("chemistry-number")));
        assert!(!in_topic("CHEMISTRY_NUMBER", Some("chem")));
        assert!(in_topic("GEOGRAPHY_CAPITAL", None));
    }

    #[test]
    fn deadlines_follow_the_difficulty_band() {
        assert_eq!(
            ["EASY", "NORMAL", "HARD", "EXPERT"].map(seconds_for),
            [45, 45, 60, 60]
        );
    }
}
