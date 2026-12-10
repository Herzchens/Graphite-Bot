//! Wordle Co-op and Race (Spec §93.12), NON_MONETARY, on the multiplayer match container.
//!
//! PROPOSED: Co-op shares one six-guess board and guesses are plain channel messages; its idle
//! deadline is 10 minutes after the last guess. Race gives every player an independent six-guess
//! board for the same secret, guesses are private (slash command only) and the whole race lasts
//! 5 minutes. A race ranks solvers by fewer guesses, then earlier finish, and lists the rest.
//! 2-8 players; the lobby lives in the channel, not a Thread; Hard Mode is not implemented.

use std::collections::HashSet;
use std::sync::{LazyLock, Mutex};

use graphite_content::words::{common_english_words, is_english_word};
use graphite_core::{DomainRng, OperationId, RootSeed};
use sqlx::{PgPool, Postgres, Row, Transaction};
use uuid::Uuid;

use crate::bomb_party::{
    BombError, claim_lease, constraint_of, lock_match, settle, snowflake, unsnowflake,
};
use crate::wordle_solo::marks;

const GAME: &str = "WORDLE_ROOM";
const MAX_PLAYERS: usize = 8;
const MIN_PLAYERS: usize = 2;
const MAX_GUESSES: usize = 6;
const COOP_IDLE_MINUTES: i32 = 10;
const RACE_MINUTES: i32 = 5;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WordleRoomMode {
    CoOp,
    Race,
}

impl WordleRoomMode {
    const fn code(self) -> &'static str {
        match self {
            Self::CoOp => "CO_OP",
            Self::Race => "RACE",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WordleRoomEvent {
    Created {
        mode: WordleRoomMode,
    },
    Joined {
        players: usize,
    },
    Left,
    Cancelled,
    LobbyExpired,
    Started {
        mode: WordleRoomMode,
    },
    /// A shared Co-op guess with its marks; `used` of six guesses are spent.
    CoopGuess {
        player: u64,
        guess: String,
        marks: String,
        used: usize,
    },
    /// A Race player finished; the guesses themselves stay private.
    RaceFinished {
        player: u64,
        solved: bool,
        guesses: usize,
    },
    CoopSettled {
        solved: bool,
        secret: String,
        used: usize,
    },
    RaceSettled {
        ranking: Vec<(u64, usize)>,
        unsolved: Vec<u64>,
        secret: String,
    },
    Forfeit {
        player: u64,
    },
}

/// A private Race guess: the caller's board and the events to post publicly.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RaceGuess {
    pub channel: u64,
    pub board: Vec<(String, String)>,
    pub events: Vec<WordleRoomEvent>,
}

static CO_OP_CHANNELS: LazyLock<Mutex<HashSet<i64>>> = LazyLock::new(Mutex::default);

/// Whether `channel_id` hosts an active Wordle Co-op (an in-memory hint; Race is slash-only).
#[must_use]
pub fn wordle_coop_channel_active(channel_id: u64) -> bool {
    let Ok(channel) = i64::try_from(channel_id) else {
        return false;
    };
    CO_OP_CHANNELS
        .lock()
        .is_ok_and(|channels| channels.contains(&channel))
}

pub async fn wordle_room_load_active_v1(pool: &PgPool) -> Result<(), BombError> {
    let channels: Vec<i64> = sqlx::query_scalar(
        "SELECT channel_id FROM minigame_matches \
          WHERE state = 'ACTIVE' AND game = $1 AND room_mode = 'CO_OP'",
    )
    .bind(GAME)
    .fetch_all(pool)
    .await?;
    if let Ok(mut set) = CO_OP_CHANNELS.lock() {
        set.extend(channels);
    }
    Ok(())
}

async fn sync_channel(pool: &PgPool, channel: i64) -> Result<(), BombError> {
    let active: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM minigame_matches WHERE channel_id = $1 \
            AND state = 'ACTIVE' AND game = $2 AND room_mode = 'CO_OP')",
    )
    .bind(channel)
    .bind(GAME)
    .fetch_one(pool)
    .await?;
    if let Ok(mut set) = CO_OP_CHANNELS.lock() {
        if active {
            set.insert(channel);
        } else {
            set.remove(&channel);
        }
    }
    Ok(())
}

