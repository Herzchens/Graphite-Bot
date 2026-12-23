//! Shared request-keyed operation locking for single-transaction commands.
//!
//! Resolves `external_request_key` to a PENDING operation (creating it for the actor's player) or
//! to the stored committed receipt, after validating actor, kind, policy version and the
//! domain-separated request hash. Receipts must carry `operation_id` and `player_id` fields.

use graphite_core::{OperationId, RootSeed};
use serde::de::DeserializeOwned;
use sqlx::{Postgres, Row, Transaction};
use thiserror::Error;
use uuid::Uuid;

#[derive(Debug, Error)]
pub enum RequestOperationError {
    #[error("your account does not exist")]
    PlayerNotFound,
    #[error("external request key was reused with different provenance")]
    IdempotencyConflict,
    #[error("stored operation is not a valid committed receipt")]
    StoredIntegrityMismatch,
    #[error("serialization failed: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("database error: {0}")]
    Database(Box<sqlx::Error>),
}

impl From<sqlx::Error> for RequestOperationError {
    fn from(value: sqlx::Error) -> Self {
        Self::Database(Box::new(value))
    }
}

pub(crate) enum RequestResolution<T> {
    Replay(T),
    Pending { operation_id: Uuid, player_id: Uuid },
}

pub(crate) async fn lock_request_operation<T: DeserializeOwned>(
    tx: &mut Transaction<'_, Postgres>,
    actor: i64,
    key: &str,
    kind: &str,
    policy_version: i32,
    request_hash: &[u8; 32],
) -> Result<RequestResolution<T>, RequestOperationError> {
    const SELECT: &str = "SELECT id, actor_discord_user_id, player_id, kind, state, policy_version, \
         request_hash, result FROM operations WHERE external_request_key = $1 FOR UPDATE";
    let mut row = sqlx::query(SELECT)
        .bind(key)
        .fetch_optional(&mut **tx)
        .await?;
    if row.is_none() {
        let player_id: Uuid = sqlx::query_scalar(
            "SELECT id FROM players WHERE discord_user_id = $1 AND status <> 'DELETED'",
        )
        .bind(actor)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(RequestOperationError::PlayerNotFound)?;
        sqlx::query(
            "INSERT INTO operations (id, external_request_key, actor_discord_user_id, player_id, \
             kind, state, policy_version, request_hash, rng_root) \
             VALUES ($1, $2, $3, $4, $5, 'PENDING', $6, $7, $8) ON CONFLICT (external_request_key) DO NOTHING",
        )
        .bind(OperationId::new().as_uuid())
        .bind(key)
        .bind(actor)
        .bind(player_id)
        .bind(kind)
        .bind(policy_version)
        .bind(request_hash.as_slice())
        .bind(RootSeed::generate().as_bytes().as_slice())
        .execute(&mut **tx)
        .await?;
        row = sqlx::query(SELECT)
            .bind(key)
            .fetch_optional(&mut **tx)
            .await?;
    }
    let row = row.ok_or(RequestOperationError::IdempotencyConflict)?;
    let operation_id: Uuid = row.try_get("id")?;
    let stored_player: Option<Uuid> = row.try_get("player_id")?;
    let stored_hash: Vec<u8> = row.try_get("request_hash")?;
    let stored_kind: String = row.try_get("kind")?;
    let stored_policy: i32 = row.try_get("policy_version")?;
    let stored_actor: i64 = row.try_get("actor_discord_user_id")?;
    if stored_actor != actor
        || stored_kind != kind
        || stored_policy != policy_version
        || stored_hash.as_slice() != request_hash.as_slice()
    {
        return Err(RequestOperationError::IdempotencyConflict);
    }
    let player_id = stored_player.ok_or(RequestOperationError::StoredIntegrityMismatch)?;
    let state: String = row.try_get("state")?;
    if state == "COMMITTED" {
        let value: serde_json::Value = row
            .try_get::<Option<serde_json::Value>, _>("result")?
            .ok_or(RequestOperationError::StoredIntegrityMismatch)?;
        let matches = |field: &str, expected: Uuid| {
            value
                .get(field)
                .and_then(serde_json::Value::as_str)
                .and_then(|text| Uuid::parse_str(text).ok())
                == Some(expected)
        };
        if !matches("operation_id", operation_id) || !matches("player_id", player_id) {
            return Err(RequestOperationError::StoredIntegrityMismatch);
        }
        return Ok(RequestResolution::Replay(serde_json::from_value(value)?));
    }
    if state != "PENDING" {
        return Err(RequestOperationError::StoredIntegrityMismatch);
    }
    Ok(RequestResolution::Pending {
        operation_id,
        player_id,
    })
}

