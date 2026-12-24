use serde::Serialize;
use thiserror::Error;

use crate::{
    EquippedFishingRodKind, FishingArea, FishingCapabilityError, FishingCapabilityRatio,
    FishingCapabilityResolutionError, FishingCatchBranch, FishingFishInstanceNumericV1,
    FishingNumericError, FishingOverCapError, FishingRoutedFishCapabilityStage,
    ManualFishingLineBreakChanceV1, OverCapCatchChancePolicy, fishing_area_species_pool,
    fishing_capability_routing_policy, fishing_catch_load_from_scaled_tensions,
    fishing_species_policy, fishing_tension_from_canonical_scaled_weight,
    manual_fishing_capability_ratio, manual_fishing_line_strength,
    preview_manual_fishing_line_break_chance_v1, preview_over_cap_catch_chance,
    resolve_routed_fish_capability_stage, upgraded_fishing_line_strength,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "stage", rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ManualFishingUnmodifiedCapabilityPreviewV1 {
    StarterPoolGuaranteedLanded,
    WithinRodCapability {
        ratio: FishingCapabilityRatio,
    },
    OverCapPending {
        ratio: FishingCapabilityRatio,
        line_break: ManualFishingLineBreakChanceV1,
        catch_chance: OverCapCatchChancePolicy,
    },
}

#[derive(Debug, Error)]
pub enum ManualFishingUnmodifiedCapabilityError {
    #[error("Fish species is not in the specified canonical Fishing area")]
    SpeciesOutsideArea,
    #[error("non-Starter-Pool Fishing requires an ordinary Rod")]
    StarterRodOutsidePool,
    #[error(transparent)]
    Capability(#[from] FishingCapabilityError),
    #[error(transparent)]
    Routing(#[from] FishingCapabilityResolutionError),
    #[error(transparent)]
    Numeric(#[from] FishingNumericError),
    #[error(transparent)]
    OverCap(#[from] FishingOverCapError),
}

/// Previews aggregate capability for independently rolled Multicatch fish when
/// Multicatch is the only gameplay modifier on an ordinary Rod.
///
/// Every candidate must belong to the same canonical area. CatchLoad is the exact
/// sum of all canonical scaled FishTensions under the shared five-fish ceiling.
/// Multicatch changes only quantity, so line strength remains the ordinary
/// unmodified Rod value and the existing line-break/over-cap policies consume the
/// resulting aggregate capability ratio.
pub fn preview_manual_multicatch_fish_capability_v1(
    area: FishingArea,
    rod: EquippedFishingRodKind,
    candidates: &[FishingFishInstanceNumericV1],
) -> Result<ManualFishingUnmodifiedCapabilityPreviewV1, ManualFishingUnmodifiedCapabilityError> {
    preview_manual_composed_fish_capability_v1(area, rod, candidates, None, false, None, 0)
}

/// Previews the aggregate physical capability for any supported combination of the
/// capability modifiers (Strengthen, Sturdy Bait and SharpHook) over one or more same-area Fish.
///
/// The three modifiers act on different quantities: Strengthen and Sturdy Bait change only
/// effective line strength (already composed by `manual_fishing_line_strength`), Sturdy also
/// scales the final line-break probability, and SharpHook changes only the over-cap catch chance
/// derived from the resulting ratio. With no modifier this equals the unmodified/Multicatch
/// kernels exactly.
pub fn preview_manual_composed_fish_capability_v1(
    area: FishingArea,
    rod: EquippedFishingRodKind,
    candidates: &[FishingFishInstanceNumericV1],
    strengthen_level: Option<u8>,
    sturdy_bait_active: bool,
    sharp_hook_level: Option<u8>,
    rod_upgrade_level: u64,
) -> Result<ManualFishingUnmodifiedCapabilityPreviewV1, ManualFishingUnmodifiedCapabilityError> {
    if let Some(level) = strengthen_level
        && !(1..=crate::STRENGTHEN_MAX_LEVEL).contains(&level)
    {
        return Err(ManualFishingUnmodifiedCapabilityError::Capability(
            FishingCapabilityError::StrengthenLevelOutOfRange(level),
        ));
    }
    for candidate in candidates {
        if !fishing_area_species_pool(area)
            .iter()
            .any(|row| row.species == candidate.species)
        {
            return Err(ManualFishingUnmodifiedCapabilityError::SpeciesOutsideArea);
        }
    }

    let mut tensions = Vec::with_capacity(candidates.len());
    for candidate in candidates {
        let rarity = fishing_species_policy(candidate.species).rarity;
        tensions.push(fishing_tension_from_canonical_scaled_weight(
            candidate.weight_scaled_grams(),
            rarity,
        )?);
    }
    let load = fishing_catch_load_from_scaled_tensions(&tensions)?;

    let route = fishing_capability_routing_policy(area, FishingCatchBranch::Fish);
    if route.guaranteed_capability_outcome().is_some() {
        return Ok(ManualFishingUnmodifiedCapabilityPreviewV1::StarterPoolGuaranteedLanded);
    }

    let EquippedFishingRodKind::Ordinary { tier } = rod else {
        return Err(ManualFishingUnmodifiedCapabilityError::StarterRodOutsidePool);
    };
    let strength = upgraded_fishing_line_strength(
        tier,
        true,
        strengthen_level,
        sturdy_bait_active,
        rod_upgrade_level,
    )?;
    let ratio = manual_fishing_capability_ratio(load, strength)?;

    Ok(match resolve_routed_fish_capability_stage(route, ratio)? {
        FishingRoutedFishCapabilityStage::LandedWithinRodCapability => {
            ManualFishingUnmodifiedCapabilityPreviewV1::WithinRodCapability { ratio }
        }
        FishingRoutedFishCapabilityStage::ResolveOverCap(required) => {
            let ratio = required.capability_ratio();
            ManualFishingUnmodifiedCapabilityPreviewV1::OverCapPending {
                ratio,
                line_break: preview_manual_fishing_line_break_chance_v1(ratio, sturdy_bait_active)?,
                catch_chance: preview_over_cap_catch_chance(ratio, sharp_hook_level)?,
            }
        }
    })
}

/// Previews aggregate capability for a School-Bait-only Fish result.
///
/// School Bait changes only quantity. Once the pinned School proc determines one
/// or two independently rolled same-area Fish candidates, the physical CatchLoad
/// is the same exact sum used by the existing multi-fish capability kernel.
pub fn preview_manual_school_bait_fish_capability_v1(
    area: FishingArea,
    rod: EquippedFishingRodKind,
    candidates: &[FishingFishInstanceNumericV1],
) -> Result<ManualFishingUnmodifiedCapabilityPreviewV1, ManualFishingUnmodifiedCapabilityError> {
    preview_manual_multicatch_fish_capability_v1(area, rod, candidates)
}

/// Previews the exact physical capability route of one unmodified manual Fish candidate.
///
/// Requires a candidate already resolved in the same canonical Fishing area. Starter Pool Fish
/// bypasses tension regardless of Rod tier. Elsewhere the precise scaled FishInstance weight,
/// rarity and ordinary Rod tier feed the versioned rational capability kernel.
///
/// For R>1 this produces both frozen *probability previews* but intentionally draws neither
/// line-break nor over-cap catch RNG. An owning cast must resolve them in order (line break
/// first, catch/escape only after survival), with its approved final RNG probability mapping,
/// and must still settle bait, wear, progression, result and audit/outbox before commit.
pub fn preview_manual_unmodified_fish_capability_v1(
    area: FishingArea,
    rod: EquippedFishingRodKind,
    candidate: FishingFishInstanceNumericV1,
) -> Result<ManualFishingUnmodifiedCapabilityPreviewV1, ManualFishingUnmodifiedCapabilityError> {
    preview_manual_fish_capability_v1(area, rod, candidate, None, false)
}

/// Previews the exact physical capability route when Strengthen is the only
/// gameplay modifier on the Rod.
///
/// Strengthen affects only effective line strength (+4% per canonical level I-X).
/// It does not change species, variant, Fish numeric identity, branch weights,
/// line-break formula or the over-cap catch formula. SharpHook and Sturdy Bait
/// remain absent in this narrow helper.
pub fn preview_manual_strengthen_fish_capability_v1(
    area: FishingArea,
    rod: EquippedFishingRodKind,
    candidate: FishingFishInstanceNumericV1,
    strengthen_level: u8,
) -> Result<ManualFishingUnmodifiedCapabilityPreviewV1, ManualFishingUnmodifiedCapabilityError> {
    preview_manual_fish_capability_v1(area, rod, candidate, Some(strengthen_level), false)
}

/// Previews the exact physical capability route when consumed Sturdy Bait is
/// the only gameplay modifier.
///
/// Sturdy contributes x1.10 effective line strength and x0.90 final line-break
/// probability. It does not change Fish identity, branch weights, species rarity
/// or the later over-cap catch formula.
pub fn preview_manual_sturdy_bait_fish_capability_v1(
    area: FishingArea,
    rod: EquippedFishingRodKind,
    candidate: FishingFishInstanceNumericV1,
) -> Result<ManualFishingUnmodifiedCapabilityPreviewV1, ManualFishingUnmodifiedCapabilityError> {
    preview_manual_fish_capability_v1(area, rod, candidate, None, true)
}

fn preview_manual_fish_capability_v1(
    area: FishingArea,
    rod: EquippedFishingRodKind,
    candidate: FishingFishInstanceNumericV1,
    strengthen_level: Option<u8>,
    sturdy_bait_active: bool,
) -> Result<ManualFishingUnmodifiedCapabilityPreviewV1, ManualFishingUnmodifiedCapabilityError> {
    if let Some(level) = strengthen_level
        && !(1..=crate::STRENGTHEN_MAX_LEVEL).contains(&level)
    {
        return Err(ManualFishingUnmodifiedCapabilityError::Capability(
            FishingCapabilityError::StrengthenLevelOutOfRange(level),
        ));
    }
    if !fishing_area_species_pool(area)
        .iter()
        .any(|row| row.species == candidate.species)
    {
        return Err(ManualFishingUnmodifiedCapabilityError::SpeciesOutsideArea);
    }

    let route = fishing_capability_routing_policy(area, FishingCatchBranch::Fish);
    if route.guaranteed_capability_outcome().is_some() {
        return Ok(ManualFishingUnmodifiedCapabilityPreviewV1::StarterPoolGuaranteedLanded);
    }

    let EquippedFishingRodKind::Ordinary { tier } = rod else {
        return Err(ManualFishingUnmodifiedCapabilityError::StarterRodOutsidePool);
    };
    let rarity = fishing_species_policy(candidate.species).rarity;
    let tension =
        fishing_tension_from_canonical_scaled_weight(candidate.weight_scaled_grams(), rarity)?;
    let load = fishing_catch_load_from_scaled_tensions(&[tension])?;
    let strength = manual_fishing_line_strength(tier, true, strengthen_level, sturdy_bait_active)?;
    let ratio = manual_fishing_capability_ratio(load, strength)?;

    Ok(match resolve_routed_fish_capability_stage(route, ratio)? {
        FishingRoutedFishCapabilityStage::LandedWithinRodCapability => {
            ManualFishingUnmodifiedCapabilityPreviewV1::WithinRodCapability { ratio }
        }
        FishingRoutedFishCapabilityStage::ResolveOverCap(required) => {
            let ratio = required.capability_ratio();
            ManualFishingUnmodifiedCapabilityPreviewV1::OverCapPending {
                ratio,
                line_break: preview_manual_fishing_line_break_chance_v1(ratio, sturdy_bait_active)?,
                catch_chance: preview_over_cap_catch_chance(ratio, None)?,
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{FishingSpecies, FishingVariant, resolve_fish_instance_numeric_v1};

    #[test]
    fn starter_pool_fish_bypasses_capability_and_invalid_species_fail_closed() {
        let species = fishing_area_species_pool(FishingArea::StarterPool)[0].species;
        let candidate = resolve_fish_instance_numeric_v1(
            species,
            FishingVariant::Normal,
            500_000,
            500_000,
            false,
        )
        .unwrap();
        assert_eq!(
            preview_manual_unmodified_fish_capability_v1(
                FishingArea::StarterPool,
                EquippedFishingRodKind::StarterBasic,
                candidate,
            )
            .unwrap(),
            ManualFishingUnmodifiedCapabilityPreviewV1::StarterPoolGuaranteedLanded
        );

        let elsewhere = resolve_fish_instance_numeric_v1(
            FishingSpecies::LeviathanFry,
            FishingVariant::Normal,
            500_000,
            500_000,
            false,
        )
        .unwrap();
        assert!(matches!(
            preview_manual_unmodified_fish_capability_v1(
                FishingArea::StarterPool,
                EquippedFishingRodKind::StarterBasic,
                elsewhere,
            ),
            Err(ManualFishingUnmodifiedCapabilityError::SpeciesOutsideArea)
        ));
    }

    #[test]
    fn non_pool_preview_requires_ordinary_rod_before_capability_math() {
        let area = FishingArea::River;
        let species = fishing_area_species_pool(area)[0].species;
        let candidate = resolve_fish_instance_numeric_v1(
            species,
            FishingVariant::Normal,
            500_000,
            500_000,
            false,
        )
        .unwrap();
        assert!(matches!(
            preview_manual_unmodified_fish_capability_v1(
                area,
                EquippedFishingRodKind::StarterBasic,
                candidate,
            ),
            Err(ManualFishingUnmodifiedCapabilityError::StarterRodOutsidePool)
        ));
    }

    #[test]
    fn composed_capability_equals_every_single_modifier_kernel() {
        use crate::{EquipmentTier, FishingVariant};
        let areas = [
            FishingArea::River,
            FishingArea::Lake,
            FishingArea::Coast,
            FishingArea::DeepSea,
            FishingArea::Abyss,
        ];
        let tiers = [
            EquipmentTier::Wood,
            EquipmentTier::Stone,
            EquipmentTier::Iron,
            EquipmentTier::Graphite,
        ];
        let mut over_cap_seen = 0_u32;
        for area in areas {
            for row in fishing_area_species_pool(area) {
                for quantile in [0_u32, 100_000, 500_000, 900_000, 999_999] {
                    let candidate = resolve_fish_instance_numeric_v1(
                        row.species,
                        FishingVariant::Normal,
                        quantile,
                        500_000,
                        false,
                    )
                    .unwrap();
                    for tier in tiers {
                        let rod = EquippedFishingRodKind::Ordinary { tier };
                        let plain =
                            preview_manual_unmodified_fish_capability_v1(area, rod, candidate)
                                .unwrap();
                        assert_eq!(
                            preview_manual_composed_fish_capability_v1(
                                area,
                                rod,
                                &[candidate],
                                None,
                                false,
                                None,
                                0
                            )
                            .unwrap(),
                            plain
                        );
                        if matches!(
                            plain,
                            ManualFishingUnmodifiedCapabilityPreviewV1::OverCapPending { .. }
                        ) {
                            over_cap_seen += 1;
                        }
                        assert_eq!(
                            preview_manual_composed_fish_capability_v1(
                                area,
                                rod,
                                &[candidate],
                                None,
                                true,
                                None,
                                0
                            )
                            .unwrap(),
                            preview_manual_sturdy_bait_fish_capability_v1(area, rod, candidate)
                                .unwrap()
                        );
                        for level in 1..=crate::STRENGTHEN_MAX_LEVEL {
                            assert_eq!(
                                preview_manual_composed_fish_capability_v1(
                                    area,
                                    rod,
                                    &[candidate],
                                    Some(level),
                                    false,
                                    None,
                                    0
                                )
                                .unwrap(),
                                preview_manual_strengthen_fish_capability_v1(
                                    area, rod, candidate, level
                                )
                                .unwrap()
                            );
                        }
                        for level in 1..=crate::SHARP_HOOK_MAX_LEVEL {
                            let composed = preview_manual_composed_fish_capability_v1(
                                area,
                                rod,
                                &[candidate],
                                None,
                                false,
                                Some(level),
                                0,
                            )
                            .unwrap();
                            match (plain, composed) {
                                (
                                    ManualFishingUnmodifiedCapabilityPreviewV1::OverCapPending {
                                        ratio,
                                        line_break,
                                        ..
                                    },
                                    ManualFishingUnmodifiedCapabilityPreviewV1::OverCapPending {
                                        ratio: composed_ratio,
                                        line_break: composed_line_break,
                                        catch_chance,
                                    },
                                ) => {
                                    assert_eq!(
                                        (ratio, line_break),
                                        (composed_ratio, composed_line_break)
                                    );
                                    assert_eq!(
                                        catch_chance,
                                        preview_over_cap_catch_chance(ratio, Some(level)).unwrap()
                                    );
                                }
                                (other, composed) => assert_eq!(other, composed),
                            }
                        }
                    }
                }
            }
        }
        assert!(over_cap_seen > 0, "sweep must exercise the over-cap branch");
    }

    #[test]
    fn composed_strengthen_and_sturdy_never_weaken_capability() {
        use crate::{EquipmentTier, FishingVariant};
        let area = FishingArea::Abyss;
        let rod = EquippedFishingRodKind::Ordinary {
            tier: EquipmentTier::Wood,
        };
        let candidate = resolve_fish_instance_numeric_v1(
            fishing_area_species_pool(area)[0].species,
            FishingVariant::Normal,
            999_999,
            500_000,
            false,
        )
        .unwrap();
        let ratio = |strengthen, sturdy| match preview_manual_composed_fish_capability_v1(
            area,
            rod,
            &[candidate],
            strengthen,
            sturdy,
            None,
            0,
        )
        .unwrap()
        {
            ManualFishingUnmodifiedCapabilityPreviewV1::OverCapPending { ratio, .. }
            | ManualFishingUnmodifiedCapabilityPreviewV1::WithinRodCapability { ratio } => {
                Some(ratio)
            }
            ManualFishingUnmodifiedCapabilityPreviewV1::StarterPoolGuaranteedLanded => None,
        };
        let base = ratio(None, false).unwrap();
        let both = ratio(Some(10), true).unwrap();
        assert!(both.numerator() * base.denominator() < base.numerator() * both.denominator());
    }
}