pub async fn wordle_room_create_v1(
    pool: &PgPool,
    guild_id: u64,
    channel_id: u64,
    owner: u64,
    mode: WordleRoomMode,
) -> Result<Vec<WordleRoomEvent>, BombError> {
    let (guild, channel, owner) = (
        snowflake(guild_id)?,
        snowflake(channel_id)?,
        snowflake(owner)?,
    );
    let id = OperationId::new().as_uuid();
    let mut tx = pool.begin().await?;
    sqlx::query(
        "INSERT INTO minigame_matches (id, game, guild_id, channel_id, language, owner_discord, \
                state, lobby_expires_at, room_mode) \
         VALUES ($1, $2, $3, $4, 'EN', $5, 'LOBBY', clock_timestamp() + interval '10 minutes', $6)",
    )
    .bind(id)
    .bind(GAME)
    .bind(guild)
    .bind(channel)
    .bind(owner)
    .bind(mode.code())
    .execute(&mut *tx)
    .await
    .map_err(|error| {
        if constraint_of(&error).as_deref() == Some("minigame_matches_open_channel") {
            BombError::ChannelBusy
        } else {
            error.into()
        }
    })?;
    claim_lease(&mut tx, owner, id).await?;
    sqlx::query("INSERT INTO minigame_match_players (match_id, discord_user_id) VALUES ($1, $2)")
        .bind(id)
        .bind(owner)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(vec![WordleRoomEvent::Created { mode }])
}

pub async fn wordle_room_join_v1(
    pool: &PgPool,
    channel_id: u64,
    user: u64,
) -> Result<Vec<WordleRoomEvent>, BombError> {
    let (channel, user) = (snowflake(channel_id)?, snowflake(user)?);
    let mut tx = pool.begin().await?;
    let (open, _) = lock_match(&mut tx, channel, "LOBBY", GAME)
        .await?
        .ok_or(BombError::NoLobby)?;
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM minigame_match_players WHERE match_id = $1")
            .bind(open.id)
            .fetch_one(&mut *tx)
            .await?;
    let count = usize::try_from(count).map_err(|_| BombError::InvalidStoredState)?;
    if count >= MAX_PLAYERS {
        return Err(BombError::LobbyFull);
    }
    claim_lease(&mut tx, user, open.id).await?;
    sqlx::query(
        "INSERT INTO minigame_match_players (match_id, discord_user_id, seat) VALUES ($1, $2, $3)",
    )
    .bind(open.id)
    .bind(user)
    .bind(i32::try_from(count).map_err(|_| BombError::InvalidStoredState)?)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(vec![WordleRoomEvent::Joined { players: count + 1 }])
}

