//! Pure encounter phase of a manual `/mine` expedition (Mining v1 + Combat v1).
//!
//! Draws up to two encounter events (spec §77.9), builds packs, runs the encounter engine, resolves
//! survival and aggregates kill rewards from per-operation RNG domains. No database access: the
//! caller persists armor wear, rewards, death settlement and the single ledger leg.
//! Threat Signature (Spec §77.7) raises event, pack and gear chances for overpowered players. The
//! spec does not number its two reference values, so `threat_signature` proposes them.

use graphite_core::{DomainRng, OperationId, RngError, RootSeed};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;

use crate::protection_chance_ppm;
use crate::{
    ArmorEffects, ArmorPieceState, ChestFamily, ChestGood, ChestGrade, ChestPrices,
    CombatTableError, EncounterError, EncounterState, EncounterStatus, Kill, KillRewardError,
    LootDrop, MINING_NUKE_COLLAPSE_PROBABILITY_DENOMINATOR,
    MINING_NUKE_COLLAPSE_PROBABILITY_NUMERATOR, MONSTER_KILL_ACCOUNT_XP_CAP_PER_EXPEDITION,
    MiningDepth, MobChestError, MobLoadout, Monster, PlayerCombatProfile, SurvivalContext,
    SurvivalFamily, SurvivalResolution, SwordEffects, apply_fall_damage, encounter_pool,
    leave_single_integrity, mining_depth_risk_policy, mining_nuke_collapse_policy,
    monster_kill_aexp, pack_budget_hundredths, resolve_chest_entry, resolve_lethal_state,
    roll_kill_reward,
};

/// PROPOSED conversion of an Activity-EXP chest budget (Money-equivalent units) into AEXP.
pub const CHEST_AEXP_MONEY_PER_POINT: u64 = 10;
/// PROPOSED player combat stats while only starter gear is supported.
pub const STARTER_CRIT_RATE_PPM: u32 = 50_000;
pub const STARTER_CRIT_DAMAGE_HUNDREDTHS: u32 = 150;

