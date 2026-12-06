use serde::Serialize;
use thiserror::Error;

use crate::{
    FishingRodEnchant, FishingRodLevelXEffect, FishingRodLevelXPolicyError,
    fishing_rod_level_x_policy,
};

pub const FISHING_ROD_LINEAR_LEVEL_MIN: u8 = 1;
pub const FISHING_ROD_LINEAR_LEVEL_MAX: u8 = 10;

/// Owner-approved linear per-level effect, in per-mille (1/1,000 = 0.1 percentage point).
///
/// Per-level values are 1/10 of the frozen Level X scalar and are derived from
/// [`fishing_rod_level_x_policy`] so there is exactly one numeric source of truth:
/// Unbreaking 2%, Lure 1.5% action speed, Treasure +8% relative branch weight and Luck of the
/// Sea +6% rare-or-better weight with -3% Junk weight, each multiplied by the level.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "effect", rename_all = "SCREAMING_SNAKE_CASE")]
pub enum FishingRodLinearLevelEffect {
    Unbreaking {
        ignore_normal_rod_durability_event_chance_permille: u16,
    },
    Lure {
        action_speed_rating_permille: u16,
    },
    Treasure {
        treasure_branch_relative_weight_increase_permille: u16,
    },
    LuckOfTheSea {
        rare_species_relative_weight_increase_permille: u16,
        junk_relative_weight_decrease_permille: u16,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct FishingRodLinearLevelPolicy {
    pub enchant: FishingRodEnchant,
    pub level: u8,
    pub effect: FishingRodLinearLevelEffect,
}

#[derive(Clone, Copy, Debug, Error, Eq, PartialEq)]
pub enum FishingRodLinearLevelError {
    #[error("linear Fishing enchant level must be within I-X (1..=10); got {0}")]
    LevelOutOfRange(u8),
    #[error("Fishing Rod enchant {0:?} has no owner-approved linear per-level scalar")]
    NotLinearScalar(FishingRodEnchant),
    #[error(transparent)]
    LevelX(#[from] FishingRodLevelXPolicyError),
}

/// Resolves the exact linear per-level scalar for Unbreaking, Lure, Treasure or Luck of the Sea.
///
/// Level X reproduces the frozen Level X policy exactly. This is a pre-cap, pre-normalization
/// scalar: it neither applies shared caps nor normalizes weights nor draws RNG.
pub fn fishing_rod_linear_level_policy(
    enchant: FishingRodEnchant,
    level: u8,
) -> Result<FishingRodLinearLevelPolicy, FishingRodLinearLevelError> {
    if !(FISHING_ROD_LINEAR_LEVEL_MIN..=FISHING_ROD_LINEAR_LEVEL_MAX).contains(&level) {
        return Err(FishingRodLinearLevelError::LevelOutOfRange(level));
    }
    let level_u16 = u16::from(level);
    // Level X percent × level = per-level percent × 10 × level / 10 = per-mille at `level`.
    let permille = |percent_at_x: u8| u16::from(percent_at_x) * level_u16;
    let effect = match fishing_rod_level_x_policy(enchant)?.effect {
        FishingRodLevelXEffect::Unbreaking {
            ignore_normal_rod_durability_event_chance_percent,
        } => FishingRodLinearLevelEffect::Unbreaking {
            ignore_normal_rod_durability_event_chance_permille: permille(
                ignore_normal_rod_durability_event_chance_percent,
            ),
        },
        FishingRodLevelXEffect::Lure {
            action_speed_rating_percent,
            ..
        } => FishingRodLinearLevelEffect::Lure {
            action_speed_rating_permille: permille(action_speed_rating_percent),
        },
        FishingRodLevelXEffect::Treasure {
            treasure_branch_relative_weight_increase_percent,
            ..
        } => FishingRodLinearLevelEffect::Treasure {
            treasure_branch_relative_weight_increase_permille: permille(
                treasure_branch_relative_weight_increase_percent,
            ),
        },
        FishingRodLevelXEffect::LuckOfTheSea {
            rare_species_relative_weight_increase_percent,
            junk_relative_weight_decrease_percent,
            ..
        } => FishingRodLinearLevelEffect::LuckOfTheSea {
            rare_species_relative_weight_increase_permille: permille(
                rare_species_relative_weight_increase_percent,
            ),
            junk_relative_weight_decrease_permille: permille(junk_relative_weight_decrease_percent),
        },
        FishingRodLevelXEffect::Luck { .. } => {
            return Err(FishingRodLinearLevelError::NotLinearScalar(enchant));
        }
    };
    Ok(FishingRodLinearLevelPolicy {
        enchant,
        level,
        effect,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn effect(enchant: FishingRodEnchant, level: u8) -> FishingRodLinearLevelEffect {
        fishing_rod_linear_level_policy(enchant, level)
            .unwrap()
            .effect
    }

    #[test]
    fn per_level_values_match_the_owner_approved_linear_scalars() {
        assert_eq!(
            effect(FishingRodEnchant::Unbreaking, 1),
            FishingRodLinearLevelEffect::Unbreaking {
                ignore_normal_rod_durability_event_chance_permille: 20
            }
        );
        assert_eq!(
            effect(FishingRodEnchant::Lure, 3),
            FishingRodLinearLevelEffect::Lure {
                action_speed_rating_permille: 45
            }
        );
        assert_eq!(
            effect(FishingRodEnchant::Treasure, 5),
            FishingRodLinearLevelEffect::Treasure {
                treasure_branch_relative_weight_increase_permille: 400
            }
        );
        assert_eq!(
            effect(FishingRodEnchant::LuckOfTheSea, 2),
            FishingRodLinearLevelEffect::LuckOfTheSea {
                rare_species_relative_weight_increase_permille: 120,
                junk_relative_weight_decrease_permille: 60
            }
        );
    }

    #[test]
    fn level_ten_equals_the_frozen_level_x_policy() {
        assert_eq!(
            effect(FishingRodEnchant::Lure, 10),
            FishingRodLinearLevelEffect::Lure {
                action_speed_rating_permille: 150
            }
        );
        assert_eq!(
            effect(FishingRodEnchant::Treasure, 10),
            FishingRodLinearLevelEffect::Treasure {
                treasure_branch_relative_weight_increase_permille: 800
            }
        );
        assert_eq!(
            effect(FishingRodEnchant::LuckOfTheSea, 10),
            FishingRodLinearLevelEffect::LuckOfTheSea {
                rare_species_relative_weight_increase_permille: 600,
                junk_relative_weight_decrease_permille: 300
            }
        );
        assert_eq!(
            effect(FishingRodEnchant::Unbreaking, 10),
            FishingRodLinearLevelEffect::Unbreaking {
                ignore_normal_rod_durability_event_chance_permille: 200
            }
        );
    }

    #[test]
    fn out_of_range_levels_and_unscaled_enchants_fail_closed() {
        for level in [0, 11, u8::MAX] {
            assert_eq!(
                fishing_rod_linear_level_policy(FishingRodEnchant::Lure, level),
                Err(FishingRodLinearLevelError::LevelOutOfRange(level))
            );
        }
        assert_eq!(
            fishing_rod_linear_level_policy(FishingRodEnchant::Luck, 5),
            Err(FishingRodLinearLevelError::NotLinearScalar(
                FishingRodEnchant::Luck
            ))
        );
        assert!(matches!(
            fishing_rod_linear_level_policy(FishingRodEnchant::Mending, 1),
            Err(FishingRodLinearLevelError::LevelX(
                FishingRodLevelXPolicyError::DedicatedPolicy(FishingRodEnchant::Mending)
            ))
        ));
    }
}
