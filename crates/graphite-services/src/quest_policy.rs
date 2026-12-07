//! Quest, co-op, global-objective and Guardian-AEXP policy kernels (Spec §51, §53, §77.4, §77.5, §77.8).
//!
//! Pure integer rules only: no quest board generation, scheduler, storage or command. Rounding the
//! spec leaves open (co-op reward scaling) is recorded as PROPOSED in `docs/PLAN_DEVIATIONS.md`.

use graphite_progression::{
    ProgressionMathError, activity_progress, activity_total_xp_for_level, activity_xp_to_next,
};
use thiserror::Error;

pub const DAILY_QUEST_SLOTS: u8 = 3;
pub const WEEKLY_QUEST_SLOTS: u8 = 3;
pub const COOP_MIN_PARTY: u8 = 2;
pub const COOP_MAX_PARTY: u8 = 4;
pub const COOP_MAX_CLAIMS_PER_DAY: u8 = 2;
pub const CHAT_XP_MIN: i64 = 15;
pub const CHAT_XP_MAX: i64 = 25;
pub const CHAT_XP_COOLDOWN_SECONDS: i64 = 60;
pub const MANUAL_MINE_FISH_ACCOUNT_XP: i64 = 2;
pub const MONSTER_KILL_ACCOUNT_XP: i64 = 1;
pub const MONSTER_KILL_ACCOUNT_XP_CAP_PER_EXPEDITION: i64 = 3;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Error)]
pub enum QuestPolicyError {
    #[error("party size must be within 2..=4")]
    PartySizeOutOfRange,
    #[error("co-op total progress must be positive")]
    NoProgress,
    #[error("quest arithmetic overflowed")]
    Overflow,
    #[error(transparent)]
    Progression(#[from] ProgressionMathError),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum QuestDifficulty {
    Easy,
    Normal,
    Hard,
    Rare,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum QuestBoard {
    Daily,
    Weekly,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct QuestReward {
    pub money: i64,
    pub aexp: i64,
    pub account_xp: i64,
}

/// Base single-player reward before explicitly whitelisted Event/Rebirth modifiers (§77.4).
#[must_use]
pub const fn quest_base_reward(board: QuestBoard, difficulty: QuestDifficulty) -> QuestReward {
    let (money, aexp, account_xp) = match (board, difficulty) {
        (QuestBoard::Daily, QuestDifficulty::Easy) => (8_000, 150, 40),
        (QuestBoard::Daily, QuestDifficulty::Normal) => (15_000, 300, 75),
        (QuestBoard::Daily, QuestDifficulty::Hard) => (30_000, 600, 125),
        (QuestBoard::Daily, QuestDifficulty::Rare) => (60_000, 1_200, 200),
        (QuestBoard::Weekly, QuestDifficulty::Easy) => (40_000, 750, 200),
        (QuestBoard::Weekly, QuestDifficulty::Normal) => (75_000, 1_500, 350),
        (QuestBoard::Weekly, QuestDifficulty::Hard) => (150_000, 3_000, 600),
        (QuestBoard::Weekly, QuestDifficulty::Rare) => (300_000, 6_000, 1_000),
    };
    QuestReward {
        money,
        aexp,
        account_xp,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum QuestRerollCost {
    Free,
    Paid(i64),
    /// No more rerolls until the board resets.
    Disabled,
}

/// Cost of the next reroll given how many rerolls were already used on this board (§77.4).
#[must_use]
pub const fn quest_reroll_cost(board: QuestBoard, rerolls_used: u32) -> QuestRerollCost {
    if rerolls_used == 0 {
        return QuestRerollCost::Free;
    }
    let paid = match board {
        QuestBoard::Daily => match rerolls_used {
            1 => 5_000,
            2 => 15_000,
            3 => 45_000,
            4 => 135_000,
            _ => return QuestRerollCost::Disabled,
        },
        QuestBoard::Weekly => match rerolls_used {
            1 => 25_000,
            2 => 75_000,
            3 => 225_000,
            _ => return QuestRerollCost::Disabled,
        },
    };
    QuestRerollCost::Paid(paid)
}

/// Co-op contract base values by difficulty (§77.8): normalized goal units and reward components.
#[must_use]
pub const fn coop_base(difficulty: QuestDifficulty) -> (i64, QuestReward) {
    match difficulty {
        QuestDifficulty::Easy => (
            40,
            QuestReward {
                money: 20_000,
                aexp: 300,
                account_xp: 75,
            },
        ),
        QuestDifficulty::Normal => (
            80,
            QuestReward {
                money: 50_000,
                aexp: 700,
                account_xp: 150,
            },
        ),
        QuestDifficulty::Hard => (
            140,
            QuestReward {
                money: 110_000,
                aexp: 1_500,
                account_xp: 275,
            },
        ),
        QuestDifficulty::Rare => (
            220,
            QuestReward {
                money: 240_000,
                aexp: 3_000,
                account_xp: 500,
            },
        ),
    }
}

fn check_party(party_size: u8) -> Result<i64, QuestPolicyError> {
    if !(COOP_MIN_PARTY..=COOP_MAX_PARTY).contains(&party_size) {
        return Err(QuestPolicyError::PartySizeOutOfRange);
    }
    Ok(i64::from(party_size))
}

/// `Goal(n) = ceil(BaseGoal * (1 + 0.65 (n-1)))`.
pub fn coop_goal(difficulty: QuestDifficulty, party_size: u8) -> Result<i64, QuestPolicyError> {
    let n = check_party(party_size)?;
    let (base, _) = coop_base(difficulty);
    Ok((base * (100 + 65 * (n - 1)) + 99) / 100)
}

/// Total reward budget `R(n) = BaseReward * (1 + 0.35 (n-1))`, applied to each component and rounded
/// half up (PROPOSED).
pub fn coop_total_reward(
    difficulty: QuestDifficulty,
    party_size: u8,
) -> Result<QuestReward, QuestPolicyError> {
    let n = check_party(party_size)?;
    let (_, base) = coop_base(difficulty);
    let scale = |value: i64| (value * (100 + 35 * (n - 1)) * 2 + 100) / 200;
    Ok(QuestReward {
        money: scale(base.money),
        aexp: scale(base.aexp),
        account_xp: scale(base.account_xp),
    })
}

/// Whether a member qualifies to claim: contribution must be at least `0.5 / n` of total progress.
pub fn coop_member_qualifies(
    party_size: u8,
    member_contribution: i64,
    total_progress: i64,
) -> Result<bool, QuestPolicyError> {
    let n = check_party(party_size)?;
    if total_progress <= 0 {
        return Err(QuestPolicyError::NoProgress);
    }
    Ok(member_contribution
        .max(0)
        .checked_mul(2 * n)
        .ok_or(QuestPolicyError::Overflow)?
        >= total_progress)
}

/// Qualified member reward for one component: contribution-proportional, clamped to
/// `[0.75 * R / n, 1.5 * R / n]`, floored to whole units. Returns `None` if not qualified.
pub fn coop_member_reward_component(
    party_size: u8,
    total_reward: i64,
    member_contribution: i64,
    total_progress: i64,
) -> Result<Option<i64>, QuestPolicyError> {
    if !coop_member_qualifies(party_size, member_contribution, total_progress)? {
        return Ok(None);
    }
    let n = i128::from(party_size);
    let total = i128::from(total_reward);
    let proportional = total * i128::from(member_contribution.max(0)) / i128::from(total_progress);
    let floor = total * 3 / (4 * n);
    let ceiling = total * 3 / (2 * n);
    i64::try_from(proportional.clamp(floor, ceiling))
        .map(Some)
        .map_err(|_| QuestPolicyError::Overflow)
}

/// Global weekly objective target: `max(10,000, ceil(A14 * 200 * 0.35))`.
#[must_use]
pub fn global_objective_target(active_accounts_14d: u64) -> u64 {
    10_000_u64.max(active_accounts_14d.saturating_mul(70))
}

/// Activity EXP after Guardian (§51): `L' = L - d`, then
/// `XP_total(L') + floor(f * XP_to_next(L'))` clamped to `[0, old]`, where `f` is the current
/// within-level fraction. Preserves the player's bar position instead of resetting it.
pub fn guardian_activity_exp_after(old_points: i64) -> Result<i64, QuestPolicyError> {
    let progress = activity_progress(old_points)?;
    let loss = u64::from(crate::guardian_activity_level_loss(
        u32::try_from(progress.level).unwrap_or(u32::MAX),
    ));
    let target = progress.level - loss.min(progress.level);
    let base = activity_total_xp_for_level(target)?;
    let next = i128::from(activity_xp_to_next(target)?);
    let carried =
        i128::from(progress.points_into_level) * next / i128::from(progress.points_for_next_level);
    let value = i128::from(base) + carried;
    Ok(i64::try_from(value)
        .map_err(|_| QuestPolicyError::Overflow)?
        .clamp(0, old_points))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base_rewards_match_the_table() {
        assert_eq!(
            quest_base_reward(QuestBoard::Daily, QuestDifficulty::Normal),
            QuestReward {
                money: 15_000,
                aexp: 300,
                account_xp: 75
            }
        );
        assert_eq!(
            quest_base_reward(QuestBoard::Weekly, QuestDifficulty::Rare),
            QuestReward {
                money: 300_000,
                aexp: 6_000,
                account_xp: 1_000
            }
        );
    }

    #[test]
    fn reroll_costs_follow_the_board_tables() {
        use QuestRerollCost::*;
        assert_eq!(
            [0, 1, 2, 3, 4, 5].map(|n| quest_reroll_cost(QuestBoard::Daily, n)),
            [
                Free,
                Paid(5_000),
                Paid(15_000),
                Paid(45_000),
                Paid(135_000),
                Disabled
            ]
        );
        assert_eq!(
            [0, 1, 2, 3, 4].map(|n| quest_reroll_cost(QuestBoard::Weekly, n)),
            [Free, Paid(25_000), Paid(75_000), Paid(225_000), Disabled]
        );
    }

    #[test]
    fn coop_goal_and_reward_scale_with_party_size() {
        assert_eq!(coop_goal(QuestDifficulty::Easy, 2), Ok(66)); // 40 * 1.65
        assert_eq!(coop_goal(QuestDifficulty::Normal, 4), Ok(236)); // 80 * 2.95
        assert_eq!(coop_goal(QuestDifficulty::Hard, 3), Ok(322)); // 140 * 2.30
        assert_eq!(
            coop_goal(QuestDifficulty::Easy, 1),
            Err(QuestPolicyError::PartySizeOutOfRange)
        );
        let r = coop_total_reward(QuestDifficulty::Normal, 4).unwrap(); // x2.05
        assert_eq!((r.money, r.aexp, r.account_xp), (102_500, 1_435, 308));
    }

    #[test]
    fn coop_claims_need_minimum_share_and_are_clamped() {
        // n = 2: minimum 25% of total progress.
        assert_eq!(coop_member_qualifies(2, 25, 100), Ok(true));
        assert_eq!(coop_member_qualifies(2, 24, 100), Ok(false));
        assert_eq!(coop_member_qualifies(4, 13, 100), Ok(true)); // 12.5%
        assert_eq!(
            coop_member_qualifies(2, 1, 0),
            Err(QuestPolicyError::NoProgress)
        );
        // R = 1000, n = 2: clamp [375, 750].
        assert_eq!(
            coop_member_reward_component(2, 1_000, 25, 100),
            Ok(Some(375))
        );
        assert_eq!(
            coop_member_reward_component(2, 1_000, 50, 100),
            Ok(Some(500))
        );
        assert_eq!(
            coop_member_reward_component(2, 1_000, 95, 100),
            Ok(Some(750))
        );
        assert_eq!(coop_member_reward_component(2, 1_000, 10, 100), Ok(None));
    }

    #[test]
    fn global_target_has_a_floor_of_ten_thousand() {
        assert_eq!(global_objective_target(0), 10_000);
        assert_eq!(global_objective_target(142), 10_000);
        assert_eq!(global_objective_target(143), 10_010);
        assert_eq!(global_objective_target(1_000), 70_000);
    }

    #[test]
    fn guardian_consumes_activity_progress_and_preserves_the_bar_fraction() {
        assert_eq!(guardian_activity_exp_after(0), Ok(0));
        // Level 10 (XP_total(10) = 160) with no progress bar: loses 2 levels -> XP_total(8) = 112.
        let level10 = activity_total_xp_for_level(10).unwrap();
        assert_eq!(
            guardian_activity_exp_after(level10),
            Ok(activity_total_xp_for_level(8).unwrap())
        );
        // Half-way through level 10 keeps half-way through level 8.
        let half = level10 + activity_xp_to_next(10).unwrap() / 2;
        let after = guardian_activity_exp_after(half).unwrap();
        let base = activity_total_xp_for_level(8).unwrap();
        let next8 = activity_xp_to_next(8).unwrap();
        assert!(after >= base && after < base + next8);
        assert!(after <= half);
        assert_eq!(activity_progress(after).unwrap().level, 8);
    }
}