pub async fn wordle_room_start_v1(
    pool: &PgPool,
    channel_id: u64,
    user: u64,
) -> Result<Vec<WordleRoomEvent>, BombError> {
    let (channel, user) = (snowflake(channel_id)?, snowflake(user)?);
    let mut tx = pool.begin().await?;
    let (open, _) = lock_match(&mut tx, channel, "LOBBY", GAME)
        .await?
        .ok_or(BombError::NoLobby)?;
    if open.owner != user {
        return Err(BombError::NotOwner);
    }
    let players: i64 =
        sqlx::query_scalar("SELECT count(*) FROM minigame_match_players WHERE match_id = $1")
            .bind(open.id)
            .fetch_one(&mut *tx)
            .await?;
    if usize::try_from(players).map_err(|_| BombError::InvalidStoredState)? < MIN_PLAYERS {
        return Err(BombError::TooFewPlayers);
    }
    let mode_code: String =
        sqlx::query_scalar("SELECT room_mode FROM minigame_matches WHERE id = $1")
            .bind(open.id)
            .fetch_one(&mut *tx)
            .await?;
    let mode = if mode_code == "RACE" {
        WordleRoomMode::Race
    } else {
        WordleRoomMode::CoOp
    };
    let secrets: Vec<&str> = common_english_words()
        .iter()
        .copied()
        .filter(|word| word.len() == 5)
        .collect();
    let count = u64::try_from(secrets.len()).map_err(|_| BombError::NoPrompt)?;
    let index = DomainRng::derive(
        RootSeed::generate(),
        OperationId::new(),
        "minigame.wordle_room.v1",
    )
    .sample_uniform_below(count)
    .ok()
    .and_then(|index| usize::try_from(index).ok())
    .ok_or(BombError::NoPrompt)?;
    let minutes = if mode == WordleRoomMode::Race {
        RACE_MINUTES
    } else {
        COOP_IDLE_MINUTES
    };
    sqlx::query(
        "INSERT INTO minigame_wordle_room (match_id, mode, secret, deadline) \
         VALUES ($1, $2, $3, clock_timestamp() + $4 * interval '1 minute')",
    )
    .bind(open.id)
    .bind(mode.code())
    .bind(secrets[index])
    .bind(minutes)
    .execute(&mut *tx)
    .await?;
    sqlx::query("UPDATE minigame_matches SET state = 'ACTIVE' WHERE id = $1")
        .bind(open.id)
        .execute(&mut *tx)
        .await?;
    // The match start is the Race clock: remember it in the shared results by `started`.
    tx.commit().await?;
    sync_channel(pool, channel).await?;
    Ok(vec![WordleRoomEvent::Started { mode }])
}

struct Room {
    secret: String,
    mode: WordleRoomMode,
    open: bool,
    elapsed_ms: i64,
}

async fn room(tx: &mut Transaction<'_, Postgres>, id: Uuid) -> Result<Room, BombError> {
    let row = sqlx::query(
        "SELECT w.secret, w.mode, w.deadline > clock_timestamp() AS open, \
                FLOOR(EXTRACT(EPOCH FROM (clock_timestamp() - m.created_at)) * 1000)::BIGINT AS ms \
           FROM minigame_wordle_room w JOIN minigame_matches m ON m.id = w.match_id \
          WHERE w.match_id = $1",
    )
    .bind(id)
    .fetch_one(&mut **tx)
    .await?;
    Ok(Room {
        secret: row.try_get("secret")?,
        mode: if row.try_get::<String, _>("mode")? == "RACE" {
            WordleRoomMode::Race
        } else {
            WordleRoomMode::CoOp
        },
        open: row.try_get("open")?,
        elapsed_ms: row.try_get("ms")?,
    })
}

async fn board(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    player: i64,
    secret: &str,
) -> Result<Vec<(String, String)>, BombError> {
    let guesses: Vec<String> = sqlx::query_scalar(
        "SELECT guess FROM minigame_wordle_room_guesses \
          WHERE match_id = $1 AND player = $2 ORDER BY seq",
    )
    .bind(id)
    .bind(player)
    .fetch_all(&mut **tx)
    .await?;
    Ok(guesses
        .into_iter()
        .map(|guess| {
            let pattern = marks(secret, &guess);
            (guess, pattern)
        })
        .collect())
}

fn valid_guess(text: &str) -> Option<String> {
    let word = text.trim().to_lowercase();
    (word.len() == 5
        && word.bytes().all(|byte| byte.is_ascii_lowercase())
        && is_english_word(&word))
    .then_some(word)
}

