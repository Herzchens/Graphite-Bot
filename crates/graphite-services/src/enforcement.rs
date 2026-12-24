//! Operator enforcement cases (Spec Part XVII, §71/§74/§76) on top of `integrity_policy`.
//!
//! PROPOSED first slice: an operator opens a case (a gating risk dimension + reason) at
//! VERIFY_REQUIRED and climbs the ladder one rung at a time through `validate_escalation`; a verdict
//! (GUILTY confirms the review needed for sanctions, NOT_GUILTY releases) and a release end it.
//! SOFT_FREEZE and above block the account, scoped per §71: ACCOUNT/ECONOMY/EXPLOIT freezes block
//! everything, an AUTOMATION freeze only automation and a CHAT freeze only chat rewards. Lower
//! rungs are recorded for review until detectors and CAPTCHA exist. Authorization (who is an
//! operator) belongs to the caller.

use sqlx::{PgPool, Postgres, Row, Transaction};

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
    #[error("that duration is not allowed at the case's current level and verdict")]
    BadDuration,
    #[error("appeals are open for 30 days after a guilty verdict")]
    AppealClosed,
    #[error("you can only appeal your own case")]
    NotYourCase,
    #[error("this case already has an appeal")]
    AlreadyAppealed,
    #[error("the appeal statement must be 1-500 characters")]
    BadStatement,
    #[error("no such appeal")]
    NoSuchAppeal,
    #[error("that appeal is already resolved")]
    AppealResolved,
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
    open_case(pool, operator, target, scope, reason).await
}

/// [`enforcement_open_v1`] inside a caller's transaction.
pub(crate) async fn open_case<'e>(
    db: impl sqlx::PgExecutor<'e>,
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
    .fetch_one(db)
    .await?;
    view(&row)
}

/// Moves a case up exactly one rung (the old rung's expiry does not carry over); a GUILTY verdict is the confirmed review sanctions need.
pub async fn enforcement_escalate_v1(
    pool: &PgPool,
    case_no: i64,
    signals: u8,
    objective_anomaly: bool,
    association_only: bool,
) -> Result<EnforcementCase, CaseError> {
    let mut tx = pool.begin().await?;
    let case = escalate_in(
        &mut tx,
        case_no,
        signals,
        objective_anomaly,
        association_only,
    )
    .await?;
    tx.commit().await?;
    Ok(case)
}

/// [`enforcement_escalate_v1`] inside a transaction the caller owns.
pub(crate) async fn escalate_in(
    tx: &mut Transaction<'_, Postgres>,
    case_no: i64,
    signals: u8,
    objective_anomaly: bool,
    association_only: bool,
) -> Result<EnforcementCase, CaseError> {
    let row = sqlx::query(concat!(
        "SELECT ",
        cols!(),
        " FROM enforcement_cases WHERE case_no = $1 FOR UPDATE"
    ))
    .bind(case_no)
    .fetch_optional(&mut **tx)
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
        "UPDATE enforcement_cases SET level = $2, expires_at = NULL WHERE case_no = $1 RETURNING ",
        cols!(),
        ""
    ))
    .bind(case_no)
    .bind(level_code(to).ok_or(CaseError::InvalidStoredState)?)
    .fetch_one(&mut **tx)
    .await?;
    view(&row)
}

/// Records a verdict; NOT_GUILTY also releases the case and records the compensation owed.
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
    let mut tx = pool.begin().await?;
    let row = sqlx::query(concat!(
        "UPDATE enforcement_cases SET verdict = $2, verdict_by = $3, \
                verdict_at = CASE WHEN $2 = 'UNDER_REVIEW' THEN NULL ELSE clock_timestamp() END, \
                released_at = CASE WHEN $2 = 'NOT_GUILTY' THEN clock_timestamp() ELSE NULL END, \
                released_by = CASE WHEN $2 = 'NOT_GUILTY' THEN $3 ELSE NULL END \
          WHERE case_no = $1 AND released_at IS NULL RETURNING ",
        cols!(),
        ""
    ))
    .bind(case_no)
    .bind(code)
    .bind(operator)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(row) = row else {
        drop(tx);
        return Err(missing_or_released(pool, case_no).await?);
    };
    if verdict == Verdict::NotGuilty {
        compensate(&mut tx, case_no, "NOT_GUILTY").await?;
    }
    tx.commit().await?;
    view(&row)
}

