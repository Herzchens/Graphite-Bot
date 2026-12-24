//! Explainable rule-based detectors (Spec §71, §72, §75). Every rule follows the same lifecycle:
//! DRAFT does not run; SHADOW and MEASURE only record; LIMITED_ENFORCEMENT and ACTIVE also open a
//! VERIFY_REQUIRED case. A finding is a signal with its numbers, never guilt, and at most one per
//! account and rule is recorded every six hours.
//!
//! PROPOSED thresholds of the later rules:
//! - `CHAT_REPETITION` (ChatRisk): at least 100 chat-XP awards within 12 hours, without counting
//!   breaks over 10 minutes, of whose intervals 90% lie within 1.5 s of the median.
//! - `ROUND_THE_CLOCK` (AutomationRisk): manual Mining/Fishing in at least 22 of 24 hours on each
//!   of the last three 24-hour days.
//! - `CIRCULAR_TRANSFER` (EconomyRisk): within 48 hours, /pay amounts no more than 20% apart go
//!   A->B->C->A, or A->B->A at least twice, moving at least 30,000 Money along the path.
//! - `LEDGER_ANOMALY` (ExploitRisk): a ledger transaction of the last hour that does not sum to
//!   zero, or a Wallet/Bank changed in the last hour that differs from its postings.
//! - `MINIGAME_ANSWER_TIMING` (AutomationRisk): at least 20 correct solo answers in 24 hours, 90%
//!   of them under 1.2 s after the question was posted.
//! - `SANCTION_EVASION` (AccountRisk): an account less than seven days old was paid at least 10,000
//!   Money by an account with an open guilty verdict, no earlier than 48 hours before that case was
//!   opened; the payment or the verdict is less than 48 hours old.
//!
//! PROPOSED: `ECONOMY_FUNNEL` flags a recipient who, within 24 hours, received /pay transfers from
//! at least five distinct accounts that were each created less than three days before sending.
//! High volume, a shared guild or one imbalanced transfer alone never trigger it (§72). It only
//! ever requests a VERIFY_REQUIRED ECONOMY case for the recipient: it never throttles, restricts
//! or sanctions anyone.
//!
//! PROPOSED: one detector, `AUTOMATION_INTERVAL`, reads a player's manual Mining/Fishing
//! operation times from the last two hours. With at least 30 intervals it raises
//! `DETERMINISTIC_TIMING` (standard deviation under 50 ms) or `COOLDOWN_EDGE` (at least 90% of
//! intervals within 150 ms of the shortest one, which must be at least the 7.5 s floor). A
//! finding is a signal with its numbers, never guilt. Its enforcing stages open an AUTOMATION case
//! (a verification request, not a punishment); ACTIVE also answers a repeated
//! finding while that case is still at VERIFY_REQUIRED with a TEMP_THROTTLE of 15 minutes, then
//! 1 hour, then 24 hours. Nothing here ever sets a verdict or climbs past TEMP_THROTTLE, and a
//! failed verification challenge is deliberately never an input.

use serde_json::{Value, json};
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
const CHAT_CODE: &str = "CHAT_REPETITION";
const CHAT_MIN_INTERVALS: usize = 100;
const CHAT_BREAK_MS: f64 = 600_000.0;
const CHAT_TOLERANCE_MS: f64 = 1_500.0;
const CLOCK_CODE: &str = "ROUND_THE_CLOCK";
const CLOCK_HOURS: i64 = 22;
const CLOCK_DAYS: i64 = 3;
const CIRCULAR_CODE: &str = "CIRCULAR_TRANSFER";
const CIRCULAR_MIN_TOTAL: i64 = 30_000;
const LEDGER_CODE: &str = "LEDGER_ANOMALY";
const ANSWER_CODE: &str = "MINIGAME_ANSWER_TIMING";
const EVASION_CODE: &str = "SANCTION_EVASION";
const EVASION_MIN_TOTAL: i64 = 10_000;
const ANSWER_MIN_CORRECT: i64 = 20;
const ANSWER_FAST_MS: f64 = 1_200.0;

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
    Ok(run_automation(pool).await?
        + run_funnel(pool).await?
        + run_chat(pool).await?
        + run_round_the_clock(pool).await?
        + run_circular(pool).await?
        + run_ledger(pool).await?
        + run_answer_timing(pool).await?
        + run_evasion(pool).await?)
}

