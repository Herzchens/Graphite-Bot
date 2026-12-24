//! Werewolf room (Spec §93.19): the persisted lobby, phase machine and private actions around the
//! pure rules in [`crate::werewolf`]. NON_MONETARY.
//!
//! It runs the whole lifecycle: lobby with a ready check, role assignment, the staged night call
//! script with pre-sampled timing, Day nomination, runoff, defense, final vote and the GAME_OVER
//! role reveal. The typed [`WerewolfEvent`] cues are the script the voice layer speaks
//! ([`crate::werewolf_table`] and the bot). Night windows always run their full duration, so timing
//! leaks nothing. PROPOSED: players who leave mid-game die and the win check runs.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Postgres, Row, Transaction};
use uuid::Uuid;

use crate::bomb_party::{
    BombError, claim_lease, constraint_of, lock_match, settle, snowflake, unsnowflake,
};
use crate::werewolf::{
    DayPacing, Faction, Game, MAX_PLAYERS, MIN_DISCUSSION_SECONDS, MIN_PLAYERS, NightActions,
    Nomination, Role, WerewolfError, assign_roles, day_pacing, early_end_threshold,
    execution_passes, night_call_order, sample_mask_seconds, tally_nomination, tally_runoff,
};

const GAME: &str = "WEREWOLF";

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum Phase {
    Night,
    Discussion,
    Lock,
    Runoff,
    Defense,
    Final,
    Over,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum Ballot {
    Execute,
    Spare,
    Blank,
}

/// Public narration and announcement cues. Discord ids, never seat numbers, so a renderer or a
/// voice layer needs no roster.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WerewolfEvent {
    Created,
    Joined {
        players: usize,
    },
    Left,
    Cancelled,
    LobbyExpired,
    Forfeit {
        player: u64,
    },
    Started {
        players: Vec<u64>,
    },
    NightFalls {
        night: u32,
    },
    Call {
        role: Role,
    },
    Dawn {
        dead: Vec<u64>,
        alive: usize,
    },
    DayOpens {
        seconds: u32,
    },
    NominationLocks {
        seconds: u32,
    },
    NominationTie {
        candidates: Vec<u64>,
        seconds: u32,
    },
    NoExecution,
    Defense {
        defendant: u64,
        seconds: u32,
    },
    FinalVote {
        defendant: u64,
        seconds: u32,
    },
    Executed {
        player: u64,
        also_dead: Vec<u64>,
    },
    Spared {
        player: u64,
    },
    GameOver {
        winner: Faction,
        roles: Vec<(u64, Role)>,
    },
}

/// A private action by seat (0-based).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Act {
    Protect(usize),
    Bite(usize),
    Heal,
    Poison(usize),
    Inspect(usize),
    Hunt(usize),
    Pair(usize, usize),
    Nominate(Option<usize>),
    EarlyEnd,
    Vote(Ballot),
    DefenseDone,
}

/// What the actor alone learns from an accepted action.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Note {
    Accepted,
    Alignment { seat: usize, wolf: bool },
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct Room {
    pub(crate) phase: Phase,
    original: usize,
    players: Vec<i64>,
    game: Game,
    step: usize,
    durations: Vec<u32>,
    night: NightActions,
    noms: BTreeMap<usize, Option<usize>>,
    pub(crate) early: BTreeSet<usize>,
    runoff: Vec<usize>,
    defendant: Option<usize>,
    fin: BTreeMap<usize, Ballot>,
}

type Pick<'a> = &'a mut dyn FnMut(usize) -> usize;

const fn message(error: &WerewolfError) -> &'static str {
    match error {
        WerewolfError::PlayerCount => "cần 6 đến 16 người chơi",
        WerewolfError::NoSuchPlayer => "không có người chơi này",
        WerewolfError::NotAlive => "người này không còn sống",
        WerewolfError::WrongRole => "vai của bạn không làm được việc này",
        WerewolfError::GuardRepeat => "không được bảo vệ cùng một người hai đêm liền",
        WerewolfError::PotionUsed => "bình thuốc này đã dùng rồi",
        WerewolfError::NoVictimToHeal => "không ai bị cắn nên không có gì để cứu",
        WerewolfError::CupidChoice => "Cupid chỉ chọn hai người khác nhau, và chỉ trong Đêm 1",
        WerewolfError::HunterFixed => "mục tiêu của bạn đã chốt rồi",
        WerewolfError::SelfTarget => "không được chọn chính mình",
        WerewolfError::WolfVote => "phiếu cắn không hợp lệ",
    }
}

const fn fail(error: &WerewolfError) -> BombError {
    BombError::BadStatement(message(error))
}

impl Room {
    fn uid(&self, seat: usize) -> u64 {
        u64::try_from(self.players[seat]).unwrap_or(0)
    }

    fn alive_count(&self) -> usize {
        self.game.alive().iter().filter(|alive| **alive).count()
    }

