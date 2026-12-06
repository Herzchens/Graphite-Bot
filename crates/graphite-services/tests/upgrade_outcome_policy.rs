use graphite_services::{
    ProtectionOrbTier, UpgradeOutcomePolicyError, compose_downgrade_after_prevention,
    preview_sparkling_upgrade_success, preview_stabilize_downgrade_prevention,
    upgrade_base_outcome_policy,
};

#[test]
fn public_api_preserves_frozen_high_level_upgrade_rows() {
    let ten = upgrade_base_outcome_policy(10).unwrap();
    assert_eq!(
        (ten.success.numerator(), ten.success.denominator()),
        (3, 10)
    );
    assert_eq!(
        (
            ten.downgrade_if_failure.numerator(),
            ten.downgrade_if_failure.denominator()
        ),
        (1, 100)
    );
    assert!(!ten.failure_destroys_equipment);
    assert_eq!(ten.downgrade_levels_on_trigger, 1);
    assert!(ten.success_and_downgrade_parameters_are_independent);
    assert!(ten.protection_orb_resolves_before_stabilize);

    let twenty = upgrade_base_outcome_policy(20).unwrap();
    assert_eq!(
        (twenty.success.numerator(), twenty.success.denominator()),
        (1, 20_000)
    );
    assert_eq!(
        (
            twenty.downgrade_if_failure.numerator(),
            twenty.downgrade_if_failure.denominator()
        ),
        (9, 50)
    );
}

#[test]
fn public_api_applies_relative_sparkling_and_separate_stabilize_components() {
    let sparkling = preview_sparkling_upgrade_success(20, 10).unwrap();
    assert_eq!(sparkling.relative_success_bonus_percent, 50);
    assert_eq!(
        (
            sparkling.adjusted_success.numerator(),
            sparkling.adjusted_success.denominator()
        ),
        (3, 40_000)
    );

    let stabilize = preview_stabilize_downgrade_prevention(10);
    assert_eq!(stabilize.effective_level, 10);
    assert_eq!(
        (
            stabilize.downgrade_prevention.numerator(),
            stabilize.downgrade_prevention.denominator()
        ),
        (7, 10)
    );
    assert!(stabilize.loses_one_level_only_when_prevention_triggers);
}

#[test]
fn public_api_extends_beyond_twenty_without_a_level_cap_and_composes_orb_then_stabilize() {
    let p21 = upgrade_base_outcome_policy(21).unwrap();
    assert_eq!(
        (p21.success.numerator(), p21.success.denominator()),
        (1, 40_000)
    );
    assert_eq!(
        (
            p21.downgrade_if_failure.numerator(),
            p21.downgrade_if_failure.denominator()
        ),
        (21, 100)
    );
    let sparkling = preview_sparkling_upgrade_success(50, 10).unwrap();
    assert_eq!(sparkling.relative_success_bonus_percent, 50);
    assert_eq!(
        upgrade_base_outcome_policy(u64::MAX),
        Err(UpgradeOutcomePolicyError::ArithmeticOverflow)
    );

    let reduced = compose_downgrade_after_prevention(
        p21.downgrade_if_failure,
        Some(ProtectionOrbTier::Medium),
        10,
    )
    .unwrap();
    // 0.21 * 0.6 * 0.3 = 0.0378
    assert_eq!((reduced.numerator(), reduced.denominator()), (189, 5_000));
}