/// Something one rule saw about one account.
struct Finding {
    user: i64,
    signal: &'static str,
    explanation: String,
    observed: Value,
}

/// One rule's run. It holds the rule's row lock and commits once, so runs never overlap and a
/// finding is never stored without the case it calls for.
struct Pass {
    tx: Transaction<'static, Postgres>,
    code: &'static str,
    version: i32,
    stage: DetectorStage,
}

impl Pass {
    /// `None` while the rule is a DRAFT.
    async fn begin(pool: &PgPool, code: &'static str) -> Result<Option<Self>, DetectorError> {
        let mut tx = pool.begin().await?;
        let row =
            sqlx::query("SELECT stage, version FROM detector_rules WHERE code = $1 FOR UPDATE")
                .bind(code)
                .fetch_one(&mut *tx)
                .await?;
        let stage =
            stage_of(&row.try_get::<String, _>("stage")?).ok_or(DetectorError::BadStageMove)?;
        let version = row.try_get("version")?;
        Ok((stage != DetectorStage::Draft).then_some(Self {
            tx,
            code,
            version,
            stage,
        }))
    }

    /// Stores the finding unless this account already has a recent one from this rule.
    async fn record(&mut self, finding: &Finding) -> Result<bool, DetectorError> {
        let inserted = sqlx::query(
            "INSERT INTO detector_findings (code, rule_version, stage, discord_user_id, signal, \
                    explanation, observed) \
             SELECT $1, $2, $3, $4, $5, $6, $7 WHERE NOT EXISTS( \
                SELECT 1 FROM detector_findings WHERE discord_user_id = $4 AND code = $1 \
                    AND created_at > clock_timestamp() - interval '6 hours')",
        )
        .bind(self.code)
        .bind(self.version)
        .bind(stage_code(self.stage))
        .bind(finding.user)
        .bind(finding.signal)
        .bind(&finding.explanation)
        .bind(&finding.observed)
        .execute(&mut *self.tx)
        .await?;
        Ok(inserted.rows_affected() == 1)
    }

    /// Records the findings; an enforcing rule asks each new one's account to verify in `scope`.
    async fn finish(mut self, scope: &str, findings: Vec<Finding>) -> Result<usize, DetectorError> {
        let mut recorded = 0;
        for finding in findings {
            if !self.record(&finding).await? {
                continue;
            }
            recorded += 1;
            if self.stage.may_enforce() {
                request_verification(
                    &mut self.tx,
                    finding.user,
                    scope,
                    self.code,
                    &finding.explanation,
                )
                .await?;
            }
        }
        self.tx.commit().await?;
        Ok(recorded)
    }
}

/// `ECONOMY_FUNNEL`: recipients of many fresh-account /pay transfers within a day.
async fn run_funnel(pool: &PgPool) -> Result<usize, DetectorError> {
    let Some(mut pass) = Pass::begin(pool, FUNNEL_CODE).await? else {
        return Ok(0);
    };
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
    .fetch_all(&mut *pass.tx)
    .await?;
    let findings = funnels
        .into_iter()
        .map(|(user, senders, total)| Finding {
            user,
            signal: "FRESH_ACCOUNT_FUNNEL",
            explanation: format!(
                "{senders} accounts created less than 3 days before sending paid this account \
                 {total} Money within 24 hours"
            ),
            observed: json!({"senders": senders, "total": total}),
        })
        .collect();
    pass.finish("ECONOMY", findings).await
}

