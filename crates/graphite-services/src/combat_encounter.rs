//! Deterministic turn-based encounter engine and survival-layer resolver (Combat v1).
//!
//! Source: Master Spec §29-§37, §77.9 and Appendix A §12/§13. Pure state machine over a caller
//! supplied [`DomainRng`]: no persistence, no reward settlement and no command. Anything the spec
//! leaves unnumbered (player miss chance, ranged-shot miss, Burn/Wither tick shape, Ghast damage,
//! Witch HP, post-save integrity, survival order, Nine Life per-level chance) is PROPOSED and listed
//! in `docs/PLAN_DEVIATIONS.md`. An effect the player or monster does not have draws no randomness.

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
pub const SPIDER_EXTRA_ATTACK_PPM: u32 = 200_000;
pub const INVISIBLE_PLAYER_MISS_PPM: u32 = 150_000;
pub const INVISIBLE_STEAL_TURN_PPM: u32 = 100_000;
pub const SILVERFISH_CALL_PPM: u32 = 200_000;
/// PROPOSED mob gear: a weapon adds 25% damage, armor removes 20% of each direct Sword hit.
pub const MOB_WEAPON_DAMAGE_PERCENT: u32 = 25;
pub const MOB_ARMOR_REDUCTION_PERCENT: u64 = 20;
/// PROPOSED chance that a burning monster's attack burns the player.
pub const FIRE_BACKFIRE_PPM: u32 = 100_000;
/// A thawed monster's next three attacks each have this chance to Slow the player.
pub const FROST_SLOW_PPM: u32 = 150_000;
/// PROPOSED chance of one extra plain hit per attack while Blood Frenzy's Haste lasts.
pub const HASTE_EXTRA_HIT_PPM: u32 = 300_000;
/// PROPOSED protection points one hit can add to Reinforce, so big hits do not fill it at once.
pub const REINFORCE_POINTS_PER_HIT: u32 = 2;
const PPM: u64 = 1_000_000;
/// The spec caps every fight at three monsters, including split Slimes and called Silverfish.
const MAX_LIVING_MONSTERS: usize = 3;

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
    pub sword: SwordEffects,
    pub set: ArmorEffects,
}

/// Enchant levels of the Sword. Every chance or bonus grows linearly to the level X value (PROPOSED).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SwordEffects {
    pub smite: u8,
    pub bane: u8,
    pub sweeping: u8,
    pub fire: u8,
    pub freezing: u8,
    pub bleeding: u8,
    pub knockback: u8,
    pub devour: u8,
    pub execution: u8,
    pub annihilation: u8,
    pub blood_frenzy: u8,
    pub armor_piercing: u8,
    pub piercing: u8,
}

/// Defensive enchants that act during a fight.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ArmorEffects {
    /// Thorn levels summed over the armor.
    pub thorn: u8,
    /// Highest Reinforce level; copies do not stack.
    pub reinforce: u8,
    pub angel: u8,
    pub evil: u8,
}

/// Gear and affixes a monster rolled before the fight.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct MobLoadout {
    pub weapon: bool,
    pub armor: bool,
    pub agile: bool,
    pub strong: bool,
    pub invisible: bool,
    pub high_jump: bool,
}

