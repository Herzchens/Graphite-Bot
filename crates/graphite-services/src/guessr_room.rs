//! Guessr Co-op and Room (Spec §93.15) for flags, NON_MONETARY, on the multiplayer match container.
//!
//! PROPOSED: both modes play five rounds of one flag each, 60 s per round, 2-8 players. Co-op is
//! one shared guess after discussion: any member submits it with `guess`, no earlier than 10 s
//! after the flag appears, and the first submission is the team's only guess (a correct one scores
//! the round for the team). Room uses private guesses (slash command only): each player guesses
//! once per round, the round locks when every player still in the room has guessed or the 60 s run
//! out, and then all answers are revealed together (reveal-after-lock) and each correct player scores
//! one point. A Room ties are shared; there is no sudden death here. Items never repeat in a match.

use std::collections::HashSet;
use std::sync::{LazyLock, Mutex};

use graphite_content::packs::{PackItem, guessr_items};
use graphite_core::OperationId;
use sqlx::{PgPool, Postgres, Row, Transaction};
use uuid::Uuid;

use crate::bomb_party::{
    BombError, Draw, claim_lease, constraint_of, lock_match, settle, snowflake, unsnowflake,
};
use crate::content_retirement::retired;
use crate::guessr_solo::{GuessrDifficulty, GuessrLanguage};

const GAME: &str = "GUESSR_ROOM";
const MAX_PLAYERS: usize = 8;
const MIN_PLAYERS: usize = 2;
const ROUNDS: i16 = 5;
const ROUND_SECONDS: i64 = 60;
const DISCUSSION_SECONDS: i64 = 10;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GuessrRoomMode {
    CoOp,
    Room,
}

impl GuessrRoomMode {
    const fn code(self) -> &'static str {
        match self {
            Self::CoOp => "CO_OP",
            Self::Room => "ROOM",
        }
    }

    fn from_code(code: &str) -> Self {
        if code == "ROOM" {
            Self::Room
        } else {
            Self::CoOp
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum GuessrRoomEvent {
    Created {
        mode: GuessrRoomMode,
    },
    Joined {
        players: usize,
    },
    Left,
    Cancelled,
    LobbyExpired,
    Question {
        round: i16,
        rounds: i16,
        prompt: String,
        seconds: i64,
    },
    /// A Room player locked a private guess (the guess itself stays hidden until the reveal).
    Locked {
        player: u64,
    },
    /// The Co-op team's one guess.
    CoopGuess {
        player: u64,
        guess: String,
        correct: bool,
        answer: String,
    },
    /// Room reveal after the lock: every guess, in seat order, with the correct answer.
    Reveal {
        answer: String,
        guesses: Vec<(u64, String, bool)>,
    },
    /// A round nobody (Co-op) or no player (Room) answered before the deadline.
    TimedOut {
        answer: String,
    },
    Settled {
        mode: GuessrRoomMode,
        rounds: i16,
        scores: Vec<(u64, i32)>,
        tied: bool,
    },
    Forfeit {
        player: u64,
    },
}

/// A private guess: the channel to post the public events in and what to tell the caller.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RoomGuess {
    pub channel: u64,
    pub events: Vec<GuessrRoomEvent>,
}

static ACTIVE_CHANNELS: LazyLock<Mutex<HashSet<i64>>> = LazyLock::new(Mutex::default);

/// Whether `channel_id` hosts an active Guessr room (an in-memory hint).
#[must_use]
pub fn guessr_room_channel_active(channel_id: u64) -> bool {
    let Ok(channel) = i64::try_from(channel_id) else {
        return false;
    };
    ACTIVE_CHANNELS
        .lock()
        .is_ok_and(|channels| channels.contains(&channel))
}

pub async fn guessr_room_load_active_v1(pool: &PgPool) -> Result<(), BombError> {
    let channels: Vec<i64> = sqlx::query_scalar(
        "SELECT channel_id FROM minigame_matches WHERE state = 'ACTIVE' AND game = $1",
    )
    .bind(GAME)
    .fetch_all(pool)
    .await?;
    if let Ok(mut set) = ACTIVE_CHANNELS.lock() {
        set.extend(channels);
    }
    Ok(())
}

async fn sync_channel(pool: &PgPool, channel: i64) -> Result<(), BombError> {
    let active: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM minigame_matches WHERE channel_id = $1 \
            AND state = 'ACTIVE' AND game = $2)",
    )
    .bind(channel)
    .bind(GAME)
    .fetch_one(pool)
    .await?;
    if let Ok(mut set) = ACTIVE_CHANNELS.lock() {
        if active {
            set.insert(channel);
        } else {
            set.remove(&channel);
        }
    }
    Ok(())
}

