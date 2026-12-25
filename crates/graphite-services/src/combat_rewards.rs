//! Per-kill reward rolls: Money, Primary, Rare and the Mob Chest snapshot (Combat v1).
//!
//! Source: Master Spec §31.3.1 and §77.9. The whole kill outcome (including the hidden chest
//! payload) is drawn from one caller-supplied `DomainRng` so retries replay it exactly. Chest
//! families carry an EV *budget*; resolving a family into concrete depth-gated items is a later,
//! appraisal-driven step. Spec-silent values (bundle quantities, budget partition granularity) are
//! PROPOSED in `docs/PLAN_DEVIATIONS.md`.

use graphite_core::{DomainRng, RngError};
use thiserror::Error;

use crate::{
    CombatTableError, MiningDepth, Monster, base_monster_money, monster_kill_aexp, monster_money,
    monster_reward_multiplier_hundredths, pack_budget_hundredths,
};

pub const MONEY_ROLL_PERCENT: u64 = 70;

#[derive(Debug, Error)]
pub enum KillRewardError {
    #[error(transparent)]
    Rng(#[from] RngError),
    #[error(transparent)]
    Table(#[from] CombatTableError),
    #[error("pack size must be 1..=3")]
    InvalidPack,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LootRow {
    pub item_key: &'static str,
    pub chance_percent: u8,
    /// Bundle rows grant 1..=3 units (PROPOSED); other rows grant exactly 1.
    pub bundle: bool,
}

const fn row(item_key: &'static str, chance_percent: u8, bundle: bool) -> LootRow {
    LootRow {
        item_key,
        chance_percent,
        bundle,
    }
}

/// `(primary, rare)` rows of the §77.9 table; `None` for Creeper.
#[must_use]
pub const fn monster_loot_rows(monster: Monster) -> Option<(LootRow, LootRow)> {
    use Monster::*;
    Some(match monster {
        Zombie => (
            row("rotten_flesh", 55, false),
            row("iron_nugget_bundle", 4, true),
        ),
        Skeleton => (row("bone_bundle", 60, true), row("arrow_bundle", 8, true)),
        Spider => (row("string", 55, false), row("spider_eye", 8, false)),
        CaveSpider => (row("spider_eye", 45, false), row("venom_sac", 5, false)),
        Slime => (row("slimeball", 65, false), row("slime_core", 2, false)),
        Silverfish => (
            row("stone_fragment", 50, false),
            row("silver_scale", 4, false),
        ),
        Drowned => (
            row("rotten_flesh", 40, false),
            row("trident_fragment", 2, false),
        ),
        Enderman => (row("ender_pearl", 35, false), row("ender_shard", 5, false)),
        Witch => (
            row("potion_reagent_bundle", 45, true),
            row("witch_essence", 3, false),
        ),
        ZombifiedPiglin => (
            row("rotten_flesh", 45, false),
            row("gold_nugget_bundle", 8, true),
        ),
        Piglin => (
            row("gold_nugget_bundle", 30, true),
            row("crossbow_fragment", 2, false),
        ),
        Hoglin => (
            row("tough_hide", 45, false),
            row("reinforced_hide", 5, false),
        ),
        MagmaCube => (row("magma_cream", 45, false), row("magma_core", 3, false)),
        Blaze => (row("blaze_powder", 50, false), row("blaze_rod", 8, false)),
        WitherSkeleton => (
            row("bone_coal_bundle", 45, true),
            row("wither_shard", 3, false),
        ),
        Ghast => (
            row("gunpowder_bundle", 35, true),
            row("ghast_tear", 5, false),
        ),
        PiglinBrute => (
            row("gold_nugget_bundle", 40, true),
            row("brute_emblem", 2, false),
        ),
        Creeper => return None,
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LootDrop {
    pub item_key: &'static str,
    pub quantity: u8,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ChestGrade {
    Common,
    Uncommon,
    Rare,
    Epic,
    Mythic,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ChestFamily {
    Money,
    RawMinerals,
    ActivityExp,
    Reagents,
    Consumables,
    BaitFuel,
    BlankBookBasicUtility,
    EnchantBook,
    OrdinaryEquipment,
    AdvancedUtility,
    RuneSpecial,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ChestEntry {
    pub family: ChestFamily,
    /// Share of the grade-scaled chest budget, in Money-equivalent units (EV budget).
    pub budget: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MobChest {
    pub grade: ChestGrade,
    pub entries: Vec<ChestEntry>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct KillReward {
    pub money: u64,
    pub aexp: i64,
    pub primary: Option<LootDrop>,
    pub rare: Option<LootDrop>,
    pub chest: Option<MobChest>,
}

/// Danger tier D0..=D4 from depth, then +1 for elite/affixed or reward multiplier >= 1.50 and -1
/// for multiplier <= 0.85 (clamped).
#[must_use]
pub fn chest_danger_tier(depth: MiningDepth, reward_multiplier_hundredths: u16, elite: bool) -> u8 {
    let base: i8 = match depth.index() {
        0..=3 => 0,
        4..=6 => 1,
        7..=10 => 2,
        11..=13 => 3,
        _ => 4,
    };
    let mut tier = base;
    if reward_multiplier_hundredths >= 150 || elite {
        tier += 1;
    }
    if reward_multiplier_hundredths <= 85 {
        tier -= 1;
    }
    tier.clamp(0, 4) as u8
}

/// Mob Chest chance in ppm: `min(12%, 8% * clamp(sqrt(mult), 0.85, 1.25) * PackBudget / pack)`.
pub fn chest_chance_ppm(monster: Monster, pack_size: u8) -> Result<u32, KillRewardError> {
    if monster == Monster::Creeper {
        return Ok(0);
    }
    let budget = pack_budget_hundredths(pack_size).ok_or(KillRewardError::InvalidPack)?;
    let mult = u64::from(monster_reward_multiplier_hundredths(monster));
    // sqrt in ppm: sqrt(m / 100) * 10^6 = isqrt(m * 10^10).
    let factor = (mult * 10_000_000_000).isqrt().clamp(850_000, 1_250_000);
    let ppm = 8 * factor * u64::from(budget) / (10_000 * u64::from(pack_size));
    Ok(u32::try_from(ppm.min(120_000)).expect("bounded by 120_000"))
}

const COUNT_WEIGHTS: [[u64; 3]; 5] = [
    [70, 27, 3],
    [55, 38, 7],
    [40, 45, 15],
    [28, 49, 23],
    [20, 50, 30],
];
/// Grade weights in tenths of a percent: Common, Uncommon, Rare, Epic, Mythic.
const GRADE_WEIGHTS: [[u64; 5]; 5] = [
    [700, 240, 55, 5, 0],
    [580, 300, 100, 20, 0],
    [420, 340, 180, 55, 5],
    [280, 340, 270, 95, 15],
    [200, 320, 320, 140, 20],
];
const GRADES: [ChestGrade; 5] = [
    ChestGrade::Common,
    ChestGrade::Uncommon,
    ChestGrade::Rare,
    ChestGrade::Epic,
    ChestGrade::Mythic,
];
const GRADE_BUDGET_PERCENT: [u64; 5] = [85, 100, 115, 135, 160];

const FAMILIES: [ChestFamily; 11] = [
    ChestFamily::Money,
    ChestFamily::RawMinerals,
    ChestFamily::ActivityExp,
    ChestFamily::Reagents,
    ChestFamily::Consumables,
    ChestFamily::BaitFuel,
    ChestFamily::BlankBookBasicUtility,
    ChestFamily::EnchantBook,
    ChestFamily::OrdinaryEquipment,
    ChestFamily::AdvancedUtility,
    ChestFamily::RuneSpecial,
];
/// Reward-family weights per grade, in `FAMILIES` order.
const FAMILY_WEIGHTS: [[u64; 11]; 5] = [
    [25, 30, 15, 15, 10, 5, 0, 0, 0, 0, 0],
    [20, 25, 15, 12, 10, 8, 10, 0, 0, 0, 0],
    [15, 20, 12, 10, 8, 5, 0, 15, 8, 7, 0],
    [10, 15, 10, 8, 5, 4, 0, 22, 12, 10, 4],
    [6, 10, 8, 6, 5, 3, 0, 25, 16, 12, 9],
];

/// Draws the whole hidden chest payload once: reward count, grade, distinct families (sampling
/// without replacement) and a bounded random budget partition.
pub fn roll_mob_chest(
    rng: &mut DomainRng,
    depth: MiningDepth,
    tier: u8,
) -> Result<MobChest, KillRewardError> {
    let tier = usize::from(tier.min(4));
    let count = rng.sample_weighted(&COUNT_WEIGHTS[tier])? + 1;
    let grade_index = rng.sample_weighted(&GRADE_WEIGHTS[tier])?;
    let base = base_monster_money(depth).ok_or(CombatTableError::SurfaceHasNoMonsters)?;
    let budget = u64::from(base * 8).max(1_000) * GRADE_BUDGET_PERCENT[grade_index] / 100;
    let mut weights = FAMILY_WEIGHTS[grade_index];
    let mut chosen = Vec::with_capacity(count);
    for _ in 0..count {
        let family_index = rng.sample_weighted(&weights)?;
        chosen.push(FAMILIES[family_index]);
        weights[family_index] = 0;
    }
    // Positive shares that sum to the whole budget (PROPOSED: integer weights 1..=100).
    let shares: Vec<u64> = (0..count)
        .map(|_| rng.sample_uniform_below(100).map(|value| value + 1))
        .collect::<Result<_, _>>()?;
    let total: u64 = shares.iter().sum();
    let mut entries = Vec::with_capacity(count);
    let mut assigned = 0_u64;
    for (index, family) in chosen.into_iter().enumerate() {
        let amount = if index + 1 == count {
            budget - assigned
        } else {
            budget * shares[index] / total
        };
        assigned += amount;
        entries.push(ChestEntry {
            family,
            budget: amount,
        });
    }
    Ok(MobChest {
        grade: GRADES[grade_index],
        entries,
    })
}

fn roll_drop(
    rng: &mut DomainRng,
    row: LootRow,
    chance_ppm: u64,
) -> Result<Option<LootDrop>, KillRewardError> {
    if rng.sample_uniform_below(1_000_000)? >= chance_ppm {
        return Ok(None);
    }
    let quantity = if row.bundle {
        rng.sample_uniform_below(3)? as u8 + 1
    } else {
        1
    };
    Ok(Some(LootDrop {
        item_key: row.item_key,
        quantity,
    }))
}

/// Rolls one eligible kill: Money (70%), at most one Primary, at most one Rare, at most one chest.
pub fn roll_kill_reward(
    rng: &mut DomainRng,
    monster: Monster,
    depth: MiningDepth,
    pack_size: u8,
    looting_level: u8,
    elite: bool,
) -> Result<KillReward, KillRewardError> {
    base_monster_money(depth).ok_or(CombatTableError::SurfaceHasNoMonsters)?;
    let budget = u64::from(pack_budget_hundredths(pack_size).ok_or(KillRewardError::InvalidPack)?);
    let Some((primary_row, rare_row)) = monster_loot_rows(monster) else {
        return Ok(KillReward {
            money: 0,
            aexp: 0,
            primary: None,
            rare: None,
            chest: None,
        });
    };
    let money = if rng.sample_uniform_below(100)? < MONEY_ROLL_PERCENT {
        let uniform = u8::try_from(80 + rng.sample_uniform_below(41)?).expect("80..=120");
        monster_money(monster, depth, pack_size, uniform)?
    } else {
        0
    };
    let pack = u64::from(pack_size);
    let scale = |percent: u8| u64::from(percent) * 10_000 * budget / (100 * pack);
    let primary = roll_drop(
        rng,
        primary_row,
        scale(primary_row.chance_percent).min(1_000_000),
    )?;
    // Looting multiplies only Rare: min(1.50, 1 + 0.05 * level), capped at 100%.
    let looting = (100 + 5 * u64::from(looting_level)).min(150);
    let rare_ppm = (scale(rare_row.chance_percent) * looting / 100).min(1_000_000);
    let rare = roll_drop(rng, rare_row, rare_ppm)?;
    let chest = if rng.sample_uniform_below(1_000_000)?
        < u64::from(chest_chance_ppm(monster, pack_size)?)
    {
        let tier = chest_danger_tier(depth, monster_reward_multiplier_hundredths(monster), elite);
        Some(roll_mob_chest(rng, depth, tier)?)
    } else {
        None
    };
    Ok(KillReward {
        money,
        aexp: monster_kill_aexp(monster, depth),
        primary,
        rare,
        chest,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use graphite_core::{OperationId, RootSeed};
    use uuid::Uuid;

    fn rng(seed: u8) -> DomainRng {
        DomainRng::derive(
            RootSeed::from_bytes([seed; 32]),
            OperationId::from_uuid(Uuid::from_u128(u128::from(seed) + 1)),
            "combat.reward.test",
        )
    }

    #[test]
    fn distributions_are_complete() {
        assert!(COUNT_WEIGHTS.iter().all(|w| w.iter().sum::<u64>() == 100));
        assert!(GRADE_WEIGHTS.iter().all(|w| w.iter().sum::<u64>() == 1_000));
        // Premium families are gated by grade; Common never carries a book/equipment/utility/rune.
        assert!(FAMILY_WEIGHTS[0][7..].iter().all(|&w| w == 0));
        assert_eq!(FAMILY_WEIGHTS[4][6], 0);
    }

    #[test]
    fn chest_chance_follows_the_formula_and_creeper_has_none() {
        assert_eq!(chest_chance_ppm(Monster::Creeper, 1).unwrap(), 0);
        // Zombie x1.00: factor 1.00 -> 8% solo; pack of 3: 8% * 1.45 / 3.
        assert_eq!(chest_chance_ppm(Monster::Zombie, 1).unwrap(), 80_000);
        assert_eq!(chest_chance_ppm(Monster::Zombie, 3).unwrap(), 38_666);
        // Witch x2.00: sqrt 1.41 clamps to 1.25 -> 10%.
        assert_eq!(chest_chance_ppm(Monster::Witch, 1).unwrap(), 100_000);
        // Silverfish x0.75: sqrt 0.866 stays above the 0.85 floor.
        assert_eq!(chest_chance_ppm(Monster::Silverfish, 1).unwrap(), 69_282);
        assert!(chest_chance_ppm(Monster::Zombie, 4).is_err());
    }

    #[test]
    fn danger_tier_applies_depth_and_multiplier_adjustments() {
        assert_eq!(chest_danger_tier(MiningDepth::Shallow, 100, false), 0);
        assert_eq!(chest_danger_tier(MiningDepth::Shallow, 150, false), 1);
        assert_eq!(chest_danger_tier(MiningDepth::Shallow, 75, false), 0);
        assert_eq!(chest_danger_tier(MiningDepth::Cavern, 75, false), 0);
        assert_eq!(chest_danger_tier(MiningDepth::ObsidianChasm, 100, true), 3);
        assert_eq!(chest_danger_tier(MiningDepth::AbyssalDepths, 175, true), 4);
    }

    #[test]
    fn chest_entries_are_distinct_positive_and_sum_to_the_grade_budget() {
        for seed in 0..200 {
            let chest = roll_mob_chest(&mut rng(seed), MiningDepth::DeepCavern, 3).unwrap();
            assert!((1..=3).contains(&chest.entries.len()));
            let distinct = chest
                .entries
                .iter()
                .enumerate()
                .all(|(i, a)| chest.entries[i + 1..].iter().all(|b| a.family != b.family));
            assert!(distinct);
            let factor = match chest.grade {
                ChestGrade::Common => 85,
                ChestGrade::Uncommon => 100,
                ChestGrade::Rare => 115,
                ChestGrade::Epic => 135,
                ChestGrade::Mythic => 160,
            };
            let total: u64 = chest.entries.iter().map(|e| e.budget).sum();
            assert_eq!(total, 1_000 * factor / 100);
            if chest.grade == ChestGrade::Common {
                assert!(chest.entries.iter().all(|e| !matches!(
                    e.family,
                    ChestFamily::EnchantBook
                        | ChestFamily::OrdinaryEquipment
                        | ChestFamily::AdvancedUtility
                        | ChestFamily::RuneSpecial
                )));
            }
        }
    }

    #[test]
    fn kill_reward_replays_and_creeper_pays_nothing() {
        let a = roll_kill_reward(
            &mut rng(4),
            Monster::Zombie,
            MiningDepth::Shallow,
            1,
            0,
            false,
        )
        .unwrap();
        let b = roll_kill_reward(
            &mut rng(4),
            Monster::Zombie,
            MiningDepth::Shallow,
            1,
            0,
            false,
        )
        .unwrap();
        assert_eq!(a, b);
        let creeper = roll_kill_reward(
            &mut rng(4),
            Monster::Creeper,
            MiningDepth::Shallow,
            1,
            0,
            false,
        )
        .unwrap();
        assert_eq!(
            creeper,
            KillReward {
                money: 0,
                aexp: 0,
                primary: None,
                rare: None,
                chest: None
            }
        );
        assert!(
            roll_kill_reward(
                &mut rng(4),
                Monster::Zombie,
                MiningDepth::Surface,
                1,
                0,
                false
            )
            .is_err()
        );
    }

    #[test]
    fn empirical_rates_match_the_tables_and_looting_only_moves_rare() {
        let (mut money, mut primary, mut rare, mut rare_loot, mut chest) = (0, 0, 0, 0, 0);
        let n = 20_000_u64;
        for seed in 0..n {
            let root = RootSeed::from_bytes([(seed % 251) as u8; 32]);
            let op = OperationId::from_uuid(Uuid::from_u128(u128::from(seed) + 7));
            let draw = |looting| {
                let mut r = DomainRng::derive(root, op, "rates");
                roll_kill_reward(
                    &mut r,
                    Monster::Zombie,
                    MiningDepth::Shallow,
                    1,
                    looting,
                    false,
                )
                .unwrap()
            };
            let base = draw(0);
            let loot = draw(10);
            money += u64::from(base.money > 0);
            primary += u64::from(base.primary.is_some());
            rare += u64::from(base.rare.is_some());
            rare_loot += u64::from(loot.rare.is_some());
            chest += u64::from(base.chest.is_some());
            // Looting never changes Money, Primary or chest frequency in the same stream.
            assert_eq!(base.money, loot.money);
            assert_eq!(base.primary.is_some(), loot.primary.is_some());
        }
        let pct = |count: u64| count as f64 * 100.0 / n as f64;
        assert!((pct(money) - 70.0).abs() < 1.5, "money {}", pct(money));
        assert!(
            (pct(primary) - 55.0).abs() < 1.5,
            "primary {}",
            pct(primary)
        );
        assert!((pct(rare) - 4.0).abs() < 0.8, "rare {}", pct(rare));
        assert!(rare_loot >= rare, "looting must not lower Rare");
        assert!((pct(chest) - 8.0).abs() < 0.8, "chest {}", pct(chest));
    }
}
