use serde::Serialize;
use thiserror::Error;

/// Algorithm identity persisted with any future +N job snapshot so replays never re-evaluate with a
/// different numeric method.
pub const UPGRADE_AEXP_ALGORITHM_VERSION: &str = "UPGRADE_AEXP_EXACT_INTEGER_POWER_V1";

const BASE_AEXP: u128 = 20;
const EXPONENT_NUMERATOR: u32 = 31; // 1.55 = 31 / 20
const EXPONENT_DENOMINATOR: u32 = 20;
const ROUNDING_UNIT: u128 = 10;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct UpgradeAexp {
    pub target_level: u32,
    pub algorithm_version: &'static str,
    pub activity_xp: u64,
}

#[derive(Clone, Copy, Debug, Error, Eq, PartialEq)]
pub enum UpgradeAexpError {
    #[error("+N target level must be at least +1")]
    TargetLevelZero,
    #[error("UpgradeAEXP arithmetic exceeded supported integer bounds")]
    ArithmeticOverflow,
}

/// Evaluates `UpgradeAEXP(N) = round10(20 × N^1.55)` exactly, with integers only.
///
/// `round10` is interpreted as rounding to the nearest multiple of 10. Writing
/// `20 × N^(31/20) = 10 × v` with `v = 2 × N^(31/20)`, the result is `10 × round(v)`. The function
/// finds the largest integer `k` with `k − 1/2 ≤ v`, i.e. `(2k − 1)^20 ≤ 4^20 × N^31`, using exact
/// big-integer comparison and binary search — no floating point, no platform-dependent `powf`.
/// A tie would need `N^(31/20)` to be a half-integer multiple, which is impossible for an
/// integer `N`, so the tie rule never matters.
pub fn upgrade_aexp(target_level: u32) -> Result<UpgradeAexp, UpgradeAexpError> {
    if target_level == 0 {
        return Err(UpgradeAexpError::TargetLevelZero);
    }
    let n = u64::from(target_level);
    // N^(31/20) <= N^2 so v <= 2 N^2 and k <= v + 1/2 < 2 N^2 + 1.
    let mut lo: u128 = 0; // (2·0 − 1) is negative: k = 0 always satisfies the bound.
    let mut hi: u128 = u128::from(n)
        .checked_mul(u128::from(n))
        .and_then(|square| square.checked_mul(2))
        .and_then(|doubled| doubled.checked_add(1))
        .ok_or(UpgradeAexpError::ArithmeticOverflow)?;
    let rhs = BigUint::from_u64(4)
        .pow(EXPONENT_DENOMINATOR)
        .mul(&BigUint::from_u64(n).pow(EXPONENT_NUMERATOR));
    while lo < hi {
        let mid = lo + (hi - lo).div_ceil(2);
        let lhs = BigUint::from_u128(2 * mid - 1).pow(EXPONENT_DENOMINATOR);
        if lhs.cmp_big(&rhs) != core::cmp::Ordering::Greater {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    // BASE_AEXP / ROUNDING_UNIT = 2, so the rounded value is lo × ROUNDING_UNIT.
    debug_assert_eq!(BASE_AEXP / ROUNDING_UNIT, 2);
    let activity_xp = lo
        .checked_mul(ROUNDING_UNIT)
        .and_then(|value| u64::try_from(value).ok())
        .ok_or(UpgradeAexpError::ArithmeticOverflow)?;
    Ok(UpgradeAexp {
        target_level,
        algorithm_version: UPGRADE_AEXP_ALGORITHM_VERSION,
        activity_xp,
    })
}

/// Minimal unsigned big integer (little-endian base 2^32 limbs) for exact power comparison only.
#[derive(Clone, Debug)]
struct BigUint(Vec<u32>);

impl BigUint {
    fn from_u64(value: u64) -> Self {
        Self::from_u128(u128::from(value))
    }

    fn from_u128(mut value: u128) -> Self {
        let mut limbs = Vec::new();
        while value != 0 {
            limbs.push((value & u128::from(u32::MAX)) as u32);
            value >>= 32;
        }
        Self(limbs)
    }

    fn mul(&self, other: &Self) -> Self {
        if self.0.is_empty() || other.0.is_empty() {
            return Self(Vec::new());
        }
        let mut out = vec![0_u32; self.0.len() + other.0.len()];
        for (i, &a) in self.0.iter().enumerate() {
            let mut carry: u64 = 0;
            for (j, &b) in other.0.iter().enumerate() {
                let cur = u64::from(out[i + j]) + u64::from(a) * u64::from(b) + carry;
                out[i + j] = (cur & u64::from(u32::MAX)) as u32;
                carry = cur >> 32;
            }
            let mut k = i + other.0.len();
            while carry != 0 {
                let cur = u64::from(out[k]) + carry;
                out[k] = (cur & u64::from(u32::MAX)) as u32;
                carry = cur >> 32;
                k += 1;
            }
        }
        while out.last() == Some(&0) {
            out.pop();
        }
        Self(out)
    }

    fn pow(&self, exponent: u32) -> Self {
        let mut result = Self::from_u64(1);
        let mut base = self.clone();
        let mut remaining = exponent;
        while remaining > 0 {
            if remaining & 1 == 1 {
                result = result.mul(&base);
            }
            remaining >>= 1;
            if remaining > 0 {
                base = base.mul(&base);
            }
        }
        result
    }

    fn cmp_big(&self, other: &Self) -> core::cmp::Ordering {
        self.0
            .len()
            .cmp(&other.0.len())
            .then_with(|| self.0.iter().rev().cmp(other.0.iter().rev()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn aexp(level: u32) -> u64 {
        upgrade_aexp(level).unwrap().activity_xp
    }

    #[test]
    fn known_levels_match_round10_of_twenty_times_n_to_the_1_55() {
        // Reference values from high-precision evaluation of 20 × N^1.55.
        assert_eq!(aexp(1), 20); // 20.000
        assert_eq!(aexp(2), 60); // 58.612
        assert_eq!(aexp(5), 240); // 242.30
        assert_eq!(aexp(10), 710); // 709.57
        assert_eq!(aexp(20), 2_080); // 207.9 × 10
    }

    #[test]
    fn exact_integer_powers_have_exact_results() {
        // N = 2^20: N^(31/20) = 2^31; 20 × 2^31 = 42,949,672,960.
        assert_eq!(aexp(1 << 20), 42_949_672_960);
    }

    #[test]
    fn evaluation_is_monotonic_and_rounds_to_ten() {
        let mut previous = 0;
        for level in 1..=2_000 {
            let value = aexp(level);
            assert_eq!(value % 10, 0);
            assert!(value >= previous, "non-monotonic at +{level}");
            previous = value;
        }
    }

    #[test]
    fn matches_floating_point_reference_away_from_rounding_boundaries() {
        for level in 1..=5_000_u32 {
            let reference = 20.0 * f64::from(level).powf(1.55);
            let exact = aexp(level) as f64;
            assert!(
                (exact - reference).abs() <= 5.0 + reference * 1e-12,
                "+{level}: exact {exact}, reference {reference}"
            );
        }
    }

    #[test]
    fn zero_target_and_domain_edges_fail_closed_or_succeed_without_panic() {
        assert_eq!(upgrade_aexp(0), Err(UpgradeAexpError::TargetLevelZero));
        let max = upgrade_aexp(u32::MAX).unwrap();
        assert_eq!(max.algorithm_version, UPGRADE_AEXP_ALGORITHM_VERSION);
        assert!(max.activity_xp > 0 && max.activity_xp.is_multiple_of(10));
    }
}
