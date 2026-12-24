//! Discarding with a 24-hour recovery window (owner decision: "24h recovery window; permanent
//! expiry, prevent use as unlimited storage"), plus the Favorite/Protected flags that guard it.

use graphite_items::{
    StackConsumptionMutationError, StackConsumptionMutationRequest, StackDeliveryMutationError,
    StackDeliveryMutationRequest, apply_stack_consumption_mutation, apply_stack_delivery_mutation,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{PgPool, Postgres, Transaction};
use thiserror::Error;
use uuid::Uuid;

use crate::request_operation::{
    RequestOperationError, RequestResolution, finalize_request_operation, lock_request_operation,
};

const DISCARD_KIND: &str = "ITEM_DISCARD";
const RESTORE_KIND: &str = "TRASH_RESTORE";
/// PROPOSED bound that keeps the trash from being storage: the eleventh entry drops the oldest.
pub const TRASH_LIMIT: i64 = 10;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum DiscardTarget {
    Unique(Uuid),
    /// An Item Bag stack by definition key, by its last part, or by catalog name.
    Stack {
        name: String,
        quantity: i64,
    },
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct DiscardReceiptV1 {
    pub operation_id: Uuid,
    pub player_id: Uuid,
    pub definition_key: String,
    pub quantity: i64,
    /// Number to restore it with.
    pub entry_no: i64,
    /// Entries that were removed for good to make room.
    pub dropped: i64,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RestoreReceiptV1 {
    pub operation_id: Uuid,
    pub player_id: Uuid,
    pub definition_key: String,
    pub quantity: i64,
    /// The Item Bag was full, so the stack waits as a pending delivery.
    pub pending: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, sqlx::FromRow)]
pub struct TrashEntry {
    pub entry_no: i64,
    pub definition_key: String,
    pub quantity: i64,
    pub expires_at_unix: i64,
}

#[derive(Debug, Error)]
pub enum TrashError {
    #[error("you do not have that item in your Item Bag, Catch Bag or Tool Locker")]
    NotFound,
    #[error("that name matches several of your items: {0}")]
    Ambiguous(String),
    #[error("the quantity must be between 1 and what you own ({0})")]
    Quantity(i64),
    #[error("this item cannot be discarded")]
    NotDiscardable,
    #[error("this item is marked Favorite or Protected; clear the mark first")]
    Marked,
    #[error("there is nothing to restore under that number; it may have expired")]
    NothingToRestore,
    #[error("Discord snowflake is outside the signed database range")]
    SnowflakeOutOfRange,
    #[error(transparent)]
    Operation(#[from] RequestOperationError),
    #[error(transparent)]
    Consume(#[from] StackConsumptionMutationError),
    #[error(transparent)]
    Deliver(#[from] StackDeliveryMutationError),
    #[error("serialization failed: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),
}

fn snowflake(id: u64) -> Result<i64, TrashError> {
    i64::try_from(id).map_err(|_| TrashError::SnowflakeOutOfRange)
}

/// Item names are typed by hand, so case, spaces, dots and underscores do not matter.
fn normalized(name: &str) -> String {
    name.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

pub async fn commit_discard_request_v1(
    mut tx: Transaction<'_, Postgres>,
    discord_user_id: u64,
    external_request_key: &str,
    target: &DiscardTarget,
) -> Result<DiscardReceiptV1, TrashError> {
    let mut hasher = blake3::Hasher::new_derive_key("graphite.operation.discard.v1");
    hasher.update(&serde_json::to_vec(target)?);
    let (operation_id, player_id) = match lock_request_operation::<DiscardReceiptV1>(
        &mut tx,
        snowflake(discord_user_id)?,
        external_request_key,
        DISCARD_KIND,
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
    sqlx::query("SELECT 1 FROM players WHERE id = $1 FOR NO KEY UPDATE")
        .bind(player_id)
        .execute(&mut *tx)
        .await?;
    let (definition_key, definition_version, quantity, item_id) = match target {
        DiscardTarget::Unique(item_id) => {
            let (key, version) = trash_unique(&mut tx, player_id, *item_id).await?;
            (key, version, 1, Some(*item_id))
        }
        DiscardTarget::Stack { name, quantity } => {
            let (key, version, owned) = find_stack(&mut tx, player_id, name).await?;
            if !(1..=owned).contains(quantity) {
                return Err(TrashError::Quantity(owned));
            }
            apply_stack_consumption_mutation(
                &mut tx,
                &StackConsumptionMutationRequest {
                    operation_id,
                    player_id,
                    mutation_key: "discard".to_owned(),
                    definition_key: key.clone(),
                    definition_version: version,
                    quantity: *quantity,
                    source: DISCARD_KIND.to_owned(),
                    provenance: json!({"trash": true}),
                },
            )
            .await?;
            (key, version, *quantity, None)
        }
    };
    let entry_no: i64 = sqlx::query_scalar(
        "INSERT INTO trash_entries (player_id, discard_operation_id, item_instance_id, \
             definition_key, definition_version, quantity) \
         VALUES ($1, $2, $3, $4, $5, $6) RETURNING entry_no",
    )
    .bind(player_id)
    .bind(operation_id)
    .bind(item_id)
    .bind(&definition_key)
    .bind(definition_version)
    .bind(quantity)
    .fetch_one(&mut *tx)
    .await?;
    let dropped: Vec<Option<Uuid>> = sqlx::query_scalar(
        "UPDATE trash_entries SET state = 'EXPIRED' WHERE entry_no IN ( \
             SELECT entry_no FROM trash_entries WHERE player_id = $1 AND state = 'TRASHED' \
              ORDER BY entry_no DESC OFFSET $2) RETURNING item_instance_id",
    )
    .bind(player_id)
    .bind(TRASH_LIMIT)
    .fetch_all(&mut *tx)
    .await?;
    destroy(&mut tx, &dropped).await?;
    let receipt = DiscardReceiptV1 {
        operation_id,
        player_id,
        definition_key,
        quantity,
        entry_no,
        dropped: i64::try_from(dropped.len()).unwrap_or(i64::MAX),
    };
    finalize_request_operation(
        &mut tx,
        operation_id,
        player_id,
        "item.discarded",
        &serde_json::to_value(&receipt)?,
    )
    .await?;
    tx.commit().await?;
    Ok(receipt)
}

async fn trash_unique(
    tx: &mut Transaction<'_, Postgres>,
    player_id: Uuid,
    item_id: Uuid,
) -> Result<(String, i32), TrashError> {
    let row: Option<(String, i32, bool, bool)> = sqlx::query_as(
        "SELECT definition_key, definition_version, \
                is_discardable AND NOT is_starter AND NOT is_account_bound, \
                is_favorite OR is_protected \
           FROM item_instances \
          WHERE id = $1 AND owner_player_id = $2 AND location = 'TOOL_LOCKER' FOR UPDATE",
    )
    .bind(item_id)
    .bind(player_id)
    .fetch_optional(&mut **tx)
    .await?;
    let (key, version, discardable, marked) = row.ok_or(TrashError::NotFound)?;
    if !discardable {
        return Err(TrashError::NotDiscardable);
    }
    if marked {
        return Err(TrashError::Marked);
    }
    sqlx::query("UPDATE item_instances SET location = 'TRASH_RECOVERY' WHERE id = $1")
        .bind(item_id)
        .execute(&mut **tx)
        .await?;
    Ok((key, version))
}

async fn find_stack(
    tx: &mut Transaction<'_, Postgres>,
    player_id: Uuid,
    name: &str,
) -> Result<(String, i32, i64), TrashError> {
    let wanted = normalized(name);
    let stacks: Vec<(String, i32, i64, Option<String>)> = sqlx::query_as(
        "SELECT s.definition_key, s.definition_version, s.quantity, c.display_name \
           FROM item_stacks s \
           LEFT JOIN (active_content_registry a JOIN content_catalog_entries c \
                        ON c.policy_version = a.version) \
             ON c.content_key = s.definition_key \
          WHERE s.player_id = $1 AND s.location = 'ITEM_BAG' \
          ORDER BY s.definition_key, s.definition_version",
    )
    .bind(player_id)
    .fetch_all(&mut **tx)
    .await?;
    let mut found: Vec<_> = stacks
        .into_iter()
        .filter(|(key, _, _, display)| {
            normalized(key) == wanted
                || key.rsplit('.').next().map(normalized).as_ref() == Some(&wanted)
                || display.as_deref().map(normalized).as_ref() == Some(&wanted)
                || crate::item_name(key).as_deref().map(normalized).as_ref() == Some(&wanted)
        })
        .collect();
    match found.len() {
        0 => Err(TrashError::NotFound),
        1 => {
            let (key, version, owned, _) = found.remove(0);
            Ok((key, version, owned))
        }
        _ => Err(TrashError::Ambiguous(
            found
                .iter()
                .map(|(key, ..)| key.as_str())
                .collect::<Vec<_>>()
                .join(", "),
        )),
    }
}

async fn destroy(
    tx: &mut Transaction<'_, Postgres>,
    items: &[Option<Uuid>],
) -> Result<(), sqlx::Error> {
    let items: Vec<Uuid> = items.iter().flatten().copied().collect();
    sqlx::query(
        "UPDATE item_instances SET location = 'DESTROYED' \
          WHERE id = ANY($1) AND location = 'TRASH_RECOVERY'",
    )
    .bind(items)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub async fn commit_trash_restore_request_v1(
    mut tx: Transaction<'_, Postgres>,
    discord_user_id: u64,
    external_request_key: &str,
    entry_no: i64,
) -> Result<RestoreReceiptV1, TrashError> {
    let mut hasher = blake3::Hasher::new_derive_key("graphite.operation.trash-restore.v1");
    hasher.update(&entry_no.to_le_bytes());
    let (operation_id, player_id) = match lock_request_operation::<RestoreReceiptV1>(
        &mut tx,
        snowflake(discord_user_id)?,
        external_request_key,
        RESTORE_KIND,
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
    sqlx::query("SELECT 1 FROM players WHERE id = $1 FOR NO KEY UPDATE")
        .bind(player_id)
        .execute(&mut *tx)
        .await?;
    let entry: Option<(Option<Uuid>, String, i32, i64)> = sqlx::query_as(
        "UPDATE trash_entries SET state = 'RESTORED', restore_operation_id = $3 \
          WHERE entry_no = $1 AND player_id = $2 AND state = 'TRASHED' \
            AND expires_at > clock_timestamp() \
          RETURNING item_instance_id, definition_key, definition_version, quantity",
    )
    .bind(entry_no)
    .bind(player_id)
    .bind(operation_id)
    .fetch_optional(&mut *tx)
    .await?;
    let (item_id, definition_key, definition_version, quantity) =
        entry.ok_or(TrashError::NothingToRestore)?;
    let pending = if let Some(item_id) = item_id {
        let restored = sqlx::query(
            "UPDATE item_instances SET location = 'TOOL_LOCKER' \
              WHERE id = $1 AND owner_player_id = $2 AND location = 'TRASH_RECOVERY'",
        )
        .bind(item_id)
        .bind(player_id)
        .execute(&mut *tx)
        .await?;
        if restored.rows_affected() != 1 {
            return Err(TrashError::NothingToRestore);
        }
        false
    } else {
        apply_stack_delivery_mutation(
            &mut tx,
            &StackDeliveryMutationRequest {
                operation_id,
                player_id,
                mutation_key: "restore".to_owned(),
                definition_key: definition_key.clone(),
                definition_version,
                quantity,
                source: RESTORE_KIND.to_owned(),
                provenance: json!({"entry_no": entry_no}),
            },
        )
        .await?
        .pending
    };
    let receipt = RestoreReceiptV1 {
        operation_id,
        player_id,
        definition_key,
        quantity,
        pending,
    };
    finalize_request_operation(
        &mut tx,
        operation_id,
        player_id,
        "item.restored",
        &serde_json::to_value(&receipt)?,
    )
    .await?;
    tx.commit().await?;
    Ok(receipt)
}

/// What can still be restored, newest first.
pub async fn trash_entries_v1(
    pool: &PgPool,
    discord_user_id: u64,
) -> Result<Vec<TrashEntry>, TrashError> {
    Ok(sqlx::query_as(
        "SELECT t.entry_no, t.definition_key, t.quantity, \
                EXTRACT(EPOCH FROM t.expires_at)::BIGINT AS expires_at_unix \
           FROM trash_entries t JOIN players p ON p.id = t.player_id \
          WHERE p.discord_user_id = $1 AND t.state = 'TRASHED' \
            AND t.expires_at > clock_timestamp() \
          ORDER BY t.entry_no DESC",
    )
    .bind(snowflake(discord_user_id)?)
    .fetch_all(pool)
    .await?)
}

/// Removes expired trash for good. Returns how many entries expired.
pub async fn expire_trash_v1(pool: &PgPool) -> Result<u64, TrashError> {
    let mut tx = pool.begin().await?;
    let expired: Vec<Option<Uuid>> = sqlx::query_scalar(
        "UPDATE trash_entries SET state = 'EXPIRED' WHERE entry_no IN ( \
             SELECT entry_no FROM trash_entries \
              WHERE state = 'TRASHED' AND expires_at <= clock_timestamp() \
              ORDER BY expires_at LIMIT 500 FOR UPDATE SKIP LOCKED) \
         RETURNING item_instance_id",
    )
    .fetch_all(&mut *tx)
    .await?;
    destroy(&mut tx, &expired).await?;
    tx.commit().await?;
    Ok(expired.len() as u64)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ItemMark {
    Favorite,
    Protected,
}

/// Sets or clears one mark on an item the player owns. Marked items cannot be discarded, sold with
/// the catch, consumed by an Anvil or unbound.
pub async fn set_item_mark_v1(
    pool: &PgPool,
    discord_user_id: u64,
    item_id: Uuid,
    mark: ItemMark,
    on: bool,
) -> Result<(), TrashError> {
    let update = match mark {
        ItemMark::Favorite => {
            "UPDATE item_instances i SET is_favorite = $3 FROM players p \
              WHERE i.id = $1 AND p.id = i.owner_player_id AND p.discord_user_id = $2 \
                AND i.location IN ('EQUIPPED', 'TOOL_LOCKER', 'ITEM_BAG', 'CATCH_BAG')"
        }
        ItemMark::Protected => {
            "UPDATE item_instances i SET is_protected = $3 FROM players p \
              WHERE i.id = $1 AND p.id = i.owner_player_id AND p.discord_user_id = $2 \
                AND i.location IN ('EQUIPPED', 'TOOL_LOCKER', 'ITEM_BAG', 'CATCH_BAG')"
        }
    };
    let changed = sqlx::query(update)
        .bind(item_id)
        .bind(snowflake(discord_user_id)?)
        .bind(on)
        .execute(pool)
        .await?;
    if changed.rows_affected() == 1 {
        Ok(())
    } else {
        Err(TrashError::NotFound)
    }
}
