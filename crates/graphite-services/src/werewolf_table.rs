//! The Discord side of a Werewolf match (Spec §93.19): its game thread and voice room, who must be
//! muted, SYSTEM_PAUSED, day messages kept as evidence, moderator interference and reports.
//!
//! This module only stores facts and derives the wanted state; the bot applies it to Discord.

use sqlx::{PgPool, Row};
use uuid::Uuid;

use crate::bomb_party::{BombError, snowflake, unsnowflake};
use crate::werewolf::{Role, early_end_threshold};
use crate::werewolf_room::{Phase, Room};

/// Interference by one person that ends in a one-day Werewolf ban. PROPOSED.
pub const WEREWOLF_INTERFERENCE_LIMIT: i64 = 4;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WerewolfTableState {
    Lobby,
    Active,
    /// The match is over; the table still has to be cleaned up.
    Finished,
}

/// Everything the bot needs to run one table.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WerewolfTable {
    pub match_id: Uuid,
    pub guild: u64,
    /// The game thread.
    pub thread: u64,
    /// The channel the thread belongs to.
    pub home: u64,
    pub voice: u64,
    pub voice_temporary: bool,
    pub wolf_channel: Option<u64>,
    pub board: Option<u64>,
    pub owner: u64,
    pub state: WerewolfTableState,
    pub paused: bool,
    pub phase: Option<Phase>,
    /// The role being called at night.
    pub calling: Option<Role>,
    /// Every participant, with whether they are ready (lobby).
    pub players: Vec<(u64, bool)>,
    pub alive: Vec<u64>,
    /// Living Wolves.
    pub wolves: Vec<u64>,
    pub defendant: Option<u64>,
    pub voted: usize,
    pub early: usize,
    pub early_needed: usize,
    pub deadline_unix: i64,
}

impl WerewolfTable {
    /// Who may speak in the voice room now. `None` means everybody (the lobby).
    #[must_use]
    pub fn speakers(&self) -> Option<Vec<u64>> {
        if self.state != WerewolfTableState::Active {
            return None;
        }
        Some(match self.phase {
            Some(Phase::Discussion | Phase::Lock | Phase::Runoff | Phase::Final) => {
                self.alive.clone()
            }
            Some(Phase::Defense) => self.defendant.into_iter().collect(),
            _ => Vec::new(),
        })
    }

    /// Whether players may write in the game thread.
    #[must_use]
    pub const fn is_day(&self) -> bool {
        matches!(
            self.phase,
            Some(Phase::Discussion | Phase::Lock | Phase::Runoff | Phase::Defense | Phase::Final)
        )
    }
}

/// Binds a new lobby to its thread and voice room; `false` if the server already has a table.
pub async fn werewolf_bind_table_v1(
    pool: &PgPool,
    thread: u64,
    home: u64,
    voice: u64,
    voice_temporary: bool,
) -> Result<bool, BombError> {
    Ok(sqlx::query(
        "INSERT INTO werewolf_tables (match_id, guild_id, home_channel_id, voice_channel_id, \
                                      voice_temporary) \
         SELECT id, guild_id, $2, $3, $4 FROM minigame_matches \
          WHERE channel_id = $1 AND game = 'WEREWOLF' AND state = 'LOBBY' \
         ON CONFLICT DO NOTHING",
    )
    .bind(snowflake(thread)?)
    .bind(snowflake(home)?)
    .bind(snowflake(voice)?)
    .bind(voice_temporary)
    .execute(pool)
    .await?
    .rows_affected()
        == 1)
}

