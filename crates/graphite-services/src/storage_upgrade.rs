//! Wallet, Item Bag, Catch Bag and Aquarium capacity upgrades (Spec §77.2), paid in Money, without a maximum.

use graphite_economy::{WalletSpendError, WalletSpendRequest, apply_wallet_spend};
use graphite_items::{ItemError, catch_bag_capacity_grams, item_bag_capacity_slots};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{PgPool, Postgres, Transaction};
use thiserror::Error;
use uuid::Uuid;

use crate::{
    request_operation::{
        RequestOperationError, RequestResolution, finalize_request_operation,
        lock_request_operation,
    },
    upgrade_aexp::rounded_twentieth_power,
};

const OPERATION_KIND: &str = "STORAGE_UPGRADE";

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum StorageTrack {
    ItemBag,
    CatchBag,
    Wallet,
    Aquarium,
}

impl StorageTrack {
    /// `round1000` of 20,000 × L^1.55 (Item Bag), 25,000 × L^1.60 (Catch Bag), 30,000 × L^1.70
    /// (Wallet) or 15,000 × L^1.65 (Aquarium).
    fn cost(self, target_level: i64) -> Option<i64> {
        let level = u64::try_from(target_level)
            .ok()
            .filter(|level| *level > 0)?;
        let thousands = match self {
            Self::ItemBag => rounded_twentieth_power(20, level, 31),
            Self::CatchBag => rounded_twentieth_power(25, level, 32),
            Self::Wallet => rounded_twentieth_power(30, level, 34),
            Self::Aquarium => rounded_twentieth_power(15, level, 33),
        }?;
        i64::try_from(thousands).ok()?.checked_mul(1_000)
    }
}

