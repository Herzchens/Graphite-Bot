//! Armor damage allocation, armor Unbreaking accumulator and death-loss formulas (Combat v1).
//!
//! Source: Master Spec §30 (armor damage allocator), §34 (armor Unbreaking), §35/§36/§37 (Guardian,
//! Totem Fatigue, true death). Everything here is pure and deterministic; it performs no RNG, no
//! persistence and exposes no command.

use blake3::Hasher;
use thiserror::Error;
use uuid::Uuid;

/// Armor Unbreaking reduces armor durability damage by 2 percentage points per level (PROPOSED
/// linear reading of "Unbreaking X 20% armor durability-damage reduction" at level X = 10, matching
/// the approved linear per-level policy).
pub const ARMOR_UNBREAKING_REDUCTION_PPM_PER_LEVEL: u32 = 20_000;
pub const ARMOR_UNBREAKING_MAX_LEVEL: u8 = 10;
const PPM: u64 = 1_000_000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ArmorPieceIntegrity {
    /// Stable piece identifier (its equipment-slot ordinal); used for deterministic ordering.
    pub piece_index: u8,
    /// Current integrity of a NON-broken piece; broken pieces must be omitted by the caller.
    pub current_integrity: u32,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ArmorDamageAllocation {
    pub absorbed: u64,
    /// Damage that exceeds total armor integrity and reaches the body (a lethal state).
    pub overflow: u64,
    /// Raw wear per piece, before per-item Unbreaking, ordered by `piece_index`.
    pub raw_wear: Vec<(u8, u32)>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Error)]
pub enum ArmorAllocationError {
    #[error("armor piece identifiers must be unique")]
    DuplicatePiece,
    #[error("armor piece integrity must be positive; broken pieces are omitted")]
    NonPositiveIntegrity,
    #[error("armor allocation arithmetic overflowed")]
    Overflow,
}

