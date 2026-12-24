//! WordChain (Spec §93.11): an always-open dedicated channel game, English or Vietnamese.
//!
//! PROPOSED: the chain row is locked before the optional operation and balance rows. Nothing locks
//! a chain while holding a balance, so no cycle exists; the shared canonical order is otherwise
//! kept. Unregistered players advance the chain without a reward. A word is a move only when the
//! whole message is one English word or exactly two Vietnamese syllables; anything else is chat.

use std::collections::HashSet;

use graphite_content::words::{
    common_english_words, english_words_starting, is_english_word, is_plain_english_word,
    is_vietnamese_pair, vietnamese_words_starting,
};
use graphite_core::{DomainRng, OperationId, RootSeed};
use graphite_progression::lock_account_xp_settlement_context;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{PgPool, Postgres, Row, Transaction};
use thiserror::Error;
use unicode_normalization::UnicodeNormalization;
use uuid::Uuid;

use crate::minigame_envelope::{MinigameRewardV1, pay_minigame_reward};
use crate::request_operation::{
    RequestOperationError, RequestResolution, finalize_request_operation, lock_request_operation,
};

const MOVE_MONEY: i64 = 150;
const FINISHER_MONEY: i64 = 500;
const FINISHER_MIN_MOVES: i32 = 8;
const FINISHER_MIN_ACTORS: usize = 3;
const SEED_MIN_CONTINUATIONS: usize = 20;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ChainLanguage {
    English,
    Vietnamese,
}

