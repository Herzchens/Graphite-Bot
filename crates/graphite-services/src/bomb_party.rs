//! Bomb Party (Spec §93.17): a NON_MONETARY multiplayer word game on the shared match container.
//!
//! PROPOSED: the room surface is the channel where the lobby was created (no private Thread yet);
//! joining the lobby counts as ready (no separate Ready Check); 2 to 8 players; a lobby expires
//! after 10 minutes. After an explosion the bomb passes to the next alive player and an exploded
//! prompt stays for at most 3 turns. Bomb lifetimes are drawn from a fresh CSPRNG seed and are
//! never sent to clients. Automation-risk signals are not collected (Anti-cheat is not built).
//! Bomb Party grants no Money or EXP, so no economic state is touched.

use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, Mutex};

use graphite_content::words::{english_words, vietnamese_words};
use graphite_core::{DomainRng, OperationId, RootSeed};
use sqlx::{PgPool, Postgres, Row, Transaction};
use thiserror::Error;
use uuid::Uuid;

use crate::wordchain::ChainLanguage;

const START_LIVES: i32 = 3;
const MAX_LIVES: i32 = 4;
const MAX_PLAYERS: usize = 8;
const MIN_PLAYERS: usize = 2;
const PASS_GUARANTEE_SECONDS: i32 = 5;
const MAX_PROMPT_AGE: i32 = 3;

