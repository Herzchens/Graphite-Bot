//! What every multiplayer room shares (Spec §93.3-93.4): the Ready Check, the owner's authority over
//! who takes part, and the thread a room lives in. Rules of a game stay in its own module, and Voice
//! Werewolf has a table of its own.
//!
//! The owner has no authority over a running match, so removing a player is possible in the lobby
//! only; spectators can be removed at any time.
//!
//! PROPOSED: a room has a 6-character invite code once its owner asks for one; up to 20 spectators
//! read the thread without playing or earning; up to 16 people wait for a seat (joining a full or
//! running room queues, holding no lease) and are seated in order; after a settled match the owner
//! may "play again" with the players who are still free, everyone unready.

use sqlx::{Acquire, PgPool, Postgres, Transaction};
use uuid::Uuid;

use crate::bomb_party::{
    BombError, Draw, claim_lease, constraint_of, settle, snowflake, unsnowflake,
};

const MAX_SPECTATORS: i64 = 20;
const MAX_QUEUE: i64 = 16;
const CODE_LETTERS: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";

/// Seats of a room of this game.
fn capacity(game: &str) -> i64 {
    if game == "TWO_TRUTHS" { 12 } else { 8 }
}

/// The command word of a stored game.
fn word_of(game: &str) -> Result<&'static str, BombError> {
    Ok(match game {
        "BOMB_PARTY" => "bomb",
        "TYPING_RELAY" => "relay",
        "HANGMAN_ROOM" => "hroom",
        "MATH_ROOM" => "mrush",
        "GUESSR_ROOM" => "groom",
        "TRIVIA_ROOM" => "troom",
        "WORDLE_ROOM" => "wroom",
        "TYPING_RACE" => "race",
        "TWO_TRUTHS" => "truths",
        _ => return Err(BombError::InvalidStoredState),
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RoomAction {
    Ready(bool),
    Lock(bool),
    Invite(u64),
    Kick(u64),
    Ban(u64),
    Unban(u64),
    Transfer(u64),
    /// The owner lets someone watch.
    Spectator(u64),
    Close,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RoomView {
    pub owner: u64,
    pub locked: bool,
    pub started: bool,
    /// Everyone in seat order, and whether they are ready. The owner always is.
    pub players: Vec<(u64, bool)>,
    pub spectators: Vec<u64>,
    /// Waiting for a seat, first in line first.
    pub queued: Vec<u64>,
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
    let spectators: Vec<i64> = sqlx::query_scalar(
        "SELECT discord_user_id FROM minigame_match_spectators \
          WHERE match_id = $1 ORDER BY discord_user_id",
    )
    .bind(id)
    .fetch_all(&mut **tx)
    .await?;
    let queued: Vec<i64> = sqlx::query_scalar(
        "SELECT discord_user_id FROM minigame_match_queue \
          WHERE match_id = $1 ORDER BY queued_at, discord_user_id",
    )
    .bind(id)
    .fetch_all(&mut **tx)
    .await?;
    Ok(RoomView {
        spectators: spectators
            .into_iter()
            .map(unsnowflake)
            .collect::<Result<_, _>>()?,
        queued: queued
            .into_iter()
            .map(unsnowflake)
            .collect::<Result<_, _>>()?,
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

/// Forgets that someone was watching or waiting; true if they were.
async fn forget(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    user: i64,
) -> Result<bool, BombError> {
    let watching = sqlx::query(
        "DELETE FROM minigame_match_spectators WHERE match_id = $1 AND discord_user_id = $2",
    )
    .bind(id)
    .bind(user)
    .execute(&mut **tx)
    .await?;
    let waiting = sqlx::query(
        "DELETE FROM minigame_match_queue WHERE match_id = $1 AND discord_user_id = $2",
    )
    .bind(id)
    .bind(user)
    .execute(&mut **tx)
    .await?;
    Ok(watching.rows_affected() + waiting.rows_affected() > 0)
}

/// Adds a spectator who is neither playing nor banned. Called with the match locked.
async fn add_spectator(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    user: i64,
) -> Result<(), BombError> {
    let (banned, playing, watching): (bool, bool, i64) = sqlx::query_as(
        "SELECT EXISTS (SELECT 1 FROM minigame_match_guests \
                         WHERE match_id = $1 AND discord_user_id = $2 AND access = 'BANNED'), \
                EXISTS (SELECT 1 FROM minigame_match_players \
                         WHERE match_id = $1 AND discord_user_id = $2), \
                (SELECT count(*) FROM minigame_match_spectators \
                  WHERE match_id = $1 AND discord_user_id <> $2)",
    )
    .bind(id)
    .bind(user)
    .fetch_one(&mut **tx)
    .await?;
    if banned {
        return Err(BombError::RoomBanned);
    }
    if playing {
        return Err(BombError::BadStatement("players cannot also spectate"));
    }
    if watching >= MAX_SPECTATORS {
        return Err(BombError::BadStatement(
            "this room has no more spectator places",
        ));
    }
    sqlx::query(
        "INSERT INTO minigame_match_spectators (match_id, discord_user_id) VALUES ($1, $2) \
         ON CONFLICT DO NOTHING",
    )
    .bind(id)
    .bind(user)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// The open room played in `channel`, locked: `(id, game, owner, state, locked)`.
async fn lock_room(
    tx: &mut Transaction<'_, Postgres>,
    channel: i64,
) -> Result<(Uuid, String, i64, String, bool), BombError> {
    sqlx::query_as(
        "SELECT id, game, owner_discord, state, locked FROM minigame_matches \
          WHERE channel_id = $1 AND state IN ('LOBBY', 'ACTIVE') AND game <> 'WEREWOLF' FOR UPDATE",
    )
    .bind(channel)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(BombError::NoLobby)
}

/// Starts or stops watching the room played in `channel_id`.
pub async fn room_watch_v1(
    pool: &PgPool,
    channel_id: u64,
    user: u64,
    watch: bool,
) -> Result<(), BombError> {
    let (channel, user) = (snowflake(channel_id)?, snowflake(user)?);
    let mut tx = pool.begin().await?;
    let (id, _, _, _, locked) = lock_room(&mut tx, channel).await?;
    if watch {
        let invited: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM minigame_match_guests \
              WHERE match_id = $1 AND discord_user_id = $2 AND access = 'INVITED')",
        )
        .bind(id)
        .bind(user)
        .fetch_one(&mut *tx)
        .await?;
        if locked && !invited {
            return Err(BombError::RoomLocked);
        }
        add_spectator(&mut tx, id, user).await?;
    } else {
        let removed = sqlx::query(
            "DELETE FROM minigame_match_spectators WHERE match_id = $1 AND discord_user_id = $2",
        )
        .bind(id)
        .bind(user)
        .execute(&mut *tx)
        .await?;
        if removed.rows_affected() == 0 {
            return Err(BombError::BadStatement("you are not watching this room"));
        }
    }
    tx.commit().await?;
    Ok(())
}

/// Before a join: queues the caller if the room is running or full, and returns their place.
/// `None` means a seat can be taken with the game's own join.
pub async fn room_wait_v1(
    pool: &PgPool,
    channel_id: u64,
    user: u64,
) -> Result<Option<i64>, BombError> {
    let (channel, user) = (snowflake(channel_id)?, snowflake(user)?);
    let mut tx = pool.begin().await?;
    let (id, game, _, state, _) = lock_room(&mut tx, channel).await?;
    let (seated, playing, waiting): (i64, bool, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM minigame_match_players WHERE match_id = $1), \
                EXISTS (SELECT 1 FROM minigame_match_players \
                         WHERE match_id = $1 AND discord_user_id = $2), \
                (SELECT count(*) FROM minigame_match_queue \
                  WHERE match_id = $1 AND discord_user_id <> $2)",
    )
    .bind(id)
    .bind(user)
    .fetch_one(&mut *tx)
    .await?;
    if playing || (state == "LOBBY" && seated < capacity(&game) && waiting == 0) {
        return Ok(None);
    }
    crate::minigame_room::check_entry(&mut tx, user, id).await?;
    if waiting >= MAX_QUEUE {
        return Err(BombError::LobbyFull);
    }
    sqlx::query(
        "INSERT INTO minigame_match_queue (match_id, discord_user_id) VALUES ($1, $2) \
         ON CONFLICT DO NOTHING",
    )
    .bind(id)
    .bind(user)
    .execute(&mut *tx)
    .await?;
    let place: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM minigame_match_queue q WHERE q.match_id = $1 AND q.queued_at <= \
            (SELECT queued_at FROM minigame_match_queue \
              WHERE match_id = $1 AND discord_user_id = $2)",
    )
    .bind(id)
    .bind(user)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Some(place))
}

/// Takes the caller off the waiting list; false if they were not on it.
pub async fn room_unqueue_v1(pool: &PgPool, channel_id: u64, user: u64) -> Result<bool, BombError> {
    let removed = sqlx::query(
        "DELETE FROM minigame_match_queue q USING minigame_matches m \
          WHERE q.match_id = m.id AND m.channel_id = $1 AND m.state IN ('LOBBY', 'ACTIVE') \
            AND q.discord_user_id = $2",
    )
    .bind(snowflake(channel_id)?)
    .bind(snowflake(user)?)
    .execute(pool)
    .await?;
    Ok(removed.rows_affected() > 0)
}

/// Claims a seat for `user` at `seat`, or leaves the transaction as it was.
async fn try_seat(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    user: i64,
    seat: i64,
) -> Result<bool, BombError> {
    let mut attempt = tx.begin().await?;
    match claim_lease(&mut attempt, user, id).await {
        Ok(()) => {}
        Err(error @ BombError::Database(_)) => return Err(error),
        // Busy elsewhere, banned or locked out.
        Err(_) => {
            attempt.rollback().await?;
            return Ok(false);
        }
    }
    sqlx::query(
        "INSERT INTO minigame_match_players (match_id, discord_user_id, seat) VALUES ($1, $2, $3)",
    )
    .bind(id)
    .bind(user)
    .bind(i32::try_from(seat).map_err(|_| BombError::InvalidStoredState)?)
    .execute(&mut *attempt)
    .await?;
    attempt.commit().await?;
    Ok(true)
}

/// Seats waiting people in the free seats of the lobby in `channel_id`; returns who got one.
pub async fn room_fill_v1(pool: &PgPool, channel_id: u64) -> Result<Vec<u64>, BombError> {
    let channel = snowflake(channel_id)?;
    let mut filled = Vec::new();
    // One transaction each: they come in queue order, and two rooms that hold the seat locks of
    // several people could wait for each other.
    loop {
        match seat_next(pool, channel).await {
            Ok(Some((user, true))) => filled.push(unsnowflake(user)?),
            Ok(Some((_, false))) => {}
            // Whoever has a seat already is announced; the next room command goes on from here.
            Err(error) if filled.is_empty() => return Err(error),
            Ok(None) | Err(_) => return Ok(filled),
        }
    }
}

/// Takes the first person off the waiting list if there is a free seat: who, and whether they got
/// it.
async fn seat_next(pool: &PgPool, channel: i64) -> Result<Option<(i64, bool)>, BombError> {
    let mut tx = pool.begin().await?;
    let found: Option<(Uuid, String)> = sqlx::query_as(
        "SELECT id, game FROM minigame_matches \
          WHERE channel_id = $1 AND state = 'LOBBY' AND game <> 'WEREWOLF' FOR UPDATE",
    )
    .bind(channel)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((id, game)) = found else {
        return Ok(None);
    };
    let (seated, next): (i64, Option<i64>) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM minigame_match_players WHERE match_id = $1), \
                (SELECT discord_user_id FROM minigame_match_queue \
                  WHERE match_id = $1 ORDER BY queued_at, discord_user_id LIMIT 1)",
    )
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    let Some(user) = next.filter(|_| seated < capacity(&game)) else {
        return Ok(None);
    };
    let got_it = try_seat(&mut tx, id, user, seated).await?;
    sqlx::query("DELETE FROM minigame_match_queue WHERE match_id = $1 AND discord_user_id = $2")
        .bind(id)
        .bind(user)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Some((user, got_it)))
}

