//! Math Rush Co-op and Room (Spec §93.16), NON_MONETARY (no Money, AEXP or Account XP).
//!
//! PROPOSED: both modes reuse the Solo arithmetic generator, keyed by the match id so every
//! stream is the same semantic sequence. Co-op (2-6 players) shares one stream and one score; any
//! teammate may answer by posting a number in the channel and a strict majority of the players
//! still in the match skips. Room (2-16 players) gives each player an independent private board
//! (slash command only) with individual skips. A run lasts 30-180 s (default 60). Answers need
//! 400 ms on screen and a skip needs 2 s. Room ranks by more correct, then fewer mistakes, then
//! lower aggregate solve time; equal on all three is a tie. Players who leave are not ranked.

use std::collections::HashSet;
use std::sync::{LazyLock, Mutex};

use graphite_core::RootSeed;
use sqlx::{PgPool, Postgres, Row, Transaction};
use uuid::Uuid;

use crate::bomb_party::{
    BombError, claim_lease, constraint_of, lock_match, settle, snowflake, unsnowflake,
};
use crate::math_problems::{MathProfile, problem};

const GAME: &str = "MATH_ROOM";
const ANSWER_FLOOR_MS: i64 = 400;
const SKIP_DELAY_MS: i64 = 2_000;
pub const DEFAULT_SECONDS: i32 = 60;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MathRoomMode {
    CoOp,
    Room,
}

