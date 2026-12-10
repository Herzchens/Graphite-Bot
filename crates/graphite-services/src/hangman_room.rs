//! Hangman Co-op and Race (Spec §93.13), NON_MONETARY, on the multiplayer match container.
//!
//! PROPOSED: Co-op shares one board and one six-mistake budget; members post a single letter or
//! the whole word as a normal channel message (so a member's one-letter chat is a guess), and the
//! board settles on a solve, six mistakes or 10 minutes without a guess. Race gives every player
//! an independent board for the same secret with private guesses (slash only) and lasts 4
//! minutes; solvers rank by fewer mistakes then earlier finish. Secrets are the 6-8 letter common
//! words; 2-8 players; no Thread surface or category/difficulty packs yet.

use std::collections::HashSet;
use std::sync::{LazyLock, Mutex};

use graphite_content::words::common_english_words;
use graphite_core::{DomainRng, OperationId, RootSeed};
use sqlx::{PgPool, Postgres, Row, Transaction};
use uuid::Uuid;

use crate::bomb_party::{
    BombError, claim_lease, constraint_of, lock_match, settle, snowflake, unsnowflake,
};
use crate::hangman_solo::{MAX_MISTAKES, shown};

const GAME: &str = "HANGMAN_ROOM";
const MAX_PLAYERS: usize = 8;
const MIN_PLAYERS: usize = 2;
const COOP_IDLE_MINUTES: i32 = 10;
const RACE_MINUTES: i32 = 4;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HangmanRoomMode {
    CoOp,
    Race,
}