pub async fn guessr_room_create_v1(
    pool: &PgPool,
    guild_id: u64,
    channel_id: u64,
    owner: u64,
    (mode, language, difficulty): (GuessrRoomMode, GuessrLanguage, GuessrDifficulty),
) -> Result<Vec<GuessrRoomEvent>, BombError> {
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
    sqlx::query(
        "INSERT INTO minigame_guessr_room (match_id, mode, lang, difficulty, rounds) \
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(id)
    .bind(mode.code())
    .bind(language.code())
    .bind(difficulty.code())
    .bind(ROUNDS)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(vec![GuessrRoomEvent::Created { mode }])
}

pub async fn guessr_room_join_v1(
    pool: &PgPool,
    channel_id: u64,
    user: u64,
) -> Result<Vec<GuessrRoomEvent>, BombError> {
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
    Ok(vec![GuessrRoomEvent::Joined { players: count + 1 }])
}

struct Room {
    mode: GuessrRoomMode,
    lang: String,
    difficulty: String,
    rounds: i16,
    round: i16,
    item_id: Option<String>,
    used: Vec<String>,
    open: bool,
    elapsed_ms: i64,
}

async fn room(tx: &mut Transaction<'_, Postgres>, id: Uuid) -> Result<Room, BombError> {
    let row = sqlx::query(
        "SELECT mode, lang, difficulty, rounds, round, item_id, used, \
                COALESCE(deadline > clock_timestamp(), FALSE) AS open, \
                COALESCE(FLOOR(EXTRACT(EPOCH FROM (clock_timestamp() - opened_at)) * 1000), 0)::BIGINT \
                    AS ms \
           FROM minigame_guessr_room WHERE match_id = $1",
    )
    .bind(id)
    .fetch_one(&mut **tx)
    .await?;
    Ok(Room {
        mode: GuessrRoomMode::from_code(&row.try_get::<String, _>("mode")?),
        lang: row.try_get("lang")?,
        difficulty: row.try_get("difficulty")?,
        rounds: row.try_get("rounds")?,
        round: row.try_get("round")?,
        item_id: row.try_get("item_id")?,
        used: row.try_get("used")?,
        open: row.try_get("open")?,
        elapsed_ms: row.try_get("ms")?,
    })
}

fn find_item(id: &str) -> Option<&'static PackItem> {
    guessr_items().iter().find(|item| item.id == id)
}

fn pick(lang: &str, difficulty: &str, used: &[String]) -> Result<&'static PackItem, BombError> {
    let fresh =
        |item: &&PackItem| item.lang == lang && !used.contains(&item.id) && !retired(&item.id);
    let mut pool: Vec<&'static PackItem> = guessr_items()
        .iter()
        .filter(fresh)
        .filter(|item| item.difficulty == difficulty)
        .collect();
    if pool.is_empty() {
        pool = guessr_items().iter().filter(fresh).collect();
    }
    let index = Draw::new().below(pool.len())?;
    pool.get(index).copied().ok_or(BombError::NoPrompt)
}