impl ChainLanguage {
    pub(crate) const fn code(self) -> &'static str {
        match self {
            Self::English => "EN",
            Self::Vietnamese => "VI",
        }
    }

    pub(crate) fn from_code(code: &str) -> Option<Self> {
        match code {
            "EN" => Some(Self::English),
            "VI" => Some(Self::Vietnamese),
            _ => None,
        }
    }

    /// The normalized move in `text`, or `None` when the message is just chat.
    pub(crate) fn attempt(self, text: &str) -> Option<String> {
        let text: String = text.trim().nfc().collect::<String>().to_lowercase();
        match self {
            Self::English => (text.len() >= 2
                && text.bytes().all(|byte| byte.is_ascii_lowercase()))
            .then_some(text),
            Self::Vietnamese => {
                let parts: Vec<&str> = text.split_whitespace().collect();
                (parts.len() == 2
                    && parts
                        .iter()
                        .all(|part| part.chars().all(char::is_alphabetic)))
                .then(|| parts.join(" "))
            }
        }
    }

    pub(crate) fn valid(self, word: &str) -> bool {
        match self {
            Self::English => is_english_word(word),
            Self::Vietnamese => is_vietnamese_pair(word),
        }
    }

    /// Whether a move with `word` earns Money. The broad English list also holds names and
    /// acronyms, which the profitable lexicon excludes.
    fn pays(self, word: &str) -> bool {
        match self {
            Self::English => is_plain_english_word(word),
            Self::Vietnamese => true,
        }
    }

    /// Whether `word` may follow `previous`.
    fn links(self, previous: &str, word: &str) -> bool {
        self.next_link(previous) == self.link(word)
    }

    fn continuations(self, word: &str) -> &'static [&'static str] {
        match self {
            Self::English => word.chars().last().map_or(&[], english_words_starting),
            Self::Vietnamese => word
                .rsplit(' ')
                .next()
                .map_or(&[], vietnamese_words_starting),
        }
    }

    /// What the word before `word` had to end with.
    fn link(self, word: &str) -> &str {
        match self {
            Self::English => word
                .chars()
                .next()
                .map_or("", |first| &word[..first.len_utf8()]),
            Self::Vietnamese => word.split(' ').next().unwrap_or_default(),
        }
    }

    /// What the word after `word` has to start with.
    fn next_link(self, word: &str) -> &str {
        match self {
            Self::English => word
                .chars()
                .last()
                .map_or("", |last| &word[word.len() - last.len_utf8()..]),
            Self::Vietnamese => word.rsplit(' ').next().unwrap_or_default(),
        }
    }

    /// A fresh chain's first word, drawn with a new CSPRNG seed from words with many followers.
    fn seed_word(self) -> Result<&'static str, WordChainError> {
        let candidates: Vec<&'static str> = match self {
            Self::English => common_english_words()
                .iter()
                .copied()
                .filter(|word| (4..=8).contains(&word.len()))
                .collect(),
            // Vietnamese has no common list; only followers filter the candidates.
            Self::Vietnamese => graphite_content::words::vietnamese_words().to_vec(),
        };
        let candidates: Vec<&'static str> = candidates
            .into_iter()
            .filter(|word| self.continuations(word).len() >= SEED_MIN_CONTINUATIONS)
            .collect();
        let root = RootSeed::generate();
        let upper = u64::try_from(candidates.len()).map_err(|_| WordChainError::NoSeedWord)?;
        let index = DomainRng::derive(root, OperationId::new(), "minigame.wordchain.seed.v1")
            .sample_uniform_below(upper)
            .ok()
            .and_then(|index| usize::try_from(index).ok())
            .ok_or(WordChainError::NoSeedWord)?;
        Ok(candidates[index])
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum WordChainRejection {
    Invalid,
    Repeated,
    SameActor,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct WordChainAccepted {
    pub reward: Option<MinigameRewardV1>,
    /// The first word of the next chain when this move ended the current one.
    pub finished_next: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum WordChainOutcome {
    /// Not a move: chat, an unconfigured channel or a duplicate delivery.
    Ignored,
    Rejected(WordChainRejection),
    Accepted(WordChainAccepted),
}

#[derive(Debug, Error)]
pub enum WordChainError {
    #[error("no word list is available")]
    NoSeedWord,
    #[error("invalid stored WordChain state")]
    InvalidStoredState,
    #[error(transparent)]
    Operation(#[from] RequestOperationError),
    #[error("reward settlement failed: {0}")]
    Reward(String),
    #[error(transparent)]
    Database(#[from] sqlx::Error),
    #[error(transparent)]
    Serialization(#[from] serde_json::Error),
}

#[derive(Debug, Deserialize, Serialize)]
struct MoveReceipt {
    operation_id: Uuid,
    player_id: Uuid,
    reward: Option<MinigameRewardV1>,
}

fn snowflake(value: u64) -> Result<i64, WordChainError> {
    i64::try_from(value).map_err(|_| WordChainError::InvalidStoredState)
}

/// Turns WordChain on (`Some`) or off (`None`) for a channel and starts a fresh chain. Returns the
/// first word. The caller has checked the Discord permission.
pub async fn configure_wordchain_channel_v1(
    pool: &PgPool,
    guild_id: u64,
    channel_id: u64,
    configured_by: u64,
    language: Option<ChainLanguage>,
) -> Result<Option<String>, WordChainError> {
    let (guild, channel) = (snowflake(guild_id)?, snowflake(channel_id)?);
    let Some(language) = language else {
        sqlx::query("DELETE FROM wordchain_channels WHERE channel_id = $1")
            .bind(channel)
            .execute(pool)
            .await?;
        return Ok(None);
    };
    let seed = language.seed_word()?;
    let mut tx = pool.begin().await?;
    // WordChain takes the channel over: Ambient Trivia never shares it.
    sqlx::query("DELETE FROM trivia_ambient_channels WHERE channel_id = $1")
        .bind(channel)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO wordchain_channels (channel_id, guild_id, language, configured_by) \
         VALUES ($1, $2, $3, $4) \
         ON CONFLICT (channel_id) DO UPDATE SET language = EXCLUDED.language, \
             configured_by = EXCLUDED.configured_by, configured_at = now()",
    )
    .bind(channel)
    .bind(guild)
    .bind(language.code())
    .bind(snowflake(configured_by)?)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO wordchain_chains (channel_id, last_word) VALUES ($1, $2) \
         ON CONFLICT (channel_id) DO UPDATE SET last_word = EXCLUDED.last_word, \
             last_actor = NULL, moves = 0, actors = '{}'",
    )
    .bind(channel)
    .bind(seed)
    .execute(&mut *tx)
    .await?;
    start_words(&mut tx, channel, language, seed).await?;
    tx.commit().await?;
    Ok(Some(seed.to_owned()))
}

/// The language of a WordChain channel, if it is one.
pub async fn wordchain_channel_language_v1(
    pool: &PgPool,
    channel_id: u64,
) -> Result<Option<ChainLanguage>, WordChainError> {
    let code: Option<String> =
        sqlx::query_scalar("SELECT language FROM wordchain_channels WHERE channel_id = $1")
            .bind(snowflake(channel_id)?)
            .fetch_optional(pool)
            .await?;
    Ok(code.as_deref().and_then(ChainLanguage::from_code))
}

/// Applies one channel message to its chain. `message_id` makes a duplicate delivery inert.
pub async fn commit_wordchain_move_v1(
    pool: &PgPool,
    channel_id: u64,
    discord_user_id: u64,
    message_id: u64,
    text: &str,
) -> Result<WordChainOutcome, WordChainError> {
    let (channel, actor, message) = (
        snowflake(channel_id)?,
        snowflake(discord_user_id)?,
        snowflake(message_id)?,
    );
    let mut tx = pool.begin().await?;
    let Some(row) = sqlx::query(
        "SELECT c.guild_id, c.language, h.last_word, h.last_actor, h.moves, h.actors, \
                h.last_message_id \
           FROM wordchain_channels c JOIN wordchain_chains h USING (channel_id) \
          WHERE c.channel_id = $1 FOR UPDATE OF h",
    )
    .bind(channel)
    .fetch_optional(&mut *tx)
    .await?
    else {
        return Ok(WordChainOutcome::Ignored);
    };
    let language = ChainLanguage::from_code(&row.try_get::<String, _>("language")?)
        .ok_or(WordChainError::InvalidStoredState)?;
    let Some(word) = language.attempt(text) else {
        return Ok(WordChainOutcome::Ignored);
    };
    if message <= row.try_get::<i64, _>("last_message_id")? {
        return Ok(WordChainOutcome::Ignored);
    }
    let guild: i64 = row.try_get("guild_id")?;
    let last_word: String = row.try_get("last_word")?;
    let last_actor: Option<i64> = row.try_get("last_actor")?;
    let moves: i32 = row.try_get("moves")?;
    let mut actors: Vec<i64> = row.try_get("actors")?;

    let rejection = if !language.valid(&word) || !language.links(&last_word, &word) {
        Some(WordChainRejection::Invalid)
    } else if word_used(&mut tx, channel, language, &word).await? {
        Some(WordChainRejection::Repeated)
    } else if last_actor == Some(actor) {
        Some(WordChainRejection::SameActor)
    } else {
        None
    };
    if let Some(rejection) = rejection {
        sqlx::query("UPDATE wordchain_chains SET last_message_id = $2 WHERE channel_id = $1")
            .bind(channel)
            .bind(message)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        return Ok(WordChainOutcome::Rejected(rejection));
    }

    use_word(&mut tx, channel, language, &word).await?;
    // Only whether enough people took part matters.
    if actors.len() < FINISHER_MIN_ACTORS && !actors.contains(&actor) {
        actors.push(actor);
    }
    let moves = moves + 1;
    let terminal = !can_continue(&mut tx, channel, language, &word).await?;
    let finisher_eligible =
        terminal && moves >= FINISHER_MIN_MOVES && actors.len() >= FINISHER_MIN_ACTORS;

    let reward = pay_move(
        &mut tx,
        actor,
        message,
        guild,
        language,
        &word,
        finisher_eligible,
    )
    .await?;

    let finished_next = if terminal {
        let seed = language.seed_word()?;
        sqlx::query(
            "UPDATE wordchain_chains SET last_word = $2, last_actor = NULL, moves = 0, \
                    actors = '{}', last_message_id = $3 WHERE channel_id = $1",
        )
        .bind(channel)
        .bind(seed)
        .bind(message)
        .execute(&mut *tx)
        .await?;
        start_words(&mut tx, channel, language, seed).await?;
        Some(seed.to_owned())
    } else {
        sqlx::query(
            "UPDATE wordchain_chains SET last_word = $2, last_actor = $3, moves = $4, \
                    actors = $5, last_message_id = $6 WHERE channel_id = $1",
        )
        .bind(channel)
        .bind(&word)
        .bind(actor)
        .bind(moves)
        .bind(&actors)
        .bind(message)
        .execute(&mut *tx)
        .await?;
        None
    };
    tx.commit().await?;
    Ok(WordChainOutcome::Accepted(WordChainAccepted {
        reward,
        finished_next,
    }))
}

/// Forgets the chain's words and starts it with `seed`.
async fn start_words(
    tx: &mut Transaction<'_, Postgres>,
    channel: i64,
    language: ChainLanguage,
    seed: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM wordchain_words WHERE channel_id = $1")
        .bind(channel)
        .execute(&mut **tx)
        .await?;
    use_word(tx, channel, language, seed).await
}

async fn use_word(
    tx: &mut Transaction<'_, Postgres>,
    channel: i64,
    language: ChainLanguage,
    word: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("INSERT INTO wordchain_words (channel_id, link, word) VALUES ($1, $2, $3)")
        .bind(channel)
        .bind(language.link(word))
        .bind(word)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

async fn word_used(
    tx: &mut Transaction<'_, Postgres>,
    channel: i64,
    language: ChainLanguage,
    word: &str,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM wordchain_words WHERE channel_id = $1 AND link = $2 AND word = $3)",
    )
    .bind(channel)
    .bind(language.link(word))
    .bind(word)
    .fetch_one(&mut **tx)
    .await
}

/// Whether an unused word can follow `word`.
async fn can_continue(
    tx: &mut Transaction<'_, Postgres>,
    channel: i64,
    language: ChainLanguage,
    word: &str,
) -> Result<bool, sqlx::Error> {
    let words = language.continuations(word);
    let link = language.next_link(word);
    // Fewer used words than candidates leave one free; that is all but the end of a chain.
    let used: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM wordchain_words WHERE channel_id = $1 AND link = $2",
    )
    .bind(channel)
    .bind(link)
    .fetch_one(&mut **tx)
    .await?;
    if usize::try_from(used).is_ok_and(|used| used < words.len()) {
        return Ok(true);
    }
    let used: Vec<String> =
        sqlx::query_scalar("SELECT word FROM wordchain_words WHERE channel_id = $1 AND link = $2")
            .bind(channel)
            .bind(link)
            .fetch_all(&mut **tx)
            .await?;
    let used: HashSet<&str> = used.iter().map(String::as_str).collect();
    Ok(words.iter().any(|candidate| !used.contains(candidate)))
}

/// Pays an accepted move from the account and guild buckets; `None` for unregistered players.
async fn pay_move(
    tx: &mut Transaction<'_, Postgres>,
    actor: i64,
    message: i64,
    guild: i64,
    language: ChainLanguage,
    word: &str,
    finisher_eligible: bool,
) -> Result<Option<MinigameRewardV1>, WordChainError> {
    let hash = blake3::hash(format!("graphite.operation.wordchain.v1:{word}").as_bytes());
    let key = format!("discord:wordchain:{message}");
    let (operation_id, player_id) = match lock_request_operation::<MoveReceipt>(
        tx,
        actor,
        &key,
        "MINIGAME_WORDCHAIN",
        1,
        hash.as_bytes(),
    )
    .await
    {
        Ok(RequestResolution::Pending {
            operation_id,
            player_id,
        }) => (operation_id, player_id),
        Ok(RequestResolution::Replay(receipt)) => return Ok(receipt.reward),
        Err(RequestOperationError::PlayerNotFound) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let context = lock_account_xp_settlement_context(tx, operation_id, player_id)
        .await
        .map_err(|error| WordChainError::Reward(error.to_string()))?;
    sqlx::query("INSERT INTO minigame_budgets (player_id) VALUES ($1) ON CONFLICT DO NOTHING")
        .bind(player_id)
        .execute(&mut **tx)
        .await?;
    // 15 s per-account paid-move cooldown and 10 min finisher limit.
    let (move_open, finisher_open): (bool, bool) = sqlx::query_as(
        "SELECT COALESCE(wordchain_paid_at <= clock_timestamp() - interval '15 seconds', TRUE), \
                COALESCE(wordchain_finisher_at <= clock_timestamp() - interval '10 minutes', TRUE) \
           FROM minigame_budgets WHERE player_id = $1",
    )
    .bind(player_id)
    .fetch_one(&mut **tx)
    .await?;
    let payable = language.pays(word);
    let move_money = if move_open && payable { MOVE_MONEY } else { 0 };
    let finisher_money = if finisher_eligible && finisher_open && payable {
        FINISHER_MONEY
    } else {
        0
    };
    let base = move_money + finisher_money;
    // The guild x language bucket must cover the whole base reward.
    sqlx::query(
        "INSERT INTO wordchain_guild_buckets (guild_id, language) VALUES ($1, $2) \
         ON CONFLICT DO NOTHING",
    )
    .bind(guild)
    .bind(language.code())
    .execute(&mut **tx)
    .await?;
    let guild_millis: i64 = sqlx::query_scalar(
        "UPDATE wordchain_guild_buckets SET \
            money_millis = LEAST(20000000, money_millis + \
                GREATEST(0, FLOOR(EXTRACT(EPOCH FROM (clock_timestamp() - refilled_at)) * 1000))::BIGINT \
                    * 100 / 3), \
            refilled_at = clock_timestamp() \
          WHERE guild_id = $1 AND language = $2 RETURNING money_millis",
    )
    .bind(guild)
    .bind(language.code())
    .fetch_one(&mut **tx)
    .await?;
    let base = if guild_millis >= base * 1_000 {
        base
    } else {
        0
    };
    let reward = pay_minigame_reward(
        tx,
        operation_id,
        player_id,
        context.wallet,
        base,
        json!({"game": "WORDCHAIN", "word": word, "finisher": finisher_money > 0}),
    )
    .await
    .map_err(|error| WordChainError::Reward(error.to_string()))?;
    if reward.money > 0 {
        sqlx::query(
            "UPDATE wordchain_guild_buckets SET money_millis = money_millis - $3 * 1000 \
              WHERE guild_id = $1 AND language = $2",
        )
        .bind(guild)
        .bind(language.code())
        .bind(reward.money)
        .execute(&mut **tx)
        .await?;
        sqlx::query(
            "UPDATE minigame_budgets SET \
                wordchain_paid_at = CASE WHEN $2 > 0 THEN clock_timestamp() ELSE wordchain_paid_at END, \
                wordchain_finisher_at = CASE WHEN $3 > 0 THEN clock_timestamp() \
                                             ELSE wordchain_finisher_at END \
              WHERE player_id = $1",
        )
        .bind(player_id)
        .bind(move_money)
        .bind(finisher_money)
        .execute(&mut **tx)
        .await?;
    }
    finalize_request_operation(
        tx,
        operation_id,
        player_id,
        "minigame.wordchain",
        &serde_json::to_value(MoveReceipt {
            operation_id,
            player_id,
            reward: Some(reward),
        })?,
    )
    .await?;
    Ok(Some(reward))
}

#[cfg(test)]
mod tests {
    use super::ChainLanguage::{English, Vietnamese};

    #[test]
    fn only_a_whole_word_message_is_a_move() {
        assert_eq!(English.attempt("  Crane "), Some("crane".to_owned()));
        assert_eq!(English.attempt("hello there"), None);
        assert_eq!(English.attempt("a"), None);
        assert_eq!(English.attempt("crane!"), None);
        assert_eq!(Vietnamese.attempt("Hòa  Bình"), Some("hòa bình".to_owned()));
        assert_eq!(Vietnamese.attempt("bình"), None);
        assert_eq!(Vietnamese.attempt("một hai ba"), None);
    }

    #[test]
    fn links_follow_the_last_letter_or_syllable() {
        assert!(English.links("crane", "eagle"));
        assert!(!English.links("crane", "apple"));
        assert!(Vietnamese.links("hòa bình", "bình thường"));
        assert!(!Vietnamese.links("hòa bình", "thường xuyên"));
    }

    #[test]
    fn seeds_have_many_followers() {
        for language in [English, Vietnamese] {
            let seed = language.seed_word().unwrap();
            assert!(language.continuations(seed).len() >= super::SEED_MIN_CONTINUATIONS);
        }
    }
}
