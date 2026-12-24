//! Trivia Co-op and Room (Spec §93.10), NON_MONETARY, on the multiplayer match container.
//!
//! PROPOSED: both modes play five rounds of one question each, answered as plain channel messages
//! (the whole message must be the exact answer). Co-op shares one team score: any member's correct
//! answer scores the round for the team, with 45 s (Easy/Normal) or 60 s (Hard/Expert) per question.
//! Room is PvP: the first authoritative correct answer wins the round point and ends the round, with
//! 25 s or 35 s per question. A Room that ends tied at the top plays sudden-death rounds of 30 s
//! between the tied players only, where the first correct answer wins the match, for at most three
//! extra rounds before it is declared a shared tie. Wrong answers are ignored.
//! In Room and Team, somebody who does not play and posts the exact answer voids the question: another
//! one takes its place in the same round. That happens at most twice in a match, so that nobody can
//! stop a match for good; later answers from outside are ignored, as they always are in Co-op.
//! Team-v-Team splits 4-8 players (an even number) into two equal teams when the match starts,
//! alternating by seat order; it uses the Room deadlines, the first correct answer scores the round
//! for the answerer's team, and each player has at most three valid answer submissions per question
//! (a valid submission is a short single-line message of at most 60 characters and five words, so
//! ordinary chat does not burn the allowance). A tie after the last round plays sudden death among
//! everyone. Otherwise 2-8 players; the lobby lives in the channel, not a Thread.

use std::collections::HashSet;
use std::sync::{LazyLock, Mutex};

use graphite_content::packs::{PackItem, trivia_items};
use graphite_core::OperationId;
use sqlx::{PgPool, Postgres, Row, Transaction};
use uuid::Uuid;

use crate::bomb_party::{
    BombError, Draw, claim_lease, constraint_of, lock_match, settle, snowflake, unsnowflake,
};
use crate::content_retirement::retired;
use crate::trivia_solo::{TriviaDifficulty, TriviaLanguage, in_topic, trivia_topics};

const GAME: &str = "TRIVIA_ROOM";
const MAX_PLAYERS: usize = 8;
const MIN_PLAYERS: usize = 2;
const ROUNDS: i16 = 5;
const SUDDEN_ROUNDS: i16 = 3;
const SUDDEN_SECONDS: i64 = 30;
const MAX_SUBMISSIONS: i16 = 3;
const MAX_VOIDED: usize = 2;

