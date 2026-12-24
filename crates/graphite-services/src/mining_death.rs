//! True-death inventory settlement for a Mining expedition (Combat v1, spec §37 and §77.15).
//!
//! Runs inside the caller's expedition transaction after every survival layer failed. It destroys
//! a random 50% of occupied Item Bag stacks and of Catch Bag lots, zeroes starter armor
//! durability and returns the spendable Activity EXP to lose. Wallet burn is settled by the owner
//! of the operation's single ledger transaction. Randomness is drawn from caller-supplied domain
//! streams in a stable key/id order so a replay is identical.

use graphite_core::{DomainRng, OperationId, RngError, RootSeed};
use graphite_items::{
    StackConsumptionMutationError, StackConsumptionMutationRequest,
    apply_stack_consumption_mutation,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{Postgres, Row, Transaction};
use thiserror::Error;
use uuid::Uuid;

use crate::true_death_activity_exp_loss;

#[derive(Debug, Error)]
pub enum MiningDeathError {
    #[error(transparent)]
    Rng(#[from] RngError),
    #[error(transparent)]
    Stack(#[from] StackConsumptionMutationError),
    #[error("database error: {0}")]
    Database(Box<sqlx::Error>),
}

impl From<sqlx::Error> for MiningDeathError {
    fn from(value: sqlx::Error) -> Self {
        Self::Database(Box::new(value))
    }
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct TrueDeathInventoryLoss {
    pub destroyed_stacks: Vec<(String, i64)>,
    pub destroyed_books: u32,
    pub destroyed_trash: u32,
    pub destroyed_catch_lots: u32,
    pub broken_armor_pieces: u32,
}

/// Destroys the death-eligible inventory and returns what was lost.
pub async fn settle_true_death_inventory(
    tx: &mut Transaction<'_, Postgres>,
    operation_id: Uuid,
    player_id: Uuid,
    root: RootSeed,
) -> Result<TrueDeathInventoryLoss, MiningDeathError> {
    let operation = OperationId::from_uuid(operation_id);
    let mut loss = TrueDeathInventoryLoss::default();

    let stacks = sqlx::query(
        "SELECT definition_key, definition_version, quantity FROM item_stacks \
          WHERE player_id = $1 AND location = 'ITEM_BAG' \
          ORDER BY definition_key, definition_version FOR UPDATE",
    )
    .bind(player_id)
    .fetch_all(&mut **tx)
    .await?;
    let mut stack_rng = DomainRng::derive(root, operation, "mining.death.v1.item_bag");
    for stack in stacks {
        let key: String = stack.try_get("definition_key")?;
        let version: i32 = stack.try_get("definition_version")?;
        let quantity: i64 = stack.try_get("quantity")?;
        if stack_rng.sample_uniform_below(2)? == 0 {
            apply_stack_consumption_mutation(
                tx,
                &StackConsumptionMutationRequest {
                    operation_id,
                    player_id,
                    mutation_key: format!("mining:death:stack:{key}:{version}"),
                    definition_key: key.clone(),
                    definition_version: version,
                    quantity,
                    source: "MANUAL_MINING_TRUE_DEATH".to_owned(),
                    provenance: json!({"reason": "TRUE_DEATH_ITEM_BAG"}),
                },
            )
            .await?;
            loss.destroyed_stacks.push((key, quantity));
        }
    }

    // Every Enchant Book occupies a slot of its own.
    let books: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM item_instances WHERE owner_player_id = $1 AND location = 'ITEM_BAG' \
          ORDER BY id FOR UPDATE",
    )
    .bind(player_id)
    .fetch_all(&mut **tx)
    .await?;
    let mut book_rng = DomainRng::derive(root, operation, "mining.death.v1.item_bag_books");
    for id in books {
        if book_rng.sample_uniform_below(2)? == 0 {
            sqlx::query("UPDATE item_instances SET location = 'DESTROYED' WHERE id = $1")
                .bind(id)
                .execute(&mut **tx)
                .await?;
            loss.destroyed_books += 1;
        }
    }

    // Stacks in the trash share the fate of the Item Bag they came from, or the trash would be free
    // death insurance. Equipment there came from the Tool Locker, which is safe.
    let trashed: Vec<i64> = sqlx::query_scalar(
        "SELECT entry_no FROM trash_entries \
          WHERE player_id = $1 AND state = 'TRASHED' AND item_instance_id IS NULL \
            AND expires_at > clock_timestamp() ORDER BY entry_no FOR UPDATE",
    )
    .bind(player_id)
    .fetch_all(&mut **tx)
    .await?;
    let mut trash_rng = DomainRng::derive(root, operation, "mining.death.v1.trash");
    for entry_no in trashed {
        if trash_rng.sample_uniform_below(2)? == 0 {
            sqlx::query("UPDATE trash_entries SET state = 'EXPIRED' WHERE entry_no = $1")
                .bind(entry_no)
                .execute(&mut **tx)
                .await?;
            loss.destroyed_trash += 1;
        }
    }

    let lots = sqlx::query(
        "SELECT id FROM item_instances WHERE owner_player_id = $1 AND location = 'CATCH_BAG' \
          ORDER BY id FOR UPDATE",
    )
    .bind(player_id)
    .fetch_all(&mut **tx)
    .await?;
    let mut lot_rng = DomainRng::derive(root, operation, "mining.death.v1.catch_bag");
    for lot in lots {
        let id: Uuid = lot.try_get("id")?;
        if lot_rng.sample_uniform_below(2)? == 0 {
            sqlx::query("UPDATE item_instances SET location = 'DESTROYED' WHERE id = $1")
                .bind(id)
                .execute(&mut **tx)
                .await?;
            loss.destroyed_catch_lots += 1;
        }
    }
    let lots: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM catch_lots WHERE player_id = $1 AND location = 'CATCH_BAG' \
          ORDER BY id FOR UPDATE",
    )
    .bind(player_id)
    .fetch_all(&mut **tx)
    .await?;
    for id in lots {
        if lot_rng.sample_uniform_below(2)? == 0 {
            sqlx::query("UPDATE catch_lots SET location = 'DESTROYED' WHERE id = $1")
                .bind(id)
                .execute(&mut **tx)
                .await?;
            loss.destroyed_catch_lots += 1;
        }
    }

    // §77.15: equipped ordinary tools are destroyed; ordinary armor and SoulBound gear survive
    // Broken in the Tool Locker.
    let equipped = sqlx::query(
        "SELECT i.id, s.slot, COALESCE(b.is_soulbound, FALSE) AS bound \
           FROM equipment_slots s JOIN item_instances i ON i.id = s.item_instance_id \
           LEFT JOIN item_instance_soulbind_state b ON b.item_instance_id = i.id \
          WHERE s.player_id = $1 AND NOT i.is_starter ORDER BY i.id FOR UPDATE OF s, i",
    )
    .bind(player_id)
    .fetch_all(&mut **tx)
    .await?;
    for item in equipped {
        let id: Uuid = item.try_get("id")?;
        let slot: String = item.try_get("slot")?;
        let survives = item.try_get::<bool, _>("bound")? || slot.starts_with("ARMOR_");
        sqlx::query("DELETE FROM equipment_slots WHERE item_instance_id = $1")
            .bind(id)
            .execute(&mut **tx)
            .await?;
        let update = if survives {
            "UPDATE item_instances SET location = 'TOOL_LOCKER', \
             current_durability = CASE WHEN max_durability IS NULL THEN NULL ELSE 0 END, \
             is_broken = max_durability IS NOT NULL WHERE id = $1"
        } else {
            "UPDATE item_instances SET location = 'DESTROYED' WHERE id = $1"
        };
        sqlx::query(update).bind(id).execute(&mut **tx).await?;
        if survives && slot.starts_with("ARMOR_") {
            loss.broken_armor_pieces += 1;
        }
    }

    // Starter armor survives ownership but is zeroed (PROPOSED: it stays equipped and Broken).
    let broken = sqlx::query(
        "UPDATE item_instances SET current_durability = 0, is_broken = TRUE \
          WHERE owner_player_id = $1 AND location = 'EQUIPPED' AND is_starter \
            AND definition_key LIKE 'equipment.armor.%' AND max_durability IS NOT NULL",
    )
    .bind(player_id)
    .execute(&mut **tx)
    .await?;
    loss.broken_armor_pieces += u32::try_from(broken.rows_affected()).unwrap_or(u32::MAX);
    Ok(loss)
}

/// Wallet burn on true death: `min(Wallet, ceil(5% x Wallet))`.
#[must_use]
pub fn true_death_wallet_burn(wallet: i64) -> i64 {
    if wallet <= 0 {
        return 0;
    }
    (wallet / 20 + i64::from(wallet % 20 != 0)).min(wallet)
}

/// Spendable Activity EXP lost on true death (re-exported kernel).
#[must_use]
pub fn true_death_aexp_loss(spendable: i64) -> i64 {
    true_death_activity_exp_loss(spendable)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wallet_burn_is_five_percent_rounded_up_and_never_exceeds_wallet() {
        assert_eq!(true_death_wallet_burn(0), 0);
        assert_eq!(true_death_wallet_burn(-5), 0);
        assert_eq!(true_death_wallet_burn(1), 1);
        assert_eq!(true_death_wallet_burn(19), 1);
        assert_eq!(true_death_wallet_burn(20), 1);
        assert_eq!(true_death_wallet_burn(21), 2);
        assert_eq!(true_death_wallet_burn(1_000), 50);
        assert_eq!(true_death_wallet_burn(i64::MAX), i64::MAX / 20 + 1);
    }
}
