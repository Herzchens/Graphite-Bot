//! What has been done to a piece of gear, for the lists and pages that show it.

use std::collections::HashMap;

use sqlx::PgPool;
use uuid::Uuid;

use crate::{CanonicalEnchant, EnchantSlotFamily, enchant_placement_policy};

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct GearDetailsV1 {
    pub upgrade_level: i64,
    /// Creation Roll in basis points.
    pub creation_roll_bp: i64,
    /// By name.
    pub enchants: Vec<(CanonicalEnchant, i16)>,
    pub normal_slots: i16,
    pub special_slots: i16,
    pub is_soulbound: bool,
}

impl GearDetailsV1 {
    /// How many of its enchants sit in slots of this family.
    #[must_use]
    pub fn occupied(&self, family: EnchantSlotFamily) -> usize {
        self.enchants
            .iter()
            .filter(|(enchant, _)| enchant_placement_policy(*enchant).slot_family == family)
            .count()
    }
}

/// The details of those items that are gear. The caller has checked who may see them.
pub async fn gear_details_v1(
    pool: &PgPool,
    items: &[Uuid],
) -> Result<HashMap<Uuid, GearDetailsV1>, sqlx::Error> {
    let rows: Vec<(Uuid, i64, i64, i16, i16, bool)> = sqlx::query_as(
        "SELECT x.item_instance_id, x.upgrade_level::BIGINT, \
                trunc(x.creation_roll_numerator * 10000 / x.creation_roll_denominator)::BIGINT, \
                x.normal_enchant_slot_capacity, x.special_enchant_slot_capacity, \
                COALESCE(s.is_soulbound, FALSE) \
           FROM item_instance_equipment_structural_state x \
           LEFT JOIN item_instance_soulbind_state s ON s.item_instance_id = x.item_instance_id \
          WHERE x.item_instance_id = ANY($1)",
    )
    .bind(items)
    .fetch_all(pool)
    .await?;
    let mut details: HashMap<Uuid, GearDetailsV1> = rows
        .into_iter()
        .map(|(item, level, roll, normal, special, bound)| {
            let details = GearDetailsV1 {
                upgrade_level: level,
                creation_roll_bp: roll,
                enchants: Vec::new(),
                normal_slots: normal,
                special_slots: special,
                is_soulbound: bound,
            };
            (item, details)
        })
        .collect();
    let enchants: Vec<(Uuid, String, i16)> = sqlx::query_as(
        "SELECT item_instance_id, enchant_key, level FROM item_instance_embedded_enchants \
          WHERE item_instance_id = ANY($1) ORDER BY enchant_key",
    )
    .bind(items)
    .fetch_all(pool)
    .await?;
    for (item, key, level) in enchants {
        if let (Some(details), Some(enchant)) = (
            details.get_mut(&item),
            CanonicalEnchant::from_persisted_key(&key),
        ) {
            details.enchants.push((enchant, level));
        }
    }
    Ok(details)
}