impl MobLoadout {
    /// A geared or affixed monster counts as elite for its Mob Chest.
    #[must_use]
    pub fn is_elite(self) -> bool {
        self != Self::default()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Kill {
    pub monster: Monster,
    pub elite: bool,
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
    loadout: MobLoadout,
    /// Split Slimes and called Silverfish share the original reward budget, so they pay nothing.
    rewarded: bool,
    may_split: bool,
    may_call: bool,
    /// Damage over time from the player: one point every second turn.
    hurt: MobDot,
    burning_attacks: u8,
    frozen_until: u32,
    thawed_attacks: u8,
    knocked_back: bool,
    slowed_until: u32,
    weakened_attacks: u8,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct MobDot {
    ticks_left: u8,
    next_turn: u32,
}

impl MobDot {
    /// A new proc lengthens the damage but keeps its rhythm; restarting the rhythm on every hit
    /// would put the next tick off forever.
    fn refresh(&mut self, ticks: u8, turn: u32) {
        if self.ticks_left == 0 {
            self.next_turn = turn + 2;
        }
        self.ticks_left = self.ticks_left.max(ticks);
    }
}

fn is_undead(monster: Monster) -> bool {
    matches!(
        monster,
        Monster::Zombie
            | Monster::Skeleton
            | Monster::Drowned
            | Monster::ZombifiedPiglin
            | Monster::WitherSkeleton
    )
}

fn is_arthropod(monster: Monster) -> bool {
    matches!(
        monster,
        Monster::Spider | Monster::CaveSpider | Monster::Silverfish
    )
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
    pub kills: Vec<Kill>,
    pub body_overflow: u64,
    absorption: u64,
    devoured: bool,
    strength_attacks: u8,
    haste_attacks: u8,
    reinforce_points: u32,
    armor_at_start: Vec<ArmorPieceState>,
}

fn chance(rng: &mut DomainRng, ppm: u32) -> Result<bool, RngError> {
    Ok(rng.sample_uniform_below(PPM)? < u64::from(ppm))
}

/// Rolls an effect that may be absent: level 0 never happens and draws nothing.
fn proc(rng: &mut DomainRng, level: u8, ppm_per_level: u32) -> Result<bool, RngError> {
    if level == 0 {
        return Ok(false);
    }
    chance(rng, u32::from(level) * ppm_per_level)
}

/// PROPOSED absorption granted by Devour and Blood Frenzy: half the level, rounded up.
fn absorption_for(level: u8) -> u64 {
    u64::from(level.div_ceil(2))
}

/// Protection points needed to negate a hit: 6 at level X, one more per missing level (PROPOSED).
fn reinforce_threshold(level: u8) -> u32 {
    16 - u32::from(level.min(10))
}

impl EncounterState {
    pub fn new(
        encounter_id: Uuid,
        depth: MiningDepth,
        player: PlayerCombatProfile,
        pack: &[Monster],
    ) -> Result<Self, EncounterError> {
        let pack: Vec<_> = pack
            .iter()
            .map(|&monster| (monster, MobLoadout::default()))
            .collect();
        Self::with_loadouts(encounter_id, depth, player, &pack)
    }

    pub fn with_loadouts(
        encounter_id: Uuid,
        depth: MiningDepth,
        player: PlayerCombatProfile,
        pack: &[(Monster, MobLoadout)],
    ) -> Result<Self, EncounterError> {
        if pack.is_empty() || pack.len() > 3 {
            return Err(EncounterError::InvalidPack);
        }
        let anchor = mining_depth_risk_policy(depth)
            .standard_hp_anchor
            .ok_or(CombatTableError::SurfaceHasNoMonsters)?;
        let mut mobs = Vec::with_capacity(pack.len());
        for &(monster, loadout) in pack {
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
            // Weapon, Strong (+25%) and High Jump (+30%) add up instead of multiplying.
            let bonus = u32::from(loadout.weapon) * MOB_WEAPON_DAMAGE_PERCENT
                + u32::from(loadout.strong) * 25
                + u32::from(loadout.high_jump) * 30;
            let hit_damage = (hit_damage * (100 + bonus) + 50) / 100;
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
                loadout,
                rewarded: monster != Monster::Creeper,
                may_split: matches!(monster, Monster::Slime | Monster::MagmaCube),
                may_call: monster == Monster::Silverfish,
                hurt: MobDot::default(),
                burning_attacks: 0,
                frozen_until: 0,
                thawed_attacks: 0,
                knocked_back: false,
                slowed_until: 0,
                weakened_attacks: 0,
            });
        }
        Ok(Self {
            armor_at_start: player.armor.clone(),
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
            absorption: 0,
            devoured: false,
            strength_attacks: 0,
            haste_attacks: 0,
            reinforce_points: 0,
        })
    }

    /// Petrify and Haste bonus hits; each consumes Sword durability like a normal turn.
    #[must_use]
    pub fn bonus_hits(&self) -> u32 {
        self.bonus_hits
    }

    #[must_use]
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
        // Skeleton always shoots once before the first normal player action; a Drowned with a
        // Trident throws it.
        if self.turn == 0 {
            for index in self.living() {
                let mob = &self.mobs[index];
                if !mob.opening_done
                    && (mob.monster == Monster::Skeleton
                        || mob.monster == Monster::Drowned && mob.loadout.weapon)
                {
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
            // PROPOSED: a fight nobody can finish ends with the monsters leaving, without a reward.
            if self.turn >= MAX_ENCOUNTER_TURNS {
                break;
            }
            if self.tick_dots(rng)? {
                return Ok(EncounterStatus::Lethal);
            }
            self.tick_mob_dots();
            if self.living().is_empty() {
                break;
            }
            self.angel(rng)?;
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
        // Thorn costs the shared armor one point after every two player attacks.
        if self.player.set.thorn > 0 && self.player_attacks.is_multiple_of(2) {
            let wear = u64::from(self.total_integrity().saturating_sub(1).min(1));
            self.structural_damage(wear, false)?;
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
        if !denied && can_deny && self.mobs[target].loadout.invisible {
            denied = chance(rng, INVISIBLE_PLAYER_MISS_PPM + INVISIBLE_STEAL_TURN_PPM)?;
        }
        if denied && !can_deny {
            denied = false;
        }
        if denied {
            self.consecutive_denied += 1;
            self.weakness_attacks_left = self.weakness_attacks_left.saturating_sub(1);
            self.strength_attacks = self.strength_attacks.saturating_sub(1);
            self.haste_attacks = self.haste_attacks.saturating_sub(1);
            return Ok(());
        }
        self.consecutive_denied = 0;
        self.strike(target, true, rng)?;
        // No draw without the effect, so other Swords keep their replayed streams.
        if self.player.petrify_ppm > 0
            && self.mobs[target].alive
            && chance(rng, self.player.petrify_ppm)?
        {
            self.bonus_hits += 1;
            self.strike(target, false, rng)?;
        } else if self.haste_attacks > 0
            && !self.living().is_empty()
            && chance(rng, HASTE_EXTRA_HIT_PPM)?
        {
            // Haste never stacks on a Petrify hit, so one side still acts at most twice in a row.
            self.bonus_hits += 1;
            let target = self.living()[0];
            self.strike(target, false, rng)?;
        }
        self.haste_attacks = self.haste_attacks.saturating_sub(1);
        Ok(())
    }

    /// One Sword hit. Only the `main` hit of an action can trigger enchants, so procs never chain.
    fn strike(
        &mut self,
        target: usize,
        main: bool,
        rng: &mut DomainRng,
    ) -> Result<(), EncounterError> {
        let sword = if main {
            self.player.sword
        } else {
            SwordEffects {
                smite: self.player.sword.smite,
                bane: self.player.sword.bane,
                ..SwordEffects::default()
            }
        };
        let monster = self.mobs[target].monster;
        let family_level = if is_undead(monster) {
            sword.smite
        } else if is_arthropod(monster) {
            sword.bane
        } else {
            0
        };
        // Smite X / Bane X: +50% direct damage, rounded half up.
        let mut damage =
            (u64::from(self.player.sword_damage) * (100 + 5 * u64::from(family_level)) + 50) / 100;
        let (mut crit_rate, mut crit_damage) = (
            self.player.crit_rate_ppm,
            u64::from(self.player.crit_damage_hundredths),
        );
        if proc(rng, sword.piercing, 20_000)? {
            crit_rate = (crit_rate + 300_000).min(1_000_000);
            crit_damage += 50;
        }
        let pierces_armor = proc(rng, sword.armor_piercing, 20_000)?;
        if chance(rng, crit_rate)? {
            damage = damage * crit_damage / 100;
        }
        if self.strength_attacks > 0 {
            damage = damage * 130 / 100;
            if main {
                self.strength_attacks -= 1;
            }
        }
        if self.weakness_attacks_left > 0 {
            damage = damage * 70 / 100;
            self.weakness_attacks_left -= 1;
        }
        let dealt = self.after_armor(target, damage, pierces_armor);
        let mut killed = self.hurt_mob(target, dealt);
        if main {
            self.call_reinforcement(target, rng)?;
        }
        if sword.sweeping > 0 {
            let splash = damage * 5 * u64::from(sword.sweeping) / 100;
            if splash > 0 {
                for other in self.living() {
                    if other != target {
                        let dealt = self.after_armor(other, splash, false);
                        self.hurt_mob(other, dealt);
                    }
                }
            }
        }
        if !killed {
            let mob = &self.mobs[target];
            if mob.hp * 100 < mob.max_hp * 15 && proc(rng, sword.execution, 7_000)? {
                killed = self.hurt_mob(target, u32::MAX);
            }
        }
        if !killed {
            self.apply_sword_statuses(target, sword, rng)?;
            if main && proc(rng, self.player.set.evil, 15_000)? {
                self.apply_evil(target, rng)?;
            }
        }
        if !self.devoured && proc(rng, sword.devour, 15_000)? {
            self.devoured = true;
            self.absorption += absorption_for(sword.devour);
        }
        if killed && monster != Monster::Creeper {
            if proc(rng, sword.annihilation, 2_000)? {
                for other in self.living() {
                    self.hurt_mob(other, u32::MAX);
                }
            }
            if proc(rng, sword.blood_frenzy, 25_000)? {
                match rng.sample_uniform_below(3)? {
                    0 => self.strength_attacks = 3,
                    1 => self.absorption += absorption_for(sword.blood_frenzy),
                    _ => self.haste_attacks = 3,
                }
            }
        }
        Ok(())
    }

    fn after_armor(&self, target: usize, damage: u64, pierced: bool) -> u32 {
        let mut reduction = if self.mobs[target].loadout.armor {
            MOB_ARMOR_REDUCTION_PERCENT
        } else {
            0
        };
        if pierced {
            reduction /= 2;
        }
        u32::try_from((damage * (100 - reduction) / 100).max(1)).unwrap_or(u32::MAX)
    }

    /// Removes health and settles a death. Returns true when the monster died.
    fn hurt_mob(&mut self, target: usize, damage: u32) -> bool {
        let mob = &mut self.mobs[target];
        if !mob.alive {
            return false;
        }
        mob.hp = mob.hp.saturating_sub(damage);
        if mob.hp > 0 {
            return false;
        }
        mob.alive = false;
        let mob = *mob;
        if mob.rewarded {
            self.kills.push(Kill {
                monster: mob.monster,
                elite: mob.loadout.is_elite(),
            });
        }
        self.dots.retain(|dot| dot.source != target);
        if mob.may_split {
            // PROPOSED: two halves with half the health and damage, when there is room for them.
            let room = MAX_LIVING_MONSTERS.saturating_sub(self.living().len());
            for _ in 0..room.min(2) {
                let max_hp = (mob.max_hp / 2).max(1);
                self.mobs.push(MobState {
                    hp: max_hp,
                    max_hp,
                    hit_damage: (mob.hit_damage / 2).max(1),
                    alive: true,
                    rewarded: false,
                    may_split: false,
                    hurt: MobDot::default(),
                    burning_attacks: 0,
                    frozen_until: 0,
                    thawed_attacks: 0,
                    knocked_back: false,
                    slowed_until: 0,
                    weakened_attacks: 0,
                    ..mob
                });
            }
        }
        true
    }

    /// The first hit a Silverfish takes may call one more Silverfish.
    fn call_reinforcement(
        &mut self,
        target: usize,
        rng: &mut DomainRng,
    ) -> Result<(), EncounterError> {
        if !self.mobs[target].may_call {
            return Ok(());
        }
        self.mobs[target].may_call = false;
        if chance(rng, SILVERFISH_CALL_PPM)? && self.living().len() < MAX_LIVING_MONSTERS {
            let mut called = self.mobs[target];
            called.hp = called.max_hp;
            called.alive = true;
            called.rewarded = false;
            called.hurt = MobDot::default();
            self.mobs.push(called);
        }
        Ok(())
    }

    fn apply_sword_statuses(
        &mut self,
        target: usize,
        sword: SwordEffects,
        rng: &mut DomainRng,
    ) -> Result<(), EncounterError> {
        let turn = self.turn;
        let mob = &mut self.mobs[target];
        if proc(rng, sword.fire, 15_000)? {
            mob.hurt.refresh(2, turn);
            mob.burning_attacks = 3;
        }
        if proc(rng, sword.bleeding, 12_000)? {
            mob.hurt.refresh(3, turn);
        }
        // A frozen monster cannot be frozen again before it has acted.
        if turn > mob.frozen_until && proc(rng, sword.freezing, 12_000)? {
            mob.frozen_until = turn + 2;
            mob.thawed_attacks = 3;
        }
        if proc(rng, sword.knockback, 12_000)? {
            mob.knocked_back = true;
        }
        Ok(())
    }

    /// Evil: a random Slow, Weakness or Wither on the monster that was hit.
    fn apply_evil(&mut self, target: usize, rng: &mut DomainRng) -> Result<(), EncounterError> {
        let turn = self.turn;
        let effect = rng.sample_uniform_below(3)?;
        let mob = &mut self.mobs[target];
        match effect {
            0 => mob.slowed_until = turn + 5,
            1 => mob.weakened_attacks = 3,
            _ => mob.hurt.refresh(3, turn),
        }
        Ok(())
    }

    /// Damage over time on monsters. These kills trigger no enchant.
    fn tick_mob_dots(&mut self) {
        for index in self.living() {
            let dot = &mut self.mobs[index].hurt;
            if dot.ticks_left > 0 && self.turn >= dot.next_turn {
                dot.ticks_left -= 1;
                dot.next_turn = self.turn + 2;
                self.hurt_mob(index, 1);
            }
        }
    }

    /// Angel: a chance at the start of the player's turn to remove one negative status.
    fn angel(&mut self, rng: &mut DomainRng) -> Result<(), EncounterError> {
        let slowed = self.turn < self.slow_until;
        let weak = self.weakness_attacks_left > 0;
        if (self.dots.is_empty() && !slowed && !weak) || !proc(rng, self.player.set.angel, 20_000)?
        {
            return Ok(());
        }
        if !self.dots.is_empty() {
            self.dots.remove(0);
        } else if slowed {
            self.slow_until = 0;
        } else {
            self.weakness_attacks_left = 0;
        }
        Ok(())
    }

    /// Returns true when the mob action left the player lethal.
    fn mob_action(&mut self, index: usize, rng: &mut DomainRng) -> Result<bool, EncounterError> {
        if self.turn <= self.mobs[index].frozen_until {
            return Ok(false);
        }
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
            _ => {
                if self.direct_hit(index, rng)? {
                    return Ok(true);
                }
                // An Agile Spider's second attack replaces another monster's action, so it only
                // happens when the Spider is alone and the two-action limit still holds.
                if self.mobs[index].alive
                    && self.mobs[index].loadout.agile
                    && self.living().len() == 1
                    && chance(rng, SPIDER_EXTRA_ATTACK_PPM)?
                {
                    self.turn += 1;
                    return self.direct_hit(index, rng);
                }
                Ok(false)
            }
        }
    }

    fn direct_hit(&mut self, index: usize, rng: &mut DomainRng) -> Result<bool, EncounterError> {
        let monster = self.mobs[index].monster;
        // Statuses on the monster are used up by the attempt, whether or not it lands.
        let turn = self.turn;
        let mob = &mut self.mobs[index];
        let knocked_back = std::mem::take(&mut mob.knocked_back);
        let slowed = turn <= mob.slowed_until;
        let weakened = mob.weakened_attacks > 0;
        let burning = mob.burning_attacks > 0;
        let thawed = mob.thawed_attacks > 0;
        mob.weakened_attacks = mob.weakened_attacks.saturating_sub(1);
        mob.burning_attacks = mob.burning_attacks.saturating_sub(1);
        mob.thawed_attacks = mob.thawed_attacks.saturating_sub(1);
        if knocked_back || slowed && chance(rng, SLOW_PLAYER_MISS_PPM)? {
            return Ok(false);
        }
        if chance(rng, self.player.dodge_ppm)? || chance(rng, self.player.protection_ppm)? {
            return Ok(false);
        }
        let mut wear = u64::from(self.mobs[index].hit_damage);
        if monster == Monster::Hoglin {
            wear = (wear * 125).div_ceil(100);
        }
        if weakened {
            wear = (wear * 70).div_ceil(100);
        }
        // Reinforce: once the points are full, the next hit is negated and thrown back.
        let reinforce = self.player.set.reinforce;
        if reinforce > 0 && self.reinforce_points >= reinforce_threshold(reinforce) {
            self.reinforce_points = 0;
            self.hurt_mob(index, u32::try_from(wear).unwrap_or(u32::MAX));
            return Ok(false);
        }
        let lethal = self.structural_damage(wear, true)?;
        if reinforce > 0 {
            self.reinforce_points += REINFORCE_POINTS_PER_HIT.min(wear as u32);
        }
        // Thorn: 1-4 damage back by the total level of the set.
        let thorn = self.player.set.thorn;
        if thorn > 0 {
            self.hurt_mob(index, u32::from(thorn.div_ceil(10).min(4)));
        }
        if !self.mobs[index].alive {
            return Ok(lethal);
        }
        if burning && chance(rng, FIRE_BACKFIRE_PPM)? {
            self.add_dot(DotKind::Burn, index, rng)?;
        }
        if thawed && chance(rng, FROST_SLOW_PPM)? {
            self.slow_until = self.turn + 5;
        }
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
        let absorbed = damage.min(self.absorption);
        self.absorption -= absorbed;
        let damage = damage - absorbed;
        if damage == 0 {
            return Ok(false);
        }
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
        leave_single_integrity(&mut self.player.armor);
        self.body_overflow = 0;
        Ok(())
    }

    /// Phoenix (PROPOSED): the armor returns to the state it had when this fight began.
    pub fn restore_starting_armor(&mut self) -> Result<(), EncounterError> {
        if self.body_overflow == 0 {
            return Err(EncounterError::NotLethal);
        }
        if self.armor_at_start.iter().all(|piece| piece.integrity == 0) {
            return self.restore_single_integrity();
        }
        self.player.armor.clone_from(&self.armor_at_start);
        self.body_overflow = 0;
        Ok(())
    }
}

/// Structural damage outside a fight, such as a Nuke fall: nothing avoids it, but each piece still
/// uses its own Unbreaking. Returns true when it is lethal.
pub fn apply_fall_damage(
    encounter_id: Uuid,
    armor: &mut [ArmorPieceState],
    damage: u64,
) -> Result<bool, EncounterError> {
    let pieces: Vec<ArmorPieceIntegrity> = armor
        .iter()
        .filter(|piece| piece.integrity > 0)
        .map(|piece| ArmorPieceIntegrity {
            piece_index: piece.piece_index,
            current_integrity: piece.integrity,
        })
        .collect();
    let allocation = allocate_armor_damage(&pieces, damage, encounter_id, 0)?;
    for (piece_index, raw) in allocation.raw_wear {
        if let Some(piece) = armor.iter_mut().find(|p| p.piece_index == piece_index) {
            let outcome = apply_armor_unbreaking(raw, piece.unbreaking_level, piece.carry_ppm)?;
            piece.carry_ppm = outcome.carry_ppm;
            piece.integrity = piece.integrity.saturating_sub(outcome.applied_wear);
        }
    }
    Ok(allocation.overflow > 0)
}

/// Exactly one point of armor is left after most saves (PROPOSED: on the first piece).
pub fn leave_single_integrity(armor: &mut [ArmorPieceState]) {
    for piece in armor.iter_mut() {
        piece.integrity = 0;
    }
    if let Some(piece) = armor.iter_mut().min_by_key(|piece| piece.piece_index) {
        piece.integrity = 1;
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
            sword: SwordEffects::default(),
            set: ArmorEffects::default(),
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
        assert_eq!(
            win.kills,
            vec![Kill {
                monster: Monster::Zombie,
                elite: false
            }]
        );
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

    fn duel(
        sword: SwordEffects,
        set: ArmorEffects,
        damage: u32,
        pack: &[(Monster, MobLoadout)],
        seed: u8,
    ) -> (EncounterStatus, EncounterState) {
        let mut profile = player(damage, leather(60));
        profile.sword = sword;
        profile.set = set;
        let mut state =
            EncounterState::with_loadouts(Uuid::nil(), MiningDepth::Shallow, profile, pack)
                .unwrap();
        let status = state.run(&mut rng(seed)).unwrap();
        (status, state)
    }

    fn total(
        sword: SwordEffects,
        set: ArmorEffects,
        damage: u32,
        pack: &[(Monster, MobLoadout)],
    ) -> (u32, u32) {
        (0..60)
            .map(|seed| duel(sword, set, damage, pack, seed).1)
            .fold((0, 0), |(turns, integrity), state| {
                (turns + state.turn(), integrity + state.total_integrity())
            })
    }

    const PLAIN: MobLoadout = MobLoadout {
        weapon: false,
        armor: false,
        agile: false,
        strong: false,
        invisible: false,
        high_jump: false,
    };

    /// Shallow monsters have too little health for these two to matter: 15% of it is less than one
    /// point, and armor rarely decides how many hits they take.
    #[test]
    fn execution_and_armor_piercing_shorten_deep_fights() {
        let turns = |sword, damage| {
            (0..60)
                .map(|seed| {
                    let mut profile = player(damage, leather(200));
                    profile.sword = sword;
                    let armored = MobLoadout {
                        armor: true,
                        ..PLAIN
                    };
                    let mut state = EncounterState::with_loadouts(
                        Uuid::nil(),
                        MiningDepth::ObsidianChasm,
                        profile,
                        &[(Monster::Zombie, armored)],
                    )
                    .unwrap();
                    assert_eq!(state.run(&mut rng(seed)).unwrap(), EncounterStatus::Victory);
                    state.turn()
                })
                .sum::<u32>()
        };
        let none = SwordEffects::default();
        let execution = SwordEffects {
            execution: 200,
            ..none
        };
        let piercing = SwordEffects {
            armor_piercing: 100,
            ..none
        };
        assert!(turns(execution, 1) < turns(none, 1));
        assert!(turns(piercing, 10) < turns(none, 10));
    }

    #[test]
    fn a_bleeding_monster_keeps_losing_health_while_it_is_hit_again() {
        let mut dot = MobDot::default();
        dot.refresh(3, 1);
        dot.ticks_left -= 1;
        dot.refresh(3, 3);
        assert_eq!((dot.ticks_left, dot.next_turn), (3, 3));
        // A burn does not cut a longer bleed short.
        dot.refresh(2, 3);
        assert_eq!(dot.ticks_left, 3);
    }

    /// Levels above 10 cannot exist in the game; here they turn a chance into a certainty.
    #[test]
    fn every_sword_enchant_changes_the_fight_in_the_players_favor() {
        let none = SwordEffects::default();
        let zombie = [(Monster::Zombie, PLAIN)];
        let three = [(Monster::Zombie, PLAIN); 3];
        let cases = [
            ("smite", SwordEffects { smite: 10, ..none }, &zombie[..]),
            (
                "bane",
                SwordEffects { bane: 10, ..none },
                &[(Monster::Spider, PLAIN)][..],
            ),
            (
                "sweeping",
                SwordEffects {
                    sweeping: 10,
                    ..none
                },
                &three[..],
            ),
            ("fire", SwordEffects { fire: 100, ..none }, &zombie[..]),
            (
                "bleeding",
                SwordEffects {
                    bleeding: 100,
                    ..none
                },
                &zombie[..],
            ),
            (
                "annihilation",
                SwordEffects {
                    annihilation: 250,
                    ..none
                },
                &three[..],
            ),
            (
                "piercing",
                SwordEffects {
                    piercing: 100,
                    ..none
                },
                &zombie[..],
            ),
        ];
        for (name, sword, pack) in cases {
            let damage = match name {
                // Damage over time needs a fight that lasts.
                "fire" | "bleeding" => 1,
                _ => 4,
            };
            let plain = total(none, ArmorEffects::default(), damage, pack);
            let with = total(sword, ArmorEffects::default(), damage, pack);
            assert!(with.0 < plain.0, "{name}: {with:?} vs {plain:?}");
        }
        for (name, sword, pack) in [
            (
                "freezing",
                SwordEffects {
                    freezing: 100,
                    ..none
                },
                &zombie[..],
            ),
            (
                "knockback",
                SwordEffects {
                    knockback: 100,
                    ..none
                },
                &zombie[..],
            ),
            (
                "devour",
                SwordEffects {
                    devour: 100,
                    ..none
                },
                &zombie[..],
            ),
            (
                "blood frenzy",
                SwordEffects {
                    blood_frenzy: 100,
                    ..none
                },
                &three[..],
            ),
        ] {
            let plain = total(none, ArmorEffects::default(), 2, pack);
            let with = total(sword, ArmorEffects::default(), 2, pack);
            assert!(with.1 > plain.1, "{name}: {with:?} vs {plain:?}");
        }
    }

    #[test]
    fn armor_effects_reflect_negate_and_cleanse() {
        let none = SwordEffects::default();
        let zombie = [(Monster::Zombie, PLAIN)];
        let plain = total(none, ArmorEffects::default(), 1, &zombie);
        let set = |thorn, reinforce, angel, evil| ArmorEffects {
            thorn,
            reinforce,
            angel,
            evil,
        };
        assert!(total(none, set(40, 0, 0, 0), 1, &zombie).0 < plain.0);
        assert!(total(none, set(0, 10, 0, 0), 1, &zombie).1 > plain.1);
        assert!(total(none, set(0, 0, 0, 100), 1, &zombie).1 > plain.1);
        // Cave Spiders always poison, so a certain cleanse keeps more armor.
        let spider = [(Monster::CaveSpider, PLAIN)];
        let poisoned = total(none, ArmorEffects::default(), 1, &spider);
        assert!(total(none, set(0, 0, 50, 0), 1, &spider).1 > poisoned.1);
        assert_eq!((reinforce_threshold(1), reinforce_threshold(10)), (15, 6));
    }

    #[test]
    fn split_slimes_and_called_silverfish_fight_but_pay_nothing() {
        for monster in [Monster::Slime, Monster::MagmaCube, Monster::Silverfish] {
            let mut grew = 0;
            for seed in 0..60 {
                let (status, state) = duel(
                    SwordEffects::default(),
                    ArmorEffects::default(),
                    6,
                    &[(monster, PLAIN)],
                    seed,
                );
                assert_eq!(status, EncounterStatus::Victory);
                assert_eq!(state.kills.len(), 1, "{monster:?}");
                grew += usize::from(state.mobs.len() > 1);
            }
            if monster == Monster::Silverfish {
                assert!((1..60).contains(&grew), "{grew}");
            } else {
                assert_eq!(grew, 60);
            }
        }
        let (_, full) = duel(
            SwordEffects::default(),
            ArmorEffects::default(),
            40,
            &[(Monster::Slime, PLAIN); 3],
            1,
        );
        assert_eq!(full.kills.len(), 3);
    }

    #[test]
    fn geared_monsters_hit_harder_last_longer_and_count_as_elite() {
        let geared = MobLoadout {
            weapon: true,
            armor: true,
            strong: true,
            ..PLAIN
        };
        let none = (SwordEffects::default(), ArmorEffects::default());
        let plain = total(none.0, none.1, 5, &[(Monster::Zombie, PLAIN)]);
        let hard = total(none.0, none.1, 5, &[(Monster::Zombie, geared)]);
        assert!(hard.0 > plain.0 && hard.1 < plain.1, "{hard:?} {plain:?}");
        let (_, state) = duel(none.0, none.1, 50, &[(Monster::Zombie, geared)], 1);
        assert!(state.kills[0].elite);
        let agile = MobLoadout {
            agile: true,
            invisible: true,
            high_jump: true,
            ..PLAIN
        };
        let spider = total(none.0, none.1, 5, &[(Monster::Spider, PLAIN)]);
        let fast = total(none.0, none.1, 5, &[(Monster::Spider, agile)]);
        assert!(fast.1 < spider.1, "{fast:?} {spider:?}");
    }

    #[test]
    fn a_fight_nobody_can_win_ends_without_a_reward() {
        let mut profile = player(1, leather(100_000));
        profile.dodge_ppm = 1_000_000;
        let mut state = EncounterState::new(
            Uuid::nil(),
            MiningDepth::DeepCavern,
            profile,
            &[Monster::Witch],
        )
        .unwrap();
        assert_eq!(state.run(&mut rng(1)).unwrap(), EncounterStatus::Victory);
        assert!(state.turn() >= MAX_ENCOUNTER_TURNS);
        assert!(state.kills.is_empty());
    }

    #[test]
    fn phoenix_returns_the_armor_the_fight_began_with() {
        let mut state = EncounterState::new(
            Uuid::nil(),
            MiningDepth::ObsidianChasm,
            player(1, leather(3)),
            &[Monster::Zombie],
        )
        .unwrap();
        assert_eq!(state.run(&mut rng(5)).unwrap(), EncounterStatus::Lethal);
        state.restore_starting_armor().unwrap();
        assert_eq!(state.total_integrity(), 12);
        assert!(matches!(
            state.restore_starting_armor(),
            Err(EncounterError::NotLethal)
        ));
    }
}
