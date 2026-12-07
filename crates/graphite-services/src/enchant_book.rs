//! Live `/enchant` for Fishing Rods: applying a finished book is guaranteed (Spec equipment rules)
//! and consumes the book.
//!
//! Only ordinary non-Gold Rods are accepted, because Mining does not yet compose enchants and an
//! enchanted Pickaxe, Sword or armor piece would be refused there. SoulBound targets are refused
//! until the appraisal top-up charge is composed.

use blake3::Hasher;
use graphite_core::OperationId;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{Postgres, Transaction};
use thiserror::Error;
use uuid::Uuid;

use crate::request_operation::{
    RequestOperationError, RequestResolution, finalize_request_operation, lock_request_operation,
};
use crate::{
    CanonicalEnchant, OrdinaryEnchantApplyStateWriterError,
    write_standard_finished_book_application_to_owned_ordinary_equipment,
};

#[derive(Debug, Error)]
pub enum EnchantBookError {
    #[error("that Enchant Book is not in your Item Bag, or it is favorite/protected")]
    BookUnavailable,
    #[error("only your ordinary, non-Gold, unbound Fishing Rods can be enchanted for now")]
    TargetUnsupported,
    #[error("Discord snowflake is outside the signed database range")]
    SnowflakeOutOfRange,
    #[error(transparent)]
    Operation(#[from] RequestOperationError),
    #[error(transparent)]
    Apply(#[from] OrdinaryEnchantApplyStateWriterError),
    #[error("serialization failed: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("database error: {0}")]
    Database(Box<sqlx::Error>),
}

impl From<sqlx::Error> for EnchantBookError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(Box::new(error))
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct EnchantBookReceiptV1 {
    pub operation_id: Uuid,
    pub player_id: Uuid,
    pub book_id: Uuid,
    pub item_id: Uuid,
    pub enchant_key: String,
    pub level: u8,
}

pub async fn commit_enchant_book_request_v1(
    mut tx: Transaction<'_, Postgres>,
    discord_user_id: u64,
    external_request_key: &str,
    book_id: Uuid,
    item_id: Uuid,
) -> Result<EnchantBookReceiptV1, EnchantBookError> {
    let actor =
        i64::try_from(discord_user_id).map_err(|_| EnchantBookError::SnowflakeOutOfRange)?;
    let mut hasher = Hasher::new();
    hasher.update(b"graphite:enchant:v1");
    hasher.update(book_id.as_bytes());
    hasher.update(item_id.as_bytes());
    let (operation_id, player_id) = match lock_request_operation::<EnchantBookReceiptV1>(
        &mut tx,
        actor,
        external_request_key,
        "ENCHANT_APPLY",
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
    // Player first (as equip does), so concurrent applications and equips serialize.
    sqlx::query("SELECT 1 FROM players WHERE id = $1 FOR NO KEY UPDATE")
        .bind(player_id)
        .execute(&mut *tx)
        .await?;
    let supported: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM item_instances i \
           JOIN item_definition_versions d ON d.key = i.definition_key AND d.version = i.definition_version \
           LEFT JOIN item_instance_soulbind_state b ON b.item_instance_id = i.id \
          WHERE i.id = $1 AND i.owner_player_id = $2 AND i.location IN ('TOOL_LOCKER', 'EQUIPPED') \
            AND d.category = 'FISHING_ROD' AND d.is_ordinary_equipment AND d.data->>'tier' <> 'GOLD' \
            AND NOT COALESCE(b.is_soulbound, FALSE))",
    )
    .bind(item_id)
    .bind(player_id)
    .fetch_one(&mut *tx)
    .await?;
    if !supported {
        return Err(EnchantBookError::TargetUnsupported);
    }
    let book: Option<(String, i16)> = sqlx::query_as(
        "SELECT k.enchant_key, k.level FROM item_instances i \
           JOIN item_instance_finished_enchant_books k ON k.item_instance_id = i.id \
          WHERE i.id = $1 AND i.owner_player_id = $2 AND i.location = 'ITEM_BAG' \
            AND NOT i.is_favorite AND NOT i.is_protected FOR UPDATE OF i",
    )
    .bind(book_id)
    .bind(player_id)
    .fetch_optional(&mut *tx)
    .await?;
    let (enchant_key, stored_level) = book.ok_or(EnchantBookError::BookUnavailable)?;
    let enchant = CanonicalEnchant::from_persisted_key(&enchant_key)
        .ok_or(EnchantBookError::BookUnavailable)?;
    let level = u8::try_from(stored_level).map_err(|_| EnchantBookError::BookUnavailable)?;
    write_standard_finished_book_application_to_owned_ordinary_equipment(
        &mut tx, player_id, item_id, enchant, level,
    )
    .await?;
    sqlx::query("UPDATE item_instances SET location = 'DESTROYED' WHERE id = $1")
        .bind(book_id)
        .execute(&mut *tx)
        .await?;
    let receipt = EnchantBookReceiptV1 {
        operation_id,
        player_id,
        book_id,
        item_id,
        enchant_key,
        level,
    };
    sqlx::query(
        "INSERT INTO asset_events (id, operation_id, player_id, event_kind, payload) \
         VALUES ($1, $2, $3, 'ENCHANT_BOOK_APPLIED', $4)",
    )
    .bind(OperationId::new().as_uuid())
    .bind(operation_id)
    .bind(player_id)
    .bind(json!(&receipt))
    .execute(&mut *tx)
    .await?;
    finalize_request_operation(
        &mut tx,
        operation_id,
        player_id,
        "enchant.applied",
        &serde_json::to_value(&receipt)?,
    )
    .await?;
    tx.commit().await?;
    Ok(receipt)
}