    fn alive(&self, seat: usize) -> bool {
        self.game.alive().get(seat).copied().unwrap_or(false)
    }

    pub(crate) fn living(&self) -> Vec<u64> {
        let seats: Vec<usize> = (0..self.players.len())
            .filter(|seat| self.alive(*seat))
            .collect();
        self.ids(&seats)
    }

    pub(crate) fn living_wolves(&self) -> Vec<u64> {
        let seats: Vec<usize> = (0..self.players.len())
            .filter(|seat| self.alive(*seat) && self.game.roles()[*seat].is_wolf())
            .collect();
        self.ids(&seats)
    }

    pub(crate) fn calling(&self) -> Option<Role> {
        (self.phase == Phase::Night).then(|| self.step_role())
    }

    pub(crate) fn accused(&self) -> Option<u64> {
        self.defendant.map(|seat| self.uid(seat))
    }

    /// Living players who voted in the running phase. A count only, never a tally (§93.19).
    pub(crate) fn votes_cast(&self) -> usize {
        if self.phase == Phase::Final {
            self.fin.keys().filter(|voter| self.alive(**voter)).count()
        } else {
            self.noms.keys().filter(|voter| self.alive(**voter)).count()
        }
    }

    fn pacing(&self) -> DayPacing {
        day_pacing(self.original.clamp(MIN_PLAYERS, MAX_PLAYERS)).unwrap_or(DayPacing {
            discussion_max: 390,
            defense: 75,
            nomination_lock: 45,
            final_vote: 40,
            wolf_discussion: 75,
            mask_min: 20,
            mask_max: 26,
        })
    }

    fn ids(&self, seats: &[usize]) -> Vec<u64> {
        seats.iter().map(|seat| self.uid(*seat)).collect()
    }

    /// Opens a night: pre-samples every role window, so dead or spent roles take as long as live
    /// ones. Returns the first window length.
    fn begin_night(&mut self, pick: Pick<'_>, events: &mut Vec<WerewolfEvent>) -> u32 {
        let order = night_call_order(self.game.night() == 0);
        let pacing = self.pacing();
        self.durations = order
            .iter()
            .map(|role| {
                if *role == Role::Werewolf {
                    pacing.wolf_discussion
                } else {
                    sample_mask_seconds(&pacing, pick)
                }
            })
            .collect();
        self.phase = Phase::Night;
        self.step = 0;
        self.night = NightActions::default();
        self.noms.clear();
        self.early.clear();
        self.runoff.clear();
        self.defendant = None;
        self.fin.clear();
        events.push(WerewolfEvent::NightFalls {
            night: self.game.night() + 1,
        });
        events.push(WerewolfEvent::Call { role: order[0] });
        self.durations[0]
    }

    fn step_role(&self) -> Role {
        let order = night_call_order(self.game.night() == 0);
        order[self.step.min(order.len() - 1)]
    }

    fn game_over(&mut self, winner: Faction, events: &mut Vec<WerewolfEvent>) {
        self.phase = Phase::Over;
        events.push(WerewolfEvent::GameOver {
            winner,
            roles: (0..self.players.len())
                .map(|seat| (self.uid(seat), self.game.roles()[seat]))
                .collect(),
        });
    }

    /// Keeps only the parts of the night that are still valid, so a death between submission and
    /// resolution never voids the rest of the night.
    fn sanitized_night(&self) -> NightActions {
        let original = &self.night;
        let valid = |parts: &NightActions| self.game.check(parts).is_ok();
        let mut result = NightActions::default();
        let guard = NightActions {
            guard: original.guard,
            ..NightActions::default()
        };
        if original.guard.is_some() && valid(&guard) {
            result.guard = original.guard;
        }
        for vote in &original.wolf_votes {
            let part = NightActions {
                wolf_votes: vec![*vote],
                ..NightActions::default()
            };
            if valid(&part) {
                result.wolf_votes.push(*vote);
            }
        }
        let seer = NightActions {
            seer: original.seer,
            ..NightActions::default()
        };
        if original.seer.is_some() && valid(&seer) {
            result.seer = original.seer;
        }
        let hunter = NightActions {
            hunter: original.hunter,
            ..NightActions::default()
        };
        if original.hunter.is_some() && valid(&hunter) {
            result.hunter = original.hunter;
        }
        let cupid = NightActions {
            cupid: original.cupid,
            ..NightActions::default()
        };
        if original.cupid.is_some() && valid(&cupid) {
            result.cupid = original.cupid;
        }
        let potions = NightActions {
            wolf_votes: result.wolf_votes.clone(),
            heal: original.heal,
            poison: original.poison,
            ..NightActions::default()
        };
        let poison_only = NightActions {
            poison: original.poison,
            ..NightActions::default()
        };
        if (original.heal || original.poison.is_some()) && valid(&potions) {
            result.heal = original.heal;
            result.poison = original.poison;
        } else if original.poison.is_some() && valid(&poison_only) {
            result.poison = original.poison;
        }
        result
    }