/// A short single-line message that could be an answer: at most 60 characters and five words.
fn answer_shaped(text: &str) -> bool {
    let text = text.trim();
    !text.is_empty()
        && !text.contains('\n')
        && text.chars().count() <= 60
        && text.split_whitespace().count() <= 5
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TriviaRoomMode {
    CoOp,
    Room,
    Team,
}

impl TriviaRoomMode {
    const fn code(self) -> &'static str {
        match self {
            Self::CoOp => "CO_OP",
            Self::Room => "ROOM",
            Self::Team => "TEAM",
        }
    }

    fn from_code(code: &str) -> Self {
        match code {
            "ROOM" => Self::Room,
            "TEAM" => Self::Team,
            _ => Self::CoOp,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TriviaRoomEvent {
    Created {
        mode: TriviaRoomMode,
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
        sudden: bool,
        prompt: String,
        seconds: i64,
    },
    RoundSolved {
        player: u64,
        answer: String,
    },
    RoundTimedOut {
        answer: String,
    },
    /// Somebody who does not play posted the answer; another question takes its place.
    QuestionVoided {
        player: u64,
        answer: String,
    },
    Settled {
        mode: TriviaRoomMode,
        rounds: i16,
        scores: Vec<(u64, i32)>,
        tied: bool,
    },
    Forfeit {
        player: u64,
    },
}

static ACTIVE_CHANNELS: LazyLock<Mutex<HashSet<i64>>> = LazyLock::new(Mutex::default);

/// Whether `channel_id` hosts an active Trivia room (an in-memory hint).
#[must_use]
pub fn trivia_room_channel_active(channel_id: u64) -> bool {
    let Ok(channel) = i64::try_from(channel_id) else {
        return false;
    };
    ACTIVE_CHANNELS
        .lock()
        .is_ok_and(|channels| channels.contains(&channel))
}

pub async fn trivia_room_load_active_v1(pool: &PgPool) -> Result<(), BombError> {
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

/// Answer window of a question in seconds.
const fn window(mode: TriviaRoomMode, difficulty: &str, sudden: bool) -> i64 {
    if sudden {
        return SUDDEN_SECONDS;
    }
    let hard = matches!(difficulty.as_bytes(), b"HARD" | b"EXPERT");
    match (mode, hard) {
        (TriviaRoomMode::CoOp, false) => 45,
        (TriviaRoomMode::CoOp, true) => 60,
        (TriviaRoomMode::Room | TriviaRoomMode::Team, false) => 25,
        (TriviaRoomMode::Room | TriviaRoomMode::Team, true) => 35,
    }
}

pub async fn trivia_room_create_v1(
    pool: &PgPool,
    guild_id: u64,
    channel_id: u64,
    owner: u64,
    (mode, language, difficulty): (TriviaRoomMode, TriviaLanguage, TriviaDifficulty),
    topic: Option<&str>,
) -> Result<Vec<TriviaRoomEvent>, BombError> {
    if topic.is_some_and(|topic| !trivia_topics().iter().any(|known| known == topic)) {
        return Err(BombError::BadStatement("unknown topic"));
    }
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
        "INSERT INTO minigame_trivia_room (match_id, mode, lang, difficulty, rounds, topic) \
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(id)
    .bind(mode.code())
    .bind(language.code())
    .bind(difficulty.code())
    .bind(ROUNDS)
    .bind(topic)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(vec![TriviaRoomEvent::Created { mode }])
}

pub async fn trivia_room_join_v1(
    pool: &PgPool,
    channel_id: u64,
    user: u64,
) -> Result<Vec<TriviaRoomEvent>, BombError> {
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
    Ok(vec![TriviaRoomEvent::Joined { players: count + 1 }])
}

struct Room {
    mode: TriviaRoomMode,
    lang: String,
    difficulty: String,
    topic: Option<String>,
    rounds: i16,
    round: i16,
    sudden: bool,
    item_id: Option<String>,
    used: Vec<String>,
    open: bool,
}

async fn room(tx: &mut Transaction<'_, Postgres>, id: Uuid) -> Result<Room, BombError> {
    let row = sqlx::query(
        "SELECT mode, lang, difficulty, topic, rounds, round, sudden, item_id, used, \
                COALESCE(deadline > clock_timestamp(), FALSE) AS open \
           FROM minigame_trivia_room WHERE match_id = $1",
    )
    .bind(id)
    .fetch_one(&mut **tx)
    .await?;
    Ok(Room {
        mode: TriviaRoomMode::from_code(&row.try_get::<String, _>("mode")?),
        lang: row.try_get("lang")?,
        difficulty: row.try_get("difficulty")?,
        topic: row.try_get("topic")?,
        rounds: row.try_get("rounds")?,
        round: row.try_get("round")?,
        sudden: row.try_get("sudden")?,
        item_id: row.try_get("item_id")?,
        used: row.try_get("used")?,
        open: row.try_get("open")?,
    })
}

fn find_item(id: &str) -> Option<&'static PackItem> {
    trivia_items().iter().find(|item| item.id == id)
}

/// A random unused item of the room's language and difficulty, widening to any difficulty when the
/// tier is used up.
fn pick(
    lang: &str,
    difficulty: &str,
    used: &[String],
    topic: Option<&str>,
) -> Result<&'static PackItem, BombError> {
    let fresh = |item: &&PackItem| {
        item.lang == lang
            && !used.contains(&item.id)
            && !retired(&item.id)
            && in_topic(&item.family, topic)
    };
    let mut pool: Vec<&'static PackItem> = trivia_items()
        .iter()
        .filter(fresh)
        .filter(|item| item.difficulty == difficulty)
        .collect();
    if pool.is_empty() {
        pool = trivia_items().iter().filter(fresh).collect();
    }
    let index = Draw::new().below(pool.len())?;
    pool.get(index).copied().ok_or(BombError::NoPrompt)
}

/// Opens round `round` (sudden death when `sudden`) and returns its question event.
async fn ask(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    current: &Room,
    round: i16,
    sudden: bool,
) -> Result<TriviaRoomEvent, BombError> {
    let item = pick(
        &current.lang,
        &current.difficulty,
        &current.used,
        current.topic.as_deref(),
    )?;
    let seconds = window(current.mode, &current.difficulty, sudden);
    let mut used = current.used.clone();
    used.push(item.id.clone());
    sqlx::query(
        "UPDATE minigame_trivia_room SET round = $2, sudden = $3, item_id = $4, used = $5, \
                deadline = clock_timestamp() + make_interval(secs => $6) WHERE match_id = $1",
    )
    .bind(id)
    .bind(round)
    .bind(sudden)
    .bind(&item.id)
    .bind(&used)
    // A whole number of seconds, exactly representable.
    .bind(f64::from(
        i32::try_from(seconds).map_err(|_| BombError::InvalidStoredState)?,
    ))
    .execute(&mut **tx)
    .await?;
    Ok(TriviaRoomEvent::Question {
        round: if sudden {
            round - current.rounds
        } else {
            round
        },
        rounds: current.rounds,
        sudden,
        prompt: item.prompt.clone(),
        seconds,
    })
}

/// Scores of the room, highest first, then by seat.
async fn scores(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
) -> Result<Vec<(i64, i32)>, BombError> {
    Ok(sqlx::query_as(
        "SELECT p.discord_user_id, COALESCE(s.points, 0) FROM minigame_match_players p \
           LEFT JOIN minigame_trivia_room_scores s \
                  ON s.match_id = p.match_id AND s.player = p.discord_user_id \
          WHERE p.match_id = $1 ORDER BY COALESCE(s.points, 0) DESC, p.seat",
    )
    .bind(id)
    .fetch_all(&mut **tx)
    .await?)
}

/// Team scores, highest first; teams 0 and 1 are stored as players 0 and 1.
async fn team_scores(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
) -> Result<Vec<(i64, i32)>, BombError> {
    Ok(sqlx::query_as(
        "SELECT v.t, COALESCE(s.points, 0) FROM (VALUES (0::BIGINT), (1::BIGINT)) AS v(t) \
           LEFT JOIN minigame_trivia_room_scores s ON s.match_id = $1 AND s.player = v.t \
          ORDER BY COALESCE(s.points, 0) DESC, v.t",
    )
    .bind(id)
    .fetch_all(&mut **tx)
    .await?)
}

/// The standings that decide the match: players, or the two teams in Team-v-Team.
async fn standings(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    mode: TriviaRoomMode,
) -> Result<Vec<(i64, i32)>, BombError> {
    if mode == TriviaRoomMode::Team {
        team_scores(tx, id).await
    } else {
        scores(tx, id).await
    }
}

async fn settle_room(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    current: &Room,
) -> Result<TriviaRoomEvent, BombError> {
    let ranked = standings(tx, id, current.mode).await?;
    let top = ranked.first().map_or(0, |(_, points)| *points);
    let leaders: Vec<i64> = ranked
        .iter()
        .filter(|(_, points)| *points == top)
        .map(|(player, _)| *player)
        .collect();
    let winner = match (current.mode, leaders.as_slice()) {
        (TriviaRoomMode::Room, [only]) => Some(*only),
        _ => None,
    };
    settle(tx, id, "SETTLED", winner).await?;
    Ok(TriviaRoomEvent::Settled {
        mode: current.mode,
        rounds: current.rounds,
        scores: ranked
            .into_iter()
            .map(|(player, points)| {
                // In Team-v-Team the ids 0 and 1 name the teams, not Discord users.
                let id = if current.mode == TriviaRoomMode::Team {
                    u64::try_from(player).map_err(|_| BombError::InvalidStoredState)?
                } else {
                    unsnowflake(player)?
                };
                Ok((id, points))
            })
            .collect::<Result<_, BombError>>()?,
        tied: current.mode != TriviaRoomMode::CoOp && leaders.len() > 1,
    })
}

/// What follows a finished round: the next question, sudden death, or the end of the match.
async fn after_round(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    current: &Room,
    solver: Option<i64>,
) -> Result<TriviaRoomEvent, BombError> {
    if current.sudden {
        let extra = current.round - current.rounds;
        if solver.is_some() || extra >= SUDDEN_ROUNDS {
            return settle_room(tx, id, current).await;
        }
        return ask(tx, id, current, current.round + 1, true).await;
    }
    if current.round < current.rounds {
        return ask(tx, id, current, current.round + 1, false).await;
    }
    if current.mode != TriviaRoomMode::CoOp {
        let ranked = standings(tx, id, current.mode).await?;
        let top = ranked.first().map_or(0, |(_, points)| *points);
        if ranked.iter().filter(|(_, points)| *points == top).count() > 1 {
            return ask(tx, id, current, current.round + 1, true).await;
        }
    }
    settle_room(tx, id, current).await
}

pub async fn trivia_room_start_v1(
    pool: &PgPool,
    channel_id: u64,
    user: u64,
) -> Result<Vec<TriviaRoomEvent>, BombError> {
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
    let players = usize::try_from(players).map_err(|_| BombError::InvalidStoredState)?;
    let current = room(&mut tx, open.id).await?;
    if players < MIN_PLAYERS {
        return Err(BombError::TooFewPlayers);
    }
    if current.mode == TriviaRoomMode::Team {
        if players < 4 {
            return Err(BombError::BadStatement(
                "two teams need at least four players",
            ));
        }
        if players % 2 != 0 {
            return Err(BombError::BadStatement(
                "teams must be equal: an even number of players is needed",
            ));
        }
        sqlx::query(
            "INSERT INTO minigame_trivia_room_teams (match_id, player, team) \
             SELECT match_id, discord_user_id, \
                    ((row_number() OVER (ORDER BY seat, discord_user_id)) - 1) % 2 \
               FROM minigame_match_players WHERE match_id = $1",
        )
        .bind(open.id)
        .execute(&mut *tx)
        .await?;
    }
    let question = ask(&mut tx, open.id, &current, 1, false).await?;
    sqlx::query("UPDATE minigame_matches SET state = 'ACTIVE' WHERE id = $1")
        .bind(open.id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    sync_channel(pool, channel).await?;
    Ok(vec![question])
}

pub async fn trivia_room_leave_v1(
    pool: &PgPool,
    channel_id: u64,
    user: u64,
) -> Result<Vec<TriviaRoomEvent>, BombError> {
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
            vec![TriviaRoomEvent::Cancelled]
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
            vec![TriviaRoomEvent::Left]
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
        let mut events = vec![TriviaRoomEvent::Forfeit {
            player: unsnowflake(user)?,
        }];
        let current = room(&mut tx, open.id).await?;
        let alive: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM minigame_match_players WHERE match_id = $1 AND alive",
        )
        .bind(open.id)
        .fetch_one(&mut *tx)
        .await?;
        let needed = if current.mode == TriviaRoomMode::CoOp {
            1
        } else {
            2
        };
        let empty_team: bool = current.mode == TriviaRoomMode::Team
            && sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM (VALUES (0), (1)) AS v(t) WHERE NOT EXISTS ( \
                    SELECT 1 FROM minigame_trivia_room_teams r \
                      JOIN minigame_match_players p \
                        ON p.match_id = r.match_id AND p.discord_user_id = r.player \
                     WHERE r.match_id = $1 AND r.team = v.t AND p.alive))",
            )
            .bind(open.id)
            .fetch_one(&mut *tx)
            .await?;
        if alive < needed || empty_team {
            events.push(settle_room(&mut tx, open.id, &current).await?);
        }
        events
    };
    tx.commit().await?;
    sync_channel(pool, channel).await?;
    Ok(events)
}

