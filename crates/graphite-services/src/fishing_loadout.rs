use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{
    BAIT_RACK_MAX_LEVEL, CanonicalEnchant, EquipmentTier, EquippedFishingRodKind,
    FISHING_ROD_LINEAR_LEVEL_MAX, FishingBait, MULTI_TREASURE_MAX_LEVEL, MULTICATCH_MAX_LEVEL,
    SHARP_HOOK_MAX_LEVEL, STRENGTHEN_MAX_LEVEL, canonical_enchant_max_resulting_level,
};

/// Typed, validated modifier loadout of one ordinary manual Fishing cast.
///
/// The loadout is derived only from the locked Rod/enchant snapshot and the consumed-bait
/// settlement owned by the cast transaction; callers never choose it. Every supported modifier
/// acts on a different, independently pinned stage (branch, quantity, capability, over-cap, wear,
/// cooldown, capacity), so any combination of the fields below composes without a new
/// gameplay rule. Unsupported content (Gold Rod) is rejected rather than approximated.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct ManualFishingLoadoutV1 {
    /// Gold Rod side-grade: +10% speed, +15% rare-or-better species and Treasure weight.
    #[serde(default)]
    pub gold_rod: bool,
    pub strengthen: Option<u8>,
    pub sharp_hook: Option<u8>,
    /// Fishing Rod Treasure level I-X (+8% relative Treasure branch weight per level).
    pub treasure: Option<u8>,
    /// Unbreaking level I-X (2% ordinary-wear prevention per level).
    pub unbreaking: Option<u8>,
    /// Lure level I-X (1.5% action speed per level).
    pub lure: Option<u8>,
    /// Luck of the Sea level I-X (+6% rare-or-better species, -3% Junk per level).
    pub luck_of_the_sea: Option<u8>,
    /// Plain Luck level I-X (+2% expected size value per level).
    #[serde(default)]
    pub luck: Option<u8>,
    pub multicatch: Option<u8>,
    pub multi_treasure: Option<u8>,
    pub bait_rack: Option<u8>,
    /// Mending I (manual restoration from newly earned Activity EXP).
    #[serde(default)]
    pub mending: bool,
    pub sturdy_bait: bool,
    pub school_bait: bool,
    /// Treasure Bait (Treasure branch x23/20, Junk x9/10).
    #[serde(default)]
    pub treasure_bait: bool,
    /// Rare Bait (rare-or-better species rows x28/25).
    #[serde(default)]
    pub rare_bait: bool,
    /// Quality Bait (sampled weight center x21/20, non-normal variants x11/10).
    #[serde(default)]
    pub quality_bait: bool,
    /// +N of the Rod.
    #[serde(default)]
    pub upgrade_level: u64,
    /// Special enchants, which only matter to upgrades, repairs and stat rerolls.
    #[serde(default)]
    pub utility_enchants: u8,
}

#[derive(Clone, Copy, Debug, Error, Eq, PartialEq)]
pub enum ManualFishingLoadoutError {
    #[error("Rod enchant {0:?} has no composed Fishing semantics")]
    UnsupportedEnchant(CanonicalEnchant),
    #[error("Rod enchant {0:?} appears more than once")]
    DuplicateEnchant(CanonicalEnchant),
    #[error("Rod enchant {0:?} level {1} is outside the supported composed range")]
    LevelOutOfRange(CanonicalEnchant, u8),
    #[error("consumed bait {0:?} appears more than once")]
    DuplicateBait(FishingBait),
}