    /// Called when the current phase's time is up (or an early-completion condition is met).
    /// Returns the next phase length in seconds, or `None` when the game is over.
    fn advance(&mut self, pick: Pick<'_>, events: &mut Vec<WerewolfEvent>) -> Option<u32> {
        let pacing = self.pacing();
        match self.phase {
            Phase::Over => None,
            Phase::Night => {
                let order = night_call_order(self.game.night() == 0);
                if self.step + 1 < order.len() {
                    self.step += 1;
                    events.push(WerewolfEvent::Call {
                        role: order[self.step],
                    });
                    return Some(self.durations[self.step]);
                }
                let actions = self.sanitized_night();
                let outcome = self
                    .game
                    .resolve_night(&actions, pick)
                    .or_else(|_| self.game.resolve_night(&NightActions::default(), pick));
                let Ok(outcome) = outcome else {
                    return Some(pacing.discussion_max);
                };
                events.push(WerewolfEvent::Dawn {
                    dead: self.ids(&outcome.deaths),
                    alive: self.alive_count(),
                });
                if let Some(winner) = outcome.winner {
                    self.game_over(winner, events);
                    return None;
                }
                self.phase = Phase::Discussion;
                self.noms.clear();
                events.push(WerewolfEvent::DayOpens {
                    seconds: pacing.discussion_max,
                });
                Some(pacing.discussion_max)
            }
            Phase::Discussion => {
                self.phase = Phase::Lock;
                events.push(WerewolfEvent::NominationLocks {
                    seconds: pacing.nomination_lock,
                });
                Some(pacing.nomination_lock)
            }
            Phase::Lock | Phase::Runoff => {
                let votes: Vec<Option<usize>> = self
                    .noms
                    .iter()
                    .filter(|(voter, _)| self.alive(**voter))
                    .map(|(_, target)| target.filter(|seat| self.alive(*seat)))
                    .collect();
                let chosen = if self.phase == Phase::Runoff {
                    tally_runoff(&votes, &self.runoff)
                } else {
                    match tally_nomination(&votes) {
                        Nomination::Unique(seat) => Some(seat),
                        Nomination::Tie(candidates) => {
                            self.phase = Phase::Runoff;
                            self.noms.clear();
                            events.push(WerewolfEvent::NominationTie {
                                candidates: self.ids(&candidates),
                                seconds: pacing.nomination_lock,
                            });
                            self.runoff = candidates;
                            return Some(pacing.nomination_lock);
                        }
                        Nomination::Nobody => None,
                    }
                };
                if let Some(defendant) = chosen {
                    self.phase = Phase::Defense;
                    self.defendant = Some(defendant);
                    events.push(WerewolfEvent::Defense {
                        defendant: self.uid(defendant),
                        seconds: pacing.defense,
                    });
                    Some(pacing.defense)
                } else {
                    events.push(WerewolfEvent::NoExecution);
                    Some(self.begin_night(pick, events))
                }
            }
            Phase::Defense => {
                self.phase = Phase::Final;
                self.fin.clear();
                let defendant = self.defendant.map_or(0, |seat| self.uid(seat));
                events.push(WerewolfEvent::FinalVote {
                    defendant,
                    seconds: pacing.final_vote,
                });
                Some(pacing.final_vote)
            }
            Phase::Final => {
                let count = |ballot| {
                    self.fin
                        .iter()
                        .filter(|(voter, vote)| self.alive(**voter) && **vote == ballot)
                        .count()
                };
                let pass = execution_passes(count(Ballot::Execute), count(Ballot::Spare));
                let Some(defendant) = self.defendant else {
                    return Some(self.begin_night(pick, events));
                };
                if !pass {
                    events.push(WerewolfEvent::Spared {
                        player: self.uid(defendant),
                    });
                    return Some(self.begin_night(pick, events));
                }
                let Ok((deaths, winner)) = self.game.execute(defendant) else {
                    return Some(self.begin_night(pick, events));
                };
                events.push(WerewolfEvent::Executed {
                    player: self.uid(defendant),
                    also_dead: self.ids(&deaths[1.min(deaths.len())..]),
                });
                if let Some(winner) = winner {
                    self.game_over(winner, events);
                    return None;
                }
                Some(self.begin_night(pick, events))
            }
        }
    }

