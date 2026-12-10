//! Verification challenges (Spec §73): a Discord-native text tier and a strong web tier.
//!
//! PROPOSED: the Discord tier is an accessible text question (spelled-out arithmetic, no image,
//! no timing) with three attempts and a five-minute life; passing it satisfies VERIFY_REQUIRED
//! for 24 hours. Failure or timeout is recorded but is never evidence: it creates no finding,
//! no case and no rung. The web tier issues a single-use token bound to user, challenge id,
//! scope, issue time and nonce through the shared kernel; the page and provider that complete it
//! are external and call `verification_complete_web_v1`. Static image CAPTCHAs are not used.

use graphite_core::{DomainRng, OperationId, RootSeed};
use sqlx::{PgPool, Row};
use thiserror::Error;
use uuid::Uuid;

use crate::integrity_policy::{ChallengeBinding, ChallengeError, verify_challenge};

const TTL_SECS: i64 = 300;
const MAX_ATTEMPTS: i32 = 3;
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
) -> Result<(), VerificationError> {
    sqlx::query(
        "INSERT INTO account_verifications (discord_user_id, scope, verified_until) \
         VALUES ($1, $2, clock_timestamp() + interval '24 hours') \
         ON CONFLICT (discord_user_id, scope) DO UPDATE SET verified_until = EXCLUDED.verified_until",
    )
    .bind(user)
    .bind(scope)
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
        grant(&mut tx, user, &row.try_get::<String, _>("scope")?).await?;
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

/// Whether the account must pass verification before it may start Automation: an open
/// VERIFY_REQUIRED case in the Automation or Account scope with no unexpired verification.
pub async fn verification_needed_v1(pool: &PgPool, user: u64) -> Result<bool, VerificationError> {
    let user = user_id(user)?;
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM enforcement_cases c WHERE c.discord_user_id = $1 \
                AND c.released_at IS NULL AND c.scope IN ('AUTOMATION', 'ACCOUNT') \
                AND c.level = 'VERIFY_REQUIRED') \
            AND NOT EXISTS(SELECT 1 FROM account_verifications v WHERE v.discord_user_id = $1 \
                AND v.scope = 'AUTOMATION' AND v.verified_until > clock_timestamp())",
    )
    .bind(user)
    .fetch_one(pool)
    .await?)
}

/// What the external web page needs to run the strong tier.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WebChallenge {
    pub challenge_id: Uuid,
    pub nonce: String,
    pub issued_at_unix_secs: i64,
}

pub async fn verification_issue_web_v1(
    pool: &PgPool,
    user: u64,
    scope: &str,
) -> Result<WebChallenge, VerificationError> {
    let id = Uuid::now_v7();
    let nonce = Uuid::now_v7().to_string();
    let issued: i64 = sqlx::query_scalar(
        "INSERT INTO verification_challenges (id, discord_user_id, tier, scope, nonce) \
         VALUES ($1, $2, 'WEB', $3, $4) RETURNING EXTRACT(EPOCH FROM created_at)::BIGINT",
    )
    .bind(id)
    .bind(user_id(user)?)
    .bind(scope)
    .bind(&nonce)
    .fetch_one(pool)
    .await?;
    Ok(WebChallenge {
        challenge_id: id,
        nonce,
        issued_at_unix_secs: issued,
    })
}

/// Completes a web challenge after the provider verified the human; single use, short-lived.
pub async fn verification_complete_web_v1(
    pool: &PgPool,
    user: u64,
    scope: &str,
    presented: &WebChallenge,
) -> Result<(), VerificationError> {
    let user = user_id(user)?;
    let mut tx = pool.begin().await?;
    let row = sqlx::query(
        "SELECT nonce, state, EXTRACT(EPOCH FROM created_at)::BIGINT AS issued, \
                EXTRACT(EPOCH FROM clock_timestamp())::BIGINT AS now \
           FROM verification_challenges WHERE id = $1 AND discord_user_id = $2 \
            AND scope = $3 AND tier = 'WEB' FOR UPDATE",
    )
    .bind(presented.challenge_id)
    .bind(user)
    .bind(scope)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(VerificationError::Binding)?;
    let bind = |nonce: String, issued: i64| ChallengeBinding {
        user_id: u64::try_from(user).unwrap_or(0),
        challenge_id: presented.challenge_id.to_string(),
        operation_scope: scope.to_owned(),
        nonce,
        issued_at_unix_secs: issued,
    };
    let issued = bind(row.try_get("nonce")?, row.try_get("issued")?);
    let shown = bind(presented.nonce.clone(), presented.issued_at_unix_secs);
    let used = row.try_get::<String, _>("state")? != "PENDING";
    verify_challenge(&issued, &shown, used, row.try_get("now")?, TTL_SECS).map_err(|error| {
        match error {
            ChallengeError::BindingMismatch => VerificationError::Binding,
            ChallengeError::AlreadyUsed => VerificationError::Used,
            ChallengeError::Expired => VerificationError::Expired,
        }
    })?;
    sqlx::query("UPDATE verification_challenges SET state = 'PASSED' WHERE id = $1")
        .bind(presented.challenge_id)
        .execute(&mut *tx)
        .await?;
    grant(&mut tx, user, scope).await?;
    tx.commit().await?;
    Ok(())
}