/// The room's invite code, made on the owner's first request.
pub async fn room_code_v1(pool: &PgPool, channel_id: u64, user: u64) -> Result<String, BombError> {
    let (channel, user) = (snowflake(channel_id)?, snowflake(user)?);
    let mut tx = pool.begin().await?;
    let (id, _, owner, _, _) = lock_room(&mut tx, channel).await?;
    if owner != user {
        return Err(BombError::NotOwner);
    }
    let mut draw = Draw::new();
    let mut code = String::new();
    for _ in 0..6 {
        code.push(char::from(CODE_LETTERS[draw.below(CODE_LETTERS.len())?]));
    }
    let code: String = sqlx::query_scalar(
        "UPDATE minigame_matches SET invite_code = COALESCE(invite_code, $2) WHERE id = $1 \
         RETURNING invite_code",
    )
    .bind(id)
    .bind(code)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(code)
}

/// Accepts an invite code of this server: the holder may pass a locked door (never a ban).
/// Returns the room's channel and command word.
pub async fn room_redeem_code_v1(
    pool: &PgPool,
    guild_id: u64,
    user: u64,
    code: &str,
) -> Result<(u64, &'static str), BombError> {
    let user = snowflake(user)?;
    let mut tx = pool.begin().await?;
    let (id, channel, game): (Uuid, i64, String) = sqlx::query_as(
        "SELECT id, channel_id, game FROM minigame_matches \
          WHERE guild_id = $1 AND invite_code = $2 AND state IN ('LOBBY', 'ACTIVE') FOR UPDATE",
    )
    .bind(snowflake(guild_id)?)
    .bind(code.trim().to_ascii_uppercase())
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(BombError::BadStatement("no open room has that invite code"))?;
    sqlx::query(
        "INSERT INTO minigame_match_guests (match_id, discord_user_id, access) \
         VALUES ($1, $2, 'INVITED') ON CONFLICT DO NOTHING",
    )
    .bind(id)
    .bind(user)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok((unsnowflake(channel)?, word_of(&game)?))
}