#[derive(Debug, Error)]
pub enum ExpeditionCombatError {
    #[error(transparent)]
    Rng(#[from] RngError),
    #[error(transparent)]
    Encounter(#[from] EncounterError),
    #[error(transparent)]
    Table(#[from] CombatTableError),
    #[error(transparent)]
    Reward(#[from] KillRewardError),
    #[error(transparent)]
    Chest(#[from] MobChestError),
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub enum ManualMiningOutcome {
    #[default]
    Settled,
    TrueDeath,
    /// A Totem saved the player, who left at once: alive, but without the trip's loot.
    Escaped,
    /// Guardian kept gear and bags, but the trip's loot is lost and all equipped gear is Broken.
    GuardianSaved,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ManualMiningEncounterV1 {
    pub monsters: Vec<String>,
    pub kills: u8,
    pub turns: u32,
    /// Gold Sword Petrify bonus hits (extra durability wear).
    #[serde(default)]
    pub bonus_hits: u32,
    pub player_died: bool,
}

/// Spec crit table: 5% + 0.3N + 0.01N² through +30 (23%), then PROPOSED straight on to 35% at +50.
fn crit_rate_ppm(level: u64) -> u32 {
    let level = u32::try_from(level.min(50)).expect("at most 50");
    let curve = level.min(30);
    STARTER_CRIT_RATE_PPM + 3_000 * curve + 100 * curve * curve + 6_000 * (level - curve)
}

/// Spec crit table: 150% + 1.5N + 0.05N² through +30 (240%), rounded half-up, then PROPOSED straight
/// on to 300% at +50.
fn crit_damage_hundredths(level: u64) -> u32 {
    let level = u32::try_from(level.min(50)).expect("at most 50");
    let curve = level.min(30);
    STARTER_CRIT_DAMAGE_HUNDREDTHS + (30 * curve + curve * curve + 10) / 20 + 3 * (level - curve)
}

pub(crate) const SOULBIND_RUNE_KEY: &str = "rune.soulbind";

/// Survival sources the player brought. At most one enchant family is active (Spec §35).
#[derive(Clone, Copy, Debug, Default)]
pub struct SurvivalKit {
    /// Nine Life levels summed over unbroken armor.
    pub nine_life: u8,
    pub phoenix: bool,
    pub guardian: u8,
    /// Totems in the Item Bag.
    pub totems: u32,
    /// Leave the mine after a Totem save instead of fighting on.
    pub escape_after_totem: bool,
}

/// What the survival layers used up.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct SurvivalUse {
    pub nine_life: bool,
    pub phoenix: bool,
    pub guardian: bool,
    pub totems: u32,
}

/// Enchants that change which monsters appear.
#[derive(Clone, Copy, Debug, Default)]
pub struct EncounterBias {
    pub cat: u8,
    pub dog: u8,
    pub shadow_walker: u8,
}

#[derive(Clone, Copy, Debug)]
pub struct KitInput {
    pub sword_damage: u32,
    /// +N of the Sword, at most +20; drives crit rate and crit damage.
    pub sword_level: u64,
    /// Gold Sword.
    pub petrify: bool,
    /// Protection levels summed over unbroken armor at expedition start.
    pub protection_levels: u32,
    /// Dodge X on Leggings: +15 percentage points.
    pub dodge_level: u8,
    pub sword: SwordEffects,
    pub set: ArmorEffects,
    pub bias: EncounterBias,
    pub survival: SurvivalKit,
    /// Blocks a Nuke blew up at the start of this trip.
    pub nuke_blast: Option<u32>,
    /// Average blocks a minute with the current Pickaxe and cooldown.
    pub blocks_per_minute: u32,
    pub armor: [Option<ArmorPieceState>; 4],
}

#[derive(Clone, Debug)]
pub struct ExpeditionCombat {
    pub outcome: ManualMiningOutcome,
    pub encounters: Vec<ManualMiningEncounterV1>,
    /// Killed monsters with their pack size, in kill order.
    pub kills: Vec<(Kill, u8)>,
    pub survival: SurvivalUse,
    /// Where the fights took place: one depth deeper after a cave collapse.
    pub depth: MiningDepth,
    /// Threat Signature, 0-100.
    pub threat: u8,
    /// Final armor integrity per piece index.
    pub armor_after: Vec<ArmorPieceState>,
}

fn chance_bps(rng: &mut DomainRng, bps: u16) -> Result<bool, RngError> {
    Ok(rng.sample_uniform_below(10_000)? < u64::from(bps))
}

fn solo_only(monster: Monster) -> bool {
    matches!(monster, Monster::Witch | Monster::Ghast)
}

/// Weapon, armor and enchant/affix chances in percent by depth. The spec has no Nether rows, so
/// the Nether keeps the Obsidian Chasm row (PROPOSED).
const fn gear_chances(depth: MiningDepth) -> (u64, u64, u64) {
    match depth.index() {
        0 => (0, 0, 0),
        1 => (2, 0, 0),
        2 | 3 => (6, 2, 1),
        4 | 5 => (12, 6, 2),
        6 | 7 => (20, 12, 5),
        8 | 9 => (30, 22, 9),
        _ => (45, 35, 15),
    }
}

/// PROPOSED: humanoid monsters can hold a weapon and wear armor, and an enchanted one hits 25%
/// harder. Spiders roll each of their four affixes on its own.
fn roll_loadout(
    rng: &mut DomainRng,
    depth: MiningDepth,
    monster: Monster,
    threat: u8,
) -> Result<MobLoadout, RngError> {
    let (weapon, armor, affix) = gear_chances(depth);
    // Threat multiplies each chance by up to 1.5.
    let mut roll = |percent: u64| {
        Ok::<_, RngError>(rng.sample_uniform_below(20_000)? < percent * (200 + u64::from(threat)))
    };
    Ok(match monster {
        Monster::Spider => MobLoadout {
            agile: roll(affix)?,
            strong: roll(affix)?,
            invisible: roll(affix)?,
            high_jump: roll(affix)?,
            ..MobLoadout::default()
        },
        Monster::Zombie
        | Monster::Skeleton
        | Monster::Drowned
        | Monster::ZombifiedPiglin
        | Monster::Piglin
        | Monster::WitherSkeleton
        | Monster::PiglinBrute => MobLoadout {
            weapon: roll(weapon)?,
            armor: roll(armor)?,
            strong: roll(affix)?,
            ..MobLoadout::default()
        },
        _ => MobLoadout::default(),
    })
}

fn draw_pack(
    rng: &mut DomainRng,
    depth: MiningDepth,
    pack_two_plus_bps: u16,
    bias: EncounterBias,
) -> Result<Vec<Monster>, ExpeditionCombatError> {
    let pool = encounter_pool(depth).ok_or(CombatTableError::SurfaceHasNoMonsters)?;
    // Cat X and Dog X halve the relative weight of Creepers and Skeletons.
    let weight = |monster: Monster, percent: u8| {
        let level = match monster {
            Monster::Creeper => bias.cat,
            Monster::Skeleton => bias.dog,
            _ => 0,
        };
        u64::from(percent) * (100 - 5 * u64::from(level))
    };
    let weights: Vec<u64> = pool
        .iter()
        .map(|row| weight(row.monster, row.percent))
        .collect();
    let primary = pool[rng.sample_weighted(&weights)?].monster;
    let mut pack = vec![primary];
    if !solo_only(primary) && chance_bps(rng, pack_two_plus_bps)? {
        // 80% size 2, 20% size 3; extra members are never solo-only monsters (PROPOSED).
        let size = if rng.sample_uniform_below(100)? < 80 {
            2
        } else {
            3
        };
        let extras: Vec<(Monster, u64)> = pool
            .iter()
            .filter(|row| !solo_only(row.monster))
            .map(|row| (row.monster, weight(row.monster, row.percent)))
            .collect();
        let extra_weights: Vec<u64> = extras.iter().map(|row| row.1).collect();
        for _ in 1..size {
            pack.push(extras[rng.sample_weighted(&extra_weights)?].0);
        }
    }
    Ok(pack)
}

/// PROPOSED fall damage of a Nuke: one point per ten blocks blown up, at most ten.
pub const NUKE_BLOCKS_PER_FALL_DAMAGE: u32 = 10;

enum Save {
    /// The trip goes on with one point of armor.
    SingleIntegrity,
    /// The trip goes on with the armor from before the danger.
    StartingArmor,
    Ended(ManualMiningOutcome),
}

/// The survival layers of one trip and what they have used so far.
struct SurvivalLayers {
    kit: SurvivalKit,
    used: SurvivalUse,
    totem_saves: u8,
}

impl SurvivalLayers {
    fn new(kit: SurvivalKit) -> Self {
        Self {
            kit,
            used: SurvivalUse::default(),
            totem_saves: 0,
        }
    }

    fn save(&mut self, rng: &mut DomainRng) -> Result<Save, ExpeditionCombatError> {
        let family = if self.kit.nine_life > 0 {
            SurvivalFamily::NineLife {
                level: self.kit.nine_life,
                used_this_expedition: self.used.nine_life,
            }
        } else if self.kit.phoenix && !self.used.phoenix {
            SurvivalFamily::Phoenix
        } else if self.kit.guardian > 0 {
            SurvivalFamily::Guardian {
                level: self.kit.guardian,
            }
        } else {
            SurvivalFamily::None
        };
        let context = SurvivalContext {
            family,
            totems_in_bag: self.kit.totems - self.used.totems,
            totem_saves_used: self.totem_saves,
        };
        Ok(match resolve_lethal_state(context, rng)? {
            SurvivalResolution::NineLifeSaved => {
                self.used.nine_life = true;
                Save::SingleIntegrity
            }
            SurvivalResolution::PhoenixConsumed => {
                self.used.phoenix = true;
                Save::StartingArmor
            }
            SurvivalResolution::TotemSaved { totems_consumed } => {
                self.used.totems += u32::from(totems_consumed);
                self.totem_saves += 1;
                if self.kit.escape_after_totem {
                    Save::Ended(ManualMiningOutcome::Escaped)
                } else {
                    Save::SingleIntegrity
                }
            }
            SurvivalResolution::GuardianFallback => {
                self.used.guardian = true;
                Save::Ended(ManualMiningOutcome::GuardianSaved)
            }
            SurvivalResolution::TrueDeath => Save::Ended(ManualMiningOutcome::TrueDeath),
        })
    }
}

/// PROPOSED blocks a minute a player is expected to manage at a depth: the average roll of Copper,
/// Iron, Diamond, Obsidian and Netherite Pickaxes on the base ten-second cooldown.
const fn expected_blocks_per_minute(depth: MiningDepth) -> u64 {
    match depth.index() {
        0..=3 => 36,
        4..=6 => 48,
        7..=10 => 69,
        11..=13 => 90,
        _ => 111,
    }
}

/// PROPOSED recommended strength: a player who can kill three ordinary monsters in a row while
/// taking a hit for every blow has a Combat Power Ratio of 1.
const RECOMMENDED_KILLS: u64 = 3;

/// `round(100 * [0.65 * clamp((CPR - 1) / 2, 0, 1) + 0.35 * clamp((MTR - 1) / 2, 0, 1)])`.
#[must_use]
pub fn threat_signature(depth: MiningDepth, kit: &KitInput) -> u8 {
    const ONE: u64 = 1_000_000;
    let policy = mining_depth_risk_policy(depth);
    let (Some(hp), Some(hit)) = (policy.standard_hp_anchor, policy.base_hit) else {
        return 0;
    };
    // The part of a ratio above 1, halved and clamped, in millionths.
    let excess = |value: u64, reference: u64| {
        (value.saturating_mul(ONE) / reference.max(1))
            .saturating_sub(ONE)
            .min(2 * ONE)
            / 2
    };
    let integrity: u64 = kit
        .armor
        .iter()
        .flatten()
        .map(|piece| u64::from(piece.integrity))
        .sum();
    let combat = excess(
        u64::from(kit.sword_damage).saturating_mul(integrity),
        RECOMMENDED_KILLS * u64::from(hp) * u64::from(hit),
    );
    let mining = excess(
        u64::from(kit.blocks_per_minute),
        expected_blocks_per_minute(depth),
    );
    u8::try_from((65 * combat + 35 * mining + ONE / 2) / ONE).expect("at most 100")
}

/// Runs the whole encounter phase for a non-Surface expedition.
pub fn run_expedition_combat(
    root: RootSeed,
    operation_id: Uuid,
    depth: MiningDepth,
    kit: KitInput,
) -> Result<ExpeditionCombat, ExpeditionCombatError> {
    let operation = OperationId::from_uuid(operation_id);
    let mut armor: Vec<ArmorPieceState> = kit.armor.iter().flatten().copied().collect();
    let mut encounters = Vec::new();
    let mut kills = Vec::new();
    let mut survival = SurvivalLayers::new(kit.survival);
    let mut depth = depth;

    // A Nuke resolves first: blast, fall, then a possible collapse one depth deeper.
    if let Some(blast_blocks) = kit.nuke_blast {
        let before = armor.clone();
        let fall = u64::from(blast_blocks.div_ceil(NUKE_BLOCKS_PER_FALL_DAMAGE));
        if apply_fall_damage(operation_id, &mut armor, fall)? {
            let mut rng = DomainRng::derive(root, operation, "mining.manual.v1.nuke.survival");
            match survival.save(&mut rng)? {
                Save::SingleIntegrity => leave_single_integrity(&mut armor),
                Save::StartingArmor => armor = before,
                Save::Ended(outcome) => {
                    if outcome == ManualMiningOutcome::Escaped {
                        leave_single_integrity(&mut armor);
                    }
                    return Ok(ExpeditionCombat {
                        outcome,
                        encounters,
                        kills,
                        survival: survival.used,
                        depth,
                        threat: 0,
                        armor_after: armor,
                    });
                }
            }
        }
        if let Some(next) = mining_nuke_collapse_policy(depth).next_depth {
            let mut rng = DomainRng::derive(root, operation, "mining.manual.v1.nuke.collapse");
            if rng.sample_uniform_below(u64::from(MINING_NUKE_COLLAPSE_PROBABILITY_DENOMINATOR))?
                < u64::from(MINING_NUKE_COLLAPSE_PROBABILITY_NUMERATOR)
            {
                depth = next;
            }
        }
    }
    let policy = mining_depth_risk_policy(depth);
    let threat = threat_signature(depth, &kit);
    let mut outcome = ManualMiningOutcome::Settled;

    for event in 0_u32..2 {
        let mut chance_rng = DomainRng::derive(
            root,
            operation,
            &format!("mining.manual.v1.event.{event}.chance"),
        );
        let bps = if event == 0 {
            policy.first_event_chance_bps
        } else {
            // Threat adds up to 8 percentage points.
            policy.second_event_chance_given_first_bps + 8 * u16::from(threat)
        };
        // Shadow Walker X: 20% fewer encounters.
        let bps = u32::from(bps) * (100 - 2 * u32::from(kit.bias.shadow_walker)) / 100;
        let bps = u16::try_from(bps).expect("a reduced u16");
        if !chance_bps(&mut chance_rng, bps)? {
            break;
        }
        let mut pack_rng = DomainRng::derive(
            root,
            operation,
            &format!("mining.manual.v1.event.{event}.pack"),
        );
        let pack = draw_pack(
            &mut pack_rng,
            depth,
            // Threat adds up to 12 percentage points.
            policy.pack_two_plus_chance_given_event_bps + 12 * u16::from(threat),
            kit.bias,
        )?;
        let mut gear_rng = DomainRng::derive(
            root,
            operation,
            &format!("mining.manual.v1.event.{event}.gear"),
        );
        let geared = pack
            .iter()
            .map(|&monster| {
                Ok((
                    monster,
                    roll_loadout(&mut gear_rng, depth, monster, threat)?,
                ))
            })
            .collect::<Result<Vec<_>, RngError>>()?;
        let pack_size = u8::try_from(pack.len()).expect("pack of at most three");
        let profile = PlayerCombatProfile {
            sword_damage: kit.sword_damage,
            crit_rate_ppm: crit_rate_ppm(kit.sword_level),
            crit_damage_hundredths: crit_damage_hundredths(kit.sword_level),
            protection_ppm: protection_chance_ppm(kit.protection_levels),
            dodge_ppm: 15_000 * u32::from(kit.dodge_level),
            petrify_ppm: if kit.petrify { 80_000 } else { 0 },
            armor: armor.clone(),
            sword: kit.sword,
            set: kit.set,
        };
        let mut state = EncounterState::with_loadouts(
            Uuid::from_u128(operation_id.as_u128() ^ u128::from(event + 1)),
            depth,
            profile,
            &geared,
        )?;
        let mut fight_rng = DomainRng::derive(
            root,
            operation,
            &format!("mining.manual.v1.event.{event}.fight"),
        );
        let mut survival_rng = DomainRng::derive(
            root,
            operation,
            &format!("mining.manual.v1.event.{event}.survival"),
        );
        let mut ended = None;
        loop {
            match state.run(&mut fight_rng)? {
                EncounterStatus::Victory => break,
                EncounterStatus::Lethal => match survival.save(&mut survival_rng)? {
                    Save::SingleIntegrity => state.restore_single_integrity()?,
                    Save::StartingArmor => state.restore_starting_armor()?,
                    Save::Ended(outcome) => {
                        if outcome == ManualMiningOutcome::Escaped {
                            state.restore_single_integrity()?;
                        }
                        ended = Some(outcome);
                        break;
                    }
                },
            }
        }
        armor = state.player.armor.clone();
        let killed = u8::try_from(state.kills.len()).unwrap_or(u8::MAX);
        kills.extend(state.kills.iter().map(|&kill| (kill, pack_size)));
        encounters.push(ManualMiningEncounterV1 {
            monsters: geared
                .iter()
                .map(|(monster, loadout)| {
                    let elite = if loadout.is_elite() { "Elite " } else { "" };
                    format!("{elite}{}", crate::spaced(monster))
                })
                .collect(),
            kills: killed,
            turns: state.turn(),
            bonus_hits: state.bonus_hits(),
            player_died: ended == Some(ManualMiningOutcome::TrueDeath),
        });
        if let Some(ended) = ended {
            outcome = ended;
            break;
        }
    }
    Ok(ExpeditionCombat {
        outcome,
        encounters,
        kills,
        survival: survival.used,
        depth,
        threat,
        armor_after: armor,
    })
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct KillRewardTotals {
    pub money: i64,
    pub activity_xp: i64,
    pub account_xp: i64,
    pub drops: Vec<(String, i64)>,
    pub chest_grades: Vec<String>,
    /// Finished Enchant Books from Mob Chests: stored enchant key and level.
    pub books: Vec<(String, u8)>,
    /// New equipment from Mob Chests: definition key and Creation Roll in millionths.
    pub gear: Vec<(String, u32)>,
}

/// Aggregates every kill's reward from its own RNG domain (stable under replay).
pub fn settle_kill_rewards(
    root: RootSeed,
    operation_id: Uuid,
    depth: MiningDepth,
    looting_level: u8,
    kills: &[(Kill, u8)],
    prices: &ChestPrices,
) -> Result<KillRewardTotals, ExpeditionCombatError> {
    let operation = OperationId::from_uuid(operation_id);
    let mut totals = KillRewardTotals::default();
    let mut drops: std::collections::BTreeMap<String, i64> = std::collections::BTreeMap::new();
    for (index, &(Kill { monster, elite }, pack_size)) in kills.iter().enumerate() {
        let mut rng = DomainRng::derive(
            root,
            operation,
            &format!("mining.manual.v1.kill.{index}.reward"),
        );
        let reward = roll_kill_reward(&mut rng, monster, depth, pack_size, looting_level, elite)?;
        totals.money += i64::try_from(reward.money).unwrap_or(i64::MAX);
        // Pack dilution applies to kill AEXP exactly like Money/loot (PROPOSED reading of §77.9).
        let budget = i64::from(pack_budget_hundredths(pack_size).unwrap_or(100));
        let base = monster_kill_aexp(monster, depth);
        totals.activity_xp += ((base * budget * 2 + 100 * i64::from(pack_size))
            / (200 * i64::from(pack_size)))
        .max(1);
        for LootDrop { item_key, quantity } in reward.primary.into_iter().chain(reward.rare) {
            *drops.entry(format!("monster_loot.{item_key}")).or_insert(0) += i64::from(quantity);
        }
        if let Some(chest) = reward.chest {
            totals.chest_grades.push(format!("{:?}", chest.grade));
            for (slot, entry) in chest.entries.into_iter().enumerate() {
                match entry.family {
                    ChestFamily::Money => {
                        totals.money += i64::try_from(entry.budget).unwrap_or(i64::MAX);
                    }
                    ChestFamily::ActivityExp => {
                        totals.activity_xp +=
                            i64::try_from((entry.budget / CHEST_AEXP_MONEY_PER_POINT).max(1))
                                .unwrap_or(i64::MAX);
                    }
                    // Endgame rare-special pool: only Mythic chests issue the SoulBind Rune.
                    ChestFamily::RuneSpecial if chest.grade == ChestGrade::Mythic => {
                        *drops.entry(SOULBIND_RUNE_KEY.to_owned()).or_insert(0) += 1;
                    }
                    _ => {
                        let mut rng = DomainRng::derive(
                            root,
                            operation,
                            &format!("mining.manual.v1.kill.{index}.chest.{slot}"),
                        );
                        let paid = resolve_chest_entry(
                            &mut rng,
                            depth,
                            chest.grade,
                            entry,
                            looting_level,
                            prices,
                        )?;
                        let Some(paid) = paid else { continue };
                        totals.money += paid.money;
                        match paid.good {
                            Some((ChestGood::Stack { key }, units)) => {
                                *drops.entry(key).or_insert(0) += units;
                            }
                            Some((ChestGood::Book { enchant, level }, _)) => {
                                totals
                                    .books
                                    .push((enchant.persisted_key().to_owned(), level));
                            }
                            Some((
                                ChestGood::Gear {
                                    definition_key,
                                    roll,
                                },
                                _,
                            )) => {
                                totals.gear.push((definition_key, roll));
                            }
                            None => {}
                        }
                    }
                }
            }
        }
    }
    totals.account_xp = i64::try_from(kills.len())
        .unwrap_or(i64::MAX)
        .min(MONSTER_KILL_ACCOUNT_XP_CAP_PER_EXPEDITION);
    totals.drops = drops.into_iter().collect();
    Ok(totals)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crit_stats_match_the_spec_table() {
        for (level, rate, damage) in [
            (0, 50_000, 150),
            (5, 67_500, 159),
            (10, 90_000, 170),
            (15, 117_500, 184),
            (20, 150_000, 200),
            (30, 230_000, 240),
            (50, 350_000, 300),
            (99, 350_000, 300),
        ] {
            assert_eq!(super::crit_rate_ppm(level), rate);
            assert_eq!(super::crit_damage_hundredths(level), damage);
        }
    }

    fn kit(armor_each: u32) -> KitInput {
        let piece = |i: u8, integrity| {
            Some(ArmorPieceState {
                piece_index: i,
                integrity,
                unbreaking_level: 0,
                carry_ppm: 0,
            })
        };
        KitInput {
            sword_damage: 3,
            sword_level: 0,
            petrify: false,
            protection_levels: 0,
            dodge_level: 0,
            sword: SwordEffects::default(),
            set: ArmorEffects::default(),
            bias: EncounterBias::default(),
            survival: SurvivalKit::default(),
            nuke_blast: None,
            blocks_per_minute: 18,
            armor: [
                piece(0, armor_each),
                piece(1, armor_each),
                piece(2, armor_each),
                piece(3, armor_each),
            ],
        }
    }

    fn run(seed: u8, depth: MiningDepth, armor_each: u32) -> ExpeditionCombat {
        run_expedition_combat(
            RootSeed::from_bytes([seed; 32]),
            Uuid::from_u128(u128::from(seed) + 1),
            depth,
            kit(armor_each),
        )
        .unwrap()
    }

    #[test]
    fn replays_identically_and_never_exceeds_two_events() {
        for seed in 0..40 {
            let a = run(seed, MiningDepth::Shallow, 6);
            let b = run(seed, MiningDepth::Shallow, 6);
            assert_eq!(a.encounters, b.encounters);
            assert_eq!(a.kills, b.kills);
            assert!(a.encounters.len() <= 2);
            assert_eq!(
                a.outcome == ManualMiningOutcome::TrueDeath,
                a.encounters.last().is_some_and(|e| e.player_died)
            );
        }
    }

    #[test]
    fn surface_has_no_encounter_table() {
        let result = run_expedition_combat(
            RootSeed::from_bytes([1; 32]),
            Uuid::nil(),
            MiningDepth::Surface,
            kit(5),
        );
        assert!(result.is_err() || result.unwrap().encounters.is_empty());
    }

    #[test]
    fn event_rate_matches_the_depth_table_and_unarmored_players_die_more() {
        let policy = mining_depth_risk_policy(MiningDepth::Shallow);
        let n = 4_000_u32;
        let mut events = 0_u32;
        for i in 0..n {
            let seed = (i % 251) as u8;
            let id = Uuid::from_u128(u128::from(i) + 99);
            let root = RootSeed::from_bytes([seed; 32]);
            let trip = run_expedition_combat(root, id, MiningDepth::Shallow, kit(1)).unwrap();
            events += u32::from(!trip.encounters.is_empty());
        }
        let rate = f64::from(events) / f64::from(n) * 10_000.0;
        assert!(
            (rate - f64::from(policy.first_event_chance_bps)).abs() < 300.0,
            "{rate}"
        );
        // Fights are rare and short in the Shallow, so armor is compared where they are common.
        let deaths = |armor| {
            (0..2_000)
                .filter(|&i| {
                    let id = Uuid::from_u128(i + 99);
                    run_expedition_combat(
                        RootSeed::from_bytes([(i % 251) as u8; 32]),
                        id,
                        MiningDepth::Cavern,
                        kit(armor),
                    )
                    .unwrap()
                    .outcome
                        == ManualMiningOutcome::TrueDeath
                })
                .count()
        };
        let (weak, strong) = (deaths(1), deaths(200));
        assert!(weak > strong + 10, "{weak} vs {strong}");
    }

    #[test]
    fn kill_rewards_cap_account_xp_and_replay() {
        let kills = vec![
            (
                Kill {
                    monster: Monster::Zombie,
                    elite: false
                },
                3
            );
            5
        ];
        let a = settle_kill_rewards(
            RootSeed::from_bytes([3; 32]),
            Uuid::nil(),
            MiningDepth::Shallow,
            0,
            &kills,
            &ChestPrices::new(),
        )
        .unwrap();
        let b = settle_kill_rewards(
            RootSeed::from_bytes([3; 32]),
            Uuid::nil(),
            MiningDepth::Shallow,
            0,
            &kills,
            &ChestPrices::new(),
        )
        .unwrap();
        assert_eq!(a, b);
        assert_eq!(a.account_xp, 3);
        assert!(a.activity_xp >= 5);
        let none = settle_kill_rewards(
            RootSeed::from_bytes([3; 32]),
            Uuid::nil(),
            MiningDepth::Shallow,
            0,
            &[],
            &ChestPrices::new(),
        )
        .unwrap();
        assert_eq!(none, KillRewardTotals::default());
    }

    #[test]
    fn threat_follows_strength_and_never_leaves_its_range() {
        let weak = kit(1);
        assert_eq!(threat_signature(MiningDepth::Shallow, &weak), 0);
        assert_eq!(threat_signature(MiningDepth::Surface, &kit(1_000_000)), 0);
        let mut strong = kit(1_000_000);
        assert_eq!(threat_signature(MiningDepth::Shallow, &strong), 65);
        // Twice the expected mining speed is half of its share: 35 * 0.5, rounded half up.
        strong.blocks_per_minute = 72;
        assert_eq!(threat_signature(MiningDepth::Shallow, &strong), 83);
        strong.blocks_per_minute = u32::MAX;
        assert_eq!(threat_signature(MiningDepth::Shallow, &strong), 100);
        assert_eq!(threat_signature(MiningDepth::Shallow, &weak), 0);
    }

    #[test]
    fn a_nuke_hurts_and_sometimes_drops_the_player_one_depth() {
        let mut deeper = 0;
        for seed in 0..60 {
            let mut input = kit(100);
            input.nuke_blast = Some(100);
            let result = run_expedition_combat(
                RootSeed::from_bytes([seed; 32]),
                Uuid::from_u128(u128::from(seed) + 1),
                MiningDepth::Shallow,
                input,
            )
            .unwrap();
            let armor: u32 = result.armor_after.iter().map(|piece| piece.integrity).sum();
            assert!(armor <= 390, "{armor}");
            deeper += usize::from(result.depth == MiningDepth::UpperCavern);
        }
        assert!((15..45).contains(&deeper), "{deeper}");
        // The deepest Overworld depth never collapses into the Nether, and a lethal fall never
        // moves the player.
        let mut input = kit(1);
        input.nuke_blast = Some(100);
        let lethal = |depth, input| {
            run_expedition_combat(RootSeed::from_bytes([1; 32]), Uuid::nil(), depth, input).unwrap()
        };
        let dead = lethal(MiningDepth::Shallow, input);
        assert_eq!(dead.outcome, ManualMiningOutcome::TrueDeath);
        assert_eq!(dead.depth, MiningDepth::Shallow);
        assert!(dead.encounters.is_empty());
        input.survival.totems = 1;
        input.survival.escape_after_totem = true;
        let saved = lethal(MiningDepth::Shallow, input);
        assert_eq!(saved.outcome, ManualMiningOutcome::Escaped);
        assert_eq!(
            saved.armor_after.iter().map(|p| p.integrity).sum::<u32>(),
            1
        );
        let mut input = kit(100);
        input.nuke_blast = Some(100);
        let deepest = lethal(MiningDepth::ObsidianChasm, input);
        assert_eq!(deepest.depth, MiningDepth::ObsidianChasm);
    }
}
