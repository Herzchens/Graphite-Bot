//! Clan progression, reroll and weekly reward formulas (Spec §59-§62).
//!
//! Pure integer policy kernels only: no membership, persistence, scheduler or command. Rounding the
//! spec leaves open is half-up and recorded in `docs/PLAN_DEVIATIONS.md`.

use thiserror::Error;

pub const CLAN_MAX_MEMBERS: u8 = 40;
pub const CLAN_MAX_LEVEL: u8 = 20;
pub const CLAN_CREATE_MIN_ACCOUNT_LEVEL: u16 = 50;
pub const CLAN_CREATE_MONEY: i64 = 500_000;
pub const CLAN_CREATE_ACTIVITY_EXP: i64 = 25_000;
pub const CLAN_MEMBER_COOLDOWN_HOURS: u32 = 48;
pub const CLAN_ACTIVE_WEEKLY_XP: i64 = 50_000;
pub const CLAN_QUEST_SLOTS: u8 = 5;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Error)]
pub enum ClanPolicyError {
    #[error("Clan level must be within the supported range")]
    LevelOutOfRange,
    #[error("Clan arithmetic overflowed")]
    Overflow,
    #[error("reroll requires at least one payer")]
    NoPayers,
}

/// `ClanProgressCost(L -> L+1) = round1000(20,000 + 10,000(L-1) + 1,500(L-1)^2)` for `L` in 1..=19.
pub fn clan_progress_cost(level: u8) -> Result<i64, ClanPolicyError> {
    if !(1..CLAN_MAX_LEVEL).contains(&level) {
        return Err(ClanPolicyError::LevelOutOfRange);
    }
    let l = i64::from(level) - 1;
    let raw = 20_000 + 10_000 * l + 1_500 * l * l;
    Ok((raw + 500) / 1_000 * 1_000)
}

/// Cumulative Clan Progress XP needed to stand at `level` (level 1 = 0).
pub fn clan_cumulative_progress(level: u8) -> Result<i64, ClanPolicyError> {
    if !(1..=CLAN_MAX_LEVEL).contains(&level) {
        return Err(ClanPolicyError::LevelOutOfRange);
    }
    (1..level).try_fold(0_i64, |sum, l| {
        sum.checked_add(clan_progress_cost(l)?)
            .ok_or(ClanPolicyError::Overflow)
    })
}

/// Level reached with `progress` cumulative Clan Progress XP (capped at level 20, never below 1).
#[must_use]
pub fn clan_level_for_progress(progress: i64) -> u8 {
    let mut level = 1;
    while level < CLAN_MAX_LEVEL
        && clan_cumulative_progress(level + 1).is_ok_and(|need| progress >= need)
    {
        level += 1;
    }
    level
}

/// Weekly permanent conversion:
/// `floor(20% * min(W, 500k) + 10% * min(max(W-500k,0), 500k) + 5% * max(W-1M, 0))`.
#[must_use]
pub fn clan_weekly_progress_gain(weekly_clan_xp: i64) -> i64 {
    let w = weekly_clan_xp.max(0);
    let tier1 = w.min(500_000);
    let tier2 = (w - 500_000).clamp(0, 500_000);
    let tier3 = (w - 1_000_000).max(0);
    (tier1 * 20 + tier2 * 10 + tier3 * 5) / 100
}

#[must_use]
pub const fn clan_week_is_active(weekly_clan_xp: i64) -> bool {
    weekly_clan_xp >= CLAN_ACTIVE_WEEKLY_XP
}

/// Weekly decay from the third consecutive inactive week:
/// `min(100k, max(10k, floor(1.5% * cumulative Clan Progress XP)))`.
#[must_use]
pub fn clan_inactivity_decay(consecutive_inactive_weeks: u32, cumulative_progress: i64) -> i64 {
    if consecutive_inactive_weeks < 3 {
        return 0;
    }
    let percent = cumulative_progress.max(0).saturating_mul(15) / 1_000;
    percent.clamp(10_000, 100_000)
}

/// Paid reroll cost in Weekly Clan XP after the free one: 20k, 40k, 80k, 160k, then doubling.
pub fn clan_paid_reroll_cost(prior_paid_rerolls: u32) -> Result<i64, ClanPolicyError> {
    20_000_i64
        .checked_mul(
            1_i64
                .checked_shl(prior_paid_rerolls)
                .ok_or(ClanPolicyError::Overflow)?,
        )
        .ok_or(ClanPolicyError::Overflow)
}

