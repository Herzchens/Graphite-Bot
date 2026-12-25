//! Personal gameplay settings: the timezone that Day/Night Walker reads (Spec §66) and what to do
//! after a Totem save (Spec §36) and whether spending may pull from the Bank (Spec §5.1). A player
//! without a row has the defaults.

use sqlx::{PgPool, Postgres, Transaction};
use thiserror::Error;
use uuid::Uuid;

/// PROPOSED, so that a timezone cannot be switched to stay in the better half of the day.
pub const TIMEZONE_COOLDOWN_DAYS: i64 = 30;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TotemPolicy {
    /// Leave the mine alive and without the trip's loot (PROPOSED default: it cannot kill).
    Escape,
    /// Fight on with one point of armor.
    Continue,
}

impl TotemPolicy {
    const fn key(self) -> &'static str {
        match self {
            Self::Escape => "ESCAPE",
            Self::Continue => "CONTINUE",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PlayerSettings {
    pub timezone: String,
    /// 06:00-17:59 in the player's timezone (PROPOSED).
    pub is_day: bool,
    pub totem_policy: TotemPolicy,
    pub auto_pull: bool,
    /// Level-ups go to the inbox instead of the channel.
    pub private_levels: bool,
}

/// The sections of a profile that can be shown to other people (Spec §67).
pub const PROFILE_FIELDS: [&str; 8] = [
    "LEVEL",
    "STATS",
    "ACHIEVEMENTS",
    "EQUIPMENT",
    "NET_WORTH",
    "CLAN",
    "BALANCE",
    "ACTIVITY",
];

/// A named set of public sections, or one section switched on or off.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PrivacyChange {
    /// Everything except exact Money and Activity EXP: the default.
    Public,
    /// Level, achievements and Clan (PROPOSED).
    Limited,
    Private,
    Field {
        field: String,
        shown: bool,
    },
}

#[derive(Debug, Error)]
pub enum PlayerSettingsError {
    #[error("there is no such profile section")]
    UnknownField,
    #[error("your account does not exist")]
    PlayerNotFound,
    #[error("unknown timezone; use a name such as Asia/Bangkok or Europe/Paris")]
    UnknownTimezone,
    #[error("your timezone can change again <t:{0}:R>")]
    TimezoneCooldown(i64),
    #[error("Discord snowflake is outside the signed database range")]
    SnowflakeOutOfRange,
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),
}

/// The settings as of the start of this transaction, so a later change cannot affect it.
pub(crate) async fn player_settings(
    tx: &mut Transaction<'_, Postgres>,
    player_id: Uuid,
) -> Result<PlayerSettings, sqlx::Error> {
    let (timezone, is_day, policy, auto_pull, private_levels): (String, bool, String, bool, bool) =
        sqlx::query_as(
            "SELECT z.timezone, EXTRACT(HOUR FROM now() AT TIME ZONE z.timezone) BETWEEN 6 AND 17, \
                z.totem_policy, z.auto_pull, z.private_levels \
           FROM (SELECT COALESCE(s.timezone, 'Asia/Bangkok') AS timezone, \
                        COALESCE(s.totem_policy, 'ESCAPE') AS totem_policy, \
                        COALESCE(s.auto_pull, FALSE) AS auto_pull, \
                        COALESCE(s.private_levels, FALSE) AS private_levels \
                   FROM players p LEFT JOIN player_settings s ON s.player_id = p.id \
                  WHERE p.id = $1) z",
        )
        .bind(player_id)
        .fetch_one(&mut **tx)
        .await?;
    Ok(PlayerSettings {
        timezone,
        is_day,
        totem_policy: if policy == "CONTINUE" {
            TotemPolicy::Continue
        } else {
            TotemPolicy::Escape
        },
        auto_pull,
        private_levels,
    })
}

