//! Composed manual Fishing pipeline for rods that combine several modifiers.
//!
//! Every modifier acts on its own independently pinned stage (branch weights, quantity,
//! capability, over-cap, wear, cooldown), and every stochastic stage draws from its own RNG
//! domain, so the stages compose without a new gameplay rule. The owner only sequences those
//! existing, individually frozen kernels from the locked [`ManualFishingLoadoutV1`].

use super::*;
use crate::ManualFishingLoadoutV1;
use crate::fishing_mending::apply_manual_fishing_mending_v1;
use crate::fishing_terminal::finalize_manual_fishing_composed_v1;
use crate::fishing_unmodified_line_stage::resolve_manual_composed_line_stage_v1;
use crate::{
    manual_fishing_rod_cooldown_v3, preview_manual_fishing_fish_candidate_v2,
    resolve_manual_fishing_leveled_branch_v2, resolve_manual_fishing_unbreaking_wear_v2,
};

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PendingManualFishingComposedSelectedOutcomeV1 {
    LandedFish {
        multicatch_count: Option<ManualFishingMulticatchCountV1>,
        school_quantity: Option<ManualFishingSchoolBaitQuantityV1>,
        deliveries: Vec<FishingFishInstanceDeliveryReceiptV1>,
        progression: ManualFishingProgressionSettlementReceiptV1,
        durability: AppliedFishingRodDurabilityState,
    },
    NonFish {
        staged: PendingManualFishingNonFishReceiptV1,
        durability: AppliedFishingRodDurabilityState,
    },
    LineBroken {
        multicatch_count: Option<ManualFishingMulticatchCountV1>,
        school_quantity: Option<ManualFishingSchoolBaitQuantityV1>,
        durability: AppliedFishingRodDurabilityState,
    },
    OverCapEscaped {
        multicatch_count: Option<ManualFishingMulticatchCountV1>,
        school_quantity: Option<ManualFishingSchoolBaitQuantityV1>,
        durability: AppliedFishingRodDurabilityState,
    },
    DirectBook {
        staged: PendingManualFishingDirectBookReceiptV1,
        durability: AppliedFishingRodDurabilityState,
    },
}

/// Pure, already-resolved Fish-branch quantity and capability stages of a composed cast.
#[derive(Clone, Debug)]
pub struct ManualFishingComposedFishPlanV1 {
    pub multicatch_count: Option<ManualFishingMulticatchCountV1>,
    pub school_quantity: Option<ManualFishingSchoolBaitQuantityV1>,
    pub candidates: Vec<FishingFishInstanceDeliveryRequestV1>,
    pub capability: ManualFishingUnmodifiedCapabilityPreviewV1,
    pub line_stage: ManualFishingUnmodifiedLineStageV1,
}