async fn ask(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    current: &Room,
    round: i16,
) -> Result<GuessrRoomEvent, BombError> {
    let item = pick(&current.lang, &current.difficulty, &current.used)?;
    let mut used = current.used.clone();
    used.push(item.id.clone());
    sqlx::query(
        "UPDATE minigame_guessr_room SET round = $2, item_id = $3, used = $4, \
                opened_at = clock_timestamp(), \
                deadline = clock_timestamp() + make_interval(secs => $5) WHERE match_id = $1",
    )
    .bind(id)
    .bind(round)
    .bind(&item.id)
    .bind(&used)
    // A whole number of seconds, exactly representable.
    .bind(f64::from(
        i32::try_from(ROUND_SECONDS).map_err(|_| BombError::InvalidStoredState)?,
    ))
    .execute(&mut **tx)
    .await?;
    Ok(GuessrRoomEvent::Question {
        round,
        rounds: current.rounds,
        prompt: item.prompt.clone(),
        seconds: ROUND_SECONDS,
    })
}

async fn scores(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
) -> Result<Vec<(i64, i32)>, BombError> {
    Ok(sqlx::query_as(
        "SELECT p.discord_user_id, COALESCE(s.points, 0) FROM minigame_match_players p \
           LEFT JOIN minigame_guessr_room_scores s \
                  ON s.match_id = p.match_id AND s.player = p.discord_user_id \
          WHERE p.match_id = $1 ORDER BY COALESCE(s.points, 0) DESC, p.seat",
    )
    .bind(id)
    .fetch_all(&mut **tx)
    .await?)
}

async fn settle_room(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    current: &Room,
) -> Result<GuessrRoomEvent, BombError> {
    let ranked = if current.mode == GuessrRoomMode::CoOp {
        // The team score lives under player 0.
        let team: Option<i32> = sqlx::query_scalar(
            "SELECT points FROM minigame_guessr_room_scores WHERE match_id = $1 AND player = 0",
        )
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?;
        vec![(0_i64, team.unwrap_or(0))]
    } else {
        scores(tx, id).await?
    };
    let top = ranked.first().map_or(0, |(_, points)| *points);
    let leaders: Vec<i64> = ranked
        .iter()
        .filter(|(_, points)| *points == top)
        .map(|(player, _)| *player)
        .collect();
    let winner = match (current.mode, leaders.as_slice()) {
        (GuessrRoomMode::Room, [only]) => Some(*only),
        _ => None,
    };
    settle(tx, id, "SETTLED", winner).await?;
    Ok(GuessrRoomEvent::Settled {
        mode: current.mode,
        rounds: current.rounds,
        scores: ranked
            .into_iter()
            .map(|(player, points)| {
                Ok((if player == 0 { 0 } else { unsnowflake(player)? }, points))
            })
            .collect::<Result<_, BombError>>()?,
        tied: current.mode == GuessrRoomMode::Room && leaders.len() > 1,
    })
}

