//! Presentation-neutral summary of a committed manual Fishing cast for adapters.
//!
//! The summary only reads fields of the already-committed typed receipt; it never decides or
//! mutates gameplay. Receipts of the retired single-modifier owners stay replayable but are not
//! summarized (`None`), so adapters fall back to a neutral "already committed" reply.

use uuid::Uuid;

use crate::{
    FishingArea, FishingFishInstanceDeliveryReceiptV1, ManualFishingModifierTerminalOutcomeV1,
    ManualFishingProgressionSettlementReceiptV1, ManualFishingStarterBaseTerminalOutcomeV1,
    ManualFishingSupportedTerminalReceiptV1, ManualFishingUnmodifiedOrdinaryTerminalOutcomeV1,
    manual_fishing_rod_cooldown_v3,
};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ManualFishingCastSummaryFishV1 {
    pub species: String,
    pub rarity: String,
    pub weight_grams: i64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ManualFishingCastSummaryOutcomeV1 {
    Fish(Vec<ManualFishingCastSummaryFishV1>),
    NonFish { payload_count: usize },
    Books { count: usize },
    LineBroken,
    OverCapEscaped,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ManualFishingCastSummaryV1 {
    pub operation_id: Uuid,
    pub area: FishingArea,
    pub outcome: ManualFishingCastSummaryOutcomeV1,
    /// Account XP granted by the cast (zero for outcomes that earn none).
    pub account_xp_granted: i64,
    /// Activity EXP granted by the cast, event and Rebirth bonuses included.
    pub activity_xp_granted: i64,
    pub cooldown_millis: u32,
    pub mending_restored_durability: Option<i64>,
}

fn fish_rows(
    deliveries: &[FishingFishInstanceDeliveryReceiptV1],
) -> ManualFishingCastSummaryOutcomeV1 {
    ManualFishingCastSummaryOutcomeV1::Fish(
        deliveries
            .iter()
            .map(|delivery| ManualFishingCastSummaryFishV1 {
                species: format!("{:?}", delivery.species),
                rarity: format!("{:?}", delivery.rarity),
                weight_grams: delivery.catch_weight_grams,
            })
            .collect(),
    )
}

fn xp(progression: &ManualFishingProgressionSettlementReceiptV1) -> (i64, i64) {
    (
        progression.account_xp.granted_xp,
        progression.activity_xp.amount,
    )
}

impl ManualFishingSupportedTerminalReceiptV1 {
    /// Adapter-facing summary, or `None` for receipts of retired single-modifier owners.
    #[must_use]
    pub fn summary(&self) -> Option<ManualFishingCastSummaryV1> {
        let unmodified = |event_speed_bp| {
            manual_fishing_rod_cooldown_v3(None, false, event_speed_bp)
                .map(|policy| policy.cooldown_millis)
                .ok()
        };
        let (operation_id, area, outcome, xp_pair, cooldown, mending) = match self {
            Self::StarterBase(receipt) => {
                let (outcome, xp_pair) = match &receipt.outcome {
                    ManualFishingStarterBaseTerminalOutcomeV1::Fish {
                        delivery,
                        progression,
                    } => (fish_rows(std::slice::from_ref(delivery)), xp(progression)),
                    ManualFishingStarterBaseTerminalOutcomeV1::NonFish {
                        delivery,
                        progression,
                    } => (
                        ManualFishingCastSummaryOutcomeV1::NonFish {
                            payload_count: delivery.deliveries.len(),
                        },
                        xp(progression),
                    ),
                    ManualFishingStarterBaseTerminalOutcomeV1::Book {
                        deliveries,
                        progression,
                    } => (
                        ManualFishingCastSummaryOutcomeV1::Books {
                            count: deliveries.len(),
                        },
                        xp(progression),
                    ),
                };
                (
                    receipt.operation_id,
                    receipt.area,
                    outcome,
                    xp_pair,
                    unmodified(receipt.event_speed_bp)?,
                    None,
                )
            }
            Self::UnmodifiedOrdinary(receipt) => {
                let (outcome, xp_pair) = match &receipt.outcome {
                    ManualFishingUnmodifiedOrdinaryTerminalOutcomeV1::Fish {
                        delivery,
                        progression,
                        ..
                    } => (fish_rows(std::slice::from_ref(delivery)), xp(progression)),
                    ManualFishingUnmodifiedOrdinaryTerminalOutcomeV1::NonFish {
                        delivery,
                        progression,
                        ..
                    } => (
                        ManualFishingCastSummaryOutcomeV1::NonFish {
                            payload_count: delivery.deliveries.len(),
                        },
                        xp(progression),
                    ),
                    ManualFishingUnmodifiedOrdinaryTerminalOutcomeV1::Book {
                        deliveries,
                        progression,
                        ..
                    } => (
                        ManualFishingCastSummaryOutcomeV1::Books {
                            count: deliveries.len(),
                        },
                        xp(progression),
                    ),
                    ManualFishingUnmodifiedOrdinaryTerminalOutcomeV1::LineBroken { .. } => {
                        (ManualFishingCastSummaryOutcomeV1::LineBroken, (0, 0))
                    }
                    ManualFishingUnmodifiedOrdinaryTerminalOutcomeV1::OverCapEscaped { .. } => {
                        (ManualFishingCastSummaryOutcomeV1::OverCapEscaped, (0, 0))
                    }
                };
                (
                    receipt.operation_id,
                    receipt.area,
                    outcome,
                    xp_pair,
                    unmodified(receipt.event_speed_bp)?,
                    None,
                )
            }
            Self::Composed(receipt) => {
                let (outcome, xp_pair) = match &receipt.outcome {
                    ManualFishingModifierTerminalOutcomeV1::Fish {
                        deliveries,
                        progression,
                        ..
                    } => (fish_rows(deliveries), xp(progression)),
                    ManualFishingModifierTerminalOutcomeV1::NonFish {
                        delivery,
                        progression,
                        ..
                    } => (
                        ManualFishingCastSummaryOutcomeV1::NonFish {
                            payload_count: delivery.deliveries.len(),
                        },
                        xp(progression),
                    ),
                    ManualFishingModifierTerminalOutcomeV1::Book {
                        deliveries,
                        progression,
                        ..
                    } => (
                        ManualFishingCastSummaryOutcomeV1::Books {
                            count: deliveries.len(),
                        },
                        xp(progression),
                    ),
                    ManualFishingModifierTerminalOutcomeV1::LineBroken { .. } => {
                        (ManualFishingCastSummaryOutcomeV1::LineBroken, (0, 0))
                    }
                    ManualFishingModifierTerminalOutcomeV1::OverCapEscaped { .. } => {
                        (ManualFishingCastSummaryOutcomeV1::OverCapEscaped, (0, 0))
                    }
                };
                (
                    receipt.operation_id,
                    receipt.area,
                    outcome,
                    xp_pair,
                    receipt.cooldown_millis,
                    receipt.mending.as_ref(),
                )
            }
            _ => return None,
        };
        Some(ManualFishingCastSummaryV1 {
            operation_id,
            area,
            outcome,
            account_xp_granted: xp_pair.0,
            activity_xp_granted: xp_pair.1,
            cooldown_millis: cooldown,
            mending_restored_durability: mending
                .map(|receipt| i64::from(receipt.durability_restored)),
        })
    }
}
