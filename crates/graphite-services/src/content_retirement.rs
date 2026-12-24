//! Operator content retirement (Spec §93.5): a retired item is never served again; rounds already
//! running with it finish normally and history is untouched.
//!
//! PROPOSED: ids are the pack item ids of Trivia and Guessr, `hangman:<secret with _ for spaces>`,
//! `wordle:<word>`, and `truth:<hash>` for a reported Two Truths statement, which is then refused.
//! Generated content (math, typing prompts, bomb fragments) has no items to retire.

use std::collections::HashSet;
use std::sync::{LazyLock, PoisonError, RwLock};

use graphite_content::hangman::hangman_secrets;
use graphite_content::packs::{guessr_items, normalize_answer, trivia_items};
use graphite_content::words::{common_english_words, wordle_solutions};
use sqlx::PgPool;
use thiserror::Error;

const FOUND_LIMIT: usize = 10;

static RETIRED: LazyLock<RwLock<HashSet<String>>> = LazyLock::new(RwLock::default);

#[derive(Debug, Error)]
pub enum RetireError {
    #[error("there is no content with that id")]
    UnknownContent,
    #[error("that content is already retired")]
    AlreadyRetired,
    #[error("that content is not retired")]
    NotRetired,
    #[error("give a reason of at most 300 characters")]
    BadReason,
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

pub(crate) fn retired(id: &str) -> bool {
    RETIRED
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .contains(id)
}

/// `retired("<kind>:<name>")` without building the id while nothing is retired.
pub(crate) fn retired_named(kind: &str, name: &str) -> bool {
    let set = RETIRED.read().unwrap_or_else(PoisonError::into_inner);
    !set.is_empty() && set.contains(&format!("{kind}:{}", name.replace(' ', "_")))
}

pub(crate) fn statement_id(statement: &str) -> String {
    let hash = blake3::hash(normalize_answer(statement).as_bytes());
    format!("truth:{}", &hash.to_hex()[..32])
}

fn known(id: &str) -> bool {
    if let Some(secret) = id.strip_prefix("hangman:") {
        let secret = secret.replace('_', " ");
        return hangman_secrets().iter().any(|item| item.text == secret)
            || common_english_words().contains(&secret.as_str());
    }
    if let Some(word) = id.strip_prefix("wordle:") {
        return wordle_solutions().contains(&word);
    }
    trivia_items()
        .iter()
        .chain(guessr_items())
        .any(|item| item.id == id)
}

/// Fills the in-memory set; call once at startup.
pub async fn content_retirement_load_v1(pool: &PgPool) -> Result<(), RetireError> {
    let ids: Vec<String> = sqlx::query_scalar("SELECT content_id FROM retired_content")
        .fetch_all(pool)
        .await?;
    RETIRED
        .write()
        .unwrap_or_else(PoisonError::into_inner)
        .extend(ids);
    Ok(())
}

async fn store(pool: &PgPool, operator: u64, id: &str, reason: &str) -> Result<(), RetireError> {
    let reason = reason.trim();
    if reason.is_empty() || reason.chars().count() > 300 {
        return Err(RetireError::BadReason);
    }
    let added = sqlx::query(
        "INSERT INTO retired_content (content_id, reason, retired_by) VALUES ($1, $2, $3) \
         ON CONFLICT DO NOTHING",
    )
    .bind(id)
    .bind(reason)
    .bind(i64::try_from(operator).unwrap_or(0))
    .execute(pool)
    .await?;
    RETIRED
        .write()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(id.to_owned());
    if added.rows_affected() == 0 {
        return Err(RetireError::AlreadyRetired);
    }
    Ok(())
}

pub async fn content_retire_v1(
    pool: &PgPool,
    operator: u64,
    id: &str,
    reason: &str,
) -> Result<(), RetireError> {
    if !known(id) {
        return Err(RetireError::UnknownContent);
    }
    store(pool, operator, id, reason).await
}

/// Retires every statement a report holds as evidence; returns how many are newly retired.
pub async fn content_retire_statements_v1(
    pool: &PgPool,
    operator: u64,
    statements: &[String],
    reason: &str,
) -> Result<usize, RetireError> {
    let mut added = 0;
    for statement in statements {
        match store(pool, operator, &statement_id(statement), reason).await {
            Ok(()) => added += 1,
            Err(RetireError::AlreadyRetired) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(added)
}

pub async fn content_restore_v1(pool: &PgPool, id: &str) -> Result<(), RetireError> {
    let removed = sqlx::query("DELETE FROM retired_content WHERE content_id = $1")
        .bind(id)
        .execute(pool)
        .await?;
    RETIRED
        .write()
        .unwrap_or_else(PoisonError::into_inner)
        .remove(id);
    if removed.rows_affected() == 0 {
        return Err(RetireError::NotRetired);
    }
    Ok(())
}

/// Pack items whose prompt or answer contains `text`, as `(id, prompt, answer)`.
#[must_use]
pub fn content_find_v1(text: &str) -> Vec<(&'static str, &'static str, &'static str)> {
    let wanted = normalize_answer(text);
    if wanted.is_empty() {
        return Vec::new();
    }
    trivia_items()
        .iter()
        .chain(guessr_items())
        .filter(|item| {
            normalize_answer(&item.prompt).contains(&wanted)
                || normalize_answer(&item.answer).contains(&wanted)
        })
        .take(FOUND_LIMIT)
        .map(|item| (item.id.as_str(), item.prompt.as_str(), item.answer.as_str()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{known, statement_id};

    #[test]
    fn ids_name_real_content_and_statements_ignore_case_and_spacing() {
        assert!(known("cap-en-Q43") && known("flag-en-Q43"));
        assert!(!known("cap-en-Q0") && !known("hangman:zzzz_qqqq") && !known("wordle:zzzzz"));
        assert_eq!(statement_id("I  can Fly"), statement_id("i can fly"));
    }
}
