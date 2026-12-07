//! Anti-cheat enforcement ladder, risk scopes, detector lifecycle, challenge-token binding and
//! verdict presentation rules (Spec §70-§76).
//!
//! Pure policy kernel: no risk engine, scoring, storage, CAPTCHA UI or command. Anti-cheat stays
//! secondary to server correctness (§70); nothing here is a substitute for a transactional fix.

use thiserror::Error;

/// Scoped risk dimensions; the global summary is meta context only and never gates by itself.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum RiskDimension {
    Automation,
    Chat,
    Economy,
    Exploit,
    Account,
    GlobalSummary,
}

impl RiskDimension {
    /// A restriction scoped to one dimension must not block unrelated systems (§71).
    #[must_use]
    pub const fn can_gate_enforcement(self) -> bool {
        !matches!(self, Self::GlobalSummary)
    }
}

/// Enforcement ladder, in escalation order (§74).
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum EnforcementLevel {
    Normal,
    VerifyRequired,
    TempThrottle,
    ScopeRestriction,
    SoftFreeze,
    HardFreezeReview,
    ConfirmedSanction,
    FullSuspensionOrBan,
}

/// Evidence available when proposing an escalation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EscalationEvidence {
    /// Number of independent confirmed signals (objective ledger/provenance anomalies count).
    pub independent_signals: u8,
    /// Whether any signal is an objective ledger/provenance anomaly rather than a behavioral model.
    pub has_objective_anomaly: bool,
    /// Whether the only link to a bad actor is shared membership or a trade (guilt by association).
    pub association_only: bool,
    /// Whether a human review has confirmed the case.
    pub review_confirmed: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Error)]
pub enum EnforcementError {
    #[error("escalation must move up exactly one rung from the current level")]
    NotAdjacent,
    #[error("guilt by association alone cannot escalate a sanction")]
    AssociationOnly,
    #[error("a permanent ban cannot be derived from a single behavioral-model signal")]
    BanFromSingleBehavioralSignal,
    #[error("confirmed sanctions require a completed review")]
    ReviewRequired,
}

/// Validates one escalation step. Escalation is a single rung at a time; sanctions need a confirmed
/// review; a ban needs more than one behavioral signal or an objective anomaly (§74).
pub fn validate_escalation(
    from: EnforcementLevel,
    to: EnforcementLevel,
    evidence: EscalationEvidence,
) -> Result<(), EnforcementError> {
    if to <= from || (to as u8) != (from as u8) + 1 {
        return Err(EnforcementError::NotAdjacent);
    }
    if evidence.association_only && to > EnforcementLevel::VerifyRequired {
        return Err(EnforcementError::AssociationOnly);
    }
    if to >= EnforcementLevel::ConfirmedSanction && !evidence.review_confirmed {
        return Err(EnforcementError::ReviewRequired);
    }
    if to == EnforcementLevel::FullSuspensionOrBan
        && evidence.independent_signals < 2
        && !evidence.has_objective_anomaly
    {
        return Err(EnforcementError::BanFromSingleBehavioralSignal);
    }
    Ok(())
}

/// Detector/rule lifecycle (§75): DRAFT -> SHADOW -> MEASURE -> LIMITED_ENFORCEMENT -> ACTIVE.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum DetectorStage {
    Draft,
    Shadow,
    Measure,
    LimitedEnforcement,
    Active,
}

impl DetectorStage {
    #[must_use]
    pub const fn next(self) -> Option<Self> {
        match self {
            Self::Draft => Some(Self::Shadow),
            Self::Shadow => Some(Self::Measure),
            Self::Measure => Some(Self::LimitedEnforcement),
            Self::LimitedEnforcement => Some(Self::Active),
            Self::Active => None,
        }
    }

    /// Only the two stages after measurement may restrict a real player.
    #[must_use]
    pub const fn may_enforce(self) -> bool {
        matches!(self, Self::LimitedEnforcement | Self::Active)
    }
}

/// Identity a challenge token is bound to (§73).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ChallengeBinding {
    pub user_id: u64,
    pub challenge_id: String,
    pub operation_scope: String,
    pub nonce: String,
    pub issued_at_unix_secs: i64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Error)]
pub enum ChallengeError {
    #[error("challenge token does not match the user, challenge, scope or nonce it was issued for")]
    BindingMismatch,
    #[error("challenge token has already been used")]
    AlreadyUsed,
    #[error("challenge token is expired or not yet valid")]
    Expired,
}