impl ManualFishingLoadoutV1 {
    /// Derives and validates the loadout from locked state.
    pub fn from_locked_state(
        rod: EquippedFishingRodKind,
        embedded_enchants: impl IntoIterator<Item = (CanonicalEnchant, u8)>,
        consumed_baits: impl IntoIterator<Item = FishingBait>,
    ) -> Result<Self, ManualFishingLoadoutError> {
        // The Starter Rod holds bait like any basic Rod (Spec §19); it can never carry enchants.
        let mut loadout = Self {
            gold_rod: matches!(
                rod,
                EquippedFishingRodKind::Ordinary {
                    tier: EquipmentTier::Gold
                }
            ),
            ..Self::default()
        };
        let mut seen: Vec<CanonicalEnchant> = Vec::new();
        for (enchant, level) in embedded_enchants {
            if seen.contains(&enchant) {
                return Err(ManualFishingLoadoutError::DuplicateEnchant(enchant));
            }
            seen.push(enchant);
            let ranged = |max: u8| {
                if (1..=max).contains(&level) {
                    Ok(level)
                } else {
                    Err(ManualFishingLoadoutError::LevelOutOfRange(enchant, level))
                }
            };
            match enchant {
                CanonicalEnchant::Strengthen => {
                    loadout.strengthen = Some(ranged(STRENGTHEN_MAX_LEVEL)?);
                }
                CanonicalEnchant::SharpHook => {
                    loadout.sharp_hook = Some(ranged(SHARP_HOOK_MAX_LEVEL)?);
                }
                CanonicalEnchant::Multicatch => {
                    loadout.multicatch = Some(ranged(MULTICATCH_MAX_LEVEL)?);
                }
                CanonicalEnchant::MultiTreasure => {
                    loadout.multi_treasure = Some(ranged(MULTI_TREASURE_MAX_LEVEL)?);
                }
                CanonicalEnchant::BaitRack => {
                    loadout.bait_rack = Some(ranged(BAIT_RACK_MAX_LEVEL)?);
                }
                CanonicalEnchant::FishingRodTreasure => {
                    loadout.treasure = Some(ranged(FISHING_ROD_LINEAR_LEVEL_MAX)?);
                }
                CanonicalEnchant::LuckOfTheSea => {
                    loadout.luck_of_the_sea = Some(ranged(FISHING_ROD_LINEAR_LEVEL_MAX)?);
                }
                CanonicalEnchant::Luck => {
                    loadout.luck = Some(ranged(FISHING_ROD_LINEAR_LEVEL_MAX)?);
                }
                CanonicalEnchant::Mending => {
                    ranged(canonical_enchant_max_resulting_level(
                        CanonicalEnchant::Mending,
                    ))?;
                    loadout.mending = true;
                }
                CanonicalEnchant::Unbreaking => {
                    loadout.unbreaking = Some(ranged(FISHING_ROD_LINEAR_LEVEL_MAX)?);
                }
                CanonicalEnchant::Lure => {
                    loadout.lure = Some(ranged(FISHING_ROD_LINEAR_LEVEL_MAX)?);
                }
                CanonicalEnchant::Stabilize
                | CanonicalEnchant::Sparkling
                | CanonicalEnchant::Empowering
                | CanonicalEnchant::Grinding
                | CanonicalEnchant::Mosaic
                | CanonicalEnchant::Carving
                | CanonicalEnchant::Master => loadout.utility_enchants += 1,
                other => return Err(ManualFishingLoadoutError::UnsupportedEnchant(other)),
            }
        }

        for bait in consumed_baits {
            let flag = match bait {
                FishingBait::Sturdy => &mut loadout.sturdy_bait,
                FishingBait::School => &mut loadout.school_bait,
                FishingBait::Treasure => &mut loadout.treasure_bait,
                FishingBait::Rare => &mut loadout.rare_bait,
                FishingBait::Quality => &mut loadout.quality_bait,
            };
            if *flag {
                return Err(ManualFishingLoadoutError::DuplicateBait(bait));
            }
            *flag = true;
        }
        Ok(loadout)
    }

    /// Number of active gameplay modifiers, counting Bait Rack and consumed baits.
    #[must_use]
    pub fn modifier_count(self) -> u8 {
        u8::from(self.gold_rod)
            + u8::from(self.strengthen.is_some())
            + u8::from(self.sharp_hook.is_some())
            + u8::from(self.treasure.is_some())
            + u8::from(self.unbreaking.is_some())
            + u8::from(self.lure.is_some())
            + u8::from(self.luck_of_the_sea.is_some())
            + u8::from(self.luck.is_some())
            + u8::from(self.multicatch.is_some())
            + u8::from(self.multi_treasure.is_some())
            + u8::from(self.bait_rack.is_some())
            + u8::from(self.mending)
            + u8::from(self.sturdy_bait)
            + u8::from(self.school_bait)
            + u8::from(self.treasure_bait)
            + u8::from(self.rare_bait)
            + u8::from(self.quality_bait)
            + u8::from(self.upgrade_level > 0)
            + self.utility_enchants
    }

