//! Typing Relay (Spec §93.14 Co-op): one prompt is split into balanced contiguous segments, one per
//! player, and every member must type their own segment before the class deadline.
//!
//! PROPOSED: 2-8 players, all segments are live at once (the spec fixes ownership and that every
//! member must contribute, not an order); a member leaving or the deadline passing fails the
//! relay. The relay's time is when the last segment lands. Same prompt engine and copy-poison as
//! Typing Race. NON_MONETARY; the lobby lives in the channel, not a Thread.

use std::collections::HashSet;
use std::sync::{LazyLock, Mutex};

use graphite_core::{DomainRng, OperationId, RootSeed};
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use crate::bomb_party::{
    BombError, claim_lease, constraint_of, lock_match, settle, snowflake, unsnowflake,
};
use crate::typing_race::{
    TypingClass, TypingLanguage, generate_prompt, matches_canonical, poisoned,
};
use crate::wordchain::ChainLanguage;

const GAME: &str = "TYPING_RELAY";
const MAX_PLAYERS: usize = 8;
const MIN_PLAYERS: usize = 2;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RelayEvent {
    Created,
    Joined {
        players: usize,
    },
    Left,
    Cancelled,
    LobbyExpired,
    Started {
        segments: Vec<(u64, String)>,
        seconds: i32,
    },
    SegmentDone {
        player: u64,
        remaining: usize,
    },
    Won {
        millis: i64,
    },
    Failed {
        missing: Vec<u64>,
    },
}

static ACTIVE_CHANNELS: LazyLock<Mutex<HashSet<i64>>> = LazyLock::new(Mutex::default);

/// Whether `channel_id` hosts an active Typing Relay (an in-memory hint).
#[must_use]
pub fn relay_channel_active(channel_id: u64) -> bool {
    let Ok(channel) = i64::try_from(channel_id) else {
        return false;
    };
    ACTIVE_CHANNELS
        .lock()
        .is_ok_and(|channels| channels.contains(&channel))
}

pub async fn relay_load_active_v1(pool: &PgPool) -> Result<(), BombError> {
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

/// Splits `text` into `parts` balanced contiguous word segments; `None` if it has too few words.
fn split_segments(text: &str, parts: usize) -> Option<Vec<String>> {
    let words: Vec<&str> = text.split(' ').collect();
    if parts == 0 || words.len() < parts {
        return None;
    }
    let total = text.chars().count();
    let mut segments = Vec::with_capacity(parts);
    let (mut next, mut used) = (0_usize, 0_usize);
    for part in 0..parts {
        let remaining_parts = parts - part;
        if remaining_parts == 1 {
            segments.push(words[next..].join(" "));
            break;
        }
        let target = total * (part + 1) / parts;
        let mut current = String::new();
        while words.len() - next > remaining_parts - 1 {
            if !current.is_empty() {
                current.push(' ');
                used += 1;
            }
            current.push_str(words[next]);
            used += words[next].chars().count();
            next += 1;
            if used >= target {
                break;
            }
        }
        segments.push(current);
    }
    (segments.len() == parts && segments.iter().all(|segment| !segment.is_empty()))
        .then_some(segments)
}

pub async fn relay_create_v1(
    pool: &PgPool,
    guild_id: u64,
    channel_id: u64,
    owner: u64,
    language: ChainLanguage,
    class: TypingClass,
) -> Result<Vec<RelayEvent>, BombError> {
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
    Ok(vec![RelayEvent::Created])
}

pub async fn relay_join_v1(
    pool: &PgPool,
    channel_id: u64,
    user: u64,
) -> Result<Vec<RelayEvent>, BombError> {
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
    Ok(vec![RelayEvent::Joined { players: count + 1 }])
}

pub async fn relay_start_v1(
    pool: &PgPool,
    channel_id: u64,
    user: u64,
) -> Result<Vec<RelayEvent>, BombError> {
    let (channel, user) = (snowflake(channel_id)?, snowflake(user)?);
    let mut tx = pool.begin().await?;
    let (open, _) = lock_match(&mut tx, channel, "LOBBY", GAME)
        .await?
        .ok_or(BombError::NoLobby)?;
    if open.owner != user {
        return Err(BombError::NotOwner);
    }
    crate::minigame_room::require_ready(&mut tx, open.id).await?;
    let players: Vec<(i64, i32)> = sqlx::query_as(
        "SELECT discord_user_id, seat FROM minigame_match_players \
          WHERE match_id = $1 ORDER BY seat",
    )
    .bind(open.id)
    .fetch_all(&mut *tx)
    .await?;
    if players.len() < MIN_PLAYERS {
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
        "minigame.typing_relay.v1",
    );
    // Short prompts can have fewer words than players; retry a few times before giving up.
    let segments = (0..16)
        .find_map(|_| {
            let text = generate_prompt(&mut rng, language, min, max)?;
            split_segments(&text, players.len())
        })
        .ok_or(BombError::NoPrompt)?;
    sqlx::query(
        "INSERT INTO minigame_relay_state (match_id, started_at, deadline) \
         VALUES ($1, clock_timestamp(), clock_timestamp() + $2 * interval '1 second')",
    )
    .bind(open.id)
    .bind(seconds)
    .execute(&mut *tx)
    .await?;
    let mut shown = Vec::with_capacity(players.len());
    for ((player, seat), segment) in players.iter().zip(&segments) {
        sqlx::query(
            "INSERT INTO minigame_relay_segments (match_id, seat, discord_user_id, canonical) \
             VALUES ($1, $2, $3, $4)",
        )
        .bind(open.id)
        .bind(seat)
        .bind(player)
        .bind(segment)
        .execute(&mut *tx)
        .await?;
        shown.push((unsnowflake(*player)?, poisoned(segment)));
    }
    sqlx::query("UPDATE minigame_matches SET state = 'ACTIVE' WHERE id = $1")
        .bind(open.id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    sync_channel(pool, channel).await?;
    Ok(vec![RelayEvent::Started {
        segments: shown,
        seconds,
    }])
}

async fn missing(tx: &mut Transaction<'_, Postgres>, id: Uuid) -> Result<Vec<u64>, BombError> {
    let rows: Vec<i64> = sqlx::query_scalar(
        "SELECT discord_user_id FROM minigame_relay_segments \
          WHERE match_id = $1 AND done_ms IS NULL ORDER BY seat",
    )
    .bind(id)
    .fetch_all(&mut **tx)
    .await?;
    rows.into_iter().map(unsnowflake).collect::<Result<_, _>>()
}

async fn fail(tx: &mut Transaction<'_, Postgres>, id: Uuid) -> Result<RelayEvent, BombError> {
    let missing = missing(tx, id).await?;
    settle(tx, id, "SETTLED", None).await?;
    Ok(RelayEvent::Failed { missing })
}

pub async fn relay_leave_v1(
    pool: &PgPool,
    channel_id: u64,
    user: u64,
) -> Result<Vec<RelayEvent>, BombError> {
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
    let events = if lobby && open.owner == user {
        settle(&mut tx, open.id, "CANCELLED", None).await?;
        vec![RelayEvent::Cancelled]
    } else if lobby {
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
        vec![RelayEvent::Left]
    } else {
        // Every member must contribute, so a leaver fails the relay.
        let owned_unfinished: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM minigame_relay_segments \
              WHERE match_id = $1 AND discord_user_id = $2 AND done_ms IS NULL)",
        )
        .bind(open.id)
        .bind(user)
        .fetch_one(&mut *tx)
        .await?;
        let event = if owned_unfinished {
            fail(&mut tx, open.id).await?
        } else {
            RelayEvent::Left
        };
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
        vec![event]
    };
    tx.commit().await?;
    sync_channel(pool, channel).await?;
    Ok(events)
}