    /// Applies one private action. `elapsed` is the seconds since the phase began. The returned
    /// flag asks the caller to advance the phase now (an early-completion condition).
    fn act(&mut self, seat: usize, act: Act, elapsed: f64) -> Result<(Note, bool), BombError> {
        if self.phase == Phase::Over {
            return Err(BombError::WrongPhase);
        }
        if !self.alive(seat) {
            return Err(BombError::BadStatement("người đã chết không thể hành động"));
        }
        match (self.phase, act) {
            (Phase::Night, act) => self.night_act(seat, act).map(|note| (note, false)),
            (Phase::Discussion | Phase::Lock | Phase::Runoff, Act::Nominate(target)) => {
                if let Some(target) = target {
                    if !self.alive(target) || target == seat {
                        return Err(BombError::BadStatement(
                            "hãy chọn một người còn sống khác bạn",
                        ));
                    }
                    if self.phase == Phase::Runoff && !self.runoff.contains(&target) {
                        return Err(BombError::BadStatement(
                            "hãy chọn một trong những người bằng phiếu",
                        ));
                    }
                }
                self.noms.insert(seat, target);
                Ok((Note::Accepted, false))
            }
            (Phase::Discussion, Act::EarlyEnd) => {
                if elapsed < f64::from(MIN_DISCUSSION_SECONDS) {
                    return Err(BombError::BadStatement(
                        "chưa thể kết thúc thảo luận trước 45 giây",
                    ));
                }
                self.early.insert(seat);
                let reached = self.early.len() >= early_end_threshold(self.alive_count());
                Ok((Note::Accepted, reached))
            }
            (Phase::Defense, Act::DefenseDone) => {
                if self.defendant != Some(seat) {
                    return Err(BombError::BadStatement(
                        "chỉ người biện hộ mới kết thúc được phần biện hộ",
                    ));
                }
                Ok((Note::Accepted, true))
            }
            (Phase::Final, Act::Vote(ballot)) => {
                self.fin.insert(seat, ballot);
                let voted = self.fin.keys().filter(|voter| self.alive(**voter)).count();
                Ok((Note::Accepted, voted >= self.alive_count()))
            }
            _ => Err(BombError::WrongPhase),
        }
    }

    fn night_act(&mut self, seat: usize, act: Act) -> Result<Note, BombError> {
        let needed = match act {
            Act::Protect(_) => Role::Guard,
            Act::Bite(_) => Role::Werewolf,
            Act::Heal | Act::Poison(_) => Role::Witch,
            Act::Inspect(_) => Role::Seer,
            Act::Hunt(_) => Role::Hunter,
            Act::Pair(..) => Role::Cupid,
            _ => return Err(BombError::WrongPhase),
        };
        if self.game.roles()[seat] != needed {
            return Err(fail(&WerewolfError::WrongRole));
        }
        if self.step_role() != needed {
            return Err(BombError::BadStatement("chưa tới lượt của bạn trong đêm"));
        }
        let mut candidate = self.night.clone();
        let mut note = Note::Accepted;
        match act {
            Act::Protect(target) => candidate.guard = Some(target),
            Act::Bite(target) => {
                candidate.wolf_votes.retain(|(wolf, _)| *wolf != seat);
                candidate.wolf_votes.push((seat, target));
            }
            Act::Heal => candidate.heal = true,
            Act::Poison(target) => candidate.poison = Some(target),
            Act::Inspect(target) => {
                candidate.seer = Some(target);
                if let Some(role) = self.game.roles().get(target) {
                    note = Note::Alignment {
                        seat: target,
                        wolf: role.is_wolf(),
                    };
                }
            }
            Act::Hunt(target) => candidate.hunter = Some(target),
            Act::Pair(a, b) => candidate.cupid = Some((a, b)),
            _ => {}
        }
        self.game.check(&candidate).map_err(|error| fail(&error))?;
        self.night = candidate;
        Ok(note)
    }

    /// Removes a leaver from play: they die and the cascade and win check run.
    fn forfeit(&mut self, seat: usize, events: &mut Vec<WerewolfEvent>) {
        events.push(WerewolfEvent::Forfeit {
            player: self.uid(seat),
        });
        if !self.alive(seat) || self.phase == Phase::Over {
            return;
        }
        if let Ok((_, Some(winner))) = self.game.execute(seat) {
            self.game_over(winner, events);
        }
    }
}

/// A CSPRNG-backed `pick(n)`: BLAKE3 over a per-operation database seed and a counter.
fn picker(seed: Vec<u8>) -> impl FnMut(usize) -> usize {
    let mut counter = 0_u64;
    move |bound| {
        let mut hasher = blake3::Hasher::new();
        hasher.update(&seed);
        hasher.update(&counter.to_be_bytes());
        counter += 1;
        let bytes: [u8; 8] = hasher.finalize().as_bytes()[..8]
            .try_into()
            .unwrap_or([0; 8]);
        usize::try_from(u64::from_be_bytes(bytes) % u64::try_from(bound.max(1)).unwrap_or(1))
            .unwrap_or(0)
    }
}

