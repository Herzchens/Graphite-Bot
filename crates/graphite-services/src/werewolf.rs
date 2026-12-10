//! Voice Werewolf rules engine (Spec §93.19), pure and deterministic.
//!
//! This module holds only the game rules: role composition, role assignment, night resolution,
//! death cascades, Day voting, win checks and pacing. It has no Discord, voice, TTS, storage or
//! clock dependency, so the stateful room, narration and voice layers can be built on it without
//! changing a rule. Randomness is supplied by the caller as `pick(n)` returning a value below `n`;
//! production callers must back it with the match CSPRNG.
//!
//! PROPOSED where the specification is silent (see docs/PLAN_DEVIATIONS.md): Guard and Witch
//! saving the same victim is one save (the victim lives, the Witch potion is spent); an Execute
//! vote needs strictly more Execute than Spare votes; a Seer may not inspect themselves.

use serde::{Deserialize, Serialize};
use thiserror::Error;

pub const MIN_PLAYERS: usize = 6;
pub const MAX_PLAYERS: usize = 16;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum Role {
    Werewolf,
    Seer,
    Guard,
    Witch,
    Hunter,
    Cupid,
    Villager,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum Faction {
    Village,
    Wolves,
}

impl Role {
    #[must_use]
    pub const fn is_wolf(self) -> bool {
        matches!(self, Self::Werewolf)
    }
}

/// Number of each role for a player count (the frozen composition table).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Composition {
    pub wolves: usize,
    pub seer: usize,
    pub guard: usize,
    pub witch: usize,
    pub hunter: usize,
    pub cupid: usize,
    pub villagers: usize,
}

#[must_use]
pub const fn composition(players: usize) -> Option<Composition> {
    let (wolves, witch, hunter, cupid) = match players {
        6..=8 => (2, 0, 0, 0),
        9 => (2, 1, 0, 0),
        10 => (2, 1, 1, 0),
        11 => (3, 1, 1, 0),
        12..=14 => (3, 1, 1, 1),
        15 | 16 => (4, 1, 1, 1),
        _ => return None,
    };
    let special = wolves + 2 + witch + hunter + cupid;
    Some(Composition {
        wolves,
        seer: 1,
        guard: 1,
        witch,
        hunter,
        cupid,
        villagers: players - special,
    })
}

/// Shuffles the composition over the seats with a Fisher-Yates driven by `pick`; the Owner has no
/// preference.
pub fn assign_roles(
    players: usize,
    pick: &mut dyn FnMut(usize) -> usize,
) -> Result<Vec<Role>, WerewolfError> {
    let table = composition(players).ok_or(WerewolfError::PlayerCount)?;
    let mut roles = Vec::with_capacity(players);
    for (role, count) in [
        (Role::Werewolf, table.wolves),
        (Role::Seer, table.seer),
        (Role::Guard, table.guard),
        (Role::Witch, table.witch),
        (Role::Hunter, table.hunter),
        (Role::Cupid, table.cupid),
        (Role::Villager, table.villagers),
    ] {
        roles.extend(std::iter::repeat_n(role, count));
    }
    for index in (1..roles.len()).rev() {
        roles.swap(index, pick(index + 1).min(index));
    }
    Ok(roles)
}

#[derive(Debug, Error, Eq, PartialEq)]
pub enum WerewolfError {
    #[error("Werewolf needs 6 to 16 players")]
    PlayerCount,
    #[error("no such player")]
    NoSuchPlayer,
    #[error("that player is not alive")]
    NotAlive,
    #[error("that role cannot act now")]
    WrongRole,
    #[error("the Guard cannot protect the same player twice in a row")]
    GuardRepeat,
    #[error("that potion is already used")]
    PotionUsed,
    #[error("the Witch can only heal when a victim exists")]
    NoVictimToHeal,
    #[error("Cupid acts on Night 1 only and must choose two different players")]
    CupidChoice,
    #[error("the Hunter target is already fixed")]
    HunterFixed,
    #[error("a player cannot target themselves with this action")]
    SelfTarget,
    #[error("duplicate or invalid Wolf vote")]
    WolfVote,
}