async fn add_point(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    player: i64,
) -> Result<(), BombError> {
    sqlx::query(
        "INSERT INTO minigame_guessr_room_scores (match_id, player, points) VALUES ($1, $2, 1) \
         ON CONFLICT (match_id, player) DO UPDATE SET points = minigame_guessr_room_scores.points + 1",
    )
    .bind(id)
    .bind(player)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// The next question, or the end of the match after the last round.
async fn after_round(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    current: &Room,
) -> Result<GuessrRoomEvent, BombError> {
    if current.round < current.rounds {
        ask(tx, id, current, current.round + 1).await
    } else {
        settle_room(tx, id, current).await
    }
}

/// Reveals a Room round: scores every correct guess and returns every guess in seat order.
async fn reveal(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    current: &Room,
    item: &PackItem,
) -> Result<GuessrRoomEvent, BombError> {
    let rows: Vec<(i64, String)> = sqlx::query_as(
        "SELECT g.player, g.guess FROM minigame_guessr_room_guesses g \
           JOIN minigame_match_players p ON p.match_id = g.match_id AND p.discord_user_id = g.player \
          WHERE g.match_id = $1 AND g.round = $2 ORDER BY p.seat",
    )
    .bind(id)
    .bind(current.round)
    .fetch_all(&mut **tx)
    .await?;
    let mut guesses = Vec::new();
    for (player, guess) in rows {
        let correct = item.accepts(&guess);
        if correct {
            add_point(tx, id, player).await?;
        }
        guesses.push((unsnowflake(player)?, guess, correct));
    }
    Ok(GuessrRoomEvent::Reveal {
        answer: item.answer.clone(),
        guesses,
    })
}

/// Whether every player still in the room has locked a guess for the current round.
async fn all_guessed(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    round: i16,
) -> Result<bool, BombError> {
    Ok(sqlx::query_scalar(
        "SELECT NOT EXISTS (SELECT 1 FROM minigame_match_players p \
          WHERE p.match_id = $1 AND p.alive AND NOT EXISTS ( \
                SELECT 1 FROM minigame_guessr_room_guesses g \
                 WHERE g.match_id = p.match_id AND g.player = p.discord_user_id AND g.round = $2))",
    )
    .bind(id)
    .bind(round)
    .fetch_one(&mut **tx)
    .await?)
}

pub async fn guessr_room_start_v1(
    pool: &PgPool,
    channel_id: u64,
    user: u64,
) -> Result<Vec<GuessrRoomEvent>, BombError> {
    let (channel, user) = (snowflake(channel_id)?, snowflake(user)?);
    let mut tx = pool.begin().await?;
    let (open, _) = lock_match(&mut tx, channel, "LOBBY", GAME)
        .await?
        .ok_or(BombError::NoLobby)?;
    if open.owner != user {
        return Err(BombError::NotOwner);
    }
    crate::minigame_room::require_ready(&mut tx, open.id).await?;
    let players: i64 =
        sqlx::query_scalar("SELECT count(*) FROM minigame_match_players WHERE match_id = $1")
            .bind(open.id)
            .fetch_one(&mut *tx)
            .await?;
    if usize::try_from(players).map_err(|_| BombError::InvalidStoredState)? < MIN_PLAYERS {
        return Err(BombError::TooFewPlayers);
    }
    let current = room(&mut tx, open.id).await?;
    let question = ask(&mut tx, open.id, &current, 1).await?;
    sqlx::query("UPDATE minigame_matches SET state = 'ACTIVE' WHERE id = $1")
        .bind(open.id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    sync_channel(pool, channel).await?;
    Ok(vec![question])
}

pub async fn guessr_room_leave_v1(
    pool: &PgPool,
    channel_id: u64,
    user: u64,
) -> Result<Vec<GuessrRoomEvent>, BombError> {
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
            vec![GuessrRoomEvent::Cancelled]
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
            vec![GuessrRoomEvent::Left]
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
        let mut events = vec![GuessrRoomEvent::Forfeit {
            player: unsnowflake(user)?,
        }];
        let current = room(&mut tx, open.id).await?;
        let alive: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM minigame_match_players WHERE match_id = $1 AND alive",
        )
        .bind(open.id)
        .fetch_one(&mut *tx)
        .await?;
        let needed = if current.mode == GuessrRoomMode::Room {
            2
        } else {
            1
        };
        if alive < needed {
            events.push(settle_room(&mut tx, open.id, &current).await?);
        } else if current.mode == GuessrRoomMode::Room
            && all_guessed(&mut tx, open.id, current.round).await?
            && let Some(item) = current.item_id.as_deref().and_then(find_item)
        {
            // Everyone left in the room had already locked in: the round reveals now.
            events.push(reveal(&mut tx, open.id, &current, item).await?);
            events.push(after_round(&mut tx, open.id, &current).await?);
        }
        events
    };
    tx.commit().await?;
    sync_channel(pool, channel).await?;
    Ok(events)
}