async fn seed(tx: &mut Transaction<'_, Postgres>) -> Result<Vec<u8>, BombError> {
    Ok(sqlx::query_scalar(
        "SELECT sha256(uuid_send(gen_random_uuid()) || uuid_send(gen_random_uuid()))",
    )
    .fetch_one(&mut **tx)
    .await?)
}

async fn load(tx: &mut Transaction<'_, Postgres>, id: Uuid) -> Result<(Room, f64), BombError> {
    let row = sqlx::query(
        "SELECT room, EXTRACT(EPOCH FROM (clock_timestamp() - phase_started_at))::float8 AS age \
         FROM minigame_werewolf WHERE match_id = $1",
    )
    .bind(id)
    .fetch_one(&mut **tx)
    .await?;
    let room: serde_json::Value = row.try_get("room")?;
    Ok((
        serde_json::from_value(room).map_err(|_| BombError::InvalidStoredState)?,
        row.try_get("age")?,
    ))
}

/// Stores the room; `seconds` restarts the phase clock, `None` keeps it.
async fn save(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    room: &Room,
    seconds: Option<u32>,
) -> Result<(), BombError> {
    let value = serde_json::to_value(room).map_err(|_| BombError::InvalidStoredState)?;
    if let Some(seconds) = seconds {
        sqlx::query(
            "UPDATE minigame_werewolf SET room = $2, phase_started_at = clock_timestamp(), \
             phase_deadline = clock_timestamp() + make_interval(secs => $3) WHERE match_id = $1",
        )
        .bind(id)
        .bind(value)
        .bind(f64::from(seconds))
        .execute(&mut **tx)
        .await?;
    } else {
        sqlx::query("UPDATE minigame_werewolf SET room = $2 WHERE match_id = $1")
            .bind(id)
            .bind(value)
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}

/// Active players need a Graphite account (§93.19); other multiplayer games do not.
async fn require_account(tx: &mut Transaction<'_, Postgres>, user: i64) -> Result<(), BombError> {
    let registered: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM players WHERE discord_user_id = $1 AND status = 'ACTIVE')",
    )
    .bind(user)
    .fetch_one(&mut **tx)
    .await?;
    if registered {
        Ok(())
    } else {
        Err(BombError::BadStatement(
            "người chơi cần tài khoản Graphite, hãy dùng `/register` trước",
        ))
    }
}

pub async fn werewolf_create_v1(
    pool: &PgPool,
    guild_id: u64,
    channel_id: u64,
    owner: u64,
) -> Result<Vec<WerewolfEvent>, BombError> {
    let (guild, channel, owner) = (
        snowflake(guild_id)?,
        snowflake(channel_id)?,
        snowflake(owner)?,
    );
    let id = graphite_core::OperationId::new().as_uuid();
    let mut tx = pool.begin().await?;
    require_account(&mut tx, owner).await?;
    sqlx::query(
        "INSERT INTO minigame_matches (id, game, guild_id, channel_id, language, owner_discord, \
                state, lobby_expires_at) \
         VALUES ($1, $2, $3, $4, 'VI', $5, 'LOBBY', clock_timestamp() + interval '15 minutes')",
    )
    .bind(id)
    .bind(GAME)
    .bind(guild)
    .bind(channel)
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
    sqlx::query(
        "INSERT INTO minigame_match_players (match_id, discord_user_id, seat) VALUES ($1, $2, 0)",
    )
    .bind(id)
    .bind(owner)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(vec![WerewolfEvent::Created])
}

pub async fn werewolf_join_v1(
    pool: &PgPool,
    channel_id: u64,
    user: u64,
) -> Result<Vec<WerewolfEvent>, BombError> {
    let (channel, user) = (snowflake(channel_id)?, snowflake(user)?);
    let mut tx = pool.begin().await?;
    require_account(&mut tx, user).await?;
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
    Ok(vec![WerewolfEvent::Joined { players: count + 1 }])
}