#[derive(Debug, Error)]
pub enum BombError {
    #[error("this channel already has an open game")]
    ChannelBusy,
    #[error("you are already in a multiplayer match")]
    AlreadyPlaying,
    #[error("finish your solo game first")]
    SoloGameLive,
    #[error("there is no such room in this channel")]
    NoLobby,
    #[error("you are not in this room")]
    NotInMatch,
    #[error("only the room owner can do that")]
    NotOwner,
    #[error("at least two players are needed")]
    TooFewPlayers,
    #[error("the owner locked this room; ask for an invitation")]
    RoomLocked,
    #[error("the owner banned you from this room")]
    RoomBanned,
    #[error("the match is running; the room closes when it ends")]
    RoomRunning,
    #[error("waiting for {0} to be ready")]
    NotReady(String),
    #[error("the lobby is full")]
    LobbyFull,
    #[error("invalid stored Bomb Party state")]
    InvalidStoredState,
    #[error("no prompt is available")]
    NoPrompt,
    #[error("you are not in an active Two Truths and a Lie match")]
    NoActiveMatch,
    #[error("that action is not open right now")]
    WrongPhase,
    #[error("{0}")]
    BadStatement(&'static str),
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum BombEvent {
    Created,
    Joined {
        players: usize,
    },
    Left,
    Cancelled,
    LobbyExpired,
    Started {
        order: Vec<u64>,
        first: u64,
        prompt: String,
    },
    Accepted {
        player: u64,
        next: u64,
        prompt: String,
        lives: i32,
        life_gained: bool,
    },
    /// The current player's word was refused; the bomb stays with them.
    Invalid,
    Repeated,
    Exploded {
        player: u64,
        lives_left: i32,
        eliminated: bool,
        next: u64,
        prompt: String,
    },
    Forfeit {
        player: u64,
        next: Option<(u64, String)>,
    },
    Finished {
        winner: Option<u64>,
    },
}

static ACTIVE_CHANNELS: LazyLock<Mutex<HashSet<i64>>> = LazyLock::new(Mutex::default);

/// Whether `channel_id` currently hosts an active Bomb Party (an in-memory hint, no database).
#[must_use]
pub fn bomb_party_channel_active(channel_id: u64) -> bool {
    let Ok(channel) = i64::try_from(channel_id) else {
        return false;
    };
    ACTIVE_CHANNELS
        .lock()
        .is_ok_and(|channels| channels.contains(&channel))
}

/// Fills the in-memory hint from the database; call once at startup.
pub async fn bomb_party_load_active_v1(pool: &PgPool) -> Result<(), BombError> {
    let channels: Vec<i64> = sqlx::query_scalar(
        "SELECT channel_id FROM minigame_matches WHERE state = 'ACTIVE' AND game = 'BOMB_PARTY'",
    )
    .fetch_all(pool)
    .await?;
    if let Ok(mut set) = ACTIVE_CHANNELS.lock() {
        set.extend(channels);
    }
    Ok(())
}

async fn sync_channel(pool: &PgPool, channel: i64) -> Result<(), BombError> {
    let active: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM minigame_matches WHERE channel_id = $1 AND state = 'ACTIVE' \
                                                      AND game = 'BOMB_PARTY')",
    )
    .bind(channel)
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

pub(crate) fn snowflake(value: u64) -> Result<i64, BombError> {
    i64::try_from(value).map_err(|_| BombError::InvalidStoredState)
}

pub(crate) fn unsnowflake(value: i64) -> Result<u64, BombError> {
    u64::try_from(value).map_err(|_| BombError::InvalidStoredState)
}

// ---------------------------------------------------------------------------------------------
// Prompt fragments and the per-language alphabet profile

struct Lexicon {
    fragments: Vec<String>,
    alphabet: Vec<char>,
}

fn build_lexicon(words: &[&str], min_fragment: u32, syllables: bool) -> Lexicon {
    let mut counts: HashMap<String, u32> = HashMap::new();
    let mut letters: HashMap<char, u32> = HashMap::new();
    for word in words {
        let mut seen: HashSet<String> = HashSet::new();
        if syllables {
            seen.extend(word.split(' ').map(str::to_owned));
        } else {
            let chars: Vec<char> = word.chars().collect();
            for size in 2..=3 {
                for window in chars.windows(size) {
                    seen.insert(window.iter().collect());
                }
            }
        }
        for fragment in seen {
            *counts.entry(fragment).or_default() += 1;
        }
        let distinct: HashSet<char> = word.chars().filter(|c| c.is_alphabetic()).collect();
        for letter in distinct {
            *letters.entry(letter).or_default() += 1;
        }
    }
    let mut fragments: Vec<String> = counts
        .into_iter()
        .filter(|(_, count)| *count >= min_fragment)
        .map(|(fragment, _)| fragment)
        .collect();
    fragments.sort();
    // A letter counts toward the Bonus Alphabet only if at least 1.5% of the words use it.
    let threshold = u32::try_from(words.len() * 15 / 1000).unwrap_or(u32::MAX);
    let mut alphabet: Vec<char> = letters
        .into_iter()
        .filter(|(_, count)| *count >= threshold.max(1))
        .map(|(letter, _)| letter)
        .collect();
    alphabet.sort_unstable();
    Lexicon {
        fragments,
        alphabet,
    }
}

static EN_LEXICON: LazyLock<Lexicon> = LazyLock::new(|| build_lexicon(english_words(), 40, false));
static VI_LEXICON: LazyLock<Lexicon> =
    LazyLock::new(|| build_lexicon(vietnamese_words(), 15, true));

/// Reads every word list and content pack that the games otherwise read at first use, which is
/// inside the transaction of whoever plays first. Slow; call it once, before serving anybody.
pub fn prepare_game_content() {
    graphite_content::words::prepare();
    let _ = graphite_content::hangman::hangman_secrets();
    let _ = graphite_content::packs::trivia_items();
    let _ = graphite_content::packs::guessr_items();
    LazyLock::force(&EN_LEXICON);
    LazyLock::force(&VI_LEXICON);
}

fn lexicon(language: ChainLanguage) -> &'static Lexicon {
    match language {
        ChainLanguage::English => &EN_LEXICON,
        ChainLanguage::Vietnamese => &VI_LEXICON,
    }
}