pub async fn werewolf_tables_v1(pool: &PgPool) -> Result<Vec<WerewolfTable>, BombError> {
    let rows = sqlx::query(
        "SELECT t.match_id, t.guild_id, t.home_channel_id, t.voice_channel_id, t.voice_temporary, \
                t.wolf_channel_id, t.board_message_id, m.channel_id, m.owner_discord, m.state, \
                w.room, w.paused_at IS NOT NULL AS paused, \
                COALESCE(EXTRACT(EPOCH FROM w.phase_deadline)::BIGINT, 0) AS deadline, \
                ARRAY(SELECT p.discord_user_id FROM minigame_match_players p \
                       WHERE p.match_id = m.id ORDER BY p.seat, p.discord_user_id) AS players, \
                ARRAY(SELECT p.ready FROM minigame_match_players p \
                       WHERE p.match_id = m.id ORDER BY p.seat, p.discord_user_id) AS ready \
           FROM werewolf_tables t JOIN minigame_matches m ON m.id = t.match_id \
           LEFT JOIN minigame_werewolf w ON w.match_id = t.match_id",
    )
    .fetch_all(pool)
    .await?;
    let mut tables = Vec::with_capacity(rows.len());
    for row in rows {
        let room: Option<serde_json::Value> = row.try_get("room")?;
        let room: Option<Room> = room
            .map(serde_json::from_value)
            .transpose()
            .map_err(|_| BombError::InvalidStoredState)?;
        let id = |column: &str| -> Result<u64, BombError> { unsnowflake(row.try_get(column)?) };
        let optional = |column: &str| -> Result<Option<u64>, BombError> {
            row.try_get::<Option<i64>, _>(column)?
                .map(unsnowflake)
                .transpose()
        };
        let players: Vec<i64> = row.try_get("players")?;
        let ready: Vec<bool> = row.try_get("ready")?;
        let state = match row.try_get::<String, _>("state")?.as_str() {
            "LOBBY" => WerewolfTableState::Lobby,
            "ACTIVE" => WerewolfTableState::Active,
            _ => WerewolfTableState::Finished,
        };
        let alive = room.as_ref().map(Room::living).unwrap_or_default();
        tables.push(WerewolfTable {
            match_id: row.try_get("match_id")?,
            guild: id("guild_id")?,
            thread: id("channel_id")?,
            home: id("home_channel_id")?,
            voice: id("voice_channel_id")?,
            voice_temporary: row.try_get("voice_temporary")?,
            wolf_channel: optional("wolf_channel_id")?,
            board: optional("board_message_id")?,
            owner: id("owner_discord")?,
            state,
            paused: row.try_get("paused")?,
            phase: room.as_ref().map(|room| room.phase),
            calling: room.as_ref().and_then(Room::calling),
            players: players
                .into_iter()
                .map(unsnowflake)
                .collect::<Result<Vec<_>, _>>()?
                .into_iter()
                .zip(ready)
                .collect(),
            wolves: room.as_ref().map(Room::living_wolves).unwrap_or_default(),
            defendant: room.as_ref().and_then(Room::accused),
            voted: room.as_ref().map_or(0, Room::votes_cast),
            early: room.as_ref().map_or(0, |room| room.early.len()),
            early_needed: early_end_threshold(alive.len()),
            deadline_unix: row.try_get("deadline")?,
            alive,
        });
    }
    Ok(tables)
}