/// Opens another lobby like the last settled match of this channel, with the players still free.
pub async fn room_again_v1(
    pool: &PgPool,
    channel_id: u64,
    user: u64,
) -> Result<(&'static str, RoomView), BombError> {
    let (channel, user) = (snowflake(channel_id)?, snowflake(user)?);
    let mut tx = pool.begin().await?;
    let (last, game, owner, state, open): (Uuid, String, i64, String, bool) = sqlx::query_as(
        "SELECT id, game, owner_discord, state, thread_closed_at IS NULL FROM minigame_matches \
          WHERE channel_id = $1 AND game <> 'WEREWOLF' \
          ORDER BY created_at DESC LIMIT 1 FOR UPDATE",
    )
    .bind(channel)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(BombError::NoLobby)?;
    if owner != user {
        return Err(BombError::NotOwner);
    }
    match state.as_str() {
        "SETTLED" if open => {}
        "LOBBY" | "ACTIVE" => return Err(BombError::ChannelBusy),
        _ => return Err(BombError::NoLobby),
    }
    let id = graphite_core::OperationId::new().as_uuid();
    sqlx::query(
        "INSERT INTO minigame_matches (id, game, guild_id, channel_id, language, owner_discord, \
                state, lobby_expires_at, room_mode, math_seconds, math_profile, race_class, \
                author_seconds, vote_seconds, parent_channel_id, locked, invite_code) \
         SELECT $2, game, guild_id, channel_id, language, owner_discord, 'LOBBY', \
                clock_timestamp() + interval '10 minutes', room_mode, math_seconds, math_profile, \
                race_class, author_seconds, vote_seconds, parent_channel_id, locked, invite_code \
           FROM minigame_matches WHERE id = $1",
    )
    .bind(last)
    .bind(id)
    .execute(&mut *tx)
    .await
    .map_err(|error| {
        if constraint_of(&error).as_deref() == Some("minigame_matches_open_channel") {
            BombError::ChannelBusy
        } else {
            error.into()
        }
    })?;
    for statement in [
        "INSERT INTO minigame_trivia_room (match_id, mode, lang, difficulty, rounds, topic) \
         SELECT $2, mode, lang, difficulty, rounds, topic FROM minigame_trivia_room \
          WHERE match_id = $1",
        "INSERT INTO minigame_guessr_room (match_id, mode, lang, difficulty, rounds) \
         SELECT $2, mode, lang, difficulty, rounds FROM minigame_guessr_room WHERE match_id = $1",
        "INSERT INTO minigame_match_guests (match_id, discord_user_id, access) \
         SELECT $2, discord_user_id, access FROM minigame_match_guests WHERE match_id = $1",
        // Those who were inside a locked room may stay inside.
        "INSERT INTO minigame_match_guests (match_id, discord_user_id, access) \
         SELECT m.id, who.player, 'INVITED' FROM minigame_matches m, LATERAL ( \
             SELECT discord_user_id AS player FROM minigame_match_players WHERE match_id = $1 \
             UNION SELECT m.owner_discord) who \
          WHERE m.id = $2 AND m.locked ON CONFLICT DO NOTHING",
        "INSERT INTO minigame_match_spectators (match_id, discord_user_id) \
         SELECT $2, discord_user_id FROM minigame_match_spectators WHERE match_id = $1",
    ] {
        sqlx::query(statement)
            .bind(last)
            .bind(id)
            .execute(&mut *tx)
            .await?;
    }
    let mut roster: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT player, row_number() OVER (ORDER BY player <> $2, min(seat), player) - 1 FROM ( \
             SELECT discord_user_id AS player, seat FROM minigame_match_players \
              WHERE match_id = $1 \
             UNION ALL SELECT $2, 0) roster \
          GROUP BY player",
    )
    .bind(last)
    .bind(owner)
    .fetch_all(&mut *tx)
    .await?;
    // Seat locks are taken in one order so two rooms cannot deadlock.
    roster.sort_unstable();
    for (player, seat) in roster {
        if !try_seat(&mut tx, id, player, seat).await? && player == owner {
            return Err(BombError::AlreadyPlaying);
        }
    }
    // A place somebody else holds is one its owner is giving up for a seat elsewhere. Waiting for it
    // while the seats here are locked would deadlock with a room that waits for one of them.
    sqlx::query(
        "UPDATE minigame_match_queue q SET match_id = $2 FROM ( \
             SELECT discord_user_id FROM minigame_match_queue WHERE match_id = $1 \
                FOR UPDATE SKIP LOCKED) free \
          WHERE q.match_id = $1 AND q.discord_user_id = free.discord_user_id",
    )
    .bind(last)
    .bind(id)
    .execute(&mut *tx)
    .await?;
    let view = load(&mut tx, id).await?;
    tx.commit().await?;
    Ok((word_of(&game)?, view))
}