    /// Whether the cast consumed this bait category.
    #[must_use]
    pub fn consumes(self, bait: FishingBait) -> bool {
        match bait {
            FishingBait::Sturdy => self.sturdy_bait,
            FishingBait::School => self.school_bait,
            FishingBait::Treasure => self.treasure_bait,
            FishingBait::Rare => self.rare_bait,
            FishingBait::Quality => self.quality_bait,
        }
    }

    #[must_use]
    pub fn consumed_bait_categories(self) -> u8 {
        u8::from(self.sturdy_bait)
            + u8::from(self.school_bait)
            + u8::from(self.treasure_bait)
            + u8::from(self.rare_bait)
            + u8::from(self.quality_bait)
    }

    /// The consumed bait categories in canonical order.
    #[must_use]
    pub fn consumed_baits(self) -> Vec<FishingBait> {
        let mut baits = Vec::with_capacity(5);
        if self.sturdy_bait {
            baits.push(FishingBait::Sturdy);
        }
        if self.school_bait {
            baits.push(FishingBait::School);
        }
        if self.treasure_bait {
            baits.push(FishingBait::Treasure);
        }
        if self.rare_bait {
            baits.push(FishingBait::Rare);
        }
        if self.quality_bait {
            baits.push(FishingBait::Quality);
        }
        baits
    }

