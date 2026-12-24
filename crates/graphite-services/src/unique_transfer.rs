//! Moving one piece of equipment or one Enchant Book between players (Spec §56, §57).
//!
//! The item keeps its row, so its roll, level, enchants and history travel with it. Escrow only
//! changes its location, and no service touches an item in escrow, so a description taken on entry
//! stays true until the item leaves. Equipment lives in the Tool Locker, books in the Item Bag; a
//! book that finds the bag full waits with the pending deliveries.

use graphite_core::CanonicalEnchant;
use graphite_items::{UniqueItemBagDeliveryMutationError, place_unique_item_in_bag};
use serde_json::Value;
use sqlx::{Postgres, Transaction};
use thiserror::Error;
use uuid::Uuid;

use crate::{
    EnchantAppraisalError, OrdinaryEquipmentEnhancedResolverError, canonical_book_appraisal,
    enchant_catalog_policy, lock_owned_ordinary_equipment_enhanced_appraisal,
};

#[derive(Debug, Error)]
pub enum UniqueTransferError {
    #[error("that item is not in your Tool Locker or Item Bag")]
    NotInLocker,
    #[error("that item cannot change hands")]
    NotTransferable,
    #[error("SoulBound equipment cannot change hands; unbind it first")]
    SoulBound,
    #[error("this item is marked Favorite or Protected; clear the mark first")]
    Marked,
    #[error("escrow no longer holds that item")]
    EscrowMismatch,
    #[error(transparent)]
    Appraisal(#[from] OrdinaryEquipmentEnhancedResolverError),
    #[error(transparent)]
    BookAppraisal(#[from] EnchantAppraisalError),
    #[error(transparent)]
    ItemBag(#[from] UniqueItemBagDeliveryMutationError),
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),
}

/// Where a transferred item waits.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Escrow {
    Market,
    Trade,
}

impl Escrow {
    const fn location(self) -> &'static str {
        match self {
            Self::Market => "MARKET_ESCROW",
            Self::Trade => "TRADE_ESCROW",
        }
    }
}

pub(crate) struct TransferableItem {
    pub definition_key: String,
    pub definition_version: i32,
    pub label: String,
    pub appraisal: i64,
}

/// Equipment and Enchant Books are named by their item number; everything else is a stack.
pub(crate) fn parse_item_id(text: &str) -> Option<Uuid> {
    text.trim().trim_matches('`').parse().ok()
}

/// Locks an item of the player's Tool Locker or Item Bag that may change hands, and describes it.
pub(crate) async fn lock_transferable(
    tx: &mut Transaction<'_, Postgres>,
    player_id: Uuid,
    item_id: Uuid,
) -> Result<TransferableItem, UniqueTransferError> {
    #[derive(sqlx::FromRow)]
    struct Row {
        transferable: bool,
        marked: bool,
        soulbound: bool,
        current_durability: Option<i64>,
        max_durability: Option<i64>,
        is_broken: bool,
        data: Value,
        definition_key: String,
        definition_version: i32,
        enchant_key: Option<String>,
        level: Option<i16>,
    }
    let row: Row = sqlx::query_as(
        "SELECT i.is_tradeable AND NOT i.is_starter AND NOT i.is_account_bound AS transferable, \
                i.is_favorite OR i.is_protected AS marked, \
                EXISTS (SELECT 1 FROM item_instance_soulbind_state s \
                         WHERE s.item_instance_id = i.id AND s.is_soulbound) AS soulbound, \
                i.current_durability, i.max_durability, i.is_broken, d.data, \
                i.definition_key, i.definition_version, b.enchant_key, b.level \
           FROM item_instances i \
           JOIN item_definition_versions d ON d.key = i.definition_key AND d.version = i.definition_version \
           LEFT JOIN item_instance_finished_enchant_books b ON b.item_instance_id = i.id \
          WHERE i.id = $1 AND i.owner_player_id = $2 \
            AND i.location = CASE WHEN b.level IS NULL THEN 'TOOL_LOCKER' ELSE 'ITEM_BAG' END \
          FOR UPDATE OF i",
    )
    .bind(item_id)
    .bind(player_id)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(UniqueTransferError::NotInLocker)?;
    let book = row.enchant_key.as_deref().zip(row.level);
    if !row.transferable || (book.is_none() && row.data.get("tier").is_none()) {
        return Err(UniqueTransferError::NotTransferable);
    }
    if row.soulbound {
        return Err(UniqueTransferError::SoulBound);
    }
    if row.marked {
        return Err(UniqueTransferError::Marked);
    }
    if let Some((key, level)) = book {
        let (Some(enchant), Ok(level)) = (
            CanonicalEnchant::from_persisted_key(key),
            u8::try_from(level),
        ) else {
            return Err(UniqueTransferError::NotTransferable);
        };
        let class = enchant_catalog_policy(enchant).appraisal_class;
        return Ok(TransferableItem {
            label: format!("Enchant Book: {key} {level}"),
            appraisal: canonical_book_appraisal(class, level)?.value,
            definition_key: row.definition_key,
            definition_version: row.definition_version,
        });
    }
    let gear = lock_owned_ordinary_equipment_enhanced_appraisal(tx, player_id, item_id).await?;
    let mut label = format!(
        "{} +{}, roll {}%",
        gear.recraft.definition_key,
        gear.recraft.upgrade_level,
        roll_percent(
            gear.recraft.creation_roll.numerator(),
            gear.recraft.creation_roll.denominator()
        )
    );
    for enchant in &gear.embedded_enchants {
        label.push_str(&format!(
            ", {} {}",
            enchant.enchant.persisted_key(),
            enchant.level
        ));
    }
    if let (Some(current), Some(max)) = (row.current_durability, row.max_durability) {
        label.push_str(&format!(", {current}/{max}"));
    }
    if row.is_broken {
        label.push_str(", BROKEN");
    }
    Ok(TransferableItem {
        definition_key: gear.recraft.definition_key,
        definition_version: gear.recraft.definition_version,
        label,
        appraisal: gear.enhanced_canonical_appraisal,
    })
}

