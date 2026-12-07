//! Geological pressure arithmetic and pressure-weighted natural roll rows (Mining v1).
//!
//! Source: Master Spec §26/§84 and Appendix A §4. The spec fixes the equations
//! (`p_recovered = max(0, p_old - elapsed_seconds / 43_200)`,
//! `p_new = clamp(p_recovered + pressure_units / SeamCapacity(depth), 0, 1)`) and the five
//! pressure bands, but not the integer representation, rounding, band-boundary side or which
//! natural-roll rows belong to the "rare pool". Those choices are the PROPOSED v1 decisions
//! recorded in `docs/PLAN_DEVIATIONS.md`.

use thiserror::Error;

use crate::{
    MINING_NATURAL_ROLL_WEIGHT_SCALE, MiningDepth, MiningPressureContribution,
    mining_natural_roll_drops,
};

/// Fixed-point denominator of a stored pressure value (`10^12` == pressure `1.0`).
pub const MINING_GEOLOGICAL_PRESSURE_SCALE_V1: u64 = 1_000_000_000_000;
/// Full-pressure recovery time: 12 hours.
pub const MINING_PRESSURE_RECOVERY_MILLIS: u64 = 43_200_000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MiningPressureBand {
    /// Inclusive lower bound, scaled by [`MINING_GEOLOGICAL_PRESSURE_SCALE_V1`].
    pub lower_scaled: u64,
    pub density_percent: u8,
    pub rare_pool_percent: u8,
}

const S: u64 = MINING_GEOLOGICAL_PRESSURE_SCALE_V1;

/// Bands are lower-inclusive / upper-exclusive; pressure `1.0` belongs to the last band.
pub const MINING_PRESSURE_BANDS_V1: [MiningPressureBand; 5] = [
    MiningPressureBand {
        lower_scaled: 0,
        density_percent: 100,
        rare_pool_percent: 100,
    },
    MiningPressureBand {
        lower_scaled: S * 30 / 100,
        density_percent: 85,
        rare_pool_percent: 75,
    },
    MiningPressureBand {
        lower_scaled: S * 60 / 100,
        density_percent: 55,
        rare_pool_percent: 35,
    },
    MiningPressureBand {
        lower_scaled: S * 80 / 100,
        density_percent: 25,
        rare_pool_percent: 10,
    },
    MiningPressureBand {
        lower_scaled: S * 95 / 100,
        density_percent: 5,
        rare_pool_percent: 1,
    },
];

#[derive(Clone, Copy, Debug, Eq, PartialEq, Error)]
pub enum MiningGeologyError {
    #[error("stored geological pressure is outside [0, 1]")]
    PressureOutOfRange,
    #[error("Mining geology arithmetic overflowed")]
    Overflow,
    #[error("natural roll row has no rock/common material to absorb removed probability")]
    NoRockRows,
}

/// A validated pressure in `[0, SCALE]`.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct MiningGeologicalPressure(u64);

impl MiningGeologicalPressure {
    pub const ZERO: Self = Self(0);

    pub fn from_scaled(value: u64) -> Result<Self, MiningGeologyError> {
        if value > S {
            return Err(MiningGeologyError::PressureOutOfRange);
        }
        Ok(Self(value))
    }

    #[must_use]
    pub const fn scaled(self) -> u64 {
        self.0
    }

    /// Continuous linear recovery; the fractional unit is floored (never over-recovers).
    #[must_use]
    pub fn recovered(self, elapsed_millis: u64) -> Self {
        let recovery = u128::from(elapsed_millis) * u128::from(S)
            / u128::from(MINING_PRESSURE_RECOVERY_MILLIS);
        let recovery = u64::try_from(recovery).unwrap_or(u64::MAX);
        Self(self.0.saturating_sub(recovery))
    }

    /// Adds `quarter_units / (4 * seam_capacity)`, rounded half-up, clamped to `1.0`.
    pub fn disturbed(
        self,
        depth: MiningDepth,
        contribution: MiningPressureContribution,
    ) -> Result<Self, MiningGeologyError> {
        let ratio = crate::mining_pressure_increment_ratio(depth, contribution);
        let numerator = ratio
            .numerator()
            .checked_mul(u128::from(S))
            .ok_or(MiningGeologyError::Overflow)?;
        let denominator = ratio.denominator();
        let increment = numerator
            .checked_add(denominator / 2)
            .ok_or(MiningGeologyError::Overflow)?
            / denominator;
        let increment = u64::try_from(increment).unwrap_or(u64::MAX);
        Ok(Self(self.0.saturating_add(increment).min(S)))
    }

