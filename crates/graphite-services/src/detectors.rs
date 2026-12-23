//! Explainable rule-based detectors (Spec §71, §72, §75): AutomationRisk from command timing and
//! EconomyRisk from fresh-account value funnels.
//!
//! PROPOSED: `ECONOMY_FUNNEL` flags a recipient who, within 24 hours, received /pay transfers from
//! at least five distinct accounts that were each created less than three days before sending.
//! High volume, a shared guild or one imbalanced transfer alone never trigger it (§72). Stage
//! effects follow the same lifecycle as below, but it only ever requests a VERIFY_REQUIRED
//! ECONOMY case for the recipient: it never throttles, restricts or sanctions anyone.
//!
//! PROPOSED: one detector, `AUTOMATION_INTERVAL`, reads a player's manual Mining/Fishing
//! operation times from the last two hours. With at least 30 intervals it raises
//! `DETERMINISTIC_TIMING` (standard deviation under 50 ms) or `COOLDOWN_EDGE` (at least 90% of
//! intervals within 150 ms of the shortest one, which must be at least the 7.5 s floor). A
//! finding is a signal with its numbers, never guilt. Stage effects: DRAFT does not run;
//! SHADOW and MEASURE only record; LIMITED_ENFORCEMENT and ACTIVE open a VERIFY_REQUIRED
//! AUTOMATION case (a verification request, not a punishment); ACTIVE also answers a repeated
//! finding while that case is still at VERIFY_REQUIRED with a TEMP_THROTTLE of 15 minutes, then
//! 1 hour, then 24 hours. Nothing here ever sets a verdict or climbs past TEMP_THROTTLE, and a
//! failed verification challenge is deliberately never an input.

use serde_json::json;
use sqlx::{PgPool, Postgres, Row, Transaction};

use crate::enforcement::{
    CaseDuration, CaseError, enforcement_duration_v1, enforcement_escalate_v1,
};
use crate::integrity_policy::DetectorStage;

const CODE: &str = "AUTOMATION_INTERVAL";
const FUNNEL_CODE: &str = "ECONOMY_FUNNEL";
const FUNNEL_SENDERS: i64 = 5;
const MIN_INTERVALS: usize = 30;
const DETERMINISTIC_STDDEV_MS: f64 = 50.0;
const EDGE_WINDOW_MS: f64 = 150.0;
const EDGE_FRACTION: f64 = 0.9;
const COOLDOWN_FLOOR_MS: f64 = 7_500.0;

#[derive(Clone, Debug, PartialEq)]
pub struct Signal {
    pub signal: &'static str,
    pub explanation: String,
    pub mean_ms: f64,
    pub stddev_ms: f64,
    pub intervals: usize,
}

/// Pure analysis of consecutive manual-action intervals in milliseconds.
#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn analyze_intervals(intervals_ms: &[f64]) -> Option<Signal> {
    if intervals_ms.len() < MIN_INTERVALS {
        return None;
    }
    let count = intervals_ms.len() as f64;
    let mean = intervals_ms.iter().sum::<f64>() / count;
    let variance = intervals_ms
        .iter()
        .map(|value| (value - mean).powi(2))
        .sum::<f64>()
        / count;
    let stddev = variance.sqrt();
    let min = intervals_ms.iter().copied().fold(f64::INFINITY, f64::min);
    let near_edge = intervals_ms
        .iter()
        .filter(|value| **value - min <= EDGE_WINDOW_MS)
        .count() as f64
        / count;
    let (signal, explanation) = if stddev < DETERMINISTIC_STDDEV_MS {
        (
            "DETERMINISTIC_TIMING",
            format!(
                "{} consecutive intervals averaged {mean:.0} ms with a spread of only {stddev:.0} ms",
                intervals_ms.len()
            ),
        )
    } else if min >= COOLDOWN_FLOOR_MS && near_edge >= EDGE_FRACTION {
        (
            "COOLDOWN_EDGE",
            format!(
                "{:.0}% of {} intervals landed within {EDGE_WINDOW_MS:.0} ms of the shortest ({min:.0} ms)",
                near_edge * 100.0,
                intervals_ms.len()
            ),
        )
    } else {
        return None;
    };
    Some(Signal {
        signal,
        explanation,
        mean_ms: mean,
        stddev_ms: stddev,
        intervals: intervals_ms.len(),
    })
}