/// `SANCTION_EVASION`: the finding is on the fresh account, never on the sanctioned one.
async fn run_evasion(pool: &PgPool) -> Result<usize, DetectorError> {
    let Some(mut pass) = Pass::begin(pool, EVASION_CODE).await? else {
        return Ok(0);
    };
    let paid: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT rp.discord_user_id, sum(t.amount)::BIGINT \
           FROM player_pay_transfers t \
           JOIN players sp ON sp.id = t.sender_id \
           JOIN players rp ON rp.id = t.recipient_id AND rp.status <> 'DELETED' \
          WHERE t.created_at - rp.created_at < interval '7 days' \
            AND EXISTS(SELECT 1 FROM enforcement_cases c \
                 WHERE c.discord_user_id = sp.discord_user_id AND c.verdict = 'GUILTY' \
                   AND c.released_at IS NULL \
                   AND (c.expires_at IS NULL OR c.expires_at > clock_timestamp()) \
                   AND t.created_at > c.opened_at - interval '48 hours' \
                   AND GREATEST(t.created_at, c.verdict_at) > clock_timestamp() - interval '48 hours') \
          GROUP BY rp.discord_user_id HAVING sum(t.amount) >= $1 LIMIT 200",
    )
    .bind(EVASION_MIN_TOTAL)
    .fetch_all(&mut *pass.tx)
    .await?;
    let findings = paid
        .into_iter()
        .map(|(user, total)| Finding {
            user,
            signal: "PAID_BY_SANCTIONED_ACCOUNT",
            explanation: format!(
                "this new account received {total} Money from a sanctioned account around the time \
                 of its case"
            ),
            observed: json!({"total": total}),
        })
        .collect();
    pass.finish("ACCOUNT", findings).await
}

/// How regular chat-XP awards are: the share of intervals close to the median, breaks left out.
/// `None` unless there is enough of it and it is machine-like.
#[must_use]
#[allow(clippy::cast_precision_loss)]
fn analyze_chat_intervals(intervals_ms: &[f64]) -> Option<(usize, f64, f64)> {
    let mut active: Vec<f64> = intervals_ms
        .iter()
        .copied()
        .filter(|gap| *gap <= CHAT_BREAK_MS)
        .collect();
    if active.len() < CHAT_MIN_INTERVALS {
        return None;
    }
    active.sort_by(f64::total_cmp);
    let median = active[active.len() / 2];
    let near = active
        .iter()
        .filter(|gap| (**gap - median).abs() <= CHAT_TOLERANCE_MS)
        .count() as f64
        / active.len() as f64;
    (near >= EDGE_FRACTION).then_some((active.len(), median, near))
}

/// `CHAT_REPETITION`: only the times of the awards are read; no message text is stored.
async fn run_chat(pool: &PgPool) -> Result<usize, DetectorError> {
    let Some(mut pass) = Pass::begin(pool, CHAT_CODE).await? else {
        return Ok(0);
    };
    let users: Vec<i64> = sqlx::query_scalar(
        "SELECT actor_discord_user_id FROM operations \
          WHERE kind = 'CHAT_XP' AND state = 'COMMITTED' \
            AND created_at > clock_timestamp() - interval '12 hours' \
          GROUP BY actor_discord_user_id HAVING count(*) > $1 LIMIT 200",
    )
    .bind(i64::try_from(CHAT_MIN_INTERVALS).unwrap_or(i64::MAX))
    .fetch_all(&mut *pass.tx)
    .await?;
    let mut findings = Vec::new();
    for user in users {
        let intervals: Vec<f64> = sqlx::query_scalar::<_, Option<f64>>(
            "SELECT (EXTRACT(EPOCH FROM (created_at - lag(created_at) OVER \
                    (ORDER BY created_at))) * 1000)::float8 \
               FROM operations \
              WHERE actor_discord_user_id = $1 AND kind = 'CHAT_XP' AND state = 'COMMITTED' \
                AND created_at > clock_timestamp() - interval '12 hours'",
        )
        .bind(user)
        .fetch_all(&mut *pass.tx)
        .await?
        .into_iter()
        .flatten()
        .collect();
        if let Some((count, median, near)) = analyze_chat_intervals(&intervals) {
            findings.push(Finding {
                user,
                signal: "REGULAR_CHAT_CADENCE",
                explanation: format!(
                    "{:.0}% of {count} chat XP intervals were within 1.5 s of {:.1} s",
                    near * 100.0,
                    median / 1_000.0
                ),
                observed: json!({"intervals": count, "median_ms": median, "share": near}),
            });
        }
    }
    pass.finish("CHAT", findings).await
}

