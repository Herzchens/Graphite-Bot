//! Pure encounter phase of a manual `/mine` expedition (Mining v1 + Combat v1).
//!
//! Draws up to two encounter events (spec §77.9), builds packs, runs the encounter engine, resolves
//! survival and aggregates kill rewards from per-operation RNG domains. No database access: the
//! caller persists armor wear, rewards, death settlement and the single ledger leg.
//! Threat Signature is fixed at 0 (PROPOSED): its CPR/MTR inputs are "deterministic simulator
//! outputs" that the spec does not number, so event/pack/affix pressure is the base table only.

use graphite_core::{DomainRng, OperationId, RngError, RootSeed};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;

use crate::protection_chance_ppm;
use crate::{
    ArmorPieceState, ChestFamily, ChestGrade, CombatTableError, EncounterError, EncounterState,
    EncounterStatus, KillRewardError, LootDrop, MONSTER_KILL_ACCOUNT_XP_CAP_PER_EXPEDITION,
    MiningDepth, Monster, PlayerCombatProfile, SurvivalContext, SurvivalFamily, SurvivalResolution,
    encounter_pool, mining_depth_risk_policy, monster_kill_aexp, pack_budget_hundredths,
    resolve_lethal_state, roll_kill_reward,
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
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub enum ManualMiningOutcome {
    #[default]
    Settled,
    TrueDeath,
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

/// Spec crit table through +20: 5% + 0.3N + 0.01N² percentage points.
fn crit_rate_ppm(level: u64) -> u32 {
    let level = u32::try_from(level.min(20)).expect("at most 20");
    STARTER_CRIT_RATE_PPM + 3_000 * level + 100 * level * level
}

/// Spec crit table through +20: 150% + 1.5N + 0.05N², rounded half-up.
fn crit_damage_hundredths(level: u64) -> u32 {
    let level = u32::try_from(level.min(20)).expect("at most 20");
    STARTER_CRIT_DAMAGE_HUNDREDTHS + (30 * level + level * level + 10) / 20
}

pub(crate) const SOULBIND_RUNE_KEY: &str = "rune.soulbind";

#[derive(Clone, Copy, Debug)]
pub struct KitInput {
    pub sword_damage: u32,
    /// +N of the Sword, at most +20; drives crit rate and crit damage.
    pub sword_level: u64,
    /// Gold Sword.
    pub petrify: bool,
    /// Protection levels summed over unbroken armor at expedition start.
    pub protection_levels: u32,
    pub armor: [Option<ArmorPieceState>; 4],
}

#[derive(Clone, Debug)]
pub struct ExpeditionCombat {
    pub outcome: ManualMiningOutcome,
    pub encounters: Vec<ManualMiningEncounterV1>,
    /// Killed monsters with their pack size, in kill order.
    pub kills: Vec<(Monster, u8)>,
    /// Final armor integrity per piece index.
    pub armor_after: Vec<ArmorPieceState>,
}

fn chance_bps(rng: &mut DomainRng, bps: u16) -> Result<bool, RngError> {
    Ok(rng.sample_uniform_below(10_000)? < u64::from(bps))
}

fn solo_only(monster: Monster) -> bool {
    matches!(monster, Monster::Witch | Monster::Ghast)
}

fn draw_pack(
    rng: &mut DomainRng,
    depth: MiningDepth,
    pack_two_plus_bps: u16,
) -> Result<Vec<Monster>, ExpeditionCombatError> {
    let pool = encounter_pool(depth).ok_or(CombatTableError::SurfaceHasNoMonsters)?;
    let weights: Vec<u64> = pool.iter().map(|row| u64::from(row.percent)).collect();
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
            .map(|row| (row.monster, u64::from(row.percent)))
            .collect();
        let extra_weights: Vec<u64> = extras.iter().map(|row| row.1).collect();
        for _ in 1..size {
            pack.push(extras[rng.sample_weighted(&extra_weights)?].0);
        }
    }
    Ok(pack)
}

/// Runs the whole encounter phase for a non-Surface expedition.
pub fn run_expedition_combat(
    root: RootSeed,
    operation_id: Uuid,
    depth: MiningDepth,
    kit: KitInput,
) -> Result<ExpeditionCombat, ExpeditionCombatError> {
    let operation = OperationId::from_uuid(operation_id);
    let policy = mining_depth_risk_policy(depth);
    let mut armor: Vec<ArmorPieceState> = kit.armor.iter().flatten().copied().collect();
    let mut encounters = Vec::new();
    let mut kills = Vec::new();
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
            policy.second_event_chance_given_first_bps
        };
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
            policy.pack_two_plus_chance_given_event_bps,
        )?;
        let pack_size = u8::try_from(pack.len()).expect("pack of at most three");
        let profile = PlayerCombatProfile {
            sword_damage: kit.sword_damage,
            crit_rate_ppm: crit_rate_ppm(kit.sword_level),
            crit_damage_hundredths: crit_damage_hundredths(kit.sword_level),
            protection_ppm: protection_chance_ppm(kit.protection_levels),
            dodge_ppm: 0,
            petrify_ppm: if kit.petrify { 80_000 } else { 0 },
            armor: armor.clone(),
        };
        let mut state = EncounterState::new(
            Uuid::from_u128(operation_id.as_u128() ^ u128::from(event + 1)),
            depth,
            profile,
            &pack,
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
        let mut died = false;
        loop {
            match state.run(&mut fight_rng)? {
                EncounterStatus::Victory => break,
                EncounterStatus::Lethal => {
                    // Totem/Nine Life/Phoenix/Guardian need gear that is not supported yet, so the
                    // resolver is consulted with no survival source and returns true death.
                    let context = SurvivalContext {
                        family: SurvivalFamily::None,
                        totems_in_bag: 0,
                        totem_saves_used: 0,
                    };
                    match resolve_lethal_state(context, &mut survival_rng)? {
                        SurvivalResolution::TrueDeath => {
                            died = true;
                            break;
                        }
                        _ => state.restore_single_integrity()?,
                    }
                }
            }
        }
        armor = state.player.armor.clone();
        let killed = u8::try_from(state.kills.len()).unwrap_or(u8::MAX);
        for monster in &state.kills {
            kills.push((*monster, pack_size));
        }
        encounters.push(ManualMiningEncounterV1 {
            monsters: pack.iter().map(|monster| format!("{monster:?}")).collect(),
            kills: killed,
            turns: state.turn(),
            bonus_hits: state.bonus_hits(),
            player_died: died,
        });
        if died {
            outcome = ManualMiningOutcome::TrueDeath;
            break;
        }
    }
    Ok(ExpeditionCombat {
        outcome,
        encounters,
        kills,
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
    /// Chest families that carry budget but have no concrete item pool yet (nothing is paid).
    pub unresolved_chest_families: Vec<String>,
}

/// Aggregates every kill's reward from its own RNG domain (stable under replay).
pub fn settle_kill_rewards(
    root: RootSeed,
    operation_id: Uuid,
    depth: MiningDepth,
    kills: &[(Monster, u8)],
) -> Result<KillRewardTotals, ExpeditionCombatError> {
    let operation = OperationId::from_uuid(operation_id);
    let mut totals = KillRewardTotals::default();
    let mut drops: std::collections::BTreeMap<String, i64> = std::collections::BTreeMap::new();
    for (index, &(monster, pack_size)) in kills.iter().enumerate() {
        let mut rng = DomainRng::derive(
            root,
            operation,
            &format!("mining.manual.v1.kill.{index}.reward"),
        );
        let reward = roll_kill_reward(&mut rng, monster, depth, pack_size, 0, false)?;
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
            for entry in chest.entries {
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
                    other => totals.unresolved_chest_families.push(format!("{other:?}")),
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
        let (mut events, mut deaths_weak, mut deaths_strong) = (0_u32, 0_u32, 0_u32);
        for i in 0..n {
            let seed = (i % 251) as u8;
            let id = Uuid::from_u128(u128::from(i) + 99);
            let root = RootSeed::from_bytes([seed; 32]);
            let weak = run_expedition_combat(root, id, MiningDepth::Shallow, kit(1)).unwrap();
            let strong = run_expedition_combat(root, id, MiningDepth::Shallow, kit(40)).unwrap();
            events += u32::from(!weak.encounters.is_empty());
            deaths_weak += u32::from(weak.outcome == ManualMiningOutcome::TrueDeath);
            deaths_strong += u32::from(strong.outcome == ManualMiningOutcome::TrueDeath);
        }
        let rate = f64::from(events) / f64::from(n) * 10_000.0;
        assert!(
            (rate - f64::from(policy.first_event_chance_bps)).abs() < 300.0,
            "{rate}"
        );
        assert!(
            deaths_weak > deaths_strong,
            "{deaths_weak} vs {deaths_strong}"
        );
    }

    #[test]
    fn kill_rewards_cap_account_xp_and_replay() {
        let kills = vec![(Monster::Zombie, 3); 5];
        let a = settle_kill_rewards(
            RootSeed::from_bytes([3; 32]),
            Uuid::nil(),
            MiningDepth::Shallow,
            &kills,
        )
        .unwrap();
        let b = settle_kill_rewards(
            RootSeed::from_bytes([3; 32]),
            Uuid::nil(),
            MiningDepth::Shallow,
            &kills,
        )
        .unwrap();
        assert_eq!(a, b);
        assert_eq!(a.account_xp, 3);
        assert!(a.activity_xp >= 5);
        let none = settle_kill_rewards(
            RootSeed::from_bytes([3; 32]),
            Uuid::nil(),
            MiningDepth::Shallow,
            &[],
        )
        .unwrap();
        assert_eq!(none, KillRewardTotals::default());
    }
}