/// Verifies a presented token binding against the issued one: exact binding, single use and a
/// short lifetime (`ttl_secs` is supplied by the caller's policy; the spec only requires "short").
pub fn verify_challenge(
    issued: &ChallengeBinding,
    presented: &ChallengeBinding,
    already_used: bool,
    now_unix_secs: i64,
    ttl_secs: i64,
) -> Result<(), ChallengeError> {
    if issued != presented {
        return Err(ChallengeError::BindingMismatch);
    }
    if already_used {
        return Err(ChallengeError::AlreadyUsed);
    }
    let age = now_unix_secs.saturating_sub(issued.issued_at_unix_secs);
    if age < 0 || age > ttl_secs {
        return Err(ChallengeError::Expired);
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Verdict {
    Guilty,
    NotGuilty,
    UnderReview,
}

pub const VERDICT_FLAVOR_LINE: &str = "According to the Oratrice Mécanique d'Analyse Cardinale...";

#[must_use]
pub const fn verdict_label(verdict: Verdict) -> &'static str {
    match verdict {
        Verdict::Guilty => "GUILTY",
        Verdict::NotGuilty => "NOT GUILTY",
        Verdict::UnderReview => "UNDER REVIEW",
    }
}

/// Embed lines in required order: flavor line, then the verdict, and only after the verdict the
/// punishment/scope/duration/case/appeal details. Pending suspicion is never shown as GUILTY and
/// carries no punishment details; a false positive is NOT GUILTY and lists no punishment.
#[must_use]
pub fn render_verdict_lines(verdict: Verdict, details: &[String]) -> Vec<String> {
    let mut lines = vec![
        VERDICT_FLAVOR_LINE.to_owned(),
        verdict_label(verdict).to_owned(),
    ];
    if verdict == Verdict::Guilty {
        lines.extend(details.iter().cloned());
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn evidence(signals: u8, objective: bool) -> EscalationEvidence {
        EscalationEvidence {
            independent_signals: signals,
            has_objective_anomaly: objective,
            association_only: false,
            review_confirmed: true,
        }
    }

    #[test]
    fn escalation_moves_one_rung_and_guards_sanctions_and_bans() {
        use EnforcementLevel::*;
        assert_eq!(
            validate_escalation(Normal, VerifyRequired, evidence(1, false)),
            Ok(())
        );
        assert_eq!(
            validate_escalation(Normal, TempThrottle, evidence(3, true)),
            Err(EnforcementError::NotAdjacent)
        );
        assert_eq!(
            validate_escalation(TempThrottle, Normal, evidence(3, true)),
            Err(EnforcementError::NotAdjacent)
        );
        let unreviewed = EscalationEvidence {
            review_confirmed: false,
            ..evidence(3, true)
        };
        assert_eq!(
            validate_escalation(HardFreezeReview, ConfirmedSanction, unreviewed),
            Err(EnforcementError::ReviewRequired)
        );
        assert_eq!(
            validate_escalation(ConfirmedSanction, FullSuspensionOrBan, evidence(1, false)),
            Err(EnforcementError::BanFromSingleBehavioralSignal)
        );
        assert_eq!(
            validate_escalation(ConfirmedSanction, FullSuspensionOrBan, evidence(2, false)),
            Ok(())
        );
        assert_eq!(
            validate_escalation(ConfirmedSanction, FullSuspensionOrBan, evidence(1, true)),
            Ok(())
        );
        let association = EscalationEvidence {
            association_only: true,
            ..evidence(5, true)
        };
        assert_eq!(
            validate_escalation(VerifyRequired, TempThrottle, association),
            Err(EnforcementError::AssociationOnly)
        );
        assert_eq!(
            validate_escalation(Normal, VerifyRequired, association),
            Ok(())
        );
    }

    #[test]
    fn detector_lifecycle_is_linear_and_only_late_stages_enforce() {
        let mut stage = DetectorStage::Draft;
        let mut seen = vec![stage];
        while let Some(next) = stage.next() {
            stage = next;
            seen.push(stage);
        }
        assert_eq!(seen.len(), 5);
        assert_eq!(seen.iter().filter(|s| s.may_enforce()).count(), 2);
        assert!(!DetectorStage::Measure.may_enforce());
    }

    #[test]
    fn global_risk_summary_never_gates_enforcement() {
        assert!(!RiskDimension::GlobalSummary.can_gate_enforcement());
        assert!(RiskDimension::Automation.can_gate_enforcement());
    }

    fn binding() -> ChallengeBinding {
        ChallengeBinding {
            user_id: 7,
            challenge_id: "c1".into(),
            operation_scope: "automation.start".into(),
            nonce: "n1".into(),
            issued_at_unix_secs: 1_000,
        }
    }

    #[test]
    fn challenge_tokens_are_bound_single_use_and_short_lived() {
        let issued = binding();
        assert_eq!(
            verify_challenge(&issued, &binding(), false, 1_100, 300),
            Ok(())
        );
        let other_scope = ChallengeBinding {
            operation_scope: "market.list".into(),
            ..binding()
        };
        assert_eq!(
            verify_challenge(&issued, &other_scope, false, 1_100, 300),
            Err(ChallengeError::BindingMismatch)
        );
        let other_user = ChallengeBinding {
            user_id: 8,
            ..binding()
        };
        assert_eq!(
            verify_challenge(&issued, &other_user, false, 1_100, 300),
            Err(ChallengeError::BindingMismatch)
        );
        assert_eq!(
            verify_challenge(&issued, &binding(), true, 1_100, 300),
            Err(ChallengeError::AlreadyUsed)
        );
        assert_eq!(
            verify_challenge(&issued, &binding(), false, 1_301, 300),
            Err(ChallengeError::Expired)
        );
        assert_eq!(
            verify_challenge(&issued, &binding(), false, 999, 300),
            Err(ChallengeError::Expired)
        );
    }

    #[test]
    fn verdict_comes_first_and_pending_suspicion_is_never_guilty() {
        let details = vec!["Scope: Automation".to_owned(), "Duration: 24h".to_owned()];
        let guilty = render_verdict_lines(Verdict::Guilty, &details);
        assert_eq!(guilty[0], VERDICT_FLAVOR_LINE);
        assert_eq!(guilty[1], "GUILTY");
        assert_eq!(&guilty[2..], details.as_slice());
        let pending = render_verdict_lines(Verdict::UnderReview, &details);
        assert_eq!(
            pending,
            vec![VERDICT_FLAVOR_LINE.to_owned(), "UNDER REVIEW".to_owned()]
        );
        assert!(!pending.iter().any(|line| line == "GUILTY"));
        assert_eq!(render_verdict_lines(Verdict::NotGuilty, &details).len(), 2);
    }
}