/// `present` lists who is in the bound voice room; every player must be there and ready.
pub async fn werewolf_start_v1(
    pool: &PgPool,
    channel_id: u64,
    user: u64,
    present: &[u64],
) -> Result<Vec<WerewolfEvent>, BombError> {
    let (channel, user) = (snowflake(channel_id)?, snowflake(user)?);
    let mut tx = pool.begin().await?;
    let (open, _) = lock_match(&mut tx, channel, "LOBBY", GAME)
        .await?
        .ok_or(BombError::NoLobby)?;
    if open.owner != user {
        return Err(BombError::NotOwner);
    }
    let seats: Vec<(i64, bool)> = sqlx::query_as(
        "SELECT discord_user_id, ready FROM minigame_match_players WHERE match_id = $1 \
         ORDER BY seat, discord_user_id",
    )
    .bind(open.id)
    .fetch_all(&mut *tx)
    .await?;
    if seats.len() < MIN_PLAYERS {
        return Err(BombError::TooFewPlayers);
    }
    for (player, ready) in &seats {
        if !ready {
            return Err(BombError::BadStatement("vẫn còn người chưa sẵn sàng"));
        }
        if !present.contains(&unsnowflake(*player)?) {
            return Err(BombError::BadStatement(
                "mọi người chơi phải có mặt trong phòng thoại của bàn",
            ));
        }
    }
    let players: Vec<i64> = seats.into_iter().map(|(player, _)| player).collect();
    let mut pick = picker(seed(&mut tx).await?);
    let roles = assign_roles(players.len(), &mut pick).map_err(|error| fail(&error))?;
    let game = Game::new(roles).map_err(|error| fail(&error))?;
    let mut room = Room {
        phase: Phase::Night,
        original: players.len(),
        players: players.clone(),
        game,
        step: 0,
        durations: Vec::new(),
        night: NightActions::default(),
        noms: BTreeMap::new(),
        early: BTreeSet::new(),
        runoff: Vec::new(),
        defendant: None,
        fin: BTreeMap::new(),
    };
    let mut events = vec![WerewolfEvent::Started {
        players: players
            .iter()
            .map(|id| u64::try_from(*id).unwrap_or(0))
            .collect(),
    }];
    let seconds = room.begin_night(&mut pick, &mut events);
    let value = serde_json::to_value(&room).map_err(|_| BombError::InvalidStoredState)?;
    sqlx::query(
        "INSERT INTO minigame_werewolf (match_id, room, phase_started_at, phase_deadline) \
         VALUES ($1, $2, clock_timestamp(), clock_timestamp() + make_interval(secs => $3))",
    )
    .bind(open.id)
    .bind(value)
    .bind(f64::from(seconds))
    .execute(&mut *tx)
    .await?;
    sqlx::query("UPDATE minigame_matches SET state = 'ACTIVE' WHERE id = $1")
        .bind(open.id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(events)
}

pub async fn werewolf_leave_v1(
    pool: &PgPool,
    channel_id: u64,
    user: u64,
) -> Result<Vec<WerewolfEvent>, BombError> {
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
            vec![WerewolfEvent::Cancelled]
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
            vec![WerewolfEvent::Left]
        }
    } else {
        let (mut room, _) = load(&mut tx, open.id).await?;
        let seat = room
            .players
            .iter()
            .position(|id| *id == user)
            .ok_or(BombError::NotInMatch)?;
        let mut events = Vec::new();
        room.forfeit(seat, &mut events);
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
        save(&mut tx, open.id, &room, None).await?;
        if room.phase == Phase::Over {
            settle(&mut tx, open.id, "SETTLED", None).await?;
        }
        events
    };
    tx.commit().await?;
    Ok(events)
}

/// What a player may see about themselves.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RoleCard {
    pub seat: usize,
    pub role: Role,
    pub alive: bool,
    /// Fellow Wolves' seats, shown to Wolves only.
    pub wolves: Vec<usize>,
    /// The roster, in seat order.
    pub players: Vec<u64>,
    pub phase: Phase,
    /// Whether the Wolves chose a victim (all the Witch ever learns about the night).
    pub victim_exists: bool,
    pub your_turn: bool,
    /// Cupid linked this player with someone; never with whom.
    pub paired: bool,
    pub heal_left: bool,
    pub poison_left: bool,
    pub hunter_ready: bool,
    /// Seats still alive.
    pub living: Vec<usize>,
    /// The seats of a nomination runoff.
    pub runoff: Vec<usize>,
}

async fn player_match(
    tx: &mut Transaction<'_, Postgres>,
    user: i64,
) -> Result<(Uuid, i64), BombError> {
    let row = sqlx::query(
        "SELECT m.id, m.channel_id FROM minigame_player_leases l \
           JOIN minigame_matches m ON m.id = l.match_id \
          WHERE l.discord_user_id = $1 AND m.game = $2 AND m.state = 'ACTIVE' FOR UPDATE OF m",
    )
    .bind(user)
    .bind(GAME)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(BombError::NoActiveMatch)?;
    Ok((row.try_get("id")?, row.try_get("channel_id")?))
}

pub async fn werewolf_card_v1(pool: &PgPool, user: u64) -> Result<RoleCard, BombError> {
    let user = snowflake(user)?;
    let mut tx = pool.begin().await?;
    let (id, _) = player_match(&mut tx, user).await?;
    let (room, _) = load(&mut tx, id).await?;
    let seat = room
        .players
        .iter()
        .position(|player| *player == user)
        .ok_or(BombError::NotInMatch)?;
    let role = room.game.roles()[seat];
    let wolves = if role.is_wolf() {
        (0..room.players.len())
            .filter(|other| room.game.roles()[*other].is_wolf())
            .collect()
    } else {
        Vec::new()
    };
    Ok(RoleCard {
        seat,
        role,
        alive: room.alive(seat),
        wolves,
        players: (0..room.players.len()).map(|s| room.uid(s)).collect(),
        phase: room.phase,
        victim_exists: !room.night.wolf_votes.is_empty(),
        your_turn: room.phase == Phase::Night && room.step_role() == role,
        paired: room
            .game
            .cupid_pair()
            .is_some_and(|(a, b)| a == seat || b == seat),
        heal_left: room.game.heal_left(),
        poison_left: room.game.poison_left(),
        hunter_ready: room.game.hunter_target().is_none(),
        living: (0..room.players.len())
            .filter(|other| room.alive(*other))
            .collect(),
        runoff: room.runoff.clone(),
    })
}

