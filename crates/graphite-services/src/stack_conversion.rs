//! Turning Item Bag stacks into other stacks: alloy recipes from the content registry (Spec §63)
//! and opening sealed fishing bundles and containers.
//!
//! PROPOSED: alloys cost no fee and no time, since the spec gives neither and the NPC buys no
//! alloy; the contents and weights of sealed loot are balance values the spec leaves open.

use blake3::Hasher;
use graphite_core::{DomainRng, OperationId, RngError, RootSeed};
use graphite_items::{
    StackConsumptionMutationError, StackConsumptionMutationRequest, StackDeliveryMutationError,
    StackDeliveryMutationRequest, apply_stack_consumption_mutation, apply_stack_delivery_mutation,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{Postgres, Transaction};
use thiserror::Error;
use uuid::Uuid;

use crate::request_operation::{
    RequestOperationError, RequestResolution, finalize_request_operation, lock_request_operation,
    operation_seed,
};

pub const ALLOY_MAX_BATCHES: i64 = 100;
pub const OPEN_MAX_QUANTITY: i64 = 16;

/// One possible draw: weight, item and quantity.
type Draw = (u64, &'static str, i64);

const COMMON_BUNDLE: &[Draw] = &[
    (30, "resource.coal", 16),
    (25, "resource.ingot.copper", 8),
    (25, "resource.ingot.iron", 6),
    (20, "resource.leather", 12),
];
const REFINED_BUNDLE: &[Draw] = &[
    (35, "resource.ingot.gold", 8),
    (35, "resource.ingot.silver", 10),
    (30, "resource.ingot.nickel", 8),
];
const DEEP_BUNDLE: &[Draw] = &[
    (45, "resource.gem.diamond", 4),
    (35, "resource.gem.topaz", 7),
    (20, "resource.obsidian", 2),
];
const WEATHERED_CRATE: &[Draw] = &[
    (65, "fishing.material_bundle.common", 2),
    (25, "fishing.material_bundle.refined", 1),
    (10, "fishing.fragment.enchant_catalyst", 2),
];
const IRONBOUND_CHEST: &[Draw] = &[
    (50, "fishing.material_bundle.refined", 2),
    (30, "fishing.material_bundle.deep", 1),
    (12, "fishing.fragment.normal_slot_orb", 2),
    (8, "enchant.book.blank", 1),
];
const SUNKEN_CACHE: &[Draw] = &[
    (55, "fishing.material_bundle.deep", 2),
    (25, "enchant.book.blank", 1),
    (20, "fishing.fragment.special_slot_orb", 2),
];

/// Item key, names a player may type, and its contents.
const SEALED: &[(&str, &[&str], &[Draw])] = &[
    (
        "fishing.material_bundle.common",
        &["common bundle", "common"],
        COMMON_BUNDLE,
    ),
    (
        "fishing.material_bundle.refined",
        &["refined bundle", "refined"],
        REFINED_BUNDLE,
    ),
    (
        "fishing.material_bundle.deep",
        &["deep bundle", "deep"],
        DEEP_BUNDLE,
    ),
    (
        "fishing.container.weathered_crate",
        &["weathered crate", "crate"],
        WEATHERED_CRATE,
    ),
    (
        "fishing.container.ironbound_chest",
        &["ironbound chest", "chest"],
        IRONBOUND_CHEST,
    ),
    (
        "fishing.container.sunken_cache",
        &["sunken cache", "cache"],
        SUNKEN_CACHE,
    ),
];

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct StackConversionReceiptV1 {
    pub operation_id: Uuid,
    pub player_id: Uuid,
    pub consumed: Vec<(String, i64)>,
    pub received: Vec<(String, i64)>,
    /// The Item Bag was full, so at least one stack waits in pending delivery.
    pub pending: bool,
}

#[derive(Debug, Error)]
pub enum StackConversionError {
    #[error(
        "there is no such recipe; choose Bronze, Brass, Invar, Electrum, or the Catalyst, Normal or Special Orb"
    )]
    UnknownAlloy,
    #[error("that is not a sealed bundle, crate, chest or cache")]
    NotSealed,
    #[error("choose a quantity from 1 to {0}")]
    InvalidQuantity(i64),
    #[error("Discord snowflake is outside the signed database range")]
    SnowflakeOutOfRange,
    #[error(transparent)]
    Operation(#[from] RequestOperationError),
    #[error(transparent)]
    Consume(#[from] StackConsumptionMutationError),
    #[error(transparent)]
    Deliver(#[from] StackDeliveryMutationError),
    #[error(transparent)]
    Rng(#[from] RngError),
    #[error("serialization failed: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("database error: {0}")]
    Database(Box<sqlx::Error>),
}

impl From<sqlx::Error> for StackConversionError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(Box::new(error))
    }
}

/// Forges `batches` of an alloy or an Orb from the active content registry, e.g. 3 Copper + 1 Tin →
/// 4 Bronze.
pub async fn commit_alloy_request_v1(
    mut tx: Transaction<'_, Postgres>,
    discord_user_id: u64,
    external_request_key: &str,
    alloy: &str,
    batches: i64,
) -> Result<StackConversionReceiptV1, StackConversionError> {
    if !(1..=ALLOY_MAX_BATCHES).contains(&batches) {
        return Err(StackConversionError::InvalidQuantity(ALLOY_MAX_BATCHES));
    }
    let alloy = alloy.trim().to_ascii_lowercase();
    let recipe_key = match alloy.as_str() {
        "catalyst" => "orb.enchant_catalyst".to_owned(),
        "normal" => "orb.slot.normal".to_owned(),
        "special" => "orb.slot.special".to_owned(),
        _ => format!("alloy.{alloy}"),
    };
    let (operation_id, player_id) = match begin(
        &mut tx,
        discord_user_id,
        external_request_key,
        "ALLOY_FORGE",
        &recipe_key,
        batches,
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
    let rows: Vec<(String, i64, String, i64)> = sqlx::query_as(
        "SELECT r.output_content_key, r.output_quantity::BIGINT, i.content_key, i.quantity::BIGINT \
           FROM active_content_registry a \
           JOIN content_recipes r ON r.policy_version = a.version \
           JOIN content_recipe_inputs i ON i.policy_version = r.policy_version \
            AND i.recipe_key = r.recipe_key \
          WHERE r.recipe_key = $1 AND r.recipe_kind IN ('ALLOY', 'ORB') ORDER BY i.sequence",
    )
    .bind(&recipe_key)
    .fetch_all(&mut *tx)
    .await?;
    let Some((output, output_quantity, ..)) = rows.first().cloned() else {
        return Err(StackConversionError::UnknownAlloy);
    };
    let consumed = rows
        .into_iter()
        .map(|(_, _, key, quantity)| (key, quantity * batches))
        .collect();
    let received = vec![(output, output_quantity * batches)];
    convert(
        tx,
        operation_id,
        player_id,
        "ALLOY_FORGE",
        consumed,
        received,
    )
    .await
}

/// Opens sealed fishing loot. Every unit draws once from its own table.
pub async fn commit_open_request_v1(
    mut tx: Transaction<'_, Postgres>,
    discord_user_id: u64,
    external_request_key: &str,
    item: &str,
    quantity: i64,
) -> Result<StackConversionReceiptV1, StackConversionError> {
    if !(1..=OPEN_MAX_QUANTITY).contains(&quantity) {
        return Err(StackConversionError::InvalidQuantity(OPEN_MAX_QUANTITY));
    }
    let wanted = item.trim().to_ascii_lowercase();
    let &(key, _, draws) = SEALED
        .iter()
        .find(|(key, names, _)| {
            *key == wanted
                || names.contains(&wanted.as_str())
                || crate::item_name(key).is_some_and(|name| name.eq_ignore_ascii_case(&wanted))
        })
        .ok_or(StackConversionError::NotSealed)?;
    let (operation_id, player_id) = match begin(
        &mut tx,
        discord_user_id,
        external_request_key,
        "SEALED_LOOT_OPEN",
        key,
        quantity,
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
    let mut rng = DomainRng::derive(
        RootSeed::from_bytes(operation_seed(&mut tx, operation_id).await?),
        OperationId::from_uuid(operation_id),
        "loot.sealed.v1",
    );
    let weights: Vec<u64> = draws.iter().map(|draw| draw.0).collect();
    let mut received: Vec<(String, i64)> = Vec::new();
    for _ in 0..quantity {
        let (_, item, amount) = draws[rng.sample_weighted(&weights)?];
        match received.iter_mut().find(|(key, _)| key == item) {
            Some((_, total)) => *total += amount,
            None => received.push((item.to_owned(), amount)),
        }
    }
    let consumed = vec![(key.to_owned(), quantity)];
    convert(
        tx,
        operation_id,
        player_id,
        "SEALED_LOOT_OPEN",
        consumed,
        received,
    )
    .await
}

async fn begin(
    tx: &mut Transaction<'_, Postgres>,
    discord_user_id: u64,
    external_request_key: &str,
    kind: &'static str,
    key: &str,
    quantity: i64,
) -> Result<RequestResolution<StackConversionReceiptV1>, StackConversionError> {
    let actor =
        i64::try_from(discord_user_id).map_err(|_| StackConversionError::SnowflakeOutOfRange)?;
    let mut hasher = Hasher::new_derive_key("graphite.operation.stack-conversion.v1");
    hasher.update(kind.as_bytes());
    hasher.update(key.as_bytes());
    hasher.update(&[0]);
    hasher.update(&quantity.to_le_bytes());
    Ok(lock_request_operation(
        tx,
        actor,
        external_request_key,
        kind,
        1,
        hasher.finalize().as_bytes(),
    )
    .await?)
}

async fn convert(
    mut tx: Transaction<'_, Postgres>,
    operation_id: Uuid,
    player_id: Uuid,
    source: &str,
    consumed: Vec<(String, i64)>,
    received: Vec<(String, i64)>,
) -> Result<StackConversionReceiptV1, StackConversionError> {
    sqlx::query("SELECT 1 FROM players WHERE id = $1 FOR NO KEY UPDATE")
        .bind(player_id)
        .execute(&mut *tx)
        .await?;
    for (index, (key, quantity)) in consumed.iter().enumerate() {
        apply_stack_consumption_mutation(
            &mut tx,
            &StackConsumptionMutationRequest {
                operation_id,
                player_id,
                mutation_key: format!("convert:input:{index}"),
                definition_key: key.clone(),
                definition_version: 1,
                quantity: *quantity,
                source: source.to_owned(),
                provenance: json!({"outputs": received}),
            },
        )
        .await?;
    }
    let mut pending = false;
    for (index, (key, quantity)) in received.iter().enumerate() {
        pending |= apply_stack_delivery_mutation(
            &mut tx,
            &StackDeliveryMutationRequest {
                operation_id,
                player_id,
                mutation_key: format!("convert:output:{index}"),
                definition_key: key.clone(),
                definition_version: 1,
                quantity: *quantity,
                source: source.to_owned(),
                provenance: json!({"inputs": consumed}),
            },
        )
        .await?
        .pending;
    }
    let receipt = StackConversionReceiptV1 {
        operation_id,
        player_id,
        consumed,
        received,
        pending,
    };
    finalize_request_operation(
        &mut tx,
        operation_id,
        player_id,
        "items.converted",
        &serde_json::to_value(&receipt)?,
    )
    .await?;
    tx.commit().await?;
    Ok(receipt)
}
