//! Verification challenges (Spec §73): a Discord-native text tier and a strong web tier.
//!
//! PROPOSED: the Discord tier is an accessible text question (spelled-out arithmetic, no image,
//! no timing) with three attempts and a five-minute life; passing it satisfies VERIFY_REQUIRED
//! for 24 hours. Failure or timeout is recorded but is never evidence: it creates no finding,
//! no case and no rung. Static image CAPTCHAs are not used.
//!
//! The web tier (`apps/graphite-verify`) is for repeated cases: see [`verification_needed_v1`]. Its
//! link carries a challenge id and a random nonce of which the database keeps only the hash, so the
//! link names exactly one user, scope and issue time. It lives five minutes and passes once.

use std::fmt;
use std::str::FromStr;

use graphite_core::{DomainRng, OperationId, RootSeed};
use sqlx::{PgPool, Row};
use thiserror::Error;
use uuid::Uuid;

use crate::integrity_policy::{ChallengeBinding, ChallengeError, verify_challenge};

const TTL_SECS: i64 = 300;
const MAX_ATTEMPTS: i32 = 3;
/// How often one link may be sent to the provider, which bounds what a link can cost.
const MAX_WEB_ATTEMPTS: i32 = 10;
const SCOPE: &str = "AUTOMATION";
const WORDS: [&str; 20] = [
    "zero",
    "one",
    "two",
    "three",
    "four",
    "five",
    "six",
    "seven",
    "eight",
    "nine",
    "ten",
    "eleven",
    "twelve",
    "thirteen",
    "fourteen",
    "fifteen",
    "sixteen",
    "seventeen",
    "eighteen",
    "nineteen",
];

#[derive(Debug, Error)]
pub enum VerificationError {
    #[error("wait a moment before asking for another challenge")]
    TooSoon,
    #[error("you have no pending challenge; start one with `g verify`")]
    NoChallenge,
    #[error("the challenge was not issued for this account, scope or nonce")]
    Binding,
    #[error("the token was already used")]
    Used,
    #[error("the challenge expired")]
    Expired,
    #[error("too many attempts with this link")]
    TooManyAttempts,
    #[error("invalid account id")]
    BadUser,
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AnswerOutcome {
    Passed,
    Wrong { attempts_left: i32 },
    Failed,
    Expired,
}

fn user_id(user: u64) -> Result<i64, VerificationError> {
    i64::try_from(user).map_err(|_| VerificationError::BadUser)
}

/// Starts (or replaces) the caller's Discord challenge and returns its prompt.
pub async fn verification_start_v1(pool: &PgPool, user: u64) -> Result<String, VerificationError> {
    let user = user_id(user)?;
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(user)
        .execute(&mut *tx)
        .await?;
    let recent: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM verification_challenges WHERE discord_user_id = $1 \
            AND tier = 'DISCORD' AND created_at > clock_timestamp() - interval '10 seconds')",
    )
    .bind(user)
    .fetch_one(&mut *tx)
    .await?;
    if recent {
        return Err(VerificationError::TooSoon);
    }
    sqlx::query(
        "UPDATE verification_challenges SET state = 'EXPIRED' WHERE discord_user_id = $1 \
            AND tier = 'DISCORD' AND state = 'PENDING'",
    )
    .bind(user)
    .execute(&mut *tx)
    .await?;
    let mut rng = DomainRng::derive(
        RootSeed::generate(),
        OperationId::new(),
        "verify.discord.v1",
    );
    let mut below = |bound: u64| rng.sample_uniform_below(bound).unwrap_or(0) as usize;
    let (left, right) = (1 + below(9), 1 + below(9));
    let prompt = format!(
        "Verification: what is {} plus {}? Reply `g verify <number in digits>` within 5 minutes.",
        WORDS[left], WORDS[right]
    );
    sqlx::query(
        "INSERT INTO verification_challenges (id, discord_user_id, tier, scope, nonce, prompt, expected) \
         VALUES ($1, $2, 'DISCORD', $3, $4, $5, $6)",
    )
    .bind(Uuid::now_v7())
    .bind(user)
    .bind(SCOPE)
    .bind(Uuid::now_v7().to_string())
    .bind(&prompt)
    .bind((left + right).to_string())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(prompt)
}