/// A guess by `user`, found through their lease: the Co-op team's shared guess, or a Room player's
/// private guess.
pub async fn guessr_room_guess_v1(
    pool: &PgPool,
    user: u64,
    text: &str,
    private: bool,
) -> Result<RoomGuess, BombError> {
    let user = snowflake(user)?;
    let guess = text.trim();
    if guess.is_empty() || guess.chars().count() > 80 {
        return Err(BombError::BadStatement("give a country name"));
    }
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
    let item = current
        .item_id
        .as_deref()
        .and_then(find_item)
        .ok_or(BombError::InvalidStoredState)?;
    if !current.open {
        return Err(BombError::WrongPhase);
    }
    if current.mode == GuessrRoomMode::Room && !private {
        return Err(BombError::BadStatement(
            "Room guesses are private: use the slash command `/minigame input:groom guess <country>`",
        ));
    }
    let mut events = Vec::new();
    if current.mode == GuessrRoomMode::CoOp {
        if current.elapsed_ms < DISCUSSION_SECONDS * 1_000 {
            return Err(BombError::BadStatement(
                "discuss first: the shared guess opens 10 seconds after the flag",
            ));
        }
        sqlx::query(
            "INSERT INTO minigame_guessr_room_guesses (match_id, round, player, guess) \
             VALUES ($1, $2, 0, $3)",
        )
        .bind(id)
        .bind(current.round)
        .bind(guess)
        .execute(&mut *tx)
        .await
        .map_err(|error| {
            if constraint_of(&error).as_deref() == Some("minigame_guessr_room_guesses_pkey") {
                BombError::WrongPhase
            } else {
                error.into()
            }
        })?;
        let correct = item.accepts(guess);
        if correct {
            add_point(&mut tx, id, 0).await?;
        }
        events.push(GuessrRoomEvent::CoopGuess {
            player: unsnowflake(user)?,
            guess: guess.to_owned(),
            correct,
            answer: item.answer.clone(),
        });
        events.push(after_round(&mut tx, id, &current).await?);
    } else {
        sqlx::query(
            "INSERT INTO minigame_guessr_room_guesses (match_id, round, player, guess) \
             VALUES ($1, $2, $3, $4)",
        )
        .bind(id)
        .bind(current.round)
        .bind(user)
        .bind(guess)
        .execute(&mut *tx)
        .await
        .map_err(|error| {
            if constraint_of(&error).as_deref() == Some("minigame_guessr_room_guesses_pkey") {
                BombError::BadStatement("you already locked a guess this round")
            } else {
                error.into()
            }
        })?;
        events.push(GuessrRoomEvent::Locked {
            player: unsnowflake(user)?,
        });
        if all_guessed(&mut tx, id, current.round).await? {
            events.push(reveal(&mut tx, id, &current, item).await?);
            events.push(after_round(&mut tx, id, &current).await?);
        }
    }
    tx.commit().await?;
    sync_channel(pool, channel).await?;
    Ok(RoomGuess {
        channel: unsnowflake(channel)?,
        events,
    })
}

/// Closes rounds past their deadline and expires stale lobbies.
pub async fn guessr_room_sweep_v1(pool: &PgPool) -> Result<Vec<(u64, GuessrRoomEvent)>, BombError> {
    let mut posts = Vec::new();
    let due: Vec<i64> = sqlx::query_scalar(
        "SELECT m.channel_id FROM minigame_matches m \
           JOIN minigame_guessr_room t ON t.match_id = m.id \
          WHERE m.state = 'ACTIVE' AND m.game = $1 AND t.deadline <= clock_timestamp()",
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
        if current.open {
            continue;
        }
        let Some(item) = current.item_id.as_deref().and_then(find_item) else {
            continue;
        };
        let channel_id = unsnowflake(channel)?;
        if current.mode == GuessrRoomMode::Room {
            posts.push((channel_id, reveal(&mut tx, open.id, &current, item).await?));
        } else {
            posts.push((
                channel_id,
                GuessrRoomEvent::TimedOut {
                    answer: item.answer.clone(),
                },
            ));
        }
        posts.push((channel_id, after_round(&mut tx, open.id, &current).await?));
        tx.commit().await?;
        sync_channel(pool, channel).await?;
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
        posts.push((unsnowflake(channel)?, GuessrRoomEvent::LobbyExpired));
    }
    Ok(posts)
}

#[cfg(test)]
mod tests {
    use super::pick;

    #[test]
    fn the_picker_respects_language_and_never_repeats_inside_a_match() {
        let mut used = Vec::new();
        for _ in 0..10 {
            let item = pick("en", "EASY", &used).unwrap();
            assert_eq!(item.lang, "en");
            assert!(!used.contains(&item.id));
            used.push(item.id.clone());
        }
    }
}