/// A channel message in an active relay; `Vec::new()` means it was only chat.
pub async fn relay_submit_v1(
    pool: &PgPool,
    channel_id: u64,
    user: u64,
    message_id: u64,
    text: &str,
) -> Result<Vec<RelayEvent>, BombError> {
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
    let segment: Option<(i32, String)> = sqlx::query_as(
        "SELECT seat, canonical FROM minigame_relay_segments \
          WHERE match_id = $1 AND discord_user_id = $2 AND done_ms IS NULL",
    )
    .bind(open.id)
    .bind(user)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((seat, canonical)) = segment else {
        return Ok(Vec::new());
    };
    let (open_now, elapsed): (bool, i64) = sqlx::query_as(
        "SELECT deadline > clock_timestamp(), \
                FLOOR(EXTRACT(EPOCH FROM (clock_timestamp() - started_at)) * 1000)::BIGINT \
           FROM minigame_relay_state WHERE match_id = $1",
    )
    .bind(open.id)
    .fetch_one(&mut *tx)
    .await?;
    if !open_now || !matches_canonical(&canonical, text) {
        return Ok(Vec::new());
    }
    sqlx::query(
        "UPDATE minigame_relay_segments SET done_ms = $3 WHERE match_id = $1 AND seat = $2",
    )
    .bind(open.id)
    .bind(seat)
    .bind(elapsed)
    .execute(&mut *tx)
    .await?;
    sqlx::query("UPDATE minigame_matches SET last_message_id = $2 WHERE id = $1")
        .bind(open.id)
        .bind(message)
        .execute(&mut *tx)
        .await?;
    let remaining = missing(&mut tx, open.id).await?;
    let mut events = vec![RelayEvent::SegmentDone {
        player: unsnowflake(user)?,
        remaining: remaining.len(),
    }];
    if remaining.is_empty() {
        let millis: i64 = sqlx::query_scalar(
            "SELECT max(done_ms) FROM minigame_relay_segments WHERE match_id = $1",
        )
        .bind(open.id)
        .fetch_one(&mut *tx)
        .await?;
        settle(&mut tx, open.id, "SETTLED", None).await?;
        events.push(RelayEvent::Won { millis });
    }
    tx.commit().await?;
    sync_channel(pool, channel).await?;
    Ok(events)
}

/// Fails relays past their deadline and expires stale lobbies.
pub async fn relay_sweep_v1(pool: &PgPool) -> Result<Vec<(u64, RelayEvent)>, BombError> {
    let mut posts = Vec::new();
    let due: Vec<i64> = sqlx::query_scalar(
        "SELECT m.channel_id FROM minigame_matches m \
           JOIN minigame_relay_state r ON r.match_id = m.id \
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
        let event = fail(&mut tx, open.id).await?;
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
        posts.push((unsnowflake(channel)?, RelayEvent::LobbyExpired));
    }
    Ok(posts)
}

#[cfg(test)]
mod tests {
    use super::split_segments;

    #[test]
    fn segments_are_balanced_contiguous_and_cover_the_prompt() {
        let text = "the quick brown fox jumps over the lazy dog again and again";
        for parts in 2..=8 {
            let segments = split_segments(text, parts).expect("enough words");
            assert_eq!(segments.len(), parts);
            assert!(segments.iter().all(|segment| !segment.is_empty()));
            assert_eq!(segments.join(" "), text);
        }
        assert!(split_segments("one two", 3).is_none());
    }
}
