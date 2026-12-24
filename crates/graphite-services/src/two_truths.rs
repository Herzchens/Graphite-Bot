//! Two Truths and a Lie (Spec §93.18) on the shared match container.
//!
//! PROPOSED: 3-12 players; seats are shuffled once and every player authors once in seat order.
//! Author 90 s and vote 45 s unless the owner chose other deadlines; reveal 10 s. Author and
//! voter inputs are private (slash command only); the three statements are posted publicly when
//! voting opens, after Graphite shuffles their order. UGC is limited to 1-180 characters after
//! normalization and may not contain mentions or links; there is no report flow yet because
//! operators are not defined. NON_MONETARY: no Money, EXP or ledger rows.

use std::collections::HashSet;

use sqlx::{PgPool, Postgres, Row, Transaction};
use unicode_normalization::UnicodeNormalization;
use uuid::Uuid;

use crate::bomb_party::{
    BombError, Draw, alive_seats, claim_lease, constraint_of, lock_match, settle, snowflake,
    unsnowflake,
};
use crate::content_retirement::{retired, statement_id};

const GAME: &str = "TWO_TRUTHS";
const MAX_PLAYERS: usize = 12;
const MIN_PLAYERS: usize = 3;
const MAX_STATEMENT_CHARS: usize = 180;
const SUBMIT_SECONDS: i32 = 90;
const VOTE_SECONDS: i32 = 45;
const REVEAL_SECONDS: i32 = 10;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TruthsEvent {
    Created,
    Joined {
        players: usize,
    },
    Left,
    Cancelled,
    LobbyExpired,
    Started {
        order: Vec<u64>,
        author: u64,
    },
    NextAuthor {
        author: u64,
    },
    AuthorSkipped {
        author: u64,
    },
    Voting {
        author: u64,
        statements: Vec<String>,
    },
    Revealed {
        author: u64,
        statements: Vec<String>,
        lie: usize,
        fooled: usize,
        correct: usize,
        no_vote: usize,
    },
    Forfeit {
        player: u64,
    },
    Finished {
        ranking: Vec<(u64, i32)>,
    },
}

/// Events of one action and the channel that must show them.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TruthsOutcome {
    pub channel: u64,
    pub events: Vec<TruthsEvent>,
}

fn clean_statement(raw: &str) -> Result<String, BombError> {
    let text = raw.nfc().collect::<String>();
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let lower = text.to_lowercase();
    if text.is_empty() || text.chars().count() > MAX_STATEMENT_CHARS {
        return Err(BombError::BadStatement(
            "each statement must be 1-180 characters",
        ));
    }
    if text.contains('@')
        || ["http://", "https://", "discord.gg", "www."]
            .iter()
            .any(|bad| lower.contains(bad))
    {
        return Err(BombError::BadStatement(
            "statements cannot contain mentions or links",
        ));
    }
    Ok(text)
}

pub async fn truths_create_v1(
    pool: &PgPool,
    guild_id: u64,
    channel_id: u64,
    owner: u64,
    author_seconds: Option<i32>,
    vote_seconds: Option<i32>,
) -> Result<TruthsOutcome, BombError> {
    let author_seconds = author_seconds.unwrap_or(SUBMIT_SECONDS);
    let vote_seconds = vote_seconds.unwrap_or(VOTE_SECONDS);
    if !(30..=180).contains(&author_seconds) || !(15..=90).contains(&vote_seconds) {
        return Err(BombError::BadStatement(
            "authors get 30-180 seconds and votes 15-90 seconds",
        ));
    }
    let (guild, channel, owner) = (
        snowflake(guild_id)?,
        snowflake(channel_id)?,
        snowflake(owner)?,
    );
    let id = graphite_core::OperationId::new().as_uuid();
    let mut tx = pool.begin().await?;
    sqlx::query(
        "INSERT INTO minigame_matches (id, game, guild_id, channel_id, language, owner_discord, \
                state, lobby_expires_at, author_seconds, vote_seconds) \
         VALUES ($1, $2, $3, $4, 'EN', $5, 'LOBBY', clock_timestamp() + interval '10 minutes', \
                 $6, $7)",
    )
    .bind(id)
    .bind(GAME)
    .bind(guild)
    .bind(channel)
    .bind(owner)
    .bind(author_seconds)
    .bind(vote_seconds)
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
    Ok(TruthsOutcome {
        channel: channel_id,
        events: vec![TruthsEvent::Created],
    })
}