/// Records the restricted time of a false positive (only cases that reached a restricting rung).
async fn compensate(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    case_no: i64,
    reason: &str,
) -> Result<(), CaseError> {
    sqlx::query(
        "INSERT INTO enforcement_compensations (case_no, discord_user_id, restricted_secs, reason) \
         SELECT case_no, discord_user_id, \
                GREATEST(0, FLOOR(EXTRACT(EPOCH FROM (COALESCE(LEAST(expires_at, \
                    clock_timestamp()), clock_timestamp()) - opened_at))))::BIGINT, $2 \
           FROM enforcement_cases \
          WHERE case_no = $1 AND level NOT IN ('VERIFY_REQUIRED') \
         ON CONFLICT (case_no) DO NOTHING",
    )
    .bind(case_no)
    .bind(reason)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Allowed durations: temporary restrictions 15m/1h/24h, sanctions 1/7/30 days, or permanent.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CaseDuration {
    Minutes15,
    Hour1,
    Hours24,
    Days1,
    Days7,
    Days30,
    Permanent,
}

impl CaseDuration {
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        Some(match text.to_ascii_lowercase().as_str() {
            "15m" => Self::Minutes15,
            "1h" => Self::Hour1,
            "24h" => Self::Hours24,
            "1d" => Self::Days1,
            "7d" => Self::Days7,
            "30d" => Self::Days30,
            "permanent" => Self::Permanent,
            _ => return None,
        })
    }

    const fn seconds(self) -> Option<i64> {
        match self {
            Self::Minutes15 => Some(900),
            Self::Hour1 => Some(3_600),
            Self::Hours24 => Some(86_400),
            Self::Days1 => Some(86_400),
            Self::Days7 => Some(7 * 86_400),
            Self::Days30 => Some(30 * 86_400),
            Self::Permanent => None,
        }
    }
}

/// Sets the case expiry. Temporary durations fit the rungs below a confirmed sanction;
/// sanction durations need CONFIRMED_SANCTION and a GUILTY verdict; permanent needs the top rung
/// and a GUILTY verdict (which the escalation kernel only allows after human review).
pub async fn enforcement_duration_v1(
    pool: &PgPool,
    case_no: i64,
    duration: CaseDuration,
) -> Result<EnforcementCase, CaseError> {
    let mut tx = pool.begin().await?;
    let case = duration_in(&mut tx, case_no, duration).await?;
    tx.commit().await?;
    Ok(case)
}

