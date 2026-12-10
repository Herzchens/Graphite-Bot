//! Operator enforcement cases (Spec Part XVII, §71/§74/§76) on top of `integrity_policy`.
//!
//! PROPOSED first slice: an operator opens a case (a gating risk dimension + reason) at
//! VERIFY_REQUIRED and climbs the ladder one rung at a time through `validate_escalation`; a verdict
//! (GUILTY confirms the review needed for sanctions, NOT_GUILTY releases) and a release end it.
//! SOFT_FREEZE and above block the account, scoped per §71: ACCOUNT/ECONOMY/EXPLOIT freezes block
//! everything, an AUTOMATION freeze only automation and a CHAT freeze only chat rewards. Lower
//! rungs are recorded for review until detectors and CAPTCHA exist. Authorization (who is an
//! operator) belongs to the caller.

use sqlx::{PgPool, Row};

use crate::integrity_policy::{
    EnforcementError as PolicyError, EnforcementLevel, EscalationEvidence, RiskDimension, Verdict,
    validate_escalation,
};

/// What an enforcement check is gating; wider freezes always include the narrower areas.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EnforcementGate {
    Commands,
    Automation,
    Chat,
}

impl EnforcementGate {
    const fn scopes(self) -> &'static [&'static str] {
        match self {
            Self::Commands => &["ACCOUNT", "ECONOMY", "EXPLOIT"],
            Self::Automation => &["ACCOUNT", "ECONOMY", "EXPLOIT", "AUTOMATION"],
            Self::Chat => &["ACCOUNT", "ECONOMY", "EXPLOIT", "CHAT"],
        }
    }
}

#[must_use]
pub fn parse_scope(text: &str) -> Option<RiskDimension> {
    match text.to_ascii_lowercase().as_str() {
        "automation" => Some(RiskDimension::Automation),
        "chat" => Some(RiskDimension::Chat),
        "economy" => Some(RiskDimension::Economy),
        "exploit" => Some(RiskDimension::Exploit),
        "account" => Some(RiskDimension::Account),
        _ => None,
    }
}

#[must_use]
pub fn parse_verdict(text: &str) -> Option<Verdict> {
    match text.to_ascii_lowercase().as_str() {
        "guilty" => Some(Verdict::Guilty),
        "not_guilty" | "notguilty" | "innocent" => Some(Verdict::NotGuilty),
        _ => None,
    }
}

const fn scope_code(scope: RiskDimension) -> Option<&'static str> {
    match scope {
        RiskDimension::Automation => Some("AUTOMATION"),
        RiskDimension::Chat => Some("CHAT"),
        RiskDimension::Economy => Some("ECONOMY"),
        RiskDimension::Exploit => Some("EXPLOIT"),
        RiskDimension::Account => Some("ACCOUNT"),
        RiskDimension::GlobalSummary => None,
    }
}

fn scope_of(code: &str) -> Option<RiskDimension> {
    parse_scope(code)
}

const fn level_code(level: EnforcementLevel) -> Option<&'static str> {
    match level {
        EnforcementLevel::Normal => None,
        EnforcementLevel::VerifyRequired => Some("VERIFY_REQUIRED"),
        EnforcementLevel::TempThrottle => Some("TEMP_THROTTLE"),
        EnforcementLevel::ScopeRestriction => Some("SCOPE_RESTRICTION"),
        EnforcementLevel::SoftFreeze => Some("SOFT_FREEZE"),
        EnforcementLevel::HardFreezeReview => Some("HARD_FREEZE_REVIEW"),
        EnforcementLevel::ConfirmedSanction => Some("CONFIRMED_SANCTION"),
        EnforcementLevel::FullSuspensionOrBan => Some("FULL_SUSPENSION_OR_BAN"),
    }
}

fn level_of(code: &str) -> Option<EnforcementLevel> {
    [
        EnforcementLevel::VerifyRequired,
        EnforcementLevel::TempThrottle,
        EnforcementLevel::ScopeRestriction,
        EnforcementLevel::SoftFreeze,
        EnforcementLevel::HardFreezeReview,
        EnforcementLevel::ConfirmedSanction,
        EnforcementLevel::FullSuspensionOrBan,
    ]
    .into_iter()
    .find(|level| level_code(*level) == Some(code))
}