fn stage_of(code: &str) -> Option<DetectorStage> {
    Some(match code {
        "DRAFT" => DetectorStage::Draft,
        "SHADOW" => DetectorStage::Shadow,
        "MEASURE" => DetectorStage::Measure,
        "LIMITED_ENFORCEMENT" => DetectorStage::LimitedEnforcement,
        "ACTIVE" => DetectorStage::Active,
        _ => return None,
    })
}

const fn stage_code(stage: DetectorStage) -> &'static str {
    match stage {
        DetectorStage::Draft => "DRAFT",
        DetectorStage::Shadow => "SHADOW",
        DetectorStage::Measure => "MEASURE",
        DetectorStage::LimitedEnforcement => "LIMITED_ENFORCEMENT",
        DetectorStage::Active => "ACTIVE",
    }
}

#[must_use]
pub fn parse_stage(text: &str) -> Option<DetectorStage> {
    stage_of(&text.to_ascii_uppercase())
}

#[derive(Debug, thiserror::Error)]
pub enum DetectorError {
    #[error("no such detector")]
    NoSuchDetector,
    #[error("a detector moves forward one stage at a time (any stage may step back)")]
    BadStageMove,
    #[error(transparent)]
    Case(#[from] CaseError),
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

/// Lists `(code, stage, version)`.
pub async fn detectors_list_v1(
    pool: &PgPool,
) -> Result<Vec<(String, DetectorStage, i32)>, DetectorError> {
    let rows: Vec<(String, String, i32)> =
        sqlx::query_as("SELECT code, stage, version FROM detector_rules ORDER BY code")
            .fetch_all(pool)
            .await?;
    Ok(rows
        .into_iter()
        .filter_map(|(code, stage, version)| Some((code, stage_of(&stage)?, version)))
        .collect())
}

/// Moves a detector to `stage`: exactly the next stage, or any earlier stage.
pub async fn detector_set_stage_v1(
    pool: &PgPool,
    code: &str,
    stage: DetectorStage,
) -> Result<DetectorStage, DetectorError> {
    let mut tx = pool.begin().await?;
    let current: String =
        sqlx::query_scalar("SELECT stage FROM detector_rules WHERE code = $1 FOR UPDATE")
            .bind(code)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(DetectorError::NoSuchDetector)?;
    let current = stage_of(&current).ok_or(DetectorError::BadStageMove)?;
    if stage > current && current.next() != Some(stage) {
        return Err(DetectorError::BadStageMove);
    }
    sqlx::query(
        "UPDATE detector_rules SET stage = $2, updated_at = clock_timestamp() WHERE code = $1",
    )
    .bind(code)
    .bind(stage_code(stage))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(stage)
}

/// Recent findings of one player, newest first: `(signal, explanation, stage)`.
pub async fn detector_findings_v1(
    pool: &PgPool,
    user: u64,
) -> Result<Vec<(String, String, String)>, DetectorError> {
    Ok(sqlx::query_as(
        "SELECT signal, explanation, stage FROM detector_findings \
          WHERE discord_user_id = $1 ORDER BY id DESC LIMIT 10",
    )
    .bind(i64::try_from(user).unwrap_or(i64::MAX))
    .fetch_all(pool)
    .await?)
}

/// One detector pass over every detector; returns how many findings it recorded.
pub async fn detectors_run_v1(pool: &PgPool) -> Result<usize, DetectorError> {
    Ok(run_automation(pool).await? + run_funnel(pool).await?)
}

/// `ECONOMY_FUNNEL`: recipients of many fresh-account /pay transfers within a day.
///
/// The pass holds the rule's row lock and commits once, so passes never overlap and a finding is
/// never stored without the case it calls for.
async fn run_funnel(pool: &PgPool) -> Result<usize, DetectorError> {
    let mut tx = pool.begin().await?;
    let row = sqlx::query("SELECT stage, version FROM detector_rules WHERE code = $1 FOR UPDATE")
        .bind(FUNNEL_CODE)
        .fetch_one(&mut *tx)
        .await?;
    let stage = stage_of(&row.try_get::<String, _>("stage")?).ok_or(DetectorError::BadStageMove)?;
    let version: i32 = row.try_get("version")?;
    if stage == DetectorStage::Draft {
        return Ok(0);
    }
    let funnels: Vec<(i64, i64, i64)> = sqlx::query_as(
        "SELECT rp.discord_user_id, count(DISTINCT t.sender_id), sum(t.amount)::BIGINT \
           FROM player_pay_transfers t \
           JOIN players sp ON sp.id = t.sender_id \
           JOIN players rp ON rp.id = t.recipient_id \
          WHERE t.created_at > clock_timestamp() - interval '24 hours' \
            AND t.created_at - sp.created_at < interval '3 days' \
          GROUP BY rp.discord_user_id HAVING count(DISTINCT t.sender_id) >= $1 LIMIT 200",
    )
    .bind(FUNNEL_SENDERS)
    .fetch_all(&mut *tx)
    .await?;
    let mut recorded = 0;
    for (user, senders, total) in funnels {
        let fresh: bool = sqlx::query_scalar(
            "SELECT NOT EXISTS(SELECT 1 FROM detector_findings WHERE discord_user_id = $1 \
                AND code = $2 AND created_at > clock_timestamp() - interval '6 hours')",
        )
        .bind(user)
        .bind(FUNNEL_CODE)
        .fetch_one(&mut *tx)
        .await?;
        if !fresh {
            continue;
        }
        let explanation = format!(
            "{senders} accounts created less than 3 days before sending paid this account \
             {total} Money within 24 hours"
        );
        sqlx::query(
            "INSERT INTO detector_findings (code, rule_version, stage, discord_user_id, signal, \
                    explanation, observed) VALUES ($1, $2, $3, $4, 'FRESH_ACCOUNT_FUNNEL', $5, $6)",
        )
        .bind(FUNNEL_CODE)
        .bind(version)
        .bind(stage_code(stage))
        .bind(user)
        .bind(&explanation)
        .bind(json!({"senders": senders, "total": total}))
        .execute(&mut *tx)
        .await?;
        recorded += 1;
        if stage.may_enforce() {
            request_verification(&mut tx, user, "ECONOMY", FUNNEL_CODE, &explanation).await?;
        }
    }
    tx.commit().await?;
    Ok(recorded)
}

/// Opens a VERIFY_REQUIRED case unless the player already has an open one in this scope.
async fn request_verification(
    tx: &mut Transaction<'_, Postgres>,
    user: i64,
    scope: &str,
    code: &str,
    explanation: &str,
) -> Result<(), DetectorError> {
    let open: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM enforcement_cases WHERE discord_user_id = $1 \
            AND scope = $2 AND released_at IS NULL)",
    )
    .bind(user)
    .bind(scope)
    .fetch_one(&mut **tx)
    .await?;
    if !open {
        sqlx::query(
            "INSERT INTO enforcement_cases (discord_user_id, scope, reason, opened_by) \
             VALUES ($1, $2, $3, 0)",
        )
        .bind(user)
        .bind(scope)
        .bind(format!("Detector {code}: {explanation}"))
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

/// `AUTOMATION_INTERVAL`; like the funnel pass, one at a time and committed once.
async fn run_automation(pool: &PgPool) -> Result<usize, DetectorError> {
    let mut tx = pool.begin().await?;
    let row = sqlx::query("SELECT stage, version FROM detector_rules WHERE code = $1 FOR UPDATE")
        .bind(CODE)
        .fetch_one(&mut *tx)
        .await?;
    let stage = stage_of(&row.try_get::<String, _>("stage")?).ok_or(DetectorError::BadStageMove)?;
    let version: i32 = row.try_get("version")?;
    if stage == DetectorStage::Draft {
        return Ok(0);
    }
    let users: Vec<i64> = sqlx::query_scalar(
        "SELECT actor_discord_user_id FROM operations \
          WHERE kind IN ('MANUAL_MINING', 'MANUAL_FISHING_CAST') AND state = 'COMMITTED' \
            AND created_at > clock_timestamp() - interval '2 hours' \
          GROUP BY actor_discord_user_id HAVING count(*) > $1 LIMIT 200",
    )
    .bind(i64::try_from(MIN_INTERVALS).unwrap_or(30))
    .fetch_all(&mut *tx)
    .await?;
    let mut recorded = 0;
    for user in users {
        // The oldest row in the window has no predecessor, so its interval is NULL.
        let intervals: Vec<f64> = sqlx::query_scalar::<_, Option<f64>>(
            "SELECT (EXTRACT(EPOCH FROM (created_at - lag(created_at) OVER w)) * 1000)::float8 \
               FROM operations \
              WHERE actor_discord_user_id = $1 AND state = 'COMMITTED' \
                AND kind IN ('MANUAL_MINING', 'MANUAL_FISHING_CAST') \
                AND created_at > clock_timestamp() - interval '2 hours' \
             WINDOW w AS (ORDER BY created_at) ORDER BY created_at DESC LIMIT 61",
        )
        .bind(user)
        .fetch_all(&mut *tx)
        .await?
        .into_iter()
        .flatten()
        .collect();
        let Some(signal) = analyze_intervals(&intervals) else {
            continue;
        };
        let fresh: bool = sqlx::query_scalar(
            "SELECT NOT EXISTS(SELECT 1 FROM detector_findings WHERE discord_user_id = $1 \
                AND code = $2 AND created_at > clock_timestamp() - interval '6 hours')",
        )
        .bind(user)
        .bind(CODE)
        .fetch_one(&mut *tx)
        .await?;
        if !fresh {
            continue;
        }
        sqlx::query(
            "INSERT INTO detector_findings (code, rule_version, stage, discord_user_id, signal, \
                    explanation, observed) VALUES ($1, $2, $3, $4, $5, $6, $7)",
        )
        .bind(CODE)
        .bind(version)
        .bind(stage_code(stage))
        .bind(user)
        .bind(signal.signal)
        .bind(&signal.explanation)
        .bind(
            json!({"mean_ms": signal.mean_ms, "stddev_ms": signal.stddev_ms,
                     "intervals": signal.intervals}),
        )
        .execute(&mut *tx)
        .await?;
        recorded += 1;
        if stage.may_enforce() {
            respond(&mut tx, pool, user, stage, &signal).await?;
        }
    }
    tx.commit().await?;
    Ok(recorded)
}

/// LIMITED_ENFORCEMENT and ACTIVE: request verification; ACTIVE answers a repeat with a throttle.
async fn respond(
    tx: &mut Transaction<'_, Postgres>,
    pool: &PgPool,
    user: i64,
    stage: DetectorStage,
    signal: &Signal,
) -> Result<(), DetectorError> {
    let open: Option<(i64, String)> = sqlx::query_as(
        "SELECT case_no, level FROM enforcement_cases WHERE discord_user_id = $1 \
            AND scope = 'AUTOMATION' AND released_at IS NULL ORDER BY case_no DESC LIMIT 1",
    )
    .bind(user)
    .fetch_optional(&mut **tx)
    .await?;
    match open {
        None => {
            sqlx::query(
                "INSERT INTO enforcement_cases (discord_user_id, scope, reason, opened_by) \
                 VALUES ($1, 'AUTOMATION', $2, 0)",
            )
            .bind(user)
            .bind(format!("Detector {CODE}: {}", signal.explanation))
            .execute(&mut **tx)
            .await?;
        }
        Some((case_no, level)) if stage == DetectorStage::Active => {
            let throttles: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM detector_findings WHERE discord_user_id = $1 AND code = $2 \
                    AND stage = 'ACTIVE' AND created_at > clock_timestamp() - interval '7 days'",
            )
            .bind(user)
            .bind(CODE)
            .fetch_one(&mut **tx)
            .await?;
            // The finding just recorded is the first ACTIVE one; repeats start at two.
            let duration = match throttles {
                ..=1 => return Ok(()),
                2 => CaseDuration::Minutes15,
                3 => CaseDuration::Hour1,
                _ => CaseDuration::Hours24,
            };
            if level == "VERIFY_REQUIRED" {
                enforcement_escalate_v1(pool, case_no, 1, false, false).await?;
            }
            // Never past TEMP_THROTTLE here: only a human climbs further.
            if matches!(level.as_str(), "VERIFY_REQUIRED" | "TEMP_THROTTLE") {
                enforcement_duration_v1(pool, case_no, duration).await?;
            }
        }
        Some(_) => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags_machine_timing_but_not_human_jitter() {
        assert!(
            analyze_intervals(&vec![10_000.0; 29]).is_none(),
            "needs 30 intervals"
        );
        let flat = analyze_intervals(&vec![10_000.0; 30]).unwrap();
        assert_eq!(flat.signal, "DETERMINISTIC_TIMING");
        // Humans wander by seconds around the cooldown.
        let human: Vec<f64> = (0..40)
            .map(|i| 10_400.0 + f64::from(i * 137 % 2_300))
            .collect();
        assert!(analyze_intervals(&human).is_none());
        // Edge play: nearly always just over the 7.5 s floor, with some jitter above 50 ms.
        let mut edge: Vec<f64> = (0..37).map(|i| 7_520.0 + f64::from(i % 6) * 25.0).collect();
        edge.extend([7_920.0, 8_100.0, 7_950.0]);
        assert_eq!(analyze_intervals(&edge).unwrap().signal, "COOLDOWN_EDGE");
        // Below the minimum cooldown floor the edge rule does not apply.
        let fast: Vec<f64> = (0..40).map(|i| 2_000.0 + f64::from(i % 6) * 60.0).collect();
        assert!(analyze_intervals(&fast).is_none());
    }
}