/// `ROUND_THE_CLOCK`.
async fn run_round_the_clock(pool: &PgPool) -> Result<usize, DetectorError> {
    let Some(mut pass) = Pass::begin(pool, CLOCK_CODE).await? else {
        return Ok(0);
    };
    let users: Vec<i64> = sqlx::query_scalar(
        "SELECT actor_discord_user_id FROM ( \
             SELECT actor_discord_user_id, \
                    FLOOR(EXTRACT(EPOCH FROM (now() - created_at)) / 86400) AS day \
               FROM operations \
              WHERE kind IN ('MANUAL_MINING', 'MANUAL_FISHING_CAST') AND state = 'COMMITTED' \
                AND created_at > now() - make_interval(days => $2::int) \
              GROUP BY 1, 2 \
             HAVING count(DISTINCT FLOOR(EXTRACT(EPOCH FROM (now() - created_at)) / 3600)) >= $1 \
         ) days GROUP BY actor_discord_user_id HAVING count(*) >= $2 LIMIT 200",
    )
    .bind(CLOCK_HOURS)
    .bind(CLOCK_DAYS)
    .fetch_all(&mut *pass.tx)
    .await?;
    let findings = users
        .into_iter()
        .map(|user| Finding {
            user,
            signal: "NO_REST",
            explanation: format!(
                "manual actions in at least {CLOCK_HOURS} of 24 hours on {CLOCK_DAYS} days in a row"
            ),
            observed: json!({"hours": CLOCK_HOURS, "days": CLOCK_DAYS}),
        })
        .collect();
    pass.finish("AUTOMATION", findings).await
}

/// `CIRCULAR_TRANSFER`: the finding is on the account the Money started from.
async fn run_circular(pool: &PgPool) -> Result<usize, DetectorError> {
    let Some(mut pass) = Pass::begin(pool, CIRCULAR_CODE).await? else {
        return Ok(0);
    };
    let paths: Vec<(i64, i32, i64)> = sqlx::query_as(
        "WITH triangle AS ( \
             SELECT a.sender_id AS origin, 3 AS accounts, \
                    (a.amount + b.amount + c.amount)::BIGINT AS total \
               FROM player_pay_transfers a \
               JOIN player_pay_transfers b ON b.sender_id = a.recipient_id \
                AND b.recipient_id <> a.sender_id AND b.created_at > a.created_at \
               JOIN player_pay_transfers c ON c.sender_id = b.recipient_id \
                AND c.recipient_id = a.sender_id AND c.created_at > b.created_at \
              WHERE a.created_at > clock_timestamp() - interval '48 hours' \
                AND LEAST(a.amount, b.amount, c.amount) * 5 \
                    >= GREATEST(a.amount, b.amount, c.amount) * 4 \
                AND a.amount + b.amount + c.amount >= $1 \
         ), trips AS ( \
             SELECT a.sender_id AS origin, 2 AS accounts, sum(a.amount)::BIGINT AS total \
               FROM player_pay_transfers a \
              WHERE a.created_at > clock_timestamp() - interval '48 hours' \
                AND EXISTS(SELECT 1 FROM player_pay_transfers b \
                     WHERE b.sender_id = a.recipient_id AND b.recipient_id = a.sender_id \
                       AND b.created_at > a.created_at \
                       AND LEAST(a.amount, b.amount) * 5 >= GREATEST(a.amount, b.amount) * 4) \
              GROUP BY a.sender_id, a.recipient_id \
             HAVING count(*) >= 2 AND sum(a.amount) >= $1 \
                AND (SELECT count(*) FROM player_pay_transfers b \
                      WHERE b.sender_id = a.recipient_id AND b.recipient_id = a.sender_id \
                        AND b.created_at > clock_timestamp() - interval '48 hours') >= 2 \
         ) \
         SELECT DISTINCT ON (p.discord_user_id) p.discord_user_id, x.accounts, x.total \
           FROM (SELECT * FROM triangle UNION ALL SELECT * FROM trips) x \
           JOIN players p ON p.id = x.origin \
          ORDER BY p.discord_user_id, x.total DESC LIMIT 200",
    )
    .bind(CIRCULAR_MIN_TOTAL)
    .fetch_all(&mut *pass.tx)
    .await?;
    let findings = paths
        .into_iter()
        .map(|(user, accounts, total)| Finding {
            user,
            signal: "CIRCULAR_TRANSFER",
            explanation: format!(
                "similar /pay amounts, {total} Money in total, returned to this account through a \
                 loop of {accounts} accounts within 48 hours"
            ),
            observed: json!({"accounts": accounts, "total": total}),
        })
        .collect();
    pass.finish("ECONOMY", findings).await
}

