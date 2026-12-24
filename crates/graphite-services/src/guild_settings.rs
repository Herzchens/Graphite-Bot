//! Server settings (`/config`, Manage Guild): the custom text prefix, level-up messages and the
//! channels Minigames are limited to. It also remembers who plays in which server, which is what
//! server leaderboards list: the bot does not ask Discord for member lists.

use sqlx::PgPool;
use thiserror::Error;

const PREFIX_MAX_CHARS: usize = 5;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GuildSettings {
    pub prefix: Option<String>,
    /// Announce level-ups in the channel where they happen.
    pub level_messages: bool,
    /// Empty: Minigames run in every channel.
    pub game_channels: Vec<u64>,
    /// `en-US` or `vi`; `None` until the server chooses.
    pub locale: Option<String>,
}

impl GuildSettings {
    #[must_use]
    pub fn allows_games_in(&self, channel: u64) -> bool {
        self.game_channels.is_empty() || self.game_channels.contains(&channel)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum GuildSettingsChange {
    /// `None` removes the custom prefix.
    Prefix(Option<String>),
    LevelMessages(bool),
    /// Adds the channel to the ones Minigames are limited to, or takes it out.
    GameChannel {
        channel: u64,
        allowed: bool,
    },
    GamesEverywhere,
    /// `en-US` or `vi`.
    Locale(String),
}

#[derive(Debug, Error)]
pub enum GuildSettingsError {
    #[error(
        "a prefix has 1 to {PREFIX_MAX_CHARS} characters, no spaces, and does not start with `/`, `<` or `@`"
    )]
    InvalidPrefix,
    #[error("Discord snowflake is outside the signed database range")]
    SnowflakeOutOfRange,
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),
}

fn snowflake(id: u64) -> Result<i64, GuildSettingsError> {
    i64::try_from(id).map_err(|_| GuildSettingsError::SnowflakeOutOfRange)
}

/// Discord itself uses `/`, `<` and `@`; letters alone would make ordinary words commands.
fn valid_prefix(prefix: &str) -> bool {
    (1..=PREFIX_MAX_CHARS).contains(&prefix.chars().count())
        && !prefix.chars().any(|c| c.is_whitespace() || c.is_control())
        && !prefix.starts_with(['/', '<', '@'])
}

pub async fn guild_settings_v1(
    pool: &PgPool,
    guild_id: u64,
) -> Result<GuildSettings, GuildSettingsError> {
    let (prefix, level_messages, channels, locale): (
        Option<String>,
        bool,
        Vec<i64>,
        Option<String>,
    ) = sqlx::query_as(
        "SELECT g.text_prefix, COALESCE(g.level_messages, TRUE), \
                ARRAY(SELECT c.channel_id FROM guild_minigame_channels c \
                       WHERE c.guild_id = w.id ORDER BY c.channel_id), g.locale \
           FROM (SELECT $1::BIGINT AS id) w LEFT JOIN guild_settings g ON g.guild_id = w.id",
    )
    .bind(snowflake(guild_id)?)
    .fetch_one(pool)
    .await?;
    Ok(GuildSettings {
        prefix,
        level_messages,
        game_channels: channels
            .into_iter()
            .filter_map(|channel| u64::try_from(channel).ok())
            .collect(),
        locale,
    })
}

/// Every server that chose a language.
pub async fn guild_locales_v1(pool: &PgPool) -> Result<Vec<(u64, String)>, GuildSettingsError> {
    let rows: Vec<(i64, String)> =
        sqlx::query_as("SELECT guild_id, locale FROM guild_settings WHERE locale IS NOT NULL")
            .fetch_all(pool)
            .await?;
    Ok(rows
        .into_iter()
        .filter_map(|(guild, locale)| Some((u64::try_from(guild).ok()?, locale)))
        .collect())
}