/// The operation's random root: unpredictable to players and kept for audits.
pub(crate) async fn operation_seed(
    tx: &mut Transaction<'_, Postgres>,
    operation_id: Uuid,
) -> Result<[u8; 32], RequestOperationError> {
    let root: Vec<u8> = sqlx::query_scalar("SELECT rng_root FROM operations WHERE id = $1")
        .bind(operation_id)
        .fetch_one(&mut **tx)
        .await?;
    root.try_into()
        .map_err(|_| RequestOperationError::StoredIntegrityMismatch)
}

/// Marks the operation COMMITTED with its receipt and enqueues the outbox event.
pub(crate) async fn finalize_request_operation(
    tx: &mut Transaction<'_, Postgres>,
    operation_id: Uuid,
    player_id: Uuid,
    topic: &str,
    receipt: &serde_json::Value,
) -> Result<(), RequestOperationError> {
    let updated = sqlx::query(
        "UPDATE operations SET state = 'COMMITTED', result = $1, committed_at = clock_timestamp() \
         WHERE id = $2 AND player_id = $3 AND state = 'PENDING'",
    )
    .bind(receipt)
    .bind(operation_id)
    .bind(player_id)
    .execute(&mut **tx)
    .await?;
    if updated.rows_affected() != 1 {
        return Err(RequestOperationError::StoredIntegrityMismatch);
    }
    sqlx::query(
        "INSERT INTO outbox_events (id, operation_id, topic, payload) VALUES ($1, $2, $3, $4) \
         ON CONFLICT (operation_id, topic) DO NOTHING",
    )
    .bind(OperationId::new().as_uuid())
    .bind(operation_id)
    .bind(topic)
    .bind(receipt)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// A system-owned operation for a settlement that mutates a player other than the requester: the
/// asset and progression primitives require the operation to belong to the player they change.
pub(crate) async fn child_operation(
    tx: &mut Transaction<'_, Postgres>,
    player_id: Uuid,
    kind: &str,
    key: &str,
) -> Result<Uuid, RequestOperationError> {
    let operation_id = OperationId::new().as_uuid();
    sqlx::query(
        "INSERT INTO operations (id, external_request_key, actor_discord_user_id, player_id, kind, \
         state, policy_version, request_hash, rng_root) \
         SELECT $1, $2, discord_user_id, id, $4, 'PENDING', 1, $5, $6 FROM players WHERE id = $3",
    )
    .bind(operation_id)
    .bind(key)
    .bind(player_id)
    .bind(kind)
    .bind(blake3::hash(key.as_bytes()).as_bytes().as_slice())
    .bind(RootSeed::generate().as_bytes().as_slice())
    .execute(&mut **tx)
    .await?;
    Ok(operation_id)
}

pub(crate) async fn close_child_operation(
    tx: &mut Transaction<'_, Postgres>,
    operation_id: Uuid,
    player_id: Uuid,
    topic: &str,
) -> Result<(), RequestOperationError> {
    let receipt = serde_json::json!({"operation_id": operation_id, "player_id": player_id});
    finalize_request_operation(tx, operation_id, player_id, topic, &receipt).await
}
