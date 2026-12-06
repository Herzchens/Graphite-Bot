use serde::Serialize;
use thiserror::Error;

pub const MOSAIC_MAX_LEVEL: u8 = 10;
pub const MOSAIC_REFUND_PPM_PER_LEVEL: u32 = 10_000;
pub const MOSAIC_MAX_REFUND_PPM: u32 = 100_000;
pub const MOSAIC_DRAW_SCALE_PPM: u32 = 1_000_000;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct MosaicRefundPolicy {
    pub level: u8,
    /// Independent refund probability for each eligible ordinary material unit.
    pub per_unit_refund_ppm: u32,
}

#[derive(Clone, Copy, Debug, Error, Eq, PartialEq)]
pub enum MosaicPolicyError {
    #[error("Mosaic level must be between I and X; got {0}")]
    LevelOutOfRange(u8),
    #[error("Mosaic refund draw must be within 0..1,000,000 PPM; got {0}")]
    DrawOutOfRange(u32),
    #[error("Mosaic refunded-unit count exceeded supported integer bounds")]
    CountOverflow,
}

/// Owner-approved Mosaic policy: each eligible ordinary material unit is refunded independently
/// with probability `1% × level`, capped at 10%.
///
/// Eligibility (ordinary material units only; never Money, EXP, books, Orbs, Runes, equipment or
/// burned fuel) and timing (after successful settlement) are owned by the future Repair settlement.
pub fn mosaic_refund_policy(level: u8) -> Result<MosaicRefundPolicy, MosaicPolicyError> {
    if !(1..=MOSAIC_MAX_LEVEL).contains(&level) {
        return Err(MosaicPolicyError::LevelOutOfRange(level));
    }
    let per_unit_refund_ppm =
        (u32::from(level) * MOSAIC_REFUND_PPM_PER_LEVEL).min(MOSAIC_MAX_REFUND_PPM);
    Ok(MosaicRefundPolicy {
        level,
        per_unit_refund_ppm,
    })
}

/// Counts refunded units from one already-authoritative PPM draw per eligible material unit.
///
/// A unit is refunded iff `draw_ppm < per_unit_refund_ppm` (same exclusive convention as the other
/// Fishing/Repair PPM rolls). The caller supplies exactly one draw per eligible unit in a stable
/// order from the operation-pinned RNG domain; this function performs no RNG itself.
pub fn resolve_mosaic_refund_units(
    policy: MosaicRefundPolicy,
    unit_draws_ppm: &[u32],
) -> Result<u64, MosaicPolicyError> {
    let mut refunded: u64 = 0;
    for &draw in unit_draws_ppm {
        if draw >= MOSAIC_DRAW_SCALE_PPM {
            return Err(MosaicPolicyError::DrawOutOfRange(draw));
        }
        if draw < policy.per_unit_refund_ppm {
            refunded = refunded
                .checked_add(1)
                .ok_or(MosaicPolicyError::CountOverflow)?;
        }
    }
    Ok(refunded)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refund_chance_is_one_percent_per_level_capped_at_ten_percent() {
        for level in 1..=MOSAIC_MAX_LEVEL {
            let policy = mosaic_refund_policy(level).unwrap();
            assert_eq!(policy.per_unit_refund_ppm, u32::from(level) * 10_000);
            assert!(policy.per_unit_refund_ppm <= MOSAIC_MAX_REFUND_PPM);
        }
        assert_eq!(
            mosaic_refund_policy(10).unwrap().per_unit_refund_ppm,
            100_000
        );
        for level in [0, 11, u8::MAX] {
            assert_eq!(
                mosaic_refund_policy(level),
                Err(MosaicPolicyError::LevelOutOfRange(level))
            );
        }
    }

    #[test]
    fn each_unit_is_an_independent_exclusive_threshold_roll() {
        let level_three = mosaic_refund_policy(3).unwrap(); // 30,000 PPM
        let draws = [0, 29_999, 30_000, 999_999, 15_000];
        assert_eq!(resolve_mosaic_refund_units(level_three, &draws).unwrap(), 3);
        assert_eq!(resolve_mosaic_refund_units(level_three, &[]).unwrap(), 0);
    }

    #[test]
    fn out_of_range_draws_fail_closed_without_partial_counts() {
        let policy = mosaic_refund_policy(10).unwrap();
        assert_eq!(
            resolve_mosaic_refund_units(policy, &[0, 1_000_000]),
            Err(MosaicPolicyError::DrawOutOfRange(1_000_000))
        );
    }
}
