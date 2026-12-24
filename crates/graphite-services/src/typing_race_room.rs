//! Typing Race Room (Spec §93.14): everyone races on the same prompt in a channel.
//!
//! PROPOSED: 2-8 players; the clock starts when the prompt is posted and a finisher is recorded in
//! the order their message commits (server receive/commit order is authoritative). Players type
//! the prompt as a normal channel message; wrong tries are plain chat. The match settles when every
//! remaining player finished or the class deadline passes. NON_MONETARY: no Money, EXP or ledger
//! rows. Typing Relay (co-op) is not implemented. Same prompt rules as Solo (generated, zero-width
//! copy-poison, exact NFC match); the lobby is in the channel, not a Thread.

use std::collections::HashSet;
use std::sync::{LazyLock, Mutex};

use graphite_core::{DomainRng, OperationId, RootSeed};
use sqlx::{PgPool, Row};
use uuid::Uuid;

use crate::bomb_party::{
    BombError, claim_lease, constraint_of, lock_match, settle, snowflake, unsnowflake,
};
use crate::typing_race::{
    TypingClass, TypingLanguage, generate_prompt, matches_canonical, poisoned,
};
use crate::wordchain::ChainLanguage;

const GAME: &str = "TYPING_RACE";
const MAX_PLAYERS: usize = 8;
const MIN_PLAYERS: usize = 2;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RaceEvent {
    Created,
    Joined {
        players: usize,
    },
    Left,
    Cancelled,
    LobbyExpired,
    Started {
        prompt: String,
        seconds: i32,
    },
    Finished {
        player: u64,
        millis: i64,
        place: usize,
    },
    Forfeit {
        player: u64,
    },
    Settled {
        ranking: Vec<(u64, i64)>,
        unfinished: Vec<u64>,
    },
}

static ACTIVE_CHANNELS: LazyLock<Mutex<HashSet<i64>>> = LazyLock::new(Mutex::default);

/// Whether `channel_id` currently hosts an active Typing Race (an in-memory hint).
#[must_use]
pub fn race_channel_active(channel_id: u64) -> bool {
    let Ok(channel) = i64::try_from(channel_id) else {
        return false;
    };
    ACTIVE_CHANNELS
        .lock()
        .is_ok_and(|channels| channels.contains(&channel))
}

/// Fills the in-memory hint from the database; call once at startup.
pub async fn race_load_active_v1(pool: &PgPool) -> Result<(), BombError> {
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
        "SELECT EXISTS(SELECT 1 FROM minigame_matches \
          WHERE channel_id = $1 AND state = 'ACTIVE' AND game = $2)",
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

pub async fn race_create_v1(
    pool: &PgPool,
    guild_id: u64,
    channel_id: u64,
    owner: u64,
    language: ChainLanguage,
    class: TypingClass,
) -> Result<Vec<RaceEvent>, BombError> {
    let (guild, channel, owner) = (
        snowflake(guild_id)?,
        snowflake(channel_id)?,
        snowflake(owner)?,
    );
    let id = OperationId::new().as_uuid();
    let mut tx = pool.begin().await?;
    sqlx::query(
        "INSERT INTO minigame_matches (id, game, guild_id, channel_id, language, owner_discord, \
                state, lobby_expires_at, race_class) \
         VALUES ($1, $2, $3, $4, $5, $6, 'LOBBY', clock_timestamp() + interval '10 minutes', $7)",
    )
    .bind(id)
    .bind(GAME)
    .bind(guild)
    .bind(channel)
    .bind(language.code())
    .bind(owner)
    .bind(class.code())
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
    Ok(vec![RaceEvent::Created])
}

pub async fn race_join_v1(
    pool: &PgPool,
    channel_id: u64,
    user: u64,
) -> Result<Vec<RaceEvent>, BombError> {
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
    Ok(vec![RaceEvent::Joined { players: count + 1 }])
}

pub async fn race_start_v1(
    pool: &PgPool,
    channel_id: u64,
    user: u64,
) -> Result<Vec<RaceEvent>, BombError> {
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
    let class_code: i16 =
        sqlx::query_scalar("SELECT race_class FROM minigame_matches WHERE id = $1")
            .bind(open.id)
            .fetch_one(&mut *tx)
            .await?;
    let class = TypingClass::from_code(class_code).ok_or(BombError::InvalidStoredState)?;
    let (min, max, seconds, _) = class.profile();
    let language = match open.language {
        ChainLanguage::English => TypingLanguage::English,
        ChainLanguage::Vietnamese => TypingLanguage::Vietnamese,
    };
    let mut rng = DomainRng::derive(
        RootSeed::generate(),
        OperationId::new(),
        "minigame.typing_race.v1",
    );
    let text = generate_prompt(&mut rng, language, min, max).ok_or(BombError::NoPrompt)?;
    sqlx::query(
        "INSERT INTO minigame_race_state (match_id, canonical, started_at, deadline) \
         VALUES ($1, $2, clock_timestamp(), clock_timestamp() + $3 * interval '1 second')",
    )
    .bind(open.id)
    .bind(&text)
    .bind(seconds)
    .execute(&mut *tx)
    .await?;
    sqlx::query("UPDATE minigame_matches SET state = 'ACTIVE' WHERE id = $1")
        .bind(open.id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    sync_channel(pool, channel).await?;
    Ok(vec![RaceEvent::Started {
        prompt: poisoned(&text),
        seconds,
    }])
}

async fn settle_race(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    id: Uuid,
) -> Result<RaceEvent, BombError> {
    let ranking: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT discord_user_id, finish_ms FROM minigame_race_finishes WHERE match_id = $1 \
          ORDER BY finish_ms, discord_user_id",
    )
    .bind(id)
    .fetch_all(&mut **tx)
    .await?;
    let unfinished: Vec<i64> = sqlx::query_scalar(
        "SELECT discord_user_id FROM minigame_match_players p WHERE p.match_id = $1 AND p.alive \
            AND NOT EXISTS (SELECT 1 FROM minigame_race_finishes f \
                             WHERE f.match_id = p.match_id AND f.discord_user_id = p.discord_user_id) \
          ORDER BY seat",
    )
    .bind(id)
    .fetch_all(&mut **tx)
    .await?;
    settle(tx, id, "SETTLED", ranking.first().map(|(user, _)| *user)).await?;
    Ok(RaceEvent::Settled {
        ranking: ranking
            .into_iter()
            .map(|(user, millis)| Ok((unsnowflake(user)?, millis)))
            .collect::<Result<_, BombError>>()?,
        unfinished: unfinished
            .into_iter()
            .map(unsnowflake)
            .collect::<Result<_, _>>()?,
    })
}

/// Whether every still-alive player has finished.
async fn all_finished(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    id: Uuid,
) -> Result<bool, BombError> {
    Ok(sqlx::query_scalar(
        "SELECT NOT EXISTS (SELECT 1 FROM minigame_match_players p \
          WHERE p.match_id = $1 AND p.alive AND NOT EXISTS ( \
                SELECT 1 FROM minigame_race_finishes f \
                 WHERE f.match_id = p.match_id AND f.discord_user_id = p.discord_user_id))",
    )
    .bind(id)
    .fetch_one(&mut **tx)
    .await?)
}

pub async fn race_leave_v1(
    pool: &PgPool,
    channel_id: u64,
    user: u64,
) -> Result<Vec<RaceEvent>, BombError> {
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
            vec![RaceEvent::Cancelled]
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
            vec![RaceEvent::Left]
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
        let mut events = vec![RaceEvent::Forfeit {
            player: unsnowflake(user)?,
        }];
        if all_finished(&mut tx, open.id).await? {
            events.push(settle_race(&mut tx, open.id).await?);
        }
        events
    };
    tx.commit().await?;
    sync_channel(pool, channel).await?;
    Ok(events)
}

