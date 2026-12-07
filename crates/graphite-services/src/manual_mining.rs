//! Manual `/mine` expedition for the Surface depth (Mining v1, first lifecycle slice).
//!
//! Scope is deliberately narrow and fail-closed. Only `Surface` is accepted because every deeper
//! depth has a monster-encounter phase (Phase 9) that must run before settlement; Surface has none
//! (spec §25). Only the system-bound Starter Wood Pickaxe is supported until the ordinary
//! Pickaxe wear/enchant stages are composed. Operating cost at Surface is exactly zero.

use blake3::Hasher;
use graphite_core::{DomainRng, OperationId, RngError, RootSeed};
use graphite_items::{
    StackDeliveryMutationError, StackDeliveryMutationRequest, apply_stack_delivery_mutation,
};
use graphite_progression::{
    AccountXpSettlementError, AccountXpSettlementRequest, ActivityXpError, ActivityXpMutationKind,
    ActivityXpMutationRequest, apply_account_xp_settlement, apply_activity_xp_mutation,
    lock_account_xp_settlement_context, lock_activity_xp_settlement_context,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{Postgres, Row, Transaction};
use thiserror::Error;
use uuid::Uuid;

use crate::{
    EquipmentTier, ManualActionCooldownError, ManualActionKind, MiningCapabilityError, MiningDepth,
    MiningGeologyError, MiningPressureStateError, apply_mining_disturbance,
    enforce_and_arm_manual_action_cooldown, lock_recovered_mining_pressure,
    manual_mine_fish_cooldown_policy, manual_mining_base_aexp, mining_pickaxe_allows_resource,
    mining_pressure_weighted_natural_rows, physical_block_pressure_contribution,
};

pub const MANUAL_MINING_OPERATION_KIND: &str = "MANUAL_MINING";
pub const MANUAL_MINING_OPERATION_POLICY_VERSION: i32 = 1;
pub const MANUAL_MINING_ACCOUNT_XP_REWARD: i64 = 2;
const STARTER_PICKAXE_KEY: &str = "equipment.pickaxe.wood.starter";
const STACK_DEFINITION_VERSION: i32 = 1;
const TERMINAL_MUTATION_KEY: &str = "manual_mining:terminal";
const TERMINAL_EVENT_KIND: &str = "MANUAL_MINING_EXPEDITION_COMMITTED";
const TERMINAL_OUTBOX_TOPIC: &str = "manual_mining.expedition.committed";
const AEXP_MUTATION_KEY: &str = "mining:aexp";

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ManualMiningDropV1 {
    pub content_key: String,
    pub quantity: i64,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ManualMiningReceiptV1 {
    pub operation_id: Uuid,
    pub player_id: Uuid,
    pub depth_index: u8,
    pub roll_count: u8,
    pub pressure_before_scaled: u64,
    pub pressure_after_scaled: u64,
    pub drops: Vec<ManualMiningDropV1>,
    pub base_activity_xp: i64,
    pub cooldown_millis: u32,
}

#[derive(Debug, Error)]
pub enum ManualMiningError {
    #[error("only the Surface depth can complete without the unimplemented encounter phase")]
    EncounterPhaseUnavailable,
    #[error("only the Starter Wood Pickaxe is supported by this Mining slice")]
    UnsupportedPickaxe,
    #[error("manual mining requires an equipped {0}")]
    MissingEquipment(&'static str),
    #[error("equipped {0} is broken and cannot start a manual expedition")]
    BrokenEquipment(&'static str),
    #[error("equipped item state is inconsistent with its definition")]
    EquipmentIntegrityMismatch,
    #[error("no eligible resource remains for the equipped Pickaxe")]
    NoEligibleResource,
    #[error("player does not exist")]
    PlayerNotFound,
    #[error("Discord snowflake is outside the signed database range")]
    SnowflakeOutOfRange,
    #[error("external request key was reused with different Mining request provenance")]
    IdempotencyConflict,
    #[error("stored Mining operation is not a valid committed receipt")]
    StoredOperationIntegrityMismatch,
    #[error("stored Mining operation RNG root is malformed")]
    InvalidStoredRngRoot,
    #[error(transparent)]
    Cooldown(#[from] ManualActionCooldownError),
    #[error(transparent)]
    Pressure(#[from] MiningPressureStateError),
    #[error(transparent)]
    Geology(#[from] MiningGeologyError),
    #[error(transparent)]
    Capability(#[from] MiningCapabilityError),
    #[error(transparent)]
    Rng(#[from] RngError),
    #[error(transparent)]
    Stack(#[from] StackDeliveryMutationError),
    #[error(transparent)]
    AccountXp(#[from] AccountXpSettlementError),
    #[error(transparent)]
    ActivityXp(#[from] ActivityXpError),
    #[error("action-speed policy failed")]
    ActionSpeed,
    #[error("serialization failed: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("database error: {0}")]
    Database(Box<sqlx::Error>),
}

impl From<sqlx::Error> for ManualMiningError {
    fn from(value: sqlx::Error) -> Self {
        Self::Database(Box::new(value))
    }
}

#[must_use]
pub fn manual_mining_request_hash_v1(depth: MiningDepth) -> [u8; 32] {
    let mut hasher = Hasher::new();
    hasher.update(b"graphite.operation.manual-mining.v1\0");
    hasher.update(&[depth.index()]);
    *hasher.finalize().as_bytes()
}

/// Resolves or commits one manual `/mine` request keyed by `external_request_key`.
///
/// A COMMITTED request replays its stored receipt after validating actor, kind, policy version and
/// the domain-separated request hash. Any error means the caller must drop the transaction: cooldown,
/// pressure, deliveries, progression and the operation row are one atomic unit.
pub async fn commit_manual_mining_request_v1(
    mut tx: Transaction<'_, Postgres>,
    discord_user_id: u64,
    external_request_key: &str,
    depth: MiningDepth,
) -> Result<ManualMiningReceiptV1, ManualMiningError> {
    if depth != MiningDepth::Surface {
        return Err(ManualMiningError::EncounterPhaseUnavailable);
    }
    let actor =
        i64::try_from(discord_user_id).map_err(|_| ManualMiningError::SnowflakeOutOfRange)?;
    let request_hash = manual_mining_request_hash_v1(depth);

    let (operation_id, player_id, root) =
        match lock_operation(&mut tx, actor, external_request_key, &request_hash).await? {
            Resolution::Replay(receipt) => {
                tx.commit().await?;
                return Ok(receipt);
            }
            Resolution::Pending {
                operation_id,
                player_id,
                root,
            } => (operation_id, player_id, root),
        };

    lock_account_xp_settlement_context(&mut tx, operation_id, player_id).await?;
    lock_activity_xp_settlement_context(&mut tx, operation_id, player_id).await?;

    let roll_range = preflight_equipment(&mut tx, player_id).await?;

    let cooldown =
        manual_mine_fish_cooldown_policy(&[]).map_err(|_| ManualMiningError::ActionSpeed)?;
    enforce_and_arm_manual_action_cooldown(
        &mut tx,
        operation_id,
        player_id,
        ManualActionKind::Mine,
        cooldown.cooldown_millis,
    )
    .await?;

    let operation = OperationId::from_uuid(operation_id);
    let pressure = lock_recovered_mining_pressure(&mut tx, player_id, depth).await?;
    let (roll_min, roll_max) = roll_range;
    let span = u64::from(roll_max - roll_min) + 1;
    let roll_count = u8::try_from(
        u64::from(roll_min)
            + DomainRng::derive(root, operation, "mining.manual.v1.roll_count")
                .sample_uniform_below(span)?,
    )
    .map_err(|_| ManualMiningError::EquipmentIntegrityMismatch)?;

    let rows: Vec<_> = mining_pressure_weighted_natural_rows(depth, pressure)?
        .into_iter()
        .filter_map(|row| {
            match mining_pickaxe_allows_resource(EquipmentTier::Wood, row.content_key) {
                Ok(true) => Some(Ok(row)),
                Ok(false) => None,
                Err(error) => Some(Err(error)),
            }
        })
        .collect::<Result<_, _>>()?;
    if rows.is_empty() {
        return Err(ManualMiningError::NoEligibleResource);
    }
    let weights: Vec<u64> = rows.iter().map(|row| row.weight).collect();
    let mut totals: std::collections::BTreeMap<&'static str, i64> =
        std::collections::BTreeMap::new();
    for roll in 0..roll_count {
        let domain = format!("mining.manual.v1.roll.{roll}.resource");
        let index = DomainRng::derive(root, operation, &domain).sample_weighted(&weights)?;
        *totals.entry(rows[index].content_key).or_insert(0) += 1;
    }

    let after = apply_mining_disturbance(
        &mut tx,
        player_id,
        depth,
        physical_block_pressure_contribution(u64::from(roll_count)),
    )
    .await?;

    let drops: Vec<ManualMiningDropV1> = totals
        .into_iter()
        .map(|(content_key, quantity)| ManualMiningDropV1 {
            content_key: content_key.to_owned(),
            quantity,
        })
        .collect();
    for drop in &drops {
        apply_stack_delivery_mutation(
            &mut tx,
            &StackDeliveryMutationRequest {
                operation_id,
                player_id,
                mutation_key: format!("mining:drop:{}", drop.content_key),
                definition_key: drop.content_key.clone(),
                definition_version: STACK_DEFINITION_VERSION,
                quantity: drop.quantity,
                source: "MANUAL_MINING".to_owned(),
                provenance: json!({"activity": "MINING", "mode": "MANUAL", "depth": depth.index()}),
            },
        )
        .await?;
    }

    let base_activity_xp = manual_mining_base_aexp(depth, u64::from(roll_count));
    let provenance = json!({"activity": "MINING", "mode": "MANUAL", "depth": depth.index(), "rolls": roll_count});
    apply_account_xp_settlement(
        &mut tx,
        &AccountXpSettlementRequest {
            operation_id,
            player_id,
            amount: MANUAL_MINING_ACCOUNT_XP_REWARD,
            source: "MANUAL_MINING".to_owned(),
            provenance: provenance.clone(),
        },
    )
    .await?;
    apply_activity_xp_mutation(
        &mut tx,
        &ActivityXpMutationRequest {
            operation_id,
            player_id,
            mutation_key: AEXP_MUTATION_KEY.to_owned(),
            kind: ActivityXpMutationKind::Grant,
            amount: base_activity_xp,
            source: "MANUAL_MINING".to_owned(),
            provenance,
        },
    )
    .await?;

    let receipt = ManualMiningReceiptV1 {
        operation_id,
        player_id,
        depth_index: depth.index(),
        roll_count,
        pressure_before_scaled: pressure.scaled(),
        pressure_after_scaled: after.scaled(),
        drops,
        base_activity_xp,
        cooldown_millis: cooldown.cooldown_millis,
    };
    finalize(&mut tx, &receipt).await?;
    tx.commit().await?;
    Ok(receipt)
}

enum Resolution {
    Replay(ManualMiningReceiptV1),
    Pending {
        operation_id: Uuid,
        player_id: Uuid,
        root: RootSeed,
    },
}

async fn lock_operation(
    tx: &mut Transaction<'_, Postgres>,
    actor: i64,
    key: &str,
    request_hash: &[u8; 32],
) -> Result<Resolution, ManualMiningError> {
    const SELECT: &str = "SELECT id, actor_discord_user_id, player_id, kind, state, policy_version, \
         request_hash, rng_root, result FROM operations WHERE external_request_key = $1 FOR UPDATE";
    let mut row = sqlx::query(SELECT)
        .bind(key)
        .fetch_optional(&mut **tx)
        .await?;
    if row.is_none() {
        let player_id: Uuid = sqlx::query_scalar(
            "SELECT id FROM players WHERE discord_user_id = $1 AND status <> 'DELETED'",
        )
        .bind(actor)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(ManualMiningError::PlayerNotFound)?;
        sqlx::query(
            "INSERT INTO operations (id, external_request_key, actor_discord_user_id, player_id, \
             kind, state, policy_version, request_hash, rng_root) \
             VALUES ($1, $2, $3, $4, $5, 'PENDING', $6, $7, $8) ON CONFLICT (external_request_key) DO NOTHING",
        )
        .bind(OperationId::new().as_uuid())
        .bind(key)
        .bind(actor)
        .bind(player_id)
        .bind(MANUAL_MINING_OPERATION_KIND)
        .bind(MANUAL_MINING_OPERATION_POLICY_VERSION)
        .bind(request_hash.as_slice())
        .bind(RootSeed::generate().as_bytes().as_slice())
        .execute(&mut **tx)
        .await?;
        row = sqlx::query(SELECT)
            .bind(key)
            .fetch_optional(&mut **tx)
            .await?;
    }
    let row = row.ok_or(ManualMiningError::IdempotencyConflict)?;
    let operation_id: Uuid = row.try_get("id")?;
    let stored_player: Option<Uuid> = row.try_get("player_id")?;
    let stored_hash: Vec<u8> = row.try_get("request_hash")?;
    let kind: String = row.try_get("kind")?;
    let policy_version: i32 = row.try_get("policy_version")?;
    let stored_actor: i64 = row.try_get("actor_discord_user_id")?;
    if stored_actor != actor
        || kind != MANUAL_MINING_OPERATION_KIND
        || policy_version != MANUAL_MINING_OPERATION_POLICY_VERSION
        || stored_hash.as_slice() != request_hash.as_slice()
    {
        return Err(ManualMiningError::IdempotencyConflict);
    }
    let player_id = stored_player.ok_or(ManualMiningError::StoredOperationIntegrityMismatch)?;
    let state: String = row.try_get("state")?;
    if state == "COMMITTED" {
        let value: Option<serde_json::Value> = row.try_get("result")?;
        let receipt: ManualMiningReceiptV1 = serde_json::from_value(
            value.ok_or(ManualMiningError::StoredOperationIntegrityMismatch)?,
        )?;
        if receipt.operation_id != operation_id || receipt.player_id != player_id {
            return Err(ManualMiningError::StoredOperationIntegrityMismatch);
        }
        return Ok(Resolution::Replay(receipt));
    }
    if state != "PENDING" {
        return Err(ManualMiningError::StoredOperationIntegrityMismatch);
    }
    let root: Vec<u8> = row.try_get("rng_root")?;
    let bytes: [u8; 32] = root
        .try_into()
        .map_err(|_| ManualMiningError::InvalidStoredRngRoot)?;
    Ok(Resolution::Pending {
        operation_id,
        player_id,
        root: RootSeed::from_bytes(bytes),
    })
}

/// Locks the four required equipment slots and returns the Pickaxe roll range `(min, max)`.
///
/// PROPOSED: the "Armor" requirement is satisfied by at least one equipped armor piece; broken
/// armor is accepted (spec §24: it provides 0 protection and never auto-falls back).
async fn preflight_equipment(
    tx: &mut Transaction<'_, Postgres>,
    player_id: Uuid,
) -> Result<(u8, u8), ManualMiningError> {
    let rows = sqlx::query(
        "SELECT s.slot, i.definition_key, i.definition_version, i.is_starter, i.is_unbreakable, \
                i.is_broken, i.location, d.data \
           FROM equipment_slots s \
           JOIN item_instances i ON i.id = s.item_instance_id AND i.owner_player_id = s.player_id \
           JOIN item_definition_versions d ON d.key = i.definition_key AND d.version = i.definition_version \
          WHERE s.player_id = $1 FOR UPDATE OF s",
    )
    .bind(player_id)
    .fetch_all(&mut **tx)
    .await?;

    let mut pickaxe = None;
    let (mut sword, mut rod, mut armor) = (false, false, false);
    for row in &rows {
        let slot: String = row.try_get("slot")?;
        let location: String = row.try_get("location")?;
        if location != "EQUIPPED" {
            return Err(ManualMiningError::EquipmentIntegrityMismatch);
        }
        let is_broken: bool = row.try_get("is_broken")?;
        let unbreakable: bool = row.try_get("is_unbreakable")?;
        match slot.as_str() {
            "PICKAXE" => {
                let key: String = row.try_get("definition_key")?;
                let starter: bool = row.try_get("is_starter")?;
                if key != STARTER_PICKAXE_KEY || !starter || !unbreakable || is_broken {
                    return Err(ManualMiningError::UnsupportedPickaxe);
                }
                let data: serde_json::Value = row.try_get("data")?;
                let read = |name: &str| {
                    data.get(name)
                        .and_then(serde_json::Value::as_u64)
                        .and_then(|v| u8::try_from(v).ok())
                };
                let (min, max) = read("roll_min")
                    .zip(read("roll_max"))
                    .filter(|(min, max)| *min >= 1 && min <= max)
                    .ok_or(ManualMiningError::EquipmentIntegrityMismatch)?;
                pickaxe = Some((min, max));
            }
            "SWORD" => {
                if is_broken && !unbreakable {
                    return Err(ManualMiningError::BrokenEquipment("Sword"));
                }
                sword = true;
            }
            "FISHING_ROD" => {
                if is_broken && !unbreakable {
                    return Err(ManualMiningError::BrokenEquipment("Fishing Rod"));
                }
                rod = true;
            }
            "ARMOR_HELMET" | "ARMOR_CHEST" | "ARMOR_LEGS" | "ARMOR_BOOTS" => armor = true,
            _ => {}
        }
    }
    if !sword {
        return Err(ManualMiningError::MissingEquipment("Sword"));
    }
    if !rod {
        return Err(ManualMiningError::MissingEquipment("Fishing Rod"));
    }
    if !armor {
        return Err(ManualMiningError::MissingEquipment("Armor"));
    }
    pickaxe.ok_or(ManualMiningError::MissingEquipment("Pickaxe"))
}

async fn finalize(
    tx: &mut Transaction<'_, Postgres>,
    receipt: &ManualMiningReceiptV1,
) -> Result<(), ManualMiningError> {
    let payload = serde_json::to_value(receipt)?;
    sqlx::query(
        "INSERT INTO asset_events (id, operation_id, mutation_key, player_id, event_kind, payload) \
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(OperationId::new().as_uuid())
    .bind(receipt.operation_id)
    .bind(TERMINAL_MUTATION_KEY)
    .bind(receipt.player_id)
    .bind(TERMINAL_EVENT_KIND)
    .bind(payload.clone())
    .execute(&mut **tx)
    .await?;
    let updated = sqlx::query(
        "UPDATE operations SET state = 'COMMITTED', result = $1, committed_at = clock_timestamp() \
         WHERE id = $2 AND player_id = $3 AND state = 'PENDING'",
    )
    .bind(payload.clone())
    .bind(receipt.operation_id)
    .bind(receipt.player_id)
    .execute(&mut **tx)
    .await?;
    if updated.rows_affected() != 1 {
        return Err(ManualMiningError::StoredOperationIntegrityMismatch);
    }
    sqlx::query(
        "INSERT INTO outbox_events (id, operation_id, topic, payload) VALUES ($1, $2, $3, $4) \
         ON CONFLICT (operation_id, topic) DO NOTHING",
    )
    .bind(OperationId::new().as_uuid())
    .bind(receipt.operation_id)
    .bind(TERMINAL_OUTBOX_TOPIC)
    .bind(payload)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_hash_is_domain_separated_per_depth() {
        assert_ne!(
            manual_mining_request_hash_v1(MiningDepth::Surface),
            manual_mining_request_hash_v1(MiningDepth::Shallow)
        );
    }
}
