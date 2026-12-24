//! Ambient Open Trivia (Spec §93.10): a system-funded question that appears in an enabled channel
//! while humans are talking, paid to the first exact correct answer of a registered player.
//!
//! PROPOSED: a persisted scheduler, one row per enabled channel. A channel is due 6 minutes after
//! its last question was asked, settled or timed out (10 per hour is the guild ceiling, counted over
//! all enabled channels of a guild). Human activity gates whether a due channel asks but never moves
//! the timer, there is no downtime catch-up (a due channel asks at most once), and bots and webhooks
//! never count as activity because the caller filters them. The difficulty is drawn 40/35/20/5, then
//! a content family uniformly, then an item uniformly, skipping the channel's last 100 items.
//! Questions have no multiple choice and the category is always mixed.
//!
//! Wrong or unregistered answers are ignored and the question stays open. The spec's "wrong
//! recognized candidates get a reaction" is not implemented: ordinary chat shares the channel, so
//! every short message would look like a candidate. A correct answer inside the claimant's 60 s
//! claim cooldown is also ignored (the caller may show an hourglass) and the question stays open for
//! others. A question whose content vanished is dropped without reward. Base Money is Easy 800,
//! Normal 1,200, Hard 1,800, Expert 3,000, paid through the ordinary Minigame bucket.

use graphite_content::packs::{PackItem, trivia_items};
use graphite_progression::lock_account_xp_settlement_context;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{PgPool, Row};
use thiserror::Error;
use uuid::Uuid;

use crate::content_retirement::retired;
use crate::minigame_envelope::{MinigameRewardV1, pay_minigame_reward};
use crate::request_operation::{
    RequestOperationError, RequestResolution, finalize_request_operation, lock_request_operation,
};

const GUILD_HOURLY_CEILING: i64 = 10;
const RECENT_ITEMS: usize = 100;
const SWEEP_BATCH: i64 = 50;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AmbientLanguage {
    English,
    Vietnamese,
}