/// A channel message in an active race; `Vec::new()` means it was only chat.
pub async fn race_submit_v1(
    pool: &PgPool,
    channel_id: u64,
    user: u64,
    message_id: u64,
    text: &str,
) -> Result<Vec<RaceEvent>, BombError> {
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
    let row = sqlx::query(
        "SELECT canonical, deadline > clock_timestamp() AS open, \
                FLOOR(EXTRACT(EPOCH FROM (clock_timestamp() - started_at)) * 1000)::BIGINT AS elapsed \
           FROM minigame_race_state WHERE match_id = $1",
    )
    .bind(open.id)
    .fetch_one(&mut *tx)
    .await?;
    let canonical: String = row.try_get("canonical")?;
    if !row.try_get::<bool, _>("open")? || !matches_canonical(&canonical, text) {
        return Ok(Vec::new());
    }
    let racing: Option<i32> = sqlx::query_scalar(
        "SELECT seat FROM minigame_match_players p WHERE p.match_id = $1 \
            AND p.discord_user_id = $2 AND p.alive \
            AND NOT EXISTS (SELECT 1 FROM minigame_race_finishes f \
                             WHERE f.match_id = p.match_id AND f.discord_user_id = p.discord_user_id)",
    )
    .bind(open.id)
    .bind(user)
    .fetch_optional(&mut *tx)
    .await?;
    if racing.is_none() {
        return Ok(Vec::new());
    }
    let millis: i64 = row.try_get("elapsed")?;
    sqlx::query(
        "INSERT INTO minigame_race_finishes (match_id, discord_user_id, finish_ms) VALUES ($1, $2, $3)",
    )
    .bind(open.id)
    .bind(user)
    .bind(millis)
    .execute(&mut *tx)
    .await?;
    sqlx::query("UPDATE minigame_matches SET last_message_id = $2 WHERE id = $1")
        .bind(open.id)
        .bind(message)
        .execute(&mut *tx)
        .await?;
    let place: i64 =
        sqlx::query_scalar("SELECT count(*) FROM minigame_race_finishes WHERE match_id = $1")
            .bind(open.id)
            .fetch_one(&mut *tx)
            .await?;
    let mut events = vec![RaceEvent::Finished {
        player: unsnowflake(user)?,
        millis,
        place: usize::try_from(place).map_err(|_| BombError::InvalidStoredState)?,
    }];
    if all_finished(&mut tx, open.id).await? {
        events.push(settle_race(&mut tx, open.id).await?);
    }
    tx.commit().await?;
    sync_channel(pool, channel).await?;
    Ok(events)
}

/// Ends races past their deadline and expires stale lobbies; returns `(channel, event)` pairs.
pub async fn race_sweep_v1(pool: &PgPool) -> Result<Vec<(u64, RaceEvent)>, BombError> {
    let mut posts = Vec::new();
    let due: Vec<i64> = sqlx::query_scalar(
        "SELECT m.channel_id FROM minigame_matches m \
           JOIN minigame_race_state r ON r.match_id = m.id \
          WHERE m.state = 'ACTIVE' AND m.game = $1 AND r.deadline <= clock_timestamp()",
    )
    .bind(GAME)
    .fetch_all(pool)
    .await?;
    for channel in due {
        let mut tx = pool.begin().await?;
        let Some((open, _)) = lock_match(&mut tx, channel, "ACTIVE", GAME).await? else {
            continue;
        };
        let event = settle_race(&mut tx, open.id).await?;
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
        posts.push((unsnowflake(channel)?, RaceEvent::LobbyExpired));
    }
    Ok(posts)
}