/// What the next level of one track gives and costs. Capacity is slots, grams
/// (Catch Bag), Money (Wallet) or fish (Aquarium).
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct StorageUpgradeQuote {
    pub track: StorageTrack,
    pub level: i64,
    pub capacity: i64,
    pub next_capacity: i64,
    pub money_cost: i64,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct StorageUpgradeReceiptV1 {
    pub operation_id: Uuid,
    pub player_id: Uuid,
    /// The quote that was bought: `level` is the level before the purchase.
    pub bought: StorageUpgradeQuote,
    pub wallet_after: i64,
}

#[derive(Debug, Error)]
pub enum StorageUpgradeError {
    #[error("your account does not exist")]
    PlayerNotFound,
    #[error("the next level costs {0} Money; confirm that exact price")]
    PriceNotConfirmed(i64),
    #[error("this storage cannot be upgraded any further")]
    LevelOutOfRange,
    #[error("Discord snowflake is outside the signed database range")]
    SnowflakeOutOfRange,
    #[error(transparent)]
    Operation(#[from] RequestOperationError),
    #[error(transparent)]
    Money(#[from] WalletSpendError),
    #[error(transparent)]
    Item(#[from] ItemError),
    #[error("serialization failed: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),
}

/// `250,000 + 250,000 L + 50,000 L²`.
fn wallet_capacity(level: i64) -> Option<i64> {
    let linear = level.checked_mul(250_000)?;
    let square = level.checked_mul(level)?.checked_mul(50_000)?;
    250_000_i64.checked_add(linear)?.checked_add(square)
}

fn quote(track: StorageTrack, level: i64) -> Result<StorageUpgradeQuote, StorageUpgradeError> {
    let capacity = |level: i64| match track {
        StorageTrack::ItemBag => item_bag_capacity_slots(level)
            .and_then(|slots| i64::try_from(slots).map_err(|_| ItemError::ArithmeticOverflow)),
        StorageTrack::CatchBag => catch_bag_capacity_grams(level),
        StorageTrack::Wallet => wallet_capacity(level).ok_or(ItemError::ArithmeticOverflow),
        StorageTrack::Aquarium => {
            crate::aquarium::aquarium_slots(level).ok_or(ItemError::ArithmeticOverflow)
        }
    };
    let next = level
        .checked_add(1)
        .ok_or(StorageUpgradeError::LevelOutOfRange)?;
    Ok(StorageUpgradeQuote {
        track,
        level,
        capacity: capacity(level)?,
        next_capacity: capacity(next)?,
        money_cost: track
            .cost(next)
            .ok_or(StorageUpgradeError::LevelOutOfRange)?,
    })
}

pub async fn storage_upgrade_quotes_v1(
    pool: &PgPool,
    discord_user_id: u64,
) -> Result<Vec<StorageUpgradeQuote>, StorageUpgradeError> {
    let actor =
        i64::try_from(discord_user_id).map_err(|_| StorageUpgradeError::SnowflakeOutOfRange)?;
    let (item_bag, catch_bag, wallet, aquarium): (i64, i64, i64, i64) = sqlx::query_as(
        "SELECT s.item_bag_level, s.catch_bag_level, s.wallet_level, s.aquarium_level \
           FROM player_storage_profiles s \
           JOIN players p ON p.id = s.player_id WHERE p.discord_user_id = $1",
    )
    .bind(actor)
    .fetch_optional(pool)
    .await?
    .ok_or(StorageUpgradeError::PlayerNotFound)?;
    Ok(vec![
        quote(StorageTrack::ItemBag, item_bag)?,
        quote(StorageTrack::CatchBag, catch_bag)?,
        quote(StorageTrack::Wallet, wallet)?,
        quote(StorageTrack::Aquarium, aquarium)?,
    ])
}

/// The Money a Wallet holds and how much it may hold.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WalletRoom {
    pub wallet: i64,
    pub capacity: i64,
}

/// `None` for an account that does not exist or is not ACTIVE.
pub async fn wallet_room_v1(
    pool: &PgPool,
    discord_user_id: u64,
) -> Result<Option<WalletRoom>, StorageUpgradeError> {
    let actor =
        i64::try_from(discord_user_id).map_err(|_| StorageUpgradeError::SnowflakeOutOfRange)?;
    let row: Option<(i64, i64)> = sqlx::query_as(
        "SELECT b.wallet, s.wallet_level FROM players p \
           JOIN player_balances b ON b.player_id = p.id \
           JOIN player_storage_profiles s ON s.player_id = p.id \
          WHERE p.discord_user_id = $1 AND p.status = 'ACTIVE'",
    )
    .bind(actor)
    .fetch_optional(pool)
    .await?;
    row.map(|(wallet, level)| {
        Ok(WalletRoom {
            wallet,
            capacity: wallet_capacity(level).ok_or(StorageUpgradeError::LevelOutOfRange)?,
        })
    })
    .transpose()
}

/// Buys exactly one level at the confirmed price.
pub async fn commit_storage_upgrade_request_v1(
    mut tx: Transaction<'_, Postgres>,
    discord_user_id: u64,
    external_request_key: &str,
    track: StorageTrack,
    confirmed_money_cost: i64,
) -> Result<StorageUpgradeReceiptV1, StorageUpgradeError> {
    let actor =
        i64::try_from(discord_user_id).map_err(|_| StorageUpgradeError::SnowflakeOutOfRange)?;
    let mut hasher = blake3::Hasher::new_derive_key("graphite.operation.storage-upgrade.v1");
    hasher.update(&serde_json::to_vec(&(track, confirmed_money_cost))?);
    let hash = *hasher.finalize().as_bytes();
    let (operation_id, player_id) = match lock_request_operation::<StorageUpgradeReceiptV1>(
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
    // Player and balance before storage, the order every delivery uses.
    graphite_economy::lock_new_wallet_spend_context(&mut tx, operation_id, player_id).await?;
    let (item_bag, catch_bag, wallet, aquarium): (i64, i64, i64, i64) = sqlx::query_as(
        "SELECT item_bag_level, catch_bag_level, wallet_level, aquarium_level \
           FROM player_storage_profiles \
          WHERE player_id = $1 FOR UPDATE",
    )
    .bind(player_id)
    .fetch_one(&mut *tx)
    .await?;
    let bought = quote(
        track,
        match track {
            StorageTrack::ItemBag => item_bag,
            StorageTrack::CatchBag => catch_bag,
            StorageTrack::Wallet => wallet,
            StorageTrack::Aquarium => aquarium,
        },
    )?;
    if bought.money_cost != confirmed_money_cost {
        return Err(StorageUpgradeError::PriceNotConfirmed(bought.money_cost));
    }
    let spend = apply_wallet_spend(
        &mut tx,
        &WalletSpendRequest {
            operation_id,
            player_id,
            amount: bought.money_cost,
            source: OPERATION_KIND.to_owned(),
            provenance: json!({"track": track, "level": bought.level + 1}),
        },
    )
    .await?;
    let update = match track {
        StorageTrack::ItemBag => {
            "UPDATE player_storage_profiles SET item_bag_level = item_bag_level + 1, \
                    updated_at = now() WHERE player_id = $1"
        }
        StorageTrack::CatchBag => {
            "UPDATE player_storage_profiles SET catch_bag_level = catch_bag_level + 1, \
                    updated_at = now() WHERE player_id = $1"
        }
        StorageTrack::Wallet => {
            "UPDATE player_storage_profiles SET wallet_level = wallet_level + 1, \
                    updated_at = now() WHERE player_id = $1"
        }
        StorageTrack::Aquarium => {
            "UPDATE player_storage_profiles SET aquarium_level = aquarium_level + 1, \
                    updated_at = now() WHERE player_id = $1"
        }
    };
    sqlx::query(update)
        .bind(player_id)
        .execute(&mut *tx)
        .await?;
    let receipt = StorageUpgradeReceiptV1 {
        operation_id,
        player_id,
        bought,
        wallet_after: spend.wallet_after,
    };
    finalize_request_operation(
        &mut tx,
        operation_id,
        player_id,
        "storage.upgraded",
        &serde_json::to_value(&receipt)?,
    )
    .await?;
    tx.commit().await?;
    Ok(receipt)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn costs_and_capacities_follow_the_spec_curves() {
        // 20,000 × 2^1.55 = 58,563 and 25,000 × 2^1.6 = 75,786.
        assert_eq!(StorageTrack::ItemBag.cost(1), Some(20_000));
        assert_eq!(StorageTrack::ItemBag.cost(2), Some(59_000));
        assert_eq!(StorageTrack::CatchBag.cost(1), Some(25_000));
        assert_eq!(StorageTrack::CatchBag.cost(2), Some(76_000));
        // 30,000 × 2^1.7 = 97,470.
        assert_eq!(StorageTrack::Wallet.cost(1), Some(30_000));
        assert_eq!(StorageTrack::Wallet.cost(2), Some(97_000));
        assert_eq!(StorageTrack::ItemBag.cost(0), None);
        assert_eq!(
            [0, 1, 2].map(wallet_capacity),
            [Some(250_000), Some(550_000), Some(950_000)]
        );
        for level in 1..200_i64 {
            for (track, base, power) in [
                (StorageTrack::ItemBag, 20_000.0, 1.55),
                (StorageTrack::CatchBag, 25_000.0, 1.6),
                (StorageTrack::Wallet, 30_000.0, 1.7),
                (StorageTrack::Aquarium, 15_000.0, 1.65),
            ] {
                let reference = base * (level as f64).powf(power);
                let cost = track.cost(level).unwrap();
                assert_eq!(cost % 1_000, 0);
                assert!((cost as f64 - reference).abs() <= 500.001);
            }
        }
        let first = quote(StorageTrack::ItemBag, 0).unwrap();
        assert_eq!((first.capacity, first.next_capacity), (36, 42));
        let first = quote(StorageTrack::CatchBag, 0).unwrap();
        assert_eq!(
            (first.capacity, first.next_capacity),
            (1_000_000, 1_250_000)
        );
    }
}