/// Channels whose match just settled and have not been offered "Play again" yet.
pub async fn rooms_to_offer_again_v1(pool: &PgPool) -> Result<Vec<u64>, BombError> {
    let channels: Vec<i64> = sqlx::query_scalar(
        "UPDATE minigame_matches SET again_offered_at = clock_timestamp() WHERE id IN ( \
            SELECT id FROM minigame_matches \
             WHERE state = 'SETTLED' AND again_offered_at IS NULL AND game <> 'WEREWOLF' \
               AND thread_closed_at IS NULL \
             ORDER BY ended_at LIMIT 5 FOR UPDATE SKIP LOCKED) \
         RETURNING channel_id",
    )
    .fetch_all(pool)
    .await?;
    channels.into_iter().map(unsnowflake).collect()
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
    // Only someone outside the roster can be removed while a match runs.
    let removes_outsider = match action {
        RoomAction::Kick(target) | RoomAction::Ban(target) => {
            !sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS (SELECT 1 FROM minigame_match_players \
                  WHERE match_id = $1 AND discord_user_id = $2)",
            )
            .bind(id)
            .bind(snowflake(target)?)
            .fetch_one(&mut *tx)
            .await?
        }
        RoomAction::Spectator(_) => true,
        _ => false,
    };
    if state != "LOBBY" && !removes_outsider {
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
            let outsider = forget(&mut tx, id, target).await?;
            if !remove(&mut tx, id, target).await? && !outsider {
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
            forget(&mut tx, id, target).await?;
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
        RoomAction::Spectator(target) => add_spectator(&mut tx, id, other(target)?).await?,
        RoomAction::Close => settle(&mut tx, id, "CANCELLED", None).await?,
    }
    let view = load(&mut tx, id).await?;
    tx.commit().await?;
    Ok(view)
}

/// Threads of rooms that ended at least five minutes ago (PROPOSED), so people can read the result
/// and play again.
pub async fn finished_room_threads_v1(pool: &PgPool) -> Result<Vec<u64>, BombError> {
    let threads: Vec<i64> = sqlx::query_scalar(
        "SELECT channel_id FROM minigame_matches \
          WHERE parent_channel_id IS NOT NULL AND thread_closed_at IS NULL \
            AND state NOT IN ('LOBBY', 'ACTIVE') \
            AND ended_at < clock_timestamp() - interval '5 minutes' \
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