/// [`enforcement_duration_v1`] inside a transaction the caller owns.
pub(crate) async fn duration_in(
    tx: &mut Transaction<'_, Postgres>,
    case_no: i64,
    duration: CaseDuration,
) -> Result<EnforcementCase, CaseError> {
    let row = sqlx::query(concat!(
        "SELECT ",
        cols!(),
        " FROM enforcement_cases WHERE case_no = $1 FOR UPDATE"
    ))
    .bind(case_no)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(CaseError::NoSuchCase)?;
    let case = view(&row)?;
    if case.released {
        return Err(CaseError::AlreadyReleased);
    }
    let guilty = case.verdict == Verdict::Guilty;
    let allowed = match duration {
        CaseDuration::Minutes15 | CaseDuration::Hour1 | CaseDuration::Hours24 => matches!(
            case.level,
            EnforcementLevel::VerifyRequired
                | EnforcementLevel::TempThrottle
                | EnforcementLevel::ScopeRestriction
                | EnforcementLevel::SoftFreeze
                | EnforcementLevel::HardFreezeReview
        ),
        CaseDuration::Days1 | CaseDuration::Days7 | CaseDuration::Days30 => {
            guilty && case.level == EnforcementLevel::ConfirmedSanction
        }
        CaseDuration::Permanent => guilty && case.level == EnforcementLevel::FullSuspensionOrBan,
    };
    if !allowed {
        return Err(CaseError::BadDuration);
    }
    let row = sqlx::query(concat!(
        "UPDATE enforcement_cases SET expires_at = \
                CASE WHEN $2::BIGINT IS NULL THEN NULL \
                     ELSE clock_timestamp() + make_interval(secs => $2::BIGINT::float8) END \
          WHERE case_no = $1 RETURNING ",
        cols!(),
        ""
    ))
    .bind(case_no)
    .bind(duration.seconds())
    .fetch_one(&mut **tx)
    .await?;
    view(&row)
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Appeal {
    pub id: i64,
    pub case_no: i64,
    pub user: u64,
    pub statement: String,
    pub state: String,
}

fn appeal_view(row: &sqlx::postgres::PgRow) -> Result<Appeal, CaseError> {
    Ok(Appeal {
        id: row.try_get("id")?,
        case_no: row.try_get("case_no")?,
        user: u64::try_from(row.try_get::<i64, _>("discord_user_id")?)
            .map_err(|_| CaseError::BadUser)?,
        statement: row.try_get("statement")?,
        state: row.try_get("state")?,
    })
}

macro_rules! appeal_cols {
    () => {
        "id, case_no, discord_user_id, statement, state"
    };
}

/// A player appeals their own GUILTY case once, within 30 days of the verdict.
pub async fn enforcement_appeal_v1(
    pool: &PgPool,
    user: u64,
    case_no: i64,
    statement: &str,
) -> Result<Appeal, CaseError> {
    let statement = statement.trim();
    if statement.is_empty() || statement.chars().count() > 500 {
        return Err(CaseError::BadStatement);
    }
    let owner: i64 =
        sqlx::query_scalar("SELECT discord_user_id FROM enforcement_cases WHERE case_no = $1")
            .bind(case_no)
            .fetch_optional(pool)
            .await?
            .ok_or(CaseError::NoSuchCase)?;
    if owner != id(user)? {
        return Err(CaseError::NotYourCase);
    }
    let open: bool = sqlx::query_scalar(
        "SELECT verdict = 'GUILTY' AND verdict_at > clock_timestamp() - interval '30 days' \
           FROM enforcement_cases WHERE case_no = $1",
    )
    .bind(case_no)
    .fetch_one(pool)
    .await?;
    if !open {
        return Err(CaseError::AppealClosed);
    }
    let row = sqlx::query(concat!(
        "INSERT INTO enforcement_appeals (case_no, discord_user_id, statement) \
         VALUES ($1, $2, $3) ON CONFLICT (case_no) DO NOTHING RETURNING ",
        appeal_cols!()
    ))
    .bind(case_no)
    .bind(id(user)?)
    .bind(statement)
    .fetch_optional(pool)
    .await?
    .ok_or(CaseError::AlreadyAppealed)?;
    appeal_view(&row)
}

pub async fn enforcement_appeals_open_v1(pool: &PgPool) -> Result<Vec<Appeal>, CaseError> {
    sqlx::query(concat!(
        "SELECT ",
        appeal_cols!(),
        " FROM enforcement_appeals WHERE state = 'OPEN' ORDER BY id LIMIT 20"
    ))
    .fetch_all(pool)
    .await?
    .iter()
    .map(appeal_view)
    .collect()
}

/// A human resolves an appeal. Overturning clears the verdict (NOT_GUILTY), releases the case
/// and records the compensation owed; upholding changes nothing else.
pub async fn enforcement_appeal_resolve_v1(
    pool: &PgPool,
    operator: u64,
    appeal_id: i64,
    overturn: bool,
) -> Result<Appeal, CaseError> {
    let operator = id(operator)?;
    let mut tx = pool.begin().await?;
    let row = sqlx::query(concat!(
        "UPDATE enforcement_appeals SET state = $2, resolved_by = $3, \
                resolved_at = clock_timestamp() \
          WHERE id = $1 AND state = 'OPEN' RETURNING ",
        appeal_cols!()
    ))
    .bind(appeal_id)
    .bind(if overturn { "OVERTURNED" } else { "UPHELD" })
    .bind(operator)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(row) = row else {
        let exists: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM enforcement_appeals WHERE id = $1)")
                .bind(appeal_id)
                .fetch_one(&mut *tx)
                .await?;
        return Err(if exists {
            CaseError::AppealResolved
        } else {
            CaseError::NoSuchAppeal
        });
    };
    let appeal = appeal_view(&row)?;
    if overturn {
        compensate(&mut tx, appeal.case_no, "APPEAL_OVERTURNED").await?;
        sqlx::query(
            "UPDATE enforcement_cases SET verdict = 'NOT_GUILTY', verdict_by = $2, \
                    verdict_at = clock_timestamp(), \
                    released_at = COALESCE(released_at, clock_timestamp()), \
                    released_by = COALESCE(released_by, $2) WHERE case_no = $1",
        )
        .bind(appeal.case_no)
        .bind(operator)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(appeal)
}

/// Compensation records not yet corrected by an operator: `(case, user, restricted seconds)`.
pub async fn enforcement_compensations_open_v1(
    pool: &PgPool,
) -> Result<Vec<(i64, u64, i64)>, CaseError> {
    let rows: Vec<(i64, i64, i64)> = sqlx::query_as(
        "SELECT case_no, discord_user_id, restricted_secs FROM enforcement_compensations \
          WHERE NOT applied ORDER BY id LIMIT 20",
    )
    .fetch_all(pool)
    .await?;
    rows.into_iter()
        .map(|(case, user, secs)| {
            Ok((
                case,
                u64::try_from(user).map_err(|_| CaseError::BadUser)?,
                secs,
            ))
        })
        .collect()
}

pub async fn enforcement_compensation_applied_v1(
    pool: &PgPool,
    case_no: i64,
) -> Result<(), CaseError> {
    let done =
        sqlx::query("UPDATE enforcement_compensations SET applied = TRUE WHERE case_no = $1")
            .bind(case_no)
            .execute(pool)
            .await?;
    if done.rows_affected() == 0 {
        return Err(CaseError::NoSuchCase);
    }
    Ok(())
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

/// Moves every unfinished job and trip of a hard-frozen account forward by the time it was frozen,
/// so a freeze neither finishes nor loses work. Call it on a timer; returns the accounts handled.
pub async fn pause_hard_frozen_jobs_v1(pool: &PgPool) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar("SELECT graphite_pause_hard_frozen_jobs()")
        .fetch_one(pool)
        .await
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
            AND (expires_at IS NULL OR expires_at > clock_timestamp()) \
            AND (level IN ('SOFT_FREEZE', 'HARD_FREEZE_REVIEW', 'CONFIRMED_SANCTION', \
                           'FULL_SUSPENSION_OR_BAN') \
                 OR (level IN ('TEMP_THROTTLE', 'SCOPE_RESTRICTION') AND expires_at IS NOT NULL)) \
          ORDER BY case_no LIMIT 1"
    ))
    .bind(id(user)?)
    .bind(&scopes)
    .fetch_optional(pool)
    .await?;
    row.as_ref().map(view).transpose()
}
