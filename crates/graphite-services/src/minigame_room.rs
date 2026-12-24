//! What every multiplayer room shares (Spec §93.3-93.4): the Ready Check, the owner's authority over
//! who takes part, and the thread a room lives in. Rules of a game stay in its own module, and Voice
//! Werewolf has a table of its own.
//!
//! The owner has no authority over a running match, and a room ends with its match, so removing
//! someone is possible in the lobby only.

use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use crate::bomb_party::{BombError, settle, snowflake, unsnowflake};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RoomAction {
    Ready(bool),
    Lock(bool),
    Invite(u64),
    Kick(u64),
    Ban(u64),
    Unban(u64),
    Transfer(u64),
    Close,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RoomView {
    pub owner: u64,
    pub locked: bool,
    pub started: bool,
    /// Everyone in seat order, and whether they are ready. The owner always is.
    pub players: Vec<(u64, bool)>,
}

/// Refuses people the owner locked out. Called with the match locked.
pub(crate) async fn check_entry(
    tx: &mut Transaction<'_, Postgres>,
    user: i64,
    id: Uuid,
) -> Result<(), BombError> {
    let (locked, access): (bool, Option<String>) = sqlx::query_as(
        "SELECT m.locked, g.access FROM minigame_matches m \
           LEFT JOIN minigame_match_guests g ON g.match_id = m.id AND g.discord_user_id = $2 \
          WHERE m.id = $1",
    )
    .bind(id)
    .bind(user)
    .fetch_one(&mut **tx)
    .await?;
    match access.as_deref() {
        Some("BANNED") => Err(BombError::RoomBanned),
        None if locked => Err(BombError::RoomLocked),
        _ => Ok(()),
    }
}

/// The Ready Check of a lobby about to start. Called with the match locked.
pub(crate) async fn require_ready(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
) -> Result<(), BombError> {
    let waiting: Vec<i64> = sqlx::query_scalar(
        "SELECT p.discord_user_id FROM minigame_match_players p \
           JOIN minigame_matches m ON m.id = p.match_id \
          WHERE p.match_id = $1 AND NOT p.ready AND p.discord_user_id <> m.owner_discord \
          ORDER BY p.seat, p.discord_user_id",
    )
    .bind(id)
    .fetch_all(&mut **tx)
    .await?;
    if !waiting.is_empty() {
        let names: Vec<String> = waiting.iter().map(|user| format!("<@{user}>")).collect();
        return Err(BombError::NotReady(names.join(" ")));
    }
    // Joining takes the next seat, which is taken twice after someone in the middle has left.
    sqlx::query(
        "UPDATE minigame_match_players p SET seat = o.seat FROM ( \
             SELECT discord_user_id, \
                    (row_number() OVER (ORDER BY seat, discord_user_id) - 1)::INTEGER AS seat \
               FROM minigame_match_players WHERE match_id = $1) o \
          WHERE p.match_id = $1 AND p.discord_user_id = o.discord_user_id",
    )
    .bind(id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// The room a command in `channel_id` is about: the one played there, else one opened from there,
/// first the caller's own and then the newest.
pub async fn find_room_v1(
    pool: &PgPool,
    channel_id: u64,
    user: u64,
    game: Option<&str>,
) -> Result<Option<u64>, BombError> {
    let found: Option<i64> = sqlx::query_scalar(
        "SELECT m.channel_id FROM minigame_matches m \
          WHERE m.state IN ('LOBBY', 'ACTIVE') AND m.game <> 'WEREWOLF' \
            AND ($3::TEXT IS NULL OR m.game = $3) \
            AND (m.channel_id = $1 OR m.parent_channel_id = $1) \
          ORDER BY m.channel_id = $1 DESC, \
                EXISTS (SELECT 1 FROM minigame_player_leases l \
                         WHERE l.match_id = m.id AND l.discord_user_id = $2) DESC, \
                m.created_at DESC \
          LIMIT 1",
    )
    .bind(snowflake(channel_id)?)
    .bind(snowflake(user)?)
    .bind(game)
    .fetch_optional(pool)
    .await?;
    found.map(unsnowflake).transpose()
}

/// Whether this channel is the thread of an open room.
pub async fn is_room_thread_v1(pool: &PgPool, channel_id: u64) -> Result<bool, BombError> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM minigame_matches WHERE channel_id = $1 \
                AND parent_channel_id IS NOT NULL AND thread_closed_at IS NULL)",
    )
    .bind(snowflake(channel_id)?)
    .fetch_one(pool)
    .await?)
}