/// Owner-only escalation surcharge `ceil(0.50 * C * 1.5^E)` computed exactly as `ceil(C*3^E / 2^(E+1))`.
pub fn clan_owner_escalation_surcharge(
    cost: i64,
    prior_escalations: u32,
) -> Result<i64, ClanPolicyError> {
    let numerator = u128::try_from(cost)
        .map_err(|_| ClanPolicyError::Overflow)?
        .checked_mul(
            3_u128
                .checked_pow(prior_escalations)
                .ok_or(ClanPolicyError::Overflow)?,
        )
        .ok_or(ClanPolicyError::Overflow)?;
    let denominator = 1_u128
        .checked_shl(prior_escalations + 1)
        .ok_or(ClanPolicyError::Overflow)?;
    i64::try_from(numerator.div_ceil(denominator)).map_err(|_| ClanPolicyError::Overflow)
}

/// Votes required for a normal reroll: `ceil(active_voters * 2 / 3)`.
#[must_use]
pub const fn clan_reroll_votes_required(active_voters: u32) -> u32 {
    (active_voters * 2).div_ceil(3)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ClanRerollPayer {
    pub is_owner: bool,
    pub contribution: i64,
}

/// Splits reroll cost `C` over eligible payers (contribution > 0, Owner included): each member pays
/// `min(floor(C/N), own_contribution)`; the Owner also covers the integer remainder and every
/// shortfall. Returns per-payer charges in input order, or `None` if the Owner cannot cover (the
/// reroll is rejected atomically).
pub fn clan_reroll_allocation(
    cost: i64,
    payers: &[ClanRerollPayer],
) -> Result<Option<Vec<i64>>, ClanPolicyError> {
    if payers.is_empty() {
        return Err(ClanPolicyError::NoPayers);
    }
    let n = i64::try_from(payers.len()).map_err(|_| ClanPolicyError::Overflow)?;
    let share = cost / n;
    let mut charges: Vec<i64> = payers
        .iter()
        .map(|p| {
            if p.is_owner {
                0
            } else {
                share.min(p.contribution.max(0))
            }
        })
        .collect();
    let paid: i64 = charges.iter().sum();
    let owner_due = cost - paid;
    let Some(owner) = payers.iter().position(|p| p.is_owner) else {
        return Ok((owner_due == 0).then_some(charges));
    };
    if payers[owner].contribution < owner_due {
        return Ok(None);
    }
    charges[owner] = owner_due;
    Ok(Some(charges))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ClanMilestone {
    pub clan_xp: i64,
    pub personal_minimum: i64,
    pub base_money: i64,
    pub base_aexp: i64,
    pub common_crate: bool,
    pub rare_crate: bool,
}

pub const CLAN_MILESTONES: [ClanMilestone; 5] = [
    ClanMilestone {
        clan_xp: 40_000,
        personal_minimum: 1_000,
        base_money: 5_000,
        base_aexp: 100,
        common_crate: false,
        rare_crate: false,
    },
    ClanMilestone {
        clan_xp: 100_000,
        personal_minimum: 3_000,
        base_money: 10_000,
        base_aexp: 200,
        common_crate: false,
        rare_crate: false,
    },
    ClanMilestone {
        clan_xp: 200_000,
        personal_minimum: 6_000,
        base_money: 20_000,
        base_aexp: 350,
        common_crate: true,
        rare_crate: false,
    },
    ClanMilestone {
        clan_xp: 400_000,
        personal_minimum: 10_000,
        base_money: 35_000,
        base_aexp: 600,
        common_crate: false,
        rare_crate: false,
    },
    ClanMilestone {
        clan_xp: 700_000,
        personal_minimum: 15_000,
        base_money: 60_000,
        base_aexp: 1_000,
        common_crate: false,
        rare_crate: true,
    },
];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ClanWeeklyReward {
    pub highest_milestone: u8,
    pub base_money: i64,
    pub base_aexp: i64,
    pub common_crates: u8,
    pub rare_crates: u8,
}

/// Cumulative reward through the highest milestone the member personally qualifies for.
/// PROPOSED reading of "cumulative": rows M1..Mk are summed. Zero contribution means zero reward.
#[must_use]
pub fn clan_weekly_member_reward(
    clan_weekly_xp: i64,
    member_contribution: i64,
) -> ClanWeeklyReward {
    let mut reward = ClanWeeklyReward {
        highest_milestone: 0,
        base_money: 0,
        base_aexp: 0,
        common_crates: 0,
        rare_crates: 0,
    };
    if member_contribution <= 0 {
        return reward;
    }
    for (index, m) in CLAN_MILESTONES.iter().enumerate() {
        if clan_weekly_xp < m.clan_xp || member_contribution < m.personal_minimum {
            break;
        }
        reward.highest_milestone = index as u8 + 1;
        reward.base_money += m.base_money;
        reward.base_aexp += m.base_aexp;
        reward.common_crates += u8::from(m.common_crate);
        reward.rare_crates += u8::from(m.rare_crate);
    }
    reward
}

/// `ClanLevelMultiplier = 1 + 0.01 * (ClanLevel - 1)` in hundredths (max 119).
pub fn clan_level_multiplier_hundredths(level: u8) -> Result<u32, ClanPolicyError> {
    if !(1..=CLAN_MAX_LEVEL).contains(&level) {
        return Err(ClanPolicyError::LevelOutOfRange);
    }
    Ok(100 + u32::from(level) - 1)
}

/// Active-member band multiplier in hundredths: 1-9 = 100, 10-19 = 105, 20-29 = 110, 30-40 = 115.
#[must_use]
pub const fn clan_member_band_multiplier_hundredths(active_members: u8) -> u32 {
    match active_members {
        0..=9 => 100,
        10..=19 => 105,
        20..=29 => 110,
        _ => 115,
    }
}

/// Applies Clan level and band multipliers to a Money/AEXP base amount, rounding half up.
pub fn clan_apply_multipliers(
    base: i64,
    level: u8,
    active_members: u8,
) -> Result<i64, ClanPolicyError> {
    let level_mult = i128::from(clan_level_multiplier_hundredths(level)?);
    let band = i128::from(clan_member_band_multiplier_hundredths(active_members));
    let value = (i128::from(base) * level_mult * band * 2 + 10_000) / 20_000;
    i64::try_from(value).map_err(|_| ClanPolicyError::Overflow)
}

/// Owner reward `5% * OwnerContribution` (0 when `W = 0`), before the Clan level multiplier; kicking
/// other contributors can therefore never raise it.
#[must_use]
pub fn clan_owner_reward_base(weekly_clan_xp: i64, owner_contribution: i64) -> i64 {
    if weekly_clan_xp <= 0 || owner_contribution <= 0 {
        return 0;
    }
    owner_contribution * 5 / 100
}

/// Size of the top-contributor group: `ceil(N_active * 0.30)`.
#[must_use]
pub const fn clan_top_contributor_count(active_members: u32) -> u32 {
    (active_members * 30).div_ceil(100)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progression_costs_and_cumulative_match_the_documented_total() {
        assert_eq!(clan_progress_cost(1), Ok(20_000));
        assert_eq!(clan_progress_cost(2), Ok(32_000)); // 20000+10000+1500 = 31500 -> 32000
        assert_eq!(clan_progress_cost(0), Err(ClanPolicyError::LevelOutOfRange));
        assert_eq!(
            clan_progress_cost(20),
            Err(ClanPolicyError::LevelOutOfRange)
        );
        let total = clan_cumulative_progress(20).unwrap();
        assert!((5_250_000..=5_270_000).contains(&total), "{total}");
        assert_eq!(clan_level_for_progress(-5), 1);
        assert_eq!(clan_level_for_progress(20_000), 2);
        assert_eq!(clan_level_for_progress(i64::MAX), 20);
    }

    #[test]
    fn weekly_gain_is_piecewise_and_floored() {
        assert_eq!(clan_weekly_progress_gain(0), 0);
        assert_eq!(clan_weekly_progress_gain(500_000), 100_000);
        assert_eq!(clan_weekly_progress_gain(1_000_000), 150_000);
        assert_eq!(clan_weekly_progress_gain(2_000_000), 200_000);
        assert_eq!(clan_weekly_progress_gain(7), 1);
        assert!(clan_week_is_active(50_000) && !clan_week_is_active(49_999));
    }

    #[test]
    fn decay_starts_in_week_three_and_is_clamped() {
        assert_eq!(clan_inactivity_decay(2, 5_000_000), 0);
        assert_eq!(clan_inactivity_decay(3, 100), 10_000);
        assert_eq!(clan_inactivity_decay(3, 2_000_000), 30_000);
        assert_eq!(clan_inactivity_decay(9, 50_000_000), 100_000);
    }

    #[test]
    fn reroll_costs_votes_and_escalation_follow_the_formulas() {
        assert_eq!(
            [0, 1, 2, 3, 4].map(|n| clan_paid_reroll_cost(n).unwrap()),
            [20_000, 40_000, 80_000, 160_000, 320_000]
        );
        assert_eq!(clan_owner_escalation_surcharge(20_000, 0), Ok(10_000));
        assert_eq!(clan_owner_escalation_surcharge(20_000, 1), Ok(15_000));
        assert_eq!(clan_owner_escalation_surcharge(20_001, 2), Ok(22_502)); // 0.5*20001*2.25
        assert_eq!(
            [1, 3, 4, 5, 10].map(clan_reroll_votes_required),
            [1, 2, 3, 4, 7]
        );
    }

    #[test]
    fn reroll_allocation_charges_floor_shares_and_owner_covers_the_rest() {
        let payers = [
            ClanRerollPayer {
                is_owner: true,
                contribution: 100_000,
            },
            ClanRerollPayer {
                is_owner: false,
                contribution: 50_000,
            },
            ClanRerollPayer {
                is_owner: false,
                contribution: 1_000,
            },
        ];
        // C = 20,000, N = 3: share 6,666; short member pays 1,000; owner covers the rest.
        let charges = clan_reroll_allocation(20_000, &payers).unwrap().unwrap();
        assert_eq!(charges, vec![20_000 - 6_666 - 1_000, 6_666, 1_000]);
        assert_eq!(charges.iter().sum::<i64>(), 20_000);
        let poor_owner = [
            ClanRerollPayer {
                is_owner: true,
                contribution: 5_000,
            },
            ClanRerollPayer {
                is_owner: false,
                contribution: 50_000,
            },
        ];
        assert_eq!(clan_reroll_allocation(40_000, &poor_owner), Ok(None));
        assert_eq!(
            clan_reroll_allocation(1, &[]),
            Err(ClanPolicyError::NoPayers)
        );
    }

    #[test]
    fn member_reward_is_cumulative_through_the_personally_qualified_milestone() {
        assert_eq!(clan_weekly_member_reward(1_000_000, 0).highest_milestone, 0);
        assert_eq!(
            clan_weekly_member_reward(39_999, 50_000).highest_milestone,
            0
        );
        let r = clan_weekly_member_reward(250_000, 7_000);
        assert_eq!(
            (
                r.highest_milestone,
                r.base_money,
                r.base_aexp,
                r.common_crates
            ),
            (3, 35_000, 650, 1)
        );
        // Personal minimum gates even when the clan reached a higher milestone.
        assert_eq!(
            clan_weekly_member_reward(800_000, 1_000).highest_milestone,
            1
        );
        let top = clan_weekly_member_reward(800_000, 20_000);
        assert_eq!((top.highest_milestone, top.rare_crates), (5, 1));
    }

    #[test]
    fn multipliers_bands_owner_pool_and_top_group() {
        assert_eq!(clan_level_multiplier_hundredths(1), Ok(100));
        assert_eq!(clan_level_multiplier_hundredths(20), Ok(119));
        assert_eq!(
            [1, 9, 10, 19, 20, 29, 30, 40].map(clan_member_band_multiplier_hundredths),
            [100, 100, 105, 105, 110, 110, 115, 115]
        );
        assert_eq!(clan_apply_multipliers(10_000, 20, 40), Ok(13_685)); // 10000*1.19*1.15
        assert_eq!(clan_owner_reward_base(0, 9_999), 0);
        assert_eq!(clan_owner_reward_base(500_000, 10_000), 500);
        assert_eq!(
            [1, 3, 4, 10, 40].map(clan_top_contributor_count),
            [1, 1, 2, 3, 12]
        );
    }
}