/// A plain channel message in an active room; `Vec::new()` means it was only chat.
pub async fn trivia_room_answer_v1(
    pool: &PgPool,
    channel_id: u64,
    user: u64,
    message_id: u64,
    text: &str,
) -> Result<Vec<TriviaRoomEvent>, BombError> {
    let (channel, user, message) = (
        snowflake(channel_id)?,
        snowflake(user)?,
        snowflake(message_id)?,
    );
    let mut tx = pool.begin().await?;
    let Some((open, last_message)) = lock_match(&mut tx, channel, "ACTIVE", GAME).await? else {
        return Ok(Vec::new());
    };
    if message <= last_message {
        return Ok(Vec::new());
    }
    let current = room(&mut tx, open.id).await?;
    let Some(item) = current.item_id.as_deref().and_then(find_item) else {
        return Ok(Vec::new());
    };
    if !current.open {
        return Ok(Vec::new());
    }
    if current.mode != TriviaRoomMode::Team && !item.accepts(text) {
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
        // Every round uses one item, so the rest of the used ones were voided.
        let voided = current
            .used
            .len()
            .saturating_sub(usize::try_from(current.round).unwrap_or(0));
        if current.mode == TriviaRoomMode::CoOp || voided >= MAX_VOIDED || !item.accepts(text) {
            return Ok(Vec::new());
        }
        sqlx::query("UPDATE minigame_matches SET last_message_id = $2 WHERE id = $1")
            .bind(open.id)
            .bind(message)
            .execute(&mut *tx)
            .await?;
        // The tries belong to the question, not to the round.
        sqlx::query("DELETE FROM minigame_trivia_room_attempts WHERE match_id = $1 AND round = $2")
            .bind(open.id)
            .bind(current.round)
            .execute(&mut *tx)
            .await?;
        let events = vec![
            TriviaRoomEvent::QuestionVoided {
                player: unsnowflake(user)?,
                answer: item.answer.clone(),
            },
            ask(&mut tx, open.id, &current, current.round, current.sudden).await?,
        ];
        tx.commit().await?;
        return Ok(events);
    }
    let mut scorer = user;
    if current.mode == TriviaRoomMode::Team {
        let Some(team) = sqlx::query_scalar::<_, i16>(
            "SELECT team FROM minigame_trivia_room_teams WHERE match_id = $1 AND player = $2",
        )
        .bind(open.id)
        .bind(user)
        .fetch_optional(&mut *tx)
        .await?
        else {
            return Ok(Vec::new());
        };
        scorer = i64::from(team);
        // Only answer-shaped messages use up one of the three submissions for this question.
        if !answer_shaped(text) {
            return Ok(Vec::new());
        }
        let used: i16 = sqlx::query_scalar(
            "INSERT INTO minigame_trivia_room_attempts (match_id, round, player, submissions) \
             VALUES ($1, $2, $3, 1) \
             ON CONFLICT (match_id, round, player) DO UPDATE \
                SET submissions = minigame_trivia_room_attempts.submissions + 1 \
             RETURNING submissions",
        )
        .bind(open.id)
        .bind(current.round)
        .bind(user)
        .fetch_one(&mut *tx)
        .await?;
        if used > MAX_SUBMISSIONS {
            return Ok(Vec::new());
        }
        if !item.accepts(text) {
            // The attempt counts even though it was wrong.
            tx.commit().await?;
            return Ok(Vec::new());
        }
    }
    if current.sudden && current.mode != TriviaRoomMode::Team {
        // Sudden death is between the players tied at the top only.
        let ranked = scores(&mut tx, open.id).await?;
        let top = ranked.first().map_or(0, |(_, points)| *points);
        let mine = ranked
            .iter()
            .find(|(player, _)| *player == user)
            .map_or(0, |(_, points)| *points);
        if mine < top {
            return Ok(Vec::new());
        }
    }
    sqlx::query("UPDATE minigame_matches SET last_message_id = $2 WHERE id = $1")
        .bind(open.id)
        .bind(message)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO minigame_trivia_room_scores (match_id, player, points) VALUES ($1, $2, 1) \
         ON CONFLICT (match_id, player) DO UPDATE SET points = minigame_trivia_room_scores.points + 1",
    )
    .bind(open.id)
    .bind(scorer)
    .execute(&mut *tx)
    .await?;
    let mut events = vec![TriviaRoomEvent::RoundSolved {
        player: unsnowflake(user)?,
        answer: item.answer.clone(),
    }];
    events.push(after_round(&mut tx, open.id, &current, Some(user)).await?);
    tx.commit().await?;
    sync_channel(pool, channel).await?;
    Ok(events)
}

