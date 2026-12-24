//! The Aquarium and the Pokédex (Spec §21).
//!
//! The Aquarium holds fish by slot, outside the Catch Bag that true death can empty; it earns
//! nothing. The Pokédex is derived from every fish the player ever caught by hand: fish rows are
//! kept after they are sold or lost, so it is permanent.

use graphite_items::{ItemError, catch_bag_capacity_grams, catch_bag_used_grams};
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Postgres, Transaction};
use thiserror::Error;
use uuid::Uuid;

use crate::MANUAL_FISHING_OPERATION_KIND;
use crate::request_operation::{
    RequestOperationError, RequestResolution, finalize_request_operation, lock_request_operation,
};

const OPERATION_KIND: &str = "AQUARIUM_MOVE";

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AquariumMove {
    /// Catch Bag to Aquarium.
    Store,
    /// Aquarium to Catch Bag, which needs room for the fish's weight.
    Take,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct AquariumReceiptV1 {
    pub operation_id: Uuid,
    pub player_id: Uuid,
    pub fish: Uuid,
    pub definition_key: String,
    pub moved: AquariumMove,
    pub used: i64,
    pub slots: i64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AquariumFish {
    pub id: Uuid,
    pub definition_key: String,
    pub rarity: String,
    pub weight_grams: i64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AquariumView {
    pub level: i64,
    pub slots: i64,
    /// Heaviest first.
    pub fish: Vec<AquariumFish>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PokedexEntry {
    pub definition_key: String,
    pub rarity: String,
    /// Zero while the species is undiscovered.
    pub caught: i64,
    pub best_weight_grams: i64,
}

#[derive(Debug, Error)]
pub enum AquariumError {
    #[error("your account does not exist")]
    PlayerNotFound,
    #[error("your account is not active")]
    NotActive,
    #[error("that fish is not there; use the ID shown by /catchbag or /aquarium")]
    FishNotFound,
    #[error("the Aquarium is full ({0} slots); take a fish out or upgrade it")]
    Full(i64),
    #[error("the Catch Bag has no room for that fish")]
    CatchBagFull,
    #[error("Discord snowflake is outside the signed database range")]
    SnowflakeOutOfRange,
    #[error(transparent)]
    Operation(#[from] RequestOperationError),
    #[error(transparent)]
    Item(#[from] ItemError),
    #[error("serialization failed: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),
}

/// `20 + 5L` fish.
pub(crate) fn aquarium_slots(level: i64) -> Option<i64> {
    level.checked_mul(5)?.checked_add(20)
}

pub async fn commit_aquarium_move_v1(
    mut tx: Transaction<'_, Postgres>,
    discord_user_id: u64,
    external_request_key: &str,
    fish: Uuid,
    moved: AquariumMove,
) -> Result<AquariumReceiptV1, AquariumError> {
    let actor = i64::try_from(discord_user_id).map_err(|_| AquariumError::SnowflakeOutOfRange)?;
    let mut hasher = blake3::Hasher::new_derive_key("graphite.operation.aquarium-move.v1");
    hasher.update(&serde_json::to_vec(&(fish, moved))?);
    let hash = *hasher.finalize().as_bytes();
    let (operation_id, player_id) = match lock_request_operation::<AquariumReceiptV1>(
        &mut tx,
        actor,
        external_request_key,
        OPERATION_KIND,
        1,
        &hash,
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
    // Player, then storage, then items: the order every delivery uses.
    let status: String =
        sqlx::query_scalar("SELECT status FROM players WHERE id = $1 FOR NO KEY UPDATE")
            .bind(player_id)
            .fetch_one(&mut *tx)
            .await?;
    if status != "ACTIVE" {
        return Err(AquariumError::NotActive);
    }
    let (level, catch_bag): (i64, i64) = sqlx::query_as(
        "SELECT aquarium_level, catch_bag_level FROM player_storage_profiles \
          WHERE player_id = $1 FOR UPDATE",
    )
    .bind(player_id)
    .fetch_one(&mut *tx)
    .await?;
    let slots = aquarium_slots(level).ok_or(ItemError::ArithmeticOverflow)?;
    let (from, to) = match moved {
        AquariumMove::Store => ("CATCH_BAG", "AQUARIUM"),
        AquariumMove::Take => ("AQUARIUM", "CATCH_BAG"),
    };
    let row: Option<(String, i64)> = sqlx::query_as(
        "UPDATE item_instances i SET location = $4 FROM item_definition_versions d \
          WHERE d.key = i.definition_key AND d.version = i.definition_version \
            AND i.id = $1 AND i.owner_player_id = $2 AND i.location = $3 AND d.category = 'FISH' \
            AND i.catch_weight_grams IS NOT NULL \
          RETURNING i.definition_key, i.catch_weight_grams",
    )
    .bind(fish)
    .bind(player_id)
    .bind(from)
    .bind(to)
    .fetch_optional(&mut *tx)
    .await?;
    let (definition_key, _) = row.ok_or(AquariumError::FishNotFound)?;
    // Both limits are checked after the move; an error drops the transaction and the move with it.
    let used: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM item_instances WHERE owner_player_id = $1 AND location = 'AQUARIUM'",
    )
    .bind(player_id)
    .fetch_one(&mut *tx)
    .await?;
    match moved {
        AquariumMove::Store if used > slots => return Err(AquariumError::Full(slots)),
        AquariumMove::Take
            if catch_bag_used_grams(&mut tx, player_id).await?
                > catch_bag_capacity_grams(catch_bag)? =>
        {
            return Err(AquariumError::CatchBagFull);
        }
        _ => {}
    }
    let receipt = AquariumReceiptV1 {
        operation_id,
        player_id,
        fish,
        definition_key,
        moved,
        used,
        slots,
    };
    finalize_request_operation(
        &mut tx,
        operation_id,
        player_id,
        "aquarium.moved",
        &serde_json::to_value(&receipt)?,
    )
    .await?;
    tx.commit().await?;
    Ok(receipt)
}

pub async fn load_aquarium_v1(
    pool: &PgPool,
    discord_user_id: u64,
) -> Result<AquariumView, AquariumError> {
    let actor = i64::try_from(discord_user_id).map_err(|_| AquariumError::SnowflakeOutOfRange)?;
    let (player_id, level): (Uuid, i64) = sqlx::query_as(
        "SELECT p.id, s.aquarium_level FROM players p \
           JOIN player_storage_profiles s ON s.player_id = p.id WHERE p.discord_user_id = $1",
    )
    .bind(actor)
    .fetch_optional(pool)
    .await?
    .ok_or(AquariumError::PlayerNotFound)?;
    let fish: Vec<(Uuid, String, String, i64)> = sqlx::query_as(
        "SELECT i.id, i.definition_key, d.rarity, i.catch_weight_grams FROM item_instances i \
           JOIN item_definition_versions d ON d.key = i.definition_key AND d.version = i.definition_version \
          WHERE i.owner_player_id = $1 AND i.location = 'AQUARIUM' \
          ORDER BY i.catch_weight_grams DESC, i.id",
    )
    .bind(player_id)
    .fetch_all(pool)
    .await?;
    Ok(AquariumView {
        level,
        slots: aquarium_slots(level).ok_or(ItemError::ArithmeticOverflow)?,
        fish: fish
            .into_iter()
            .map(|(id, definition_key, rarity, weight_grams)| AquariumFish {
                id,
                definition_key,
                rarity,
                weight_grams,
            })
            .collect(),
    })
}

/// Every species in the game with what the player caught by hand. Automation and other sources do
/// not count.
pub async fn load_pokedex_v1(
    pool: &PgPool,
    discord_user_id: u64,
) -> Result<Vec<PokedexEntry>, AquariumError> {
    let actor = i64::try_from(discord_user_id).map_err(|_| AquariumError::SnowflakeOutOfRange)?;
    let player_id: Uuid = sqlx::query_scalar("SELECT id FROM players WHERE discord_user_id = $1")
        .bind(actor)
        .fetch_optional(pool)
        .await?
        .ok_or(AquariumError::PlayerNotFound)?;
    let rows: Vec<(String, String, i64, i64)> = sqlx::query_as(
        "SELECT d.key, d.rarity, COUNT(c.id), COALESCE(MAX(c.catch_weight_grams), 0) \
           FROM (SELECT DISTINCT ON (key) key, rarity FROM item_definition_versions \
                  WHERE category = 'FISH' AND key LIKE 'fishing.fish.%' \
                  ORDER BY key, version DESC) d \
           LEFT JOIN (SELECT i.id, i.definition_key, i.catch_weight_grams FROM item_instances i \
                        JOIN operations o ON o.id = i.created_by_operation_id AND o.kind = $2 \
                       WHERE i.owner_player_id = $1) c ON c.definition_key = d.key \
          GROUP BY d.key, d.rarity ORDER BY d.key",
    )
    .bind(player_id)
    .bind(MANUAL_FISHING_OPERATION_KIND)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(
            |(definition_key, rarity, caught, best_weight_grams)| PokedexEntry {
                definition_key,
                rarity,
                caught,
                best_weight_grams,
            },
        )
        .collect())
}
