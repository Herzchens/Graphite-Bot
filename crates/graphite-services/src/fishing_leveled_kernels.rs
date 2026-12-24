//! Level I-X kernels for the linear Fishing enchants (Unbreaking, Lure, Treasure, Luck of the Sea).
//!
//! Every kernel is derived from the single owner-approved linear per-level policy
//! (`fishing_rod_linear_level_policy`) and is reduced by the greatest common divisor so that at
//! level X (or with no modifier) it reproduces the legacy exact-X / baseline integer weights and
//! therefore the same pinned RNG mapping. The Treasure branch factor and the Luck of the Sea Junk
//! factor act on different branches and the Luck of the Sea species factor acts on species rows, so
//! they compose multiplicatively without a shared cap (PROPOSED; see `docs/PLAN_DEVIATIONS.md`).

use thiserror::Error;

use crate::{
    ActionSpeedBonus, ActionSpeedPolicyError, FishingArea, FishingCatchBranch, FishingRarity,
    FishingRodEnchant, FishingRodLinearLevelEffect, FishingRodLinearLevelError,
    MANUAL_FISHING_RNG_PPM_SCALE, ManualFishingPpmDrawV1, ManualFishingRngContext,
    ManualFishingRngDrawError, ManualFishingUnbreakingXWearPreviewV1, ManualFishingWeightedDrawV1,
    ManualMineFishCooldownPolicy, fishing_area_species_pool, fishing_base_catch_branch_policy,
    fishing_rod_linear_level_policy, fishing_species_policy, manual_mine_fish_cooldown_policy,
};

/// Relative weight changes on one axis add up (owner decision of 6 December 2026); they never
/// multiply each other. `the_bonuses_of_one_axis_add_up` ties these to their source policies.
const TREASURE_BAIT_TREASURE_PERMILLE: u64 = 150;
const TREASURE_BAIT_JUNK_PERMILLE: u64 = 100;
const RARE_BAIT_PERMILLE: u64 = 120;
/// Treasure branch and Rare-or-better species alike.
const GOLD_ROD_PERMILLE: u64 = 10 * crate::GOLD_ROD_TREASURE_RELATIVE_WEIGHT_PERCENT as u64;

const BRANCHES: [FishingCatchBranch; 3] = [
    FishingCatchBranch::Fish,
    FishingCatchBranch::Junk,
    FishingCatchBranch::Treasure,
];