/// The outcome of one private action.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ActOutcome {
    pub channel: u64,
    pub note: Note,
    pub events: Vec<WerewolfEvent>,
}

pub async fn werewolf_act_v1(pool: &PgPool, user: u64, act: Act) -> Result<ActOutcome, BombError> {
    let user = snowflake(user)?;
    let mut tx = pool.begin().await?;
    let (id, channel) = player_match(&mut tx, user).await?;
    let paused: bool = sqlx::query_scalar(
        "SELECT paused_at IS NOT NULL FROM minigame_werewolf WHERE match_id = $1",
    )
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    if paused {
        return Err(BombError::BadStatement(
            "ván chơi đang tạm dừng, hãy chờ quản trò nói tiếp",
        ));
    }
    let (mut room, age) = load(&mut tx, id).await?;
    let seat = room
        .players
        .iter()
        .position(|player| *player == user)
        .ok_or(BombError::NotInMatch)?;
    let (note, advance_now) = room.act(seat, act, age)?;
    let mut events = Vec::new();
    let mut seconds = None;
    if advance_now {
        let mut pick = picker(seed(&mut tx).await?);
        seconds = room.advance(&mut pick, &mut events);
    }
    save(&mut tx, id, &room, seconds).await?;
    if room.phase == Phase::Over {
        settle(&mut tx, id, "SETTLED", None).await?;
    }
    tx.commit().await?;
    Ok(ActOutcome {
        channel: unsnowflake(channel)?,
        note,
        events,
    })
}