impl MathRoomMode {
    const fn code(self) -> &'static str {
        match self {
            Self::CoOp => "CO_OP",
            Self::Room => "RACE",
        }
    }

    const fn max_players(self) -> usize {
        match self {
            Self::CoOp => 6,
            Self::Room => 16,
        }
    }

    fn from_code(code: &str) -> Self {
        if code == "RACE" {
            Self::Room
        } else {
            Self::CoOp
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum MathRoomEvent {
    Created {
        mode: MathRoomMode,
        seconds: i32,
    },
    Joined {
        players: usize,
    },
    Left,
    Cancelled,
    LobbyExpired,
    /// Co-op shows the first problem publicly; Room players fetch theirs privately.
    Started {
        mode: MathRoomMode,
        seconds: i32,
        first: Option<String>,
    },
    CoopSolved {
        player: u64,
        correct: i32,
        next: String,
    },
    SkipVote {
        votes: i64,
        needed: i64,
    },
    CoopSkipped {
        next: String,
    },
    CoopSettled {
        correct: i32,
        mistakes: i32,
        skips: i32,
    },
    /// Ranked players as `(player, correct, mistakes, tied_with_previous)`.
    RoomSettled {
        ranking: Vec<(u64, i32, i32, bool)>,
    },
    Forfeit {
        player: u64,
    },
}

/// One private Room step: what the caller sees and the public events to post.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RoomStep {
    pub channel: u64,
    pub accepted: Option<bool>,
    pub problem: String,
    pub correct: i32,
    pub seconds_left: i64,
    pub events: Vec<MathRoomEvent>,
}

static CO_OP_CHANNELS: LazyLock<Mutex<HashSet<i64>>> = LazyLock::new(Mutex::default);

/// Whether `channel_id` hosts an active Math Rush Co-op (an in-memory hint).
#[must_use]
pub fn math_coop_channel_active(channel_id: u64) -> bool {
    i64::try_from(channel_id).is_ok_and(|channel| {
        CO_OP_CHANNELS
            .lock()
            .is_ok_and(|channels| channels.contains(&channel))
    })
}

pub async fn math_room_load_active_v1(pool: &PgPool) -> Result<(), BombError> {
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

/// Validates a configured run length: 30-180 s.
pub fn math_seconds(requested: Option<i32>) -> Result<i32, BombError> {
    match requested {
        None => Ok(DEFAULT_SECONDS),
        Some(seconds) if (30..=180).contains(&seconds) => Ok(seconds),
        Some(_) => Err(BombError::BadStatement(
            "the duration must be 30-180 seconds",
        )),
    }
}

pub async fn math_room_create_v1(
    pool: &PgPool,
    guild_id: u64,
    channel_id: u64,
    owner: u64,
    mode: MathRoomMode,
    seconds: Option<i32>,
    profile: MathProfile,
) -> Result<Vec<MathRoomEvent>, BombError> {
    let seconds = math_seconds(seconds)?;
    let (guild, channel, owner) = (
        snowflake(guild_id)?,
        snowflake(channel_id)?,
        snowflake(owner)?,
    );
    let id = graphite_core::OperationId::new().as_uuid();
    let mut tx = pool.begin().await?;
    sqlx::query(
        "INSERT INTO minigame_matches (id, game, guild_id, channel_id, language, owner_discord, \
                state, lobby_expires_at, room_mode, math_seconds, math_profile) \
         VALUES ($1, $2, $3, $4, 'EN', $5, 'LOBBY', clock_timestamp() + interval '10 minutes', \
                 $6, $7, $8)",
    )
    .bind(id)
    .bind(GAME)
    .bind(guild)
    .bind(channel)
    .bind(owner)
    .bind(mode.code())
    .bind(seconds)
    .bind(profile.code())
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
    Ok(vec![MathRoomEvent::Created { mode, seconds }])
}

pub async fn math_room_join_v1(
    pool: &PgPool,
    channel_id: u64,
    user: u64,
) -> Result<Vec<MathRoomEvent>, BombError> {
    let (channel, user) = (snowflake(channel_id)?, snowflake(user)?);
    let mut tx = pool.begin().await?;
    let (open, _) = lock_match(&mut tx, channel, "LOBBY", GAME)
        .await?
        .ok_or(BombError::NoLobby)?;
    let mode = lobby_mode(&mut tx, open.id).await?;
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM minigame_match_players WHERE match_id = $1")
            .bind(open.id)
            .fetch_one(&mut *tx)
            .await?;
    let count = usize::try_from(count).map_err(|_| BombError::InvalidStoredState)?;
    if count >= mode.max_players() {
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
    Ok(vec![MathRoomEvent::Joined { players: count + 1 }])
}

async fn lobby_mode(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
) -> Result<MathRoomMode, BombError> {
    let code: String = sqlx::query_scalar("SELECT room_mode FROM minigame_matches WHERE id = $1")
        .bind(id)
        .fetch_one(&mut **tx)
        .await?;
    Ok(MathRoomMode::from_code(&code))
}

pub async fn math_room_start_v1(
    pool: &PgPool,
    channel_id: u64,
    user: u64,
) -> Result<Vec<MathRoomEvent>, BombError> {
    let (channel, user) = (snowflake(channel_id)?, snowflake(user)?);
    let mut tx = pool.begin().await?;
    let (open, _) = lock_match(&mut tx, channel, "LOBBY", GAME)
        .await?
        .ok_or(BombError::NoLobby)?;
    if open.owner != user {
        return Err(BombError::NotOwner);
    }
    crate::minigame_room::require_ready(&mut tx, open.id).await?;
    let players: Vec<i64> = sqlx::query_scalar(
        "SELECT discord_user_id FROM minigame_match_players WHERE match_id = $1 ORDER BY seat",
    )
    .bind(open.id)
    .fetch_all(&mut *tx)
    .await?;
    if players.len() < 2 {
        return Err(BombError::TooFewPlayers);
    }
    let mode = lobby_mode(&mut tx, open.id).await?;
    let (seconds, profile): (i32, i16) = sqlx::query_as(
        "SELECT math_seconds, COALESCE(math_profile, 0::SMALLINT) FROM minigame_matches WHERE id = $1",
    )
    .bind(open.id)
    .fetch_one(&mut *tx)
    .await?;
    let profile = MathProfile::from_code(profile).ok_or(BombError::InvalidStoredState)?;
    let seed: Vec<u8> = sqlx::query_scalar(
        "SELECT sha256(uuid_send(gen_random_uuid()) || uuid_send(gen_random_uuid()))",
    )
    .fetch_one(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO minigame_math_room (match_id, mode, seed, started_at, deadline, profile) \
         VALUES ($1, $2, $3, clock_timestamp(), \
                 clock_timestamp() + make_interval(secs => $4), $5)",
    )
    .bind(open.id)
    .bind(mode.code())
    .bind(&seed)
    .bind(f64::from(seconds))
    .bind(profile.code())
    .execute(&mut *tx)
    .await?;
    let keys: Vec<i64> = if mode == MathRoomMode::CoOp {
        vec![0]
    } else {
        players
    };
    for key in keys {
        sqlx::query("INSERT INTO minigame_math_room_progress (match_id, player) VALUES ($1, $2)")
            .bind(open.id)
            .bind(key)
            .execute(&mut *tx)
            .await?;
    }
    sqlx::query("UPDATE minigame_matches SET state = 'ACTIVE' WHERE id = $1")
        .bind(open.id)
        .execute(&mut *tx)
        .await?;
    let first = if mode == MathRoomMode::CoOp {
        Some(
            problem(profile, root(seed)?, open.id, 0)
                .map_err(|_| BombError::InvalidStoredState)?
                .0,
        )
    } else {
        None
    };
    tx.commit().await?;
    sync_channel(pool, channel).await?;
    Ok(vec![MathRoomEvent::Started {
        mode,
        seconds,
        first,
    }])
}

fn root(seed: Vec<u8>) -> Result<RootSeed, BombError> {
    seed.try_into()
        .map(RootSeed::from_bytes)
        .map_err(|_| BombError::InvalidStoredState)
}

struct Room {
    mode: MathRoomMode,
    seed: RootSeed,
    profile: MathProfile,
    open: bool,
    elapsed_ms: i64,
    seconds_left: i64,
}

async fn room(tx: &mut Transaction<'_, Postgres>, id: Uuid) -> Result<Room, BombError> {
    let row = sqlx::query(
        "SELECT mode, seed, profile, deadline > clock_timestamp() AS open, \
                FLOOR(EXTRACT(EPOCH FROM (clock_timestamp() - started_at)) * 1000)::BIGINT AS ms, \
                GREATEST(0, CEIL(EXTRACT(EPOCH FROM (deadline - clock_timestamp()))))::BIGINT AS left \
           FROM minigame_math_room WHERE match_id = $1",
    )
    .bind(id)
    .fetch_one(&mut **tx)
    .await?;
    Ok(Room {
        mode: MathRoomMode::from_code(&row.try_get::<String, _>("mode")?),
        seed: root(row.try_get("seed")?)?,
        profile: MathProfile::from_code(row.try_get("profile")?)
            .ok_or(BombError::InvalidStoredState)?,
        open: row.try_get("open")?,
        elapsed_ms: row.try_get("ms")?,
        seconds_left: row.try_get("left")?,
    })
}

#[derive(Clone, Copy)]
struct Progress {
    idx: i32,
    correct: i32,
    shown_ms: i64,
}

async fn progress(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    key: i64,
) -> Result<Progress, BombError> {
    let row = sqlx::query(
        "SELECT idx, correct, shown_ms FROM minigame_math_room_progress \
          WHERE match_id = $1 AND player = $2 FOR UPDATE",
    )
    .bind(id)
    .bind(key)
    .fetch_one(&mut **tx)
    .await?;
    Ok(Progress {
        idx: row.try_get("idx")?,
        correct: row.try_get("correct")?,
        shown_ms: row.try_get("shown_ms")?,
    })
}

fn statement(current: &Room, id: Uuid, idx: i32) -> Result<(String, i64), BombError> {
    problem(current.profile, current.seed, id, idx).map_err(|_| BombError::InvalidStoredState)
}

enum Action {
    Show,
    Answer(i64),
    Skip,
}

struct Step {
    accepted: Option<bool>,
    problem: String,
    correct: i32,
    event: Option<MathRoomEvent>,
}

/// Applies one input to the stream keyed by `key`. `strict` turns too-fast inputs into errors
/// (Room); otherwise they are ignored (Co-op chat). `None` means nothing happened.
async fn apply(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    current: &Room,
    key: i64,
    actor: i64,
    action: Action,
    strict: bool,
) -> Result<Option<Step>, BombError> {
    let state = progress(tx, id, key).await?;
    let (text, expected) = statement(current, id, state.idx)?;
    let age = current.elapsed_ms - state.shown_ms;
    let show = |accepted, event| Step {
        accepted,
        problem: text.clone(),
        correct: state.correct,
        event,
    };
    match action {
        Action::Show => Ok(Some(show(None, None))),
        Action::Answer(answer) => {
            if age < ANSWER_FLOOR_MS {
                return if strict {
                    Err(BombError::BadStatement("too fast; wait a moment"))
                } else {
                    Ok(None)
                };
            }
            if answer != expected {
                sqlx::query(
                    "UPDATE minigame_math_room_progress SET mistakes = mistakes + 1 \
                      WHERE match_id = $1 AND player = $2",
                )
                .bind(id)
                .bind(key)
                .execute(&mut **tx)
                .await?;
                return Ok(Some(show(Some(false), None)));
            }
            let next_idx = state.idx + 1;
            sqlx::query(
                "UPDATE minigame_math_room_progress SET correct = correct + 1, idx = $3, \
                        solve_ms = solve_ms + $4, shown_ms = $5 \
                  WHERE match_id = $1 AND player = $2",
            )
            .bind(id)
            .bind(key)
            .bind(next_idx)
            .bind(age)
            .bind(current.elapsed_ms)
            .execute(&mut **tx)
            .await?;
            let (next, _) = statement(current, id, next_idx)?;
            let correct = state.correct + 1;
            Ok(Some(Step {
                accepted: Some(true),
                problem: next.clone(),
                correct,
                event: (current.mode == MathRoomMode::CoOp).then(|| MathRoomEvent::CoopSolved {
                    player: unsnowflake(actor).unwrap_or_default(),
                    correct,
                    next,
                }),
            }))
        }
        Action::Skip => {
            if age < SKIP_DELAY_MS {
                return Err(BombError::BadStatement(
                    "a skip opens 2 seconds after a problem appears",
                ));
            }
            if current.mode == MathRoomMode::CoOp {
                sqlx::query(
                    "INSERT INTO minigame_math_room_votes (match_id, idx, player) \
                     VALUES ($1, $2, $3) ON CONFLICT DO NOTHING",
                )
                .bind(id)
                .bind(state.idx)
                .bind(actor)
                .execute(&mut **tx)
                .await?;
                let alive: i64 = sqlx::query_scalar(
                    "SELECT count(*) FROM minigame_match_players WHERE match_id = $1 AND alive",
                )
                .bind(id)
                .fetch_one(&mut **tx)
                .await?;
                let votes: i64 = sqlx::query_scalar(
                    "SELECT count(*) FROM minigame_math_room_votes v \
                       JOIN minigame_match_players p \
                         ON p.match_id = v.match_id AND p.discord_user_id = v.player AND p.alive \
                      WHERE v.match_id = $1 AND v.idx = $2",
                )
                .bind(id)
                .bind(state.idx)
                .fetch_one(&mut **tx)
                .await?;
                let needed = alive / 2 + 1;
                if votes < needed {
                    return Ok(Some(show(
                        None,
                        Some(MathRoomEvent::SkipVote { votes, needed }),
                    )));
                }
            }
            let next_idx = state.idx + 1;
            sqlx::query(
                "UPDATE minigame_math_room_progress SET skips = skips + 1, idx = $3, shown_ms = $4 \
                  WHERE match_id = $1 AND player = $2",
            )
            .bind(id)
            .bind(key)
            .bind(next_idx)
            .bind(current.elapsed_ms)
            .execute(&mut **tx)
            .await?;
            let (next, _) = statement(current, id, next_idx)?;
            Ok(Some(Step {
                accepted: None,
                problem: next.clone(),
                correct: state.correct,
                event: (current.mode == MathRoomMode::CoOp)
                    .then_some(MathRoomEvent::CoopSkipped { next }),
            }))
        }
    }
}

async fn settle_room(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    current: &Room,
) -> Result<MathRoomEvent, BombError> {
    if current.mode == MathRoomMode::CoOp {
        let (correct, mistakes, skips): (i32, i32, i32) = sqlx::query_as(
            "SELECT correct, mistakes, skips FROM minigame_math_room_progress \
              WHERE match_id = $1 AND player = 0",
        )
        .bind(id)
        .fetch_one(&mut **tx)
        .await?;
        settle(tx, id, "SETTLED", None).await?;
        return Ok(MathRoomEvent::CoopSettled {
            correct,
            mistakes,
            skips,
        });
    }
    let rows: Vec<(i64, i32, i32, i64)> = sqlx::query_as(
        "SELECT g.player, g.correct, g.mistakes, g.solve_ms FROM minigame_math_room_progress g \
           JOIN minigame_match_players p \
             ON p.match_id = g.match_id AND p.discord_user_id = g.player AND p.alive \
          WHERE g.match_id = $1 ORDER BY g.correct DESC, g.mistakes, g.solve_ms, p.seat",
    )
    .bind(id)
    .fetch_all(&mut **tx)
    .await?;
    let mut ranking = Vec::with_capacity(rows.len());
    let mut previous: Option<(i32, i32, i64)> = None;
    for (player, correct, mistakes, solve_ms) in &rows {
        let tied = previous == Some((*correct, *mistakes, *solve_ms));
        previous = Some((*correct, *mistakes, *solve_ms));
        ranking.push((unsnowflake(*player)?, *correct, *mistakes, tied));
    }
    settle(tx, id, "SETTLED", rows.first().map(|row| row.0)).await?;
    Ok(MathRoomEvent::RoomSettled { ranking })
}

pub async fn math_room_leave_v1(
    pool: &PgPool,
    channel_id: u64,
    user: u64,
) -> Result<Vec<MathRoomEvent>, BombError> {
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
            vec![MathRoomEvent::Cancelled]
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
            vec![MathRoomEvent::Left]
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
        let mut events = vec![MathRoomEvent::Forfeit {
            player: unsnowflake(user)?,
        }];
        let alive: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM minigame_match_players WHERE match_id = $1 AND alive",
        )
        .bind(open.id)
        .fetch_one(&mut *tx)
        .await?;
        if alive == 0 {
            let current = room(&mut tx, open.id).await?;
            events.push(settle_room(&mut tx, open.id, &current).await?);
        }
        events
    };
    tx.commit().await?;
    sync_channel(pool, channel).await?;
    Ok(events)
}

/// A plain channel message in an active Co-op match; `Vec::new()` means it was only chat.
pub async fn math_coop_message_v1(
    pool: &PgPool,
    channel_id: u64,
    user: u64,
    message_id: u64,
    text: &str,
) -> Result<Vec<MathRoomEvent>, BombError> {
    let Ok(answer) = text.trim().parse::<i64>() else {
        return Ok(Vec::new());
    };
    let (channel, user, message) = (
        snowflake(channel_id)?,
        snowflake(user)?,
        snowflake(message_id)?,
    );
    let mut tx = pool.begin().await?;
    let Some((open, last_message)) = lock_match(&mut tx, channel, "ACTIVE", GAME).await? else {
        return Ok(Vec::new());
    };
    let current = room(&mut tx, open.id).await?;
    if message <= last_message || current.mode != MathRoomMode::CoOp || !current.open {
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
    if member.is_none() {
        return Ok(Vec::new());
    }
    let step = apply(
        &mut tx,
        open.id,
        &current,
        0,
        user,
        Action::Answer(answer),
        false,
    )
    .await?;
    sqlx::query("UPDATE minigame_matches SET last_message_id = $2 WHERE id = $1")
        .bind(open.id)
        .bind(message)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(step.and_then(|step| step.event).into_iter().collect())
}

/// Co-op skip vote (`g mg mrush skip` in the channel).
pub async fn math_coop_skip_v1(
    pool: &PgPool,
    channel_id: u64,
    user: u64,
) -> Result<Vec<MathRoomEvent>, BombError> {
    let (channel, user) = (snowflake(channel_id)?, snowflake(user)?);
    let mut tx = pool.begin().await?;
    let (open, _) = lock_match(&mut tx, channel, "ACTIVE", GAME)
        .await?
        .ok_or(BombError::NoActiveMatch)?;
    let current = room(&mut tx, open.id).await?;
    if current.mode != MathRoomMode::CoOp || !current.open {
        return Err(BombError::WrongPhase);
    }
    let member: Option<i32> = sqlx::query_scalar(
        "SELECT seat FROM minigame_match_players \
          WHERE match_id = $1 AND discord_user_id = $2 AND alive",
    )
    .bind(open.id)
    .bind(user)
    .fetch_optional(&mut *tx)
    .await?;
    member.ok_or(BombError::NotInMatch)?;
    let step = apply(&mut tx, open.id, &current, 0, user, Action::Skip, true).await?;
    tx.commit().await?;
    Ok(step.and_then(|step| step.event).into_iter().collect())
}

pub enum RoomInput {
    Show,
    Answer(i64),
    Skip,
}

/// A Room player's private input, found through their lease.
pub async fn math_room_input_v1(
    pool: &PgPool,
    user: u64,
    input: RoomInput,
) -> Result<RoomStep, BombError> {
    let user = snowflake(user)?;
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
    if current.mode != MathRoomMode::Room || !current.open {
        return Err(BombError::WrongPhase);
    }
    let action = match input {
        RoomInput::Show => Action::Show,
        RoomInput::Answer(answer) => Action::Answer(answer),
        RoomInput::Skip => Action::Skip,
    };
    let step = apply(&mut tx, id, &current, user, user, action, true)
        .await?
        .ok_or(BombError::WrongPhase)?;
    tx.commit().await?;
    Ok(RoomStep {
        channel: unsnowflake(channel)?,
        accepted: step.accepted,
        problem: step.problem,
        correct: step.correct,
        seconds_left: current.seconds_left,
        events: step.event.into_iter().collect(),
    })
}

/// Settles matches past their deadline and expires stale lobbies.
pub async fn math_room_sweep_v1(pool: &PgPool) -> Result<Vec<(u64, MathRoomEvent)>, BombError> {
    let mut posts = Vec::new();
    let due: Vec<i64> = sqlx::query_scalar(
        "SELECT m.channel_id FROM minigame_matches m \
           JOIN minigame_math_room w ON w.match_id = m.id \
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
        posts.push((unsnowflake(channel)?, MathRoomEvent::LobbyExpired));
    }
    Ok(posts)
}
