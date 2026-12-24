//! Shared modifier registry policy: canonical caps, applicability and same-axis combination
//! (Spec §64, §65, §83 and Appendix A).
//!
//! Pure kernel. Values are basis points of the base amount (10,000 bp = +100%). Same-axis relative
//! bonuses are additive and capped before final normalization; no cap is invented here beyond the
//! Appendix A table. There is no event scheduler, storage or command in this module.

use thiserror::Error;

/// Families whose total gain multiplier has a canonical cap.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum ModifierFamily {
    ActionSpeed,
    AccountXp,
    ActivityExp,
    MoneyReward,
    BankInterest,
    /// Smelting, Forge and Repair job speed. PROPOSED cap: the shared action-speed cap.
    ProcessingSpeed,
}

/// Maximum total bonus in basis points for a family.
///
/// Action speed +33.33%, Account XP 2.00x, Activity EXP 1.75x, Money Reward whitelist 1.50x and
/// Bank interest 1.50x base.
#[must_use]
pub const fn modifier_family_cap_bp(family: ModifierFamily) -> i64 {
    match family {
        ModifierFamily::ActionSpeed | ModifierFamily::ProcessingSpeed => 3_333,
        ModifierFamily::AccountXp => 10_000,
        ModifierFamily::ActivityExp => 7_500,
        ModifierFamily::MoneyReward | ModifierFamily::BankInterest => 5_000,
    }
}

/// Expected-value guardrails, hundredths of baseline (non-jackpot fresh EV).
pub const MINING_EV_GUARDRAIL_HUNDREDTHS: u32 = 300;
pub const FISHING_EV_GUARDRAIL_HUNDREDTHS: u32 = 250;