    #[must_use]
    pub fn band(self) -> MiningPressureBand {
        MINING_PRESSURE_BANDS_V1
            .iter()
            .rev()
            .find(|band| self.0 >= band.lower_scaled)
            .copied()
            .unwrap_or(MINING_PRESSURE_BANDS_V1[0])
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MiningNaturalRowClass {
    /// Wood, stone, cobblestone, deepslate, netherrack, blackstone: absorbs removed mass.
    RockCommon,
    /// Ordinary ores scaled by the band density.
    OrdinaryOre,
    /// Gems, obsidian, ancient debris and the deepest metals: scaled by the rare-pool multiplier.
    RarePool,
}

#[must_use]
pub fn mining_natural_row_class(content_key: &str) -> MiningNaturalRowClass {
    match content_key {
        "resource.wood.log"
        | "resource.stone"
        | "resource.cobblestone"
        | "resource.deepslate"
        | "resource.netherrack"
        | "resource.blackstone" => MiningNaturalRowClass::RockCommon,
        "resource.obsidian"
        | "resource.ancient_debris"
        | "resource.ore.tungsten"
        | "resource.ore.titanium"
        | "resource.ore.platinum" => MiningNaturalRowClass::RarePool,
        key if key.starts_with("resource.gem.") => MiningNaturalRowClass::RarePool,
        _ => MiningNaturalRowClass::OrdinaryOre,
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MiningPressureWeightedRow {
    pub content_key: &'static str,
    pub weight: u64,
}

/// Natural roll rows after pressure: removed ore mass is reassigned to rock/common rows in
/// proportion to their base weights, so the total is exactly conserved and no null output exists.
pub fn mining_pressure_weighted_natural_rows(
    depth: MiningDepth,
    pressure: MiningGeologicalPressure,
) -> Result<Vec<MiningPressureWeightedRow>, MiningGeologyError> {
    let band = pressure.band();
    let drops = mining_natural_roll_drops(depth);
    let rock_total: u128 = drops
        .iter()
        .filter(|d| mining_natural_row_class(d.content_key) == MiningNaturalRowClass::RockCommon)
        .map(|d| u128::from(d.weight_units))
        .sum();
    if rock_total == 0 {
        return Err(MiningGeologyError::NoRockRows);
    }
    let removed: u128 = drops
        .iter()
        .map(|d| {
            let pct = match mining_natural_row_class(d.content_key) {
                MiningNaturalRowClass::RockCommon => 100,
                MiningNaturalRowClass::OrdinaryOre => band.density_percent,
                MiningNaturalRowClass::RarePool => band.rare_pool_percent,
            };
            u128::from(d.weight_units) * u128::from(100 - pct)
        })
        .sum();
    // Common denominator: rock_total * 100 * SCALE.
    let mut rows: Vec<(&'static str, u128)> = drops
        .iter()
        .map(|d| {
            let w = u128::from(d.weight_units);
            let weight = match mining_natural_row_class(d.content_key) {
                MiningNaturalRowClass::RockCommon => w * (100 * rock_total + removed),
                MiningNaturalRowClass::OrdinaryOre => {
                    w * u128::from(band.density_percent) * rock_total
                }
                MiningNaturalRowClass::RarePool => {
                    w * u128::from(band.rare_pool_percent) * rock_total
                }
            };
            (d.content_key, weight)
        })
        .collect();
    let divisor = rows.iter().fold(0_u128, |acc, (_, w)| gcd(acc, *w));
    if divisor > 1 {
        for (_, w) in &mut rows {
            *w /= divisor;
        }
    }
    rows.into_iter()
        .filter(|(_, w)| *w > 0)
        .map(|(content_key, w)| {
            Ok(MiningPressureWeightedRow {
                content_key,
                weight: u64::try_from(w).map_err(|_| MiningGeologyError::Overflow)?,
            })
        })
        .collect()
}

const fn gcd(mut a: u128, mut b: u128) -> u128 {
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    a
}

#[allow(dead_code)]
const _: u32 = MINING_NATURAL_ROLL_WEIGHT_SCALE;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ALL_MINING_DEPTHS, physical_block_pressure_contribution};

    fn p(percent_num: u64, den: u64) -> MiningGeologicalPressure {
        MiningGeologicalPressure::from_scaled(S * percent_num / den).unwrap()
    }

    #[test]
    fn recovery_is_linear_floors_and_never_goes_negative() {
        let full = MiningGeologicalPressure::from_scaled(S).unwrap();
        assert_eq!(
            full.recovered(MINING_PRESSURE_RECOVERY_MILLIS),
            MiningGeologicalPressure::ZERO
        );
        assert_eq!(
            full.recovered(MINING_PRESSURE_RECOVERY_MILLIS / 2).scaled(),
            S / 2
        );
        assert_eq!(full.recovered(u64::MAX), MiningGeologicalPressure::ZERO);
        assert_eq!(full.recovered(0), full);
    }

    #[test]
    fn disturbance_matches_units_over_seam_capacity_and_clamps() {
        let one = MiningGeologicalPressure::ZERO
            .disturbed(
                MiningDepth::Surface,
                physical_block_pressure_contribution(3_800),
            )
            .unwrap();
        assert_eq!(one.scaled(), S);
        let clamped = one
            .disturbed(
                MiningDepth::Surface,
                physical_block_pressure_contribution(1),
            )
            .unwrap();
        assert_eq!(clamped.scaled(), S);
        let single = MiningGeologicalPressure::ZERO
            .disturbed(
                MiningDepth::Surface,
                physical_block_pressure_contribution(1),
            )
            .unwrap();
        assert_eq!(single.scaled(), 263_157_895); // 1/3800 half-up
    }

    #[test]
    fn bands_are_lower_inclusive_and_one_belongs_to_the_last_band() {
        assert_eq!(p(0, 1).band().density_percent, 100);
        assert_eq!(p(29_999, 100_000).band().density_percent, 100);
        assert_eq!(p(30, 100).band().density_percent, 85);
        assert_eq!(p(60, 100).band().density_percent, 55);
        assert_eq!(p(80, 100).band().density_percent, 25);
        assert_eq!(p(95, 100).band().density_percent, 5);
        assert_eq!(p(1, 1).band().rare_pool_percent, 1);
    }

    #[test]
    fn zero_pressure_rows_equal_the_source_rows_proportionally() {
        for depth in ALL_MINING_DEPTHS {
            let rows = mining_pressure_weighted_natural_rows(depth, MiningGeologicalPressure::ZERO)
                .unwrap();
            let base = mining_natural_roll_drops(depth);
            assert_eq!(rows.len(), base.len());
            let total: u128 = rows.iter().map(|r| u128::from(r.weight)).sum();
            for (row, drop) in rows.iter().zip(base) {
                assert_eq!(
                    u128::from(row.weight) * u128::from(MINING_NATURAL_ROLL_WEIGHT_SCALE),
                    u128::from(drop.weight_units) * total,
                    "{depth:?} {}",
                    drop.content_key
                );
            }
        }
    }

    #[test]
    fn pressure_moves_removed_mass_to_rock_and_conserves_the_total() {
        for depth in ALL_MINING_DEPTHS {
            let base = mining_natural_roll_drops(depth);
            for pressure in [p(30, 100), p(60, 100), p(80, 100), p(95, 100), p(1, 1)] {
                let rows = mining_pressure_weighted_natural_rows(depth, pressure).unwrap();
                let total: u128 = rows.iter().map(|r| u128::from(r.weight)).sum();
                let band = pressure.band();
                for row in &rows {
                    let source = base
                        .iter()
                        .find(|d| d.content_key == row.content_key)
                        .unwrap();
                    let pct = match mining_natural_row_class(row.content_key) {
                        MiningNaturalRowClass::RockCommon => None,
                        MiningNaturalRowClass::OrdinaryOre => Some(band.density_percent),
                        MiningNaturalRowClass::RarePool => Some(band.rare_pool_percent),
                    };
                    let lhs =
                        u128::from(row.weight) * u128::from(MINING_NATURAL_ROLL_WEIGHT_SCALE) * 100;
                    match pct {
                        Some(pct) => assert_eq!(
                            lhs,
                            u128::from(source.weight_units) * u128::from(pct) * total
                        ),
                        None => assert!(lhs >= u128::from(source.weight_units) * 100 * total),
                    }
                }
            }
        }
    }

    #[test]
    fn full_pressure_rare_blood_diamond_is_one_percent_of_its_base() {
        let rows = mining_pressure_weighted_natural_rows(
            MiningDepth::CrystalDepths,
            MiningGeologicalPressure::from_scaled(S).unwrap(),
        )
        .unwrap();
        let total: u128 = rows.iter().map(|r| u128::from(r.weight)).sum();
        let bd = rows
            .iter()
            .find(|r| r.content_key == "resource.gem.blood_diamond")
            .unwrap();
        // base 2/100_000 * 1% = 2/10_000_000
        assert_eq!(u128::from(bd.weight) * 10_000_000, 2 * total);
    }

    #[test]
    fn out_of_range_pressure_is_rejected() {
        assert_eq!(
            MiningGeologicalPressure::from_scaled(S + 1),
            Err(MiningGeologyError::PressureOutOfRange)
        );
    }
}