impl AmbientLanguage {
    const fn code(self) -> &'static str {
        match self {
            Self::English => "en",
            Self::Vietnamese => "vi",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AmbientEvent {
    Asked {
        prompt: String,
        seconds: i64,
        difficulty: String,
        money: i64,
    },
    TimedOut {
        answer: String,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AmbientOutcome {
    Ignored,
    Cooldown(i64),
    Solved {
        answer: String,
        difficulty: String,
        reward: MinigameRewardV1,
    },
}

#[derive(Debug, Error)]
pub enum AmbientError {
    #[error("this channel is used for WordChain")]
    WordChainChannel,
    #[error("invalid stored Ambient Trivia state")]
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
struct ClaimReceipt {
    operation_id: Uuid,
    player_id: Uuid,
    reward: MinigameRewardV1,
}

fn snowflake(value: u64) -> Result<i64, AmbientError> {
    i64::try_from(value).map_err(|_| AmbientError::InvalidStoredState)
}

/// Base Money of a question of this difficulty.
const fn base_money(difficulty: &str) -> i64 {
    match rank(difficulty) {
        0 => 800,
        1 => 1_200,
        2 => 1_800,
        _ => 3_000,
    }
}

/// Maps a difficulty code to its rank (Easy 0 .. Expert 3); unknown codes rank as Expert.
const fn rank(code: &str) -> u8 {
    match code.as_bytes() {
        b"EASY" => 0,
        b"NORMAL" => 1,
        b"HARD" => 2,
        _ => 3,
    }
}

/// Answer window in seconds: 35 for Easy and Normal, 50 for Hard and Expert.
const fn seconds(difficulty: &str) -> i64 {
    if rank(difficulty) < 2 { 35 } else { 50 }
}

/// Draws the difficulty from a uniform number: Easy 40%, Normal 35%, Hard 20%, Expert 5%.
const fn draw_difficulty(roll: u32) -> &'static str {
    match roll % 100 {
        0..=39 => "EASY",
        40..=74 => "NORMAL",
        75..=94 => "HARD",
        _ => "EXPERT",
    }
}

fn word(bytes: &[u8], at: usize) -> u32 {
    bytes
        .get(at..at + 4)
        .and_then(|slice| <[u8; 4]>::try_from(slice).ok())
        .map_or(0, u32::from_le_bytes)
}

/// Multi-stage pick: difficulty, then family, then item, from one 16-byte seed.
fn pick_item(seed: [u8; 16], lang: &str, recent: &[String]) -> Option<&'static PackItem> {
    let digest = blake3::hash(&seed);
    let bytes = digest.as_bytes();
    let tier = draw_difficulty(word(bytes, 0));
    let usable =
        |item: &&PackItem| item.lang == lang && !recent.contains(&item.id) && !retired(&item.id);
    let mut pool: Vec<&'static PackItem> = trivia_items()
        .iter()
        .filter(usable)
        .filter(|item| item.difficulty == tier)
        .collect();
    if pool.is_empty() {
        pool = trivia_items().iter().filter(usable).collect();
    }
    if pool.is_empty() {
        pool = trivia_items()
            .iter()
            .filter(|item| item.lang == lang && !retired(&item.id))
            .collect();
    }
    let mut families: Vec<&str> = pool.iter().map(|item| item.family.as_str()).collect();
    families.sort_unstable();
    families.dedup();
    let family = *families.get(usize::try_from(word(bytes, 4)).ok()? % families.len().max(1))?;
    let in_family: Vec<&'static PackItem> = pool
        .into_iter()
        .filter(|item| item.family == family)
        .collect();
    in_family
        .get(usize::try_from(word(bytes, 8)).ok()? % in_family.len().max(1))
        .copied()
}

fn find_item(id: &str) -> Option<&'static PackItem> {
    trivia_items().iter().find(|item| item.id == id)
}

/// Turns Ambient Trivia on (`Some`) or off (`None`) for a channel. The caller checked the Discord
/// permission. The first question can appear 6 minutes after a human speaks there.
pub async fn configure_trivia_ambient_channel_v1(
    pool: &PgPool,
    guild_id: u64,
    channel_id: u64,
    configured_by: u64,
    language: Option<AmbientLanguage>,
) -> Result<(), AmbientError> {
    let channel = snowflake(channel_id)?;
    let Some(language) = language else {
        sqlx::query("DELETE FROM trivia_ambient_channels WHERE channel_id = $1")
            .bind(channel)
            .execute(pool)
            .await?;
        return Ok(());
    };
    let enabled = sqlx::query(
        "INSERT INTO trivia_ambient_channels (channel_id, guild_id, lang, configured_by) \
         SELECT $1, $2, $3, $4 \
          WHERE NOT EXISTS (SELECT 1 FROM wordchain_channels WHERE channel_id = $1) \
         ON CONFLICT (channel_id) DO UPDATE SET lang = EXCLUDED.lang, \
             configured_by = EXCLUDED.configured_by, configured_at = now()",
    )
    .bind(channel)
    .bind(snowflake(guild_id)?)
    .bind(language.code())
    .bind(snowflake(configured_by)?)
    .execute(pool)
    .await?;
    if enabled.rows_affected() == 0 {
        return Err(AmbientError::WordChainChannel);
    }
    Ok(())
}

/// Whether a channel has Ambient Trivia on.
pub async fn trivia_ambient_enabled_v1(
    pool: &PgPool,
    channel_id: u64,
) -> Result<bool, AmbientError> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM trivia_ambient_channels WHERE channel_id = $1)",
    )
    .bind(snowflake(channel_id)?)
    .fetch_one(pool)
    .await?)
}

/// Records a genuine human message in an enabled channel (the caller filters bots and webhooks).
pub async fn trivia_ambient_activity_v1(
    pool: &PgPool,
    channel_id: u64,
) -> Result<(), AmbientError> {
    sqlx::query(
        "UPDATE trivia_ambient_channels SET activity_at = clock_timestamp() WHERE channel_id = $1",
    )
    .bind(snowflake(channel_id)?)
    .execute(pool)
    .await?;
    Ok(())
}

