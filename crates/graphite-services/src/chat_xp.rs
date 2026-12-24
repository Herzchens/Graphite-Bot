//! Account XP from chat (Spec §49, §77.5): 15-25 XP for an eligible server message, at most once a
//! minute per player across every server. Length never matters.
//!
//! PROPOSED: a partner server multiplies the roll by its modifier (core.md §2.3), 50% to 150%,
//! rounded half up and never below 1 XP. It is set by an operator (`guild_settings`).

use graphite_core::{DomainRng, OperationId, RngError, RootSeed};
use graphite_progression::{
    AccountXpSettlementError, AccountXpSettlementRequest, apply_account_xp_settlement,
    lock_account_xp_settlement_context,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::PgPool;
use thiserror::Error;
use uuid::Uuid;

use crate::{
    CHAT_XP_COOLDOWN_SECONDS, CHAT_XP_MAX, CHAT_XP_MIN,
    request_operation::{
        RequestOperationError, RequestResolution, finalize_request_operation,
        lock_request_operation, operation_seed,
    },
};

const OPERATION_KIND: &str = "CHAT_XP";

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ChatXpReceiptV1 {
    pub operation_id: Uuid,
    pub player_id: Uuid,
    pub rolled_xp: i64,
    pub level_before: u16,
    pub level_after: u16,
    pub level_money_reward: i64,
}

#[derive(Debug, Error)]
pub enum ChatXpError {
    #[error("Discord snowflake is outside the signed database range")]
    SnowflakeOutOfRange,
    #[error(transparent)]
    Operation(#[from] RequestOperationError),
    #[error(transparent)]
    Settlement(#[from] AccountXpSettlementError),
    #[error(transparent)]
    Rng(#[from] RngError),
    #[error("serialization failed: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),
}

fn snowflake(id: u64) -> Result<i64, ChatXpError> {
    i64::try_from(id).map_err(|_| ChatXpError::SnowflakeOutOfRange)
}

/// The words of a message, lowercase and single-spaced, or `None` if it is not real chat: links,
/// mentions, custom and Unicode emoji are not words, and at least three letters of which two
/// differ must remain (PROPOSED floor for "obvious spam").
#[must_use]
pub fn eligible_chat_text(content: &str) -> Option<String> {
    let text = content
        .split_whitespace()
        .filter(|word| !word.contains("://") && !(word.starts_with('<') && word.ends_with('>')))
        .map(|word| {
            word.chars()
                .filter(|c| c.is_alphanumeric())
                .flat_map(char::to_lowercase)
                .collect::<String>()
        })
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let mut letters = text.chars().filter(|c| c.is_alphabetic());
    let first = letters.next()?;
    let (count, varied) = letters.fold((1, false), |(count, varied), letter| {
        (count + 1, varied || letter != first)
    });
    (count >= 3 && varied).then_some(text)
}

/// Range of a partner server's chat XP modifier, in basis points (10,000 = unchanged).
pub const CHAT_XP_MODIFIER_BPS: std::ops::RangeInclusive<i32> = 5_000..=15_000;

/// The roll after the server's modifier: half up, at least 1 XP.
fn modified_chat_xp(rolled: i64, bps: i32) -> i64 {
    let bps = bps.clamp(*CHAT_XP_MODIFIER_BPS.start(), *CHAT_XP_MODIFIER_BPS.end());
    ((rolled * i64::from(bps) + 5_000) / 10_000).max(1)
}

/// Pays one eligible message. `None` means nothing was due: the channel is blocked, a minute has
/// not passed, the message repeats a recent one, or the author has no account.
///
/// `text` is the result of [`eligible_chat_text`].
pub async fn commit_chat_xp_v1(
    pool: &PgPool,
    discord_user_id: u64,
    guild_id: u64,
    channel_id: u64,
    message_id: u64,
    text: &str,
) -> Result<Option<ChatXpReceiptV1>, ChatXpError> {
    let actor = snowflake(discord_user_id)?;
    let guild = snowflake(guild_id)?;
    let channel = snowflake(channel_id)?;
    let due: Option<bool> = sqlx::query_scalar(
        "SELECT NOT EXISTS (SELECT 1 FROM chat_xp_blocked_channels WHERE channel_id = $2) \
            AND NOT EXISTS (SELECT 1 FROM chat_xp_state s WHERE s.player_id = p.id \
                AND s.last_award_at > clock_timestamp() - make_interval(secs => $3)) \
           FROM players p WHERE p.discord_user_id = $1 AND p.status = 'ACTIVE'",
    )
    .bind(actor)
    .bind(channel)
    .bind(CHAT_XP_COOLDOWN_SECONDS as f64)
    .fetch_optional(pool)
    .await?;
    if due != Some(true) {
        return Ok(None);
    }
    let digest = *blake3::hash(text.as_bytes()).as_bytes();
    let mut tx = pool.begin().await?;
    let (operation_id, player_id) = match lock_request_operation::<ChatXpReceiptV1>(
        &mut tx,
        actor,
        &format!("chat-xp:{message_id}"),
        OPERATION_KIND,
        1,
        &digest,
    )
    .await?
    {
        RequestResolution::Replay(receipt) => {
            tx.commit().await?;
            return Ok(Some(receipt));
        }
        RequestResolution::Pending {
            operation_id,
            player_id,
        } => (operation_id, player_id),
    };
    lock_account_xp_settlement_context(&mut tx, operation_id, player_id).await?;
    // The player lock is held, so of two simultaneous messages the second one sees the first.
    let claimed = sqlx::query(
        "INSERT INTO chat_xp_state AS s (player_id, last_award_at, recent_messages) \
         VALUES ($1, clock_timestamp(), ARRAY[$2]) \
         ON CONFLICT (player_id) DO UPDATE SET last_award_at = clock_timestamp(), \
             recent_messages = (ARRAY[$2] || s.recent_messages)[1:5] \
          WHERE s.last_award_at <= clock_timestamp() - make_interval(secs => $3) \
            AND $2 <> ALL (s.recent_messages)",
    )
    .bind(player_id)
    .bind(digest.as_slice())
    .bind(CHAT_XP_COOLDOWN_SECONDS as f64)
    .execute(&mut *tx)
    .await?;
    if claimed.rows_affected() != 1 {
        return Ok(None);
    }
    let mut rng = DomainRng::derive(
        RootSeed::from_bytes(operation_seed(&mut tx, operation_id).await?),
        OperationId::from_uuid(operation_id),
        "chat-xp.amount.v1",
    );
    let above_minimum = rng.sample_uniform_below((CHAT_XP_MAX - CHAT_XP_MIN + 1).unsigned_abs())?;
    let base_xp = CHAT_XP_MIN + i64::try_from(above_minimum).expect("at most CHAT_XP_MAX");
    let modifier: Option<i32> =
        sqlx::query_scalar("SELECT xp_modifier_bps FROM guild_settings WHERE guild_id = $1")
            .bind(guild)
            .fetch_optional(&mut *tx)
            .await?;
    let modifier = modifier.unwrap_or(10_000);
    let rolled_xp = modified_chat_xp(base_xp, modifier);
    let settled = apply_account_xp_settlement(
        &mut tx,
        &AccountXpSettlementRequest {
            operation_id,
            player_id,
            amount: rolled_xp,
            source: OPERATION_KIND.to_owned(),
            provenance: json!({"channel_id": channel_id.to_string(),
                "base_xp": base_xp, "partner_modifier_bps": modifier}),
        },
    )
    .await?;
    let receipt = ChatXpReceiptV1 {
        operation_id,
        player_id,
        rolled_xp,
        level_before: settled.level_before,
        level_after: settled.level_after,
        level_money_reward: settled.level_money_reward,
    };
    finalize_request_operation(
        &mut tx,
        operation_id,
        player_id,
        "chat_xp.granted",
        &serde_json::to_value(&receipt)?,
    )
    .await?;
    tx.commit().await?;
    Ok(Some(receipt))
}

/// Turns chat XP off or back on in one channel.
pub async fn set_chat_xp_channel_v1(
    pool: &PgPool,
    guild_id: u64,
    channel_id: u64,
    changed_by: u64,
    enabled: bool,
) -> Result<(), ChatXpError> {
    let channel = snowflake(channel_id)?;
    if enabled {
        sqlx::query("DELETE FROM chat_xp_blocked_channels WHERE channel_id = $1")
            .bind(channel)
            .execute(pool)
            .await?;
    } else {
        sqlx::query(
            "INSERT INTO chat_xp_blocked_channels (channel_id, guild_id, blocked_by) \
             VALUES ($1, $2, $3) ON CONFLICT (channel_id) DO NOTHING",
        )
        .bind(channel)
        .bind(snowflake(guild_id)?)
        .bind(snowflake(changed_by)?)
        .execute(pool)
        .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{eligible_chat_text, modified_chat_xp};

    #[test]
    fn partner_modifier_is_bounded_and_rounds_half_up() {
        assert_eq!(modified_chat_xp(15, 10_000), 15);
        assert_eq!(modified_chat_xp(15, 11_000), 17);
        assert_eq!(modified_chat_xp(25, 100_000), 38);
        assert_eq!(modified_chat_xp(25, 0), 13);
        assert_eq!(modified_chat_xp(1, 5_000), 1);
    }

    #[test]
    fn only_real_words_count_as_chat() {
        assert_eq!(
            eligible_chat_text("Hello,  WORLD!").as_deref(),
            Some("hello world")
        );
        assert_eq!(
            eligible_chat_text("chào bạn 👋").as_deref(),
            Some("chào bạn")
        );
        for spam in [
            "",
            "👋👋👋",
            "<:pepe:123456789012345678>",
            "<@123456789012345678>",
            "https://tenor.com/view/cat-gif",
            "ok",
            "aaaaaaaa",
            "12345 678",
            "!!! ???",
        ] {
            assert_eq!(eligible_chat_text(spam), None, "{spam}");
        }
    }
}