fn word_mask(language: ChainLanguage, word: &str) -> i64 {
    let alphabet = &lexicon(language).alphabet;
    let mut mask = 0_i64;
    for (index, letter) in alphabet.iter().enumerate().take(62) {
        if word.contains(*letter) {
            mask |= 1 << index;
        }
    }
    mask
}

fn full_mask(language: ChainLanguage) -> i64 {
    let size = lexicon(language).alphabet.len().min(62);
    (1_i64 << size) - 1
}

pub(crate) struct Draw(DomainRng);

impl Draw {
    pub(crate) fn new() -> Self {
        Self(DomainRng::derive(
            RootSeed::generate(),
            OperationId::new(),
            "minigame.bomb_party.v1",
        ))
    }

    pub(crate) fn below(&mut self, upper: usize) -> Result<usize, BombError> {
        let upper = u64::try_from(upper).map_err(|_| BombError::NoPrompt)?;
        self.0
            .sample_uniform_below(upper)
            .ok()
            .and_then(|value| usize::try_from(value).ok())
            .ok_or(BombError::NoPrompt)
    }

    fn prompt(&mut self, language: ChainLanguage) -> Result<String, BombError> {
        let fragments = &lexicon(language).fragments;
        let index = self.below(fragments.len())?;
        Ok(fragments[index].clone())
    }

    /// A hidden uniform lifetime of 10-30 s, in milliseconds.
    fn lifetime_ms(&mut self) -> Result<i64, BombError> {
        i64::try_from(10_000 + self.below(20_001)?).map_err(|_| BombError::NoPrompt)
    }
}

fn word_fits(language: ChainLanguage, word: &str, prompt: &str) -> bool {
    language.valid(word) && word.contains(prompt)
}

// ---------------------------------------------------------------------------------------------
// Match plumbing

pub(crate) struct OpenMatch {
    pub(crate) id: Uuid,
    pub(crate) language: ChainLanguage,
    pub(crate) owner: i64,
}

pub(crate) async fn lock_match(
    tx: &mut Transaction<'_, Postgres>,
    channel: i64,
    state: &str,
    game: &str,
) -> Result<Option<(OpenMatch, i64)>, BombError> {
    let row = sqlx::query(
        "SELECT id, language, owner_discord, last_message_id FROM minigame_matches \
          WHERE channel_id = $1 AND state = $2 AND game = $3 FOR UPDATE",
    )
    .bind(channel)
    .bind(state)
    .bind(game)
    .fetch_optional(&mut **tx)
    .await?;
    row.map(|row| {
        let language = ChainLanguage::from_code(&row.try_get::<String, _>("language")?)
            .ok_or(BombError::InvalidStoredState)?;
        Ok((
            OpenMatch {
                id: row.try_get("id")?,
                language,
                owner: row.try_get("owner_discord")?,
            },
            row.try_get("last_message_id")?,
        ))
    })
    .transpose()
}

pub(crate) async fn alive_seats(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
) -> Result<Vec<(i32, i64)>, BombError> {
    Ok(sqlx::query_as(
        "SELECT seat, discord_user_id FROM minigame_match_players \
          WHERE match_id = $1 AND alive ORDER BY seat",
    )
    .bind(id)
    .fetch_all(&mut **tx)
    .await?)
}

pub(crate) fn next_after(alive: &[(i32, i64)], seat: i32) -> Option<(i32, i64)> {
    alive
        .iter()
        .find(|(candidate, _)| *candidate > seat)
        .or_else(|| alive.first())
        .copied()
}