async fn settle_room(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    room: &Room,
) -> Result<WordleRoomEvent, BombError> {
    let secret = room.secret.clone();
    if room.mode == WordleRoomMode::CoOp {
        let rows = board(tx, id, 0, &secret).await?;
        let solved = rows.iter().any(|(guess, _)| *guess == secret);
        settle(tx, id, "SETTLED", None).await?;
        return Ok(WordleRoomEvent::CoopSettled {
            solved,
            secret,
            used: rows.len(),
        });
    }
    let results: Vec<(i64, i32)> = sqlx::query_as(
        "SELECT player, guesses FROM minigame_wordle_room_results \
          WHERE match_id = $1 AND solved ORDER BY guesses, finish_ms, player",
    )
    .bind(id)
    .fetch_all(&mut **tx)
    .await?;
    let unsolved: Vec<i64> = sqlx::query_scalar(
        "SELECT discord_user_id FROM minigame_match_players p WHERE p.match_id = $1 AND p.alive \
            AND NOT EXISTS (SELECT 1 FROM minigame_wordle_room_results r \
                             WHERE r.match_id = p.match_id AND r.player = p.discord_user_id \
                               AND r.solved) ORDER BY seat",
    )
    .bind(id)
    .fetch_all(&mut **tx)
    .await?;
    settle(
        tx,
        id,
        "SETTLED",
        results.first().map(|(player, _)| *player),
    )
    .await?;
    Ok(WordleRoomEvent::RaceSettled {
        ranking: results
            .into_iter()
            .map(|(player, guesses)| {
                Ok((
                    unsnowflake(player)?,
                    usize::try_from(guesses).map_err(|_| BombError::InvalidStoredState)?,
                ))
            })
            .collect::<Result<_, BombError>>()?,
        unsolved: unsolved
            .into_iter()
            .map(unsnowflake)
            .collect::<Result<_, _>>()?,
        secret,
    })
}

async fn race_done(tx: &mut Transaction<'_, Postgres>, id: Uuid) -> Result<bool, BombError> {
    Ok(sqlx::query_scalar(
        "SELECT NOT EXISTS (SELECT 1 FROM minigame_match_players p \
          WHERE p.match_id = $1 AND p.alive AND NOT EXISTS ( \
                SELECT 1 FROM minigame_wordle_room_results r \
                 WHERE r.match_id = p.match_id AND r.player = p.discord_user_id))",
    )
    .bind(id)
    .fetch_one(&mut **tx)
    .await?)
}

pub async fn wordle_room_leave_v1(
    pool: &PgPool,
    channel_id: u64,
    user: u64,
) -> Result<Vec<WordleRoomEvent>, BombError> {
    let (channel, user) = (snowflake(channel_id)?, snowflake(user)?);
    let mut tx = pool.begin().await?;
    let mut found = lock_match(&mut tx, channel, "LOBBY", GAME).await?;
    let lobby = found.is_some();
    if found.is_none() {
        found = lock_match(&mut tx, channel, "ACTIVE", GAME).await?;
    }
    let (open, _) = found.ok_or(BombError::NoLobby)?;
    let present: Option<i32> = sqlx::query_scalar(
        "SELECT seat FROM minigame_match_players \
          WHERE match_id = $1 AND discord_user_id = $2 AND alive",
    )
    .bind(open.id)
    .bind(user)
    .fetch_optional(&mut *tx)
    .await?;
    present.ok_or(BombError::NotInMatch)?;
    let events = if lobby {
        if open.owner == user {
            settle(&mut tx, open.id, "CANCELLED", None).await?;
            vec![WordleRoomEvent::Cancelled]
        } else {
            sqlx::query(
                "DELETE FROM minigame_match_players WHERE match_id = $1 AND discord_user_id = $2",
            )
            .bind(open.id)
            .bind(user)
            .execute(&mut *tx)
            .await?;
            sqlx::query("DELETE FROM minigame_player_leases WHERE discord_user_id = $1")
                .bind(user)
                .execute(&mut *tx)
                .await?;
            vec![WordleRoomEvent::Left]
        }
    } else {
        sqlx::query(
            "UPDATE minigame_match_players SET alive = FALSE WHERE match_id = $1 \
                AND discord_user_id = $2",
        )
        .bind(open.id)
        .bind(user)
        .execute(&mut *tx)
        .await?;
        sqlx::query("DELETE FROM minigame_player_leases WHERE discord_user_id = $1")
            .bind(user)
            .execute(&mut *tx)
            .await?;
        let mut events = vec![WordleRoomEvent::Forfeit {
            player: unsnowflake(user)?,
        }];
        let current = room(&mut tx, open.id).await?;
        let alive: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM minigame_match_players WHERE match_id = $1 AND alive",
        )
        .bind(open.id)
        .fetch_one(&mut *tx)
        .await?;
        if alive == 0
            || (current.mode == WordleRoomMode::Race && race_done(&mut tx, open.id).await?)
        {
            events.push(settle_room(&mut tx, open.id, &current).await?);
        }
        events
    };
    tx.commit().await?;
    sync_channel(pool, channel).await?;
    Ok(events)
}