/// Moves a lobby made under a placeholder to its thread.
pub async fn place_room_v1(
    pool: &PgPool,
    placeholder: u64,
    thread: u64,
    parent: u64,
) -> Result<(), BombError> {
    let moved = sqlx::query(
        "UPDATE minigame_matches SET channel_id = $2, parent_channel_id = $3 \
          WHERE channel_id = $1 AND state = 'LOBBY'",
    )
    .bind(snowflake(placeholder)?)
    .bind(snowflake(thread)?)
    .bind(snowflake(parent)?)
    .execute(pool)
    .await?;
    if moved.rows_affected() == 1 {
        Ok(())
    } else {
        Err(BombError::NoLobby)
    }
}

/// Drops a lobby whose thread could not be made.
pub async fn drop_room_v1(pool: &PgPool, placeholder: u64) -> Result<(), BombError> {
    let mut tx = pool.begin().await?;
    let id: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM minigame_matches WHERE channel_id = $1 AND state = 'LOBBY' FOR UPDATE",
    )
    .bind(snowflake(placeholder)?)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some(id) = id {
        settle(&mut tx, id, "CANCELLED", None).await?;
    }
    tx.commit().await?;
    Ok(())
}

async fn load(tx: &mut Transaction<'_, Postgres>, id: Uuid) -> Result<RoomView, BombError> {
    let (owner, locked, state): (i64, bool, String) =
        sqlx::query_as("SELECT owner_discord, locked, state FROM minigame_matches WHERE id = $1")
            .bind(id)
            .fetch_one(&mut **tx)
            .await?;
    let players: Vec<(i64, bool)> = sqlx::query_as(
        "SELECT discord_user_id, ready FROM minigame_match_players \
          WHERE match_id = $1 ORDER BY seat, discord_user_id",
    )
    .bind(id)
    .fetch_all(&mut **tx)
    .await?;
    Ok(RoomView {
        owner: unsnowflake(owner)?,
        locked,
        started: state == "ACTIVE",
        players: players
            .into_iter()
            .map(|(user, ready)| Ok((unsnowflake(user)?, ready || user == owner)))
            .collect::<Result<_, BombError>>()?,
    })
}

pub async fn room_view_v1(pool: &PgPool, channel_id: u64) -> Result<RoomView, BombError> {
    let mut tx = pool.begin().await?;
    let id: Uuid = sqlx::query_scalar(
        "SELECT id FROM minigame_matches WHERE channel_id = $1 AND state IN ('LOBBY', 'ACTIVE')",
    )
    .bind(snowflake(channel_id)?)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(BombError::NoLobby)?;
    load(&mut tx, id).await
}

async fn remove(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    user: i64,
) -> Result<bool, BombError> {
    let removed = sqlx::query(
        "DELETE FROM minigame_match_players WHERE match_id = $1 AND discord_user_id = $2",
    )
    .bind(id)
    .bind(user)
    .execute(&mut **tx)
    .await?;
    sqlx::query("DELETE FROM minigame_player_leases WHERE match_id = $1 AND discord_user_id = $2")
        .bind(id)
        .bind(user)
        .execute(&mut **tx)
        .await?;
    Ok(removed.rows_affected() == 1)
}

