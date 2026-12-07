//! Monster roster, encounter pools, stat multipliers and reward formulas (Combat v1).
//!
//! Source: Master Spec §31, §77.9 and Appendix A §12. Exact tables only: no RNG, no persistence,
//! no encounter state machine and no command. Percent tables are integers summing to 100; stat and
//! reward multipliers are integer hundredths so no floating point enters any formula.

use thiserror::Error;

use crate::{MiningDepth, mining_depth_risk_policy};

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Monster {
    Zombie,
    Skeleton,
    Spider,
    Creeper,
    CaveSpider,
    Slime,
    Silverfish,
    Drowned,
    Enderman,
    Witch,
    ZombifiedPiglin,
    Piglin,
    Hoglin,
    MagmaCube,
    Blaze,
    WitherSkeleton,
    Ghast,
    PiglinBrute,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EncounterPoolEntry {
    pub monster: Monster,
    pub percent: u8,
}

const fn e(monster: Monster, percent: u8) -> EncounterPoolEntry {
    EncounterPoolEntry { monster, percent }
}

use Monster::*;

const SHALLOW_POOL: &[EncounterPoolEntry] =
    &[e(Zombie, 40), e(Skeleton, 30), e(Spider, 25), e(Creeper, 5)];
const UPPER_DRIPSTONE_POOL: &[EncounterPoolEntry] = &[
    e(Zombie, 28),
    e(Skeleton, 24),
    e(Spider, 20),
    e(Creeper, 8),
    e(Slime, 8),
    e(Silverfish, 6),
    e(Drowned, 6),
];
const CAVERN_LOWER_POOL: &[EncounterPoolEntry] = &[
    e(Zombie, 24),
    e(Skeleton, 22),
    e(Spider, 18),
    e(Creeper, 10),
    e(CaveSpider, 8),
    e(Slime, 5),
    e(Silverfish, 5),
    e(Drowned, 4),
    e(Enderman, 4),
];
const DEEP_CRYSTAL_POOL: &[EncounterPoolEntry] = &[
    e(Zombie, 20),
    e(Skeleton, 19),
    e(Spider, 14),
    e(Creeper, 10),
    e(CaveSpider, 10),
    e(Slime, 4),
    e(Silverfish, 5),
    e(Drowned, 3),
    e(Enderman, 8),
    e(Witch, 7),
];
const DIAMOND_POOL: &[EncounterPoolEntry] = &[
    e(Zombie, 17),
    e(Skeleton, 18),
    e(Spider, 13),
    e(Creeper, 10),
    e(CaveSpider, 10),
    e(Slime, 3),
    e(Silverfish, 4),
    e(Drowned, 2),
    e(Enderman, 12),
    e(Witch, 11),
];
const OBSIDIAN_POOL: &[EncounterPoolEntry] = &[
    e(Zombie, 14),
    e(Skeleton, 16),
    e(Spider, 12),
    e(Creeper, 9),
    e(CaveSpider, 11),
    e(Slime, 2),
    e(Silverfish, 3),
    e(Drowned, 1),
    e(Enderman, 17),
    e(Witch, 15),
];
const NETHER_FRINGE_POOL: &[EncounterPoolEntry] = &[
    e(ZombifiedPiglin, 25),
    e(Piglin, 25),
    e(Hoglin, 15),
    e(MagmaCube, 15),
    e(Blaze, 10),
    e(WitherSkeleton, 5),
    e(Ghast, 5),
];
const BASALT_POOL: &[EncounterPoolEntry] = &[
    e(ZombifiedPiglin, 20),
    e(Piglin, 20),
    e(Hoglin, 16),
    e(MagmaCube, 18),
    e(Blaze, 12),
    e(WitherSkeleton, 8),
    e(Ghast, 4),
    e(PiglinBrute, 2),
];
const NETHER_DEPTHS_POOL: &[EncounterPoolEntry] = &[
    e(ZombifiedPiglin, 15),
    e(Piglin, 15),
    e(Hoglin, 17),
    e(MagmaCube, 17),
    e(Blaze, 15),
    e(WitherSkeleton, 12),
    e(Ghast, 5),
    e(PiglinBrute, 4),
];
const ANCIENT_POOL: &[EncounterPoolEntry] = &[
    e(ZombifiedPiglin, 10),
    e(Piglin, 10),
    e(Hoglin, 17),
    e(MagmaCube, 15),
    e(Blaze, 18),
    e(WitherSkeleton, 17),
    e(Ghast, 5),
    e(PiglinBrute, 8),
];
const ABYSSAL_POOL: &[EncounterPoolEntry] = &[
    e(ZombifiedPiglin, 8),
    e(Piglin, 7),
    e(Hoglin, 15),
    e(MagmaCube, 13),
    e(Blaze, 20),
    e(WitherSkeleton, 20),
    e(Ghast, 5),
    e(PiglinBrute, 12),
];

/// Encounter pool for a depth; `None` for Surface (guaranteed safe, no monster, no combat reward).
#[must_use]
pub const fn encounter_pool(depth: MiningDepth) -> Option<&'static [EncounterPoolEntry]> {
    Some(match depth {
        MiningDepth::Surface => return None,
        MiningDepth::Shallow => SHALLOW_POOL,
        MiningDepth::UpperCavern | MiningDepth::DripstoneCavern => UPPER_DRIPSTONE_POOL,
        MiningDepth::Cavern | MiningDepth::LowerCavern => CAVERN_LOWER_POOL,
        MiningDepth::DeepCavern | MiningDepth::CrystalDepths => DEEP_CRYSTAL_POOL,
        MiningDepth::DiamondShelf | MiningDepth::DiamondDepths => DIAMOND_POOL,
        MiningDepth::ObsidianChasm => OBSIDIAN_POOL,
        MiningDepth::NetherFringe => NETHER_FRINGE_POOL,
        MiningDepth::BasaltDepths => BASALT_POOL,
        MiningDepth::NetherDepths => NETHER_DEPTHS_POOL,
        MiningDepth::AncientDepths => ANCIENT_POOL,
        MiningDepth::AbyssalDepths => ABYSSAL_POOL,
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MonsterStatMultipliers {
    /// Max-HP multiplier in hundredths; `None` means a custom rule (Witch).
    pub hp_hundredths: Option<u16>,
    /// Direct-hit multiplier in hundredths; `None` for Creeper (burst), Witch (potions), Ghast (fireball).
    pub damage_hundredths: Option<u16>,
}

#[must_use]
pub const fn monster_stat_multipliers(monster: Monster) -> MonsterStatMultipliers {
    let (hp, damage) = match monster {
        Zombie => (Some(100), Some(100)),
        Skeleton => (Some(90), Some(90)),
        Spider => (Some(80), Some(80)),
        Creeper => (Some(70), None),
        CaveSpider => (Some(70), Some(70)),
        Slime => (Some(110), Some(75)),
        Silverfish => (Some(50), Some(55)),
        Drowned => (Some(105), Some(100)),
        Enderman => (Some(135), Some(135)),
        Witch => (None, None),
        ZombifiedPiglin => (Some(110), Some(110)),
        Piglin => (Some(100), Some(100)),
        Hoglin => (Some(145), Some(135)),
        MagmaCube => (Some(115), Some(105)),
        Blaze => (Some(95), Some(100)),
        WitherSkeleton => (Some(125), Some(135)),
        Ghast => (Some(90), None),
        PiglinBrute => (Some(160), Some(155)),
    };
    MonsterStatMultipliers {
        hp_hundredths: hp,
        damage_hundredths: damage,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Error)]
pub enum CombatTableError {
    #[error("Surface has no monster encounter")]
    SurfaceHasNoMonsters,
    #[error("monster has a custom rule instead of a multiplier")]
    CustomRule,
    #[error("monster has no direct-hit damage")]
    NoDirectHit,
    #[error("combat table arithmetic overflowed")]
    Overflow,
}

/// Ordinary mob max HP: `round_half_up(depth HP anchor * HP multiplier)`.
pub fn monster_max_hp(monster: Monster, depth: MiningDepth) -> Result<u32, CombatTableError> {
    let anchor = mining_depth_risk_policy(depth)
        .standard_hp_anchor
        .ok_or(CombatTableError::SurfaceHasNoMonsters)?;
    let mult = monster_stat_multipliers(monster)
        .hp_hundredths
        .ok_or(CombatTableError::CustomRule)?;
    Ok((u32::from(anchor) * u32::from(mult) + 50) / 100)
}

/// Direct-hit damage: `round_half_up(depth Base-hit anchor * damage multiplier)`, minimum 1.
pub fn monster_direct_hit_damage(
    monster: Monster,
    depth: MiningDepth,
) -> Result<u32, CombatTableError> {
    let anchor = mining_depth_risk_policy(depth)
        .base_hit
        .ok_or(CombatTableError::SurfaceHasNoMonsters)?;
    let mult = monster_stat_multipliers(monster)
        .damage_hundredths
        .ok_or(CombatTableError::NoDirectHit)?;
    Ok(((u32::from(anchor) * u32::from(mult) + 50) / 100).max(1))
}

/// MobRewardMultiplier in hundredths (Creeper 0).
#[must_use]
pub const fn monster_reward_multiplier_hundredths(monster: Monster) -> u16 {
    match monster {
        Zombie | Skeleton | Slime => 100,
        Spider => 90,
        CaveSpider => 95,
        Silverfish => 75,
        Drowned => 110,
        Enderman => 150,
        Witch => 200,
        ZombifiedPiglin | Piglin => 105,
        Hoglin => 130,
        MagmaCube => 110,
        Blaze => 125,
        WitherSkeleton | Ghast => 150,
        PiglinBrute => 175,
        Creeper => 0,
    }
}

/// BaseMonsterMoney by depth; `None` at Surface.
#[must_use]
pub const fn base_monster_money(depth: MiningDepth) -> Option<u32> {
    Some(match depth {
        MiningDepth::Surface => return None,
        MiningDepth::Shallow => 20,
        MiningDepth::UpperCavern => 30,
        MiningDepth::DripstoneCavern => 40,
        MiningDepth::Cavern => 55,
        MiningDepth::LowerCavern => 70,
        MiningDepth::DeepCavern => 90,
        MiningDepth::CrystalDepths => 120,
        MiningDepth::DiamondShelf => 150,
        MiningDepth::DiamondDepths => 190,
        MiningDepth::ObsidianChasm => 250,
        MiningDepth::NetherFringe => 300,
        MiningDepth::BasaltDepths => 375,
        MiningDepth::NetherDepths => 500,
        MiningDepth::AncientDepths => 700,
        MiningDepth::AbyssalDepths => 950,
    })
}

/// Pack total reward-budget multiplier in hundredths: 1 -> 1.00, 2 -> 1.25, 3 -> 1.45.
pub const fn pack_budget_hundredths(pack_size: u8) -> Option<u16> {
    match pack_size {
        1 => Some(100),
        2 => Some(125),
        3 => Some(145),
        _ => None,
    }
}

/// Money for one successful Money roll:
/// `round_half_up(BaseMonsterMoney * MobRewardMultiplier * PackBudget / pack_size * U)` with
/// `U` an integer percent in `80..=120`. Exact integer arithmetic; Creeper always yields 0.
pub fn monster_money(
    monster: Monster,
    depth: MiningDepth,
    pack_size: u8,
    uniform_percent: u8,
) -> Result<u64, CombatTableError> {
    let base = u128::from(base_monster_money(depth).ok_or(CombatTableError::SurfaceHasNoMonsters)?);
    let budget = u128::from(pack_budget_hundredths(pack_size).ok_or(CombatTableError::Overflow)?);
    let uniform = u128::from(uniform_percent.clamp(80, 120));
    let mult = u128::from(monster_reward_multiplier_hundredths(monster));
    let denominator = 100_u128 * 100 * 100 * u128::from(pack_size);
    let numerator = base * mult * budget * uniform;
    u64::try_from((numerator * 2 + denominator) / (denominator * 2))
        .map_err(|_| CombatTableError::Overflow)
}

/// Eligible monster-kill Activity EXP: `ceil(1 + DepthIndex / 3)`; Creeper gives zero.
#[must_use]
pub const fn monster_kill_aexp(monster: Monster, depth: MiningDepth) -> i64 {
    if matches!(monster, Creeper) {
        return 0;
    }
    1 + (depth.index() as i64 + 2) / 3
}

/// Creeper explosion integrity damage by depth (Appendix A §12); `None` where Creepers are absent.
#[must_use]
pub const fn creeper_burst_damage(depth: MiningDepth) -> Option<u32> {
    Some(match depth {
        MiningDepth::Shallow => 8,
        MiningDepth::UpperCavern => 12,
        MiningDepth::DripstoneCavern => 14,
        MiningDepth::Cavern => 20,
        MiningDepth::LowerCavern => 24,
        MiningDepth::DeepCavern => 30,
        MiningDepth::CrystalDepths => 36,
        MiningDepth::DiamondShelf => 40,
        MiningDepth::DiamondDepths => 44,
        MiningDepth::ObsidianChasm => 60,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ALL_MINING_DEPTHS;

    #[test]
    fn every_pool_sums_to_one_hundred_and_surface_has_none() {
        assert!(encounter_pool(MiningDepth::Surface).is_none());
        for depth in ALL_MINING_DEPTHS.into_iter().skip(1) {
            let pool = encounter_pool(depth).unwrap();
            assert_eq!(
                pool.iter().map(|e| u32::from(e.percent)).sum::<u32>(),
                100,
                "{depth:?}"
            );
        }
    }

    #[test]
    fn pools_respect_world_and_unlock_depths() {
        for depth in ALL_MINING_DEPTHS.into_iter().skip(1) {
            let pool = encounter_pool(depth).unwrap();
            let nether = depth.index() >= 11;
            for entry in pool {
                let is_nether = matches!(
                    entry.monster,
                    ZombifiedPiglin
                        | Piglin
                        | Hoglin
                        | MagmaCube
                        | Blaze
                        | WitherSkeleton
                        | Ghast
                        | PiglinBrute
                );
                assert_eq!(is_nether, nether, "{depth:?} {:?}", entry.monster);
                if entry.monster == Witch {
                    assert!(depth.index() >= MiningDepth::DeepCavern.index());
                }
            }
        }
    }

    #[test]
    fn stats_use_the_depth_anchors_with_half_up_rounding() {
        // Shallow anchor 27 HP / base hit 6: Zombie 27 / 6, Silverfish round(13.5)=14 / round(3.3)=3.
        assert_eq!(monster_max_hp(Zombie, MiningDepth::Shallow), Ok(6));
        assert_eq!(monster_max_hp(Silverfish, MiningDepth::Shallow), Ok(3));
        assert_eq!(
            monster_direct_hit_damage(Zombie, MiningDepth::Shallow),
            Ok(1)
        );
        assert_eq!(
            monster_max_hp(Witch, MiningDepth::DeepCavern),
            Err(CombatTableError::CustomRule)
        );
        assert_eq!(
            monster_direct_hit_damage(Creeper, MiningDepth::Shallow),
            Err(CombatTableError::NoDirectHit)
        );
        assert_eq!(
            monster_max_hp(Zombie, MiningDepth::Surface),
            Err(CombatTableError::SurfaceHasNoMonsters)
        );
    }

    #[test]
    fn money_matches_the_frozen_formula() {
        // Shallow Zombie solo, U = 1.00: 20.
        assert_eq!(monster_money(Zombie, MiningDepth::Shallow, 1, 100), Ok(20));
        // Pack of 3 Zombies: 20 * 1.45 / 3 = 9.666 -> 10 each.
        assert_eq!(monster_money(Zombie, MiningDepth::Shallow, 3, 100), Ok(10));
        // Witch at Obsidian, solo, U=1.2: 250 * 2.0 * 1.2 = 600.
        assert_eq!(
            monster_money(Witch, MiningDepth::ObsidianChasm, 1, 120),
            Ok(600)
        );
        assert_eq!(monster_money(Creeper, MiningDepth::Shallow, 1, 100), Ok(0));
        // U is clamped to 0.80..=1.20.
        assert_eq!(monster_money(Zombie, MiningDepth::Shallow, 1, 5), Ok(16));
    }

    #[test]
    fn kill_aexp_follows_ceil_one_plus_index_over_three() {
        assert_eq!(monster_kill_aexp(Zombie, MiningDepth::Shallow), 2);
        assert_eq!(monster_kill_aexp(Zombie, MiningDepth::UpperCavern), 2);
        assert_eq!(monster_kill_aexp(Zombie, MiningDepth::DripstoneCavern), 2);
        assert_eq!(monster_kill_aexp(Zombie, MiningDepth::Cavern), 3);
        assert_eq!(monster_kill_aexp(Zombie, MiningDepth::AbyssalDepths), 6);
        assert_eq!(monster_kill_aexp(Creeper, MiningDepth::AbyssalDepths), 0);
    }

    #[test]
    fn creeper_bursts_exist_exactly_where_creepers_spawn() {
        for depth in ALL_MINING_DEPTHS {
            let spawns =
                encounter_pool(depth).is_some_and(|pool| pool.iter().any(|e| e.monster == Creeper));
            assert_eq!(creeper_burst_damage(depth).is_some(), spawns, "{depth:?}");
        }
    }
}
