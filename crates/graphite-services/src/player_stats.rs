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

pub const LEADERBOARD_SIZE: i64 = 10;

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
           graphite_quest_progress(p.id, 'MINE_EXPEDITIONS', '-infinity', 'infinity') AS expeditions, \
           graphite_quest_progress(p.id, 'MINE_BLOCKS', '-infinity', 'infinity') AS blocks, \
           graphite_quest_progress(p.id, 'KILL_MONSTERS', '-infinity', 'infinity') AS kills, \
           graphite_quest_progress(p.id, 'FISH_CASTS', '-infinity', 'infinity') AS casts, \
           (SELECT COUNT(*) FROM player_quests q WHERE q.player_id = p.id AND q.state = 'CLAIMED') AS quests \
         FROM players p JOIN player_progression g ON g.player_id = p.id \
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

/// Top players among ACTIVE accounts: everyone, or only those seen in one server.
pub async fn load_account_leaderboard(
    pool: &PgPool,
    discord_user_id: u64,
    guild_id: Option<u64>,
) -> Result<Leaderboard, PlayerStatsError> {
    let viewer = snowflake(discord_user_id)?;
    let guild = guild_id.map(snowflake).transpose()?;
    let own = sqlx::query(
        "SELECT p.leaderboard_hidden, 1 + (SELECT COUNT(*) FROM player_progression o \
             JOIN players op ON op.id = o.player_id \
            WHERE op.status = 'ACTIVE' \
              AND ($2::BIGINT IS NULL OR EXISTS (SELECT 1 FROM guild_players m \
                    WHERE m.guild_id = $2 AND m.player_id = op.id)) \
              AND (op.rebirth_count, o.account_xp) > (p.rebirth_count, g.account_xp)) AS rank \
           FROM players p JOIN player_progression g ON g.player_id = p.id \
          WHERE p.discord_user_id = $1 AND p.status <> 'DELETED'",
    )
    .bind(viewer)
    .bind(guild)
    .fetch_optional(pool)
    .await?
    .ok_or(PlayerStatsError::PlayerNotFound)?;
    let rows = sqlx::query(
        "SELECT rank, discord_user_id, rebirth_count, account_xp FROM ( \
             SELECT p.discord_user_id, p.leaderboard_hidden, p.rebirth_count, g.account_xp, p.id, \
                    RANK() OVER (ORDER BY p.rebirth_count DESC, g.account_xp DESC) AS rank \
               FROM players p JOIN player_progression g ON g.player_id = p.id \
              WHERE p.status = 'ACTIVE' \
                AND ($2::BIGINT IS NULL OR EXISTS (SELECT 1 FROM guild_players m \
                      WHERE m.guild_id = $2 AND m.player_id = p.id))) ranked \
          WHERE NOT leaderboard_hidden ORDER BY rank, id LIMIT $1",
    )
    .bind(LEADERBOARD_SIZE)
    .bind(guild)
    .fetch_all(pool)
    .await?;
    let entries = rows
        .iter()
        .map(|row| {
            let account_xp: i64 = row.try_get("account_xp")?;
            Ok(LeaderboardEntry {
                rank: row.try_get("rank")?,
                discord_user_id: u64::try_from(row.try_get::<i64, _>("discord_user_id")?)
                    .map_err(|_| PlayerStatsError::SnowflakeOutOfRange)?,
                rebirth_count: row.try_get("rebirth_count")?,
                account_level: account_level(account_xp)?,
                account_xp,
            })
        })
        .collect::<Result<Vec<_>, PlayerStatsError>>()?;
    Ok(Leaderboard {
        entries,
        viewer_rank: own.try_get("rank")?,
        viewer_hidden: own.try_get("leaderboard_hidden")?,
    })
}

/// PROPOSED cosmetic tiers (spec §54 names no catalog). They derive from committed operations, so
/// an earned tier stays earned and needs no separate history.
const ACHIEVEMENT_TIERS: [(&str, [i64; 3]); 5] = [
    ("Expeditioner", [10, 100, 1_000]),
    ("Excavator", [100, 5_000, 100_000]),
    ("Monster Hunter", [10, 250, 5_000]),
    ("Angler", [10, 500, 10_000]),
    ("Quest Keeper", [5, 50, 500]),
];

impl PlayerStats {
    /// Earned tiers as `Name I..III`; a category stays hidden until its first tier.
    #[must_use]
    pub fn achievements(&self) -> Vec<String> {
        let values = [
            self.successful_expeditions,
            self.blocks_mined,
            self.monsters_killed,
            self.fishing_casts,
            self.quests_claimed,
        ];
        ACHIEVEMENT_TIERS
            .iter()
            .zip(values)
            .filter_map(|((name, thresholds), value)| {
                let tier = thresholds.iter().take_while(|goal| value >= **goal).count();
                let numeral = ["I", "II", "III"].get(tier.checked_sub(1)?)?;
                Some(format!("{name} {numeral}"))
            })
            .collect()
    }
}

#[cfg(test)]
mod achievement_tests {
    use super::*;

    #[test]
    fn tiers_unlock_at_their_thresholds_and_unearned_categories_stay_hidden() {
        let stats = PlayerStats {
            rebirth_count: 0,
            account_level: 1,
            xp_into_level: 0,
            xp_to_next: None,
            activity_level: 0,
            activity_xp_points: 0,
            successful_expeditions: 9,
            blocks_mined: 100,
            monsters_killed: 250,
            fishing_casts: 1_000_000,
            quests_claimed: 0,
        };
        assert_eq!(
            stats.achievements(),
            ["Excavator I", "Monster Hunter II", "Angler III"]
        );
    }
}