/// A plain channel message in an active Co-op match; `Vec::new()` means it was only chat.
pub async fn wordle_coop_guess_v1(
    pool: &PgPool,
    channel_id: u64,
    user: u64,
    message_id: u64,
    text: &str,
) -> Result<Vec<WordleRoomEvent>, BombError> {
    let (channel, user, message) = (
        snowflake(channel_id)?,
        snowflake(user)?,
        snowflake(message_id)?,
    );
    let Some(guess) = valid_guess(text) else {
        return Ok(Vec::new());
    };
    let mut tx = pool.begin().await?;
    let Some((open, last_message)) = lock_match(&mut tx, channel, "ACTIVE", GAME).await? else {
        return Ok(Vec::new());
    };
    let current = room(&mut tx, open.id).await?;
    if message <= last_message || current.mode != WordleRoomMode::CoOp {
        return Ok(Vec::new());
    }
    let member: Option<i32> = sqlx::query_scalar(
        "SELECT seat FROM minigame_match_players \
          WHERE match_id = $1 AND discord_user_id = $2 AND alive",
    )
    .bind(open.id)
    .bind(user)
    .fetch_optional(&mut *tx)
    .await?;
    if member.is_none() || !current.open {
        return Ok(Vec::new());
    }
    let rows = board(&mut tx, open.id, 0, &current.secret).await?;
    if rows.iter().any(|(seen, _)| *seen == guess) {
        return Ok(Vec::new());
    }
    let used = rows.len() + 1;
    sqlx::query(
        "INSERT INTO minigame_wordle_room_guesses (match_id, player, seq, guess) \
         VALUES ($1, 0, $2, $3)",
    )
    .bind(open.id)
    .bind(i32::try_from(used).map_err(|_| BombError::InvalidStoredState)?)
    .bind(&guess)
    .execute(&mut *tx)
    .await?;
    sqlx::query("UPDATE minigame_matches SET last_message_id = $2 WHERE id = $1")
        .bind(open.id)
        .bind(message)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "UPDATE minigame_wordle_room SET deadline = clock_timestamp() + $2 * interval '1 minute' \
          WHERE match_id = $1",
    )
    .bind(open.id)
    .bind(COOP_IDLE_MINUTES)
    .execute(&mut *tx)
    .await?;
    let mut events = vec![WordleRoomEvent::CoopGuess {
        player: unsnowflake(user)?,
        marks: marks(&current.secret, &guess),
        guess: guess.clone(),
        used,
    }];
    if guess == current.secret || used == MAX_GUESSES {
        events.push(settle_room(&mut tx, open.id, &current).await?);
    }
    tx.commit().await?;
    sync_channel(pool, channel).await?;
    Ok(events)
}