impl PendingManualFishingCastV1<'_> {
    /// Derives the typed loadout from the locked Rod snapshot and the consumed-bait settlement.
    pub fn composed_loadout_v1(
        &self,
    ) -> Result<ManualFishingLoadoutV1, ManualFishingCastOwnerError> {
        let consumed = self
            .bait
            .plan
            .entries
            .iter()
            .filter(|entry| entry.action == FishingBaitCastConsumptionAction::ConsumeForCast)
            .map(|entry| entry.bait)
            .collect::<Vec<_>>();
        let loadout = ManualFishingLoadoutV1::from_locked_state(
            self.preflight.rod.kind,
            self.preflight
                .rod
                .embedded_enchants
                .iter()
                .map(|state| (state.enchant, state.level)),
            consumed,
        )?;
        Ok(ManualFishingLoadoutV1 {
            upgrade_level: self.preflight.rod.upgrade_level,
            ..loadout
        })
    }

    /// Exact manual cooldown of the composed loadout (Lure X shortens it through the shared bucket).
    pub fn composed_cooldown_v1(
        &self,
        loadout: ManualFishingLoadoutV1,
    ) -> Result<ManualMineFishCooldownPolicy, ManualFishingCastOwnerError> {
        Ok(manual_fishing_rod_cooldown_v3(
            loadout.lure,
            loadout.gold_rod,
            self.event_speed_bp,
        )?)
    }

    /// Treasure X reweights the outer branch; every other modifier keeps the frozen base weights.
    pub fn preview_composed_base_branch_v1(
        &self,
        loadout: ManualFishingLoadoutV1,
    ) -> Result<FishingCatchBranch, ManualFishingCastOwnerError> {
        Ok(resolve_manual_fishing_leveled_branch_v2(
            self.preflight.rng,
            loadout.treasure,
            loadout.luck_of_the_sea,
            loadout.treasure_bait,
            loadout.gold_rod,
        )?)
    }

    /// Resolves quantity (Multicatch, then School Bait on the Multicatch count), candidates,
    /// composed capability and the first ordered line stage for a Fish branch.
    pub fn preview_composed_fish_plan_v1(
        &self,
        loadout: ManualFishingLoadoutV1,
    ) -> Result<ManualFishingComposedFishPlanV1, ManualFishingCastOwnerError> {
        let multicatch_count = loadout
            .multicatch
            .map(|level| resolve_manual_fishing_multicatch_count_v1(self.preflight.rng, level))
            .transpose()?;
        let base_count = multicatch_count.map_or(1, |count| count.fish_count);
        let school_quantity = loadout
            .school_bait
            .then(|| resolve_manual_fishing_school_bait_quantity_v1(self.preflight.rng, base_count))
            .transpose()?;
        let final_count =
            school_quantity.map_or(base_count, |quantity| quantity.quantity.final_fish_count());
        let mut candidates = Vec::with_capacity(usize::from(final_count));
        for fish_slot in 0..final_count {
            candidates.push(preview_manual_fishing_fish_candidate_v2(
                self.preflight.rng,
                self.preflight.area_access.area,
                fish_slot,
                loadout.luck_of_the_sea,
                loadout.rare_bait,
                loadout.quality_bait,
                loadout.luck,
                loadout.gold_rod,
            )?);
        }
        let numeric = candidates
            .iter()
            .map(|candidate| candidate.numeric)
            .collect::<Vec<_>>();
        let capability = preview_manual_composed_fish_capability_v1(
            self.preflight.area_access.area,
            self.preflight.rod.kind,
            &numeric,
            loadout.strengthen,
            loadout.sturdy_bait,
            loadout.sharp_hook,
            loadout.upgrade_level,
        )?;
        let line_stage = resolve_manual_composed_line_stage_v1(
            self.preflight.rng,
            capability,
            loadout.sturdy_bait,
        )?;
        Ok(ManualFishingComposedFishPlanV1 {
            multicatch_count,
            school_quantity,
            candidates,
            capability,
            line_stage,
        })
    }

    async fn stage_composed_rod_durability_v1(
        &mut self,
        loadout: ManualFishingLoadoutV1,
        line_broken: bool,
    ) -> Result<AppliedFishingRodDurabilityState, ManualFishingCastOwnerError> {
        if let Some(staged) = &self.staged_durability {
            return Ok(staged.applied.clone());
        }
        let resolution = if line_broken {
            FishingRodDurabilityResolution::LineBreak
        } else {
            let prevented = match loadout.unbreaking {
                Some(level) => {
                    resolve_manual_fishing_unbreaking_wear_v2(self.preflight.rng, level)?.prevented
                }
                None => false,
            };
            FishingRodDurabilityResolution::CompletedCastAttempt {
                ordinary_event_prevented_by_unbreaking: prevented,
            }
        };
        let receipt = apply_operation_fishing_rod_durability_v1(
            &mut self.tx,
            self.preflight.operation_id,
            self.preflight.player_id,
            self.preflight.area_access.area,
            self.preflight.rod.current_durability,
            resolution,
        )
        .await?;
        let applied = receipt.applied.clone();
        self.staged_durability = Some(receipt);
        Ok(applied)
    }

    /// Manual Mending I runs after the cast's wear event and Activity EXP grant, and only for
    /// outcomes that earned Activity EXP.
    async fn stage_composed_mending_v1(
        &mut self,
        loadout: ManualFishingLoadoutV1,
        durability: &AppliedFishingRodDurabilityState,
        newly_earned_aexp: i64,
    ) -> Result<(), ManualFishingCastOwnerError> {
        if !loadout.mending || self.staged_mending.is_some() {
            return Ok(());
        }
        self.staged_mending = apply_manual_fishing_mending_v1(
            &mut self.tx,
            self.preflight.operation_id,
            self.preflight.player_id,
            durability,
            newly_earned_aexp,
        )
        .await?;
        Ok(())
    }

    async fn stage_composed_landed_fish_v1(
        &mut self,
        loadout: ManualFishingLoadoutV1,
        plan: ManualFishingComposedFishPlanV1,
    ) -> Result<PendingManualFishingComposedSelectedOutcomeV1, ManualFishingCastOwnerError> {
        let mut deliveries = Vec::with_capacity(plan.candidates.len());
        for request in plan.candidates {
            deliveries.push(
                deliver_fishing_fish_instance_v1(
                    &mut self.tx,
                    self.preflight.operation_id,
                    self.preflight.player_id,
                    request,
                )
                .await?,
            );
        }
        let landed_rarities = deliveries.iter().map(|delivery| delivery.rarity).collect();
        let progression = settle_manual_fishing_successful_progression_v1(
            &mut self.tx,
            self.preflight.operation_id,
            self.preflight.player_id,
            &ManualFishingSuccessfulProgressionOutcomeV1::Fish { landed_rarities },
        )
        .await?;
        let durability = self
            .stage_composed_rod_durability_v1(loadout, false)
            .await?;
        self.stage_composed_mending_v1(loadout, &durability, progression.base_activity_xp)
            .await?;
        Ok(PendingManualFishingComposedSelectedOutcomeV1::LandedFish {
            multicatch_count: plan.multicatch_count,
            school_quantity: plan.school_quantity,
            deliveries,
            progression,
            durability,
        })
    }

    /// Composes one authoritative outcome for the locked loadout and stages every child.
    pub async fn stage_composed_selected_outcome_v1(
        &mut self,
    ) -> Result<PendingManualFishingComposedSelectedOutcomeV1, ManualFishingCastOwnerError> {
        let loadout = self.composed_loadout_v1()?;
        let branch = self.preview_composed_base_branch_v1(loadout)?;
        match branch {
            FishingCatchBranch::Fish => {
                let plan = self.preview_composed_fish_plan_v1(loadout)?;
                match plan.line_stage {
                    ManualFishingUnmodifiedLineStageV1::LineBroken { .. } => {
                        let durability =
                            self.stage_composed_rod_durability_v1(loadout, true).await?;
                        Ok(PendingManualFishingComposedSelectedOutcomeV1::LineBroken {
                            multicatch_count: plan.multicatch_count,
                            school_quantity: plan.school_quantity,
                            durability,
                        })
                    }
                    ManualFishingUnmodifiedLineStageV1::LineSurvivedOverCapCatchPending {
                        ..
                    } => {
                        let ManualFishingUnmodifiedCapabilityPreviewV1::OverCapPending {
                            catch_chance,
                            ..
                        } = plan.capability
                        else {
                            return Err(
                                ManualFishingCastOwnerError::OverCapStageWithoutOverCapPreview,
                            );
                        };
                        let draw_ppm = self
                            .preflight
                            .rng
                            .sample_ppm_v1(ManualFishingPpmDrawV1::OverCapCatch)?;
                        match resolve_over_cap_catch_roll_v1(catch_chance, draw_ppm)?.resolution {
                            FishingOverCapCatchRollResolution::Landed => {
                                self.stage_composed_landed_fish_v1(loadout, plan).await
                            }
                            FishingOverCapCatchRollResolution::Escaped => {
                                let durability = self
                                    .stage_composed_rod_durability_v1(loadout, false)
                                    .await?;
                                Ok(
                                    PendingManualFishingComposedSelectedOutcomeV1::OverCapEscaped {
                                        multicatch_count: plan.multicatch_count,
                                        school_quantity: plan.school_quantity,
                                        durability,
                                    },
                                )
                            }
                        }
                    }
                    ManualFishingUnmodifiedLineStageV1::LandedWithoutLineRisk => {
                        self.stage_composed_landed_fish_v1(loadout, plan).await
                    }
                }
            }
            FishingCatchBranch::Junk | FishingCatchBranch::Treasure => {
                match self.stage_non_fish_candidate_v1(branch).await {
                    Ok(staged) => {
                        let durability = self
                            .stage_composed_rod_durability_v1(loadout, false)
                            .await?;
                        self.stage_composed_mending_v1(
                            loadout,
                            &durability,
                            staged.progression.base_activity_xp,
                        )
                        .await?;
                        Ok(PendingManualFishingComposedSelectedOutcomeV1::NonFish {
                            staged,
                            durability,
                        })
                    }
                    Err(ManualFishingCastOwnerError::NonFishRoll(
                        FishingNonFishRollError::EnchantBookRequiresDedicatedResolver,
                    )) => {
                        let count = match loadout.multi_treasure {
                            Some(level) => resolve_manual_fishing_multi_treasure_count_v1(
                                self.preflight.rng,
                                level,
                            )?,
                            None => 1,
                        };
                        let mut candidates = Vec::with_capacity(usize::from(count));
                        for treasure_slot in 0..count {
                            candidates.push(resolve_manual_fishing_direct_book_candidate_v1(
                                self.preflight.rng,
                                treasure_slot,
                            )?);
                        }
                        let staged = self.stage_direct_book_candidates_v1(candidates).await?;
                        let durability = self
                            .stage_composed_rod_durability_v1(loadout, false)
                            .await?;
                        self.stage_composed_mending_v1(
                            loadout,
                            &durability,
                            staged.progression.base_activity_xp,
                        )
                        .await?;
                        Ok(PendingManualFishingComposedSelectedOutcomeV1::DirectBook {
                            staged,
                            durability,
                        })
                    }
                    Err(other) => Err(other),
                }
            }
        }
    }

    /// Atomically commits one composed outcome for a loadout with at least one modifier.
    pub async fn commit_composed_v1(
        mut self,
    ) -> Result<ManualFishingComposedTerminalReceiptV1, ManualFishingCastOwnerError> {
        let loadout = self.composed_loadout_v1()?;
        if loadout.modifier_count() < 1 {
            return Err(ManualFishingCastOwnerError::ComposedRequiresModifier);
        }
        let cooldown = self.composed_cooldown_v1(loadout)?;
        let bait_settlement = self.bait.clone();
        let staged = self.stage_composed_selected_outcome_v1().await?;
        let (multicatch_count, school_quantity, outcome) = match staged {
            PendingManualFishingComposedSelectedOutcomeV1::LandedFish {
                multicatch_count,
                school_quantity,
                deliveries,
                progression,
                durability,
            } => (
                multicatch_count,
                school_quantity,
                ManualFishingModifierTerminalOutcomeV1::Fish {
                    deliveries,
                    progression,
                    durability: self.modifier_terminal_durability_receipt_v1(&durability)?,
                },
            ),
            PendingManualFishingComposedSelectedOutcomeV1::NonFish { staged, durability } => (
                None,
                None,
                ManualFishingModifierTerminalOutcomeV1::NonFish {
                    delivery: staged.delivery,
                    progression: staged.progression,
                    durability: self.modifier_terminal_durability_receipt_v1(&durability)?,
                },
            ),
            PendingManualFishingComposedSelectedOutcomeV1::LineBroken {
                multicatch_count,
                school_quantity,
                durability,
            } => (
                multicatch_count,
                school_quantity,
                ManualFishingModifierTerminalOutcomeV1::LineBroken {
                    durability: self.modifier_terminal_durability_receipt_v1(&durability)?,
                },
            ),
            PendingManualFishingComposedSelectedOutcomeV1::OverCapEscaped {
                multicatch_count,
                school_quantity,
                durability,
            } => (
                multicatch_count,
                school_quantity,
                ManualFishingModifierTerminalOutcomeV1::OverCapEscaped {
                    durability: self.modifier_terminal_durability_receipt_v1(&durability)?,
                },
            ),
            PendingManualFishingComposedSelectedOutcomeV1::DirectBook { staged, durability } => (
                None,
                None,
                ManualFishingModifierTerminalOutcomeV1::Book {
                    deliveries: staged.deliveries,
                    progression: staged.progression,
                    durability: self.modifier_terminal_durability_receipt_v1(&durability)?,
                },
            ),
        };
        let unbreaking_wear = match loadout.unbreaking {
            Some(level)
                if !matches!(
                    outcome,
                    ManualFishingModifierTerminalOutcomeV1::LineBroken { .. }
                ) =>
            {
                Some(resolve_manual_fishing_unbreaking_wear_v2(
                    self.preflight.rng,
                    level,
                )?)
            }
            _ => None,
        };
        let receipt = ManualFishingComposedTerminalReceiptV1 {
            receipt_kind: ManualFishingTerminalReceiptKindV1::Composed,
            operation_id: self.preflight.operation_id,
            player_id: self.preflight.player_id,
            area: self.preflight.area_access.area,
            loadout,
            bait_settlement,
            cooldown_millis: cooldown.cooldown_millis,
            event_speed_bp: self.event_speed_bp,
            multicatch_count,
            school_quantity,
            unbreaking_wear,
            mending: self.staged_mending.take(),
            outcome,
        };
        finalize_manual_fishing_composed_v1(&mut self.tx, &receipt).await?;
        self.tx
            .commit()
            .await
            .map_err(ManualFishingModifierTerminalError::from)?;
        Ok(receipt)
    }
}