/// Tenths of a percent, rounded down so a roll never looks better than it is.
fn roll_percent(numerator: u64, denominator: u64) -> String {
    let tenths = u128::from(numerator) * 1_000 / u128::from(denominator.max(1));
    format!("{}.{}", tenths / 10, tenths % 10)
}

pub(crate) async fn move_to_escrow(
    tx: &mut Transaction<'_, Postgres>,
    player_id: Uuid,
    item_id: Uuid,
    escrow: Escrow,
) -> Result<(), UniqueTransferError> {
    let moved = sqlx::query(
        "UPDATE item_instances SET location = $3 \
          WHERE id = $1 AND owner_player_id = $2 AND location IN ('TOOL_LOCKER', 'ITEM_BAG')",
    )
    .bind(item_id)
    .bind(player_id)
    .bind(escrow.location())
    .execute(&mut **tx)
    .await?;
    if moved.rows_affected() != 1 {
        return Err(UniqueTransferError::NotInLocker);
    }
    Ok(())
}

async fn leave_escrow(
    tx: &mut Transaction<'_, Postgres>,
    operation_id: Uuid,
    item_id: Uuid,
    escrow: Escrow,
    from: Uuid,
    to: Uuid,
) -> Result<(), UniqueTransferError> {
    let place: Option<String> = sqlx::query_scalar(
        "UPDATE item_instances i SET owner_player_id = $4, location = CASE WHEN EXISTS \
                (SELECT 1 FROM item_instance_finished_enchant_books b WHERE b.item_instance_id = i.id) \
                THEN i.location ELSE 'TOOL_LOCKER' END \
          WHERE id = $1 AND owner_player_id = $2 AND location = $3 RETURNING location",
    )
    .bind(item_id)
    .bind(from)
    .bind(escrow.location())
    .bind(to)
    .fetch_optional(&mut **tx)
    .await?;
    let place = place.ok_or(UniqueTransferError::EscrowMismatch)?;
    if place == escrow.location() {
        place_unique_item_in_bag(tx, operation_id, to, item_id, &place).await?;
    }
    Ok(())
}

/// Gives an escrowed item back to its owner.
pub(crate) async fn return_from_escrow(
    tx: &mut Transaction<'_, Postgres>,
    operation_id: Uuid,
    item_id: Uuid,
    escrow: Escrow,
    owner: Uuid,
) -> Result<(), UniqueTransferError> {
    leave_escrow(tx, operation_id, item_id, escrow, owner, owner).await
}

/// Hands an escrowed item over to a new owner.
pub(crate) async fn deliver_from_escrow(
    tx: &mut Transaction<'_, Postgres>,
    operation_id: Uuid,
    item_id: Uuid,
    escrow: Escrow,
    from: Uuid,
    to: Uuid,
) -> Result<(), UniqueTransferError> {
    leave_escrow(tx, operation_id, item_id, escrow, from, to).await?;
    sqlx::query(
        "INSERT INTO asset_events (id, operation_id, player_id, event_kind, payload) \
         VALUES ($1, $2, $3, 'EQUIPMENT_TRANSFERRED', $4)",
    )
    .bind(graphite_core::OperationId::new().as_uuid())
    .bind(operation_id)
    .bind(to)
    .bind(serde_json::json!({"item_instance_id": item_id, "from": from, "to": to}))
    .execute(&mut **tx)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_roll_is_shown_rounded_down() {
        assert_eq!(roll_percent(1, 1), "100.0");
        assert_eq!(roll_percent(999_999, 1_000_000), "99.9");
        assert_eq!(roll_percent(0, 1), "0.0");
    }
}