/// Everything submitted for one night, by seat index.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct NightActions {
    pub guard: Option<usize>,
    /// (wolf seat, target seat), at most one per living wolf.
    pub wolf_votes: Vec<(usize, usize)>,
    pub heal: bool,
    pub poison: Option<usize>,
    pub seer: Option<usize>,
    pub hunter: Option<usize>,
    pub cupid: Option<(usize, usize)>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NightOutcome {
    /// The Wolves' chosen victim, whether or not they survived.
    pub victim: Option<usize>,
    /// Every death of this night in cascade order (victim, poison, partners, Hunter revenge).
    pub deaths: Vec<usize>,
    /// The Seer's (target, is wolf) result.
    pub seer: Option<(usize, bool)>,
    pub winner: Option<Faction>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Game {
    roles: Vec<Role>,
    alive: Vec<bool>,
    night: u32,
    cupid_pair: Option<(usize, usize)>,
    hunter_target: Option<usize>,
    heal_left: bool,
    poison_left: bool,
    guard_last: Option<usize>,
}

impl Game {
    pub fn new(roles: Vec<Role>) -> Result<Self, WerewolfError> {
        if composition(roles.len()).is_none() {
            return Err(WerewolfError::PlayerCount);
        }
        Ok(Self {
            alive: vec![true; roles.len()],
            roles,
            night: 0,
            cupid_pair: None,
            hunter_target: None,
            heal_left: true,
            poison_left: true,
            guard_last: None,
        })
    }

    #[must_use]
    pub fn roles(&self) -> &[Role] {
        &self.roles
    }

    #[must_use]
    pub fn alive(&self) -> &[bool] {
        &self.alive
    }

    #[must_use]
    pub const fn night(&self) -> u32 {
        self.night
    }

    #[must_use]
    pub fn heal_left(&self) -> bool {
        self.heal_left
    }

    #[must_use]
    pub fn poison_left(&self) -> bool {
        self.poison_left
    }

    #[must_use]
    pub const fn cupid_pair(&self) -> Option<(usize, usize)> {
        self.cupid_pair
    }

    #[must_use]
    pub const fn hunter_target(&self) -> Option<usize> {
        self.hunter_target
    }

    fn living(&self, seat: usize) -> Result<(), WerewolfError> {
        match self.alive.get(seat) {
            None => Err(WerewolfError::NoSuchPlayer),
            Some(false) => Err(WerewolfError::NotAlive),
            Some(true) => Ok(()),
        }
    }

    fn acts_as(&self, role: Role) -> bool {
        self.roles
            .iter()
            .zip(&self.alive)
            .any(|(have, alive)| *have == role && *alive)
    }

    fn actor(&self, role: Role) -> Option<usize> {
        (0..self.roles.len()).find(|seat| self.roles[*seat] == role && self.alive[*seat])
    }

    /// Checks every submitted action against the night-start state, so a role that will die this
    /// night can still act.
    pub fn check(&self, actions: &NightActions) -> Result<(), WerewolfError> {
        let first_night = self.night == 0;
        if let Some(target) = actions.guard {
            if !self.acts_as(Role::Guard) {
                return Err(WerewolfError::WrongRole);
            }
            self.living(target)?;
            if self.guard_last == Some(target) {
                return Err(WerewolfError::GuardRepeat);
            }
        }
        let mut voters = Vec::new();
        for &(wolf, target) in &actions.wolf_votes {
            self.living(target)?;
            if !self.alive.get(wolf).copied().unwrap_or(false)
                || !self.roles[wolf].is_wolf()
                || voters.contains(&wolf)
            {
                return Err(WerewolfError::WolfVote);
            }
            voters.push(wolf);
        }
        if let Some(target) = actions.seer {
            let seer = self.actor(Role::Seer).ok_or(WerewolfError::WrongRole)?;
            self.living(target)?;
            if target == seer {
                return Err(WerewolfError::SelfTarget);
            }
        }
        if actions.heal || actions.poison.is_some() {
            if !self.acts_as(Role::Witch) {
                return Err(WerewolfError::WrongRole);
            }
            if actions.heal && (!self.heal_left || actions.wolf_votes.is_empty()) {
                return Err(if self.heal_left {
                    WerewolfError::NoVictimToHeal
                } else {
                    WerewolfError::PotionUsed
                });
            }
            if let Some(target) = actions.poison {
                if !self.poison_left {
                    return Err(WerewolfError::PotionUsed);
                }
                self.living(target)?;
            }
        }
        if let Some(target) = actions.hunter {
            let hunter = self.actor(Role::Hunter).ok_or(WerewolfError::WrongRole)?;
            if self.hunter_target.is_some() {
                return Err(WerewolfError::HunterFixed);
            }
            self.living(target)?;
            if target == hunter {
                return Err(WerewolfError::SelfTarget);
            }
        }
        if let Some((a, b)) = actions.cupid {
            if !self.acts_as(Role::Cupid) {
                return Err(WerewolfError::WrongRole);
            }
            if !first_night || a == b {
                return Err(WerewolfError::CupidChoice);
            }
            self.living(a)?;
            self.living(b)?;
        }
        Ok(())
    }

    /// Resolves one night. All actions are validated first; nothing changes on error.
    pub fn resolve_night(
        &mut self,
        actions: &NightActions,
        pick: &mut dyn FnMut(usize) -> usize,
    ) -> Result<NightOutcome, WerewolfError> {
        self.check(actions)?;
        let victim = plurality(
            &actions
                .wolf_votes
                .iter()
                .map(|(_, target)| *target)
                .collect::<Vec<_>>(),
            pick,
        );
        let seer = actions
            .seer
            .map(|target| (target, self.roles[target].is_wolf()));
        if let Some(pair) = actions.cupid {
            self.cupid_pair = Some(pair);
        }
        if let Some(target) = actions.hunter {
            self.hunter_target = Some(target);
        }
        if actions.heal {
            self.heal_left = false;
        }
        if actions.poison.is_some() {
            self.poison_left = false;
        }
        let saved = actions.heal || (actions.guard.is_some() && actions.guard == victim);
        self.guard_last = actions.guard;
        let mut deaths = Vec::new();
        if let Some(target) = victim.filter(|_| !saved) {
            self.kill(target, &mut deaths);
        }
        if let Some(target) = actions.poison {
            self.kill(target, &mut deaths);
        }
        self.night += 1;
        Ok(NightOutcome {
            victim,
            deaths,
            seer,
            winner: self.winner(),
        })
    }

    /// Kills `seat` and runs the whole cascade (Cupid partner, Hunter revenge) before returning.
    fn kill(&mut self, seat: usize, deaths: &mut Vec<usize>) {
        let mut queue = vec![seat];
        while let Some(next) = queue.pop() {
            if !self.alive[next] {
                continue;
            }
            self.alive[next] = false;
            deaths.push(next);
            if let Some((a, b)) = self.cupid_pair
                && (next == a || next == b)
            {
                queue.push(if next == a { b } else { a });
            }
            if self.roles[next] == Role::Hunter
                && let Some(target) = self.hunter_target
            {
                queue.push(target);
            }
        }
    }

    /// Executes the Day verdict on `seat`; returns the cascade and the winner.
    pub fn execute(&mut self, seat: usize) -> Result<(Vec<usize>, Option<Faction>), WerewolfError> {
        self.living(seat)?;
        let mut deaths = Vec::new();
        self.kill(seat, &mut deaths);
        Ok((deaths, self.winner()))
    }

    /// Village wins at zero living wolves (checked first); Wolves win at living wolves >= living
    /// non-wolves.
    #[must_use]
    pub fn winner(&self) -> Option<Faction> {
        let wolves = self.count(true);
        let others = self.count(false);
        if wolves == 0 {
            Some(Faction::Village)
        } else if wolves >= others {
            Some(Faction::Wolves)
        } else {
            None
        }
    }

    fn count(&self, wolves: bool) -> usize {
        self.roles
            .iter()
            .zip(&self.alive)
            .filter(|(role, alive)| **alive && role.is_wolf() == wolves)
            .count()
    }
}

/// The unique most-voted target; a tie among the top is broken by `pick` among the tied only.
fn plurality(targets: &[usize], pick: &mut dyn FnMut(usize) -> usize) -> Option<usize> {
    let tied = top_targets(targets);
    match tied.len() {
        0 => None,
        1 => Some(tied[0]),
        count => Some(tied[pick(count).min(count - 1)]),
    }
}

fn top_targets(targets: &[usize]) -> Vec<usize> {
    let mut counts: Vec<(usize, usize)> = Vec::new();
    for target in targets {
        match counts.iter_mut().find(|(seat, _)| seat == target) {
            Some((_, count)) => *count += 1,
            None => counts.push((*target, 1)),
        }
    }
    let best = counts.iter().map(|(_, count)| *count).max().unwrap_or(0);
    let mut tied: Vec<usize> = counts
        .into_iter()
        .filter(|(_, count)| *count == best)
        .map(|(seat, _)| seat)
        .collect();
    tied.sort_unstable();
    tied
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Nomination {
    /// A unique top candidate goes to defense.
    Unique(usize),
    /// A tie: a short runoff between exactly these candidates.
    Tie(Vec<usize>),
    /// No votes cast for anyone.
    Nobody,
}

/// Tallies nomination votes (`None` is a blank vote). Never uses RNG.
#[must_use]
pub fn tally_nomination(votes: &[Option<usize>]) -> Nomination {
    let cast: Vec<usize> = votes.iter().flatten().copied().collect();
    let tied = top_targets(&cast);
    match tied.len() {
        0 => Nomination::Nobody,
        1 => Nomination::Unique(tied[0]),
        _ => Nomination::Tie(tied),
    }
}

/// The runoff: only the tied candidates count; a second tie means no execution.
#[must_use]
pub fn tally_runoff(votes: &[Option<usize>], candidates: &[usize]) -> Option<usize> {
    let cast: Vec<usize> = votes
        .iter()
        .flatten()
        .copied()
        .filter(|target| candidates.contains(target))
        .collect();
    match tally_nomination(&cast.into_iter().map(Some).collect::<Vec<_>>()) {
        Nomination::Unique(seat) => Some(seat),
        _ => None,
    }
}

/// Final vote: Execute needs strictly more votes than Spare; blanks and timeouts count for neither.
#[must_use]
pub const fn execution_passes(execute: usize, spare: usize) -> bool {
    execute > spare
}

/// Votes needed to end discussion early: ceil(2/3 x alive).
#[must_use]
pub const fn early_end_threshold(alive: usize) -> usize {
    (2 * alive).div_ceil(3)
}

/// Day timers in seconds, by original player count (the frozen pacing table).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DayPacing {
    pub discussion_max: u32,
    pub defense: u32,
    pub nomination_lock: u32,
    pub final_vote: u32,
    pub wolf_discussion: u32,
    pub mask_min: u32,
    pub mask_max: u32,
}

#[must_use]
pub const fn day_pacing(original_players: usize) -> Option<DayPacing> {
    Some(match original_players {
        6..=7 => DayPacing {
            discussion_max: 180,
            defense: 45,
            nomination_lock: 25,
            final_vote: 25,
            wolf_discussion: 40,
            mask_min: 15,
            mask_max: 20,
        },
        8..=9 => DayPacing {
            discussion_max: 240,
            defense: 50,
            nomination_lock: 30,
            final_vote: 30,
            wolf_discussion: 45,
            mask_min: 15,
            mask_max: 22,
        },
        10..=12 => DayPacing {
            discussion_max: 300,
            defense: 60,
            nomination_lock: 35,
            final_vote: 35,
            wolf_discussion: 60,
            mask_min: 18,
            mask_max: 24,
        },
        13..=16 => DayPacing {
            discussion_max: 390,
            defense: 75,
            nomination_lock: 45,
            final_vote: 40,
            wolf_discussion: 75,
            mask_min: 20,
            mask_max: 26,
        },
        _ => return None,
    })
}

/// Minimum discussion before an early end may succeed.
pub const MIN_DISCUSSION_SECONDS: u32 = 45;

/// Pre-samples the timing envelope of a recurring night call, so a dead or spent role takes as long
/// as a live one and the duration leaks nothing.
pub fn sample_mask_seconds(pacing: &DayPacing, pick: &mut dyn FnMut(usize) -> usize) -> u32 {
    let span = usize::try_from(pacing.mask_max - pacing.mask_min + 1).unwrap_or(1);
    pacing.mask_min + u32::try_from(pick(span).min(span - 1)).unwrap_or(0)
}

/// The order roles are called in. Night 1 includes Cupid; later nights drop Cupid, and the Seer
/// moves last.
#[must_use]
pub fn night_call_order(first_night: bool) -> &'static [Role] {
    if first_night {
        &[
            Role::Cupid,
            Role::Hunter,
            Role::Guard,
            Role::Werewolf,
            Role::Witch,
            Role::Seer,
        ]
    } else {
        &[
            Role::Hunter,
            Role::Guard,
            Role::Werewolf,
            Role::Witch,
            Role::Seer,
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn first(_: usize) -> usize {
        0
    }

    fn game(roles: &[Role]) -> Game {
        // Pads with Villagers to a legal count only for tests that need the full roster.
        Game {
            alive: vec![true; roles.len()],
            roles: roles.to_vec(),
            night: 0,
            cupid_pair: None,
            hunter_target: None,
            heal_left: true,
            poison_left: true,
            guard_last: None,
        }
    }

    #[test]
    fn composition_matches_the_frozen_table_for_every_size() {
        for players in MIN_PLAYERS..=MAX_PLAYERS {
            let table = composition(players).unwrap();
            assert_eq!(
                table.wolves
                    + table.seer
                    + table.guard
                    + table.witch
                    + table.hunter
                    + table.cupid
                    + table.villagers,
                players
            );
        }
        let sixteen = composition(16).unwrap();
        assert_eq!((sixteen.wolves, sixteen.villagers), (4, 7));
        let nine = composition(9).unwrap();
        assert_eq!(
            (nine.witch, nine.hunter, nine.cupid, nine.villagers),
            (1, 0, 0, 4)
        );
        assert!(composition(5).is_none() && composition(17).is_none());
    }

    #[test]
    fn assignment_is_a_permutation_of_the_composition() {
        let mut state = 7_usize;
        let mut pick = |bound: usize| {
            state = state.wrapping_mul(31).wrapping_add(17);
            state % bound
        };
        let roles = assign_roles(12, &mut pick).unwrap();
        assert_eq!(roles.iter().filter(|r| r.is_wolf()).count(), 3);
        assert_eq!(roles.iter().filter(|r| **r == Role::Cupid).count(), 1);
        assert_eq!(roles.iter().filter(|r| **r == Role::Villager).count(), 4);
        assert_eq!(assign_roles(5, &mut pick), Err(WerewolfError::PlayerCount));
    }

    #[test]
    fn guard_blocks_the_kill_and_cannot_repeat_the_same_target() {
        let mut g = game(&[Role::Werewolf, Role::Guard, Role::Seer, Role::Villager]);
        let night = NightActions {
            guard: Some(2),
            wolf_votes: vec![(0, 2)],
            ..NightActions::default()
        };
        let outcome = g.resolve_night(&night, &mut first).unwrap();
        assert_eq!((outcome.victim, outcome.deaths.len()), (Some(2), 0));
        assert_eq!(
            g.resolve_night(&night, &mut first),
            Err(WerewolfError::GuardRepeat)
        );
        let own = NightActions {
            guard: Some(1),
            ..NightActions::default()
        };
        assert!(
            g.resolve_night(&own, &mut first).is_ok(),
            "self-protect is allowed"
        );
    }

    #[test]
    fn witch_heal_is_blind_one_use_and_needs_a_victim() {
        let mut g = game(&[
            Role::Werewolf,
            Role::Witch,
            Role::Villager,
            Role::Villager,
            Role::Seer,
        ]);
        let no_victim = NightActions {
            heal: true,
            ..NightActions::default()
        };
        assert_eq!(
            g.resolve_night(&no_victim, &mut first),
            Err(WerewolfError::NoVictimToHeal)
        );
        let bite = NightActions {
            heal: true,
            wolf_votes: vec![(0, 2)],
            ..NightActions::default()
        };
        assert_eq!(g.resolve_night(&bite, &mut first).unwrap().deaths.len(), 0);
        assert_eq!(
            g.resolve_night(&bite, &mut first),
            Err(WerewolfError::PotionUsed)
        );
    }

    #[test]
    fn guard_plus_heal_on_one_victim_is_a_single_save_and_still_spends_the_potion() {
        let mut g = game(&[
            Role::Werewolf,
            Role::Witch,
            Role::Guard,
            Role::Villager,
            Role::Villager,
        ]);
        let night = NightActions {
            guard: Some(3),
            heal: true,
            wolf_votes: vec![(0, 3)],
            ..NightActions::default()
        };
        assert!(
            g.resolve_night(&night, &mut first)
                .unwrap()
                .deaths
                .is_empty()
        );
        assert!(!g.heal_left);
    }

    #[test]
    fn poison_ignores_the_guard_and_a_dying_role_may_still_act() {
        let mut g = game(&[
            Role::Werewolf,
            Role::Witch,
            Role::Seer,
            Role::Villager,
            Role::Villager,
        ]);
        // The Wolves kill the Seer; the Seer still inspects, and the Witch poisons a Villager.
        let night = NightActions {
            wolf_votes: vec![(0, 2)],
            seer: Some(0),
            poison: Some(3),
            ..NightActions::default()
        };
        let outcome = g.resolve_night(&night, &mut first).unwrap();
        assert_eq!(outcome.seer, Some((0, true)));
        assert_eq!(outcome.deaths, vec![2, 3]);
    }

    #[test]
    fn hunter_revenge_and_cupid_partner_cascade_before_the_win_check() {
        let mut g = game(&[
            Role::Werewolf,
            Role::Hunter,
            Role::Cupid,
            Role::Villager,
            Role::Villager,
            Role::Seer,
        ]);
        let setup = NightActions {
            cupid: Some((1, 4)),
            hunter: Some(0),
            ..NightActions::default()
        };
        g.resolve_night(&setup, &mut first).unwrap();
        // The Wolves kill the Hunter: the partner dies, and the Hunter's revenge kills the Wolf.
        let outcome = g
            .resolve_night(
                &NightActions {
                    wolf_votes: vec![(0, 1)],
                    ..NightActions::default()
                },
                &mut first,
            )
            .unwrap();
        let mut dead = outcome.deaths.clone();
        dead.sort_unstable();
        assert_eq!(dead, vec![0, 1, 4]);
        assert_eq!(outcome.winner, Some(Faction::Village));
    }

    #[test]
    fn hunter_target_is_immutable_and_never_replaced_when_already_dead() {
        let mut g = game(&[
            Role::Werewolf,
            Role::Hunter,
            Role::Villager,
            Role::Villager,
            Role::Seer,
        ]);
        let pick_target = NightActions {
            hunter: Some(2),
            ..NightActions::default()
        };
        g.resolve_night(&pick_target, &mut first).unwrap();
        assert_eq!(
            g.resolve_night(&pick_target, &mut first),
            Err(WerewolfError::HunterFixed)
        );
        g.execute(2).unwrap();
        let (deaths, _) = g.execute(1).unwrap();
        assert_eq!(deaths, vec![1], "a dead target is not replaced");
    }

    #[test]
    fn cupid_acts_on_night_one_only_with_two_different_living_players() {
        let mut g = game(&[
            Role::Werewolf,
            Role::Cupid,
            Role::Villager,
            Role::Villager,
            Role::Seer,
        ]);
        for bad in [(2, 2), (2, 9)] {
            let actions = NightActions {
                cupid: Some(bad),
                ..NightActions::default()
            };
            assert!(g.resolve_night(&actions, &mut first).is_err());
        }
        g.resolve_night(&NightActions::default(), &mut first)
            .unwrap();
        let late = NightActions {
            cupid: Some((2, 3)),
            ..NightActions::default()
        };
        assert_eq!(
            g.resolve_night(&late, &mut first),
            Err(WerewolfError::CupidChoice)
        );
    }

    #[test]
    fn a_failed_night_changes_nothing() {
        let mut g = game(&[Role::Werewolf, Role::Guard, Role::Villager, Role::Villager]);
        let bad = NightActions {
            wolf_votes: vec![(0, 2)],
            guard: Some(9),
            ..NightActions::default()
        };
        assert!(g.resolve_night(&bad, &mut first).is_err());
        assert_eq!(
            (g.night(), g.alive().iter().filter(|a| **a).count()),
            (0, 4)
        );
    }

    #[test]
    fn wolf_tie_is_broken_only_among_the_tied_targets() {
        let mut g = game(&[
            Role::Werewolf,
            Role::Werewolf,
            Role::Villager,
            Role::Villager,
            Role::Seer,
            Role::Guard,
            Role::Villager,
        ]);
        let night = NightActions {
            wolf_votes: vec![(0, 2), (1, 3)],
            ..NightActions::default()
        };
        let mut seen = None;
        let outcome = g
            .resolve_night(&night, &mut |bound| {
                seen = Some(bound);
                1
            })
            .unwrap();
        assert_eq!(seen, Some(2));
        assert_eq!(outcome.victim, Some(3));
    }

    #[test]
    fn win_conditions_follow_the_cascade_and_wolves_win_on_parity() {
        let g = game(&[Role::Werewolf, Role::Villager]);
        assert_eq!(g.winner(), Some(Faction::Wolves));
        let mut g = game(&[Role::Werewolf, Role::Villager, Role::Villager]);
        assert_eq!(g.winner(), None);
        let (_, winner) = g.execute(1).unwrap();
        assert_eq!(winner, Some(Faction::Wolves));
        let mut g = game(&[Role::Werewolf, Role::Villager, Role::Villager]);
        assert_eq!(g.execute(0).unwrap().1, Some(Faction::Village));
    }

    #[test]
    fn day_votes_never_use_rng_and_a_second_tie_means_no_execution() {
        assert_eq!(
            tally_nomination(&[Some(1), Some(1), Some(2), None]),
            Nomination::Unique(1)
        );
        assert_eq!(
            tally_nomination(&[Some(1), Some(2), None]),
            Nomination::Tie(vec![1, 2])
        );
        assert_eq!(tally_nomination(&[None, None]), Nomination::Nobody);
        assert_eq!(tally_runoff(&[Some(1), Some(2), Some(3)], &[1, 2]), None);
        assert_eq!(tally_runoff(&[Some(1), Some(1), Some(2)], &[1, 2]), Some(1));
        assert!(execution_passes(3, 2) && !execution_passes(2, 2) && !execution_passes(0, 0));
    }

    #[test]
    fn early_end_and_pacing_follow_the_frozen_tables() {
        assert_eq!(
            [6, 7, 9, 12].map(early_end_threshold),
            [4, 5, 6, 8],
            "ceil(2/3 x alive)"
        );
        let small = day_pacing(7).unwrap();
        assert_eq!(
            (small.discussion_max, small.defense, small.mask_min),
            (180, 45, 15)
        );
        let large = day_pacing(16).unwrap();
        assert_eq!(
            (large.discussion_max, large.final_vote, large.mask_max),
            (390, 40, 26)
        );
        assert!(day_pacing(5).is_none());
        let mut high = |bound: usize| bound - 1;
        assert_eq!(sample_mask_seconds(&small, &mut high), 20);
        let mut low = |_: usize| 0;
        assert_eq!(sample_mask_seconds(&small, &mut low), 15);
    }

    #[test]
    fn call_order_drops_cupid_after_night_one_and_ends_with_the_seer() {
        assert_eq!(night_call_order(true)[0], Role::Cupid);
        assert!(!night_call_order(false).contains(&Role::Cupid));
        assert_eq!(night_call_order(false).last(), Some(&Role::Seer));
        assert_eq!(night_call_order(true).len(), 6);
    }
}