/// One scheduler tick: times out expired questions, then asks in every due, recently active
/// channel whose guild is under its hourly ceiling. Returns what to post, per channel.
pub async fn trivia_ambient_sweep_v1(
    pool: &PgPool,
) -> Result<Vec<(u64, AmbientEvent)>, AmbientError> {
    let mut tx = pool.begin().await?;
    let mut posts = Vec::new();
    sqlx::query(
        "DELETE FROM trivia_ambient_asks WHERE asked_at < clock_timestamp() - interval '2 hours'",
    )
    .execute(&mut *tx)
    .await?;
    let expired = sqlx::query(
        "DELETE FROM trivia_ambient_questions WHERE deadline <= clock_timestamp() \
         RETURNING channel_id, item_id",
    )
    .fetch_all(&mut *tx)
    .await?;
    for row in expired {
        let channel: i64 = row.try_get("channel_id")?;
        sqlx::query(
            "UPDATE trivia_ambient_channels SET next_due_at = clock_timestamp() + interval '6 minutes' \
              WHERE channel_id = $1",
        )
        .bind(channel)
        .execute(&mut *tx)
        .await?;
        if let Some(item) = find_item(&row.try_get::<String, _>("item_id")?) {
            posts.push((
                u64::try_from(channel).map_err(|_| AmbientError::InvalidStoredState)?,
                AmbientEvent::TimedOut {
                    answer: item.answer.clone(),
                },
            ));
        }
    }
    let due = sqlx::query(
        "SELECT c.channel_id, c.guild_id, c.lang, c.recent FROM trivia_ambient_channels c \
          WHERE c.next_due_at <= clock_timestamp() \
            AND c.activity_at > clock_timestamp() - interval '10 minutes' \
            AND NOT EXISTS (SELECT 1 FROM trivia_ambient_questions q WHERE q.channel_id = c.channel_id) \
            AND NOT EXISTS (SELECT 1 FROM wordchain_channels w WHERE w.channel_id = c.channel_id) \
          ORDER BY c.next_due_at FOR UPDATE OF c SKIP LOCKED LIMIT $1",
    )
    .bind(SWEEP_BATCH)
    .fetch_all(&mut *tx)
    .await?;
    for row in due {
        let channel: i64 = row.try_get("channel_id")?;
        let guild: i64 = row.try_get("guild_id")?;
        let lang: String = row.try_get("lang")?;
        let mut recent: Vec<String> = row.try_get("recent")?;
        let asked: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM trivia_ambient_asks \
              WHERE guild_id = $1 AND asked_at > clock_timestamp() - interval '1 hour'",
        )
        .bind(guild)
        .fetch_one(&mut *tx)
        .await?;
        if asked >= GUILD_HOURLY_CEILING {
            continue;
        }
        let seed: Uuid = sqlx::query_scalar("SELECT gen_random_uuid()")
            .fetch_one(&mut *tx)
            .await?;
        let Some(item) = pick_item(*seed.as_bytes(), &lang, &recent) else {
            continue;
        };
        let window = seconds(&item.difficulty);
        sqlx::query(
            "INSERT INTO trivia_ambient_questions \
             (channel_id, item_id, difficulty, base_money, deadline) \
             VALUES ($1, $2, $3, $4, clock_timestamp() + make_interval(secs => $5))",
        )
        .bind(channel)
        .bind(&item.id)
        .bind(&item.difficulty)
        .bind(base_money(&item.difficulty))
        .bind(window as f64)
        .execute(&mut *tx)
        .await?;
        sqlx::query("INSERT INTO trivia_ambient_asks (guild_id) VALUES ($1)")
            .bind(guild)
            .execute(&mut *tx)
            .await?;
        recent.push(item.id.clone());
        if recent.len() > RECENT_ITEMS {
            recent.remove(0);
        }
        sqlx::query(
            "UPDATE trivia_ambient_channels SET recent = $2, \
                    next_due_at = clock_timestamp() + interval '6 minutes' WHERE channel_id = $1",
        )
        .bind(channel)
        .bind(&recent)
        .execute(&mut *tx)
        .await?;
        posts.push((
            u64::try_from(channel).map_err(|_| AmbientError::InvalidStoredState)?,
            AmbientEvent::Asked {
                prompt: item.prompt.clone(),
                seconds: window,
                difficulty: item.difficulty.clone(),
                money: base_money(&item.difficulty),
            },
        ));
    }
    tx.commit().await?;
    Ok(posts)
}