/// Allocates direct/status structural damage `damage` over the non-broken pieces (§30).
///
/// `A = min(D, I_total)`; each piece first receives `floor(A * I_i / I_total)`, the remaining
/// points go by largest remainder, and equal remainders are ordered by a deterministic rotation
/// derived from `hash(encounter_id, turn_index)` so no slot is permanently favored. Damage is never
/// multiplied per piece. With no armor at all the whole damage overflows.
pub fn allocate_armor_damage(
    pieces: &[ArmorPieceIntegrity],
    damage: u64,
    encounter_id: Uuid,
    turn_index: u32,
) -> Result<ArmorDamageAllocation, ArmorAllocationError> {
    let mut sorted: Vec<ArmorPieceIntegrity> = pieces.to_vec();
    sorted.sort_by_key(|piece| piece.piece_index);
    if sorted
        .windows(2)
        .any(|w| w[0].piece_index == w[1].piece_index)
    {
        return Err(ArmorAllocationError::DuplicatePiece);
    }
    if sorted.iter().any(|piece| piece.current_integrity == 0) {
        return Err(ArmorAllocationError::NonPositiveIntegrity);
    }
    let total: u64 = sorted.iter().map(|p| u64::from(p.current_integrity)).sum();
    if total == 0 {
        return Ok(ArmorDamageAllocation {
            absorbed: 0,
            overflow: damage,
            raw_wear: Vec::new(),
        });
    }
    let absorbed = damage.min(total);
    let overflow = damage - absorbed;

    let mut floors = Vec::with_capacity(sorted.len());
    let mut remainders = Vec::with_capacity(sorted.len());
    for piece in &sorted {
        let numerator = u128::from(absorbed) * u128::from(piece.current_integrity);
        floors.push(
            u64::try_from(numerator / u128::from(total))
                .map_err(|_| ArmorAllocationError::Overflow)?,
        );
        remainders.push(
            u64::try_from(numerator % u128::from(total))
                .map_err(|_| ArmorAllocationError::Overflow)?,
        );
    }
    let assigned: u64 = floors.iter().sum();
    let mut leftover = absorbed - assigned;

    let rotation = tie_rotation(encounter_id, turn_index, sorted.len());
    let mut order: Vec<usize> = (0..sorted.len()).filter(|&i| remainders[i] > 0).collect();
    order.sort_by(|&a, &b| {
        remainders[b].cmp(&remainders[a]).then(
            ((a + sorted.len() - rotation) % sorted.len())
                .cmp(&((b + sorted.len() - rotation) % sorted.len())),
        )
    });
    for index in order {
        if leftover == 0 {
            break;
        }
        floors[index] += 1;
        leftover -= 1;
    }
    debug_assert_eq!(leftover, 0);

    let raw_wear = sorted
        .iter()
        .zip(&floors)
        .map(|(piece, wear)| {
            u32::try_from(*wear)
                .map(|wear| (piece.piece_index, wear))
                .map_err(|_| ArmorAllocationError::Overflow)
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(ArmorDamageAllocation {
        absorbed,
        overflow,
        raw_wear,
    })
}

fn tie_rotation(encounter_id: Uuid, turn_index: u32, len: usize) -> usize {
    let mut hasher = Hasher::new();
    hasher.update(b"graphite.combat.armor-tie.v1\0");
    hasher.update(encounter_id.as_bytes());
    hasher.update(&turn_index.to_be_bytes());
    let bytes = hasher.finalize();
    let value = u64::from_be_bytes(bytes.as_bytes()[..8].try_into().expect("8 bytes"));
    (value % len as u64) as usize
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ArmorUnbreakingOutcome {
    pub applied_wear: u32,
    /// Fixed-point carry in `0..1_000_000`; persists per armor piece for the expedition.
    pub carry_ppm: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Error)]
pub enum ArmorUnbreakingError {
    #[error("armor Unbreaking level must be within 0..=10")]
    LevelOutOfRange,
    #[error("armor Unbreaking carry must be below one whole unit")]
    CarryOutOfRange,
}

/// Passes one piece's allocated wear through its own fixed-point reduction accumulator (§30).
///
/// `applied = floor((wear * (1 - r) + carry) )` with the fractional part carried forward, so
/// repeated 1-damage hits keep the expected reduction instead of rounding to always-zero or
/// always-one.
pub fn apply_armor_unbreaking(
    wear: u32,
    level: u8,
    carry_ppm: u32,
) -> Result<ArmorUnbreakingOutcome, ArmorUnbreakingError> {
    if level > ARMOR_UNBREAKING_MAX_LEVEL {
        return Err(ArmorUnbreakingError::LevelOutOfRange);
    }
    if u64::from(carry_ppm) >= PPM {
        return Err(ArmorUnbreakingError::CarryOutOfRange);
    }
    let reduction = u64::from(ARMOR_UNBREAKING_REDUCTION_PPM_PER_LEVEL) * u64::from(level);
    let scaled = u64::from(wear) * (PPM - reduction) + u64::from(carry_ppm);
    Ok(ArmorUnbreakingOutcome {
        applied_wear: u32::try_from(scaled / PPM).expect("scaled / PPM <= wear"),
        carry_ppm: u32::try_from(scaled % PPM).expect("remainder < PPM"),
    })
}

/// Spendable Activity EXP lost on true death (§37): 0 -> 0; below 100 -> all; otherwise
/// `min(E, max(100, ceil(0.10 * E)))`. Never negative.
#[must_use]
pub fn true_death_activity_exp_loss(spendable_exp: i64) -> i64 {
    if spendable_exp <= 0 {
        return 0;
    }
    if spendable_exp < 100 {
        return spendable_exp;
    }
    let tenth = (spendable_exp + 9) / 10;
    spendable_exp.min(tenth.max(100))
}

/// Activity Levels removed by Guardian (§35): `min(L, min(ceil(0.20 * L), 50))`.
#[must_use]
pub fn guardian_activity_level_loss(activity_level: u32) -> u32 {
    let fifth = activity_level.div_ceil(5);
    activity_level.min(fifth.min(50))
}

/// Totems consumed by the n-th Totem save of one expedition (§36): 1, 2, 4, then disabled.
#[must_use]
pub const fn totem_save_cost(prior_saves_this_expedition: u8) -> Option<u8> {
    match prior_saves_this_expedition {
        0 => Some(1),
        1 => Some(2),
        2 => Some(4),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn piece(i: u8, v: u32) -> ArmorPieceIntegrity {
        ArmorPieceIntegrity {
            piece_index: i,
            current_integrity: v,
        }
    }

    #[test]
    fn allocation_conserves_damage_and_never_exceeds_piece_integrity() {
        let pieces = [piece(0, 1), piece(1, 3), piece(2, 2), piece(3, 1)];
        for damage in 0..=12_u64 {
            for turn in 0..8 {
                let result =
                    allocate_armor_damage(&pieces, damage, Uuid::from_u128(7), turn).unwrap();
                assert_eq!(result.absorbed, damage.min(7));
                assert_eq!(result.overflow, damage.saturating_sub(7));
                let sum: u64 = result.raw_wear.iter().map(|(_, w)| u64::from(*w)).sum();
                assert_eq!(sum, result.absorbed);
                for ((_, wear), original) in result.raw_wear.iter().zip(&pieces) {
                    assert!(*wear <= original.current_integrity);
                }
            }
        }
    }

    #[test]
    fn proportional_floor_then_largest_remainder() {
        // total 10, D=3: ideals 0.3, 0.9, 1.8 -> floors 0,0,1, leftover 2 to remainders 9,8 (>3).
        let pieces = [piece(0, 1), piece(1, 3), piece(2, 6)];
        let result = allocate_armor_damage(&pieces, 3, Uuid::nil(), 0).unwrap();
        assert_eq!(result.raw_wear, vec![(0, 0), (1, 1), (2, 2)]);
    }

    #[test]
    fn equal_remainders_rotate_with_the_encounter_turn_hash() {
        let pieces = [piece(0, 2), piece(1, 2), piece(2, 2), piece(3, 2)];
        let mut winners = std::collections::BTreeSet::new();
        for turn in 0..64 {
            let result = allocate_armor_damage(&pieces, 1, Uuid::from_u128(99), turn).unwrap();
            let hit: Vec<u8> = result
                .raw_wear
                .iter()
                .filter(|(_, w)| *w == 1)
                .map(|(i, _)| *i)
                .collect();
            assert_eq!(hit.len(), 1);
            winners.insert(hit[0]);
            // Deterministic for the same inputs.
            assert_eq!(
                result,
                allocate_armor_damage(&pieces, 1, Uuid::from_u128(99), turn).unwrap()
            );
        }
        assert!(
            winners.len() > 1,
            "ties must not permanently favor one slot"
        );
    }

    #[test]
    fn no_armor_overflows_everything_and_bad_input_is_rejected() {
        let result = allocate_armor_damage(&[], 5, Uuid::nil(), 0).unwrap();
        assert_eq!((result.absorbed, result.overflow), (0, 5));
        assert_eq!(
            allocate_armor_damage(&[piece(0, 1), piece(0, 2)], 1, Uuid::nil(), 0),
            Err(ArmorAllocationError::DuplicatePiece)
        );
        assert_eq!(
            allocate_armor_damage(&[piece(0, 0)], 1, Uuid::nil(), 0),
            Err(ArmorAllocationError::NonPositiveIntegrity)
        );
    }

    #[test]
    fn unbreaking_accumulator_preserves_expected_reduction_over_repeated_single_hits() {
        // Level 10 = 20% reduction: 100 one-point hits apply exactly 80 wear.
        let mut carry = 0;
        let mut applied = 0_u32;
        for _ in 0..100 {
            let out = apply_armor_unbreaking(1, 10, carry).unwrap();
            applied += out.applied_wear;
            carry = out.carry_ppm;
        }
        assert_eq!(applied, 80);
        // Level 0 is the identity.
        assert_eq!(apply_armor_unbreaking(7, 0, 0).unwrap().applied_wear, 7);
        assert_eq!(
            apply_armor_unbreaking(1, 11, 0),
            Err(ArmorUnbreakingError::LevelOutOfRange)
        );
        assert_eq!(
            apply_armor_unbreaking(1, 1, 1_000_000),
            Err(ArmorUnbreakingError::CarryOutOfRange)
        );
    }

    #[test]
    fn death_loss_formulas_match_the_frozen_rules() {
        assert_eq!(true_death_activity_exp_loss(0), 0);
        assert_eq!(true_death_activity_exp_loss(-5), 0);
        assert_eq!(true_death_activity_exp_loss(57), 57);
        assert_eq!(true_death_activity_exp_loss(99), 99);
        assert_eq!(true_death_activity_exp_loss(100), 100);
        assert_eq!(true_death_activity_exp_loss(1_000), 100);
        assert_eq!(true_death_activity_exp_loss(1_001), 101);
        assert_eq!(true_death_activity_exp_loss(50_000), 5_000);

        assert_eq!(guardian_activity_level_loss(0), 0);
        assert_eq!(guardian_activity_level_loss(1), 1);
        assert_eq!(guardian_activity_level_loss(10), 2);
        assert_eq!(guardian_activity_level_loss(11), 3);
        assert_eq!(guardian_activity_level_loss(500), 50);
    }

    #[test]
    fn totem_fatigue_costs_one_two_four_then_disabled() {
        assert_eq!(
            [0, 1, 2, 3, 9].map(totem_save_cost),
            [Some(1), Some(2), Some(4), None, None]
        );
    }
}
