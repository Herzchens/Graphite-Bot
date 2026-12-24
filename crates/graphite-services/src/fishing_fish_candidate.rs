use thiserror::Error;

use crate::{
    FishingArea, FishingFishInstanceDeliveryRequestV1, FishingNumericError, FishingVariant,
    ManualFishingPpmDrawV1, ManualFishingRngContext, ManualFishingRngDrawError,
    ManualFishingWeightedDrawV1, fishing_area_species_pool, fishing_variant_catalog,
    resolve_fish_instance_numeric_v2,
};

pub const BASE_FISH_VARIANT_WEIGHT_SCALE_V1: u64 = 200;

#[derive(Debug, Error)]
pub enum ManualFishingUnmodifiedFishCandidateError {
    #[error(transparent)]
    Rng(#[from] ManualFishingRngDrawError),
    #[error(transparent)]
    Numeric(#[from] FishingNumericError),
    #[error("canonical Fishing area species pool is empty")]
    EmptySpeciesPool,
    #[error("canonical Fishing variant table is empty")]
    EmptyVariantPool,
    #[error("canonical Fishing variant probability cannot be represented on the v1 integer scale")]
    UnsupportedVariantProbability,
    #[error("Luck of the Sea level is outside the supported I-X range")]
    UnsupportedLuckOfTheSeaLevel,
}

/// Previews exactly one *unmodified* fish candidate from the operation's pinned RNG domains.
///
/// This selector is valid only when the owning cast has verified that no active bait, Gold Rod
/// side-grade or embedded enchant can influence species, variant, weight or biological value.
/// All other modifier combinations must use a later capped composer; this helper MUST NOT
/// be invoked on modified casts or used to bypass capability, line-break or progression.
///
/// Every fish slot gets a distinct species/variant/weight/biological draw domain. Repeating a
/// preview with the same operation and slot returns identical canonical numeric state and
/// cannot mint assets; FishInstance issuance remains a separate caller-owned transaction step.
pub fn preview_manual_fishing_unmodified_fish_candidate_v1(
    rng: ManualFishingRngContext,
    area: FishingArea,
    fish_slot: u8,
) -> Result<FishingFishInstanceDeliveryRequestV1, ManualFishingUnmodifiedFishCandidateError> {
    preview_manual_fishing_fish_candidate_v2(rng, area, fish_slot, None, false, false, None, false)
}

/// Fish candidate preview with an optional Luck of the Sea level I-X, Rare Bait and Quality Bait.
///
/// With `None` it is exactly the unmodified candidate; a level only reweights the species pool
/// (rare-or-better rows) before the same pinned `FishSpecies` draw.
#[allow(clippy::too_many_arguments)] // one argument per independent frozen modifier
pub fn preview_manual_fishing_fish_candidate_v2(
    rng: ManualFishingRngContext,
    area: FishingArea,
    fish_slot: u8,
    luck_of_the_sea_level: Option<u8>,
    rare_bait: bool,
    quality_bait: bool,
    luck_level: Option<u8>,
    gold_rod: bool,
) -> Result<FishingFishInstanceDeliveryRequestV1, ManualFishingUnmodifiedFishCandidateError> {
    fish_candidate(
        rng,
        area,
        fish_slot,
        luck_of_the_sea_level,
        rare_bait,
        quality_bait,
        luck_level,
        gold_rod,
        false,
    )
}

/// `upper_size_tail` moves the size draw into the heavier half of its distribution.
#[allow(clippy::too_many_arguments)]
pub(crate) fn fish_candidate(
    rng: ManualFishingRngContext,
    area: FishingArea,
    fish_slot: u8,
    luck_of_the_sea_level: Option<u8>,
    rare_bait: bool,
    quality_bait: bool,
    luck_level: Option<u8>,
    gold_rod: bool,
    upper_size_tail: bool,
) -> Result<FishingFishInstanceDeliveryRequestV1, ManualFishingUnmodifiedFishCandidateError> {
    let species_pool = fishing_area_species_pool(area);
    if species_pool.is_empty() {
        return Err(ManualFishingUnmodifiedFishCandidateError::EmptySpeciesPool);
    }
    let mut species_weights =
        crate::manual_fishing_leveled_species_weights_v2(area, luck_of_the_sea_level, rare_bait)
            .map_err(|_| ManualFishingUnmodifiedFishCandidateError::UnsupportedLuckOfTheSeaLevel)?;
    if gold_rod {
        // Gold Rod: rare-or-better rows x23/20.
        for (weight, row) in species_weights.iter_mut().zip(species_pool) {
            let rare = matches!(
                crate::fishing_species_policy(row.species).rarity,
                crate::FishingRarity::Rare
                    | crate::FishingRarity::Epic
                    | crate::FishingRarity::Legendary
                    | crate::FishingRarity::Mythic
            );
            *weight *= if rare { 23 } else { 20 };
        }
    }
    let species_index = rng.sample_weighted_v1(
        ManualFishingWeightedDrawV1::FishSpecies { fish_slot },
        &species_weights,
    )?;
    let species = species_pool[species_index].species;

    let variants = fishing_variant_catalog();
    if variants.is_empty() {
        return Err(ManualFishingUnmodifiedFishCandidateError::EmptyVariantPool);
    }
    let mut variant_weights = Vec::with_capacity(variants.len());
    for variant in variants {
        let base = variant.base_probability;
        let numerator = u64::from(base.numerator()) * BASE_FISH_VARIANT_WEIGHT_SCALE_V1;
        let denominator = u64::from(base.denominator());
        if denominator == 0 || !numerator.is_multiple_of(denominator) {
            return Err(ManualFishingUnmodifiedFishCandidateError::UnsupportedVariantProbability);
        }
        let weight = numerator / denominator;
        // Quality Bait raises every non-normal variant's relative weight by 11/10 (Normal x10).
        variant_weights.push(if quality_bait {
            weight
                * if variant.variant == FishingVariant::Normal {
                    10
                } else {
                    11
                }
        } else {
            weight
        });
    }
    let variant_index = rng.sample_weighted_v1(
        ManualFishingWeightedDrawV1::FishVariant { fish_slot },
        &variant_weights,
    )?;
    let variant = variants[variant_index].variant;

    let mut weight_quantile_ppm =
        rng.sample_ppm_v1(ManualFishingPpmDrawV1::FishWeight { fish_slot })?;
    if upper_size_tail {
        weight_quantile_ppm = 500_000 + weight_quantile_ppm / 2;
    }
    let biological_noise_quantile_ppm =
        rng.sample_ppm_v1(ManualFishingPpmDrawV1::FishBiologicalNoise { fish_slot })?;
    let numeric = resolve_fish_instance_numeric_v2(
        species,
        variant,
        weight_quantile_ppm,
        biological_noise_quantile_ppm,
        quality_bait,
        luck_level,
    )?;

    Ok(FishingFishInstanceDeliveryRequestV1 {
        fish_slot,
        area,
        numeric,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_canonical_variant_has_exact_positive_v1_integer_weight() {
        let catalog = fishing_variant_catalog();
        let mut weights = Vec::new();
        for row in catalog {
            let numerator =
                u64::from(row.base_probability.numerator()) * BASE_FISH_VARIANT_WEIGHT_SCALE_V1;
            let denominator = u64::from(row.base_probability.denominator());
            assert!(denominator > 0);
            assert_eq!(numerator % denominator, 0);
            weights.push(numerator / denominator);
        }
        assert_eq!(weights, [188, 6, 3, 2, 1]);
        assert_eq!(
            weights.iter().sum::<u64>(),
            BASE_FISH_VARIANT_WEIGHT_SCALE_V1
        );
    }

    #[test]
    fn every_area_has_nonempty_canonical_species_weights() {
        use FishingArea as A;
        for area in [
            A::StarterPool,
            A::River,
            A::Lake,
            A::Coast,
            A::DeepSea,
            A::Abyss,
        ] {
            let rows = fishing_area_species_pool(area);
            assert!(!rows.is_empty());
            assert!(rows.iter().all(|row| row.pool_weight > 0));
        }
    }

    #[test]
    fn quality_bait_keeps_the_species_draw_and_shifts_the_weight_center_up() {
        use crate::ManualFishingRngContext;
        let mut heavier = 0_u32;
        for seed in 0..64_u8 {
            let rng = ManualFishingRngContext::for_test(seed, u128::from(seed) + 1);
            let plain = preview_manual_fishing_fish_candidate_v2(
                rng,
                FishingArea::River,
                0,
                None,
                false,
                false,
                None,
                false,
            )
            .unwrap();
            let quality = preview_manual_fishing_fish_candidate_v2(
                rng,
                FishingArea::River,
                0,
                None,
                false,
                true,
                None,
                false,
            )
            .unwrap();
            // Same species draw (Quality changes neither species weights nor their RNG domain).
            assert_eq!(plain.numeric.species, quality.numeric.species);
            if plain.numeric.variant == quality.numeric.variant
                && quality.numeric.weight_scaled_grams() >= plain.numeric.weight_scaled_grams()
                && quality.numeric.quality_bait_active
            {
                heavier += 1;
            }
        }
        // A fixed seed sweep cannot prove the distribution, but the center shift must show up.
        assert!(
            heavier > 0,
            "x21/20 center shift must raise sampled weights"
        );
    }
}