/// Applies one channel message to the channel's open question. `message_id` makes a duplicate
/// delivery inert.
pub async fn commit_trivia_ambient_answer_v1(
    pool: &PgPool,
    channel_id: u64,
    discord_user_id: u64,
    message_id: u64,
    text: &str,
) -> Result<AmbientOutcome, AmbientError> {
    let (channel, actor, message) = (
        snowflake(channel_id)?,
        snowflake(discord_user_id)?,
        snowflake(message_id)?,
    );
    let mut tx = pool.begin().await?;
    let Some(row) = sqlx::query(
        "SELECT item_id, difficulty, base_money FROM trivia_ambient_questions \
          WHERE channel_id = $1 AND deadline > clock_timestamp() FOR UPDATE",
    )
    .bind(channel)
    .fetch_optional(&mut *tx)
    .await?
    else {
        return Ok(AmbientOutcome::Ignored);
    };
    let Some(item) = find_item(&row.try_get::<String, _>("item_id")?) else {
        // Content invalidated after the question went live: neutral, nobody is paid.
        sqlx::query("DELETE FROM trivia_ambient_questions WHERE channel_id = $1")
            .bind(channel)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        return Ok(AmbientOutcome::Ignored);
    };
    if !item.accepts(text) {
        return Ok(AmbientOutcome::Ignored);
    }
    let base: i64 = row.try_get("base_money")?;
    let hash = blake3::hash(format!("graphite.operation.trivia-ambient.v1:{channel}").as_bytes());
    let key = format!("discord:trivia-ambient:{message}");
    let (operation_id, player_id) = match lock_request_operation::<ClaimReceipt>(
        &mut tx,
        actor,
        &key,
        "MINIGAME_TRIVIA_AMBIENT",
        1,
        hash.as_bytes(),
    )
    .await
    {
        Ok(RequestResolution::Pending {
            operation_id,
            player_id,
        }) => (operation_id, player_id),
        Ok(RequestResolution::Replay(_)) | Err(RequestOperationError::PlayerNotFound) => {
            return Ok(AmbientOutcome::Ignored);
        }
        Err(error) => return Err(error.into()),
    };
    let context = lock_account_xp_settlement_context(&mut tx, operation_id, player_id)
        .await
        .map_err(|error| AmbientError::Reward(error.to_string()))?;
    sqlx::query("INSERT INTO minigame_budgets (player_id) VALUES ($1) ON CONFLICT DO NOTHING")
        .bind(player_id)
        .execute(&mut *tx)
        .await?;
    let wait: i64 = sqlx::query_scalar(
        "SELECT COALESCE(GREATEST(0, CEIL(60 - EXTRACT(EPOCH FROM \
                (clock_timestamp() - trivia_ambient_claim_at))))::BIGINT, 0) \
           FROM minigame_budgets WHERE player_id = $1",
    )
    .bind(player_id)
    .fetch_one(&mut *tx)
    .await?;
    if wait > 0 {
        return Ok(AmbientOutcome::Cooldown(wait));
    }
    let reward = pay_minigame_reward(
        &mut tx,
        operation_id,
        player_id,
        context.wallet,
        base,
        json!({"game": "TRIVIA_AMBIENT", "item": item.id}),
    )
    .await
    .map_err(|error| AmbientError::Reward(error.to_string()))?;
    sqlx::query("UPDATE minigame_budgets SET trivia_ambient_claim_at = clock_timestamp() WHERE player_id = $1")
        .bind(player_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM trivia_ambient_questions WHERE channel_id = $1")
        .bind(channel)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "UPDATE trivia_ambient_channels SET next_due_at = clock_timestamp() + interval '6 minutes' \
          WHERE channel_id = $1",
    )
    .bind(channel)
    .execute(&mut *tx)
    .await?;
    finalize_request_operation(
        &mut tx,
        operation_id,
        player_id,
        "minigame.trivia_ambient",
        &serde_json::to_value(ClaimReceipt {
            operation_id,
            player_id,
            reward,
        })?,
    )
    .await?;
    tx.commit().await?;
    Ok(AmbientOutcome::Solved {
        answer: item.answer.clone(),
        difficulty: row.try_get("difficulty")?,
        reward,
    })
}

#[cfg(test)]
mod tests {
    use super::{base_money, draw_difficulty, pick_item, seconds};

    #[test]
    fn difficulty_follows_the_forty_thirty_five_twenty_five_split() {
        let mut counts = [0_u32; 4];
        for roll in 0..100 {
            counts[match draw_difficulty(roll) {
                "EASY" => 0,
                "NORMAL" => 1,
                "HARD" => 2,
                _ => 3,
            }] += 1;
        }
        assert_eq!(counts, [40, 35, 20, 5]);
    }

    #[test]
    fn money_and_windows_follow_the_frozen_table() {
        assert_eq!(
            ["EASY", "NORMAL", "HARD", "EXPERT"].map(base_money),
            [800, 1_200, 1_800, 3_000]
        );
        assert_eq!(
            ["EASY", "NORMAL", "HARD", "EXPERT"].map(seconds),
            [35, 35, 50, 50]
        );
    }

    #[test]
    fn the_picker_is_pure_in_its_seed_respects_language_and_skips_recent_items() {
        let seed = [7_u8; 16];
        let first = pick_item(seed, "vi", &[]).unwrap();
        assert_eq!(first.lang, "vi");
        assert_eq!(pick_item(seed, "vi", &[]).unwrap().id, first.id);
        let again = pick_item(seed, "vi", std::slice::from_ref(&first.id)).unwrap();
        assert_ne!(again.id, first.id);
    }
}
