//! Live `/enchant` for Fishing Rods, armor, Swords and Pickaxes: applying a finished book is guaranteed (Spec equipment rules)
//! and consumes the book.
//!
//! Only ordinary non-Gold gear is accepted. Armor and tools take only the enchants Mining composes
//! (anything else would be refused there). A SoulBound item pays the 60% appraisal top-up, which the
//! player must confirm.

use blake3::Hasher;
use graphite_core::OperationId;
use graphite_economy::{
    WalletSpendError, WalletSpendRequest, apply_wallet_spend, lock_new_wallet_spend_context,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{Postgres, Transaction};
use thiserror::Error;
use uuid::Uuid;

use crate::request_operation::{
    RequestOperationError, RequestResolution, finalize_request_operation, lock_request_operation,
};
use crate::soulbind_state::{raise_soulbind_paid_appraisal, soulbind_paid_appraisal};
use crate::{
    CanonicalEnchant, OrdinaryEnchantApplyStateWriterError, OrdinaryEquipmentEnhancedResolverError,
    SoulBindPolicyError, lock_owned_ordinary_equipment_enhanced_appraisal, preview_soulbind_top_up,
    write_standard_finished_book_application_to_owned_ordinary_equipment,
};

#[derive(Debug, Error)]
pub enum EnchantBookError {
    #[error("that Enchant Book is not in your Item Bag, or it is favorite/protected")]
    BookUnavailable,
    #[error("only gear you own, other than Gold gear, can be enchanted")]
    TargetUnsupported,
    #[error("a {0} book does not work on that kind of gear")]
    WrongGear(String),
    #[error("this SoulBound item owes a {money} Money top-up; add `{money}` to confirm")]
    TopUpRequired { money: i64 },
    #[error(transparent)]
    Appraisal(#[from] OrdinaryEquipmentEnhancedResolverError),
    #[error(transparent)]
    SoulBind(#[from] SoulBindPolicyError),
    #[error(transparent)]
    Wallet(#[from] WalletSpendError),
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

/// Whether the live activities use this enchant on gear of `category`. Anything else would make the
/// gear unusable, so it is neither applied nor sold.
pub(crate) fn enchant_is_composed(category: &str, enchant: CanonicalEnchant) -> bool {
    use CanonicalEnchant as E;
    // The special family serves upgrades, repairs and stat rerolls on any gear.
    if matches!(
        enchant,
        E::Stabilize
            | E::Sparkling
            | E::Empowering
            | E::Grinding
            | E::Mosaic
            | E::Carving
            | E::Master
    ) {
        return matches!(category, "ARMOR" | "SWORD" | "PICKAXE" | "FISHING_ROD");
    }
    match category {
        "ARMOR" => matches!(
            enchant,
            E::Protection
                | E::Unbreaking
                | E::Thorn
                | E::Mending
                | E::NineLife
                | E::Cat
                | E::Dog
                | E::Dodge
                | E::Guardian
                | E::ShadowWalker
                | E::NightWalker
                | E::DayWalker
                | E::Angel
                | E::Evil
                | E::Reinforce
                | E::Phoenix
                | E::SoulGrind
        ),
        "SWORD" => matches!(
            enchant,
            E::Sharpness
                | E::Smite
                | E::BaneOfArthropods
                | E::SweepingEdge
                | E::FireAspect
                | E::Unbreaking
                | E::Mending
                | E::Looting
                | E::Knockback
                | E::Devour
                | E::Execution
                | E::Bleeding
                | E::BloodFrenzy
                | E::ArmorPiercing
                | E::Piercing
                | E::Freezing
                | E::Annihilation
        ),
        "PICKAXE" => matches!(
            enchant,
            E::Efficiency
                | E::Fortune
                | E::PickaxeTreasure
                | E::Smelt
                | E::Trench
                | E::Nuke
                | E::Unbreaking
                | E::Mending
        ),
        "FISHING_ROD" => matches!(
            enchant,
            E::Strengthen
                | E::SharpHook
                | E::Multicatch
                | E::MultiTreasure
                | E::BaitRack
                | E::FishingRodTreasure
                | E::LuckOfTheSea
                | E::Luck
                | E::Mending
                | E::Unbreaking
                | E::Lure
        ),
        _ => false,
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
    confirmed_top_up: i64,
) -> Result<EnchantBookReceiptV1, EnchantBookError> {
    let actor =
        i64::try_from(discord_user_id).map_err(|_| EnchantBookError::SnowflakeOutOfRange)?;
    let mut hasher = Hasher::new();
    hasher.update(b"graphite:enchant:v1");
    hasher.update(book_id.as_bytes());
    hasher.update(item_id.as_bytes());
    hasher.update(&confirmed_top_up.to_le_bytes());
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
    // Lock order: operation -> balance -> player/items.
    lock_new_wallet_spend_context(&mut tx, operation_id, player_id).await?;
    // Player first (as equip does), so concurrent applications and equips serialize.
    sqlx::query("SELECT 1 FROM players WHERE id = $1 FOR NO KEY UPDATE")
        .bind(player_id)
        .execute(&mut *tx)
        .await?;
    let supported: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM item_instances i \
           JOIN item_definition_versions d ON d.key = i.definition_key AND d.version = i.definition_version \
          WHERE i.id = $1 AND i.owner_player_id = $2 AND i.location IN ('TOOL_LOCKER', 'EQUIPPED') \
            AND d.category IN ('FISHING_ROD', 'ARMOR', 'SWORD', 'PICKAXE') AND d.is_ordinary_equipment \
            AND d.data->>'tier' <> 'GOLD')",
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
    // Armor and tools accept only the enchants Mining composes; anything else would strand them.
    let category: String = sqlx::query_scalar(
        "SELECT d.category FROM item_instances i JOIN item_definition_versions d \
           ON d.key = i.definition_key AND d.version = i.definition_version WHERE i.id = $1",
    )
    .bind(item_id)
    .fetch_one(&mut *tx)
    .await?;
    if !enchant_is_composed(&category, enchant) {
        return Err(EnchantBookError::WrongGear(crate::spaced(enchant)));
    }
    let level = u8::try_from(stored_level).map_err(|_| EnchantBookError::BookUnavailable)?;
    let before = lock_owned_ordinary_equipment_enhanced_appraisal(&mut tx, player_id, item_id)
        .await?
        .enhanced_canonical_appraisal;
    let paid = soulbind_paid_appraisal(&mut tx, item_id, before).await?;
    write_standard_finished_book_application_to_owned_ordinary_equipment(
        &mut tx, player_id, item_id, enchant, level,
    )
    .await?;
    if let Some(paid) = paid {
        let after = lock_owned_ordinary_equipment_enhanced_appraisal(&mut tx, player_id, item_id)
            .await?
            .enhanced_canonical_appraisal;
        let top_up = preview_soulbind_top_up(paid, after)?.money_charge;
        if top_up != confirmed_top_up {
            // Returning drops the transaction, so the application above is rolled back.
            return Err(EnchantBookError::TopUpRequired { money: top_up });
        }
        raise_soulbind_paid_appraisal(&mut tx, item_id, after).await?;
        if top_up > 0 {
            apply_wallet_spend(
                &mut tx,
                &WalletSpendRequest {
                    operation_id,
                    player_id,
                    amount: top_up,
                    source: "SOULBIND_TOP_UP".to_owned(),
                    provenance: json!({"item_id": item_id}),
                },
            )
            .await?;
        }
    }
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