async fn grant(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    user: i64,
    scope: &str,
    web: bool,
) -> Result<(), VerificationError> {
    sqlx::query(
        "INSERT INTO account_verifications AS v \
             (discord_user_id, scope, verified_until, web_verified_until) \
         VALUES ($1, $2, clock_timestamp() + interval '24 hours', \
                 CASE WHEN $3 THEN clock_timestamp() + interval '24 hours' END) \
         ON CONFLICT (discord_user_id, scope) DO UPDATE SET verified_until = EXCLUDED.verified_until, \
             web_verified_until = COALESCE(EXCLUDED.web_verified_until, v.web_verified_until)",
    )
    .bind(user)
    .bind(scope)
    .bind(web)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Answers the caller's pending Discord challenge.
pub async fn verification_answer_v1(
    pool: &PgPool,
    user: u64,
    answer: &str,
) -> Result<AnswerOutcome, VerificationError> {
    let user = user_id(user)?;
    let mut tx = pool.begin().await?;
    let row = sqlx::query(
        "SELECT id, expected, attempts, scope, \
                created_at < clock_timestamp() - make_interval(secs => $2) AS stale \
           FROM verification_challenges WHERE discord_user_id = $1 AND tier = 'DISCORD' \
            AND state = 'PENDING' ORDER BY created_at DESC LIMIT 1 FOR UPDATE",
    )
    .bind(user)
    .bind(TTL_SECS as f64)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(VerificationError::NoChallenge)?;
    let id: Uuid = row.try_get("id")?;
    let outcome = if row.try_get::<bool, _>("stale")? {
        sqlx::query("UPDATE verification_challenges SET state = 'EXPIRED' WHERE id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        AnswerOutcome::Expired
    } else if answer.trim() == row.try_get::<String, _>("expected")? {
        sqlx::query("UPDATE verification_challenges SET state = 'PASSED' WHERE id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        grant(&mut tx, user, &row.try_get::<String, _>("scope")?, false).await?;
        AnswerOutcome::Passed
    } else {
        let attempts = row.try_get::<i32, _>("attempts")? + 1;
        let failed = attempts >= MAX_ATTEMPTS;
        sqlx::query("UPDATE verification_challenges SET attempts = $2, state = $3 WHERE id = $1")
            .bind(id)
            .bind(attempts)
            .bind(if failed { "FAILED" } else { "PENDING" })
            .execute(&mut *tx)
            .await?;
        if failed {
            AnswerOutcome::Failed
        } else {
            AnswerOutcome::Wrong {
                attempts_left: MAX_ATTEMPTS - attempts,
            }
        }
    };
    tx.commit().await?;
    Ok(outcome)
}

/// What an account must pass before it may start Automation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VerificationNeed {
    Nothing,
    Text,
    Web,
}

/// An open VERIFY_REQUIRED case in the Automation or Account scope asks for verification every 24
/// hours. The text question is enough for a first case. The web page is asked for (when the
/// operator runs one, `web_available`) once the account is a repeated case: another case in those
/// scopes within 30 days that did not end NOT_GUILTY, or a second enforcing detector finding since
/// this case was opened. A failed challenge never counts.
pub async fn verification_needed_v1(
    pool: &PgPool,
    user: u64,
    web_available: bool,
) -> Result<VerificationNeed, VerificationError> {
    let user = user_id(user)?;
    let row = sqlx::query(
        "WITH open AS ( \
             SELECT case_no, opened_at FROM enforcement_cases WHERE discord_user_id = $1 \
                AND released_at IS NULL AND scope IN ('AUTOMATION', 'ACCOUNT') \
                AND level = 'VERIFY_REQUIRED'), \
         passed AS ( \
             SELECT verified_until, web_verified_until FROM account_verifications \
              WHERE discord_user_id = $1 AND scope = 'AUTOMATION') \
         SELECT EXISTS(SELECT 1 FROM open) AS asked, \
                EXISTS(SELECT 1 FROM open o JOIN enforcement_cases c ON c.discord_user_id = $1 \
                        AND c.case_no <> o.case_no AND c.scope IN ('AUTOMATION', 'ACCOUNT') \
                        AND c.verdict <> 'NOT_GUILTY' \
                        AND c.opened_at > clock_timestamp() - interval '30 days') \
                OR (SELECT count(*) FROM detector_findings f JOIN detector_rules r USING (code) \
                     WHERE f.discord_user_id = $1 AND r.dimension IN ('AUTOMATION', 'ACCOUNT') \
                       AND f.stage IN ('LIMITED_ENFORCEMENT', 'ACTIVE') \
                       AND f.created_at > (SELECT min(opened_at) FROM open) - interval '1 minute' \
                   ) >= 2 AS repeated, \
                EXISTS(SELECT 1 FROM passed WHERE verified_until > clock_timestamp()) AS text, \
                EXISTS(SELECT 1 FROM passed WHERE web_verified_until > clock_timestamp()) AS web",
    )
    .bind(user)
    .fetch_one(pool)
    .await?;
    if !row.try_get::<bool, _>("asked")? {
        return Ok(VerificationNeed::Nothing);
    }
    let strong = web_available && row.try_get::<bool, _>("repeated")?;
    let passed: bool = row.try_get(if strong { "web" } else { "text" })?;
    Ok(match (passed, strong) {
        (true, _) => VerificationNeed::Nothing,
        (false, true) => VerificationNeed::Web,
        (false, false) => VerificationNeed::Text,
    })
}

/// The secret part of a verification link, written `<challenge id>.<nonce>`.
#[derive(Clone, Eq, PartialEq)]
pub struct WebToken {
    challenge_id: Uuid,
    nonce: [u8; 32],
}

impl WebToken {
    #[must_use]
    pub const fn challenge_id(&self) -> Uuid {
        self.challenge_id
    }

    /// What the database keeps: reading it does not let anyone rebuild the link.
    fn digest(&self) -> String {
        blake3::hash(&self.nonce).to_hex().to_string()
    }
}

impl fmt::Display for WebToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.", self.challenge_id)?;
        self.nonce
            .iter()
            .try_for_each(|byte| write!(f, "{byte:02x}"))
    }
}

