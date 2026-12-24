//! Profile statistics and the global and per-server Account level leaderboards (Spec §55).
//!
//! Statistics are derived from committed operations, so they need no counters that could drift.
//! The order is Rebirth, then Account XP (which fixes the Level). Ties share a rank. Players who opt out are not listed but still occupy their rank. There is deliberately no
//! Activity EXP leaderboard.

use graphite_progression::{
    ProgressionMathError, account_level, account_progress, activity_progress,
};
use sqlx::{PgPool, Row};
use thiserror::Error;

pub const LEADERBOARD_SIZE: usize = 10;

#[derive(Debug, Error)]
pub enum PlayerStatsError {
    #[error("your account does not exist")]
    PlayerNotFound,
    #[error("Discord snowflake is outside the signed database range")]
    SnowflakeOutOfRange,
    #[error(transparent)]
    Progression(#[from] ProgressionMathError),
    #[error("database error: {0}")]
    Database(Box<sqlx::Error>),
}

impl From<sqlx::Error> for PlayerStatsError {
    fn from(value: sqlx::Error) -> Self {
        Self::Database(Box::new(value))
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PlayerStats {
    pub rebirth_count: i64,
    pub account_level: u16,
    pub xp_into_level: i64,
    /// `None` at the level cap.
    pub xp_to_next: Option<i64>,
    pub activity_level: u64,
    pub activity_xp_points: i64,
    pub successful_expeditions: i64,
    pub blocks_mined: i64,
    pub monsters_killed: i64,
    pub fishing_casts: i64,
    pub quests_claimed: i64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LeaderboardEntry {
    pub rank: i64,
    pub discord_user_id: u64,
    pub rebirth_count: i64,
    pub account_level: u16,
    pub account_xp: i64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Leaderboard {
    pub entries: Vec<LeaderboardEntry>,
    pub viewer_rank: i64,
    pub viewer_hidden: bool,
}

fn snowflake(discord_user_id: u64) -> Result<i64, PlayerStatsError> {
    i64::try_from(discord_user_id).map_err(|_| PlayerStatsError::SnowflakeOutOfRange)
}

pub async fn load_player_stats(
    pool: &PgPool,
    discord_user_id: u64,
) -> Result<PlayerStats, PlayerStatsError> {
    let row = sqlx::query(
        "SELECT g.account_xp, g.activity_xp_points, p.rebirth_count, \
           c.expeditions, c.blocks, c.kills, c.casts, \
           (SELECT COUNT(*) FROM player_quests q WHERE q.player_id = p.id AND q.state = 'CLAIMED') AS quests \
         FROM players p JOIN player_progression g ON g.player_id = p.id \
         CROSS JOIN LATERAL graphite_lifetime_counters(p.id) c \
         WHERE p.discord_user_id = $1 AND p.status <> 'DELETED'",
    )
    .bind(snowflake(discord_user_id)?)
    .fetch_optional(pool)
    .await?
    .ok_or(PlayerStatsError::PlayerNotFound)?;
    let account = account_progress(row.try_get("account_xp")?)?;
    let activity_xp_points: i64 = row.try_get("activity_xp_points")?;
    Ok(PlayerStats {
        rebirth_count: row.try_get("rebirth_count")?,
        account_level: account.level,
        xp_into_level: account.xp_into_level,
        xp_to_next: account.xp_to_next,
        activity_level: activity_progress(activity_xp_points)?.level,
        activity_xp_points,
        successful_expeditions: row.try_get("expeditions")?,
        blocks_mined: row.try_get("blocks")?,
        monsters_killed: row.try_get("kills")?,
        fishing_casts: row.try_get("casts")?,
        quests_claimed: row.try_get("quests")?,
    })
}

pub async fn set_leaderboard_hidden(
    pool: &PgPool,
    discord_user_id: u64,
    hidden: bool,
) -> Result<(), PlayerStatsError> {
    let updated = sqlx::query(
        "UPDATE players SET leaderboard_hidden = $1 WHERE discord_user_id = $2 AND status <> 'DELETED'",
    )
    .bind(hidden)
    .bind(snowflake(discord_user_id)?)
    .execute(pool)
    .await?;
    if updated.rows_affected() != 1 {
        return Err(PlayerStatsError::PlayerNotFound);
    }
    Ok(())
}

/// Everybody's place at one moment. Sorting all players takes the database most of a second once
/// there are a hundred thousand, so a caller may use one snapshot for a while.
pub struct LeaderboardSnapshot {
    /// User, Rebirths and Account XP, best first.
    places: Vec<(i64, i64, i64)>,
}

impl LeaderboardSnapshot {
    #[must_use]
    pub fn players(&self) -> usize {
        self.places.len()
    }

    /// Ties share a rank.
    fn rank(&self, rebirth_count: i64, account_xp: i64) -> Result<i64, PlayerStatsError> {
        let better = self
            .places
            .partition_point(|(_, rebirths, xp)| (*rebirths, *xp) > (rebirth_count, account_xp));
        i64::try_from(better + 1).map_err(|_| PlayerStatsError::SnowflakeOutOfRange)
    }
}

/// The places of ACTIVE accounts: everyone, or only those seen in one server.
pub async fn load_leaderboard_snapshot(
    pool: &PgPool,
    guild_id: Option<u64>,
) -> Result<LeaderboardSnapshot, PlayerStatsError> {
    let places = sqlx::query_as(
        "SELECT p.discord_user_id, p.rebirth_count, g.account_xp \
           FROM players p JOIN player_progression g ON g.player_id = p.id \
          WHERE p.status = 'ACTIVE' \
            AND ($1::BIGINT IS NULL OR EXISTS (SELECT 1 FROM guild_players m \
                  WHERE m.guild_id = $1 AND m.player_id = p.id)) \
          ORDER BY p.rebirth_count DESC, g.account_xp DESC, p.id",
    )
    .bind(guild_id.map(snowflake).transpose()?)
    .fetch_all(pool)
    .await?;
    Ok(LeaderboardSnapshot { places })
}

/// The top of a snapshot and the viewer's rank in it. The viewer's own progress, and who does not
/// want to be listed, are read now.
pub async fn leaderboard_for(
    pool: &PgPool,
    discord_user_id: u64,
    snapshot: &LeaderboardSnapshot,
) -> Result<Leaderboard, PlayerStatsError> {
    let (viewer_hidden, rebirth_count, account_xp): (bool, i64, i64) = sqlx::query_as(
        "SELECT p.leaderboard_hidden, p.rebirth_count, g.account_xp \
           FROM players p JOIN player_progression g ON g.player_id = p.id \
          WHERE p.discord_user_id = $1 AND p.status <> 'DELETED'",
    )
    .bind(snowflake(discord_user_id)?)
    .fetch_optional(pool)
    .await?
    .ok_or(PlayerStatsError::PlayerNotFound)?;
    let mut entries = Vec::new();
    for places in snapshot.places.chunks(50) {
        let users: Vec<i64> = places.iter().map(|(user, _, _)| *user).collect();
        let listed: Vec<i64> = sqlx::query_scalar(
            "SELECT discord_user_id FROM players \
              WHERE discord_user_id = ANY($1) AND status = 'ACTIVE' AND NOT leaderboard_hidden",
        )
        .bind(users)
        .fetch_all(pool)
        .await?;
        for (user, rebirth_count, account_xp) in places {
            if entries.len() < LEADERBOARD_SIZE && listed.contains(user) {
                entries.push(LeaderboardEntry {
                    rank: snapshot.rank(*rebirth_count, *account_xp)?,
                    discord_user_id: u64::try_from(*user)
                        .map_err(|_| PlayerStatsError::SnowflakeOutOfRange)?,
                    rebirth_count: *rebirth_count,
                    account_level: account_level(*account_xp)?,
                    account_xp: *account_xp,
                });
            }
        }
        if entries.len() == LEADERBOARD_SIZE {
            break;
        }
    }
    Ok(Leaderboard {
        entries,
        viewer_rank: snapshot.rank(rebirth_count, account_xp)?,
        viewer_hidden,
    })
}

/// The leaderboard as it is now.
pub async fn load_account_leaderboard(
    pool: &PgPool,
    discord_user_id: u64,
    guild_id: Option<u64>,
) -> Result<Leaderboard, PlayerStatsError> {
    let snapshot = load_leaderboard_snapshot(pool, guild_id).await?;
    leaderboard_for(pool, discord_user_id, &snapshot).await
}