pub async fn truths_join_v1(
    pool: &PgPool,
    channel_id: u64,
    user: u64,
) -> Result<TruthsOutcome, BombError> {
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
    Ok(TruthsOutcome {
        channel: channel_id,
        events: vec![TruthsEvent::Joined { players: count + 1 }],
    })
}

pub async fn truths_start_v1(
    pool: &PgPool,
    channel_id: u64,
    user: u64,
) -> Result<TruthsOutcome, BombError> {
    let (channel, user) = (snowflake(channel_id)?, snowflake(user)?);
    let mut tx = pool.begin().await?;
    let (open, _) = lock_match(&mut tx, channel, "LOBBY", GAME)
        .await?
        .ok_or(BombError::NoLobby)?;
    if open.owner != user {
        return Err(BombError::NotOwner);
    }
    crate::minigame_room::require_ready(&mut tx, open.id).await?;
    let mut players: Vec<i64> = sqlx::query_scalar(
        "SELECT discord_user_id FROM minigame_match_players WHERE match_id = $1 \
          ORDER BY discord_user_id",
    )
    .bind(open.id)
    .fetch_all(&mut *tx)
    .await?;
    if players.len() < MIN_PLAYERS {
        return Err(BombError::TooFewPlayers);
    }
    let mut draw = Draw::new();
    for index in (1..players.len()).rev() {
        let other = draw.below(index + 1)?;
        players.swap(index, other);
    }
    for (seat, player) in players.iter().enumerate() {
        sqlx::query(
            "UPDATE minigame_match_players SET seat = $3, points = 0, alive = TRUE \
              WHERE match_id = $1 AND discord_user_id = $2",
        )
        .bind(open.id)
        .bind(player)
        .bind(i32::try_from(seat).map_err(|_| BombError::InvalidStoredState)?)
        .execute(&mut *tx)
        .await?;
    }
    sqlx::query(
        "INSERT INTO minigame_truths_state (match_id, author_seat, phase, phase_deadline) \
         VALUES ($1, 0, 'SUBMIT', clock_timestamp() + interval '1 second' * \
                 (SELECT COALESCE(author_seconds, $2) FROM minigame_matches WHERE id = $1))",
    )
    .bind(open.id)
    .bind(SUBMIT_SECONDS)
    .execute(&mut *tx)
    .await?;
    sqlx::query("UPDATE minigame_matches SET state = 'ACTIVE' WHERE id = $1")
        .bind(open.id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let order = players
        .iter()
        .map(|player| unsnowflake(*player))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(TruthsOutcome {
        channel: channel_id,
        events: vec![TruthsEvent::Started {
            author: order[0],
            order,
        }],
    })
}

async fn ranking(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
) -> Result<Vec<(i64, i32)>, BombError> {
    Ok(sqlx::query_as(
        "SELECT discord_user_id, points FROM minigame_match_players WHERE match_id = $1 \
          ORDER BY points DESC, seat",
    )
    .bind(id)
    .fetch_all(&mut **tx)
    .await?)
}

async fn finish(tx: &mut Transaction<'_, Postgres>, id: Uuid) -> Result<TruthsEvent, BombError> {
    let ranking = ranking(tx, id).await?;
    settle(tx, id, "SETTLED", ranking.first().map(|(user, _)| *user)).await?;
    Ok(TruthsEvent::Finished {
        ranking: ranking
            .into_iter()
            .map(|(user, points)| Ok((unsnowflake(user)?, points)))
            .collect::<Result<_, BombError>>()?,
    })
}

/// Moves to the next alive author, or finishes the match after the last one.
async fn advance(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    current_seat: i32,
) -> Result<TruthsEvent, BombError> {
    let alive = alive_seats(tx, id).await?;
    let Some((seat, author)) = alive.iter().find(|(seat, _)| *seat > current_seat).copied() else {
        return finish(tx, id).await;
    };
    sqlx::query(
        "UPDATE minigame_truths_state SET author_seat = $2, phase = 'SUBMIT', \
                phase_deadline = clock_timestamp() + interval '1 second' * \
                    (SELECT COALESCE(author_seconds, $3) FROM minigame_matches WHERE id = $1), \
                statements = '{}', lie_index = NULL WHERE match_id = $1",
    )
    .bind(id)
    .bind(seat)
    .bind(SUBMIT_SECONDS)
    .execute(&mut **tx)
    .await?;
    Ok(TruthsEvent::NextAuthor {
        author: unsnowflake(author)?,
    })
}

pub async fn truths_leave_v1(
    pool: &PgPool,
    channel_id: u64,
    user: u64,
) -> Result<TruthsOutcome, BombError> {
    let (channel, user) = (snowflake(channel_id)?, snowflake(user)?);
    let mut tx = pool.begin().await?;
    let mut found = lock_match(&mut tx, channel, "LOBBY", GAME).await?;
    let lobby = found.is_some();
    if found.is_none() {
        found = lock_match(&mut tx, channel, "ACTIVE", GAME).await?;
    }
    let (open, _) = found.ok_or(BombError::NoLobby)?;
    let seat: i32 = sqlx::query_scalar(
        "SELECT seat FROM minigame_match_players \
          WHERE match_id = $1 AND discord_user_id = $2 AND alive",
    )
    .bind(open.id)
    .bind(user)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(BombError::NotInMatch)?;
    let events = if lobby {
        if open.owner == user {
            settle(&mut tx, open.id, "CANCELLED", None).await?;
            vec![TruthsEvent::Cancelled]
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
            vec![TruthsEvent::Left]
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
        let mut events = vec![TruthsEvent::Forfeit {
            player: unsnowflake(user)?,
        }];
        let alive = alive_seats(&mut tx, open.id).await?;
        let author_seat: i32 =
            sqlx::query_scalar("SELECT author_seat FROM minigame_truths_state WHERE match_id = $1")
                .bind(open.id)
                .fetch_one(&mut *tx)
                .await?;
        if alive.len() < 2 {
            events.push(finish(&mut tx, open.id).await?);
        } else if author_seat == seat {
            events.push(advance(&mut tx, open.id, seat).await?);
        }
        events
    };
    tx.commit().await?;
    Ok(TruthsOutcome {
        channel: channel_id,
        events,
    })
}

/// The caller's active Two Truths match, locked, with its channel.
async fn active_for(
    tx: &mut Transaction<'_, Postgres>,
    user: i64,
) -> Result<(Uuid, i64), BombError> {
    let found: Option<(Uuid, i64)> = sqlx::query_as(
        "SELECT m.id, m.channel_id FROM minigame_player_leases l \
           JOIN minigame_matches m ON m.id = l.match_id \
          WHERE l.discord_user_id = $1 AND m.state = 'ACTIVE' AND m.game = $2",
    )
    .bind(user)
    .bind(GAME)
    .fetch_optional(&mut **tx)
    .await?;
    let (id, channel) = found.ok_or(BombError::NoActiveMatch)?;
    let locked: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM minigame_matches WHERE id = $1 AND state = 'ACTIVE' FOR UPDATE",
    )
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?;
    locked.ok_or(BombError::NoActiveMatch)?;
    Ok((id, channel))
}

struct Round {
    author_seat: i32,
    phase: String,
    open: bool,
    statements: Vec<String>,
    lie: Option<i32>,
}

async fn round(tx: &mut Transaction<'_, Postgres>, id: Uuid) -> Result<Round, BombError> {
    let row = sqlx::query(
        "SELECT author_seat, phase, statements, lie_index, \
                phase_deadline > clock_timestamp() AS open \
           FROM minigame_truths_state WHERE match_id = $1 FOR UPDATE",
    )
    .bind(id)
    .fetch_one(&mut **tx)
    .await?;
    Ok(Round {
        author_seat: row.try_get("author_seat")?,
        phase: row.try_get("phase")?,
        open: row.try_get("open")?,
        statements: row.try_get("statements")?,
        lie: row.try_get("lie_index")?,
    })
}

async fn seat_of(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    user: i64,
) -> Result<Option<i32>, BombError> {
    Ok(sqlx::query_scalar(
        "SELECT seat FROM minigame_match_players \
          WHERE match_id = $1 AND discord_user_id = $2 AND alive",
    )
    .bind(id)
    .bind(user)
    .fetch_optional(&mut **tx)
    .await?)
}

/// The author privately sends three statements; `lie` is 1-based among them as typed.
pub async fn truths_submit_v1(
    pool: &PgPool,
    user: u64,
    statements: [&str; 3],
    lie: usize,
) -> Result<TruthsOutcome, BombError> {
    let user = snowflake(user)?;
    if !(1..=3).contains(&lie) {
        return Err(BombError::BadStatement("the lie must be 1, 2 or 3"));
    }
    let cleaned = [
        clean_statement(statements[0])?,
        clean_statement(statements[1])?,
        clean_statement(statements[2])?,
    ];
    if cleaned.iter().any(|text| retired(&statement_id(text))) {
        return Err(BombError::BadStatement(
            "a moderator removed one of those statements; write another",
        ));
    }
    let distinct: HashSet<String> = cleaned.iter().map(|text| text.to_lowercase()).collect();
    if distinct.len() != 3 {
        return Err(BombError::BadStatement("the three statements must differ"));
    }
    let mut tx = pool.begin().await?;
    let (id, channel) = active_for(&mut tx, user).await?;
    let current = round(&mut tx, id).await?;
    if current.phase != "SUBMIT"
        || !current.open
        || seat_of(&mut tx, id, user).await? != Some(current.author_seat)
    {
        return Err(BombError::WrongPhase);
    }
    // Graphite shuffles the display order; the lie travels with its statement.
    let mut order = [0_usize, 1, 2];
    let mut draw = Draw::new();
    for index in (1..3).rev() {
        order.swap(index, draw.below(index + 1)?);
    }
    let shown: Vec<String> = order.iter().map(|index| cleaned[*index].clone()).collect();
    let lie_shown = order
        .iter()
        .position(|index| *index == lie - 1)
        .ok_or(BombError::InvalidStoredState)?;
    sqlx::query(
        "UPDATE minigame_truths_state SET phase = 'VOTE', statements = $2, lie_index = $3, \
                phase_deadline = clock_timestamp() + interval '1 second' * \
                    (SELECT COALESCE(vote_seconds, $4) FROM minigame_matches WHERE id = $1) \
          WHERE match_id = $1",
    )
    .bind(id)
    .bind(&shown)
    .bind(i32::try_from(lie_shown).map_err(|_| BombError::InvalidStoredState)?)
    .bind(VOTE_SECONDS)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(TruthsOutcome {
        channel: unsnowflake(channel)?,
        events: vec![TruthsEvent::Voting {
            author: unsnowflake(user)?,
            statements: shown,
        }],
    })
}

/// A voter privately picks which statement is the lie (1-3); it can change until the vote locks.
pub async fn truths_vote_v1(pool: &PgPool, user: u64, choice: usize) -> Result<(), BombError> {
    let user = snowflake(user)?;
    if !(1..=3).contains(&choice) {
        return Err(BombError::BadStatement("vote 1, 2 or 3"));
    }
    let mut tx = pool.begin().await?;
    let (id, _) = active_for(&mut tx, user).await?;
    let current = round(&mut tx, id).await?;
    let seat = seat_of(&mut tx, id, user).await?;
    if current.phase != "VOTE"
        || !current.open
        || seat.is_none()
        || seat == Some(current.author_seat)
    {
        return Err(BombError::WrongPhase);
    }
    sqlx::query(
        "INSERT INTO minigame_truths_votes (match_id, author_seat, voter, choice) \
         VALUES ($1, $2, $3, $4) \
         ON CONFLICT (match_id, author_seat, voter) DO UPDATE SET choice = EXCLUDED.choice",
    )
    .bind(id)
    .bind(current.author_seat)
    .bind(user)
    .bind(i32::try_from(choice - 1).map_err(|_| BombError::InvalidStoredState)?)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

async fn author_of(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    seat: i32,
) -> Result<u64, BombError> {
    let user: i64 = sqlx::query_scalar(
        "SELECT discord_user_id FROM minigame_match_players WHERE match_id = $1 AND seat = $2",
    )
    .bind(id)
    .bind(seat)
    .fetch_one(&mut **tx)
    .await?;
    unsnowflake(user)
}

/// Advances phases whose deadline passed and expires stale lobbies.
pub async fn truths_sweep_v1(pool: &PgPool) -> Result<Vec<(u64, TruthsEvent)>, BombError> {
    let mut posts = Vec::new();
    let due: Vec<i64> = sqlx::query_scalar(
        "SELECT m.channel_id FROM minigame_matches m \
           JOIN minigame_truths_state t ON t.match_id = m.id \
          WHERE m.state = 'ACTIVE' AND m.game = $1 AND t.phase_deadline <= clock_timestamp()",
    )
    .bind(GAME)
    .fetch_all(pool)
    .await?;
    for channel in due {
        let mut tx = pool.begin().await?;
        let Some((open, _)) = lock_match(&mut tx, channel, "ACTIVE", GAME).await? else {
            continue;
        };
        let current = round(&mut tx, open.id).await?;
        if current.open {
            continue;
        }
        let author = author_of(&mut tx, open.id, current.author_seat).await?;
        let events = match current.phase.as_str() {
            "SUBMIT" => vec![
                TruthsEvent::AuthorSkipped { author },
                advance(&mut tx, open.id, current.author_seat).await?,
            ],
            "VOTE" => {
                let lie = current.lie.ok_or(BombError::InvalidStoredState)?;
                let votes: Vec<(i32,)> = sqlx::query_as(
                    "SELECT choice FROM minigame_truths_votes \
                      WHERE match_id = $1 AND author_seat = $2",
                )
                .bind(open.id)
                .bind(current.author_seat)
                .fetch_all(&mut *tx)
                .await?;
                let correct = votes.iter().filter(|(choice,)| *choice == lie).count();
                let fooled = votes.len() - correct;
                let voters: i64 = sqlx::query_scalar(
                    "SELECT count(*) FROM minigame_match_players \
                      WHERE match_id = $1 AND alive AND seat <> $2",
                )
                .bind(open.id)
                .bind(current.author_seat)
                .fetch_one(&mut *tx)
                .await?;
                let no_vote = usize::try_from(voters)
                    .map_err(|_| BombError::InvalidStoredState)?
                    .saturating_sub(votes.len());
                sqlx::query(
                    "UPDATE minigame_match_players SET points = points + $3 \
                      WHERE match_id = $1 AND seat = $2",
                )
                .bind(open.id)
                .bind(current.author_seat)
                .bind(i32::try_from(fooled).map_err(|_| BombError::InvalidStoredState)?)
                .execute(&mut *tx)
                .await?;
                sqlx::query(
                    "UPDATE minigame_match_players p SET points = points + 1 \
                       FROM minigame_truths_votes v \
                      WHERE p.match_id = $1 AND v.match_id = $1 AND v.author_seat = $2 \
                        AND p.discord_user_id = v.voter AND v.choice = $3",
                )
                .bind(open.id)
                .bind(current.author_seat)
                .bind(lie)
                .execute(&mut *tx)
                .await?;
                sqlx::query(
                    "UPDATE minigame_truths_state SET phase = 'REVEAL', \
                            phase_deadline = clock_timestamp() + $2 * interval '1 second' \
                      WHERE match_id = $1",
                )
                .bind(open.id)
                .bind(REVEAL_SECONDS)
                .execute(&mut *tx)
                .await?;
                vec![TruthsEvent::Revealed {
                    author,
                    statements: current.statements,
                    lie: usize::try_from(lie).map_err(|_| BombError::InvalidStoredState)? + 1,
                    fooled,
                    correct,
                    no_vote,
                }]
            }
            _ => vec![advance(&mut tx, open.id, current.author_seat).await?],
        };
        tx.commit().await?;
        let channel = unsnowflake(channel)?;
        posts.extend(events.into_iter().map(|event| (channel, event)));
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
        posts.push((unsnowflake(channel)?, TruthsEvent::LobbyExpired));
    }
    Ok(posts)
}

#[cfg(test)]
mod tests {
    use super::clean_statement;

    #[test]
    fn statements_are_normalized_and_filtered() {
        assert_eq!(
            clean_statement("  I   have\tbeen to Hà Nội ").unwrap(),
            "I have been to Hà Nội"
        );
        assert!(clean_statement("").is_err());
        assert!(clean_statement(&"x".repeat(181)).is_err());
        assert!(clean_statement(&"x".repeat(180)).is_ok());
        assert!(clean_statement("ping @everyone").is_err());
        assert!(clean_statement("see https://example.com").is_err());
    }
}