const fn next_level(level: EnforcementLevel) -> Option<EnforcementLevel> {
    match level {
        EnforcementLevel::Normal => Some(EnforcementLevel::VerifyRequired),
        EnforcementLevel::VerifyRequired => Some(EnforcementLevel::TempThrottle),
        EnforcementLevel::TempThrottle => Some(EnforcementLevel::ScopeRestriction),
        EnforcementLevel::ScopeRestriction => Some(EnforcementLevel::SoftFreeze),
        EnforcementLevel::SoftFreeze => Some(EnforcementLevel::HardFreezeReview),
        EnforcementLevel::HardFreezeReview => Some(EnforcementLevel::ConfirmedSanction),
        EnforcementLevel::ConfirmedSanction => Some(EnforcementLevel::FullSuspensionOrBan),
        EnforcementLevel::FullSuspensionOrBan => None,
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EnforcementCase {
    pub case_no: i64,
    pub user: u64,
    pub scope: RiskDimension,
    pub level: EnforcementLevel,
    pub verdict: Verdict,
    pub reason: String,
    pub released: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum CaseError {
    #[error("enforcement is unavailable right now")]
    Database(#[from] sqlx::Error),
    #[error("a case needs a reason of 1-500 characters")]
    BadReason,
    #[error("the global summary cannot be the scope of a case")]
    BadScope,
    #[error("no such case")]
    NoSuchCase,
    #[error("that case is already released")]
    AlreadyReleased,
    #[error("the case is already at the top of the ladder")]
    TopOfLadder,
    #[error("{0}")]
    Policy(#[from] PolicyError),
    #[error("invalid stored case")]
    InvalidStoredState,
    #[error("invalid account id")]
    BadUser,
}

fn view(row: &sqlx::postgres::PgRow) -> Result<EnforcementCase, CaseError> {
    Ok(EnforcementCase {
        case_no: row.try_get("case_no")?,
        user: u64::try_from(row.try_get::<i64, _>("discord_user_id")?)
            .map_err(|_| CaseError::BadUser)?,
        scope: scope_of(&row.try_get::<String, _>("scope")?)
            .ok_or(CaseError::InvalidStoredState)?,
        level: level_of(&row.try_get::<String, _>("level")?)
            .ok_or(CaseError::InvalidStoredState)?,
        verdict: match row.try_get::<String, _>("verdict")?.as_str() {
            "GUILTY" => Verdict::Guilty,
            "NOT_GUILTY" => Verdict::NotGuilty,
            "UNDER_REVIEW" => Verdict::UnderReview,
            _ => return Err(CaseError::InvalidStoredState),
        },
        reason: row.try_get("reason")?,
        released: row.try_get::<Option<i64>, _>("released_by")?.is_some(),
    })
}

macro_rules! cols {
    () => {
        "case_no, discord_user_id, scope, level, verdict, reason, released_by"
    };
}

fn id(value: u64) -> Result<i64, CaseError> {
    i64::try_from(value).map_err(|_| CaseError::BadUser)
}

/// Opens a case at VERIFY_REQUIRED, UNDER_REVIEW.
pub async fn enforcement_open_v1(
    pool: &PgPool,
    operator: u64,
    target: u64,
    scope: RiskDimension,
    reason: &str,
) -> Result<EnforcementCase, CaseError> {
    let reason = reason.trim();
    if reason.is_empty() || reason.chars().count() > 500 {
        return Err(CaseError::BadReason);
    }
    let scope = scope_code(scope).ok_or(CaseError::BadScope)?;
    let row = sqlx::query(concat!(
        "INSERT INTO enforcement_cases (discord_user_id, scope, reason, opened_by) \
         VALUES ($1, $2, $3, $4) RETURNING ",
        cols!(),
        ""
    ))
    .bind(id(target)?)
    .bind(scope)
    .bind(reason)
    .bind(id(operator)?)
    .fetch_one(pool)
    .await?;
    view(&row)
}

/// Moves a case up exactly one rung; a GUILTY verdict is the confirmed review sanctions need.
pub async fn enforcement_escalate_v1(
    pool: &PgPool,
    case_no: i64,
    signals: u8,
    objective_anomaly: bool,
    association_only: bool,
) -> Result<EnforcementCase, CaseError> {
    let mut tx = pool.begin().await?;
    let row = sqlx::query(concat!(
        "SELECT ",
        cols!(),
        " FROM enforcement_cases WHERE case_no = $1 FOR UPDATE"
    ))
    .bind(case_no)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(CaseError::NoSuchCase)?;
    let case = view(&row)?;
    if case.released {
        return Err(CaseError::AlreadyReleased);
    }
    let to = next_level(case.level).ok_or(CaseError::TopOfLadder)?;
    validate_escalation(
        case.level,
        to,
        EscalationEvidence {
            independent_signals: signals,
            has_objective_anomaly: objective_anomaly,
            association_only,
            review_confirmed: case.verdict == Verdict::Guilty,
        },
    )?;
    let row = sqlx::query(concat!(
        "UPDATE enforcement_cases SET level = $2 WHERE case_no = $1 RETURNING ",
        cols!(),
        ""
    ))
    .bind(case_no)
    .bind(level_code(to).ok_or(CaseError::InvalidStoredState)?)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    view(&row)
}

/// Records a verdict; NOT_GUILTY also releases the case.
pub async fn enforcement_verdict_v1(
    pool: &PgPool,
    operator: u64,
    case_no: i64,
    verdict: Verdict,
) -> Result<EnforcementCase, CaseError> {
    let code = match verdict {
        Verdict::Guilty => "GUILTY",
        Verdict::NotGuilty => "NOT_GUILTY",
        Verdict::UnderReview => "UNDER_REVIEW",
    };
    let operator = id(operator)?;
    let row = sqlx::query(concat!(
        "UPDATE enforcement_cases SET verdict = $2, verdict_by = $3, \
                released_at = CASE WHEN $2 = 'NOT_GUILTY' THEN clock_timestamp() ELSE NULL END, \
                released_by = CASE WHEN $2 = 'NOT_GUILTY' THEN $3 ELSE NULL END \
          WHERE case_no = $1 AND released_at IS NULL RETURNING ",
        cols!(),
        ""
    ))
    .bind(case_no)
    .bind(code)
    .bind(operator)
    .fetch_optional(pool)
    .await?;
    match row {
        Some(row) => view(&row),
        None => Err(missing_or_released(pool, case_no).await?),
    }
}

pub async fn enforcement_release_v1(
    pool: &PgPool,
    operator: u64,
    case_no: i64,
) -> Result<EnforcementCase, CaseError> {
    let row = sqlx::query(concat!(
        "UPDATE enforcement_cases SET released_at = clock_timestamp(), released_by = $2 \
          WHERE case_no = $1 AND released_at IS NULL RETURNING ",
        cols!(),
        ""
    ))
    .bind(case_no)
    .bind(id(operator)?)
    .fetch_optional(pool)
    .await?;
    match row {
        Some(row) => view(&row),
        None => Err(missing_or_released(pool, case_no).await?),
    }
}

async fn missing_or_released(pool: &PgPool, case_no: i64) -> Result<CaseError, CaseError> {
    let exists: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM enforcement_cases WHERE case_no = $1)")
            .bind(case_no)
            .fetch_one(pool)
            .await?;
    Ok(if exists {
        CaseError::AlreadyReleased
    } else {
        CaseError::NoSuchCase
    })
}

pub async fn enforcement_cases_v1(
    pool: &PgPool,
    target: u64,
) -> Result<Vec<EnforcementCase>, CaseError> {
    let rows = sqlx::query(concat!(
        "SELECT ",
        cols!(),
        " FROM enforcement_cases WHERE discord_user_id = $1 \
          ORDER BY case_no DESC LIMIT 10"
    ))
    .bind(id(target)?)
    .fetch_all(pool)
    .await?;
    rows.iter().map(view).collect()
}

/// The unreleased freeze-level case that blocks `gate` for the account, if any.
pub async fn enforcement_blocking_case_v1(
    pool: &PgPool,
    user: u64,
    gate: EnforcementGate,
) -> Result<Option<EnforcementCase>, CaseError> {
    let scopes: Vec<String> = gate
        .scopes()
        .iter()
        .map(|scope| (*scope).to_owned())
        .collect();
    let row = sqlx::query(concat!(
        "SELECT ",
        cols!(),
        " FROM enforcement_cases WHERE discord_user_id = $1 \
            AND released_at IS NULL AND scope = ANY($2) \
            AND level IN ('SOFT_FREEZE', 'HARD_FREEZE_REVIEW', 'CONFIRMED_SANCTION', \
                          'FULL_SUSPENSION_OR_BAN') \
          ORDER BY case_no LIMIT 1"
    ))
    .bind(id(user)?)
    .bind(&scopes)
    .fetch_optional(pool)
    .await?;
    row.as_ref().map(view).transpose()
}