/// The nonce is a credential, so it never reaches a log through `{:?}`.
impl fmt::Debug for WebToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "WebToken({})", self.challenge_id)
    }
}

impl FromStr for WebToken {
    type Err = VerificationError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let (id, nonce) = text.split_once('.').ok_or(VerificationError::Binding)?;
        Ok(Self {
            challenge_id: Uuid::parse_str(id).map_err(|_| VerificationError::Binding)?,
            nonce: *blake3::Hash::from_hex(nonce)
                .map_err(|_| VerificationError::Binding)?
                .as_bytes(),
        })
    }
}

/// Issues the caller's web link and withdraws the one before it.
pub async fn verification_issue_web_v1(
    pool: &PgPool,
    user: u64,
) -> Result<WebToken, VerificationError> {
    let user = user_id(user)?;
    let token = WebToken {
        challenge_id: Uuid::now_v7(),
        nonce: *RootSeed::generate().as_bytes(),
    };
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(user)
        .execute(&mut *tx)
        .await?;
    let recent: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM verification_challenges WHERE discord_user_id = $1 \
            AND tier = 'WEB' AND created_at > clock_timestamp() - interval '10 seconds')",
    )
    .bind(user)
    .fetch_one(&mut *tx)
    .await?;
    if recent {
        return Err(VerificationError::TooSoon);
    }
    sqlx::query(
        "UPDATE verification_challenges SET state = 'EXPIRED' WHERE discord_user_id = $1 \
            AND tier = 'WEB' AND state = 'PENDING'",
    )
    .bind(user)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO verification_challenges (id, discord_user_id, tier, scope, nonce) \
         VALUES ($1, $2, 'WEB', $3, $4)",
    )
    .bind(token.challenge_id)
    .bind(user)
    .bind(SCOPE)
    .bind(token.digest())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(token)
}

/// Locks the challenge of a link that is still good; returns its user, scope and attempts.
async fn lock_web(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    token: &WebToken,
) -> Result<(i64, String, i32), VerificationError> {
    let row = sqlx::query(
        "SELECT discord_user_id, scope, nonce, state, attempts, \
                EXTRACT(EPOCH FROM created_at)::BIGINT AS issued, \
                EXTRACT(EPOCH FROM clock_timestamp())::BIGINT AS now \
           FROM verification_challenges WHERE id = $1 AND tier = 'WEB' FOR UPDATE",
    )
    .bind(token.challenge_id)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(VerificationError::Binding)?;
    let user: i64 = row.try_get("discord_user_id")?;
    let scope: String = row.try_get("scope")?;
    let issued_at: i64 = row.try_get("issued")?;
    let bind = |nonce: String| ChallengeBinding {
        user_id: u64::try_from(user).unwrap_or(0),
        challenge_id: token.challenge_id.to_string(),
        operation_scope: scope.clone(),
        nonce,
        issued_at_unix_secs: issued_at,
    };
    let state: String = row.try_get("state")?;
    verify_challenge(
        &bind(row.try_get("nonce")?),
        &bind(token.digest()),
        state == "PASSED",
        row.try_get("now")?,
        TTL_SECS,
    )
    .map_err(|error| match error {
        ChallengeError::BindingMismatch => VerificationError::Binding,
        ChallengeError::AlreadyUsed => VerificationError::Used,
        ChallengeError::Expired => VerificationError::Expired,
    })?;
    if state != "PENDING" {
        return Err(VerificationError::Expired);
    }
    Ok((user, scope, row.try_get("attempts")?))
}

/// Checks a link and counts one attempt, before the provider is asked about the person.
pub async fn verification_open_web_v1(
    pool: &PgPool,
    token: &WebToken,
) -> Result<(), VerificationError> {
    let mut tx = pool.begin().await?;
    let (_, _, attempts) = lock_web(&mut tx, token).await?;
    if attempts >= MAX_WEB_ATTEMPTS {
        return Err(VerificationError::TooManyAttempts);
    }
    sqlx::query("UPDATE verification_challenges SET attempts = attempts + 1 WHERE id = $1")
        .bind(token.challenge_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

/// Completes a web challenge after the provider confirmed a person; it works once.
pub async fn verification_complete_web_v1(
    pool: &PgPool,
    token: &WebToken,
) -> Result<(), VerificationError> {
    let mut tx = pool.begin().await?;
    let (user, scope, _) = lock_web(&mut tx, token).await?;
    sqlx::query("UPDATE verification_challenges SET state = 'PASSED' WHERE id = $1")
        .bind(token.challenge_id)
        .execute(&mut *tx)
        .await?;
    grant(&mut tx, user, &scope, true).await?;
    tx.commit().await?;
    Ok(())
}
