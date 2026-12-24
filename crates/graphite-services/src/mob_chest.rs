//! Turning a Mob Chest entry into concrete goods (Spec §31.3.1, §77.9).
//!
//! The spec makes an entry's budget an expected value, so every entry is worth exactly its budget on
//! average: cheap goods fill it with a quantity, and dear goods are won with the matching chance.
//! Goods, their weights and the half-budget consolation are PROPOSED (`docs/PLAN_DEVIATIONS.md`).

use std::collections::BTreeMap;

use graphite_core::{CanonicalEnchant, DomainRng, RngError};
use thiserror::Error;

use crate::enchant_book::enchant_is_composed;
use crate::equipment_appraisal::recraft_equipment_appraisal;
use crate::{
    CanonicalEquipmentAppraisalError, ChestEntry, ChestFamily, ChestGrade, CreationRoll,
    CreationRollError, EnchantAcquisitionSource, EnchantAppraisalError, EquipmentAppraisalError,
    EquipmentSlot, EquipmentTier, ForgeError, MiningDepth, base_equipment_appraisal,
    canonical_book_appraisal, canonical_enchant_max_resulting_level, enchant_catalog_policy,
    encounter_pool, forge_recipe, mining_natural_roll_drops, monster_loot_rows,
};

/// A cheap good is offered only while the budget buys at most one stack of it.
const MAX_CHEAP_UNITS: i64 = 64;
/// Creation Rolls are millionths, as in the Forge.
const ROLL_SCALE: u32 = 1_000_000;

const SLOTS: [EquipmentSlot; 7] = [
    EquipmentSlot::Pickaxe,
    EquipmentSlot::Sword,
    EquipmentSlot::FishingRod,
    EquipmentSlot::Helmet,
    EquipmentSlot::Chestplate,
    EquipmentSlot::Leggings,
    EquipmentSlot::Boots,
];

/// Canonical appraisal of every priced stackable good.
pub type ChestPrices = BTreeMap<String, i64>;

