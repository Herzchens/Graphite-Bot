//! Live SoulBind binding (Spec §18): ordinary Netherite/Graphite equipment, account Rebirth >= 1.
//!
//! One confirmed request consumes the tier package (Rune, Onyx, Platinum, tier component, Money,
//! Activity EXP) plus the 60% protection charge and writes the bound state atomically.

use blake3::Hasher;
use graphite_economy::{
    WalletSpendError, WalletSpendRequest, apply_wallet_spend, lock_new_wallet_spend_context,
};
use graphite_items::{
    StackConsumptionMutationError, StackConsumptionMutationRequest,
    apply_stack_consumption_mutation,
};
use graphite_progression::{
    ActivityXpError, ActivityXpMutationKind, ActivityXpMutationRequest, apply_activity_xp_mutation,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{Postgres, Transaction};
use thiserror::Error;
use uuid::Uuid;

use crate::request_operation::{
    RequestOperationError, RequestResolution, finalize_request_operation, lock_request_operation,
};
use crate::{
    OrdinaryEquipmentSoulBindStateError, OrdinarySoulBindBindPreflightError, SoulBindTierComponent,
    lock_preview_soulbind_bind_for_owned_ordinary_equipment,
    write_resolved_soulbind_bind_to_owned_ordinary_equipment,
};

#[derive(Debug, Error)]
pub enum SoulBindBindError {
    #[error(
        "binding costs {money} Money, {activity_xp} AEXP and {materials}; confirm with {money}"
    )]
    Quote {
        money: i64,
        activity_xp: i64,
        materials: String,
    },
    #[error("that item is not in your Tool Locker")]
    ItemUnavailable,
    #[error("Discord snowflake is outside the signed database range")]
    SnowflakeOutOfRange,
    #[error(transparent)]
    Operation(#[from] RequestOperationError),
    #[error(transparent)]
    Preflight(#[from] OrdinarySoulBindBindPreflightError),
    #[error(transparent)]
    State(#[from] OrdinaryEquipmentSoulBindStateError),
    #[error(transparent)]
    Wallet(#[from] WalletSpendError),
    #[error(transparent)]
    ActivityXp(#[from] ActivityXpError),
    #[error(transparent)]
    Material(#[from] StackConsumptionMutationError),
    #[error("serialization failed: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("database error: {0}")]
    Database(Box<sqlx::Error>),
}

impl From<sqlx::Error> for SoulBindBindError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(Box::new(error))
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SoulBindBindReceiptV1 {
    pub operation_id: Uuid,
    pub player_id: Uuid,
    pub item_id: Uuid,
    pub money_spent: i64,
}

pub async fn commit_soulbind_bind_request_v1(
    mut tx: Transaction<'_, Postgres>,
    discord_user_id: u64,
    external_request_key: &str,
    item_id: Uuid,
    confirmed_money_cost: i64,
) -> Result<SoulBindBindReceiptV1, SoulBindBindError> {
    let actor =
        i64::try_from(discord_user_id).map_err(|_| SoulBindBindError::SnowflakeOutOfRange)?;
    let mut hasher = Hasher::new();
    hasher.update(b"graphite:soulbind-bind:v1");
    hasher.update(item_id.as_bytes());
    hasher.update(&confirmed_money_cost.to_le_bytes());
    let (operation_id, player_id) = match lock_request_operation::<SoulBindBindReceiptV1>(
        &mut tx,
        actor,
        external_request_key,
        "SOULBIND_BIND",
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
    // Lock order: operation -> balance -> progression -> player/items.
    lock_new_wallet_spend_context(&mut tx, operation_id, player_id).await?;
    sqlx::query("SELECT 1 FROM player_progression WHERE player_id = $1 FOR UPDATE")
        .bind(player_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "SELECT 1 FROM item_instances \
          WHERE id = $1 AND owner_player_id = $2 AND location = 'TOOL_LOCKER'",
    )
    .bind(item_id)
    .bind(player_id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(SoulBindBindError::ItemUnavailable)?;
    let preview =
        lock_preview_soulbind_bind_for_owned_ordinary_equipment(&mut tx, player_id, item_id)
            .await?
            .preview;
    let package = preview.package;
    let component = match package.tier_component {
        SoulBindTierComponent::NetheriteBillet => "material.netherite_billet",
        SoulBindTierComponent::GraphiteLayer => "material.graphite_layer",
    };
    let materials = [
        ("rune.soulbind", package.soulbind_rune_quantity),
        ("resource.gem.onyx", package.onyx_quantity),
        ("resource.ingot.platinum", package.platinum_ingot_quantity),
        (component, package.tier_component_quantity),
    ];
    if confirmed_money_cost != preview.total_money_cost {
        return Err(SoulBindBindError::Quote {
            money: preview.total_money_cost,
            activity_xp: package.activity_xp_cost,
            materials: materials
                .map(|(key, quantity)| format!("{quantity} x {key}"))
                .join(", "),
        });
    }
    let provenance = json!({"item_id": item_id});
    apply_wallet_spend(
        &mut tx,
        &WalletSpendRequest {
            operation_id,
            player_id,
            amount: preview.total_money_cost,
            source: "SOULBIND_BIND".to_owned(),
            provenance: provenance.clone(),
        },
    )
    .await?;
    apply_activity_xp_mutation(
        &mut tx,
        &ActivityXpMutationRequest {
            operation_id,
            player_id,
            mutation_key: "soulbind:aexp".to_owned(),
            kind: ActivityXpMutationKind::Spend,
            amount: package.activity_xp_cost,
            source: "SOULBIND_BIND".to_owned(),
            provenance: provenance.clone(),
        },
    )
    .await?;
    for (key, quantity) in materials {
        apply_stack_consumption_mutation(
            &mut tx,
            &StackConsumptionMutationRequest {
                operation_id,
                player_id,
                mutation_key: format!("soulbind:{key}"),
                definition_key: key.to_owned(),
                definition_version: 1,
                quantity: i64::from(quantity),
                source: "SOULBIND_BIND".to_owned(),
                provenance: provenance.clone(),
            },
        )
        .await?;
    }
    write_resolved_soulbind_bind_to_owned_ordinary_equipment(&mut tx, player_id, item_id).await?;
    let receipt = SoulBindBindReceiptV1 {
        operation_id,
        player_id,
        item_id,
        money_spent: preview.total_money_cost,
    };
    finalize_request_operation(
        &mut tx,
        operation_id,
        player_id,
        "soulbind.bound",
        &serde_json::to_value(&receipt)?,
    )
    .await?;
    tx.commit().await?;
    Ok(receipt)
}
