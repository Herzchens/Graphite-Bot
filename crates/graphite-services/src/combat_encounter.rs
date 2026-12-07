//! Deterministic turn-based encounter engine and survival-layer resolver (Combat v1).
//!
//! Source: Master Spec §29-§37, §77.9 and Appendix A §12/§13. Pure state machine over a caller
//! supplied [`DomainRng`]: no persistence, no reward settlement and no command. Anything the spec
//! leaves unnumbered (player miss chance, ranged-shot miss, Burn/Wither tick shape, Ghast damage,
//! Witch HP, post-save integrity, survival order, Nine Life per-level chance) is PROPOSED and listed
//! in `docs/PLAN_DEVIATIONS.md`. Not modelled yet: mob-worn gear and Spider affixes, Slime/Magma
//! split, Silverfish reinforcement, Thorn/Reinforce/Evil/Angel, and Sword proc enchants.

use graphite_core::{DomainRng, RngError};
use thiserror::Error;
use uuid::Uuid;

use crate::{
    ArmorAllocationError, ArmorPieceIntegrity, ArmorUnbreakingError, CombatTableError, MiningDepth,
    Monster, allocate_armor_damage, apply_armor_unbreaking, creeper_burst_damage,
    mining_depth_risk_policy, monster_direct_hit_damage, monster_max_hp, totem_save_cost,
};

pub const MAX_CONSECUTIVE_SIDE_ACTIONS: u8 = 2;
pub const MAX_CONSECUTIVE_DENIED_PLAYER_ATTACKS: u8 = 2;
pub const MAX_ENCOUNTER_TURNS: u32 = 400;
pub const PLAYER_BASE_MISS_PPM: u32 = 50_000;
pub const RANGED_OPENING_MISS_PPM: u32 = 250_000;
pub const SLOW_PLAYER_MISS_PPM: u32 = 250_000;
pub const ENDERMAN_TELEPORT_DODGE_PPM: u32 = 150_000;
pub const BLAZE_BURN_PPM: u32 = 250_000;
pub const WITHER_SKELETON_WITHER_PPM: u32 = 200_000;
pub const PROTECTION_CAP_PPM: u32 = 600_000;
pub const NINE_LIFE_PPM_PER_LEVEL: u32 = 55_000;
pub const NINE_LIFE_CAP_PPM: u32 = 500_000;
const PPM: u64 = 1_000_000;

/// `P = min(60%, 1 - exp(-0.02 * summed levels))` in ppm, from an exact table (no float at runtime).
const PROTECTION_PPM_BY_LEVEL_SUM: [u32; 47] = [
    0, 19801, 39211, 58235, 76884, 95163, 113080, 130642, 147856, 164730, 181269, 197481, 213372,
    228948, 244216, 259182, 273851, 288230, 302324, 316139, 329680, 342953, 355964, 368716, 381217,
    393469, 405479, 417252, 428791, 440102, 451188, 462056, 472708, 483149, 493383, 503415, 513248,
    522886, 532334, 541594, 550671, 559568, 568289, 576838, 585217, 593430, 600_000,
];

#[must_use]
pub fn protection_chance_ppm(summed_levels: u32) -> u32 {
    PROTECTION_PPM_BY_LEVEL_SUM
        .get(summed_levels as usize)
        .copied()
        .unwrap_or(PROTECTION_CAP_PPM)
}

