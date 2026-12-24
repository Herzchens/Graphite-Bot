//! Moving one piece of equipment between players (Spec §56, §57).
//!
//! The item keeps its row, so its roll, level, enchants and history travel with it. Escrow only
//! changes its location, and no service touches an item outside the Tool Locker and loadout, so a
//! description taken on entry stays true until the item leaves.

use serde_json::Value;
use sqlx::{Postgres, Transaction};
use thiserror::Error;
use uuid::Uuid;

use crate::{
    OrdinaryEquipmentEnhancedResolverError, lock_owned_ordinary_equipment_enhanced_appraisal,
};

#[derive(Debug, Error)]
pub enum UniqueTransferError {
    #[error("that equipment is not in your Tool Locker")]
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

/// Equipment is named by its item number; everything else is a stack.
pub(crate) fn parse_item_id(text: &str) -> Option<Uuid> {
    text.trim().trim_matches('`').parse().ok()
}

/// Locks an item of the player's Tool Locker that may change hands, and describes it.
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
    }
    let row: Row = sqlx::query_as(
        "SELECT i.is_tradeable AND NOT i.is_starter AND NOT i.is_account_bound AS transferable, \
                i.is_favorite OR i.is_protected AS marked, \
                EXISTS (SELECT 1 FROM item_instance_soulbind_state s \
                         WHERE s.item_instance_id = i.id AND s.is_soulbound) AS soulbound, \
                i.current_durability, i.max_durability, i.is_broken, d.data \
           FROM item_instances i \
           JOIN item_definition_versions d ON d.key = i.definition_key AND d.version = i.definition_version \
          WHERE i.id = $1 AND i.owner_player_id = $2 AND i.location = 'TOOL_LOCKER' \
          FOR UPDATE OF i",
    )
    .bind(item_id)
    .bind(player_id)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(UniqueTransferError::NotInLocker)?;
    if !row.transferable || row.data.get("tier").is_none() {
        return Err(UniqueTransferError::NotTransferable);
    }
    if row.soulbound {
        return Err(UniqueTransferError::SoulBound);
    }
    if row.marked {
        return Err(UniqueTransferError::Marked);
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
          WHERE id = $1 AND owner_player_id = $2 AND location = 'TOOL_LOCKER'",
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
    item_id: Uuid,
    escrow: Escrow,
    from: Uuid,
    to: Uuid,
) -> Result<(), UniqueTransferError> {
    let moved = sqlx::query(
        "UPDATE item_instances SET location = 'TOOL_LOCKER', owner_player_id = $4 \
          WHERE id = $1 AND owner_player_id = $2 AND location = $3",
    )
    .bind(item_id)
    .bind(from)
    .bind(escrow.location())
    .bind(to)
    .execute(&mut **tx)
    .await?;
    if moved.rows_affected() != 1 {
        return Err(UniqueTransferError::EscrowMismatch);
    }
    Ok(())
}

/// Puts an escrowed item back into its owner's Tool Locker.
pub(crate) async fn return_from_escrow(
    tx: &mut Transaction<'_, Postgres>,
    item_id: Uuid,
    escrow: Escrow,
    owner: Uuid,
) -> Result<(), UniqueTransferError> {
    leave_escrow(tx, item_id, escrow, owner, owner).await
}

/// Hands an escrowed item over to a new owner's Tool Locker.
pub(crate) async fn deliver_from_escrow(
    tx: &mut Transaction<'_, Postgres>,
    operation_id: Uuid,
    item_id: Uuid,
    escrow: Escrow,
    from: Uuid,
    to: Uuid,
) -> Result<(), UniqueTransferError> {
    leave_escrow(tx, item_id, escrow, from, to).await?;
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
