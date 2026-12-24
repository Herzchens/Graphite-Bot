//! Persistent achievements, the profile showcase and titles (Spec §54, §55).
//!
//! An earned tier is a row that stays. Each tier pays Activity EXP once, in its own operation,
//! with no Rebirth or event bonus.
//!
//! PROPOSED (the Spec names no catalogue): every category, threshold and reward below; the three
//! secrets; titles are cosmetic only; one world-first per top tier of a visible category, taken by
//! whoever is evaluated first and shown anonymously if its holder is deleted or hides
//! achievements; only ACTIVE accounts are awarded; Net Worth that cannot be appraised counts as 0.

use std::collections::{HashMap, HashSet};

use graphite_progression::{
    ActivityXpError, ActivityXpMutationKind, ActivityXpMutationRequest, ProgressionMathError,
    account_level, apply_activity_xp_mutation,
};
use serde_json::json;
use sqlx::{PgPool, Postgres, Transaction};
use thiserror::Error;
use uuid::Uuid;

use crate::request_operation::{RequestOperationError, child_operation, close_child_operation};
use crate::{NetWorthError, estimated_net_worth_v1};

const REWARD_KIND: &str = "ACHIEVEMENT_REWARD";
const TIER_REWARDS: [i64; 3] = [50, 200, 1_000];
const SECRET_REWARD: i64 = 200;
const SWEEP_BATCH: i64 = 200;
pub const ACHIEVEMENT_PICKS: usize = 3;

pub struct AchievementCategory {
    pub key: &'static str,
    pub name: &'static str,
    pub goals: &'static [i64],
    pub secret: bool,
}

const fn open(key: &'static str, name: &'static str, goals: &'static [i64]) -> AchievementCategory {
    AchievementCategory {
        key,
        name,
        goals,
        secret: false,
    }
}

const fn secret(key: &'static str, name: &'static str) -> AchievementCategory {
    AchievementCategory {
        key,
        name,
        goals: &[1],
        secret: true,
    }
}

pub const ACHIEVEMENTS: [AchievementCategory; 22] = [
    open("expeditioner", "Expeditioner", &[10, 100, 1_000]),
    open("excavator", "Excavator", &[100, 5_000, 100_000]),
    open("monster_hunter", "Monster Hunter", &[10, 250, 5_000]),
    open("angler", "Angler", &[10, 500, 10_000]),
    open("quest_keeper", "Quest Keeper", &[5, 50, 500]),
    open("fishmonger", "Fishmonger", &[10, 500, 10_000]),
    open("naturalist", "Naturalist", &[5, 12, 22]),
    open("smith", "Smith", &[1, 25, 250]),
    open("tinkerer", "Tinkerer", &[1, 50, 500]),
    open("enchanter", "Enchanter", &[1, 25, 250]),
    open("tycoon", "Tycoon", &[100_000, 10_000_000, 1_000_000_000]),
    open("merchant", "Merchant", &[1, 25, 250]),
    open("trader", "Trader", &[1, 25, 100]),
    open("clansman", "Clansman", &[1, 8, 26]),
    open("machinist", "Machinist", &[1, 50, 500]),
    open("gamer", "Gamer", &[10, 100, 1_000]),
    open("champion", "Champion", &[5, 50, 500]),
    open("reborn", "Reborn", &[1, 5, 25]),
    open("veteran", "Veteran", &[10, 50, 150]),
    secret("lucky_number", "Lucky Number"),
    secret("hard_lesson", "Hard Lesson"),
    secret("beyond_the_portal", "Beyond the Portal"),
];