/// Combat chance caps in basis points / percent-of-hundred.
pub const PROTECTION_CHANCE_CAP_BP: u32 = 6_000;
pub const DODGE_CAP_BP: u32 = 1_500;
pub const CRIT_RATE_CAP_BP: u32 = 5_000;
pub const CRIT_RATE_PIERCING_CAP_BP: u32 = 8_000;
pub const CRIT_DAMAGE_CAP_BP: u32 = 30_000;
pub const CRIT_DAMAGE_PIERCING_CAP_BP: u32 = 35_000;
pub const MAX_CONSECUTIVE_ACTIONS: u8 = 2;
pub const MAX_EVENTS_PER_MINING_EXPEDITION: u8 = 2;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ModifierScope {
    Global,
    PartnerGuild,
    System,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ModifierKind {
    ExpEvent,
    Partner,
    Speed,
    FishQuality,
    MoneyReward,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Automation {
    Never,
    /// Configurable per event (`automation_allowed`) or per reward tag.
    Configurable,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ModifierApplicability {
    pub manual: bool,
    pub automation: Automation,
    pub guild_scoped: bool,
    pub job_snapshot: bool,
    pub affects_money: bool,
}

/// The applicability matrix of §65.
#[must_use]
pub const fn modifier_applicability(kind: ModifierKind) -> ModifierApplicability {
    let (automation, money) = match kind {
        ModifierKind::ExpEvent | ModifierKind::Speed | ModifierKind::FishQuality => {
            (Automation::Configurable, false)
        }
        ModifierKind::Partner => (Automation::Never, false),
        ModifierKind::MoneyReward => (Automation::Configurable, true),
    };
    ModifierApplicability {
        manual: true,
        automation,
        guild_scoped: true,
        job_snapshot: true,
        affects_money: money,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ModifierContext {
    pub is_automation: bool,
    /// The event/modifier's `automation_allowed` metadata.
    pub automation_allowed: bool,
    pub scope: ModifierScope,
    /// True when a manual operation occurs in the partner's eligible guild context.
    pub in_partner_guild_context: bool,
}

/// Whether a modifier of `kind` applies to an operation (§64.1).
#[must_use]
pub fn modifier_applies(kind: ModifierKind, context: ModifierContext) -> bool {
    let matrix = modifier_applicability(kind);
    if context.is_automation
        && (matrix.automation == Automation::Never || !context.automation_allowed)
    {
        return false;
    }
    if context.scope == ModifierScope::PartnerGuild && !context.in_partner_guild_context {
        return false;
    }
    matrix.manual || context.is_automation
}

/// When a modifier is evaluated (§64.1).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SnapshotPoint {
    /// Long job: snapshot at Confirm.
    JobConfirm,
    /// Instant operation: evaluated at committed operation time.
    OperationCommit,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModifierEntry {
    pub source: String,
    pub family: ModifierFamily,
    /// Entries sharing a stack group do not stack: only the highest value counts (PROPOSED).
    pub stack_group: String,
    /// Relative bonus in basis points; negative values are debuffs.
    pub value_bp: i64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CombinedModifier {
    pub uncapped_bp: i64,
    pub applied_bp: i64,
    pub cap_applied: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Error)]
pub enum ModifierError {
    #[error("modifier entry targets a different family than the one being combined")]
    FamilyMismatch,
    #[error("modifier arithmetic overflowed")]
    Overflow,
}

/// Combines same-family entries: one counted entry per stack group (the highest), additive across
/// groups, then clamped to `[-10,000, family cap]` bp (a total multiplier can never go negative).
pub fn combine_modifiers(
    family: ModifierFamily,
    entries: &[ModifierEntry],
) -> Result<CombinedModifier, ModifierError> {
    let mut best: std::collections::BTreeMap<&str, i64> = std::collections::BTreeMap::new();
    for entry in entries {
        if entry.family != family {
            return Err(ModifierError::FamilyMismatch);
        }
        best.entry(entry.stack_group.as_str())
            .and_modify(|value| *value = (*value).max(entry.value_bp))
            .or_insert(entry.value_bp);
    }
    let uncapped = best
        .values()
        .try_fold(0_i64, |sum, value| sum.checked_add(*value))
        .ok_or(ModifierError::Overflow)?;
    let cap = modifier_family_cap_bp(family);
    let applied = uncapped.clamp(-10_000, cap);
    Ok(CombinedModifier {
        uncapped_bp: uncapped,
        applied_bp: applied,
        cap_applied: uncapped > cap,
    })
}

/// Applies a combined bonus to a base amount with half-up rounding (non-negative bases).
pub fn apply_modifier_bonus(base: i64, applied_bp: i64) -> Result<i64, ModifierError> {
    let numerator = i128::from(base) * i128::from(10_000 + applied_bp);
    i64::try_from((numerator * 2 + 10_000) / 20_000).map_err(|_| ModifierError::Overflow)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(group: &str, family: ModifierFamily, value_bp: i64) -> ModifierEntry {
        ModifierEntry {
            source: format!("test:{group}"),
            family,
            stack_group: group.to_owned(),
            value_bp,
        }
    }

    #[test]
    fn caps_match_the_appendix_table() {
        assert_eq!(modifier_family_cap_bp(ModifierFamily::ActionSpeed), 3_333);
        assert_eq!(modifier_family_cap_bp(ModifierFamily::AccountXp), 10_000);
        assert_eq!(modifier_family_cap_bp(ModifierFamily::ActivityExp), 7_500);
        assert_eq!(modifier_family_cap_bp(ModifierFamily::MoneyReward), 5_000);
        assert_eq!(modifier_family_cap_bp(ModifierFamily::BankInterest), 5_000);
        assert_eq!(
            (
                PROTECTION_CHANCE_CAP_BP,
                DODGE_CAP_BP,
                CRIT_RATE_CAP_BP,
                CRIT_DAMAGE_CAP_BP
            ),
            (6_000, 1_500, 5_000, 30_000)
        );
        assert_eq!(
            (CRIT_RATE_PIERCING_CAP_BP, CRIT_DAMAGE_PIERCING_CAP_BP),
            (8_000, 35_000)
        );
    }

    #[test]
    fn action_speed_cap_agrees_with_the_cooldown_policy() {
        let cap = crate::max_shared_action_speed_bonus();
        assert_eq!(
            i64::try_from(cap.numerator()).unwrap() * 10_000
                / i64::try_from(cap.denominator()).unwrap(),
            modifier_family_cap_bp(ModifierFamily::ActionSpeed)
        );
    }

    #[test]
    fn same_axis_bonuses_add_across_groups_and_do_not_stack_inside_a_group() {
        let entries = [
            entry("event", ModifierFamily::ActivityExp, 2_000),
            entry("event", ModifierFamily::ActivityExp, 3_000),
            entry("clan", ModifierFamily::ActivityExp, 1_000),
        ];
        let combined = combine_modifiers(ModifierFamily::ActivityExp, &entries).unwrap();
        assert_eq!(combined.uncapped_bp, 4_000);
        assert_eq!(combined.applied_bp, 4_000);
        assert!(!combined.cap_applied);
    }

    #[test]
    fn totals_are_clamped_to_the_family_cap_and_never_below_zero_multiplier() {
        let big = [
            entry("a", ModifierFamily::ActivityExp, 6_000),
            entry("b", ModifierFamily::ActivityExp, 6_000),
        ];
        let combined = combine_modifiers(ModifierFamily::ActivityExp, &big).unwrap();
        assert_eq!(
            (
                combined.uncapped_bp,
                combined.applied_bp,
                combined.cap_applied
            ),
            (12_000, 7_500, true)
        );
        let debuff = [entry("x", ModifierFamily::MoneyReward, -50_000)];
        assert_eq!(
            combine_modifiers(ModifierFamily::MoneyReward, &debuff)
                .unwrap()
                .applied_bp,
            -10_000
        );
        assert_eq!(
            combine_modifiers(ModifierFamily::AccountXp, &big),
            Err(ModifierError::FamilyMismatch)
        );
        assert_eq!(apply_modifier_bonus(1_000, 7_500), Ok(1_750));
        assert_eq!(apply_modifier_bonus(3, 3_333), Ok(4));
    }

    #[test]
    fn applicability_follows_the_matrix_and_automation_metadata() {
        let manual = ModifierContext {
            is_automation: false,
            automation_allowed: false,
            scope: ModifierScope::Global,
            in_partner_guild_context: false,
        };
        let auto = ModifierContext {
            is_automation: true,
            ..manual
        };
        for kind in [
            ModifierKind::ExpEvent,
            ModifierKind::Speed,
            ModifierKind::FishQuality,
            ModifierKind::MoneyReward,
        ] {
            assert!(modifier_applies(kind, manual));
            assert!(
                !modifier_applies(kind, auto),
                "{kind:?} needs automation_allowed"
            );
            assert!(modifier_applies(
                kind,
                ModifierContext {
                    automation_allowed: true,
                    ..auto
                }
            ));
        }
        // Partner never reaches automation, and only applies in the eligible guild context.
        assert!(!modifier_applies(
            ModifierKind::Partner,
            ModifierContext {
                automation_allowed: true,
                ..auto
            }
        ));
        let partner = ModifierContext {
            scope: ModifierScope::PartnerGuild,
            ..manual
        };
        assert!(!modifier_applies(ModifierKind::Partner, partner));
        assert!(modifier_applies(
            ModifierKind::Partner,
            ModifierContext {
                in_partner_guild_context: true,
                ..partner
            }
        ));
        assert!(modifier_applicability(ModifierKind::MoneyReward).affects_money);
        assert!(!modifier_applicability(ModifierKind::Speed).affects_money);
    }
}