async fn player(
    tx: &mut Transaction<'_, Postgres>,
    discord_user_id: u64,
) -> Result<Uuid, PlayerSettingsError> {
    let actor =
        i64::try_from(discord_user_id).map_err(|_| PlayerSettingsError::SnowflakeOutOfRange)?;
    sqlx::query_scalar(
        "SELECT id FROM players WHERE discord_user_id = $1 AND status <> 'DELETED' FOR NO KEY UPDATE",
    )
    .bind(actor)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(PlayerSettingsError::PlayerNotFound)
}

pub async fn player_settings_v1(
    pool: &PgPool,
    discord_user_id: u64,
) -> Result<PlayerSettings, PlayerSettingsError> {
    let mut tx = pool.begin().await?;
    let player_id = player(&mut tx, discord_user_id).await?;
    Ok(player_settings(&mut tx, player_id).await?)
}

pub async fn set_totem_policy_v1(
    pool: &PgPool,
    discord_user_id: u64,
    policy: TotemPolicy,
) -> Result<(), PlayerSettingsError> {
    let mut tx = pool.begin().await?;
    let player_id = player(&mut tx, discord_user_id).await?;
    sqlx::query(
        "INSERT INTO player_settings (player_id, totem_policy) VALUES ($1, $2) \
         ON CONFLICT (player_id) DO UPDATE SET totem_policy = EXCLUDED.totem_policy",
    )
    .bind(player_id)
    .bind(policy.key())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

pub async fn set_auto_pull_v1(
    pool: &PgPool,
    discord_user_id: u64,
    enabled: bool,
) -> Result<(), PlayerSettingsError> {
    let mut tx = pool.begin().await?;
    let player_id = player(&mut tx, discord_user_id).await?;
    sqlx::query(
        "INSERT INTO player_settings (player_id, auto_pull) VALUES ($1, $2) \
         ON CONFLICT (player_id) DO UPDATE SET auto_pull = EXCLUDED.auto_pull",
    )
    .bind(player_id)
    .bind(enabled)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// Sends level-ups to the inbox instead of the channel where they happen.
pub async fn set_private_levels_v1(
    pool: &PgPool,
    discord_user_id: u64,
    enabled: bool,
) -> Result<(), PlayerSettingsError> {
    let mut tx = pool.begin().await?;
    let player_id = player(&mut tx, discord_user_id).await?;
    sqlx::query(
        "INSERT INTO player_settings (player_id, private_levels) VALUES ($1, $2) \
         ON CONFLICT (player_id) DO UPDATE SET private_levels = EXCLUDED.private_levels",
    )
    .bind(player_id)
    .bind(enabled)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// The language a player chose: `en-US` or `vi`.
pub async fn player_locale_v1(
    pool: &PgPool,
    discord_user_id: u64,
) -> Result<Option<String>, PlayerSettingsError> {
    let actor =
        i64::try_from(discord_user_id).map_err(|_| PlayerSettingsError::SnowflakeOutOfRange)?;
    let locale: Option<Option<String>> = sqlx::query_scalar(
        "SELECT s.locale FROM players p JOIN player_settings s ON s.player_id = p.id \
          WHERE p.discord_user_id = $1 AND p.status <> 'DELETED'",
    )
    .bind(actor)
    .fetch_optional(pool)
    .await?;
    Ok(locale.flatten())
}

pub async fn set_locale_v1(
    pool: &PgPool,
    discord_user_id: u64,
    locale: &str,
) -> Result<(), PlayerSettingsError> {
    let mut tx = pool.begin().await?;
    let player_id = player(&mut tx, discord_user_id).await?;
    sqlx::query(
        "INSERT INTO player_settings (player_id, locale) VALUES ($1, $2) \
         ON CONFLICT (player_id) DO UPDATE SET locale = EXCLUDED.locale",
    )
    .bind(player_id)
    .bind(locale)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// The public profile sections of a player, or `None` without an account.
pub async fn public_profile_fields_v1<'e>(
    db: impl sqlx::PgExecutor<'e>,
    discord_user_id: u64,
) -> Result<Option<Vec<String>>, PlayerSettingsError> {
    let actor =
        i64::try_from(discord_user_id).map_err(|_| PlayerSettingsError::SnowflakeOutOfRange)?;
    Ok(sqlx::query_scalar(
        "SELECT COALESCE(s.public_fields, \
                '{LEVEL,STATS,ACHIEVEMENTS,EQUIPMENT,NET_WORTH,CLAN}'::TEXT[]) \
           FROM players p LEFT JOIN player_settings s ON s.player_id = p.id \
          WHERE p.discord_user_id = $1 AND p.status <> 'DELETED'",
    )
    .bind(actor)
    .fetch_optional(db)
    .await?)
}

/// Returns the public sections after the change.
pub async fn change_privacy_v1(
    pool: &PgPool,
    discord_user_id: u64,
    change: &PrivacyChange,
) -> Result<Vec<String>, PlayerSettingsError> {
    let mut tx = pool.begin().await?;
    let player_id = player(&mut tx, discord_user_id).await?;
    let current = public_profile_fields_v1(&mut *tx, discord_user_id)
        .await?
        .ok_or(PlayerSettingsError::PlayerNotFound)?;
    let keep = |wanted: &str| match change {
        PrivacyChange::Public => !matches!(wanted, "BALANCE" | "ACTIVITY"),
        PrivacyChange::Limited => matches!(wanted, "LEVEL" | "ACHIEVEMENTS" | "CLAN"),
        PrivacyChange::Private => false,
        PrivacyChange::Field { field, shown } if field.eq_ignore_ascii_case(wanted) => *shown,
        PrivacyChange::Field { .. } => current.iter().any(|field| field == wanted),
    };
    if let PrivacyChange::Field { field, .. } = change
        && !PROFILE_FIELDS
            .iter()
            .any(|known| known.eq_ignore_ascii_case(field))
    {
        return Err(PlayerSettingsError::UnknownField);
    }
    let fields: Vec<String> = PROFILE_FIELDS
        .into_iter()
        .filter(|field| keep(field))
        .map(str::to_owned)
        .collect();
    sqlx::query(
        "INSERT INTO player_settings (player_id, public_fields) VALUES ($1, $2) \
         ON CONFLICT (player_id) DO UPDATE SET public_fields = EXCLUDED.public_fields",
    )
    .bind(player_id)
    .bind(&fields)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(fields)
}

/// Sets the gameplay timezone and returns its canonical name. Setting the current one again is not
/// a change and starts no cooldown.
pub async fn set_timezone_v1(
    pool: &PgPool,
    discord_user_id: u64,
    timezone: &str,
) -> Result<String, PlayerSettingsError> {
    let mut tx = pool.begin().await?;
    let player_id = player(&mut tx, discord_user_id).await?;
    let timezone: String = sqlx::query_scalar(
        "SELECT name FROM pg_timezone_names \
          WHERE lower(name) = lower($1) AND (name LIKE '%/%' OR name = 'UTC') \
            AND name NOT LIKE 'posix/%' LIMIT 1",
    )
    .bind(timezone.trim())
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(PlayerSettingsError::UnknownTimezone)?;
    if player_settings(&mut tx, player_id).await?.timezone == timezone {
        return Ok(timezone);
    }
    let ready_at: Option<i64> = sqlx::query_scalar(
        "SELECT EXTRACT(EPOCH FROM timezone_changed_at + make_interval(days => $2::INT))::BIGINT \
           FROM player_settings \
          WHERE player_id = $1 AND timezone_changed_at + make_interval(days => $2::INT) > now()",
    )
    .bind(player_id)
    .bind(TIMEZONE_COOLDOWN_DAYS)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some(ready_at) = ready_at {
        return Err(PlayerSettingsError::TimezoneCooldown(ready_at));
    }
    sqlx::query(
        "INSERT INTO player_settings (player_id, timezone, timezone_changed_at) \
         VALUES ($1, $2, now()) ON CONFLICT (player_id) DO UPDATE \
            SET timezone = EXCLUDED.timezone, timezone_changed_at = EXCLUDED.timezone_changed_at",
    )
    .bind(player_id)
    .bind(&timezone)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(timezone)
}