impl HangmanRoomMode {
    const fn code(self) -> &'static str {
        match self {
            Self::CoOp => "CO_OP",
            Self::Race => "RACE",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum HangmanRoomEvent {
    Created {
        mode: HangmanRoomMode,
    },
    Joined {
        players: usize,
    },
    Left,
    Cancelled,
    LobbyExpired,
    Started {
        mode: HangmanRoomMode,
        mask: String,
    },
    /// A shared Co-op guess; `mask` is the board afterwards.
    CoopGuess {
        player: u64,
        guess: String,
        mask: String,
        mistakes: usize,
    },
    RaceFinished {
        player: u64,
        solved: bool,
        mistakes: usize,
    },
    CoopSettled {
        solved: bool,
        secret: String,
        mistakes: usize,
    },
    RaceSettled {
        ranking: Vec<(u64, usize)>,
        failed: Vec<u64>,
        secret: String,
    },
    Forfeit {
        player: u64,
    },
}

/// A Race player's private view after a guess, plus the public events to post.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HangmanRaceGuess {
    pub channel: u64,
    pub mask: String,
    pub mistakes: usize,
    pub tried: String,
    pub events: Vec<HangmanRoomEvent>,
}

static COOP_CHANNELS: LazyLock<Mutex<HashSet<i64>>> = LazyLock::new(Mutex::default);

/// Whether `channel_id` hosts an active Hangman Co-op (an in-memory hint; Race is slash-only).
#[must_use]
pub fn hangman_coop_channel_active(channel_id: u64) -> bool {
    let Ok(channel) = i64::try_from(channel_id) else {
        return false;
    };
    COOP_CHANNELS
        .lock()
        .is_ok_and(|channels| channels.contains(&channel))
}

pub async fn hangman_room_load_active_v1(pool: &PgPool) -> Result<(), BombError> {
    let channels: Vec<i64> = sqlx::query_scalar(
        "SELECT channel_id FROM minigame_matches \
          WHERE state = 'ACTIVE' AND game = $1 AND room_mode = 'CO_OP'",
    )
    .bind(GAME)
    .fetch_all(pool)
    .await?;
    if let Ok(mut set) = COOP_CHANNELS.lock() {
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
    if let Ok(mut set) = COOP_CHANNELS.lock() {
        if active {
            set.insert(channel);
        } else {
            set.remove(&channel);
        }
    }
    Ok(())
}

pub async fn hangman_room_create_v1(
    pool: &PgPool,
    guild_id: u64,
    channel_id: u64,
    owner: u64,
    mode: HangmanRoomMode,
) -> Result<Vec<HangmanRoomEvent>, BombError> {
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
    Ok(vec![HangmanRoomEvent::Created { mode }])
}

pub async fn hangman_room_join_v1(
    pool: &PgPool,
    channel_id: u64,
    user: u64,
) -> Result<Vec<HangmanRoomEvent>, BombError> {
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
    Ok(vec![HangmanRoomEvent::Joined { players: count + 1 }])
}

pub async fn hangman_room_start_v1(
    pool: &PgPool,
    channel_id: u64,
    user: u64,
) -> Result<Vec<HangmanRoomEvent>, BombError> {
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
        HangmanRoomMode::Race
    } else {
        HangmanRoomMode::CoOp
    };
    let secrets: Vec<&str> = common_english_words()
        .iter()
        .copied()
        .filter(|word| (6..=8).contains(&word.len()))
        .collect();
    let count = u64::try_from(secrets.len()).map_err(|_| BombError::NoPrompt)?;
    let index = DomainRng::derive(
        RootSeed::generate(),
        OperationId::new(),
        "minigame.hangman_room.v1",
    )
    .sample_uniform_below(count)
    .ok()
    .and_then(|index| usize::try_from(index).ok())
    .ok_or(BombError::NoPrompt)?;
    let secret = secrets[index];
    let minutes = if mode == HangmanRoomMode::Race {
        RACE_MINUTES
    } else {
        COOP_IDLE_MINUTES
    };
    sqlx::query(
        "INSERT INTO minigame_hangman_room (match_id, mode, secret, started_at, deadline) \
         VALUES ($1, $2, $3, clock_timestamp(), clock_timestamp() + $4 * interval '1 minute')",
    )
    .bind(open.id)
    .bind(mode.code())
    .bind(secret)
    .bind(minutes)
    .execute(&mut *tx)
    .await?;
    sqlx::query("UPDATE minigame_matches SET state = 'ACTIVE' WHERE id = $1")
        .bind(open.id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    sync_channel(pool, channel).await?;
    Ok(vec![HangmanRoomEvent::Started {
        mode,
        mask: shown(secret, ""),
    }])
}

struct Room {
    secret: String,
    mode: HangmanRoomMode,
    open: bool,
    elapsed_ms: i64,
}

async fn room(tx: &mut Transaction<'_, Postgres>, id: Uuid) -> Result<Room, BombError> {
    let row = sqlx::query(
        "SELECT secret, mode, deadline > clock_timestamp() AS open, \
                FLOOR(EXTRACT(EPOCH FROM (clock_timestamp() - started_at)) * 1000)::BIGINT AS ms \
           FROM minigame_hangman_room WHERE match_id = $1",
    )
    .bind(id)
    .fetch_one(&mut **tx)
    .await?;
    Ok(Room {
        secret: row.try_get("secret")?,
        mode: if row.try_get::<String, _>("mode")? == "RACE" {
            HangmanRoomMode::Race
        } else {
            HangmanRoomMode::CoOp
        },
        open: row.try_get("open")?,
        elapsed_ms: row.try_get("ms")?,
    })
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum Guess {
    Letter(char),
    Answer(String),
}

fn parse_guess(text: &str, secret: &str) -> Option<Guess> {
    let word = text.trim().to_lowercase();
    if !word.bytes().all(|byte| byte.is_ascii_lowercase()) {
        return None;
    }
    match word.len() {
        1 => word.chars().next().map(Guess::Letter),
        length if length == secret.len() => Some(Guess::Answer(word)),
        _ => None,
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct Board {
    letters: String,
    wrong: Vec<String>,
}

impl Board {
    fn mistakes(&self, secret: &str) -> usize {
        self.wrong.len()
            + self
                .letters
                .chars()
                .filter(|letter| !secret.contains(*letter))
                .count()
    }

    fn solved(&self, secret: &str) -> bool {
        !shown(secret, &self.letters).contains('_')
    }

    /// Applies a guess; `None` when it repeats an earlier one.
    fn apply(&mut self, secret: &str, guess: &Guess) -> Option<bool> {
        match guess {
            Guess::Letter(letter) => {
                if self.letters.contains(*letter) {
                    return None;
                }
                self.letters.push(*letter);
                Some(self.solved(secret))
            }
            Guess::Answer(answer) => {
                if self.wrong.contains(answer) {
                    return None;
                }
                if answer == secret {
                    // Reveal the board but keep earlier misses so the mistake count stays right.
                    for letter in secret.chars() {
                        if !self.letters.contains(letter) {
                            self.letters.push(letter);
                        }
                    }
                    return Some(true);
                }
                self.wrong.push(answer.clone());
                Some(false)
            }
        }
    }

    fn label(guess: &Guess) -> String {
        match guess {
            Guess::Letter(letter) => letter.to_ascii_uppercase().to_string(),
            Guess::Answer(answer) => answer.to_ascii_uppercase(),
        }
    }
}

async fn load_board(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    player: i64,
) -> Result<Board, BombError> {
    sqlx::query(
        "INSERT INTO minigame_hangman_room_boards (match_id, player) VALUES ($1, $2) \
         ON CONFLICT DO NOTHING",
    )
    .bind(id)
    .bind(player)
    .execute(&mut **tx)
    .await?;
    let row = sqlx::query(
        "SELECT letters, wrong_answers FROM minigame_hangman_room_boards \
          WHERE match_id = $1 AND player = $2",
    )
    .bind(id)
    .bind(player)
    .fetch_one(&mut **tx)
    .await?;
    Ok(Board {
        letters: row.try_get("letters")?,
        wrong: row.try_get("wrong_answers")?,
    })
}

async fn save_board(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    player: i64,
    board: &Board,
) -> Result<(), BombError> {
    sqlx::query(
        "UPDATE minigame_hangman_room_boards SET letters = $3, wrong_answers = $4 \
          WHERE match_id = $1 AND player = $2",
    )
    .bind(id)
    .bind(player)
    .bind(&board.letters)
    .bind(&board.wrong)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn settle_room(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    room: &Room,
) -> Result<HangmanRoomEvent, BombError> {
    let secret = room.secret.clone();
    if room.mode == HangmanRoomMode::CoOp {
        let board = load_board(tx, id, 0).await?;
        let solved = board.solved(&secret);
        let mistakes = board.mistakes(&secret);
        settle(tx, id, "SETTLED", None).await?;
        return Ok(HangmanRoomEvent::CoopSettled {
            solved,
            secret,
            mistakes,
        });
    }
    let results: Vec<(i64, i32)> = sqlx::query_as(
        "SELECT player, mistakes FROM minigame_hangman_room_results \
          WHERE match_id = $1 AND solved ORDER BY mistakes, finish_ms, player",
    )
    .bind(id)
    .fetch_all(&mut **tx)
    .await?;
    let failed: Vec<i64> = sqlx::query_scalar(
        "SELECT discord_user_id FROM minigame_match_players p WHERE p.match_id = $1 AND p.alive \
            AND NOT EXISTS (SELECT 1 FROM minigame_hangman_room_results r \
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
    Ok(HangmanRoomEvent::RaceSettled {
        ranking: results
            .into_iter()
            .map(|(player, mistakes)| {
                Ok((
                    unsnowflake(player)?,
                    usize::try_from(mistakes).map_err(|_| BombError::InvalidStoredState)?,
                ))
            })
            .collect::<Result<_, BombError>>()?,
        failed: failed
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
                SELECT 1 FROM minigame_hangman_room_results r \
                 WHERE r.match_id = p.match_id AND r.player = p.discord_user_id))",
    )
    .bind(id)
    .fetch_one(&mut **tx)
    .await?)
}

pub async fn hangman_room_leave_v1(
    pool: &PgPool,
    channel_id: u64,
    user: u64,
) -> Result<Vec<HangmanRoomEvent>, BombError> {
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
            vec![HangmanRoomEvent::Cancelled]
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
            vec![HangmanRoomEvent::Left]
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
        let mut events = vec![HangmanRoomEvent::Forfeit {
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
            || (current.mode == HangmanRoomMode::Race && race_done(&mut tx, open.id).await?)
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
pub async fn hangman_coop_guess_v1(
    pool: &PgPool,
    channel_id: u64,
    user: u64,
    message_id: u64,
    text: &str,
) -> Result<Vec<HangmanRoomEvent>, BombError> {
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
    if message <= last_message || current.mode != HangmanRoomMode::CoOp || !current.open {
        return Ok(Vec::new());
    }
    let Some(guess) = parse_guess(text, &current.secret) else {
        return Ok(Vec::new());
    };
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
    let mut state = load_board(&mut tx, open.id, 0).await?;
    let Some(solved) = state.apply(&current.secret, &guess) else {
        return Ok(Vec::new());
    };
    save_board(&mut tx, open.id, 0, &state).await?;
    sqlx::query("UPDATE minigame_matches SET last_message_id = $2 WHERE id = $1")
        .bind(open.id)
        .bind(message)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "UPDATE minigame_hangman_room SET deadline = clock_timestamp() + $2 * interval '1 minute' \
          WHERE match_id = $1",
    )
    .bind(open.id)
    .bind(COOP_IDLE_MINUTES)
    .execute(&mut *tx)
    .await?;
    let mistakes = state.mistakes(&current.secret);
    let mut events = vec![HangmanRoomEvent::CoopGuess {
        player: unsnowflake(user)?,
        guess: Board::label(&guess),
        mask: shown(&current.secret, &state.letters),
        mistakes,
    }];
    if solved || mistakes >= MAX_MISTAKES {
        events.push(settle_room(&mut tx, open.id, &current).await?);
    }
    tx.commit().await?;
    sync_channel(pool, channel).await?;
    Ok(events)
}

/// A Race player's private guess, found through their lease.
pub async fn hangman_race_guess_v1(
    pool: &PgPool,
    user: u64,
    text: &str,
) -> Result<HangmanRaceGuess, BombError> {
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
    if current.mode != HangmanRoomMode::Race || !current.open {
        return Err(BombError::WrongPhase);
    }
    let finished: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM minigame_hangman_room_results \
          WHERE match_id = $1 AND player = $2)",
    )
    .bind(id)
    .bind(user)
    .fetch_one(&mut *tx)
    .await?;
    if finished {
        return Err(BombError::WrongPhase);
    }
    let guess = parse_guess(text, &current.secret)
        .ok_or(BombError::BadStatement("send one letter or the whole word"))?;
    let mut state = load_board(&mut tx, id, user).await?;
    let solved = state
        .apply(&current.secret, &guess)
        .ok_or(BombError::BadStatement("you already tried that"))?;
    save_board(&mut tx, id, user, &state).await?;
    let mistakes = state.mistakes(&current.secret);
    let mut events = Vec::new();
    if solved || mistakes >= MAX_MISTAKES {
        sqlx::query(
            "INSERT INTO minigame_hangman_room_results (match_id, player, solved, mistakes, finish_ms) \
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(id)
        .bind(user)
        .bind(solved)
        .bind(i32::try_from(mistakes).map_err(|_| BombError::InvalidStoredState)?)
        .bind(current.elapsed_ms)
        .execute(&mut *tx)
        .await?;
        events.push(HangmanRoomEvent::RaceFinished {
            player: unsnowflake(user)?,
            solved,
            mistakes,
        });
        if race_done(&mut tx, id).await? {
            events.push(settle_room(&mut tx, id, &current).await?);
        }
    }
    tx.commit().await?;
    sync_channel(pool, channel).await?;
    Ok(HangmanRaceGuess {
        channel: unsnowflake(channel)?,
        mask: shown(&current.secret, &state.letters),
        mistakes,
        tried: state.letters.clone(),
        events,
    })
}

/// Settles matches past their deadline and expires stale lobbies.
pub async fn hangman_room_sweep_v1(
    pool: &PgPool,
) -> Result<Vec<(u64, HangmanRoomEvent)>, BombError> {
    let mut posts = Vec::new();
    let due: Vec<i64> = sqlx::query_scalar(
        "SELECT m.channel_id FROM minigame_matches m \
           JOIN minigame_hangman_room w ON w.match_id = m.id \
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
        posts.push((unsnowflake(channel)?, HangmanRoomEvent::LobbyExpired));
    }
    Ok(posts)
}