async fn set_guest(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    user: i64,
    access: &str,
) -> Result<(), BombError> {
    sqlx::query(
        "INSERT INTO minigame_match_guests (match_id, discord_user_id, access) VALUES ($1, $2, $3) \
         ON CONFLICT (match_id, discord_user_id) DO UPDATE SET access = EXCLUDED.access",
    )
    .bind(id)
    .bind(user)
    .bind(access)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Carries out one action in the lobby played in `channel_id` and returns the room after it.
pub async fn room_action_v1(
    pool: &PgPool,
    channel_id: u64,
    user: u64,
    action: RoomAction,
) -> Result<RoomView, BombError> {
    let (channel, user) = (snowflake(channel_id)?, snowflake(user)?);
    let mut tx = pool.begin().await?;
    let (id, owner, state): (Uuid, i64, String) = sqlx::query_as(
        "SELECT id, owner_discord, state FROM minigame_matches \
          WHERE channel_id = $1 AND state IN ('LOBBY', 'ACTIVE') AND game <> 'WEREWOLF' FOR UPDATE",
    )
    .bind(channel)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(BombError::NoLobby)?;
    if !matches!(action, RoomAction::Ready(_)) && owner != user {
        return Err(BombError::NotOwner);
    }
    if state != "LOBBY" {
        return Err(BombError::RoomRunning);
    }
    let other = |target: u64| {
        let target = snowflake(target)?;
        if target == user {
            return Err(BombError::BadStatement("choose someone else"));
        }
        Ok(target)
    };
    match action {
        RoomAction::Ready(ready) => {
            let changed = sqlx::query(
                "UPDATE minigame_match_players SET ready = $3 \
                  WHERE match_id = $1 AND discord_user_id = $2",
            )
            .bind(id)
            .bind(user)
            .bind(ready)
            .execute(&mut *tx)
            .await?;
            if changed.rows_affected() == 0 {
                return Err(BombError::NotInMatch);
            }
        }
        RoomAction::Lock(locked) => {
            sqlx::query("UPDATE minigame_matches SET locked = $2 WHERE id = $1")
                .bind(id)
                .bind(locked)
                .execute(&mut *tx)
                .await?;
        }
        RoomAction::Invite(target) => set_guest(&mut tx, id, other(target)?, "INVITED").await?,
        RoomAction::Kick(target) => {
            let target = other(target)?;
            if !remove(&mut tx, id, target).await? {
                return Err(BombError::BadStatement("that person is not in this room"));
            }
            // An old invitation must not let them straight back into a locked room.
            sqlx::query(
                "DELETE FROM minigame_match_guests WHERE match_id = $1 AND discord_user_id = $2",
            )
            .bind(id)
            .bind(target)
            .execute(&mut *tx)
            .await?;
        }
        RoomAction::Ban(target) => {
            let target = other(target)?;
            remove(&mut tx, id, target).await?;
            set_guest(&mut tx, id, target, "BANNED").await?;
        }
        RoomAction::Unban(target) => {
            sqlx::query(
                "DELETE FROM minigame_match_guests \
                  WHERE match_id = $1 AND discord_user_id = $2 AND access = 'BANNED'",
            )
            .bind(id)
            .bind(other(target)?)
            .execute(&mut *tx)
            .await?;
        }
        RoomAction::Transfer(target) => {
            let target = other(target)?;
            let changed = sqlx::query(
                "UPDATE minigame_matches m SET owner_discord = $2 WHERE id = $1 AND EXISTS ( \
                    SELECT 1 FROM minigame_match_players p \
                     WHERE p.match_id = m.id AND p.discord_user_id = $2)",
            )
            .bind(id)
            .bind(target)
            .execute(&mut *tx)
            .await?;
            if changed.rows_affected() == 0 {
                return Err(BombError::BadStatement("that person is not in this room"));
            }
        }
        RoomAction::Close => settle(&mut tx, id, "CANCELLED", None).await?,
    }
    let view = load(&mut tx, id).await?;
    tx.commit().await?;
    Ok(view)
}

/// Threads of rooms that ended at least a minute ago (PROPOSED), so people can read the result.
pub async fn finished_room_threads_v1(pool: &PgPool) -> Result<Vec<u64>, BombError> {
    let threads: Vec<i64> = sqlx::query_scalar(
        "SELECT channel_id FROM minigame_matches \
          WHERE parent_channel_id IS NOT NULL AND thread_closed_at IS NULL \
            AND state NOT IN ('LOBBY', 'ACTIVE') \
            AND ended_at < clock_timestamp() - interval '1 minute' \
            AND NOT EXISTS (SELECT 1 FROM minigame_matches o \
                WHERE o.channel_id = minigame_matches.channel_id AND o.state IN ('LOBBY', 'ACTIVE')) \
          ORDER BY ended_at LIMIT 5",
    )
    .fetch_all(pool)
    .await?;
    threads.into_iter().map(unsnowflake).collect()
}

pub async fn room_thread_closed_v1(pool: &PgPool, thread: u64) -> Result<(), BombError> {
    sqlx::query(
        "UPDATE minigame_matches SET thread_closed_at = clock_timestamp() \
          WHERE channel_id = $1 AND parent_channel_id IS NOT NULL AND thread_closed_at IS NULL \
            AND state NOT IN ('LOBBY', 'ACTIVE')",
    )
    .bind(snowflake(thread)?)
    .execute(pool)
    .await?;
    Ok(())
}