/// Applies one change and returns the settings after it. The caller checks Manage Guild.
pub async fn change_guild_settings_v1(
    pool: &PgPool,
    guild_id: u64,
    changed_by: u64,
    change: &GuildSettingsChange,
) -> Result<GuildSettings, GuildSettingsError> {
    let guild = snowflake(guild_id)?;
    let actor = snowflake(changed_by)?;
    match change {
        GuildSettingsChange::Prefix(prefix) => {
            if prefix
                .as_deref()
                .is_some_and(|prefix| !valid_prefix(prefix))
            {
                return Err(GuildSettingsError::InvalidPrefix);
            }
            sqlx::query(
                "INSERT INTO guild_settings (guild_id, text_prefix, changed_by) VALUES ($1, $2, $3) \
                 ON CONFLICT (guild_id) DO UPDATE SET text_prefix = EXCLUDED.text_prefix, \
                     changed_by = EXCLUDED.changed_by, updated_at = now()",
            )
            .bind(guild)
            .bind(prefix)
            .bind(actor)
            .execute(pool)
            .await?;
        }
        GuildSettingsChange::LevelMessages(enabled) => {
            sqlx::query(
                "INSERT INTO guild_settings (guild_id, level_messages, changed_by) \
                 VALUES ($1, $2, $3) \
                 ON CONFLICT (guild_id) DO UPDATE SET level_messages = EXCLUDED.level_messages, \
                     changed_by = EXCLUDED.changed_by, updated_at = now()",
            )
            .bind(guild)
            .bind(enabled)
            .bind(actor)
            .execute(pool)
            .await?;
        }
        GuildSettingsChange::Locale(locale) => {
            sqlx::query(
                "INSERT INTO guild_settings (guild_id, locale, changed_by) VALUES ($1, $2, $3) \
                 ON CONFLICT (guild_id) DO UPDATE SET locale = EXCLUDED.locale, \
                     changed_by = EXCLUDED.changed_by, updated_at = now()",
            )
            .bind(guild)
            .bind(locale)
            .bind(actor)
            .execute(pool)
            .await?;
        }
        GuildSettingsChange::GameChannel { channel, allowed } => {
            if *allowed {
                sqlx::query(
                    "INSERT INTO guild_minigame_channels (channel_id, guild_id) VALUES ($1, $2) \
                     ON CONFLICT (channel_id) DO NOTHING",
                )
            } else {
                sqlx::query(
                    "DELETE FROM guild_minigame_channels WHERE channel_id = $1 AND guild_id = $2",
                )
            }
            .bind(snowflake(*channel)?)
            .bind(guild)
            .execute(pool)
            .await?;
        }
        GuildSettingsChange::GamesEverywhere => {
            sqlx::query("DELETE FROM guild_minigame_channels WHERE guild_id = $1")
                .bind(guild)
                .execute(pool)
                .await?;
        }
    }
    guild_settings_v1(pool, guild_id).await
}

/// Remembers that this person plays in this server. Does nothing without an account.
pub async fn record_guild_player_v1(
    pool: &PgPool,
    guild_id: u64,
    discord_user_id: u64,
) -> Result<(), GuildSettingsError> {
    sqlx::query(
        "INSERT INTO guild_players (guild_id, player_id) \
         SELECT $1, id FROM players WHERE discord_user_id = $2 AND status <> 'DELETED' \
         ON CONFLICT (guild_id, player_id) DO UPDATE SET seen_at = now()",
    )
    .bind(snowflake(guild_id)?)
    .bind(snowflake(discord_user_id)?)
    .execute(pool)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::valid_prefix;

    #[test]
    fn prefixes_are_short_and_never_collide_with_discord() {
        for good in ["!", "g!", "đ.", "?", "bot>"] {
            assert!(valid_prefix(good), "{good}");
        }
        for bad in ["", "toolong", "a b", "/", "<@", "@", "x\n"] {
            assert!(!valid_prefix(bad), "{bad:?}");
        }
    }
}