/// Closes rounds past their deadline and expires stale lobbies.
pub async fn trivia_room_sweep_v1(pool: &PgPool) -> Result<Vec<(u64, TriviaRoomEvent)>, BombError> {
    let mut posts = Vec::new();
    let due: Vec<i64> = sqlx::query_scalar(
        "SELECT m.channel_id FROM minigame_matches m \
           JOIN minigame_trivia_room t ON t.match_id = m.id \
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
        posts.push((
            channel_id,
            TriviaRoomEvent::RoundTimedOut {
                answer: item.answer.clone(),
            },
        ));
        posts.push((
            channel_id,
            after_round(&mut tx, open.id, &current, None).await?,
        ));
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
        posts.push((unsnowflake(channel)?, TriviaRoomEvent::LobbyExpired));
    }
    Ok(posts)
}

#[cfg(test)]
mod tests {
    use super::{TriviaRoomMode, answer_shaped, pick, window};

    #[test]
    fn only_short_single_line_messages_count_as_answer_submissions() {
        assert!(answer_shaped("Ankara"));
        assert!(answer_shaped("  New Delhi "));
        assert!(!answer_shaped(""));
        assert!(!answer_shaped("one two three four five six"));
        assert!(!answer_shaped("line one\nline two"));
        assert!(!answer_shaped(&"x".repeat(61)));
    }

    #[test]
    fn windows_follow_the_frozen_deadlines() {
        let co = TriviaRoomMode::CoOp;
        let room = TriviaRoomMode::Room;
        assert_eq!(
            ["EASY", "NORMAL", "HARD", "EXPERT"].map(|d| window(co, d, false)),
            [45, 45, 60, 60]
        );
        assert_eq!(
            ["EASY", "NORMAL", "HARD", "EXPERT"].map(|d| window(room, d, false)),
            [25, 25, 35, 35]
        );
        assert_eq!(window(room, "EASY", true), 30);
    }

    #[test]
    fn the_picker_respects_language_and_never_repeats_inside_a_match() {
        let mut used = Vec::new();
        for _ in 0..10 {
            let item = pick("vi", "EASY", &used, None).unwrap();
            assert_eq!(item.lang, "vi");
            assert!(!used.contains(&item.id));
            used.push(item.id.clone());
        }
    }
}