/// Advances every phase whose time is up and expires stale lobbies.
pub async fn werewolf_sweep_v1(pool: &PgPool) -> Result<Vec<(u64, WerewolfEvent)>, BombError> {
    let mut posts = Vec::new();
    let due: Vec<i64> = sqlx::query_scalar(
        "SELECT m.channel_id FROM minigame_matches m \
           JOIN minigame_werewolf w ON w.match_id = m.id \
          WHERE m.state = 'ACTIVE' AND m.game = $1 AND w.phase_deadline <= clock_timestamp() \
            AND w.paused_at IS NULL",
    )
    .bind(GAME)
    .fetch_all(pool)
    .await?;
    for channel in due {
        let mut tx = pool.begin().await?;
        let Some((open, _)) = lock_match(&mut tx, channel, "ACTIVE", GAME).await? else {
            continue;
        };
        let (mut room, _) = load(&mut tx, open.id).await?;
        let mut pick = picker(seed(&mut tx).await?);
        let mut events = Vec::new();
        let seconds = room.advance(&mut pick, &mut events);
        save(&mut tx, open.id, &room, seconds.or(Some(0))).await?;
        if room.phase == Phase::Over {
            settle(&mut tx, open.id, "SETTLED", None).await?;
        }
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
        posts.push((unsnowflake(channel)?, WerewolfEvent::LobbyExpired));
    }
    Ok(posts)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn zero(_: usize) -> usize {
        0
    }

    fn room(roles: &[Role]) -> Room {
        Room {
            phase: Phase::Night,
            original: roles.len(),
            players: (100..).take(roles.len()).collect(),
            game: Game::new(roles.to_vec()).unwrap(),
            step: 0,
            durations: Vec::new(),
            night: NightActions::default(),
            noms: BTreeMap::new(),
            early: BTreeSet::new(),
            runoff: Vec::new(),
            defendant: None,
            fin: BTreeMap::new(),
        }
    }

    fn six() -> Room {
        room(&[
            Role::Werewolf,
            Role::Werewolf,
            Role::Seer,
            Role::Guard,
            Role::Villager,
            Role::Villager,
        ])
    }

    /// Runs one whole night with the Wolves biting `bite`.
    fn run_night(room: &mut Room, bite: usize) -> Vec<WerewolfEvent> {
        let mut events = Vec::new();
        room.begin_night(&mut zero, &mut events);
        while room.phase == Phase::Night {
            if room.step_role() == Role::Werewolf {
                room.act(0, Act::Bite(bite), 0.0).unwrap();
            }
            room.advance(&mut zero, &mut events);
        }
        events
    }

    #[test]
    fn a_night_runs_every_window_then_dawn_names_the_dead_but_not_roles() {
        let mut room = six();
        let events = run_night(&mut room, 4);
        let calls = events
            .iter()
            .filter(|event| matches!(event, WerewolfEvent::Call { .. }))
            .count();
        assert_eq!(calls, 6, "all six windows run, even for absent roles");
        assert!(events.contains(&WerewolfEvent::Dawn {
            dead: vec![104],
            alive: 5
        }));
        assert_eq!(room.phase, Phase::Discussion);
    }

    #[test]
    fn night_actions_need_the_right_role_and_the_right_window() {
        let mut room = six();
        let mut events = Vec::new();
        room.begin_night(&mut zero, &mut events);
        // Night 1 opens with Cupid's window, so the Wolves cannot bite yet.
        assert!(room.act(0, Act::Bite(4), 0.0).is_err());
        while room.step_role() != Role::Werewolf {
            room.advance(&mut zero, &mut events);
        }
        assert!(
            room.act(2, Act::Bite(4), 0.0).is_err(),
            "a Seer cannot bite"
        );
        assert!(room.act(0, Act::Bite(4), 0.0).is_ok());
        // Changing a vote replaces it rather than adding a second one.
        room.act(0, Act::Bite(5), 0.0).unwrap();
        assert_eq!(room.night.wolf_votes, vec![(0, 5)]);
    }

    #[test]
    fn the_day_flows_through_lock_defense_and_a_final_vote_to_an_execution() {
        let mut room = six();
        run_night(&mut room, 4);
        let mut events = Vec::new();
        assert!(room.act(2, Act::EarlyEnd, 10.0).is_err(), "45 s minimum");
        room.advance(&mut zero, &mut events);
        assert_eq!(room.phase, Phase::Lock);
        for voter in [0, 2, 3, 5] {
            room.act(voter, Act::Nominate(Some(1)), 0.0).unwrap();
        }
        room.advance(&mut zero, &mut events);
        assert_eq!(room.phase, Phase::Defense);
        assert!(room.act(2, Act::DefenseDone, 0.0).is_err());
        assert!(room.act(1, Act::DefenseDone, 0.0).unwrap().1);
        room.advance(&mut zero, &mut events);
        assert_eq!(room.phase, Phase::Final);
        for voter in [0, 2, 3, 5] {
            room.act(voter, Act::Vote(Ballot::Execute), 0.0).unwrap();
        }
        let (_, all) = room.act(1, Act::Vote(Ballot::Spare), 0.0).unwrap();
        assert!(all, "everyone alive has voted");
        room.advance(&mut zero, &mut events);
        assert!(events.contains(&WerewolfEvent::Executed {
            player: 101,
            also_dead: vec![]
        }));
        assert_eq!(room.phase, Phase::Night);
    }

    #[test]
    fn a_tied_nomination_goes_to_a_runoff_and_a_second_tie_executes_nobody() {
        let mut room = six();
        run_night(&mut room, 4);
        let mut events = Vec::new();
        room.advance(&mut zero, &mut events);
        room.act(0, Act::Nominate(Some(2)), 0.0).unwrap();
        room.act(1, Act::Nominate(Some(3)), 0.0).unwrap();
        room.advance(&mut zero, &mut events);
        assert_eq!(room.phase, Phase::Runoff);
        assert!(room.act(2, Act::Nominate(Some(5)), 0.0).is_err());
        room.act(0, Act::Nominate(Some(2)), 0.0).unwrap();
        room.act(1, Act::Nominate(Some(3)), 0.0).unwrap();
        room.advance(&mut zero, &mut events);
        assert!(events.contains(&WerewolfEvent::NoExecution));
        assert_eq!(room.phase, Phase::Night);
    }

    #[test]
    fn a_leaver_dies_and_can_end_the_game() {
        let mut room = room(&[
            Role::Werewolf,
            Role::Seer,
            Role::Guard,
            Role::Villager,
            Role::Villager,
            Role::Villager,
        ]);
        let mut events = Vec::new();
        room.forfeit(0, &mut events);
        assert_eq!(room.phase, Phase::Over);
        assert!(matches!(
            events.last(),
            Some(WerewolfEvent::GameOver {
                winner: Faction::Village,
                ..
            })
        ));
    }

    #[test]
    fn a_death_before_dawn_does_not_void_the_rest_of_the_night() {
        let mut room = six();
        let mut events = Vec::new();
        room.begin_night(&mut zero, &mut events);
        while room.step_role() != Role::Werewolf {
            room.advance(&mut zero, &mut events);
        }
        room.act(0, Act::Bite(4), 0.0).unwrap();
        // The target leaves before dawn: the bite is dropped, the night still resolves.
        room.forfeit(4, &mut events);
        while room.phase == Phase::Night {
            room.advance(&mut zero, &mut events);
        }
        assert_eq!(room.phase, Phase::Discussion);
        assert!(room.alive(5));
    }
}
