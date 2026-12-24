//! Estimated Net Worth (Spec economy §6): Money, including Money in trade escrow, plus the canonical
//! system appraisal of everything owned. Player Market prices never count.
//!
//! PROPOSED: a machine is worth what its unlock and levels cost, starter gear is worth nothing, and a
//! debt (liability) is subtracted.

use serde_json::Value;
use sqlx::PgPool;
use thiserror::Error;
use uuid::Uuid;

use crate::{
    AutomationTrack, CanonicalEnchant, EnchantAppraisalError, Machine,
    OrdinaryEquipmentEnhancedResolverError, canonical_book_appraisal, enchant_catalog_policy,
    lock_owned_ordinary_equipment_enhanced_appraisal,
};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct NetWorth {
    pub money: i64,
    /// Stacks, fish, books, equipment and machines.
    pub assets: i64,
}

impl NetWorth {
    #[must_use]
    pub const fn total(self) -> i64 {
        self.money.saturating_add(self.assets)
    }
}

#[derive(Debug, Error)]
pub enum NetWorthError {
    #[error("your account does not exist")]
    PlayerNotFound,
    #[error("Discord snowflake is outside the signed database range")]
    SnowflakeOutOfRange,
    #[error(transparent)]
    Equipment(#[from] OrdinaryEquipmentEnhancedResolverError),
    #[error(transparent)]
    Book(#[from] EnchantAppraisalError),
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),
}

pub async fn estimated_net_worth_v1(
    pool: &PgPool,
    discord_user_id: u64,
) -> Result<NetWorth, NetWorthError> {
    let actor = i64::try_from(discord_user_id).map_err(|_| NetWorthError::SnowflakeOutOfRange)?;
    // One snapshot for every query, so a sale in between cannot count twice. Nothing is written: the
    // transaction only exists for the snapshot and the locks of the appraisal reader.
    let mut tx = pool.begin().await?;
    let (player_id, money): (Uuid, i64) = sqlx::query_as(
        "SELECT p.id, b.wallet + b.bank - b.liability + COALESCE( \
                  (SELECT SUM(o.money) FROM trade_offers o JOIN trade_sessions t ON t.id = o.session_id \
                    WHERE t.state = 'OPEN' AND o.locked AND o.player_id = p.id \
                      AND p.id IN (t.initiator_id, t.partner_id)), 0)::BIGINT \
           FROM players p JOIN player_balances b ON b.player_id = p.id \
          WHERE p.discord_user_id = $1 AND p.status <> 'DELETED'",
    )
    .bind(actor)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(NetWorthError::PlayerNotFound)?;
    // Stacks and listings at the active registry's appraisal, fish at the value fixed when caught.
    let mut assets: i64 = sqlx::query_scalar(
        "SELECT (COALESCE((SELECT SUM(s.quantity * e.canonical_appraisal) \
                   FROM (SELECT definition_key, quantity FROM item_stacks WHERE player_id = $1 \
                         UNION ALL \
                         SELECT definition_key, quantity FROM catch_lots \
                          WHERE player_id = $1 AND location = 'CATCH_BAG' \
                         UNION ALL \
                         SELECT definition_key, quantity_remaining FROM market_listings \
                          WHERE seller_id = $1 AND state = 'ACTIVE' \
                         UNION ALL \
                         SELECT i.definition_key, i.quantity FROM trade_offer_items i \
                           JOIN trade_offers o ON o.session_id = i.session_id AND o.player_id = i.player_id \
                           JOIN trade_sessions t ON t.id = i.session_id \
                          WHERE i.player_id = $1 AND t.state = 'OPEN' AND o.locked) s \
                   JOIN active_content_registry a ON TRUE \
                   JOIN npc_price_entries e ON e.policy_version = a.version \
                        AND e.content_key = s.definition_key), 0) \
               + COALESCE((SELECT SUM((state->>'npc_value_money')::BIGINT) FROM item_instances \
                   WHERE owner_player_id = $1 AND location IN ('CATCH_BAG', 'AQUARIUM')), 0))::BIGINT",
    )
    .bind(player_id)
    .fetch_one(&mut *tx)
    .await?;
    let books: Vec<(String, i16)> = sqlx::query_as(
        "SELECT b.enchant_key, b.level FROM item_instances i \
           JOIN item_instance_finished_enchant_books b ON b.item_instance_id = i.id \
          WHERE i.owner_player_id = $1 AND i.location <> 'DESTROYED'",
    )
    .bind(player_id)
    .fetch_all(&mut *tx)
    .await?;
    for (key, level) in books {
        if let (Some(enchant), Ok(level)) = (
            CanonicalEnchant::from_persisted_key(&key),
            u8::try_from(level),
        ) {
            let class = enchant_catalog_policy(enchant).appraisal_class;
            assets = assets.saturating_add(canonical_book_appraisal(class, level)?.value);
        }
    }
    let gear: Vec<Uuid> = sqlx::query_scalar(
        "SELECT i.id FROM item_instances i \
           JOIN item_instance_equipment_structural_state x ON x.item_instance_id = i.id \
          WHERE i.owner_player_id = $1 AND NOT i.is_starter \
            AND i.location NOT IN ('DESTROYED', 'TRASH_RECOVERY') \
          ORDER BY i.id",
    )
    .bind(player_id)
    .fetch_all(&mut *tx)
    .await?;
    for item in gear {
        let appraisal =
            lock_owned_ordinary_equipment_enhanced_appraisal(&mut tx, player_id, item).await?;
        assets = assets.saturating_add(appraisal.enhanced_canonical_appraisal);
    }
    let machines: Vec<(String, Value)> =
        sqlx::query_as("SELECT machine, levels FROM automation_machines WHERE player_id = $1")
            .bind(player_id)
            .fetch_all(&mut *tx)
            .await?;
    for (code, levels) in machines {
        let Some(machine) = [Machine::Miner, Machine::Fisher]
            .into_iter()
            .find(|machine| machine.code() == code)
        else {
            continue;
        };
        assets = assets.saturating_add(machine.unlock_cost());
        for track in machine.tracks() {
            assets = assets.saturating_add(track_cost(*track, &levels));
        }
    }
    tx.rollback().await?;
    Ok(NetWorth { money, assets })
}

fn track_cost(track: AutomationTrack, levels: &Value) -> i64 {
    let level = levels
        .get(track.code())
        .and_then(Value::as_u64)
        .and_then(|level| u16::try_from(level).ok())
        .unwrap_or(0);
    (1..=level)
        .filter_map(|level| track.level_cost(level))
        .fold(0, i64::saturating_add)
}