#[derive(Debug, Error)]
pub enum MobChestError {
    #[error(transparent)]
    Rng(#[from] RngError),
    #[error(transparent)]
    Book(#[from] EnchantAppraisalError),
    #[error(transparent)]
    Gear(#[from] EquipmentAppraisalError),
    #[error(transparent)]
    GearRoll(#[from] CreationRollError),
    #[error(transparent)]
    GearValue(#[from] CanonicalEquipmentAppraisalError),
    #[error("chest gear has no definition: {0}")]
    Recipe(Box<ForgeError>),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ChestGood {
    Stack {
        key: String,
    },
    Book {
        enchant: CanonicalEnchant,
        level: u8,
    },
    Gear {
        definition_key: String,
        roll: u32,
    },
}

/// What one entry pays: some units of one good and some Money.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ChestPayout {
    pub good: Option<(ChestGood, i64)>,
    pub money: i64,
}

/// Resolves every family that pays goods; `None` for Money, Activity EXP and the Mythic Rune, which
/// have their own rules.
pub fn resolve_chest_entry(
    rng: &mut DomainRng,
    depth: MiningDepth,
    grade: ChestGrade,
    entry: ChestEntry,
    looting_level: u8,
    prices: &ChestPrices,
) -> Result<Option<ChestPayout>, MobChestError> {
    use ChestFamily as F;
    let budget = i64::try_from(entry.budget).unwrap_or(i64::MAX);
    let better = 100 + 2 * u64::from(looting_level.min(10));
    let (good, price) = match entry.family {
        F::Money | F::ActivityExp => return Ok(None),
        F::RuneSpecial if grade == ChestGrade::Mythic => return Ok(None),
        F::RawMinerals => {
            let ores = mining_natural_roll_drops(depth);
            cheap(rng, budget, prices, ores.iter().map(|row| row.content_key))?
        }
        F::Reagents => {
            let loot: Vec<String> = encounter_pool(depth)
                .unwrap_or_default()
                .iter()
                .filter_map(|row| monster_loot_rows(row.monster))
                .flat_map(|(primary, rare)| [primary, rare])
                .map(|row| format!("monster_loot.{}", row.item_key))
                .collect();
            cheap(rng, budget, prices, loot.iter().map(String::as_str))?
        }
        F::Consumables => cheap(
            rng,
            budget,
            prices,
            ["resource.leather", "resource.redstone", "resource.lapis"],
        )?,
        F::BaitFuel => cheap(
            rng,
            budget,
            prices,
            [
                "resource.coal",
                "fishing.bait.school",
                "fishing.bait.sturdy",
                "fishing.bait.quality",
                "fishing.bait.rare",
                "fishing.bait.treasure",
            ],
        )?,
        F::BlankBookBasicUtility => dear(
            rng,
            prices,
            &[("enchant.book.blank", 100), ("orb.protection.low", 100)],
        )?,
        F::AdvancedUtility => dear(
            rng,
            prices,
            &[
                ("utility.totem", 100),
                ("orb.enchant_catalyst", 100),
                ("orb.slot.normal", better),
                ("orb.protection.medium", better),
            ],
        )?,
        F::RuneSpecial => dear(
            rng,
            prices,
            &[("orb.slot.special", 100), ("orb.protection.high", 100)],
        )?,
        F::EnchantBook => Some(book(rng, grade, better)?),
        F::OrdinaryEquipment => Some(gear(rng, depth, better)?),
    }
    .unzip();
    let (Some(good), Some(price)) = (good, price) else {
        // Nothing of the family is priced at this depth: the budget itself is the reward.
        return Ok(Some(ChestPayout {
            good: None,
            money: budget,
        }));
    };
    Ok(Some(pay(rng, budget, good, price)?))
}

/// Spends the budget on one good so that the expected value is exactly the budget.
fn pay(
    rng: &mut DomainRng,
    budget: i64,
    good: ChestGood,
    price: i64,
) -> Result<ChestPayout, RngError> {
    let mut chance = |numerator: i64, denominator: i64| {
        let drawn = rng.sample_uniform_below(denominator.unsigned_abs())?;
        Ok::<_, RngError>(drawn < numerator.unsigned_abs())
    };
    if price > budget {
        // Half the budget is certain; the rest buys a chance at the good instead of that half.
        let consolation = budget / 2;
        return Ok(if chance(budget - consolation, price - consolation)? {
            ChestPayout {
                good: Some((good, 1)),
                money: 0,
            }
        } else {
            ChestPayout {
                good: None,
                money: consolation,
            }
        });
    }
    if !matches!(good, ChestGood::Stack { .. }) {
        return Ok(ChestPayout {
            good: Some((good, 1)),
            money: budget - price,
        });
    }
    let units = budget / price + i64::from(chance(budget % price, price)?);
    Ok(ChestPayout {
        good: Some((good, units)),
        money: 0,
    })
}

type Priced = Option<(ChestGood, i64)>;

fn stack(key: &str, price: i64) -> (ChestGood, i64) {
    (
        ChestGood::Stack {
            key: key.to_owned(),
        },
        price,
    )
}

/// One of the goods that a reasonable number of units fills the budget with, else the dearest one.
fn cheap<'a>(
    rng: &mut DomainRng,
    budget: i64,
    prices: &ChestPrices,
    keys: impl IntoIterator<Item = &'a str>,
) -> Result<Priced, RngError> {
    let mut goods: Vec<(&str, i64)> = keys
        .into_iter()
        .filter_map(|key| prices.get(key).map(|price| (key, *price)))
        .filter(|(_, price)| *price > 0 && *price <= budget)
        .collect();
    // The same loot can come from several monsters.
    goods.sort_unstable_by_key(|&(key, price)| (price, key));
    goods.dedup();
    let fitting = goods.partition_point(|(_, price)| budget / price > MAX_CHEAP_UNITS);
    let fitting = &goods[fitting.min(goods.len().saturating_sub(1))..];
    if fitting.is_empty() {
        return Ok(None);
    }
    let index = rng.sample_uniform_below(fitting.len() as u64)?;
    let (key, price) = fitting[usize::try_from(index).expect("an index of the slice")];
    Ok(Some(stack(key, price)))
}

fn dear(
    rng: &mut DomainRng,
    prices: &ChestPrices,
    goods: &[(&str, u64)],
) -> Result<Priced, RngError> {
    let goods: Vec<(&str, i64, u64)> = goods
        .iter()
        .filter_map(|&(key, weight)| prices.get(key).map(|price| (key, *price, weight)))
        .filter(|(_, price, _)| *price > 0)
        .collect();
    if goods.is_empty() {
        return Ok(None);
    }
    let weights: Vec<u64> = goods.iter().map(|good| good.2).collect();
    let (key, price, _) = goods[rng.sample_weighted(&weights)?];
    Ok(Some(stack(key, price)))
}

fn book(
    rng: &mut DomainRng,
    grade: ChestGrade,
    better: u64,
) -> Result<(ChestGood, i64), MobChestError> {
    use EnchantAcquisitionSource as S;
    // Fishing-only, combine-only and Master books never come from a chest.
    let weight = |source| match source {
        S::NormalShopFishingChest => 5_800,
        S::FishingChestMidHigh => 24 * better,
        S::FishingChestRare if grade != ChestGrade::Rare => 12 * better,
        S::FishingChestMythic if grade == ChestGrade::Mythic => 4 * better,
        _ => 0,
    };
    let sources = [
        S::NormalShopFishingChest,
        S::FishingChestMidHigh,
        S::FishingChestRare,
        S::FishingChestMythic,
    ];
    let source = sources[rng.sample_weighted(&sources.map(weight))?];
    let members: Vec<CanonicalEnchant> = CanonicalEnchant::ALL
        .into_iter()
        .filter(|enchant| enchant_catalog_policy(*enchant).acquisition_source == source)
        .filter(|enchant| {
            ["ARMOR", "SWORD", "PICKAXE", "FISHING_ROD"]
                .into_iter()
                .any(|category| enchant_is_composed(category, *enchant))
        })
        .collect();
    let index = rng.sample_uniform_below(members.len() as u64)?;
    let enchant = members[usize::try_from(index).expect("an index of the list")];
    let highest = match grade {
        ChestGrade::Mythic => 5,
        ChestGrade::Epic => 3,
        _ => 2,
    }
    .min(canonical_enchant_max_resulting_level(enchant));
    // Every level is half as likely as the one below it.
    let levels: Vec<u64> = (0..highest)
        .map(|level| (100 << (highest - 1 - level)) * if level > 0 { better } else { 100 })
        .collect();
    let level = u8::try_from(rng.sample_weighted(&levels)?).expect("at most five levels") + 1;
    let price =
        canonical_book_appraisal(enchant_catalog_policy(enchant).appraisal_class, level)?.value;
    Ok((ChestGood::Book { enchant, level }, price))
}

fn gear(
    rng: &mut DomainRng,
    depth: MiningDepth,
    better: u64,
) -> Result<(ChestGood, i64), MobChestError> {
    use EquipmentTier as T;
    // Obsidian is the ceiling: Netherite and Graphite only come from the Forge.
    let [low, high] = match depth.index() {
        0..=3 => [(T::Copper, 70), (T::Iron, 30)],
        4..=6 => [(T::Iron, 75), (T::Diamond, 25)],
        7..=10 => [(T::Diamond, 85), (T::Obsidian, 15)],
        _ => [(T::Diamond, 60), (T::Obsidian, 40)],
    };
    let tier = [low.0, high.0][rng.sample_weighted(&[low.1 * 100, high.1 * better])?];
    let slot = rng.sample_uniform_below(SLOTS.len() as u64)?;
    let slot = SLOTS[usize::try_from(slot).expect("an index of the table")];
    let draw =
        u32::try_from(rng.sample_uniform_below(u64::from(ROLL_SCALE))?).expect("below one million");
    let price = recraft_equipment_appraisal(
        base_equipment_appraisal(tier, slot, None)?,
        CreationRoll::from_uniform_ppm_draw(draw)?,
        0,
    )?;
    let recipe =
        forge_recipe(tier, slot).map_err(|error| MobChestError::Recipe(Box::new(error)))?;
    Ok((
        ChestGood::Gear {
            definition_key: recipe.definition_key,
            roll: draw + 1,
        },
        price,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use graphite_core::{OperationId, RootSeed};

    fn rng(seed: u32) -> DomainRng {
        DomainRng::derive(
            RootSeed::from_bytes([7; 32]),
            OperationId::from_uuid(uuid::Uuid::from_u128(u128::from(seed) + 1)),
            "test.chest",
        )
    }

    fn prices() -> ChestPrices {
        [
            ("resource.cobblestone", 18),
            ("resource.deepslate", 42),
            ("resource.coal", 65),
            ("resource.ore.copper", 105),
            ("resource.ore.iron", 190),
            ("resource.leather", 70),
            ("monster_loot.rotten_flesh", 30),
            ("monster_loot.iron_nugget_bundle", 250),
            ("enchant.book.blank", 50_000),
            ("orb.protection.low", 50_000),
            ("utility.totem", 50_000),
            ("orb.slot.normal", 100_000),
            ("orb.slot.special", 300_000),
        ]
        .into_iter()
        .map(|(key, price)| (key.to_owned(), price))
        .collect()
    }

    fn worth(good: &ChestGood, prices: &ChestPrices) -> i64 {
        match good {
            ChestGood::Stack { key } => prices[key],
            ChestGood::Book { enchant, level } => {
                canonical_book_appraisal(enchant_catalog_policy(*enchant).appraisal_class, *level)
                    .unwrap()
                    .value
            }
            ChestGood::Gear { .. } => 0,
        }
    }

    #[test]
    fn an_entry_is_worth_its_budget_on_average() {
        let prices = prices();
        for (family, tolerance) in [
            (ChestFamily::RawMinerals, 0.02),
            (ChestFamily::Reagents, 0.02),
            (ChestFamily::BlankBookBasicUtility, 0.05),
            (ChestFamily::AdvancedUtility, 0.08),
            (ChestFamily::EnchantBook, 0.10),
        ] {
            let entry = ChestEntry {
                family,
                budget: 5_000,
            };
            let runs = 40_000_u32;
            let total: i64 = (0..runs)
                .map(|seed| {
                    let paid = resolve_chest_entry(
                        &mut rng(seed),
                        MiningDepth::Shallow,
                        ChestGrade::Epic,
                        entry,
                        10,
                        &prices,
                    )
                    .unwrap()
                    .unwrap();
                    paid.money
                        + paid
                            .good
                            .map_or(0, |(good, units)| units * worth(&good, &prices))
                })
                .sum();
            let mean = total as f64 / f64::from(runs);
            assert!(
                (mean / 5_000.0 - 1.0).abs() < tolerance,
                "{family:?}: {mean}"
            );
        }
    }

    #[test]
    fn grade_and_depth_gate_books_and_gear() {
        use EnchantAcquisitionSource as S;
        for seed in 0..4_000 {
            for (grade, highest) in [
                (ChestGrade::Rare, 2),
                (ChestGrade::Epic, 3),
                (ChestGrade::Mythic, 5),
            ] {
                let (ChestGood::Book { enchant, level }, _) =
                    book(&mut rng(seed), grade, 120).unwrap()
                else {
                    panic!("a book");
                };
                assert!(level <= highest);
                let source = enchant_catalog_policy(enchant).acquisition_source;
                assert!(match source {
                    S::NormalShopFishingChest | S::FishingChestMidHigh => true,
                    S::FishingChestRare => grade != ChestGrade::Rare,
                    S::FishingChestMythic => grade == ChestGrade::Mythic,
                    _ => false,
                });
            }
            let (
                ChestGood::Gear {
                    definition_key,
                    roll,
                },
                price,
            ) = gear(&mut rng(seed), MiningDepth::AbyssalDepths, 120).unwrap()
            else {
                panic!("gear");
            };
            assert!(definition_key.contains("diamond") || definition_key.contains("obsidian"));
            assert!((1..=ROLL_SCALE).contains(&roll) && price > 0);
        }
    }

    #[test]
    fn a_family_without_priced_goods_pays_its_budget() {
        let entry = ChestEntry {
            family: ChestFamily::BaitFuel,
            budget: 900,
        };
        let paid = resolve_chest_entry(
            &mut rng(1),
            MiningDepth::Shallow,
            ChestGrade::Common,
            entry,
            0,
            &ChestPrices::new(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            paid,
            ChestPayout {
                good: None,
                money: 900
            }
        );
    }
}
