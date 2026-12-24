//! Caught junk and treasure in the Catch Bag (Spec fishing §21): immutable lots that are lost whole
//! on true death and can be extracted to the Item Bag, never put back.
//!
//! PROPOSED: one unit weighs 250 g, and a lot that no longer fits goes straight to the Item Bag.

use graphite_core::OperationId;
use graphite_items::{
    ItemError, StackDeliveryMutationError, StackDeliveryMutationRequest,
    apply_stack_delivery_mutation, catch_bag_capacity_grams, catch_bag_used_grams,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{Postgres, Transaction};
use thiserror::Error;
use uuid::Uuid;

use crate::request_operation::{
    RequestOperationError, RequestResolution, finalize_request_operation, lock_request_operation,
};

const UNIT_GRAMS: i64 = 250;
const EXTRACT_KIND: &str = "CATCH_EXTRACTION";

/// Stores one lot and returns its id, or `None` when the Catch Bag has no room for it. A retry of the
/// same mutation returns the lot it already made.
pub(crate) async fn store_catch_lot(
    tx: &mut Transaction<'_, Postgres>,
    operation_id: Uuid,
    player_id: Uuid,
    mutation_key: &str,
    definition: (&str, i32),
    quantity: i64,
) -> Result<Option<Uuid>, StackDeliveryMutationError> {
    let level: i64 = sqlx::query_scalar(
        "SELECT catch_bag_level FROM player_storage_profiles WHERE player_id = $1 FOR UPDATE",
    )
    .bind(player_id)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(ItemError::PlayerNotFound)?;
    let stored: Option<(Uuid, String, i64)> = sqlx::query_as(
        "SELECT id, definition_key, quantity FROM catch_lots \
          WHERE operation_id = $1 AND mutation_key = $2 AND player_id = $3",
    )
    .bind(operation_id)
    .bind(mutation_key)
    .bind(player_id)
    .fetch_optional(&mut **tx)
    .await?;
    if let Some((id, key, units)) = stored {
        return if key == definition.0 && units == quantity {
            Ok(Some(id))
        } else {
            Err(StackDeliveryMutationError::MutationConflict)
        };
    }
    let weight = quantity
        .checked_mul(UNIT_GRAMS)
        .ok_or(ItemError::ArithmeticOverflow)?;
    let used = catch_bag_used_grams(tx, player_id).await?;
    if used.saturating_add(weight) > catch_bag_capacity_grams(level)? {
        return Ok(None);
    }
    let id = OperationId::new().as_uuid();
    sqlx::query(
        "INSERT INTO catch_lots (id, player_id, operation_id, mutation_key, definition_key, \
         definition_version, quantity, weight_grams) VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
    )
    .bind(id)
    .bind(player_id)
    .bind(operation_id)
    .bind(mutation_key)
    .bind(definition.0)
    .bind(definition.1)
    .bind(quantity)
    .bind(weight)
    .execute(&mut **tx)
    .await?;
    Ok(Some(id))
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct CatchExtractionReceiptV1 {
    pub operation_id: Uuid,
    pub player_id: Uuid,
    /// `(item, units)` moved to the Item Bag.
    pub moved: Vec<(String, i64)>,
    /// Some of it waits as a pending delivery because the Item Bag is full.
    pub pending: bool,
}

#[derive(Debug, Error)]
pub enum CatchExtractionError {
    #[error("there is no such junk or treasure in your Catch Bag; fish cannot be extracted")]
    NothingToExtract,
    #[error("your account cannot do that right now ({0})")]
    AccountNotActive(String),
    #[error("Discord snowflake is outside the signed database range")]
    SnowflakeOutOfRange,
    #[error(transparent)]
    Operation(#[from] RequestOperationError),
    #[error(transparent)]
    Deliver(#[from] StackDeliveryMutationError),
    #[error("serialization failed: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),
}

/// Moves one lot, or every lot, to the Item Bag.
pub async fn commit_catch_extraction_v1(
    mut tx: Transaction<'_, Postgres>,
    discord_user_id: u64,
    external_request_key: &str,
    lot: Option<Uuid>,
) -> Result<CatchExtractionReceiptV1, CatchExtractionError> {
    let actor =
        i64::try_from(discord_user_id).map_err(|_| CatchExtractionError::SnowflakeOutOfRange)?;
    let mut hasher = blake3::Hasher::new_derive_key("graphite.operation.catch-extraction.v1");
    hasher.update(&serde_json::to_vec(&lot)?);
    let (operation_id, player_id) = match lock_request_operation::<CatchExtractionReceiptV1>(
        &mut tx,
        actor,
        external_request_key,
        EXTRACT_KIND,
        1,
        hasher.finalize().as_bytes(),
    )
    .await?
    {
        RequestResolution::Replay(receipt) => {
            tx.commit().await?;
            return Ok(receipt);
        }
        RequestResolution::Pending {
            operation_id,
            player_id,
        } => (operation_id, player_id),
    };
    let status: String =
        sqlx::query_scalar("SELECT status FROM players WHERE id = $1 FOR NO KEY UPDATE")
            .bind(player_id)
            .fetch_one(&mut *tx)
            .await?;
    if status != "ACTIVE" {
        return Err(CatchExtractionError::AccountNotActive(status));
    }
    let goods: Vec<(String, i32, i64)> = sqlx::query_as(
        "WITH moved AS (UPDATE catch_lots SET location = 'EXTRACTED' \
             WHERE player_id = $1 AND location = 'CATCH_BAG' AND ($2::UUID IS NULL OR id = $2) \
             RETURNING definition_key, definition_version, quantity) \
         SELECT definition_key, definition_version, SUM(quantity)::BIGINT FROM moved \
          GROUP BY 1, 2 ORDER BY 1, 2",
    )
    .bind(player_id)
    .bind(lot)
    .fetch_all(&mut *tx)
    .await?;
    if goods.is_empty() {
        return Err(CatchExtractionError::NothingToExtract);
    }
    let mut receipt = CatchExtractionReceiptV1 {
        operation_id,
        player_id,
        moved: Vec::with_capacity(goods.len()),
        pending: false,
    };
    for (key, version, quantity) in goods {
        let delivery = apply_stack_delivery_mutation(
            &mut tx,
            &StackDeliveryMutationRequest {
                operation_id,
                player_id,
                mutation_key: format!("catch:extract:{key}:{version}"),
                definition_key: key.clone(),
                definition_version: version,
                quantity,
                source: EXTRACT_KIND.to_owned(),
                provenance: json!({"lot": lot}),
            },
        )
        .await?;
        receipt.pending |= delivery.pending;
        receipt.moved.push((key, quantity));
    }
    finalize_request_operation(
        &mut tx,
        operation_id,
        player_id,
        "catch.extracted",
        &serde_json::to_value(&receipt)?,
    )
    .await?;
    tx.commit().await?;
    Ok(receipt)
}