#[derive(Debug, Error)]
pub enum ManualFishingLeveledKernelError {
    #[error(transparent)]
    Level(#[from] FishingRodLinearLevelError),
    #[error(transparent)]
    ActionSpeed(#[from] ActionSpeedPolicyError),
    #[error(transparent)]
    Rng(#[from] ManualFishingRngDrawError),
    #[error("leveled Fishing policy returned an unexpected effect")]
    UnexpectedEffect,
    #[error("leveled Fishing weights exceeded the supported integer range")]
    ArithmeticOverflow,
}

fn gcd(mut left: u64, mut right: u64) -> u64 {
    while right != 0 {
        (left, right) = (right, left % right);
    }
    left
}

fn reduce_by_gcd(weights: &mut [u64]) {
    let divisor = weights.iter().copied().fold(0, gcd);
    if divisor > 1 {
        for weight in weights {
            *weight /= divisor;
        }
    }
}

/// Unbreaking level `level` (I-X): ordinary-event prevention chance in PPM (20 per mille per level).
pub fn resolve_manual_fishing_unbreaking_wear_v2(
    rng: ManualFishingRngContext,
    level: u8,
) -> Result<ManualFishingUnbreakingXWearPreviewV1, ManualFishingLeveledKernelError> {
    let FishingRodLinearLevelEffect::Unbreaking {
        ignore_normal_rod_durability_event_chance_permille,
    } = fishing_rod_linear_level_policy(FishingRodEnchant::Unbreaking, level)?.effect
    else {
        return Err(ManualFishingLeveledKernelError::UnexpectedEffect);
    };
    let chance_ppm = u32::from(ignore_normal_rod_durability_event_chance_permille) * 1_000;
    let draw_ppm = rng.sample_ppm_v1(ManualFishingPpmDrawV1::UnbreakingOrdinaryWear)?;
    debug_assert!(chance_ppm <= MANUAL_FISHING_RNG_PPM_SCALE);
    Ok(ManualFishingUnbreakingXWearPreviewV1 {
        draw_ppm,
        chance_ppm,
        prevented: draw_ppm < chance_ppm,
    })
}

/// Manual Fishing cooldown for an optional Lure level through the shared action-speed bucket.
pub fn manual_fishing_leveled_cooldown_v2(
    lure_level: Option<u8>,
) -> Result<ManualMineFishCooldownPolicy, ManualFishingLeveledKernelError> {
    manual_fishing_rod_cooldown_v3(lure_level, false, 0)
}

/// Lure and the Gold Rod's +10% add in the shared action-speed bucket.
pub fn manual_fishing_rod_cooldown_v3(
    lure_level: Option<u8>,
    gold_rod: bool,
    event_speed_bp: u64,
) -> Result<ManualMineFishCooldownPolicy, ManualFishingLeveledKernelError> {
    let mut bonuses = Vec::new();
    if let Some(level) = lure_level {
        let FishingRodLinearLevelEffect::Lure {
            action_speed_rating_permille,
        } = fishing_rod_linear_level_policy(FishingRodEnchant::Lure, level)?.effect
        else {
            return Err(ManualFishingLeveledKernelError::UnexpectedEffect);
        };
        bonuses.push(ActionSpeedBonus::new(
            u64::from(action_speed_rating_permille),
            1_000,
        )?);
    }
    if gold_rod {
        bonuses.push(ActionSpeedBonus::new(
            u64::from(crate::GOLD_ROD_ACTION_SPEED_RATING_PERCENT),
            100,
        )?);
    }
    if event_speed_bp > 0 {
        bonuses.push(ActionSpeedBonus::new(event_speed_bp, 10_000)?);
    }
    Ok(manual_mine_fish_cooldown_policy(&bonuses)?)
}

/// Integer CatchBranch weights (Fish, Junk, Treasure) for optional Treasure and Luck of the Sea levels.
pub fn manual_fishing_leveled_branch_weights_v2(
    treasure_level: Option<u8>,
    luck_of_sea_level: Option<u8>,
    treasure_bait: bool,
    gold_rod: bool,
) -> Result<[u64; 3], ManualFishingLeveledKernelError> {
    let factors =
        branch_factors_permille(treasure_level, luck_of_sea_level, treasure_bait, gold_rod)?;
    let mut weights: [u64; 3] = std::array::from_fn(|index| {
        u64::from(fishing_base_catch_branch_policy(BRANCHES[index]).relative_weight)
            * factors[index]
    });
    reduce_by_gcd(&mut weights);
    Ok(weights)
}

/// Fish, Junk and Treasure weight factors in thousandths of the base weight.
pub(crate) fn branch_factors_permille(
    treasure_level: Option<u8>,
    luck_of_sea_level: Option<u8>,
    treasure_bait: bool,
    gold_rod: bool,
) -> Result<[u64; 3], ManualFishingLeveledKernelError> {
    let treasure_permille = match treasure_level {
        Some(level) => {
            let FishingRodLinearLevelEffect::Treasure {
                treasure_branch_relative_weight_increase_permille,
            } = fishing_rod_linear_level_policy(FishingRodEnchant::Treasure, level)?.effect
            else {
                return Err(ManualFishingLeveledKernelError::UnexpectedEffect);
            };
            treasure_branch_relative_weight_increase_permille
        }
        None => 0,
    };
    let junk_decrease_permille = match luck_of_sea_level {
        Some(level) => {
            let FishingRodLinearLevelEffect::LuckOfTheSea {
                junk_relative_weight_decrease_permille,
                ..
            } = fishing_rod_linear_level_policy(FishingRodEnchant::LuckOfTheSea, level)?.effect
            else {
                return Err(ManualFishingLeveledKernelError::UnexpectedEffect);
            };
            junk_relative_weight_decrease_permille
        }
        None => 0,
    };
    let bait = u64::from(treasure_bait);
    Ok([
        1_000,
        1_000_u64
            .checked_sub(u64::from(junk_decrease_permille) + bait * TREASURE_BAIT_JUNK_PERMILLE)
            .ok_or(ManualFishingLeveledKernelError::ArithmeticOverflow)?,
        1_000
            + u64::from(treasure_permille)
            + bait * TREASURE_BAIT_TREASURE_PERMILLE
            + u64::from(gold_rod) * GOLD_ROD_PERMILLE,
    ])
}

/// Selects the CatchBranch on the pinned domain from the leveled weights.
pub fn resolve_manual_fishing_leveled_branch_v2(
    rng: ManualFishingRngContext,
    treasure_level: Option<u8>,
    luck_of_sea_level: Option<u8>,
    treasure_bait: bool,
    gold_rod: bool,
) -> Result<FishingCatchBranch, ManualFishingLeveledKernelError> {
    let weights = manual_fishing_leveled_branch_weights_v2(
        treasure_level,
        luck_of_sea_level,
        treasure_bait,
        gold_rod,
    )?;
    let selected = rng.sample_weighted_v1(ManualFishingWeightedDrawV1::CatchBranch, &weights)?;
    Ok(BRANCHES[selected])
}

/// Integer species weights for one area with an optional Luck of the Sea level.
pub fn manual_fishing_leveled_species_weights_v2(
    area: FishingArea,
    luck_of_sea_level: Option<u8>,
    rare_bait: bool,
    gold_rod: bool,
) -> Result<Vec<u64>, ManualFishingLeveledKernelError> {
    let rare_permille = match luck_of_sea_level {
        Some(level) => {
            let FishingRodLinearLevelEffect::LuckOfTheSea {
                rare_species_relative_weight_increase_permille,
                ..
            } = fishing_rod_linear_level_policy(FishingRodEnchant::LuckOfTheSea, level)?.effect
            else {
                return Err(ManualFishingLeveledKernelError::UnexpectedEffect);
            };
            rare_species_relative_weight_increase_permille
        }
        None => 0,
    };
    let bonus_permille = u64::from(rare_permille)
        + u64::from(rare_bait) * RARE_BAIT_PERMILLE
        + u64::from(gold_rod) * GOLD_ROD_PERMILLE;
    let mut weights = fishing_area_species_pool(area)
        .iter()
        .map(|row| {
            let boosted = matches!(
                fishing_species_policy(row.species).rarity,
                FishingRarity::Rare
                    | FishingRarity::Epic
                    | FishingRarity::Legendary
                    | FishingRarity::Mythic
            );
            let factor = if boosted {
                1_000 + bonus_permille
            } else {
                1_000
            };
            u64::from(row.pool_weight) * factor
        })
        .collect::<Vec<_>>();
    // Without Luck of the Sea keep the canonical pool weights verbatim so the pinned FishSpecies
    // draw maps exactly like the legacy path; only a boosted pool is gcd-reduced.
    if bonus_permille != 0 {
        reduce_by_gcd(&mut weights);
    } else {
        weights = fishing_area_species_pool(area)
            .iter()
            .map(|row| u64::from(row.pool_weight))
            .collect();
    }
    Ok(weights)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        resolve_manual_fishing_treasure_x_branch_v1, resolve_manual_fishing_unbreaking_x_wear_v1,
        resolve_manual_fishing_unmodified_base_branch_v1,
    };

    fn contexts() -> impl Iterator<Item = ManualFishingRngContext> {
        (0..64_u8).map(|seed| ManualFishingRngContext::for_test(seed, u128::from(seed) + 1))
    }

    #[test]
    fn no_modifier_weights_equal_the_baseline_branch_weights() {
        assert_eq!(
            manual_fishing_leveled_branch_weights_v2(None, None, false, false).unwrap(),
            [176, 17, 7]
        );
        for rng in contexts() {
            assert_eq!(
                resolve_manual_fishing_leveled_branch_v2(rng, None, None, false, false).unwrap(),
                resolve_manual_fishing_unmodified_base_branch_v1(rng).unwrap()
            );
        }
    }

    #[test]
    fn treasure_level_x_equals_the_frozen_exact_x_branch_selection() {
        assert_eq!(
            manual_fishing_leveled_branch_weights_v2(Some(10), None, false, false).unwrap(),
            [880, 85, 63]
        );
        for rng in contexts() {
            assert_eq!(
                resolve_manual_fishing_leveled_branch_v2(rng, Some(10), None, false, false)
                    .unwrap(),
                resolve_manual_fishing_treasure_x_branch_v1(rng).unwrap()
            );
        }
    }

    #[test]
    fn luck_of_sea_x_junk_weight_is_exactly_seven_tenths() {
        assert_eq!(
            manual_fishing_leveled_branch_weights_v2(None, Some(10), false, false).unwrap(),
            [1_760, 119, 70]
        );
        let combined =
            manual_fishing_leveled_branch_weights_v2(Some(10), Some(10), false, false).unwrap();
        assert!(
            combined[1] * 176 < combined[0] * 17,
            "Junk shrinks relative to Fish"
        );
        assert!(
            combined[2] * 176 > combined[0] * 7,
            "Treasure grows relative to Fish"
        );
    }

    #[test]
    fn species_weights_with_no_luck_equal_the_canonical_pool_and_boost_only_rare_rows() {
        for area in [FishingArea::River, FishingArea::DeepSea, FishingArea::Abyss] {
            let pool = fishing_area_species_pool(area);
            let plain =
                manual_fishing_leveled_species_weights_v2(area, None, false, false).unwrap();
            assert_eq!(
                plain,
                pool.iter()
                    .map(|row| u64::from(row.pool_weight))
                    .collect::<Vec<_>>()
            );
            let boosted =
                manual_fishing_leveled_species_weights_v2(area, Some(10), false, false).unwrap();
            let rare_index = |index: usize| {
                matches!(
                    fishing_species_policy(pool[index].species).rarity,
                    FishingRarity::Rare
                        | FishingRarity::Epic
                        | FishingRarity::Legendary
                        | FishingRarity::Mythic
                )
            };
            // Cross-multiplied relative weight: boosted rows gain exactly 8/5, others are unchanged.
            for first in 0..pool.len() {
                for second in 0..pool.len() {
                    let before = u128::from(plain[first]) * u128::from(boosted[second]);
                    let after = u128::from(plain[second]) * u128::from(boosted[first]);
                    match (rare_index(first), rare_index(second)) {
                        (true, false) => assert_eq!(before * 8, after * 5, "rare vs common"),
                        (false, true) => assert_eq!(before * 5, after * 8, "common vs rare"),
                        _ => assert_eq!(before, after),
                    }
                }
            }
        }
    }

    #[test]
    fn unbreaking_level_x_wear_equals_the_frozen_x_kernel_and_scales_linearly() {
        for rng in contexts() {
            assert_eq!(
                resolve_manual_fishing_unbreaking_wear_v2(rng, 10).unwrap(),
                resolve_manual_fishing_unbreaking_x_wear_v1(rng).unwrap()
            );
            for level in 1..=10_u8 {
                let wear = resolve_manual_fishing_unbreaking_wear_v2(rng, level).unwrap();
                assert_eq!(wear.chance_ppm, 20_000 * u32::from(level));
                assert_eq!(wear.prevented, wear.draw_ppm < wear.chance_ppm);
            }
        }
    }

    #[test]
    fn lure_cooldown_levels_are_monotonic_and_x_is_8696_ms() {
        assert_eq!(
            manual_fishing_leveled_cooldown_v2(None)
                .unwrap()
                .cooldown_millis,
            10_000
        );
        assert_eq!(
            manual_fishing_leveled_cooldown_v2(Some(10))
                .unwrap()
                .cooldown_millis,
            8_696
        );
        let mut previous = 10_000;
        for level in 1..=10_u8 {
            let cooldown = manual_fishing_leveled_cooldown_v2(Some(level))
                .unwrap()
                .cooldown_millis;
            assert!(cooldown < previous && cooldown >= 7_500);
            previous = cooldown;
        }
        // Events add to the same capped bucket.
        let with_event = |lure, bp| {
            manual_fishing_rod_cooldown_v3(lure, false, bp)
                .unwrap()
                .cooldown_millis
        };
        assert_eq!(with_event(None, 1_000), 9_091);
        assert!(with_event(Some(10), 1_000) < 8_696);
        assert_eq!(with_event(Some(10), 10_000), 7_500);
    }

    #[test]
    fn treasure_bait_scales_branch_weights_by_its_exact_frozen_ratios() {
        // 176 x 20 : 17 x 18 : 7 x 23, already coprime.
        assert_eq!(
            manual_fishing_leveled_branch_weights_v2(None, None, true, false).unwrap(),
            [3520, 306, 161]
        );
        let combined =
            manual_fishing_leveled_branch_weights_v2(Some(10), None, true, false).unwrap();
        assert_eq!(combined[2] * 176 * 1000, combined[0] * 7 * 1950);
    }

    #[test]
    fn the_bonuses_of_one_axis_add_up() {
        assert_eq!(
            crate::GOLD_ROD_TREASURE_RELATIVE_WEIGHT_PERCENT,
            crate::GOLD_ROD_RARE_OR_BETTER_RELATIVE_WEIGHT_PERCENT
        );
        // Treasure X +80%, Treasure Bait +15%, Gold Rod +15%; Luck of the Sea X and the bait take
        // 30% and 10% off Junk.
        let [fish, junk, treasure] =
            manual_fishing_leveled_branch_weights_v2(Some(10), Some(10), true, true).unwrap();
        assert_eq!(treasure * 176 * 100, fish * 7 * 210);
        assert_eq!(junk * 176 * 100, fish * 17 * 60);
        // Luck of the Sea X +60%, Rare Bait +12%, Gold Rod +15% on Rare or better.
        let area = FishingArea::River;
        let plain = manual_fishing_leveled_species_weights_v2(area, None, false, false).unwrap();
        let all = manual_fishing_leveled_species_weights_v2(area, Some(10), true, true).unwrap();
        let rarity = |index: usize| {
            fishing_species_policy(fishing_area_species_pool(area)[index].species).rarity
        };
        assert_eq!(rarity(0), FishingRarity::Common);
        let pike = 3;
        assert_eq!(rarity(pike), FishingRarity::Rare);
        assert_eq!(all[pike] * plain[0] * 100, plain[pike] * all[0] * 187);
    }

    #[test]
    fn rare_bait_boosts_only_rare_or_better_species_rows() {
        for area in [FishingArea::River, FishingArea::DeepSea] {
            let plain =
                manual_fishing_leveled_species_weights_v2(area, None, false, false).unwrap();
            let baited =
                manual_fishing_leveled_species_weights_v2(area, None, true, false).unwrap();
            for (index, row) in fishing_area_species_pool(area).iter().enumerate() {
                let boosted = matches!(
                    fishing_species_policy(row.species).rarity,
                    FishingRarity::Rare
                        | FishingRarity::Epic
                        | FishingRarity::Legendary
                        | FishingRarity::Mythic
                );
                // baited/plain cross-ratio against the first row is 28/25 for boosted rows.
                let lhs = u128::from(baited[index]) * u128::from(plain[0]);
                let rhs = u128::from(baited[0]) * u128::from(plain[index]);
                let first_boosted = matches!(
                    fishing_species_policy(fishing_area_species_pool(area)[0].species).rarity,
                    FishingRarity::Rare
                        | FishingRarity::Epic
                        | FishingRarity::Legendary
                        | FishingRarity::Mythic
                );
                match (boosted, first_boosted) {
                    (true, false) => assert_eq!(lhs * 25, rhs * 28),
                    (false, true) => assert_eq!(lhs * 28, rhs * 25),
                    _ => assert_eq!(lhs, rhs),
                }
            }
        }
    }
}