/// A title and the achievement tier that unlocks it.
const TITLES: [(&str, &str, u8); 12] = [
    ("Trailblazer", "expeditioner", 2),
    ("Deep Delver", "excavator", 3),
    ("Slayer", "monster_hunter", 2),
    ("Master Angler", "angler", 3),
    ("Curator", "naturalist", 3),
    ("Master Smith", "smith", 3),
    ("Arcanist", "enchanter", 3),
    ("Magnate", "tycoon", 3),
    ("Loyalist", "clansman", 2),
    ("Grand Champion", "champion", 3),
    ("The Reborn", "reborn", 1),
    ("Fortune's Favourite", "lucky_number", 1),
];

#[derive(Debug, Error)]
pub enum AchievementError {
    #[error("your account does not exist")]
    PlayerNotFound,
    #[error("Discord snowflake is outside the signed database range")]
    SnowflakeOutOfRange,
    #[error("you have not earned an achievement called that")]
    NotEarned,
    #[error("pick at most {ACHIEVEMENT_PICKS} different achievements")]
    TooManyPicks,
    #[error("you have no title called that")]
    UnknownTitle,
    #[error(transparent)]
    Progression(#[from] ProgressionMathError),
    #[error(transparent)]
    ActivityXp(#[from] ActivityXpError),
    #[error(transparent)]
    Operation(#[from] RequestOperationError),
    #[error(transparent)]
    NetWorth(#[from] NetWorthError),
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WorldFirst {
    Player(u64),
    Anonymous,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AchievementProgress {
    pub name: &'static str,
    /// Highest earned tier; 0 for none.
    pub tier: u8,
    pub tiers: u8,
    pub value: i64,
    /// The goal of the next tier; `None` when complete.
    pub next_goal: Option<i64>,
    pub world_first: Option<WorldFirst>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AchievementBoard {
    /// Visible categories with at least one earned tier.
    pub categories: Vec<AchievementProgress>,
    pub secrets_found: Vec<&'static str>,
    pub secrets_total: usize,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Showcase {
    pub title: Option<String>,
    /// The picked achievements, or else the highest earned ones.
    pub achievements: Vec<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TitleList {
    pub owned: Vec<&'static str>,
    pub equipped: Option<String>,
}

fn category(key: &str) -> Option<&'static AchievementCategory> {
    ACHIEVEMENTS.iter().find(|category| category.key == key)
}

fn tiers_reached(goals: &[i64], value: i64) -> u8 {
    u8::try_from(goals.iter().take_while(|goal| value >= **goal).count()).unwrap_or(u8::MAX)
}

/// "Angler II"; a secret has one tier and no numeral.
fn tier_name(category: &AchievementCategory, tier: u8) -> String {
    let numeral = ["I", "II", "III"].get(usize::from(tier).saturating_sub(1));
    match numeral {
        Some(numeral) if !category.secret => format!("{} {numeral}", category.name),
        _ => category.name.to_owned(),
    }
}

/// "Monster Hunter", "monster hunter" and "monster_hunter" are the same word.
fn normal(text: &str) -> String {
    text.trim().to_lowercase().replace('_', " ")
}

/// Picks are separated by commas; without one, a single name or else one key per word.
fn parse_picks(text: &str) -> Vec<&'static str> {
    let find = |word: &str| {
        let word = normal(word);
        ACHIEVEMENTS
            .iter()
            .find(|category| normal(category.name) == word || normal(category.key) == word)
            .map_or("", |category| category.key)
    };
    if text.contains(',') {
        text.split(',')
            .filter(|w| !w.trim().is_empty())
            .map(find)
            .collect()
    } else if !find(text).is_empty() {
        vec![find(text)]
    } else {
        text.split_whitespace().map(find).collect()
    }
}

async fn player(pool: &PgPool, discord_user_id: u64) -> Result<Uuid, AchievementError> {
    let actor =
        i64::try_from(discord_user_id).map_err(|_| AchievementError::SnowflakeOutOfRange)?;
    sqlx::query_scalar("SELECT id FROM players WHERE discord_user_id = $1 AND status <> 'DELETED'")
        .bind(actor)
        .fetch_optional(pool)
        .await?
        .ok_or(AchievementError::PlayerNotFound)
}

/// Highest earned tier of every category the player has.
async fn earned(pool: &PgPool, player_id: Uuid) -> Result<HashMap<String, u8>, sqlx::Error> {
    let rows: Vec<(String, i16)> = sqlx::query_as(
        "SELECT key, MAX(tier) FROM player_achievements WHERE player_id = $1 GROUP BY key",
    )
    .bind(player_id)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(key, tier)| (key, u8::try_from(tier).unwrap_or(0)))
        .collect())
}

/// The committed value behind every category.
async fn metrics(
    pool: &PgPool,
    player_id: Uuid,
    discord_user_id: u64,
) -> Result<HashMap<String, i64>, AchievementError> {
    let rows: Vec<(String, i64)> = sqlx::query_as(
        "WITH ops AS (SELECT kind, COUNT(*) AS n FROM operations \
              WHERE player_id = $1 AND state = 'COMMITTED' AND kind IN ('UPGRADE', 'ENCHANT_APPLY', \
                    'ENCHANT_COMBINE', 'MASTER_ENCHANT', 'CLAN_WEEKLY_REWARD', 'AUTOMATION_COLLECT', \
                    'AUTOMATION_FISHER_COLLECT', 'LOTTERY_PRIZE') GROUP BY kind) \
         SELECT v.key, v.value::BIGINT FROM (VALUES \
           ('expeditioner', graphite_quest_progress($1, 'MINE_EXPEDITIONS', '-infinity', 'infinity')), \
           ('excavator', graphite_quest_progress($1, 'MINE_BLOCKS', '-infinity', 'infinity')), \
           ('monster_hunter', graphite_quest_progress($1, 'KILL_MONSTERS', '-infinity', 'infinity')), \
           ('angler', graphite_quest_progress($1, 'FISH_CASTS', '-infinity', 'infinity')), \
           ('quest_keeper', (SELECT COUNT(*) FROM player_quests WHERE player_id = $1 AND state = 'CLAIMED')), \
           ('fishmonger', (SELECT COALESCE(SUM((result->>'fish_sold')::BIGINT), 0)::BIGINT FROM operations \
                            WHERE player_id = $1 AND kind = 'CATCH_SALE' AND state = 'COMMITTED')), \
           ('naturalist', (SELECT COUNT(DISTINCT definition_key) FROM item_instances \
                            WHERE owner_player_id = $1 AND definition_key LIKE 'fishing.fish.%')), \
           ('smith', (SELECT COUNT(*) FROM service_jobs WHERE player_id = $1 AND state = 'COMPLETED' \
                        AND service_kind IN ('FORGE', 'ADVANCED_FORGE'))), \
           ('tinkerer', (SELECT COALESCE(SUM(n), 0)::BIGINT FROM ops WHERE kind = 'UPGRADE')), \
           ('enchanter', (SELECT COALESCE(SUM(n), 0)::BIGINT FROM ops \
                           WHERE kind IN ('ENCHANT_APPLY', 'ENCHANT_COMBINE', 'MASTER_ENCHANT'))), \
           ('merchant', (SELECT COUNT(*) FROM market_listings WHERE seller_id = $1 AND state = 'SOLD')), \
           ('trader', (SELECT COUNT(*) FROM trade_sessions WHERE state = 'COMMITTED' AND initiator_id = $1) \
                    + (SELECT COUNT(*) FROM trade_sessions WHERE state = 'COMMITTED' AND partner_id = $1)), \
           ('clansman', (SELECT COALESCE(SUM(n), 0)::BIGINT FROM ops WHERE kind = 'CLAN_WEEKLY_REWARD')), \
           ('machinist', (SELECT COALESCE(SUM(n), 0)::BIGINT FROM ops \
                           WHERE kind IN ('AUTOMATION_COLLECT', 'AUTOMATION_FISHER_COLLECT'))), \
           ('gamer', (SELECT COALESCE(SUM(plays), 0) FROM minigame_records WHERE player_id = $1)), \
           ('champion', (SELECT COALESCE(SUM(wins), 0) FROM minigame_records WHERE player_id = $1)), \
           ('reborn', (SELECT rebirth_count FROM players WHERE id = $1)), \
           ('account_xp', (SELECT account_xp FROM player_progression WHERE player_id = $1)), \
           ('lucky_number', (SELECT COALESCE(SUM(n), 0)::BIGINT FROM ops WHERE kind = 'LOTTERY_PRIZE')), \
           ('hard_lesson', (SELECT COUNT(*) FROM operations WHERE player_id = $1 AND kind = 'MANUAL_MINING' \
                             AND state = 'COMMITTED' AND result->>'outcome' = 'TrueDeath')), \
           ('beyond_the_portal', (SELECT COUNT(*) FROM players WHERE id = $1 AND nether_unlocked_at IS NOT NULL)) \
         ) v(key, value)",
    )
    .bind(player_id)
    .fetch_all(pool)
    .await?;
    let mut values: HashMap<String, i64> = rows.into_iter().collect();
    let account_xp = values.remove("account_xp").unwrap_or(0);
    values.insert("veteran".to_owned(), i64::from(account_level(account_xp)?));
    let net_worth = match estimated_net_worth_v1(pool, discord_user_id).await {
        Ok(worth) => worth.total(),
        Err(NetWorthError::Database(error)) => return Err(error.into()),
        Err(_) => 0,
    };
    values.insert("tycoon".to_owned(), net_worth);
    Ok(values)
}

/// Awards every tier reached and not yet held, and returns the values it read.
async fn evaluate(
    pool: &PgPool,
    player_id: Uuid,
    discord_user_id: u64,
) -> Result<HashMap<String, i64>, AchievementError> {
    let values = metrics(pool, player_id, discord_user_id).await?;
    let held = earned(pool, player_id).await?;
    let due = ACHIEVEMENTS.iter().any(|category| {
        let value = values.get(category.key).copied().unwrap_or(0);
        tiers_reached(category.goals, value) > held.get(category.key).copied().unwrap_or(0)
    });
    if due {
        award(pool, player_id, &values).await?;
    }
    Ok(values)
}

async fn award(
    pool: &PgPool,
    player_id: Uuid,
    values: &HashMap<String, i64>,
) -> Result<(), AchievementError> {
    let mut tx = pool.begin().await?;
    // The player lock serialises evaluations, so a tier is inserted and paid once.
    let status: String =
        sqlx::query_scalar("SELECT status FROM players WHERE id = $1 FOR NO KEY UPDATE")
            .bind(player_id)
            .fetch_one(&mut *tx)
            .await?;
    if status != "ACTIVE" {
        return Ok(());
    }
    let held: Vec<(String, i16)> =
        sqlx::query_as("SELECT key, tier FROM player_achievements WHERE player_id = $1")
            .bind(player_id)
            .fetch_all(&mut *tx)
            .await?;
    let held: HashSet<(String, i16)> = held.into_iter().collect();
    for category in &ACHIEVEMENTS {
        let value = values.get(category.key).copied().unwrap_or(0);
        for tier in 1..=tiers_reached(category.goals, value) {
            if !held.contains(&(category.key.to_owned(), i16::from(tier))) {
                grant(&mut tx, player_id, category, tier).await?;
            }
        }
    }
    tx.commit().await?;
    Ok(())
}

async fn grant(
    tx: &mut Transaction<'_, Postgres>,
    player_id: Uuid,
    category: &AchievementCategory,
    tier: u8,
) -> Result<(), AchievementError> {
    let key = format!("achievement:{player_id}:{}:{tier}", category.key);
    let operation_id = child_operation(tx, player_id, REWARD_KIND, &key).await?;
    let reward = if category.secret {
        SECRET_REWARD
    } else {
        TIER_REWARDS[usize::from(tier - 1).min(TIER_REWARDS.len() - 1)]
    };
    apply_activity_xp_mutation(
        tx,
        &ActivityXpMutationRequest {
            operation_id,
            player_id,
            mutation_key: "achievement".to_owned(),
            kind: ActivityXpMutationKind::Grant,
            amount: reward,
            source: REWARD_KIND.to_owned(),
            provenance: json!({"achievement": category.key, "tier": tier}),
        },
    )
    .await?;
    sqlx::query(
        "INSERT INTO player_achievements (player_id, key, tier, operation_id) VALUES ($1, $2, $3, $4)",
    )
    .bind(player_id)
    .bind(category.key)
    .bind(i16::from(tier))
    .bind(operation_id)
    .execute(&mut **tx)
    .await?;
    if !category.secret && usize::from(tier) == category.goals.len() {
        sqlx::query(
            "INSERT INTO achievement_world_firsts (key, tier, player_id) VALUES ($1, $2, $3) \
             ON CONFLICT (key, tier) DO NOTHING",
        )
        .bind(category.key)
        .bind(i16::from(tier))
        .bind(player_id)
        .execute(&mut **tx)
        .await?;
    }
    crate::notifications::notify(
        tx,
        player_id,
        "ACHIEVEMENT",
        "ACHIEVEMENT_EARNED",
        &key,
        json!({"name": tier_name(category, tier)}),
        reward,
    )
    .await?;
    close_child_operation(tx, operation_id, player_id, "achievement.earned").await?;
    Ok(())
}

async fn check(pool: &PgPool, player_id: Uuid, discord: u64) -> Result<(), AchievementError> {
    let started: f64 = sqlx::query_scalar("SELECT EXTRACT(EPOCH FROM clock_timestamp())::float8")
        .fetch_one(pool)
        .await?;
    evaluate(pool, player_id, discord).await?;
    sqlx::query(
        "INSERT INTO achievement_checkpoints (player_id, checked_at) \
         SELECT id, to_timestamp($2) FROM players WHERE id = $1 AND status <> 'DELETED' \
         ON CONFLICT (player_id) DO UPDATE SET checked_at = EXCLUDED.checked_at",
    )
    .bind(player_id)
    .bind(started)
    .execute(pool)
    .await?;
    Ok(())
}

/// Evaluates players who committed something since they were last looked at; returns how many.
pub async fn achievement_sweep_v1(pool: &PgPool) -> Result<usize, AchievementError> {
    let started: f64 = sqlx::query_scalar("SELECT EXTRACT(EPOCH FROM clock_timestamp())::float8")
        .fetch_one(pool)
        .await?;
    // The overlap catches operations that committed late.
    let due: Vec<(Uuid, i64)> = sqlx::query_as(
        "SELECT p.id, p.discord_user_id FROM ( \
             SELECT o.player_id, MAX(o.committed_at) AS last FROM operations o \
              WHERE o.state = 'COMMITTED' AND o.kind <> $1 \
                AND o.committed_at > (SELECT swept_until - INTERVAL '5 minutes' FROM achievement_sweep) \
              GROUP BY o.player_id) r \
           JOIN players p ON p.id = r.player_id AND p.status = 'ACTIVE' \
           LEFT JOIN achievement_checkpoints c ON c.player_id = p.id \
          WHERE c.checked_at IS NULL OR c.checked_at < r.last \
          ORDER BY r.last LIMIT $2",
    )
    .bind(REWARD_KIND)
    .bind(SWEEP_BATCH)
    .fetch_all(pool)
    .await?;
    let mut failure = None;
    for (player_id, discord) in &due {
        // One broken account must not stop the others.
        if let Err(error) = check(pool, *player_id, discord.unsigned_abs()).await {
            failure = Some(error);
        }
    }
    if let Some(error) = failure {
        return Err(error);
    }
    if i64::try_from(due.len()).is_ok_and(|count| count < SWEEP_BATCH) {
        sqlx::query("UPDATE achievement_sweep SET swept_until = to_timestamp($1)")
            .bind(started)
            .execute(pool)
            .await?;
    }
    Ok(due.len())
}

/// Evaluates the player now and returns what `/achievements` shows.
pub async fn achievement_board_v1(
    pool: &PgPool,
    discord_user_id: u64,
) -> Result<AchievementBoard, AchievementError> {
    let player_id = player(pool, discord_user_id).await?;
    let values = evaluate(pool, player_id, discord_user_id).await?;
    let held = earned(pool, player_id).await?;
    let firsts: Vec<(String, i64, bool)> = sqlx::query_as(
        "SELECT w.key, p.discord_user_id, p.status = 'DELETED' OR (p.id <> $1 \
                AND s.public_fields IS NOT NULL AND NOT 'ACHIEVEMENTS' = ANY (s.public_fields)) \
           FROM achievement_world_firsts w JOIN players p ON p.id = w.player_id \
           LEFT JOIN player_settings s ON s.player_id = p.id",
    )
    .bind(player_id)
    .fetch_all(pool)
    .await?;
    let mut categories = Vec::new();
    let mut secrets_found = Vec::new();
    for category in &ACHIEVEMENTS {
        let Some(tier) = held.get(category.key).copied() else {
            continue;
        };
        if category.secret {
            secrets_found.push(category.name);
            continue;
        }
        let world_first =
            firsts
                .iter()
                .find(|first| first.0 == category.key)
                .map(|(_, discord, hidden)| {
                    if *hidden {
                        WorldFirst::Anonymous
                    } else {
                        WorldFirst::Player(discord.unsigned_abs())
                    }
                });
        categories.push(AchievementProgress {
            name: category.name,
            tier,
            tiers: u8::try_from(category.goals.len()).unwrap_or(u8::MAX),
            value: values.get(category.key).copied().unwrap_or(0),
            next_goal: category.goals.get(usize::from(tier)).copied(),
            world_first,
        });
    }
    Ok(AchievementBoard {
        categories,
        secrets_found,
        secrets_total: ACHIEVEMENTS.iter().filter(|c| c.secret).count(),
    })
}

/// Sets the achievements shown on the profile; an empty text clears them. Returns their names.
pub async fn select_achievements_v1(
    pool: &PgPool,
    discord_user_id: u64,
    text: &str,
) -> Result<Vec<String>, AchievementError> {
    let player_id = player(pool, discord_user_id).await?;
    let picks = parse_picks(text);
    let unique: HashSet<&str> = picks.iter().copied().collect();
    if picks.len() > ACHIEVEMENT_PICKS || unique.len() != picks.len() {
        return Err(AchievementError::TooManyPicks);
    }
    let held = earned(pool, player_id).await?;
    let names = picks
        .iter()
        .map(|key| {
            let tier = held.get(*key).ok_or(AchievementError::NotEarned)?;
            let category = category(key).ok_or(AchievementError::NotEarned)?;
            Ok(tier_name(category, *tier))
        })
        .collect::<Result<Vec<_>, AchievementError>>()?;
    sqlx::query(
        "INSERT INTO player_showcase (player_id, selected) VALUES ($1, $2) \
         ON CONFLICT (player_id) DO UPDATE SET selected = EXCLUDED.selected",
    )
    .bind(player_id)
    .bind(&picks)
    .execute(pool)
    .await?;
    Ok(names)
}

async fn showcase_row(
    pool: &PgPool,
    player_id: Uuid,
) -> Result<(Vec<String>, Option<String>), sqlx::Error> {
    Ok(
        sqlx::query_as("SELECT selected, title FROM player_showcase WHERE player_id = $1")
            .bind(player_id)
            .fetch_optional(pool)
            .await?
            .unwrap_or_default(),
    )
}

pub async fn profile_showcase_v1(
    pool: &PgPool,
    discord_user_id: u64,
) -> Result<Showcase, AchievementError> {
    let player_id = player(pool, discord_user_id).await?;
    let (selected, title) = showcase_row(pool, player_id).await?;
    let held = earned(pool, player_id).await?;
    let keys = if selected.is_empty() {
        sqlx::query_scalar(
            "SELECT key FROM player_achievements WHERE player_id = $1 GROUP BY key \
              ORDER BY MAX(tier) DESC, MAX(earned_at) DESC, key LIMIT $2",
        )
        .bind(player_id)
        .bind(i64::try_from(ACHIEVEMENT_PICKS).unwrap_or(i64::MAX))
        .fetch_all(pool)
        .await?
    } else {
        selected
    };
    let achievements = keys
        .iter()
        .filter_map(|key| Some(tier_name(category(key)?, *held.get(key)?)))
        .collect();
    Ok(Showcase {
        title,
        achievements,
    })
}

fn owned_titles(held: &HashMap<String, u8>) -> Vec<&'static str> {
    TITLES
        .iter()
        .filter(|(_, key, tier)| held.get(*key).is_some_and(|have| have >= tier))
        .map(|(title, ..)| *title)
        .collect()
}

pub async fn title_list_v1(
    pool: &PgPool,
    discord_user_id: u64,
) -> Result<TitleList, AchievementError> {
    let player_id = player(pool, discord_user_id).await?;
    Ok(TitleList {
        owned: owned_titles(&earned(pool, player_id).await?),
        equipped: showcase_row(pool, player_id).await?.1,
    })
}

/// Equips an owned title, or none. Returns the equipped title.
pub async fn equip_title_v1(
    pool: &PgPool,
    discord_user_id: u64,
    title: Option<&str>,
) -> Result<Option<&'static str>, AchievementError> {
    let player_id = player(pool, discord_user_id).await?;
    let title = match title {
        None => None,
        Some(wanted) => Some(
            owned_titles(&earned(pool, player_id).await?)
                .into_iter()
                .find(|owned| normal(owned) == normal(wanted))
                .ok_or(AchievementError::UnknownTitle)?,
        ),
    };
    sqlx::query(
        "INSERT INTO player_showcase (player_id, title) VALUES ($1, $2) \
         ON CONFLICT (player_id) DO UPDATE SET title = EXCLUDED.title",
    )
    .bind(player_id)
    .bind(title)
    .execute(pool)
    .await?;
    Ok(title)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiers_unlock_at_their_thresholds() {
        let goals = [10, 100, 1_000];
        for (value, tier) in [(0, 0), (9, 0), (10, 1), (999, 2), (1_000_000, 3)] {
            assert_eq!(tiers_reached(&goals, value), tier, "{value}");
        }
    }

    #[test]
    fn the_catalogue_is_consistent() {
        let keys: HashSet<&str> = ACHIEVEMENTS.iter().map(|c| c.key).collect();
        assert_eq!(keys.len(), ACHIEVEMENTS.len());
        for c in &ACHIEVEMENTS {
            assert!(
                c.goals.windows(2).all(|pair| pair[0] < pair[1]),
                "{}",
                c.key
            );
        }
        for (title, key, tier) in TITLES {
            let goals = category(key).expect(title).goals;
            assert!(usize::from(tier) <= goals.len(), "{title}");
        }
    }

    #[test]
    fn picks_accept_names_and_keys() {
        assert_eq!(parse_picks("Monster Hunter"), ["monster_hunter"]);
        assert_eq!(parse_picks("angler tycoon"), ["angler", "tycoon"]);
        assert_eq!(
            parse_picks("monster hunter, Angler"),
            ["monster_hunter", "angler"]
        );
        assert_eq!(parse_picks("nothing"), [""]);
        assert!(parse_picks("").is_empty());
    }
}