/// A Race player's private guess, found through their lease.
pub async fn wordle_race_guess_v1(
    pool: &PgPool,
    user: u64,
    text: &str,
) -> Result<RaceGuess, BombError> {
    let user = snowflake(user)?;
    let guess = valid_guess(text).ok_or(BombError::BadStatement(
        "that is not a five-letter word I know",
    ))?;
    let mut tx = pool.begin().await?;
    let found: Option<(Uuid, i64)> = sqlx::query_as(
        "SELECT m.id, m.channel_id FROM minigame_player_leases l \
           JOIN minigame_matches m ON m.id = l.match_id \
          WHERE l.discord_user_id = $1 AND m.state = 'ACTIVE' AND m.game = $2",
    )
    .bind(user)
    .bind(GAME)
    .fetch_optional(&mut *tx)
    .await?;
    let (id, channel) = found.ok_or(BombError::NoActiveMatch)?;
    lock_match(&mut tx, channel, "ACTIVE", GAME)
        .await?
        .ok_or(BombError::NoActiveMatch)?;
    let current = room(&mut tx, id).await?;
    if current.mode != WordleRoomMode::Race || !current.open {
        return Err(BombError::WrongPhase);
    }
    let finished: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM minigame_wordle_room_results WHERE match_id = $1 AND player = $2)",
    )
    .bind(id)
    .bind(user)
    .fetch_one(&mut *tx)
    .await?;
    if finished {
        return Err(BombError::WrongPhase);
    }
    let mut rows = board(&mut tx, id, user, &current.secret).await?;
    if rows.iter().any(|(seen, _)| *seen == guess) {
        return Err(BombError::BadStatement("you already tried that"));
    }
    let used = rows.len() + 1;
    sqlx::query(
        "INSERT INTO minigame_wordle_room_guesses (match_id, player, seq, guess) VALUES ($1, $2, $3, $4)",
    )
    .bind(id)
    .bind(user)
    .bind(i32::try_from(used).map_err(|_| BombError::InvalidStoredState)?)
    .bind(&guess)
    .execute(&mut *tx)
    .await?;
    rows.push((guess.clone(), marks(&current.secret, &guess)));
    let mut events = Vec::new();
    let solved = guess == current.secret;
    if solved || used == MAX_GUESSES {
        sqlx::query(
            "INSERT INTO minigame_wordle_room_results (match_id, player, solved, guesses, finish_ms) \
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(id)
        .bind(user)
        .bind(solved)
        .bind(i32::try_from(used).map_err(|_| BombError::InvalidStoredState)?)
        .bind(current.elapsed_ms)
        .execute(&mut *tx)
        .await?;
        events.push(WordleRoomEvent::RaceFinished {
            player: unsnowflake(user)?,
            solved,
            guesses: used,
        });
        if race_done(&mut tx, id).await? {
            events.push(settle_room(&mut tx, id, &current).await?);
        }
    }
    tx.commit().await?;
    sync_channel(pool, channel).await?;
    Ok(RaceGuess {
        channel: unsnowflake(channel)?,
        board: rows,
        events,
    })
}

/// Settles matches past their deadline and expires stale lobbies.
pub async fn wordle_room_sweep_v1(pool: &PgPool) -> Result<Vec<(u64, WordleRoomEvent)>, BombError> {
    let mut posts = Vec::new();
    let due: Vec<i64> = sqlx::query_scalar(
        "SELECT m.channel_id FROM minigame_matches m \
           JOIN minigame_wordle_room w ON w.match_id = m.id \
          WHERE m.state = 'ACTIVE' AND m.game = $1 AND w.deadline <= clock_timestamp()",
    )
    .bind(GAME)
    .fetch_all(pool)
    .await?;
    for channel in due {
        let mut tx = pool.begin().await?;
        let Some((open, _)) = lock_match(&mut tx, channel, "ACTIVE", GAME).await? else {
            continue;
        };
        let current = room(&mut tx, open.id).await?;
        let event = settle_room(&mut tx, open.id, &current).await?;
        tx.commit().await?;
        sync_channel(pool, channel).await?;
        posts.push((unsnowflake(channel)?, event));
    }
    let stale: Vec<i64> = sqlx::query_scalar(
        "SELECT channel_id FROM minigame_matches \
          WHERE state = 'LOBBY' AND game = $1 AND lobby_expires_at <= clock_timestamp()",
    )
    .bind(GAME)
    .fetch_all(pool)
    .await?;
    for channel in stale {
        let mut tx = pool.begin().await?;
        let Some((open, _)) = lock_match(&mut tx, channel, "LOBBY", GAME).await? else {
            continue;
        };
        settle(&mut tx, open.id, "EXPIRED", None).await?;
        tx.commit().await?;
        posts.push((unsnowflake(channel)?, WordleRoomEvent::LobbyExpired));
    }
    Ok(posts)
}