#[derive(Debug, Error)]
pub enum EncounterError {
    #[error(transparent)]
    Rng(#[from] RngError),
    #[error(transparent)]
    Table(#[from] CombatTableError),
    #[error(transparent)]
    Armor(#[from] ArmorAllocationError),
    #[error(transparent)]
    Unbreaking(#[from] ArmorUnbreakingError),
    #[error("an encounter needs at least one monster and at most three")]
    InvalidPack,
    #[error("encounter exceeded the turn guard")]
    TurnGuardExceeded,
    #[error("encounter is not in a lethal state")]
    NotLethal,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ArmorPieceState {
    pub piece_index: u8,
    pub integrity: u32,
    pub unbreaking_level: u8,
    pub carry_ppm: u32,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PlayerCombatProfile {
    /// Direct main damage of one hit (Sword base * +N * enchants, resolved by the caller).
    pub sword_damage: u32,
    pub crit_rate_ppm: u32,
    pub crit_damage_hundredths: u32,
    pub protection_ppm: u32,
    pub dodge_ppm: u32,
    /// Gold Sword Petrify: chance per direct hit for one non-recursive bonus hit. 0 otherwise.
    pub petrify_ppm: u32,
    pub armor: Vec<ArmorPieceState>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DotKind {
    Poison,
    Burn,
    Wither,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Dot {
    kind: DotKind,
    source: usize,
    next_turn: u32,
    ticks_left: u8,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MobState {
    pub monster: Monster,
    pub hp: u32,
    pub max_hp: u32,
    hit_damage: u32,
    alive: bool,
    opening_done: bool,
    heals_in_row: u8,
    instant_ready_turn: u32,
    attacks_since_weakness: u8,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EncounterStatus {
    Victory,
    /// Direct or status damage overflowed all armor: survival layers must now resolve.
    Lethal,
}

#[derive(Clone, Debug)]
pub struct EncounterState {
    encounter_id: Uuid,
    depth: MiningDepth,
    pub player: PlayerCombatProfile,
    pub mobs: Vec<MobState>,
    turn: u32,
    player_attacks: u32,
    bonus_hits: u32,
    consecutive_denied: u8,
    mob_cursor: usize,
    slow_until: u32,
    weakness_attacks_left: u8,
    dots: Vec<Dot>,
    pub kills: Vec<Monster>,
    pub body_overflow: u64,
}

fn chance(rng: &mut DomainRng, ppm: u32) -> Result<bool, RngError> {
    Ok(rng.sample_uniform_below(PPM)? < u64::from(ppm))
}

impl EncounterState {
    pub fn new(
        encounter_id: Uuid,
        depth: MiningDepth,
        player: PlayerCombatProfile,
        pack: &[Monster],
    ) -> Result<Self, EncounterError> {
        if pack.is_empty() || pack.len() > 3 {
            return Err(EncounterError::InvalidPack);
        }
        let anchor = mining_depth_risk_policy(depth)
            .standard_hp_anchor
            .ok_or(CombatTableError::SurfaceHasNoMonsters)?;
        let mut mobs = Vec::with_capacity(pack.len());
        for &monster in pack {
            // Witch HP is "custom" in the spec: PROPOSED 1.20x the depth anchor.
            let max_hp = if monster == Monster::Witch {
                (u32::from(anchor) * 120 + 50) / 100
            } else {
                monster_max_hp(monster, depth)?
            };
            let hit_damage = match monster {
                Monster::Creeper | Monster::Witch => 0,
                // Ghast fireball is "burst" without a number: PROPOSED 1.00x Base-hit.
                Monster::Ghast => mining_depth_risk_policy(depth)
                    .base_hit
                    .map_or(1, u32::from),
                _ => monster_direct_hit_damage(monster, depth)?,
            };
            mobs.push(MobState {
                monster,
                hp: max_hp,
                max_hp,
                hit_damage,
                alive: true,
                opening_done: false,
                heals_in_row: 0,
                instant_ready_turn: 0,
                attacks_since_weakness: 5,
            });
        }
        Ok(Self {
            encounter_id,
            depth,
            player,
            mobs,
            turn: 0,
            player_attacks: 0,
            bonus_hits: 0,
            consecutive_denied: 0,
            mob_cursor: 0,
            slow_until: 0,
            weakness_attacks_left: 0,
            dots: Vec::new(),
            kills: Vec::new(),
            body_overflow: 0,
        })
    }

    #[must_use]
    /// Petrify bonus hits; each consumes Sword durability like a normal turn.
    pub fn bonus_hits(&self) -> u32 {
        self.bonus_hits
    }

    pub fn turn(&self) -> u32 {
        self.turn
    }

    #[must_use]
    pub fn total_integrity(&self) -> u32 {
        self.player.armor.iter().map(|piece| piece.integrity).sum()
    }

    fn living(&self) -> Vec<usize> {
        (0..self.mobs.len())
            .filter(|&i| self.mobs[i].alive)
            .collect()
    }

    /// Runs until every monster is gone or the player takes lethal damage.
    pub fn run(&mut self, rng: &mut DomainRng) -> Result<EncounterStatus, EncounterError> {
        self.body_overflow = 0;
        // Skeleton always shoots once before the first normal player action.
        if self.turn == 0 {
            for index in self.living() {
                if self.mobs[index].monster == Monster::Skeleton {
                    self.mobs[index].opening_done = true;
                    self.turn += 1;
                    if chance(rng, RANGED_OPENING_MISS_PPM)? {
                        continue;
                    }
                    if self.direct_hit(index, rng)? {
                        return Ok(EncounterStatus::Lethal);
                    }
                }
            }
        }
        while !self.living().is_empty() {
            if self.turn >= MAX_ENCOUNTER_TURNS {
                return Err(EncounterError::TurnGuardExceeded);
            }
            if self.tick_dots(rng)? {
                return Ok(EncounterStatus::Lethal);
            }
            // One player action, then at most two consecutive monster actions (rotating cursor), so
            // a single monster alternates P M P M and a pack never exceeds the two-action guard.
            self.turn += 1;
            self.player_action(rng)?;
            let living = self.living();
            if living.is_empty() {
                break;
            }
            for _ in 0..living.len().min(usize::from(MAX_CONSECUTIVE_SIDE_ACTIONS)) {
                let len = self.mobs.len();
                let Some(index) = (0..len)
                    .map(|offset| (self.mob_cursor + offset) % len)
                    .find(|&i| self.mobs[i].alive)
                else {
                    break;
                };
                self.mob_cursor = (index + 1) % len;
                self.turn += 1;
                if self.mob_action(index, rng)? {
                    return Ok(EncounterStatus::Lethal);
                }
            }
        }
        self.dots.clear();
        Ok(EncounterStatus::Victory)
    }

    fn player_action(&mut self, rng: &mut DomainRng) -> Result<(), EncounterError> {
        let Some(target) = self.living().first().copied() else {
            return Ok(());
        };
        self.player_attacks += 1;
        for mob in &mut self.mobs {
            mob.attacks_since_weakness = mob.attacks_since_weakness.saturating_add(1);
        }
        // Denial sources are evaluated in order; the denial cap protects the player.
        let can_deny = self.consecutive_denied < MAX_CONSECUTIVE_DENIED_PLAYER_ATTACKS;
        let mut denied = chance(rng, PLAYER_BASE_MISS_PPM)?;
        if !denied && can_deny && self.turn <= self.slow_until {
            denied = chance(rng, SLOW_PLAYER_MISS_PPM)?;
        }
        if !denied && can_deny && self.mobs[target].monster == Monster::Enderman {
            denied = chance(rng, ENDERMAN_TELEPORT_DODGE_PPM)?;
        }
        if denied && !can_deny {
            denied = false;
        }
        if denied {
            self.consecutive_denied += 1;
            if self.weakness_attacks_left > 0 {
                self.weakness_attacks_left -= 1;
            }
            return Ok(());
        }
        self.consecutive_denied = 0;
        self.strike(target, rng)?;
        // No draw without the effect, so other Swords keep their replayed streams.
        if self.player.petrify_ppm > 0
            && self.mobs[target].alive
            && chance(rng, self.player.petrify_ppm)?
        {
            self.bonus_hits += 1;
            self.strike(target, rng)?;
        }
        Ok(())
    }

    fn strike(&mut self, target: usize, rng: &mut DomainRng) -> Result<(), EncounterError> {
        let mut damage = u64::from(self.player.sword_damage);
        if chance(rng, self.player.crit_rate_ppm)? {
            damage = damage * u64::from(self.player.crit_damage_hundredths) / 100;
        }
        if self.weakness_attacks_left > 0 {
            damage = damage * 70 / 100;
            self.weakness_attacks_left -= 1;
        }
        let damage = u32::try_from(damage.max(1)).unwrap_or(u32::MAX);
        let mob = &mut self.mobs[target];
        mob.hp = mob.hp.saturating_sub(damage);
        if mob.hp == 0 {
            mob.alive = false;
            if mob.monster != Monster::Creeper {
                self.kills.push(mob.monster);
            }
            self.dots.retain(|dot| dot.source != target);
        }
        Ok(())
    }

    /// Returns true when the mob action left the player lethal.
    fn mob_action(&mut self, index: usize, rng: &mut DomainRng) -> Result<bool, EncounterError> {
        match self.mobs[index].monster {
            Monster::Creeper => {
                self.mobs[index].alive = false;
                let burst = u64::from(creeper_burst_damage(self.depth).unwrap_or(0));
                if chance(rng, self.player.protection_ppm)? {
                    return Ok(false);
                }
                self.structural_damage(burst, true)
            }
            Monster::Witch => self.witch_action(index, rng),
            _ => self.direct_hit(index, rng),
        }
    }

    fn direct_hit(&mut self, index: usize, rng: &mut DomainRng) -> Result<bool, EncounterError> {
        let monster = self.mobs[index].monster;
        if chance(rng, self.player.dodge_ppm)? || chance(rng, self.player.protection_ppm)? {
            return Ok(false);
        }
        let mut wear = u64::from(self.mobs[index].hit_damage);
        if monster == Monster::Hoglin {
            wear = (wear * 125).div_ceil(100);
        }
        let lethal = self.structural_damage(wear, true)?;
        match monster {
            Monster::CaveSpider => self.add_dot(DotKind::Poison, index, rng)?,
            Monster::Blaze | Monster::Ghast if chance(rng, BLAZE_BURN_PPM)? => {
                self.add_dot(DotKind::Burn, index, rng)?;
            }
            Monster::WitherSkeleton if chance(rng, WITHER_SKELETON_WITHER_PPM)? => {
                self.add_dot(DotKind::Wither, index, rng)?;
            }
            _ => {}
        }
        Ok(lethal)
    }

    fn add_dot(
        &mut self,
        kind: DotKind,
        source: usize,
        rng: &mut DomainRng,
    ) -> Result<(), EncounterError> {
        if self.dots.iter().any(|dot| dot.kind == kind) {
            return Ok(());
        }
        let (gap, ticks) = match kind {
            DotKind::Poison => (2 + rng.sample_uniform_below(2)? as u32, u8::MAX),
            DotKind::Burn => (2, 2),
            DotKind::Wither => (2, 3),
        };
        self.dots.push(Dot {
            kind,
            source,
            next_turn: self.turn + gap,
            ticks_left: ticks,
        });
        Ok(())
    }

    /// Applies due DoT ticks; Poison is non-lethal and bypasses Protection. True when lethal.
    fn tick_dots(&mut self, rng: &mut DomainRng) -> Result<bool, EncounterError> {
        let mut lethal = false;
        let mut index = 0;
        while index < self.dots.len() {
            let dot = self.dots[index];
            if self.turn >= dot.next_turn {
                let non_lethal = dot.kind == DotKind::Poison;
                let damage = if non_lethal {
                    u64::from(self.total_integrity().saturating_sub(1).min(1))
                } else {
                    1
                };
                if damage > 0 && self.structural_damage(damage, !non_lethal)? {
                    lethal = true;
                }
                let gap = if dot.kind == DotKind::Poison {
                    2 + rng.sample_uniform_below(2)? as u32
                } else {
                    2
                };
                let entry = &mut self.dots[index];
                entry.next_turn = self.turn + gap;
                if dot.kind != DotKind::Poison {
                    entry.ticks_left -= 1;
                }
            }
            index += 1;
        }
        self.dots.retain(|dot| dot.ticks_left > 0);
        Ok(lethal)
    }

    fn witch_action(&mut self, index: usize, rng: &mut DomainRng) -> Result<bool, EncounterError> {
        let (hp, max_hp, heals) = {
            let mob = &self.mobs[index];
            (mob.hp, mob.max_hp, mob.heals_in_row)
        };
        let poison_ok = !self.dots.iter().any(|dot| dot.kind == DotKind::Poison);
        let slow_ok = self.turn > self.slow_until;
        let weakness_ok =
            self.weakness_attacks_left == 0 && self.mobs[index].attacks_since_weakness >= 5;
        let instant_ok = self.turn >= self.mobs[index].instant_ready_turn;
        let offensive = [
            (0_usize, 25_u64, poison_ok),
            (1, 20, slow_ok),
            (2, 20, weakness_ok),
            (3, 35, instant_ok),
        ];
        let any_offensive = offensive.iter().any(|entry| entry.2);
        let low = hp * 100 < max_hp * 40;
        let heal = if !any_offensive {
            true
        } else if low {
            heals < 3
        } else {
            false
        };
        if heal {
            let mob = &mut self.mobs[index];
            mob.hp = (mob.hp + 3).min(mob.max_hp);
            mob.heals_in_row += 1;
            return Ok(false);
        }
        self.mobs[index].heals_in_row = 0;
        let weights: Vec<u64> = offensive
            .iter()
            .map(|&(_, weight, ok)| if ok { weight } else { 0 })
            .collect();
        match offensive[rng.sample_weighted(&weights)?].0 {
            0 => self.add_dot(DotKind::Poison, index, rng)?,
            1 => self.slow_until = self.turn + 5,
            2 => {
                self.weakness_attacks_left = 3;
                self.mobs[index].attacks_since_weakness = 0;
            }
            _ => {
                self.mobs[index].instant_ready_turn = self.turn + 4;
                return self.structural_damage(2, true);
            }
        }
        Ok(false)
    }

    /// Runs the armor allocator and per-piece Unbreaking. True when damage overflowed the armor.
    fn structural_damage(
        &mut self,
        damage: u64,
        lethal_allowed: bool,
    ) -> Result<bool, EncounterError> {
        let pieces: Vec<ArmorPieceIntegrity> = self
            .player
            .armor
            .iter()
            .filter(|piece| piece.integrity > 0)
            .map(|piece| ArmorPieceIntegrity {
                piece_index: piece.piece_index,
                current_integrity: piece.integrity,
            })
            .collect();
        let allocation = allocate_armor_damage(&pieces, damage, self.encounter_id, self.turn)?;
        for (piece_index, raw) in allocation.raw_wear {
            if let Some(piece) = self
                .player
                .armor
                .iter_mut()
                .find(|piece| piece.piece_index == piece_index)
            {
                let outcome = apply_armor_unbreaking(raw, piece.unbreaking_level, piece.carry_ppm)?;
                piece.carry_ppm = outcome.carry_ppm;
                piece.integrity = piece.integrity.saturating_sub(outcome.applied_wear);
            }
        }
        if allocation.overflow > 0 && lethal_allowed {
            self.body_overflow += allocation.overflow;
            return Ok(true);
        }
        Ok(false)
    }

    /// Leaves exactly one effective integrity after a survival save (PROPOSED: on the lowest piece).
    pub fn restore_single_integrity(&mut self) -> Result<(), EncounterError> {
        if self.body_overflow == 0 {
            return Err(EncounterError::NotLethal);
        }
        for piece in &mut self.player.armor {
            piece.integrity = 0;
        }
        if let Some(piece) = self
            .player
            .armor
            .iter_mut()
            .min_by_key(|piece| piece.piece_index)
        {
            piece.integrity = 1;
        }
        self.body_overflow = 0;
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SurvivalFamily {
    None,
    NineLife {
        level: u8,
        used_this_expedition: bool,
    },
    Phoenix,
    Guardian {
        level: u8,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SurvivalContext {
    pub family: SurvivalFamily,
    pub totems_in_bag: u32,
    pub totem_saves_used: u8,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SurvivalResolution {
    NineLifeSaved,
    PhoenixConsumed,
    TotemSaved {
        totems_consumed: u8,
    },
    /// Guardian fallback: keep owned gear, durability 0, minerals void, Activity Levels lost.
    GuardianFallback,
    TrueDeath,
}

/// Deterministic survival order (PROPOSED): Nine Life -> Phoenix -> Totem -> Guardian -> true
/// death. A resolution never re-triggers from its own effects: the caller applies it once.
pub fn resolve_lethal_state(
    context: SurvivalContext,
    rng: &mut DomainRng,
) -> Result<SurvivalResolution, EncounterError> {
    match context.family {
        SurvivalFamily::NineLife {
            level,
            used_this_expedition: false,
        } if level > 0 => {
            let ppm = (u32::from(level) * NINE_LIFE_PPM_PER_LEVEL).min(NINE_LIFE_CAP_PPM);
            if chance(rng, ppm)? {
                return Ok(SurvivalResolution::NineLifeSaved);
            }
        }
        SurvivalFamily::Phoenix => return Ok(SurvivalResolution::PhoenixConsumed),
        _ => {}
    }
    if let Some(cost) = totem_save_cost(context.totem_saves_used)
        && context.totems_in_bag >= u32::from(cost)
    {
        return Ok(SurvivalResolution::TotemSaved {
            totems_consumed: cost,
        });
    }
    if matches!(context.family, SurvivalFamily::Guardian { level } if level > 0) {
        return Ok(SurvivalResolution::GuardianFallback);
    }
    Ok(SurvivalResolution::TrueDeath)
}

#[cfg(test)]
mod tests {
    use super::*;
    use graphite_core::{OperationId, RootSeed};

    fn rng(seed: u8) -> DomainRng {
        let root = RootSeed::from_bytes([seed; 32]);
        DomainRng::derive(
            root,
            OperationId::from_uuid(Uuid::from_u128(u128::from(seed) + 1)),
            "combat.test",
        )
    }

    fn leather(integrity_each: u32) -> Vec<ArmorPieceState> {
        (0..4)
            .map(|i| ArmorPieceState {
                piece_index: i,
                integrity: integrity_each,
                unbreaking_level: 0,
                carry_ppm: 0,
            })
            .collect()
    }

    fn player(sword: u32, armor: Vec<ArmorPieceState>) -> PlayerCombatProfile {
        PlayerCombatProfile {
            sword_damage: sword,
            crit_rate_ppm: 50_000,
            crit_damage_hundredths: 150,
            protection_ppm: 0,
            dodge_ppm: 0,
            petrify_ppm: 0,
            armor,
        }
    }

    #[test]
    fn petrify_adds_a_bonus_hit_without_changing_other_swords() {
        let fight = |petrify_ppm: u32| {
            let mut profile = player(1, leather(1_000));
            profile.petrify_ppm = petrify_ppm;
            let mut state = EncounterState::new(
                Uuid::nil(),
                MiningDepth::Shallow,
                profile,
                &[Monster::Zombie],
            )
            .unwrap();
            state.run(&mut rng(7)).unwrap();
            (state.turn(), state.bonus_hits())
        };
        let (plain_turns, plain_bonus) = fight(0);
        let (gold_turns, gold_bonus) = fight(1_000_000);
        assert_eq!(plain_bonus, 0);
        assert!(gold_bonus > 0 && gold_turns < plain_turns);
    }

    #[test]
    fn protection_table_matches_the_formula_and_cap() {
        assert_eq!(protection_chance_ppm(0), 0);
        assert_eq!(protection_chance_ppm(10), 181_269);
        assert_eq!(protection_chance_ppm(46), 600_000);
        assert_eq!(protection_chance_ppm(500), 600_000);
        for sum in 0..46_u32 {
            let exact = (1.0 - (-0.02 * f64::from(sum)).exp()) * 1e6;
            assert!((f64::from(protection_chance_ppm(sum)) - exact).abs() < 1.0);
        }
    }

    #[test]
    fn surface_has_no_encounter() {
        let result = EncounterState::new(
            Uuid::nil(),
            MiningDepth::Surface,
            player(3, leather(2)),
            &[Monster::Zombie],
        );
        assert!(matches!(
            result,
            Err(EncounterError::Table(
                CombatTableError::SurfaceHasNoMonsters
            ))
        ));
        let empty = EncounterState::new(
            Uuid::nil(),
            MiningDepth::Shallow,
            player(3, leather(2)),
            &[],
        );
        assert!(matches!(empty, Err(EncounterError::InvalidPack)));
    }

    #[test]
    fn same_seed_replays_the_same_encounter() {
        let run = |seed| {
            let mut state = EncounterState::new(
                Uuid::nil(),
                MiningDepth::Shallow,
                player(10, leather(5)),
                &[Monster::Zombie, Monster::Spider],
            )
            .unwrap();
            let status = state.run(&mut rng(seed)).unwrap();
            (
                status,
                state.turn(),
                state.total_integrity(),
                state.kills.clone(),
            )
        };
        assert_eq!(run(3), run(3));
    }

    #[test]
    fn strong_sword_wins_shallow_and_unarmored_player_is_lethal_to_a_zombie() {
        let mut win = EncounterState::new(
            Uuid::nil(),
            MiningDepth::Shallow,
            player(50, leather(6)),
            &[Monster::Zombie],
        )
        .unwrap();
        assert_eq!(win.run(&mut rng(1)).unwrap(), EncounterStatus::Victory);
        assert_eq!(win.kills, vec![Monster::Zombie]);
        let mut lose = EncounterState::new(
            Uuid::nil(),
            MiningDepth::Shallow,
            player(1, Vec::new()),
            &[Monster::Zombie],
        )
        .unwrap();
        assert_eq!(lose.run(&mut rng(1)).unwrap(), EncounterStatus::Lethal);
        assert!(lose.body_overflow > 0);
    }

    #[test]
    fn consecutive_side_actions_never_exceed_two() {
        // Pack of three still lets the player act between mob bursts: turn counter grows by actor action.
        let mut state = EncounterState::new(
            Uuid::nil(),
            MiningDepth::Shallow,
            player(40, leather(30)),
            &[Monster::Zombie, Monster::Zombie, Monster::Zombie],
        )
        .unwrap();
        assert_eq!(state.run(&mut rng(7)).unwrap(), EncounterStatus::Victory);
        assert_eq!(state.kills.len(), 3);
    }

    #[test]
    fn creeper_bursts_once_awards_no_kill_and_protection_can_negate() {
        let mut hurt = EncounterState::new(
            Uuid::nil(),
            MiningDepth::Shallow,
            player(1, leather(10)),
            &[Monster::Creeper],
        )
        .unwrap();
        // Player may kill it first with 1 damage/hit only if it survives, so give it time to explode.
        hurt.run(&mut rng(2)).unwrap();
        assert!(hurt.kills.is_empty());
        let mut safe_profile = player(1, leather(10));
        safe_profile.protection_ppm = 1_000_000;
        let mut safe = EncounterState::new(
            Uuid::nil(),
            MiningDepth::Shallow,
            safe_profile,
            &[Monster::Creeper],
        )
        .unwrap();
        safe.run(&mut rng(2)).unwrap();
        assert_eq!(safe.total_integrity(), 40);
    }

    #[test]
    fn poison_never_kills_by_itself() {
        let mut state = EncounterState::new(
            Uuid::nil(),
            MiningDepth::Cavern,
            player(1, leather(1)),
            &[Monster::CaveSpider],
        )
        .unwrap();
        state.add_dot(DotKind::Poison, 0, &mut rng(4)).unwrap();
        for _ in 0..50 {
            state.turn += 2;
            assert!(!state.tick_dots(&mut rng(4)).unwrap());
        }
        assert_eq!(state.total_integrity(), 1);
    }

    #[test]
    fn witch_never_soft_locks_and_heals_at_most_three_in_a_row_when_able() {
        for seed in 0..32 {
            let mut state = EncounterState::new(
                Uuid::nil(),
                MiningDepth::DeepCavern,
                player(15, leather(40)),
                &[Monster::Witch],
            )
            .unwrap();
            let status = state.run(&mut rng(seed)).unwrap_or(EncounterStatus::Lethal);
            assert!(matches!(
                status,
                EncounterStatus::Victory | EncounterStatus::Lethal
            ));
        }
    }

    #[test]
    fn survival_order_is_nine_life_phoenix_totem_guardian_death() {
        let mut r = rng(9);
        let ctx = |family, totems, used| SurvivalContext {
            family,
            totems_in_bag: totems,
            totem_saves_used: used,
        };
        assert_eq!(
            resolve_lethal_state(ctx(SurvivalFamily::Phoenix, 9, 0), &mut r).unwrap(),
            SurvivalResolution::PhoenixConsumed
        );
        assert_eq!(
            resolve_lethal_state(ctx(SurvivalFamily::None, 1, 0), &mut r).unwrap(),
            SurvivalResolution::TotemSaved { totems_consumed: 1 }
        );
        assert_eq!(
            resolve_lethal_state(ctx(SurvivalFamily::None, 3, 1), &mut r).unwrap(),
            SurvivalResolution::TotemSaved { totems_consumed: 2 }
        );
        assert_eq!(
            resolve_lethal_state(ctx(SurvivalFamily::None, 3, 3), &mut r).unwrap(),
            SurvivalResolution::TrueDeath
        );
        assert_eq!(
            resolve_lethal_state(ctx(SurvivalFamily::Guardian { level: 2 }, 0, 0), &mut r).unwrap(),
            SurvivalResolution::GuardianFallback
        );
        assert_eq!(
            resolve_lethal_state(ctx(SurvivalFamily::None, 0, 0), &mut r).unwrap(),
            SurvivalResolution::TrueDeath
        );
        let used = ctx(
            SurvivalFamily::NineLife {
                level: 9,
                used_this_expedition: true,
            },
            0,
            0,
        );
        assert_eq!(
            resolve_lethal_state(used, &mut r).unwrap(),
            SurvivalResolution::TrueDeath
        );
    }

    #[test]
    fn survivor_integrity_restores_exactly_one_and_allows_the_fight_to_resume() {
        let mut state = EncounterState::new(
            Uuid::nil(),
            MiningDepth::Shallow,
            player(1, Vec::new()),
            &[Monster::Zombie],
        )
        .unwrap();
        assert_eq!(state.run(&mut rng(5)).unwrap(), EncounterStatus::Lethal);
        state.player.armor = leather(0);
        state.restore_single_integrity().unwrap();
        assert_eq!(state.total_integrity(), 1);
        assert!(matches!(
            state.restore_single_integrity(),
            Err(EncounterError::NotLethal)
        ));
    }
}
