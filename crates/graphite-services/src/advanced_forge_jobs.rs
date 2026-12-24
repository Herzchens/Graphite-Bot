//! Live advanced Forge (Spec §41, §77.16): Netherite/Graphite components and same-ItemInstance tier
//! promotion Obsidian → Netherite → Graphite.
//!
//! Costs, chances and durations are frozen policy. Nothing is cancellable: Graphite forbids it and
//! the Netherite steps leave it unspecified. The Graphite Layer outcome is drawn once at start.

use blake3::Hasher;
use graphite_core::OperationId;
use graphite_economy::{
    WalletSpendError, WalletSpendRequest, apply_wallet_spend, lock_new_wallet_spend_context,
};
use graphite_items::{
    StackConsumptionMutationError, StackConsumptionMutationRequest, StackDeliveryMutationError,
    StackDeliveryMutationRequest, apply_stack_consumption_mutation, apply_stack_delivery_mutation,
};
use graphite_progression::{
    ActivityXpError, ActivityXpMutationKind, ActivityXpMutationRequest, apply_activity_xp_mutation,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{Postgres, Row, Transaction};
use thiserror::Error;
use uuid::Uuid;

use crate::request_operation::{
    RequestOperationError, RequestResolution, child_operation, close_child_operation,
    finalize_request_operation, lock_request_operation,
};
use crate::soulbind_state::{raise_soulbind_paid_appraisal, soulbind_paid_appraisal};
use crate::{
    AdvancedForgePromotion, AdvancedForgeStackRecipe, CanonicalEquipmentAppraisalError,
    EquipmentAppraisalError, ForgePolicyError, OrdinaryEquipmentEnhancedResolverError,
    SoulBindPolicyError, advanced_forge_promotion_policy, advanced_forge_stack_policy,
    base_equipment_appraisal, compose_canonical_equipment_appraisal,
    lock_owned_ordinary_equipment_enhanced_appraisal, preview_soulbind_top_up,
    project_promoted_durability,
};

const SERVICE_KIND: &str = "ADVANCED_FORGE";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AdvancedForgeAction {
    /// `confirmed = false` only returns the quote.
    Craft {
        recipe: AdvancedForgeStackRecipe,
        confirmed: bool,
    },
    Promote {
        item_id: Uuid,
        confirmed: bool,
    },
    /// Settles the oldest finished job.
    Collect,
}

#[derive(Debug, Error)]
pub enum AdvancedForgeError {
    #[error(
        "needs {money} Money, {activity_xp} AEXP, {inputs}; takes {minutes} min and cannot be cancelled. Add `confirm`"
    )]
    Quote {
        money: i64,
        activity_xp: i64,
        inputs: String,
        minutes: i64,
    },
    #[error("only an ordinary Obsidian or Netherite item in the Tool Locker can be promoted")]
    ItemUnavailable,
    #[error(transparent)]
    Appraisal(#[from] OrdinaryEquipmentEnhancedResolverError),
    #[error(transparent)]
    BaseAppraisal(#[from] EquipmentAppraisalError),
    #[error(transparent)]
    Composition(#[from] CanonicalEquipmentAppraisalError),
    #[error(transparent)]
    SoulBind(#[from] SoulBindPolicyError),
    #[error("no finished advanced Forge job")]
    NothingReady,
    #[error("Discord snowflake is outside the signed database range")]
    SnowflakeOutOfRange,
    #[error(transparent)]
    Operation(#[from] RequestOperationError),
    #[error(transparent)]
    Events(#[from] crate::events::EventError),
    #[error(transparent)]
    Policy(#[from] ForgePolicyError),
    #[error(transparent)]
    Upgrade(#[from] crate::UpgradeLevelStateWriterError),
    #[error(transparent)]
    Wallet(#[from] WalletSpendError),
    #[error(transparent)]
    ActivityXp(#[from] ActivityXpError),
    #[error(transparent)]
    Input(#[from] StackConsumptionMutationError),
    #[error(transparent)]
    Output(#[from] StackDeliveryMutationError),
    #[error("serialization failed: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("database error: {0}")]
    Database(Box<sqlx::Error>),
}

impl From<sqlx::Error> for AdvancedForgeError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(Box::new(error))
    }
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct AdvancedForgeReceiptV1 {
    pub operation_id: Uuid,
    pub player_id: Uuid,
    pub output_key: String,
    /// Set by a start.
    pub ready_at_unix: Option<i64>,
    /// Meaningful on collect: false only for a failed Graphite Layer.
    pub succeeded: bool,
    pub item_instance_id: Option<Uuid>,
}

struct Plan {
    money: i64,
    activity_xp: i64,
    seconds: i64,
    inputs: Vec<(String, i64)>,
    output_key: String,
    item: Option<Uuid>,
    success_numerator: u64,
    success_denominator: u64,
}

pub async fn commit_advanced_forge_request_v1(
    mut tx: Transaction<'_, Postgres>,
    discord_user_id: u64,
    external_request_key: &str,
    action: AdvancedForgeAction,
) -> Result<AdvancedForgeReceiptV1, AdvancedForgeError> {
    let actor =
        i64::try_from(discord_user_id).map_err(|_| AdvancedForgeError::SnowflakeOutOfRange)?;
    let mut hasher = Hasher::new();
    hasher.update(b"graphite:advanced-forge:v1");
    hasher.update(format!("{action:?}").as_bytes());
    let (operation_id, player_id) = match lock_request_operation::<AdvancedForgeReceiptV1>(
        &mut tx,
        actor,
        external_request_key,
        SERVICE_KIND,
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
    let mut receipt = AdvancedForgeReceiptV1 {
        operation_id,
        player_id,
        ..AdvancedForgeReceiptV1::default()
    };
    match action {
        AdvancedForgeAction::Collect => collect(&mut tx, &mut receipt).await?,
        AdvancedForgeAction::Craft { recipe, confirmed } => {
            lock_spender(&mut tx, operation_id, player_id).await?;
            let plan = craft_plan(&mut tx, recipe).await?;
            start(&mut tx, &mut receipt, plan, confirmed).await?;
        }
        AdvancedForgeAction::Promote { item_id, confirmed } => {
            lock_spender(&mut tx, operation_id, player_id).await?;
            let plan = promotion_plan(&mut tx, player_id, item_id).await?;
            start(&mut tx, &mut receipt, plan, confirmed).await?;
        }
    }
    finalize_request_operation(
        &mut tx,
        operation_id,
        player_id,
        "advanced_forge.changed",
        &serde_json::to_value(&receipt)?,
    )
    .await?;
    tx.commit().await?;
    Ok(receipt)
}

/// Lock order: operation -> balance -> progression -> items.
async fn lock_spender(
    tx: &mut Transaction<'_, Postgres>,
    operation_id: Uuid,
    player_id: Uuid,
) -> Result<(), AdvancedForgeError> {
    lock_new_wallet_spend_context(tx, operation_id, player_id).await?;
    sqlx::query("SELECT 1 FROM player_progression WHERE player_id = $1 FOR UPDATE")
        .bind(player_id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

async fn craft_plan(
    tx: &mut Transaction<'_, Postgres>,
    recipe: AdvancedForgeStackRecipe,
) -> Result<Plan, AdvancedForgeError> {
    let policy = advanced_forge_stack_policy(recipe);
    let rows: Vec<(String, i64, String)> = sqlx::query_as(
        "SELECT i.content_key, i.quantity::BIGINT, r.output_content_key FROM active_content_registry a \
           JOIN content_recipes r ON r.policy_version = a.version AND r.recipe_key = $1 \
           JOIN content_recipe_inputs i ON i.policy_version = r.policy_version \
            AND i.recipe_key = r.recipe_key ORDER BY i.sequence",
    )
    .bind(policy.content_recipe_key)
    .fetch_all(&mut **tx)
    .await?;
    let output_key = rows
        .first()
        .map(|row| row.2.clone())
        .ok_or(AdvancedForgeError::ItemUnavailable)?;
    Ok(Plan {
        money: policy.money_cost,
        activity_xp: policy.activity_xp_cost,
        seconds: policy.duration_seconds,
        inputs: rows.into_iter().map(|row| (row.0, row.1)).collect(),
        output_key,
        item: None,
        success_numerator: u64::from(policy.success.numerator()),
        success_denominator: u64::from(policy.success.denominator()),
    })
}

async fn promotion_plan(
    tx: &mut Transaction<'_, Postgres>,
    player_id: Uuid,
    item_id: Uuid,
) -> Result<Plan, AdvancedForgeError> {
    let key: String = sqlx::query_scalar(
        "SELECT i.definition_key FROM item_instances i \
          WHERE i.id = $1 AND i.owner_player_id = $2 AND i.location = 'TOOL_LOCKER' \
            AND NOT i.is_starter \
          FOR UPDATE OF i",
    )
    .bind(item_id)
    .bind(player_id)
    .fetch_optional(&mut **tx)
    .await?
    .filter(|key: &String| key.starts_with("equipment."))
    .ok_or(AdvancedForgeError::ItemUnavailable)?;
    let (promotion, output_key) = if key.contains("obsidian") {
        (
            AdvancedForgePromotion::ObsidianToNetherite,
            key.replace("obsidian", "netherite"),
        )
    } else if key.contains("netherite") {
        (
            AdvancedForgePromotion::NetheriteToGraphite,
            key.replace("netherite", "graphite"),
        )
    } else {
        return Err(AdvancedForgeError::ItemUnavailable);
    };
    let policy = advanced_forge_promotion_policy(promotion);
    let mut money = policy.money_cost;
    let enhanced = lock_owned_ordinary_equipment_enhanced_appraisal(tx, player_id, item_id).await?;
    if let Some(paid) =
        soulbind_paid_appraisal(tx, item_id, enhanced.enhanced_canonical_appraisal).await?
    {
        // The promotion raises appraisal, so the top-up is charged with the confirmation (§41.2).
        let promoted = compose_canonical_equipment_appraisal(
            base_equipment_appraisal(policy.to_tier, enhanced.recraft.slot, None)?,
            enhanced.recraft.creation_roll,
            enhanced.recraft.upgrade_level,
            enhanced.embedded_enchant_value,
        )?
        .enhanced_canonical_appraisal;
        money += preview_soulbind_top_up(paid, promoted)?.money_charge;
        // An unconfirmed quote rolls this back.
        raise_soulbind_paid_appraisal(tx, item_id, promoted).await?;
    }
    Ok(Plan {
        money,
        activity_xp: policy.activity_xp_cost,
        seconds: policy.duration_seconds,
        inputs: vec![(
            policy.required_component_content_key.to_owned(),
            policy.required_component_quantity,
        )],
        output_key,
        item: Some(item_id),
        success_numerator: 1,
        success_denominator: 1,
    })
}

async fn start(
    tx: &mut Transaction<'_, Postgres>,
    receipt: &mut AdvancedForgeReceiptV1,
    plan: Plan,
    confirmed: bool,
) -> Result<(), AdvancedForgeError> {
    // A job-speed event in force now stays with this job.
    let seconds = crate::events::job_duration(tx, plan.seconds).await?;
    if !confirmed {
        return Err(AdvancedForgeError::Quote {
            money: plan.money,
            activity_xp: plan.activity_xp,
            inputs: plan
                .inputs
                .iter()
                .map(|(key, quantity)| format!("{quantity} x {key}"))
                .collect::<Vec<_>>()
                .join(", "),
            minutes: seconds / 60,
        });
    }
    let (operation_id, player_id) = (receipt.operation_id, receipt.player_id);
    let provenance = json!({"output": plan.output_key});
    apply_wallet_spend(
        tx,
        &WalletSpendRequest {
            operation_id,
            player_id,
            amount: plan.money,
            source: SERVICE_KIND.to_owned(),
            provenance: provenance.clone(),
        },
    )
    .await?;
    apply_activity_xp_mutation(
        tx,
        &ActivityXpMutationRequest {
            operation_id,
            player_id,
            mutation_key: "advanced-forge:aexp".to_owned(),
            kind: ActivityXpMutationKind::Spend,
            amount: plan.activity_xp,
            source: SERVICE_KIND.to_owned(),
            provenance: provenance.clone(),
        },
    )
    .await?;
    for (key, quantity) in &plan.inputs {
        apply_stack_consumption_mutation(
            tx,
            &StackConsumptionMutationRequest {
                operation_id,
                player_id,
                mutation_key: format!("advanced-forge:{key}"),
                definition_key: key.clone(),
                definition_version: 1,
                quantity: *quantity,
                source: SERVICE_KIND.to_owned(),
                provenance: provenance.clone(),
            },
        )
        .await?;
    }
    if let Some(item) = plan.item {
        sqlx::query("UPDATE item_instances SET location = 'JOB_RESERVATION' WHERE id = $1")
            .bind(item)
            .execute(&mut **tx)
            .await?;
    }
    let rng_root: Vec<u8> = sqlx::query_scalar("SELECT rng_root FROM operations WHERE id = $1")
        .bind(operation_id)
        .fetch_one(&mut **tx)
        .await?;
    let succeeded = draw(&rng_root, plan.success_numerator, plan.success_denominator);
    let job_id = OperationId::new().as_uuid();
    sqlx::query(
        "INSERT INTO service_jobs (id, operation_id, player_id, service_kind, policy_version, state) \
         VALUES ($1, $2, $3, $4, 1, 'RUNNING')",
    )
    .bind(job_id)
    .bind(operation_id)
    .bind(player_id)
    .bind(SERVICE_KIND)
    .execute(&mut **tx)
    .await?;
    let ready: i64 = sqlx::query_scalar(
        "INSERT INTO advanced_forge_jobs (job_id, output_key, item_instance_id, succeeded, ready_at) \
         VALUES ($1, $2, $3, $4, now() + make_interval(secs => $5)) \
         RETURNING EXTRACT(EPOCH FROM ready_at)::BIGINT",
    )
    .bind(job_id)
    .bind(&plan.output_key)
    .bind(plan.item)
    .bind(succeeded)
    .bind(seconds as f64)
    .fetch_one(&mut **tx)
    .await?;
    receipt.output_key = plan.output_key;
    receipt.ready_at_unix = Some(ready);
    receipt.item_instance_id = plan.item;
    Ok(())
}

/// Exact uniform draw (rejection sampling) from the start operation's RNG root.
fn draw(rng_root: &[u8], numerator: u64, denominator: u64) -> bool {
    let mut hasher = Hasher::new();
    hasher.update(b"graphite:advanced-forge:outcome:v1");
    hasher.update(rng_root);
    let mut stream = hasher.finalize_xof();
    let limit = u64::MAX - u64::MAX % denominator;
    loop {
        let mut bytes = [0_u8; 8];
        stream.fill(&mut bytes);
        let value = u64::from_le_bytes(bytes);
        if value < limit {
            return value % denominator < numerator;
        }
    }
}

async fn collect(
    tx: &mut Transaction<'_, Postgres>,
    receipt: &mut AdvancedForgeReceiptV1,
) -> Result<(), AdvancedForgeError> {
    // The player row serializes this player's settlements.
    sqlx::query("SELECT 1 FROM players WHERE id = $1 FOR NO KEY UPDATE")
        .bind(receipt.player_id)
        .execute(&mut **tx)
        .await?;
    let job = sqlx::query(
        "SELECT j.id, a.output_key, a.item_instance_id, a.succeeded FROM service_jobs j \
           JOIN advanced_forge_jobs a ON a.job_id = j.id \
          WHERE j.player_id = $1 AND j.service_kind = $2 AND j.state = 'RUNNING' \
            AND a.ready_at <= now() ORDER BY a.ready_at, j.id LIMIT 1 FOR UPDATE OF j",
    )
    .bind(receipt.player_id)
    .bind(SERVICE_KIND)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(AdvancedForgeError::NothingReady)?;
    let job_id: Uuid = job.try_get("id")?;
    receipt.output_key = job.try_get("output_key")?;
    receipt.item_instance_id = job.try_get("item_instance_id")?;
    receipt.succeeded = job.try_get("succeeded")?;

    if let Some(item) = receipt.item_instance_id {
        let old = sqlx::query(
            "SELECT i.current_durability, i.max_durability, \
                    (d.data->>'ordinary_durability')::BIGINT AS promoted_max, d.category, \
                    (SELECT LEAST(x.upgrade_level, 1000)::BIGINT \
                       FROM item_instance_equipment_structural_state x \
                      WHERE x.item_instance_id = i.id) AS upgrade_level \
               FROM item_instances i, item_definition_versions d \
              WHERE i.id = $1 AND i.location = 'JOB_RESERVATION' AND d.key = $2 AND d.version = 1 \
              FOR UPDATE OF i",
        )
        .bind(item)
        .bind(&receipt.output_key)
        .fetch_one(&mut **tx)
        .await?;
        let mut promoted_max: i64 = old.try_get("promoted_max")?;
        // Armor's Integrity carries its +N, which a promotion keeps.
        if old.try_get::<String, _>("category")? == "ARMOR" {
            let level: Option<i64> = old.try_get("upgrade_level")?;
            promoted_max = crate::upgrade_state_writer::upgraded_armor_integrity(
                promoted_max,
                u64::try_from(level.unwrap_or(0)).unwrap_or(0),
            )?;
        }
        let current = project_promoted_durability(
            old.try_get("current_durability")?,
            old.try_get("max_durability")?,
            promoted_max,
        )?;
        sqlx::query(
            "UPDATE item_instances SET definition_key = $2, definition_version = 1, \
             current_durability = $3, max_durability = $4, location = 'TOOL_LOCKER' WHERE id = $1",
        )
        .bind(item)
        .bind(&receipt.output_key)
        .bind(current)
        .bind(promoted_max)
        .execute(&mut **tx)
        .await?;
    } else if receipt.succeeded {
        let child = child_operation(
            tx,
            receipt.player_id,
            "ADVANCED_FORGE_OUTPUT",
            &format!("advanced-forge:{job_id}"),
        )
        .await?;
        apply_stack_delivery_mutation(
            tx,
            &StackDeliveryMutationRequest {
                operation_id: child,
                player_id: receipt.player_id,
                mutation_key: "advanced-forge:delivery".to_owned(),
                definition_key: receipt.output_key.clone(),
                definition_version: 1,
                quantity: 1,
                source: SERVICE_KIND.to_owned(),
                provenance: json!({"job_id": job_id}),
            },
        )
        .await?;
        close_child_operation(tx, child, receipt.player_id, "advanced_forge.delivered").await?;
    }
    sqlx::query("UPDATE service_jobs SET state = 'COMPLETED', updated_at = now() WHERE id = $1")
        .bind(job_id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}