    /// Re-validates a persisted loadout (used by terminal receipt validation).
    pub fn validate(self) -> Result<(), ManualFishingLoadoutError> {
        let mut enchants: Vec<(CanonicalEnchant, u8)> = Vec::new();
        let mut push = |enchant, level| enchants.push((enchant, level));
        if let Some(level) = self.strengthen {
            push(CanonicalEnchant::Strengthen, level);
        }
        if let Some(level) = self.sharp_hook {
            push(CanonicalEnchant::SharpHook, level);
        }
        if let Some(level) = self.multicatch {
            push(CanonicalEnchant::Multicatch, level);
        }
        if let Some(level) = self.multi_treasure {
            push(CanonicalEnchant::MultiTreasure, level);
        }
        if let Some(level) = self.bait_rack {
            push(CanonicalEnchant::BaitRack, level);
        }
        if let Some(level) = self.treasure {
            push(CanonicalEnchant::FishingRodTreasure, level);
        }
        if let Some(level) = self.luck_of_the_sea {
            push(CanonicalEnchant::LuckOfTheSea, level);
        }
        if let Some(level) = self.luck {
            push(CanonicalEnchant::Luck, level);
        }
        if self.mending {
            push(
                CanonicalEnchant::Mending,
                canonical_enchant_max_resulting_level(CanonicalEnchant::Mending),
            );
        }
        if let Some(level) = self.unbreaking {
            push(CanonicalEnchant::Unbreaking, level);
        }
        if let Some(level) = self.lure {
            push(CanonicalEnchant::Lure, level);
        }
        let mut baits = Vec::new();
        if self.sturdy_bait {
            baits.push(FishingBait::Sturdy);
        }
        if self.school_bait {
            baits.push(FishingBait::School);
        }
        if self.treasure_bait {
            baits.push(FishingBait::Treasure);
        }
        if self.rare_bait {
            baits.push(FishingBait::Rare);
        }
        if self.quality_bait {
            baits.push(FishingBait::Quality);
        }
        Self::from_locked_state(
            EquippedFishingRodKind::Ordinary {
                tier: EquipmentTier::Wood,
            },
            enchants,
            baits,
        )
        .map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WOOD: EquippedFishingRodKind = EquippedFishingRodKind::Ordinary {
        tier: EquipmentTier::Wood,
    };

    fn x(enchant: CanonicalEnchant) -> u8 {
        canonical_enchant_max_resulting_level(enchant)
    }

    #[test]
    fn empty_and_multi_modifier_loadouts_parse_exactly() {
        let empty = ManualFishingLoadoutV1::from_locked_state(WOOD, [], []).unwrap();
        assert_eq!(empty, ManualFishingLoadoutV1::default());
        assert_eq!(empty.modifier_count(), 0);

        let loadout = ManualFishingLoadoutV1::from_locked_state(
            WOOD,
            [
                (CanonicalEnchant::Strengthen, 4),
                (
                    CanonicalEnchant::Unbreaking,
                    x(CanonicalEnchant::Unbreaking),
                ),
                (CanonicalEnchant::BaitRack, 2),
            ],
            [FishingBait::School, FishingBait::Sturdy],
        )
        .unwrap();
        assert_eq!(loadout.strengthen, Some(4));
        assert!(loadout.unbreaking == Some(10) && loadout.school_bait && loadout.sturdy_bait);
        assert_eq!(loadout.bait_rack, Some(2));
        assert_eq!(loadout.modifier_count(), 5);
        assert_eq!(loadout.consumed_bait_categories(), 2);
        assert!(loadout.consumes(FishingBait::School));
        assert!(!loadout.consumes(FishingBait::Rare));
        loadout.validate().unwrap();
    }

    #[test]
    fn the_starter_rod_takes_bait_like_any_basic_rod() {
        let loadout = ManualFishingLoadoutV1::from_locked_state(
            EquippedFishingRodKind::StarterBasic,
            [],
            [FishingBait::School, FishingBait::Sturdy],
        )
        .unwrap();
        assert!(!loadout.gold_rod);
        assert_eq!(loadout.consumed_bait_categories(), 2);
    }

    #[test]
    fn unsupported_content_and_duplicates_fail_closed() {
        assert_eq!(
            ManualFishingLoadoutV1::from_locked_state(
                EquippedFishingRodKind::Ordinary {
                    tier: EquipmentTier::Gold,
                },
                [],
                []
            )
            .map(|loadout| (loadout.gold_rod, loadout.modifier_count())),
            Ok((true, 1))
        );
        assert_eq!(
            ManualFishingLoadoutV1::from_locked_state(WOOD, [(CanonicalEnchant::Luck, 3)], [])
                .map(|loadout| loadout.luck),
            Ok(Some(3))
        );
        assert_eq!(
            ManualFishingLoadoutV1::from_locked_state(WOOD, [(CanonicalEnchant::Mending, 2)], []),
            Err(ManualFishingLoadoutError::LevelOutOfRange(
                CanonicalEnchant::Mending,
                2
            ))
        );
        assert!(
            ManualFishingLoadoutV1::from_locked_state(WOOD, [(CanonicalEnchant::Mending, 1)], [])
                .unwrap()
                .mending
        );
        assert_eq!(
            ManualFishingLoadoutV1::from_locked_state(
                WOOD,
                [
                    (CanonicalEnchant::Strengthen, 1),
                    (CanonicalEnchant::Strengthen, 2)
                ],
                []
            ),
            Err(ManualFishingLoadoutError::DuplicateEnchant(
                CanonicalEnchant::Strengthen
            ))
        );
        let baited = ManualFishingLoadoutV1::from_locked_state(
            WOOD,
            [],
            [
                FishingBait::Treasure,
                FishingBait::Rare,
                FishingBait::Quality,
            ],
        )
        .unwrap();
        assert!(baited.treasure_bait && baited.rare_bait && baited.quality_bait);
        assert_eq!(baited.modifier_count(), 3);
        assert_eq!(baited.consumed_bait_categories(), 3);
        assert!(baited.consumes(FishingBait::Quality));
        baited.validate().unwrap();
        assert_eq!(
            ManualFishingLoadoutV1::from_locked_state(
                WOOD,
                [],
                [FishingBait::School, FishingBait::School]
            ),
            Err(ManualFishingLoadoutError::DuplicateBait(
                FishingBait::School
            ))
        );
    }

    #[test]
    fn level_ranges_are_enforced() {
        for (enchant, level) in [
            (CanonicalEnchant::Strengthen, 0),
            (CanonicalEnchant::Strengthen, STRENGTHEN_MAX_LEVEL + 1),
            (CanonicalEnchant::BaitRack, BAIT_RACK_MAX_LEVEL + 1),
            (CanonicalEnchant::Multicatch, 0),
            (CanonicalEnchant::FishingRodTreasure, 0),
            (CanonicalEnchant::Unbreaking, 0),
            (CanonicalEnchant::Lure, FISHING_ROD_LINEAR_LEVEL_MAX + 1),
        ] {
            assert_eq!(
                ManualFishingLoadoutV1::from_locked_state(WOOD, [(enchant, level)], []),
                Err(ManualFishingLoadoutError::LevelOutOfRange(enchant, level)),
                "{enchant:?} {level}"
            );
        }
    }
}