/// `LEDGER_ANOMALY`: objective checks over recently changed accounts only.
async fn run_ledger(pool: &PgPool) -> Result<usize, DetectorError> {
    let Some(mut pass) = Pass::begin(pool, LEDGER_CODE).await? else {
        return Ok(0);
    };
    // One statement, so balances and postings come from the same snapshot.
    let drifted: Vec<(i64, i64, i64, i64, i64)> = sqlx::query_as(
        "SELECT p.discord_user_id, b.wallet, b.bank, s.wallet, s.bank \
           FROM (SELECT player_id, wallet, bank FROM player_balances \
                  WHERE updated_at > clock_timestamp() - interval '1 hour' \
                  ORDER BY updated_at DESC LIMIT 200) b \
           JOIN players p ON p.id = b.player_id AND p.status <> 'DELETED' \
           CROSS JOIN LATERAL (SELECT \
                COALESCE(sum(amount) FILTER (WHERE account_kind = 'WALLET'), 0)::BIGINT AS wallet, \
                COALESCE(sum(amount) FILTER (WHERE account_kind = 'BANK'), 0)::BIGINT AS bank \
               FROM ledger_postings WHERE player_id = b.player_id) s \
          WHERE b.wallet <> s.wallet OR b.bank <> s.bank",
    )
    .fetch_all(&mut *pass.tx)
    .await?;
    let unbalanced: Vec<(i64, String)> = sqlx::query_as(
        "SELECT DISTINCT ON (p.discord_user_id) p.discord_user_id, u.id::TEXT \
           FROM (SELECT t.id FROM ledger_transactions t \
                   JOIN ledger_postings x ON x.transaction_id = t.id \
                  WHERE t.created_at > clock_timestamp() - interval '1 hour' \
                  GROUP BY t.id HAVING sum(x.amount) <> 0 LIMIT 50) u \
           JOIN ledger_postings y ON y.transaction_id = u.id \
           JOIN players p ON p.id = y.player_id AND p.status <> 'DELETED' \
          ORDER BY p.discord_user_id",
    )
    .fetch_all(&mut *pass.tx)
    .await?;
    let findings = unbalanced
        .into_iter()
        .map(|(user, transaction)| Finding {
            user,
            signal: "UNBALANCED_TRANSACTION",
            explanation: format!("ledger transaction {transaction} does not sum to zero"),
            observed: json!({"transaction": transaction}),
        })
        .chain(
            drifted
                .into_iter()
                .map(|(user, wallet, bank, posted_wallet, posted_bank)| Finding {
                    user,
                    signal: "BALANCE_DRIFT",
                    explanation: format!(
                        "Wallet/Bank are {wallet}/{bank} but the ledger says \
                         {posted_wallet}/{posted_bank}"
                    ),
                    observed: json!({"wallet": wallet, "bank": bank,
                        "posted_wallet": posted_wallet, "posted_bank": posted_bank}),
                }),
        )
        .collect();
    pass.finish("EXPLOIT", findings).await
}