pub(crate) async fn settle(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    state: &str,
    winner: Option<i64>,
) -> Result<(), BombError> {
    sqlx::query(
        "UPDATE minigame_matches SET state = $2, ended_at = clock_timestamp(), \
                winner_discord = $3 WHERE id = $1",
    )
    .bind(id)
    .bind(state)
    .bind(winner)
    .execute(&mut **tx)
    .await?;
    sqlx::query("DELETE FROM minigame_player_leases WHERE match_id = $1")
        .bind(id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

pub(crate) fn constraint_of(error: &sqlx::Error) -> Option<String> {
    error
        .as_database_error()
        .and_then(|error| error.constraint().map(str::to_owned))
}

pub(crate) async fn claim_lease(
    tx: &mut Transaction<'_, Postgres>,
    user: i64,
    id: Uuid,
) -> Result<(), BombError> {
    crate::minigame_room::check_entry(tx, user, id).await?;
    crate::minigame_envelope::lock_minigame_seat(tx, user).await?;
    let player: Option<Uuid> =
        sqlx::query_scalar("SELECT id FROM players WHERE discord_user_id = $1")
            .bind(user)
            .fetch_optional(&mut **tx)
            .await?;
    if let Some(player) = player
        && crate::minigame_envelope::solo_run_live(tx, player).await?
    {
        return Err(BombError::SoloGameLive);
    }
    // Taking a seat ends this user's waiting everywhere, and their watching of this room.
    sqlx::query("DELETE FROM minigame_match_queue WHERE discord_user_id = $1")
        .bind(user)
        .execute(&mut **tx)
        .await?;
    sqlx::query(
        "DELETE FROM minigame_match_spectators WHERE match_id = $1 AND discord_user_id = $2",
    )
    .bind(id)
    .bind(user)
    .execute(&mut **tx)
    .await?;
    sqlx::query("INSERT INTO minigame_player_leases (discord_user_id, match_id) VALUES ($1, $2)")
        .bind(user)
        .bind(id)
        .execute(&mut **tx)
        .await
        .map(|_| ())
        .map_err(|error| {
            if constraint_of(&error).as_deref() == Some("minigame_player_leases_pkey") {
                BombError::AlreadyPlaying
            } else {
                error.into()
            }
        })
}

// ---------------------------------------------------------------------------------------------
// Lobby commands

/// Opens a lobby in `channel_id` owned by `owner`, who joins it.
pub async fn bomb_party_create_v1(
    pool: &PgPool,
    guild_id: u64,
    channel_id: u64,
    owner: u64,
    language: ChainLanguage,
) -> Result<Vec<BombEvent>, BombError> {
    let (guild, channel, owner) = (
        snowflake(guild_id)?,
        snowflake(channel_id)?,
        snowflake(owner)?,
    );
    let id = OperationId::new().as_uuid();
    let mut tx = pool.begin().await?;
    sqlx::query(
        "INSERT INTO minigame_matches (id, game, guild_id, channel_id, language, owner_discord, \
                state, lobby_expires_at) \
         VALUES ($1, 'BOMB_PARTY', $2, $3, $4, $5, 'LOBBY', clock_timestamp() + interval '10 minutes')",
    )
    .bind(id)
    .bind(guild)
    .bind(channel)
    .bind(language.code())
    .bind(owner)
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
    Ok(vec![BombEvent::Created])
}

pub async fn bomb_party_join_v1(
    pool: &PgPool,
    channel_id: u64,
    user: u64,
) -> Result<Vec<BombEvent>, BombError> {
    let (channel, user) = (snowflake(channel_id)?, snowflake(user)?);
    let mut tx = pool.begin().await?;
    let (open, _) = lock_match(&mut tx, channel, "LOBBY", "BOMB_PARTY")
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
    Ok(vec![BombEvent::Joined { players: count + 1 }])
}

/// Starts the lobby: seats are shuffled, everyone gets 3 lives and the first bomb is armed.
pub async fn bomb_party_start_v1(
    pool: &PgPool,
    channel_id: u64,
    user: u64,
) -> Result<Vec<BombEvent>, BombError> {
    let (channel, user) = (snowflake(channel_id)?, snowflake(user)?);
    let mut tx = pool.begin().await?;
    let (open, _) = lock_match(&mut tx, channel, "LOBBY", "BOMB_PARTY")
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
            "UPDATE minigame_match_players SET seat = $3, lives = $4, alive = TRUE, \
                    alphabet_mask = 0 WHERE match_id = $1 AND discord_user_id = $2",
        )
        .bind(open.id)
        .bind(player)
        .bind(i32::try_from(seat).map_err(|_| BombError::InvalidStoredState)?)
        .bind(START_LIVES)
        .execute(&mut *tx)
        .await?;
    }
    let prompt = draw.prompt(open.language)?;
    sqlx::query(
        "INSERT INTO minigame_bomb_state (match_id, current_seat, prompt, bomb_deadline) \
         VALUES ($1, 0, $2, clock_timestamp() + $3 * interval '1 millisecond')",
    )
    .bind(open.id)
    .bind(&prompt)
    .bind(draw.lifetime_ms()?)
    .execute(&mut *tx)
    .await?;
    sqlx::query("UPDATE minigame_matches SET state = 'ACTIVE' WHERE id = $1")
        .bind(open.id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    sync_channel(pool, channel).await?;
    let order = players
        .iter()
        .map(|player| unsnowflake(*player))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(vec![BombEvent::Started {
        first: order[0],
        order,
        prompt,
    }])
}

/// Leaves the lobby, or forfeits an active match.
pub async fn bomb_party_leave_v1(
    pool: &PgPool,
    channel_id: u64,
    user: u64,
) -> Result<Vec<BombEvent>, BombError> {
    let (channel, user) = (snowflake(channel_id)?, snowflake(user)?);
    let mut tx = pool.begin().await?;
    let mut found = lock_match(&mut tx, channel, "LOBBY", "BOMB_PARTY").await?;
    let lobby = found.is_some();
    if found.is_none() {
        found = lock_match(&mut tx, channel, "ACTIVE", "BOMB_PARTY").await?;
    }
    let (open, _) = found.ok_or(BombError::NoLobby)?;
    let seat: Option<i32> = sqlx::query_scalar(
        "SELECT seat FROM minigame_match_players \
          WHERE match_id = $1 AND discord_user_id = $2 AND alive",
    )
    .bind(open.id)
    .bind(user)
    .fetch_optional(&mut *tx)
    .await?;
    let seat = seat.ok_or(BombError::NotInMatch)?;
    let events = if lobby {
        if open.owner == user {
            settle(&mut tx, open.id, "CANCELLED", None).await?;
            vec![BombEvent::Cancelled]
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
            vec![BombEvent::Left]
        }
    } else {
        forfeit(&mut tx, &open, user, seat).await?
    };
    tx.commit().await?;
    sync_channel(pool, channel).await?;
    Ok(events)
}

async fn forfeit(
    tx: &mut Transaction<'_, Postgres>,
    open: &OpenMatch,
    user: i64,
    seat: i32,
) -> Result<Vec<BombEvent>, BombError> {
    sqlx::query(
        "UPDATE minigame_match_players SET alive = FALSE, lives = 0 \
          WHERE match_id = $1 AND discord_user_id = $2",
    )
    .bind(open.id)
    .bind(user)
    .execute(&mut **tx)
    .await?;
    sqlx::query("DELETE FROM minigame_player_leases WHERE discord_user_id = $1")
        .bind(user)
        .execute(&mut **tx)
        .await?;
    let alive = alive_seats(tx, open.id).await?;
    let player = unsnowflake(user)?;
    if alive.len() <= 1 {
        let winner = alive.first().map(|(_, id)| *id);
        settle(tx, open.id, "SETTLED", winner).await?;
        return Ok(vec![
            BombEvent::Forfeit { player, next: None },
            BombEvent::Finished {
                winner: winner.map(unsnowflake).transpose()?,
            },
        ]);
    }
    let current: i32 =
        sqlx::query_scalar("SELECT current_seat FROM minigame_bomb_state WHERE match_id = $1")
            .bind(open.id)
            .fetch_one(&mut **tx)
            .await?;
    if current != seat {
        return Ok(vec![BombEvent::Forfeit { player, next: None }]);
    }
    // The leaver held the bomb: it passes on with the usual minimum time.
    let (next_seat, next_user) = next_after(&alive, seat).ok_or(BombError::InvalidStoredState)?;
    let prompt: String = sqlx::query_scalar(
        "UPDATE minigame_bomb_state SET current_seat = $2, \
                bomb_deadline = GREATEST(bomb_deadline, \
                    clock_timestamp() + $3 * interval '1 second') \
          WHERE match_id = $1 RETURNING prompt",
    )
    .bind(open.id)
    .bind(next_seat)
    .bind(PASS_GUARANTEE_SECONDS)
    .fetch_one(&mut **tx)
    .await?;
    Ok(vec![BombEvent::Forfeit {
        player,
        next: Some((unsnowflake(next_user)?, prompt)),
    }])
}

// ---------------------------------------------------------------------------------------------
// Turns

async fn explode(
    tx: &mut Transaction<'_, Postgres>,
    open: &OpenMatch,
    current_seat: i32,
    prompt: &str,
    prompt_age: i32,
) -> Result<Vec<BombEvent>, BombError> {
    let (user, lives_left): (i64, i32) = sqlx::query_as(
        "UPDATE minigame_match_players SET lives = lives - 1, alive = lives - 1 > 0 \
          WHERE match_id = $1 AND seat = $2 AND alive RETURNING discord_user_id, lives",
    )
    .bind(open.id)
    .bind(current_seat)
    .fetch_one(&mut **tx)
    .await?;
    let eliminated = lives_left == 0;
    let alive = alive_seats(tx, open.id).await?;
    let player = unsnowflake(user)?;
    if alive.len() <= 1 {
        let winner = alive.first().map(|(_, id)| *id);
        if eliminated {
            sqlx::query("DELETE FROM minigame_player_leases WHERE discord_user_id = $1")
                .bind(user)
                .execute(&mut **tx)
                .await?;
        }
        settle(tx, open.id, "SETTLED", winner).await?;
        return Ok(vec![
            BombEvent::Exploded {
                player,
                lives_left,
                eliminated,
                next: winner.map(unsnowflake).transpose()?.unwrap_or(player),
                prompt: prompt.to_owned(),
            },
            BombEvent::Finished {
                winner: winner.map(unsnowflake).transpose()?,
            },
        ]);
    }
    if eliminated {
        sqlx::query("DELETE FROM minigame_player_leases WHERE discord_user_id = $1")
            .bind(user)
            .execute(&mut **tx)
            .await?;
    }
    let (next_seat, next_user) =
        next_after(&alive, current_seat).ok_or(BombError::InvalidStoredState)?;
    let mut draw = Draw::new();
    let (prompt, age) = if prompt_age + 1 >= MAX_PROMPT_AGE {
        (draw.prompt(open.language)?, 0)
    } else {
        (prompt.to_owned(), prompt_age + 1)
    };
    sqlx::query(
        "UPDATE minigame_bomb_state SET current_seat = $2, prompt = $3, prompt_age = $4, \
                bomb_deadline = clock_timestamp() + $5 * interval '1 millisecond' \
          WHERE match_id = $1",
    )
    .bind(open.id)
    .bind(next_seat)
    .bind(&prompt)
    .bind(age)
    .bind(draw.lifetime_ms()?)
    .execute(&mut **tx)
    .await?;
    Ok(vec![BombEvent::Exploded {
        player,
        lives_left,
        eliminated,
        next: unsnowflake(next_user)?,
        prompt,
    }])
}

/// Applies one channel message to its active match; `Vec::new()` means it was only chat.
pub async fn bomb_party_submit_v1(
    pool: &PgPool,
    channel_id: u64,
    user: u64,
    message_id: u64,
    text: &str,
) -> Result<Vec<BombEvent>, BombError> {
    let (channel, user, message) = (
        snowflake(channel_id)?,
        snowflake(user)?,
        snowflake(message_id)?,
    );
    let mut tx = pool.begin().await?;
    let Some((open, last_message)) = lock_match(&mut tx, channel, "ACTIVE", "BOMB_PARTY").await?
    else {
        return Ok(Vec::new());
    };
    if message <= last_message {
        return Ok(Vec::new());
    }
    let row = sqlx::query(
        "SELECT current_seat, prompt, prompt_age, used, \
                bomb_deadline <= clock_timestamp() AS overdue, \
                (SELECT discord_user_id FROM minigame_match_players p \
                  WHERE p.match_id = b.match_id AND p.seat = b.current_seat) AS holder \
           FROM minigame_bomb_state b WHERE match_id = $1",
    )
    .bind(open.id)
    .fetch_one(&mut *tx)
    .await?;
    let seat: i32 = row.try_get("current_seat")?;
    let prompt: String = row.try_get("prompt")?;
    let age: i32 = row.try_get("prompt_age")?;
    let mut used: Vec<String> = row.try_get("used")?;
    let holder: i64 = row.try_get("holder")?;
    if row.try_get::<bool, _>("overdue")? {
        // The bomb went off before this message was received: the late word does not count.
        sqlx::query("UPDATE minigame_matches SET last_message_id = $2 WHERE id = $1")
            .bind(open.id)
            .bind(message)
            .execute(&mut *tx)
            .await?;
        let events = explode(&mut tx, &open, seat, &prompt, age).await?;
        tx.commit().await?;
        sync_channel(pool, channel).await?;
        return Ok(events);
    }
    if holder != user {
        return Ok(Vec::new());
    }
    let Some(word) = open.language.attempt(text) else {
        return Ok(Vec::new());
    };
    sqlx::query("UPDATE minigame_matches SET last_message_id = $2 WHERE id = $1")
        .bind(open.id)
        .bind(message)
        .execute(&mut *tx)
        .await?;
    let event = if !word_fits(open.language, &word, &prompt) {
        Some(BombEvent::Invalid)
    } else if used.contains(&word) {
        Some(BombEvent::Repeated)
    } else {
        None
    };
    if let Some(event) = event {
        tx.commit().await?;
        return Ok(vec![event]);
    }
    used.push(word.clone());
    let (lives, mask): (i32, i64) = sqlx::query_as(
        "SELECT lives, alphabet_mask FROM minigame_match_players \
          WHERE match_id = $1 AND discord_user_id = $2",
    )
    .bind(open.id)
    .bind(user)
    .fetch_one(&mut *tx)
    .await?;
    let mut mask = mask | word_mask(open.language, &word);
    let mut new_lives = lives;
    if mask == full_mask(open.language) {
        mask = 0;
        new_lives = (lives + 1).min(MAX_LIVES);
    }
    sqlx::query(
        "UPDATE minigame_match_players SET lives = $3, alphabet_mask = $4 \
          WHERE match_id = $1 AND discord_user_id = $2",
    )
    .bind(open.id)
    .bind(user)
    .bind(new_lives)
    .bind(mask)
    .execute(&mut *tx)
    .await?;
    let alive = alive_seats(&mut tx, open.id).await?;
    let (next_seat, next_user) = next_after(&alive, seat).ok_or(BombError::InvalidStoredState)?;
    let next_prompt = Draw::new().prompt(open.language)?;
    sqlx::query(
        "UPDATE minigame_bomb_state SET current_seat = $2, prompt = $3, prompt_age = 0, \
                used = $4, \
                bomb_deadline = GREATEST(bomb_deadline, \
                    clock_timestamp() + $5 * interval '1 second') \
          WHERE match_id = $1",
    )
    .bind(open.id)
    .bind(next_seat)
    .bind(&next_prompt)
    .bind(&used)
    .bind(PASS_GUARANTEE_SECONDS)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(vec![BombEvent::Accepted {
        player: unsnowflake(user)?,
        next: unsnowflake(next_user)?,
        prompt: next_prompt,
        lives: new_lives,
        life_gained: new_lives > lives,
    }])
}

/// Detonates overdue bombs and expires stale lobbies; returns `(channel, event)` pairs to post.
pub async fn bomb_party_sweep_v1(pool: &PgPool) -> Result<Vec<(u64, BombEvent)>, BombError> {
    let mut posts = Vec::new();
    let overdue: Vec<i64> = sqlx::query_scalar(
        "SELECT m.channel_id FROM minigame_matches m \
           JOIN minigame_bomb_state b ON b.match_id = m.id \
          WHERE m.state = 'ACTIVE' AND b.bomb_deadline <= clock_timestamp()",
    )
    .fetch_all(pool)
    .await?;
    for channel in overdue {
        let mut tx = pool.begin().await?;
        let Some((open, _)) = lock_match(&mut tx, channel, "ACTIVE", "BOMB_PARTY").await? else {
            continue;
        };
        let row = sqlx::query(
            "SELECT current_seat, prompt, prompt_age, bomb_deadline <= clock_timestamp() AS overdue \
               FROM minigame_bomb_state WHERE match_id = $1",
        )
        .bind(open.id)
        .fetch_one(&mut *tx)
        .await?;
        if !row.try_get::<bool, _>("overdue")? {
            continue;
        }
        let events = explode(
            &mut tx,
            &open,
            row.try_get("current_seat")?,
            &row.try_get::<String, _>("prompt")?,
            row.try_get("prompt_age")?,
        )
        .await?;
        tx.commit().await?;
        sync_channel(pool, channel).await?;
        let channel = unsnowflake(channel)?;
        posts.extend(events.into_iter().map(|event| (channel, event)));
    }
    let stale: Vec<i64> = sqlx::query_scalar(
        "SELECT channel_id FROM minigame_matches \
          WHERE state = 'LOBBY' AND lobby_expires_at <= clock_timestamp()",
    )
    .fetch_all(pool)
    .await?;
    for channel in stale {
        let mut tx = pool.begin().await?;
        let Some((open, _)) = lock_match(&mut tx, channel, "LOBBY", "BOMB_PARTY").await? else {
            continue;
        };
        settle(&mut tx, open.id, "EXPIRED", None).await?;
        tx.commit().await?;
        posts.push((unsnowflake(channel)?, BombEvent::LobbyExpired));
    }
    Ok(posts)
}

#[cfg(test)]
mod tests {
    use super::{ChainLanguage, full_mask, lexicon, next_after, word_fits};

    #[test]
    fn every_prompt_has_candidates_and_alphabets_are_achievable() {
        for language in [ChainLanguage::English, ChainLanguage::Vietnamese] {
            let data = lexicon(language);
            assert!(
                data.fragments.len() > 50,
                "{language:?} has too few prompts"
            );
            assert!(data.alphabet.len() >= 15);
            assert!(full_mask(language) > 0);
        }
    }

    #[test]
    fn a_word_must_contain_the_prompt() {
        assert!(word_fits(ChainLanguage::English, "crane", "ran"));
        assert!(!word_fits(ChainLanguage::English, "crane", "xyz"));
        assert!(!word_fits(ChainLanguage::English, "notaword", "not"));
    }

    #[test]
    fn the_bomb_passes_around_the_alive_seats() {
        let alive = [(0, 10), (2, 12), (3, 13)];
        assert_eq!(next_after(&alive, 0), Some((2, 12)));
        assert_eq!(next_after(&alive, 3), Some((0, 10)));
        assert_eq!(next_after(&alive, 1), Some((2, 12)));
    }
}