/// Forgets a finished table once Discord has been cleaned up.
pub async fn werewolf_close_table_v1(pool: &PgPool, match_id: Uuid) -> Result<(), BombError> {
    sqlx::query("DELETE FROM werewolf_tables WHERE match_id = $1")
        .bind(match_id)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn werewolf_set_wolf_channel_v1(
    pool: &PgPool,
    match_id: Uuid,
    channel: Option<u64>,
) -> Result<(), BombError> {
    sqlx::query("UPDATE werewolf_tables SET wolf_channel_id = $2 WHERE match_id = $1")
        .bind(match_id)
        .bind(channel.map(snowflake).transpose()?)
        .execute(pool)
        .await?;
    Ok(())
}

/// Remembers the message that shows the running phase of the match in `thread`.
pub async fn werewolf_set_board_v1(
    pool: &PgPool,
    thread: u64,
    message: u64,
) -> Result<(), BombError> {
    sqlx::query(
        "UPDATE werewolf_tables t SET board_message_id = $2 FROM minigame_matches m \
          WHERE m.id = t.match_id AND m.channel_id = $1 AND m.state IN ('LOBBY', 'ACTIVE')",
    )
    .bind(snowflake(thread)?)
    .bind(snowflake(message)?)
    .execute(pool)
    .await?;
    Ok(())
}

/// Stops the phase clock; `true` if it was running.
pub async fn werewolf_pause_v1(pool: &PgPool, match_id: Uuid) -> Result<bool, BombError> {
    Ok(sqlx::query(
        "UPDATE minigame_werewolf w SET paused_at = clock_timestamp() FROM minigame_matches m \
          WHERE w.match_id = $1 AND m.id = w.match_id AND m.state = 'ACTIVE' AND w.paused_at IS NULL",
    )
    .bind(match_id)
    .execute(pool)
    .await?
    .rows_affected()
        == 1)
}

/// Restarts the phase clock with the time that was left; `true` if it was stopped.
pub async fn werewolf_resume_v1(pool: &PgPool, match_id: Uuid) -> Result<bool, BombError> {
    Ok(sqlx::query(
        "UPDATE minigame_werewolf SET \
                phase_deadline = phase_deadline + (clock_timestamp() - paused_at), \
                phase_started_at = phase_started_at + (clock_timestamp() - paused_at), \
                paused_at = NULL WHERE match_id = $1 AND paused_at IS NOT NULL",
    )
    .bind(match_id)
    .execute(pool)
    .await?
    .rows_affected()
        == 1)
}

/// Turns a lobby player's Ready on or off and returns the new value.
pub async fn werewolf_ready_v1(pool: &PgPool, thread: u64, user: u64) -> Result<bool, BombError> {
    sqlx::query_scalar(
        "UPDATE minigame_match_players p SET ready = NOT p.ready FROM minigame_matches m \
          WHERE m.id = p.match_id AND m.channel_id = $1 AND m.game = 'WEREWOLF' \
            AND m.state = 'LOBBY' AND p.discord_user_id = $2 RETURNING p.ready",
    )
    .bind(snowflake(thread)?)
    .bind(snowflake(user)?)
    .fetch_optional(pool)
    .await?
    .ok_or(BombError::NotInMatch)
}

/// Must be called before the mute is sent to Discord.
pub async fn werewolf_owe_unmute_v1(pool: &PgPool, guild: u64, user: u64) -> Result<(), BombError> {
    sqlx::query(
        "INSERT INTO werewolf_mutes (guild_id, discord_user_id) VALUES ($1, $2) \
         ON CONFLICT DO NOTHING",
    )
    .bind(snowflake(guild)?)
    .bind(snowflake(user)?)
    .execute(pool)
    .await?;
    Ok(())
}

/// Must be called after Discord accepted the unmute.
pub async fn werewolf_unmuted_v1(pool: &PgPool, guild: u64, user: u64) -> Result<(), BombError> {
    sqlx::query("DELETE FROM werewolf_mutes WHERE guild_id = $1 AND discord_user_id = $2")
        .bind(snowflake(guild)?)
        .bind(snowflake(user)?)
        .execute(pool)
        .await?;
    Ok(())
}

/// Everyone the bot muted and has not unmuted yet, as `(server, person)`.
pub async fn werewolf_owed_unmutes_v1(pool: &PgPool) -> Result<Vec<(u64, u64)>, BombError> {
    let rows: Vec<(i64, i64)> =
        sqlx::query_as("SELECT guild_id, discord_user_id FROM werewolf_mutes")
            .fetch_all(pool)
            .await?;
    rows.into_iter()
        .map(|(guild, user)| Ok((unsnowflake(guild)?, unsnowflake(user)?)))
        .collect()
}

/// Records a player's day message in the game thread.
pub async fn werewolf_day_message_v1(
    pool: &PgPool,
    match_id: Uuid,
    message: u64,
    user: u64,
    content: &str,
) -> Result<(), BombError> {
    sqlx::query(
        "INSERT INTO werewolf_day_messages (message_id, match_id, discord_user_id, content) \
         VALUES ($1, $2, $3, $4) ON CONFLICT DO NOTHING",
    )
    .bind(snowflake(message)?)
    .bind(match_id)
    .bind(snowflake(user)?)
    .bind(content)
    .execute(pool)
    .await?;
    Ok(())
}

/// The day messages still on Discord, at most 100, now marked as removed.
pub async fn werewolf_take_day_messages_v1(
    pool: &PgPool,
    match_id: Uuid,
) -> Result<Vec<u64>, BombError> {
    let ids: Vec<i64> = sqlx::query_scalar(
        "UPDATE werewolf_day_messages SET removed = TRUE WHERE message_id IN ( \
             SELECT message_id FROM werewolf_day_messages WHERE match_id = $1 AND NOT removed \
              ORDER BY sent_at LIMIT 100) RETURNING message_id",
    )
    .bind(match_id)
    .fetch_all(pool)
    .await?;
    ids.into_iter().map(unsnowflake).collect()
}

/// Deletes evidence: a day after it was written, or 30 days if the match was reported. PROPOSED.
pub async fn werewolf_expire_evidence_v1(pool: &PgPool) -> Result<u64, BombError> {
    Ok(sqlx::query(
        "DELETE FROM werewolf_day_messages d WHERE d.sent_at < now() - interval '1 day' \
            AND (d.sent_at < now() - interval '30 days' \
                 OR NOT EXISTS (SELECT 1 FROM werewolf_reports r WHERE r.match_id = d.match_id))",
    )
    .execute(pool)
    .await?
    .rows_affected())
}

/// Counts one more unmute by a moderator during a game; returns their total in 30 days.
pub async fn werewolf_interference_v1(
    pool: &PgPool,
    guild: u64,
    actor: u64,
) -> Result<i64, BombError> {
    sqlx::query("INSERT INTO werewolf_interference (guild_id, discord_user_id) VALUES ($1, $2)")
        .bind(snowflake(guild)?)
        .bind(snowflake(actor)?)
        .execute(pool)
        .await?;
    Ok(sqlx::query_scalar(
        "SELECT COUNT(*) FROM werewolf_interference \
          WHERE discord_user_id = $1 AND created_at > now() - interval '30 days'",
    )
    .bind(snowflake(actor)?)
    .fetch_one(pool)
    .await?)
}

/// Whether repeated interference keeps this person out of new games for a day.
pub async fn werewolf_restricted_v1(pool: &PgPool, user: u64) -> Result<bool, BombError> {
    Ok(sqlx::query_scalar(
        "SELECT COUNT(*) >= $2 AND COALESCE(MAX(created_at) > now() - interval '1 day', FALSE) \
           FROM werewolf_interference \
          WHERE discord_user_id = $1 AND created_at > now() - interval '30 days'",
    )
    .bind(snowflake(user)?)
    .bind(WEREWOLF_INTERFERENCE_LIMIT)
    .fetch_one(pool)
    .await?)
}

/// Files a report about the server's current table. Spectators may report too.
pub async fn werewolf_report_v1(
    pool: &PgPool,
    guild: u64,
    reporter: u64,
    category: &str,
) -> Result<(), BombError> {
    let category = category.to_ascii_uppercase();
    if ![
        "SPOILING",
        "SECRET_ACCESS_ABUSE",
        "VOICE_INTERFERENCE",
        "MODERATOR_ABUSE",
        "HARASSMENT",
        "OTHER",
    ]
    .contains(&category.as_str())
    {
        return Err(BombError::BadStatement("loại báo cáo không hợp lệ"));
    }
    let filed = sqlx::query(
        "INSERT INTO werewolf_reports (match_id, guild_id, reporter_discord, category) \
         SELECT match_id, guild_id, $2, $3 FROM werewolf_tables WHERE guild_id = $1 \
         ON CONFLICT (match_id, reporter_discord, category) \
         DO UPDATE SET category = EXCLUDED.category",
    )
    .bind(snowflake(guild)?)
    .bind(snowflake(reporter)?)
    .bind(category)
    .execute(pool)
    .await?;
    if filed.rows_affected() == 0 {
        return Err(BombError::NoActiveMatch);
    }
    Ok(())
}

/// The latest reports for operators, newest first: id, server, match, category, saved messages.
pub async fn werewolf_reports_v1(
    pool: &PgPool,
) -> Result<Vec<(i64, i64, Uuid, String, i64)>, BombError> {
    Ok(sqlx::query_as(
        "SELECT r.id, r.guild_id, r.match_id, r.category, \
                (SELECT COUNT(*) FROM werewolf_day_messages d WHERE d.match_id = r.match_id) \
           FROM werewolf_reports r ORDER BY r.id DESC LIMIT 10",
    )
    .fetch_all(pool)
    .await?)
}

/// The day messages kept for one report, oldest first.
pub async fn werewolf_report_evidence_v1(
    pool: &PgPool,
    report: i64,
) -> Result<Vec<(i64, String)>, BombError> {
    Ok(sqlx::query_as(
        "SELECT d.discord_user_id, d.content FROM werewolf_day_messages d \
           JOIN werewolf_reports r ON r.match_id = d.match_id WHERE r.id = $1 \
          ORDER BY d.sent_at LIMIT 200",
    )
    .bind(report)
    .fetch_all(pool)
    .await?)
}