/// `MINIGAME_ANSWER_TIMING`: a question is posted by the player's previous input of the same game,
/// so the time between the two is the time taken to answer.
async fn run_answer_timing(pool: &PgPool) -> Result<usize, DetectorError> {
    let Some(mut pass) = Pass::begin(pool, ANSWER_CODE).await? else {
        return Ok(0);
    };
    let rows: Vec<(i64, i64, i64)> = sqlx::query_as(
        "SELECT actor_discord_user_id, count(*), count(*) FILTER (WHERE gap < $2) FROM ( \
             SELECT actor_discord_user_id, kind, result, \
                    (EXTRACT(EPOCH FROM (created_at - lag(created_at) OVER \
                        (PARTITION BY actor_discord_user_id, kind ORDER BY created_at))) \
                     * 1000)::float8 AS gap \
               FROM operations \
              WHERE kind IN ('MINIGAME_MATH_RUSH', 'MINIGAME_GUESSR', 'MINIGAME_GUESSR_STREAK', \
                             'MINIGAME_TRIVIA') \
                AND state = 'COMMITTED' AND created_at > clock_timestamp() - interval '24 hours' \
         ) x WHERE (kind = 'MINIGAME_MATH_RUSH' AND result->>'accepted' = 'true') \
                OR (kind = 'MINIGAME_GUESSR' AND result->>'status' = 'Correct') \
                OR (kind IN ('MINIGAME_GUESSR_STREAK', 'MINIGAME_TRIVIA') \
                    AND result->'previous'->>'correct' = 'true') \
          GROUP BY actor_discord_user_id \
         HAVING count(*) >= $1 AND count(*) FILTER (WHERE gap < $2) * 10 >= count(*) * 9 \
          LIMIT 200",
    )
    .bind(ANSWER_MIN_CORRECT)
    .bind(ANSWER_FAST_MS)
    .fetch_all(&mut *pass.tx)
    .await?;
    let findings = rows
        .into_iter()
        .map(|(user, correct, fast)| Finding {
            user,
            signal: "UNREADABLY_FAST_ANSWERS",
            explanation: format!(
                "{fast} of {correct} correct solo answers came within 1.2 s of the question"
            ),
            observed: json!({"correct": correct, "fast": fast}),
        })
        .collect();
    pass.finish("AUTOMATION", findings).await
}

/// Opens a VERIFY_REQUIRED case unless the player already has an open one in this scope.
async fn request_verification(
    tx: &mut Transaction<'_, Postgres>,
    user: i64,
    scope: &str,
    code: &str,
    explanation: &str,
) -> Result<(), DetectorError> {
    sqlx::query(
        "INSERT INTO enforcement_cases (discord_user_id, scope, reason, opened_by) \
         SELECT $1, $2, left($3, 500), 0 WHERE NOT EXISTS(SELECT 1 FROM enforcement_cases \
            WHERE discord_user_id = $1 AND scope = $2 AND released_at IS NULL)",
    )
    .bind(user)
    .bind(scope)
    .bind(format!("Detector {code}: {explanation}"))
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// `AUTOMATION_INTERVAL`, the one rule whose ACTIVE stage may also throttle a repeat.
async fn run_automation(pool: &PgPool) -> Result<usize, DetectorError> {
    let Some(mut pass) = Pass::begin(pool, CODE).await? else {
        return Ok(0);
    };
    let users: Vec<i64> = sqlx::query_scalar(
        "SELECT actor_discord_user_id FROM operations \
          WHERE kind IN ('MANUAL_MINING', 'MANUAL_FISHING_CAST') AND state = 'COMMITTED' \
            AND created_at > clock_timestamp() - interval '2 hours' \
          GROUP BY actor_discord_user_id HAVING count(*) > $1 LIMIT 200",
    )
    .bind(i64::try_from(MIN_INTERVALS).unwrap_or(30))
    .fetch_all(&mut *pass.tx)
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
        .fetch_all(&mut *pass.tx)
        .await?
        .into_iter()
        .flatten()
        .collect();
        let Some(signal) = analyze_intervals(&intervals) else {
            continue;
        };
        let finding = Finding {
            user,
            signal: signal.signal,
            explanation: signal.explanation.clone(),
            observed: json!({"mean_ms": signal.mean_ms, "stddev_ms": signal.stddev_ms,
                             "intervals": signal.intervals}),
        };
        if !pass.record(&finding).await? {
            continue;
        }
        recorded += 1;
        if pass.stage.may_enforce() {
            respond(&mut pass.tx, pool, user, pass.stage, &signal).await?;
        }
    }
    pass.tx.commit().await?;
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
    fn chat_cadence_needs_hours_of_near_identical_intervals() {
        assert!(analyze_chat_intervals(&vec![61_000.0; 99]).is_none());
        let mut bot = vec![61_000.0; 100];
        bot.push(3_600_000.0); // one long break is ignored
        assert_eq!(analyze_chat_intervals(&bot).unwrap().0, 100);
        let human: Vec<f64> = (0..200)
            .map(|i| 61_000.0 + f64::from(i * 977 % 90_000))
            .collect();
        assert!(analyze_chat_intervals(&human).is_none());
    }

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
