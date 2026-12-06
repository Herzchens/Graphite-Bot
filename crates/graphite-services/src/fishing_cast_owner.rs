use sqlx::{Postgres, Transaction};
use thiserror::Error;
use uuid::Uuid;

mod composed;

pub use composed::{
    ManualFishingComposedFishPlanV1, PendingManualFishingComposedSelectedOutcomeV1,
};

use crate::fishing_terminal::{
    finalize_manual_fishing_bait_rack_v1, finalize_manual_fishing_lure_x_v1,
    finalize_manual_fishing_multi_treasure_v1, finalize_manual_fishing_multicatch_v1,
    finalize_manual_fishing_school_bait_v1, finalize_manual_fishing_sharp_hook_v1,
    finalize_manual_fishing_starter_base_v1, finalize_manual_fishing_strengthen_v1,
    finalize_manual_fishing_sturdy_bait_v1, finalize_manual_fishing_treasure_x_v1,
    finalize_manual_fishing_unbreaking_x_v1, finalize_manual_fishing_unmodified_ordinary_v1,
};
use crate::fishing_unmodified_line_stage::{
    resolve_manual_sturdy_bait_line_stage_v1, resolve_manual_unmodified_line_stage_v1,
};
use crate::manual_action_cooldown::{
    ManualActionCooldownError, ManualActionKind, enforce_and_arm_manual_action_cooldown,
};
use crate::{
    ManualFishingComposedTerminalReceiptV1, ManualFishingLoadoutError, ManualFishingMendingError,
    ManualFishingMendingReceiptV1, preview_manual_composed_fish_capability_v1,
};

use crate::{
    ActionSpeedBonus, ActionSpeedPolicyError, AppliedFishingRodDurabilityState,
    BAIT_RACK_MAX_LEVEL, CanonicalEnchant, EquipmentTier, EquippedFishingRodKind, FishingArea,
    FishingBait, FishingBaitCastConsumptionAction, FishingBaitCastConsumptionEntry,
    FishingBaitCastSettlementReceipt, FishingBaitStateError, FishingCatchBranch,
    FishingCatchBranchPreCapWeightsV1, FishingDirectBookCandidateV1,
    FishingDirectBookDeliveryError, FishingDirectBookDeliveryReceiptV1, FishingDirectBookRollError,
    FishingFishInstanceDeliveryError, FishingFishInstanceDeliveryReceiptV1,
    FishingFishInstanceDeliveryRequestV1, FishingNonFishOutcomeDeliveryReceiptV1,
    FishingNonFishPayloadDeliveryError, FishingNonFishRollError, FishingOverCapCatchRollResolution,
    FishingOverCapError, FishingResolvedNonFishOutcomeV1, FishingRodDurabilityMutationError,
    FishingRodDurabilityMutationReceiptV1, FishingRodDurabilityResolution, FishingRodEnchant,
    FishingRodLevelXEffect, FishingRodLevelXPolicyError, MULTI_TREASURE_MAX_LEVEL,
    MULTICATCH_MAX_LEVEL, ManualFishingBaitRackTerminalReceiptV1, ManualFishingCastPreflight,
    ManualFishingCastPreflightError, ManualFishingLureXTerminalReceiptV1,
    ManualFishingModifierTerminalError, ManualFishingModifierTerminalOutcomeV1,
    ManualFishingMultiTreasureTerminalReceiptV1, ManualFishingMulticatchCountV1,
    ManualFishingMulticatchRollError, ManualFishingMulticatchTerminalReceiptV1,
    ManualFishingOperationError, ManualFishingOperationResolutionV1, ManualFishingPpmDrawV1,
    ManualFishingProgressionSettlementError, ManualFishingProgressionSettlementReceiptV1,
    ManualFishingRngDrawError, ManualFishingSchoolBaitError, ManualFishingSchoolBaitQuantityV1,
    ManualFishingSchoolBaitTerminalReceiptV1, ManualFishingSharpHookTerminalError,
    ManualFishingSharpHookTerminalOutcomeV1, ManualFishingSharpHookTerminalReceiptV1,
    ManualFishingStarterBaseTerminalError, ManualFishingStarterBaseTerminalOutcomeV1,
    ManualFishingStarterBaseTerminalReceiptV1, ManualFishingStrengthenTerminalError,
    ManualFishingStrengthenTerminalOutcomeV1, ManualFishingStrengthenTerminalReceiptV1,
    ManualFishingSturdyBaitTerminalReceiptV1, ManualFishingSuccessfulProgressionOutcomeV1,
    ManualFishingTerminalReceiptKindV1, ManualFishingTreasureXBranchError,
    ManualFishingTreasureXTerminalError, ManualFishingTreasureXTerminalOutcomeV1,
    ManualFishingTreasureXTerminalReceiptV1, ManualFishingUnbreakingXError,
    ManualFishingUnbreakingXTerminalError, ManualFishingUnbreakingXTerminalOutcomeV1,
    ManualFishingUnbreakingXTerminalReceiptV1, ManualFishingUnbreakingXWearPreviewV1,
    ManualFishingUnmodifiedCapabilityError, ManualFishingUnmodifiedCapabilityPreviewV1,
    ManualFishingUnmodifiedFishCandidateError, ManualFishingUnmodifiedLineStageError,
    ManualFishingUnmodifiedLineStageV1, ManualFishingUnmodifiedOrdinaryTerminalError,
    ManualFishingUnmodifiedOrdinaryTerminalOutcomeV1,
    ManualFishingUnmodifiedOrdinaryTerminalReceiptV1, ManualMineFishCooldownPolicy,
    SHARP_HOOK_MAX_LEVEL, STRENGTHEN_MAX_LEVEL, apply_operation_fishing_rod_durability_v1,
    canonical_enchant_max_resulting_level, deliver_fishing_direct_book_v1,
    deliver_fishing_fish_instance_v1, deliver_fishing_non_fish_outcome_v1,
    fishing_catch_branch_pre_cap_weights_v1, fishing_rod_level_x_policy,
    lock_manual_fishing_cast_preflight, lock_or_create_manual_fishing_operation_v1,
    manual_mine_fish_cooldown_policy, preview_manual_fishing_unmodified_fish_candidate_v1,
    preview_manual_multicatch_fish_capability_v1, preview_manual_school_bait_fish_capability_v1,
    preview_manual_strengthen_fish_capability_v1, preview_manual_sturdy_bait_fish_capability_v1,
    preview_manual_unmodified_fish_capability_v1, preview_over_cap_catch_chance,
    resolve_manual_fishing_direct_book_candidate_v1,
    resolve_manual_fishing_multi_treasure_count_v1, resolve_manual_fishing_multicatch_count_v1,
    resolve_manual_fishing_non_fish_outcome_v1, resolve_manual_fishing_operation_v1,
    resolve_manual_fishing_school_bait_quantity_v1, resolve_manual_fishing_treasure_x_branch_v1,
    resolve_manual_fishing_unbreaking_x_wear_v1, resolve_manual_fishing_unmodified_base_branch_v1,
    resolve_over_cap_catch_roll_v1, settle_active_fishing_baits_for_cast,
    settle_manual_fishing_successful_progression_v1,
};

#[derive(Debug, Error)]
pub enum ManualFishingCastOwnerError {
    #[error(transparent)]
    Operation(#[from] ManualFishingOperationError),
    #[error(transparent)]
    ManualActionCooldown(#[from] ManualActionCooldownError),
    #[error(transparent)]
    StarterTerminal(#[from] ManualFishingStarterBaseTerminalError),
    #[error(transparent)]
    UnmodifiedOrdinaryTerminal(#[from] ManualFishingUnmodifiedOrdinaryTerminalError),
    #[error(transparent)]
    StrengthenTerminal(#[from] ManualFishingStrengthenTerminalError),
    #[error("resolved Strengthen terminal outcome is missing its operation-keyed Rod receipt")]
    StrengthenTerminalDurabilityMissing,
    #[error("resolved Strengthen terminal durability disagrees with its persisted receipt")]
    StrengthenTerminalDurabilityMismatch,
    #[error(transparent)]
    SharpHookTerminal(#[from] ManualFishingSharpHookTerminalError),
    #[error("resolved SharpHook terminal outcome is missing its operation-keyed Rod receipt")]
    SharpHookTerminalDurabilityMissing,
    #[error("resolved SharpHook terminal durability disagrees with its persisted receipt")]
    SharpHookTerminalDurabilityMismatch,
    #[error(transparent)]
    TreasureXTerminal(#[from] ManualFishingTreasureXTerminalError),
    #[error("resolved Treasure X terminal outcome is missing its operation-keyed Rod receipt")]
    TreasureXTerminalDurabilityMissing,
    #[error("resolved Treasure X terminal durability disagrees with its persisted receipt")]
    TreasureXTerminalDurabilityMismatch,
    #[error(transparent)]
    ModifierTerminal(#[from] ManualFishingModifierTerminalError),
    #[error("resolved modifier terminal outcome is missing its operation-keyed Rod receipt")]
    ModifierTerminalDurabilityMissing,
    #[error("resolved modifier terminal durability disagrees with its persisted receipt")]
    ModifierTerminalDurabilityMismatch,
    #[error(transparent)]
    UnbreakingXTerminal(#[from] ManualFishingUnbreakingXTerminalError),
    #[error("resolved Unbreaking X terminal outcome is missing its operation-keyed Rod receipt")]
    UnbreakingXTerminalDurabilityMissing,
    #[error("resolved Unbreaking X terminal durability disagrees with its persisted receipt")]
    UnbreakingXTerminalDurabilityMismatch,
    #[error(
        "unmodified ordinary terminal path requires an ordinary non-Gold Rod with no bait or enchants"
    )]
    UnmodifiedOrdinaryTerminalRequiresOrdinaryRod,
    #[error("a survived over-cap line stage requires an over-cap capability preview")]
    OverCapStageWithoutOverCapPreview,
    #[error(
        "resolved ordinary terminal outcome is missing its operation-keyed Rod durability receipt"
    )]
    UnmodifiedOrdinaryTerminalDurabilityMissing,
    #[error("resolved ordinary terminal durability state disagrees with its persisted receipt")]
    UnmodifiedOrdinaryTerminalDurabilityMismatch,
    #[error(transparent)]
    Preflight(#[from] ManualFishingCastPreflightError),
    #[error(transparent)]
    Bait(#[from] FishingBaitStateError),
    #[error(transparent)]
    NonFishRoll(#[from] FishingNonFishRollError),
    #[error(transparent)]
    DirectBookRoll(#[from] FishingDirectBookRollError),
    #[error(transparent)]
    DirectBookDelivery(#[from] FishingDirectBookDeliveryError),
    #[error("direct Enchant Book candidate slots are not a contiguous operation-owned sequence")]
    DirectBookCandidateSequenceMismatch,
    #[error("the actual cast branch is not Treasure")]
    BookRequiresTreasureBranch,
    #[error("the actual Treasure category is not Enchant Book")]
    BookRequiresSelectedEnchantBook,

    #[error(transparent)]
    CatchBranchRng(#[from] ManualFishingRngDrawError),
    #[error(transparent)]
    NonFishDelivery(#[from] FishingNonFishPayloadDeliveryError),
    #[error(transparent)]
    SuccessfulProgression(#[from] ManualFishingProgressionSettlementError),
    #[error(transparent)]
    UnmodifiedFish(#[from] ManualFishingUnmodifiedFishCandidateError),
    #[error("the locked cast contains modifiers requiring the shared capped Fish resolver")]
    ModifiedFishRequiresSharedComposer,
    #[error(transparent)]
    FishDelivery(#[from] FishingFishInstanceDeliveryError),
    #[error("unmodified Starter Pool provisional fish delivery requires Starter Pool")]
    ProvisionalFishOutsideStarterPool,
    #[error(
        "baseline Starter Basic outcome staging requires Starter Pool with Starter Basic equipped"
    )]
    StarterBaselineRequiresStarterBasic,
    #[error(transparent)]
    UnmodifiedCapability(#[from] ManualFishingUnmodifiedCapabilityError),
    #[error(transparent)]
    UnmodifiedLineStage(#[from] ManualFishingUnmodifiedLineStageError),
    #[error(transparent)]
    RodDurability(#[from] FishingRodDurabilityMutationError),
    #[error(transparent)]
    UnbreakingX(#[from] ManualFishingUnbreakingXError),
    #[error(
        "Unbreaking X baseline path requires one ordinary non-Gold Rod with only Unbreaking X and no consumed bait"
    )]
    UnbreakingXRequiresExactLoadout,
    #[error(
        "Strengthen baseline path requires one ordinary non-Gold Rod with only Strengthen I-X and no consumed bait"
    )]
    StrengthenRequiresExactLoadout,
    #[error(transparent)]
    SharpHookOverCap(#[from] FishingOverCapError),
    #[error(
        "SharpHook baseline path requires one ordinary non-Gold Rod with only SharpHook I-X and no consumed bait"
    )]
    SharpHookRequiresExactLoadout,
    #[error(
        "Sturdy Bait baseline path requires one ordinary non-Gold Rod with no enchants and exactly one consumed Sturdy Bait"
    )]
    SturdyBaitRequiresExactLoadout,
    #[error(transparent)]
    SchoolBait(#[from] ManualFishingSchoolBaitError),
    #[error(
        "School Bait baseline path requires one ordinary non-Gold Rod with no enchants and exactly one consumed School Bait"
    )]
    SchoolBaitRequiresExactLoadout,
    #[error("School Bait quantity proc is only eligible after the selected catch branch is Fish")]
    SchoolBaitRequiresFishBranch,
    #[error("SharpHook capability and line-stage resolution disagree")]
    SharpHookCapabilityStageMismatch,
    #[error(
        "Bait Rack baseline path requires one ordinary non-Gold Rod with only Bait Rack I-III and no consumed bait"
    )]
    BaitRackRequiresExactLoadout,
    #[error(transparent)]
    ActionSpeed(#[from] ActionSpeedPolicyError),
    #[error(transparent)]
    RodLevelX(#[from] FishingRodLevelXPolicyError),
    #[error(
        "Lure X baseline path requires one ordinary non-Gold Rod with only Lure X and no consumed bait"
    )]
    LureXRequiresExactLoadout,
    #[error("Lure X scalar policy is inconsistent with the shared Fishing speed bucket contract")]
    LureXPolicyMismatch,
    #[error(transparent)]
    MulticatchRoll(#[from] ManualFishingMulticatchRollError),
    #[error(
        "Multicatch baseline path requires one ordinary non-Gold Rod with only Multicatch I-X and no consumed bait"
    )]
    MulticatchRequiresExactLoadout,
    #[error(
        "Multi Treasure baseline path requires one ordinary non-Gold Rod with only Multi Treasure I-X and no consumed bait"
    )]
    MultiTreasureRequiresExactLoadout,
    #[error(transparent)]
    TreasureXBranch(#[from] ManualFishingTreasureXBranchError),
    #[error(
        "Treasure X path requires one ordinary non-Gold Rod with only Treasure X and no consumed bait"
    )]
    TreasureXRequiresExactLoadout,
    #[error(
        "locked cast does not match a currently supported terminal Fishing route; unresolved or combined modifiers remain fail-closed"
    )]
    SupportedTerminalRouteUnavailable,
    #[error(transparent)]
    Loadout(#[from] ManualFishingLoadoutError),
    #[error(transparent)]
    Mending(#[from] ManualFishingMendingError),
    #[error(transparent)]
    Leveled(#[from] crate::ManualFishingLeveledKernelError),
    #[error("composed Fishing commits require a loadout with at least two modifiers")]
    ComposedRequiresMultipleModifiers,
}

/// Provisional Junk or non-book Treasure delivery and reward children in a single
/// uncommitted cast transaction. These receipts are NOT a terminal catch result:
/// the final catch-branch roll and rod consequences have not been resolved.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PendingManualFishingNonFishReceiptV1 {
    pub outcome: FishingResolvedNonFishOutcomeV1,
    pub delivery: FishingNonFishOutcomeDeliveryReceiptV1,
    pub progression: ManualFishingProgressionSettlementReceiptV1,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PendingManualFishingDirectBookReceiptV1 {
    pub deliveries: Vec<FishingDirectBookDeliveryReceiptV1>,
    pub progression: ManualFishingProgressionSettlementReceiptV1,
}

/// Internal, rollback-only resolution of the complete *baseline Starter Basic* branch:
/// its deterministic Fish/Junk/non-book Treasure asset and successful XP children.
/// Rod wear is physically unavailable on the unbreakable Starter Basic, but operation
/// result, audit, outbox and command integration are still absent.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PendingManualFishingStarterBaseOutcomeV1 {
    Fish {
        delivery: FishingFishInstanceDeliveryReceiptV1,
        progression: ManualFishingProgressionSettlementReceiptV1,
    },
    NonFish {
        staged: PendingManualFishingNonFishReceiptV1,
    },
    DirectBook {
        staged: PendingManualFishingDirectBookReceiptV1,
    },
}

/// Rollback-only selected baseline cast outcome with its associated Rod consequence.
///
/// A survived over-cap line is *not* a landed Fish. Its exact rational catch/escape
/// roll is not yet frozen into a semantic RNG resolver, so no Fish/XP/wear is staged
/// for that branch by this API. All variants remain non-committable until the
/// operation result/audit/outbox and remaining modifiers/Mending are composed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PendingManualFishingUnmodifiedSelectedOutcomeV1 {
    LandedFish {
        delivery: FishingFishInstanceDeliveryReceiptV1,
        progression: ManualFishingProgressionSettlementReceiptV1,
        durability: AppliedFishingRodDurabilityState,
    },
    NonFish {
        staged: PendingManualFishingNonFishReceiptV1,
        durability: AppliedFishingRodDurabilityState,
    },
    LineBroken {
        durability: AppliedFishingRodDurabilityState,
    },
    OverCapEscaped {
        durability: AppliedFishingRodDurabilityState,
    },
    DirectBook {
        staged: PendingManualFishingDirectBookReceiptV1,
        durability: AppliedFishingRodDurabilityState,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PendingManualFishingTreasureXSelectedOutcomeV1 {
    LandedFish {
        delivery: FishingFishInstanceDeliveryReceiptV1,
        progression: ManualFishingProgressionSettlementReceiptV1,
        durability: AppliedFishingRodDurabilityState,
    },
    NonFish {
        staged: PendingManualFishingNonFishReceiptV1,
        durability: AppliedFishingRodDurabilityState,
    },
    LineBroken {
        durability: AppliedFishingRodDurabilityState,
    },
    OverCapEscaped {
        durability: AppliedFishingRodDurabilityState,
    },
    DirectBook {
        staged: PendingManualFishingDirectBookReceiptV1,
        durability: AppliedFishingRodDurabilityState,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PendingManualFishingMultiTreasureSelectedOutcomeV1 {
    LandedFish {
        delivery: FishingFishInstanceDeliveryReceiptV1,
        progression: ManualFishingProgressionSettlementReceiptV1,
        durability: AppliedFishingRodDurabilityState,
    },
    NonFish {
        staged: PendingManualFishingNonFishReceiptV1,
        durability: AppliedFishingRodDurabilityState,
    },
    LineBroken {
        durability: AppliedFishingRodDurabilityState,
    },
    OverCapEscaped {
        durability: AppliedFishingRodDurabilityState,
    },
    DirectBook {
        staged: PendingManualFishingDirectBookReceiptV1,
        durability: AppliedFishingRodDurabilityState,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PendingManualFishingMulticatchSelectedOutcomeV1 {
    LandedFish {
        count: ManualFishingMulticatchCountV1,
        deliveries: Vec<FishingFishInstanceDeliveryReceiptV1>,
        progression: ManualFishingProgressionSettlementReceiptV1,
        durability: AppliedFishingRodDurabilityState,
    },
    NonFish {
        staged: PendingManualFishingNonFishReceiptV1,
        durability: AppliedFishingRodDurabilityState,
    },
    LineBroken {
        count: ManualFishingMulticatchCountV1,
        durability: AppliedFishingRodDurabilityState,
    },
    OverCapEscaped {
        count: ManualFishingMulticatchCountV1,
        durability: AppliedFishingRodDurabilityState,
    },
    DirectBook {
        staged: PendingManualFishingDirectBookReceiptV1,
        durability: AppliedFishingRodDurabilityState,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PendingManualFishingBaitRackSelectedOutcomeV1 {
    LandedFish {
        delivery: FishingFishInstanceDeliveryReceiptV1,
        progression: ManualFishingProgressionSettlementReceiptV1,
        durability: AppliedFishingRodDurabilityState,
    },
    NonFish {
        staged: PendingManualFishingNonFishReceiptV1,
        durability: AppliedFishingRodDurabilityState,
    },
    LineBroken {
        durability: AppliedFishingRodDurabilityState,
    },
    OverCapEscaped {
        durability: AppliedFishingRodDurabilityState,
    },
    DirectBook {
        staged: PendingManualFishingDirectBookReceiptV1,
        durability: AppliedFishingRodDurabilityState,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PendingManualFishingLureXSelectedOutcomeV1 {
    LandedFish {
        delivery: FishingFishInstanceDeliveryReceiptV1,
        progression: ManualFishingProgressionSettlementReceiptV1,
        durability: AppliedFishingRodDurabilityState,
        cooldown: ManualMineFishCooldownPolicy,
    },
    NonFish {
        staged: PendingManualFishingNonFishReceiptV1,
        durability: AppliedFishingRodDurabilityState,
        cooldown: ManualMineFishCooldownPolicy,
    },
    LineBroken {
        durability: AppliedFishingRodDurabilityState,
        cooldown: ManualMineFishCooldownPolicy,
    },
    OverCapEscaped {
        durability: AppliedFishingRodDurabilityState,
        cooldown: ManualMineFishCooldownPolicy,
    },
    DirectBook {
        staged: PendingManualFishingDirectBookReceiptV1,
        durability: AppliedFishingRodDurabilityState,
        cooldown: ManualMineFishCooldownPolicy,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PendingManualFishingSchoolBaitSelectedOutcomeV1 {
    LandedFish {
        quantity: ManualFishingSchoolBaitQuantityV1,
        deliveries: Vec<FishingFishInstanceDeliveryReceiptV1>,
        progression: ManualFishingProgressionSettlementReceiptV1,
        durability: AppliedFishingRodDurabilityState,
    },
    NonFish {
        staged: PendingManualFishingNonFishReceiptV1,
        durability: AppliedFishingRodDurabilityState,
    },
    LineBroken {
        quantity: ManualFishingSchoolBaitQuantityV1,
        durability: AppliedFishingRodDurabilityState,
    },
    OverCapEscaped {
        quantity: ManualFishingSchoolBaitQuantityV1,
        durability: AppliedFishingRodDurabilityState,
    },
    DirectBook {
        staged: PendingManualFishingDirectBookReceiptV1,
        durability: AppliedFishingRodDurabilityState,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PendingManualFishingSturdyBaitSelectedOutcomeV1 {
    LandedFish {
        delivery: FishingFishInstanceDeliveryReceiptV1,
        progression: ManualFishingProgressionSettlementReceiptV1,
        durability: AppliedFishingRodDurabilityState,
    },
    NonFish {
        staged: PendingManualFishingNonFishReceiptV1,
        durability: AppliedFishingRodDurabilityState,
    },
    LineBroken {
        durability: AppliedFishingRodDurabilityState,
    },
    OverCapEscaped {
        durability: AppliedFishingRodDurabilityState,
    },
    DirectBook {
        staged: PendingManualFishingDirectBookReceiptV1,
        durability: AppliedFishingRodDurabilityState,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PendingManualFishingSharpHookSelectedOutcomeV1 {
    LandedFish {
        delivery: FishingFishInstanceDeliveryReceiptV1,
        progression: ManualFishingProgressionSettlementReceiptV1,
        durability: AppliedFishingRodDurabilityState,
    },
    NonFish {
        staged: PendingManualFishingNonFishReceiptV1,
        durability: AppliedFishingRodDurabilityState,
    },
    LineBroken {
        durability: AppliedFishingRodDurabilityState,
    },
    OverCapEscaped {
        durability: AppliedFishingRodDurabilityState,
    },
    DirectBook {
        staged: PendingManualFishingDirectBookReceiptV1,
        durability: AppliedFishingRodDurabilityState,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PendingManualFishingStrengthenSelectedOutcomeV1 {
    LandedFish {
        delivery: FishingFishInstanceDeliveryReceiptV1,
        progression: ManualFishingProgressionSettlementReceiptV1,
        durability: AppliedFishingRodDurabilityState,
    },
    NonFish {
        staged: PendingManualFishingNonFishReceiptV1,
        durability: AppliedFishingRodDurabilityState,
    },
    LineBroken {
        durability: AppliedFishingRodDurabilityState,
    },
    OverCapEscaped {
        durability: AppliedFishingRodDurabilityState,
    },
    DirectBook {
        staged: PendingManualFishingDirectBookReceiptV1,
        durability: AppliedFishingRodDurabilityState,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PendingManualFishingUnbreakingXSelectedOutcomeV1 {
    LandedFish {
        delivery: FishingFishInstanceDeliveryReceiptV1,
        progression: ManualFishingProgressionSettlementReceiptV1,
        durability: AppliedFishingRodDurabilityState,
    },
    NonFish {
        staged: PendingManualFishingNonFishReceiptV1,
        durability: AppliedFishingRodDurabilityState,
    },
    LineBroken {
        durability: AppliedFishingRodDurabilityState,
    },
    OverCapEscaped {
        durability: AppliedFishingRodDurabilityState,
    },
    DirectBook {
        staged: PendingManualFishingDirectBookReceiptV1,
        durability: AppliedFishingRodDurabilityState,
    },
}

/// Owns one pending manual Fishing cast transaction.
///
/// Only explicitly implemented narrow terminal methods may commit a fully resolved supported
/// outcome. All other paths remain rollback-owned and fail closed at unresolved boundaries.
/// Dropping this value rolls the PostgreSQL transaction back, including any first-area unlock
/// or bait consumption performed during preparation. The caller can explicitly roll back.
#[must_use = "an unfinished manual Fishing cast must be rolled back"]
pub enum ManualFishingCastRequestResolutionV1<'c> {
    Pending(Box<PendingManualFishingCastV1<'c>>),
    CommittedStarterBase(Box<ManualFishingStarterBaseTerminalReceiptV1>),
    CommittedUnmodifiedOrdinary(Box<ManualFishingUnmodifiedOrdinaryTerminalReceiptV1>),
    CommittedStrengthen(Box<ManualFishingStrengthenTerminalReceiptV1>),
    CommittedSharpHook(Box<ManualFishingSharpHookTerminalReceiptV1>),
    CommittedTreasureX(Box<ManualFishingTreasureXTerminalReceiptV1>),
    CommittedBaitRack(Box<ManualFishingBaitRackTerminalReceiptV1>),
    CommittedLureX(Box<ManualFishingLureXTerminalReceiptV1>),
    CommittedMulticatch(Box<ManualFishingMulticatchTerminalReceiptV1>),
    CommittedMultiTreasure(Box<ManualFishingMultiTreasureTerminalReceiptV1>),
    CommittedSturdyBait(Box<ManualFishingSturdyBaitTerminalReceiptV1>),
    CommittedSchoolBait(Box<ManualFishingSchoolBaitTerminalReceiptV1>),
    CommittedUnbreakingX(Box<ManualFishingUnbreakingXTerminalReceiptV1>),
    CommittedComposed(Box<ManualFishingComposedTerminalReceiptV1>),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ManualFishingSupportedTerminalRouteV1 {
    StarterBase,
    UnmodifiedOrdinary,
    UnbreakingX,
    Strengthen {
        level: u8,
    },
    SharpHook {
        level: u8,
    },
    TreasureX,
    BaitRack {
        level: u8,
    },
    LureX,
    Multicatch {
        level: u8,
    },
    MultiTreasure {
        level: u8,
    },
    SturdyBait,
    SchoolBait,
    /// Two or more modifiers composed through the typed loadout pipeline.
    Composed,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ManualFishingSupportedTerminalReceiptV1 {
    StarterBase(Box<ManualFishingStarterBaseTerminalReceiptV1>),
    UnmodifiedOrdinary(Box<ManualFishingUnmodifiedOrdinaryTerminalReceiptV1>),
    UnbreakingX(Box<ManualFishingUnbreakingXTerminalReceiptV1>),
    Strengthen(Box<ManualFishingStrengthenTerminalReceiptV1>),
    SharpHook(Box<ManualFishingSharpHookTerminalReceiptV1>),
    TreasureX(Box<ManualFishingTreasureXTerminalReceiptV1>),
    BaitRack(Box<ManualFishingBaitRackTerminalReceiptV1>),
    LureX(Box<ManualFishingLureXTerminalReceiptV1>),
    Multicatch(Box<ManualFishingMulticatchTerminalReceiptV1>),
    MultiTreasure(Box<ManualFishingMultiTreasureTerminalReceiptV1>),
    SturdyBait(Box<ManualFishingSturdyBaitTerminalReceiptV1>),
    SchoolBait(Box<ManualFishingSchoolBaitTerminalReceiptV1>),
    Composed(Box<ManualFishingComposedTerminalReceiptV1>),
}

impl ManualFishingSupportedTerminalReceiptV1 {
    #[must_use]
    pub fn route(&self) -> ManualFishingSupportedTerminalRouteV1 {
        match self {
            Self::StarterBase(_) => ManualFishingSupportedTerminalRouteV1::StarterBase,
            Self::UnmodifiedOrdinary(_) => {
                ManualFishingSupportedTerminalRouteV1::UnmodifiedOrdinary
            }
            Self::UnbreakingX(_) => ManualFishingSupportedTerminalRouteV1::UnbreakingX,
            Self::Strengthen(receipt) => ManualFishingSupportedTerminalRouteV1::Strengthen {
                level: receipt.strengthen_level,
            },
            Self::SharpHook(receipt) => ManualFishingSupportedTerminalRouteV1::SharpHook {
                level: receipt.sharp_hook_level,
            },
            Self::TreasureX(_) => ManualFishingSupportedTerminalRouteV1::TreasureX,
            Self::BaitRack(receipt) => ManualFishingSupportedTerminalRouteV1::BaitRack {
                level: receipt.bait_rack_level,
            },
            Self::LureX(_) => ManualFishingSupportedTerminalRouteV1::LureX,
            Self::Multicatch(receipt) => ManualFishingSupportedTerminalRouteV1::Multicatch {
                level: receipt.multicatch_level,
            },
            Self::MultiTreasure(receipt) => ManualFishingSupportedTerminalRouteV1::MultiTreasure {
                level: receipt.multi_treasure_level,
            },
            Self::SturdyBait(_) => ManualFishingSupportedTerminalRouteV1::SturdyBait,
            Self::SchoolBait(_) => ManualFishingSupportedTerminalRouteV1::SchoolBait,
            Self::Composed(_) => ManualFishingSupportedTerminalRouteV1::Composed,
        }
    }
}

fn lure_x_cooldown_policy_v1() -> Result<ManualMineFishCooldownPolicy, ManualFishingCastOwnerError>
{
    let policy = fishing_rod_level_x_policy(FishingRodEnchant::Lure)?;
    let FishingRodLevelXEffect::Lure {
        action_speed_rating_percent,
        uses_shared_fishing_speed_bucket,
    } = policy.effect
    else {
        return Err(ManualFishingCastOwnerError::LureXPolicyMismatch);
    };
    if !uses_shared_fishing_speed_bucket {
        return Err(ManualFishingCastOwnerError::LureXPolicyMismatch);
    }
    let bonus = ActionSpeedBonus::new(u64::from(action_speed_rating_percent), 100)?;
    Ok(manual_mine_fish_cooldown_policy(&[bonus])?)
}

pub struct PendingManualFishingCastV1<'c> {
    tx: Transaction<'c, Postgres>,
    preflight: ManualFishingCastPreflight,
    bait: FishingBaitCastSettlementReceipt,
    pre_cap_branch_weights: FishingCatchBranchPreCapWeightsV1,
    staged_durability: Option<FishingRodDurabilityMutationReceiptV1>,
    staged_mending: Option<ManualFishingMendingReceiptV1>,
}

impl PendingManualFishingCastV1<'_> {
    #[must_use]
    pub fn operation_id(&self) -> Uuid {
        self.preflight.operation_id
    }

    #[must_use]
    pub fn player_id(&self) -> Uuid {
        self.preflight.player_id
    }

    #[must_use]
    pub fn preflight(&self) -> &ManualFishingCastPreflight {
        &self.preflight
    }

    #[must_use]
    pub fn bait_settlement(&self) -> &FishingBaitCastSettlementReceipt {
        &self.bait
    }

    /// Frozen Gold Rod + consumed Treasure Bait contributions before shared Fishing caps.
    ///
    /// This is not yet the final branch weight vector. In particular, other enchant/modifier
    /// sources must be composed before any `CatchBranch` RNG draw is authorized.
    #[must_use]
    pub fn pre_cap_branch_weights(&self) -> FishingCatchBranchPreCapWeightsV1 {
        self.pre_cap_branch_weights
    }

    /// Classifies only terminal routes whose complete narrow lifecycle is already authoritative.
    ///
    /// The decision is derived exclusively from the locked Rod/enchant snapshot and the bait
    /// settlement owned by this transaction. It never accepts a caller-selected route. Gold Rod,
    /// Quality/Rare/Treasure bait, Lure, Mending, Luck/Luck-of-the-Sea, multiple enchants/baits and
    /// every other unresolved combination return `None` rather than borrowing a nearby policy.
    #[must_use]
    pub fn supported_terminal_route_v1(&self) -> Option<ManualFishingSupportedTerminalRouteV1> {
        if self
            .composed_loadout_v1()
            .is_ok_and(|loadout| loadout.modifier_count() >= 1)
        {
            return Some(ManualFishingSupportedTerminalRouteV1::Composed);
        }
        let mut consumed = self
            .bait
            .plan
            .entries
            .iter()
            .filter(|entry| entry.action == FishingBaitCastConsumptionAction::ConsumeForCast);
        let first_consumed_bait = consumed.next().map(|entry| entry.bait);
        if consumed.next().is_some() {
            return None;
        }
        let consumed_bait = match (self.bait.plan.consumed_bait_categories, first_consumed_bait) {
            (0, None) => None,
            (1, Some(bait)) => Some(bait),
            _ => return None,
        };

        match self.preflight.rod.kind {
            EquippedFishingRodKind::StarterBasic => {
                if self.preflight.area_access.area == FishingArea::StarterPool
                    && consumed_bait.is_none()
                    && self.preflight.rod.embedded_enchants.is_empty()
                {
                    Some(ManualFishingSupportedTerminalRouteV1::StarterBase)
                } else {
                    None
                }
            }
            EquippedFishingRodKind::Ordinary {
                tier: EquipmentTier::Gold,
            } => None,
            EquippedFishingRodKind::Ordinary { .. } => {
                if let Some(bait) = consumed_bait {
                    if !self.preflight.rod.embedded_enchants.is_empty() {
                        return None;
                    }
                    return match bait {
                        FishingBait::Sturdy if self.ensure_sturdy_bait_only_cast_v1().is_ok() => {
                            Some(ManualFishingSupportedTerminalRouteV1::SturdyBait)
                        }
                        FishingBait::School if self.ensure_school_bait_only_cast_v1().is_ok() => {
                            Some(ManualFishingSupportedTerminalRouteV1::SchoolBait)
                        }
                        _ => None,
                    };
                }

                match self.preflight.rod.embedded_enchants.as_slice() {
                    [] => Some(ManualFishingSupportedTerminalRouteV1::UnmodifiedOrdinary),
                    [embedded] => match embedded.enchant {
                        CanonicalEnchant::Unbreaking
                            if self.ensure_unbreaking_x_only_cast_v1().is_ok() =>
                        {
                            Some(ManualFishingSupportedTerminalRouteV1::UnbreakingX)
                        }
                        CanonicalEnchant::Strengthen => {
                            self.strengthen_only_level_v1().ok().map(|level| {
                                ManualFishingSupportedTerminalRouteV1::Strengthen { level }
                            })
                        }
                        CanonicalEnchant::SharpHook => {
                            self.sharp_hook_only_level_v1().ok().map(|level| {
                                ManualFishingSupportedTerminalRouteV1::SharpHook { level }
                            })
                        }
                        CanonicalEnchant::FishingRodTreasure
                            if self.ensure_treasure_x_only_cast_v1().is_ok() =>
                        {
                            Some(ManualFishingSupportedTerminalRouteV1::TreasureX)
                        }
                        CanonicalEnchant::BaitRack => self
                            .bait_rack_only_level_v1()
                            .ok()
                            .map(|level| ManualFishingSupportedTerminalRouteV1::BaitRack { level }),
                        CanonicalEnchant::Lure if self.ensure_lure_x_only_cast_v1().is_ok() => {
                            Some(ManualFishingSupportedTerminalRouteV1::LureX)
                        }
                        CanonicalEnchant::Multicatch => {
                            self.multicatch_only_level_v1().ok().map(|level| {
                                ManualFishingSupportedTerminalRouteV1::Multicatch { level }
                            })
                        }
                        CanonicalEnchant::MultiTreasure => {
                            self.multi_treasure_only_level_v1().ok().map(|level| {
                                ManualFishingSupportedTerminalRouteV1::MultiTreasure { level }
                            })
                        }
                        _ => None,
                    },
                    _ => None,
                }
            }
        }
    }

    /// Commits the one terminal lifecycle selected from authoritative locked cast state.
    ///
    /// Unsupported routes fail before any commit. Any later terminal blocker (for example a
    /// survived over-cap Fish) is still enforced by the selected narrow owner; consuming `self`
    /// then drops the uncommitted transaction so all provisional mutations roll back.
    pub async fn commit_supported_terminal_v1(
        mut self,
    ) -> Result<ManualFishingSupportedTerminalReceiptV1, ManualFishingCastOwnerError> {
        let route = self
            .supported_terminal_route_v1()
            .ok_or(ManualFishingCastOwnerError::SupportedTerminalRouteUnavailable)?;
        // Every supported route uses the unmodified 10.0 s base cooldown; the cooldown is armed in
        // the same transaction as the terminal outcome so rollback never consumes it.
        let cooldown = match route {
            ManualFishingSupportedTerminalRouteV1::LureX => self.preview_lure_x_cooldown_v1()?,
            ManualFishingSupportedTerminalRouteV1::Composed => {
                let loadout = self.composed_loadout_v1()?;
                self.composed_cooldown_v1(loadout)?
            }
            _ => manual_mine_fish_cooldown_policy(&[])?,
        };
        enforce_and_arm_manual_action_cooldown(
            &mut self.tx,
            self.preflight.operation_id,
            self.preflight.player_id,
            ManualActionKind::Fish,
            cooldown.cooldown_millis,
        )
        .await?;
        match route {
            ManualFishingSupportedTerminalRouteV1::StarterBase => self
                .commit_unmodified_starter_base_v1()
                .await
                .map(Box::new)
                .map(ManualFishingSupportedTerminalReceiptV1::StarterBase),
            ManualFishingSupportedTerminalRouteV1::UnmodifiedOrdinary => self
                .commit_unmodified_ordinary_v1()
                .await
                .map(Box::new)
                .map(ManualFishingSupportedTerminalReceiptV1::UnmodifiedOrdinary),
            ManualFishingSupportedTerminalRouteV1::UnbreakingX => self
                .commit_unbreaking_x_v1()
                .await
                .map(Box::new)
                .map(ManualFishingSupportedTerminalReceiptV1::UnbreakingX),
            ManualFishingSupportedTerminalRouteV1::Strengthen { .. } => self
                .commit_strengthen_v1()
                .await
                .map(Box::new)
                .map(ManualFishingSupportedTerminalReceiptV1::Strengthen),
            ManualFishingSupportedTerminalRouteV1::SharpHook { .. } => self
                .commit_sharp_hook_v1()
                .await
                .map(Box::new)
                .map(ManualFishingSupportedTerminalReceiptV1::SharpHook),
            ManualFishingSupportedTerminalRouteV1::TreasureX => self
                .commit_treasure_x_v1()
                .await
                .map(Box::new)
                .map(ManualFishingSupportedTerminalReceiptV1::TreasureX),
            ManualFishingSupportedTerminalRouteV1::BaitRack { .. } => self
                .commit_bait_rack_v1()
                .await
                .map(Box::new)
                .map(ManualFishingSupportedTerminalReceiptV1::BaitRack),
            ManualFishingSupportedTerminalRouteV1::LureX => self
                .commit_lure_x_v1()
                .await
                .map(Box::new)
                .map(ManualFishingSupportedTerminalReceiptV1::LureX),
            ManualFishingSupportedTerminalRouteV1::Multicatch { .. } => self
                .commit_multicatch_v1()
                .await
                .map(Box::new)
                .map(ManualFishingSupportedTerminalReceiptV1::Multicatch),
            ManualFishingSupportedTerminalRouteV1::MultiTreasure { .. } => self
                .commit_multi_treasure_v1()
                .await
                .map(Box::new)
                .map(ManualFishingSupportedTerminalReceiptV1::MultiTreasure),
            ManualFishingSupportedTerminalRouteV1::SturdyBait => self
                .commit_sturdy_bait_v1()
                .await
                .map(Box::new)
                .map(ManualFishingSupportedTerminalReceiptV1::SturdyBait),
            ManualFishingSupportedTerminalRouteV1::SchoolBait => self
                .commit_school_bait_v1()
                .await
                .map(Box::new)
                .map(ManualFishingSupportedTerminalReceiptV1::SchoolBait),
            ManualFishingSupportedTerminalRouteV1::Composed => self
                .commit_composed_v1()
                .await
                .map(Box::new)
                .map(ManualFishingSupportedTerminalReceiptV1::Composed),
        }
    }

    /// Previews deterministic non-Fish payload selection from the locked operation RNG root.
    ///
    /// The branch argument is only a *provisional candidate*, not proof of a completed
    /// catch-branch roll. This method never delivers assets or finalizes an operation.
    /// The full cast resolver must choose the branch from final capped weights before any
    /// result can become authoritative. An absent Multi Treasure enchant gives one payload.
    pub fn preview_non_fish_candidate_v1(
        &self,
        candidate: FishingCatchBranch,
    ) -> Result<FishingResolvedNonFishOutcomeV1, ManualFishingCastOwnerError> {
        let multi_treasure_level = self
            .preflight
            .rod
            .embedded_enchants
            .iter()
            .find(|state| state.enchant == CanonicalEnchant::MultiTreasure)
            .map(|state| state.level);
        Ok(resolve_manual_fishing_non_fish_outcome_v1(
            self.preflight.rng,
            candidate,
            multi_treasure_level,
        )?)
    }

    /// Previews a direct Enchant Book identity only if this *unmodified* operation's
    /// actual CatchBranch and TreasureResult RNG have both selected Enchant Book.
    ///
    /// Only slot 0 is eligible with no Multi Treasure enchant. This does not
    /// materialize a Book ItemInstance, grant rewards or authorize cast commit.
    pub fn preview_unmodified_selected_direct_book_v1(
        &self,
    ) -> Result<FishingDirectBookCandidateV1, ManualFishingCastOwnerError> {
        if self.preview_unmodified_base_branch_v1()? != FishingCatchBranch::Treasure {
            return Err(ManualFishingCastOwnerError::BookRequiresTreasureBranch);
        }
        match self.preview_non_fish_candidate_v1(FishingCatchBranch::Treasure) {
            Err(ManualFishingCastOwnerError::NonFishRoll(
                FishingNonFishRollError::EnchantBookRequiresDedicatedResolver,
            )) => Ok(resolve_manual_fishing_direct_book_candidate_v1(
                self.preflight.rng,
                0,
            )?),
            Ok(_) => Err(ManualFishingCastOwnerError::BookRequiresSelectedEnchantBook),
            Err(other) => Err(other),
        }
    }

    /// Previews a direct Enchant Book identity for the narrow Unbreaking-X-only
    /// baseline when the actual branch and Treasure result select a Book.
    pub fn preview_unbreaking_x_selected_direct_book_v1(
        &self,
    ) -> Result<FishingDirectBookCandidateV1, ManualFishingCastOwnerError> {
        if self.preview_unbreaking_x_base_branch_v1()? != FishingCatchBranch::Treasure {
            return Err(ManualFishingCastOwnerError::BookRequiresTreasureBranch);
        }
        match self.preview_non_fish_candidate_v1(FishingCatchBranch::Treasure) {
            Err(ManualFishingCastOwnerError::NonFishRoll(
                FishingNonFishRollError::EnchantBookRequiresDedicatedResolver,
            )) => Ok(resolve_manual_fishing_direct_book_candidate_v1(
                self.preflight.rng,
                0,
            )?),
            Ok(_) => Err(ManualFishingCastOwnerError::BookRequiresSelectedEnchantBook),
            Err(other) => Err(other),
        }
    }

    /// Stages one provisional Junk/non-book Treasure candidate, its canonical stack
    /// outputs and exact successful-progression children under this same locked transaction.
    ///
    /// The passed branch is NOT authoritative until the future full cast owner resolves
    /// final capped catch weights and the CatchBranch RNG domain. In particular this
    /// method never commits, draws branch RNG, or resolves ordinary Rod wear/Mending.
    /// Direct Enchant Book outcomes fail closed before issuing any payload.
    ///
    /// Same-operation repeated staging reuses the underlying mutation-key receipts.
    /// Rollback removes bait use, pending overflow, assets and both XP children together.
    pub async fn stage_non_fish_candidate_v1(
        &mut self,
        candidate: FishingCatchBranch,
    ) -> Result<PendingManualFishingNonFishReceiptV1, ManualFishingCastOwnerError> {
        let outcome = self.preview_non_fish_candidate_v1(candidate)?;
        let delivery = deliver_fishing_non_fish_outcome_v1(
            &mut self.tx,
            self.preflight.operation_id,
            self.preflight.player_id,
            &outcome,
        )
        .await?;
        let progression_outcome = match &outcome {
            FishingResolvedNonFishOutcomeV1::Junk { .. } => {
                ManualFishingSuccessfulProgressionOutcomeV1::Junk
            }
            FishingResolvedNonFishOutcomeV1::Treasure { payloads, .. } => {
                ManualFishingSuccessfulProgressionOutcomeV1::Treasure {
                    landed_count: u8::try_from(payloads.len())
                        .expect("canonical Treasure count never exceeds three"),
                }
            }
        };
        let progression = settle_manual_fishing_successful_progression_v1(
            &mut self.tx,
            self.preflight.operation_id,
            self.preflight.player_id,
            &progression_outcome,
        )
        .await?;
        Ok(PendingManualFishingNonFishReceiptV1 {
            outcome,
            delivery,
            progression,
        })
    }

    async fn stage_direct_book_candidates_v1(
        &mut self,
        candidates: Vec<FishingDirectBookCandidateV1>,
    ) -> Result<PendingManualFishingDirectBookReceiptV1, ManualFishingCastOwnerError> {
        if candidates.is_empty() || candidates.len() > 3 {
            return Err(ManualFishingCastOwnerError::DirectBookCandidateSequenceMismatch);
        }
        for (slot, candidate) in candidates.iter().enumerate() {
            if candidate.treasure_slot
                != u8::try_from(slot)
                    .map_err(|_| ManualFishingCastOwnerError::DirectBookCandidateSequenceMismatch)?
            {
                return Err(ManualFishingCastOwnerError::DirectBookCandidateSequenceMismatch);
            }
        }

        let landed_count = u8::try_from(candidates.len())
            .map_err(|_| ManualFishingCastOwnerError::DirectBookCandidateSequenceMismatch)?;
        let mut deliveries = Vec::with_capacity(candidates.len());
        for candidate in candidates {
            deliveries.push(
                deliver_fishing_direct_book_v1(
                    &mut self.tx,
                    self.preflight.operation_id,
                    self.preflight.player_id,
                    candidate,
                )
                .await?,
            );
        }
        let progression = settle_manual_fishing_successful_progression_v1(
            &mut self.tx,
            self.preflight.operation_id,
            self.preflight.player_id,
            &ManualFishingSuccessfulProgressionOutcomeV1::Treasure { landed_count },
        )
        .await?;
        Ok(PendingManualFishingDirectBookReceiptV1 {
            deliveries,
            progression,
        })
    }

    /// Selects the real versioned CatchBranch RNG outcome only for a cast whose
    /// authoritative locked Rod/bait state has no Fishing modifiers. This is
    /// still a provisional branch until all cast consequences are finalized.
    pub fn preview_unmodified_base_branch_v1(
        &self,
    ) -> Result<FishingCatchBranch, ManualFishingCastOwnerError> {
        self.ensure_unmodified_cast_v1()?;
        Ok(resolve_manual_fishing_unmodified_base_branch_v1(
            self.preflight.rng,
        )?)
    }

    fn ensure_unmodified_cast_v1(&self) -> Result<(), ManualFishingCastOwnerError> {
        if self.bait.plan.consumed_bait_categories != 0
            || !self.preflight.rod.embedded_enchants.is_empty()
            || matches!(
                self.preflight.rod.kind,
                EquippedFishingRodKind::Ordinary {
                    tier: EquipmentTier::Gold
                }
            )
        {
            return Err(ManualFishingCastOwnerError::ModifiedFishRequiresSharedComposer);
        }
        Ok(())
    }

    fn ensure_treasure_x_only_cast_v1(&self) -> Result<(), ManualFishingCastOwnerError> {
        let EquippedFishingRodKind::Ordinary { tier } = self.preflight.rod.kind else {
            return Err(ManualFishingCastOwnerError::TreasureXRequiresExactLoadout);
        };
        if tier == EquipmentTier::Gold || self.bait.plan.consumed_bait_categories != 0 {
            return Err(ManualFishingCastOwnerError::TreasureXRequiresExactLoadout);
        }
        let [embedded] = self.preflight.rod.embedded_enchants.as_slice() else {
            return Err(ManualFishingCastOwnerError::TreasureXRequiresExactLoadout);
        };
        if embedded.enchant != CanonicalEnchant::FishingRodTreasure
            || embedded.level
                != canonical_enchant_max_resulting_level(CanonicalEnchant::FishingRodTreasure)
        {
            return Err(ManualFishingCastOwnerError::TreasureXRequiresExactLoadout);
        }
        Ok(())
    }

    pub fn preview_treasure_x_branch_v1(
        &self,
    ) -> Result<FishingCatchBranch, ManualFishingCastOwnerError> {
        self.ensure_treasure_x_only_cast_v1()?;
        Ok(resolve_manual_fishing_treasure_x_branch_v1(
            self.preflight.rng,
        )?)
    }

    fn preview_treasure_x_fish_candidate_v1(
        &self,
    ) -> Result<FishingFishInstanceDeliveryRequestV1, ManualFishingCastOwnerError> {
        self.ensure_treasure_x_only_cast_v1()?;
        Ok(preview_manual_fishing_unmodified_fish_candidate_v1(
            self.preflight.rng,
            self.preflight.area_access.area,
            0,
        )?)
    }

    pub fn preview_treasure_x_fish_capability_v1(
        &self,
    ) -> Result<ManualFishingUnmodifiedCapabilityPreviewV1, ManualFishingCastOwnerError> {
        let candidate = self.preview_treasure_x_fish_candidate_v1()?;
        Ok(preview_manual_unmodified_fish_capability_v1(
            self.preflight.area_access.area,
            self.preflight.rod.kind,
            candidate.numeric,
        )?)
    }

    pub fn preview_treasure_x_line_stage_v1(
        &self,
    ) -> Result<ManualFishingUnmodifiedLineStageV1, ManualFishingCastOwnerError> {
        let candidate = self.preview_treasure_x_fish_candidate_v1()?;
        let capability = preview_manual_unmodified_fish_capability_v1(
            self.preflight.area_access.area,
            self.preflight.rod.kind,
            candidate.numeric,
        )?;
        Ok(resolve_manual_unmodified_line_stage_v1(
            self.preflight.rng,
            capability,
        )?)
    }

    pub fn preview_treasure_x_selected_direct_book_v1(
        &self,
    ) -> Result<FishingDirectBookCandidateV1, ManualFishingCastOwnerError> {
        if self.preview_treasure_x_branch_v1()? != FishingCatchBranch::Treasure {
            return Err(ManualFishingCastOwnerError::BookRequiresTreasureBranch);
        }
        match self.preview_non_fish_candidate_v1(FishingCatchBranch::Treasure) {
            Err(ManualFishingCastOwnerError::NonFishRoll(
                FishingNonFishRollError::EnchantBookRequiresDedicatedResolver,
            )) => Ok(resolve_manual_fishing_direct_book_candidate_v1(
                self.preflight.rng,
                0,
            )?),
            Ok(_) => Err(ManualFishingCastOwnerError::BookRequiresSelectedEnchantBook),
            Err(other) => Err(other),
        }
    }

    pub async fn stage_treasure_x_rod_durability_v1(
        &mut self,
    ) -> Result<AppliedFishingRodDurabilityState, ManualFishingCastOwnerError> {
        self.ensure_treasure_x_only_cast_v1()?;
        if let Some(staged) = &self.staged_durability {
            return Ok(staged.applied.clone());
        }
        let branch = self.preview_treasure_x_branch_v1()?;
        let resolution = if branch == FishingCatchBranch::Fish
            && matches!(
                self.preview_treasure_x_line_stage_v1()?,
                ManualFishingUnmodifiedLineStageV1::LineBroken { .. }
            ) {
            FishingRodDurabilityResolution::LineBreak
        } else {
            FishingRodDurabilityResolution::CompletedCastAttempt {
                ordinary_event_prevented_by_unbreaking: false,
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

    fn multi_treasure_only_level_v1(&self) -> Result<u8, ManualFishingCastOwnerError> {
        let EquippedFishingRodKind::Ordinary { tier } = self.preflight.rod.kind else {
            return Err(ManualFishingCastOwnerError::MultiTreasureRequiresExactLoadout);
        };
        if tier == EquipmentTier::Gold || self.bait.plan.consumed_bait_categories != 0 {
            return Err(ManualFishingCastOwnerError::MultiTreasureRequiresExactLoadout);
        }
        let [embedded] = self.preflight.rod.embedded_enchants.as_slice() else {
            return Err(ManualFishingCastOwnerError::MultiTreasureRequiresExactLoadout);
        };
        if embedded.enchant != CanonicalEnchant::MultiTreasure
            || !(1..=MULTI_TREASURE_MAX_LEVEL).contains(&embedded.level)
        {
            return Err(ManualFishingCastOwnerError::MultiTreasureRequiresExactLoadout);
        }
        Ok(embedded.level)
    }

    pub fn preview_multi_treasure_base_branch_v1(
        &self,
    ) -> Result<FishingCatchBranch, ManualFishingCastOwnerError> {
        self.multi_treasure_only_level_v1()?;
        Ok(resolve_manual_fishing_unmodified_base_branch_v1(
            self.preflight.rng,
        )?)
    }

    fn preview_multi_treasure_fish_candidate_v1(
        &self,
    ) -> Result<FishingFishInstanceDeliveryRequestV1, ManualFishingCastOwnerError> {
        self.multi_treasure_only_level_v1()?;
        Ok(preview_manual_fishing_unmodified_fish_candidate_v1(
            self.preflight.rng,
            self.preflight.area_access.area,
            0,
        )?)
    }

    pub fn preview_multi_treasure_fish_capability_v1(
        &self,
    ) -> Result<ManualFishingUnmodifiedCapabilityPreviewV1, ManualFishingCastOwnerError> {
        let candidate = self.preview_multi_treasure_fish_candidate_v1()?;
        Ok(preview_manual_unmodified_fish_capability_v1(
            self.preflight.area_access.area,
            self.preflight.rod.kind,
            candidate.numeric,
        )?)
    }

    pub fn preview_multi_treasure_line_stage_v1(
        &self,
    ) -> Result<ManualFishingUnmodifiedLineStageV1, ManualFishingCastOwnerError> {
        let candidate = self.preview_multi_treasure_fish_candidate_v1()?;
        let capability = preview_manual_unmodified_fish_capability_v1(
            self.preflight.area_access.area,
            self.preflight.rod.kind,
            candidate.numeric,
        )?;
        Ok(resolve_manual_unmodified_line_stage_v1(
            self.preflight.rng,
            capability,
        )?)
    }

    pub fn preview_multi_treasure_selected_direct_books_v1(
        &self,
    ) -> Result<(u8, Vec<FishingDirectBookCandidateV1>), ManualFishingCastOwnerError> {
        let level = self.multi_treasure_only_level_v1()?;
        if self.preview_multi_treasure_base_branch_v1()? != FishingCatchBranch::Treasure {
            return Err(ManualFishingCastOwnerError::BookRequiresTreasureBranch);
        }
        match self.preview_non_fish_candidate_v1(FishingCatchBranch::Treasure) {
            Err(ManualFishingCastOwnerError::NonFishRoll(
                FishingNonFishRollError::EnchantBookRequiresDedicatedResolver,
            )) => {
                let count =
                    resolve_manual_fishing_multi_treasure_count_v1(self.preflight.rng, level)?;
                let mut candidates = Vec::with_capacity(usize::from(count));
                for treasure_slot in 0..count {
                    candidates.push(resolve_manual_fishing_direct_book_candidate_v1(
                        self.preflight.rng,
                        treasure_slot,
                    )?);
                }
                Ok((count, candidates))
            }
            Ok(_) => Err(ManualFishingCastOwnerError::BookRequiresSelectedEnchantBook),
            Err(other) => Err(other),
        }
    }

    pub async fn stage_multi_treasure_rod_durability_v1(
        &mut self,
    ) -> Result<AppliedFishingRodDurabilityState, ManualFishingCastOwnerError> {
        self.multi_treasure_only_level_v1()?;
        if let Some(staged) = &self.staged_durability {
            return Ok(staged.applied.clone());
        }
        let branch = self.preview_multi_treasure_base_branch_v1()?;
        let resolution = if branch == FishingCatchBranch::Fish
            && matches!(
                self.preview_multi_treasure_line_stage_v1()?,
                ManualFishingUnmodifiedLineStageV1::LineBroken { .. }
            ) {
            FishingRodDurabilityResolution::LineBreak
        } else {
            FishingRodDurabilityResolution::CompletedCastAttempt {
                ordinary_event_prevented_by_unbreaking: false,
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

    fn multicatch_only_level_v1(&self) -> Result<u8, ManualFishingCastOwnerError> {
        let EquippedFishingRodKind::Ordinary { tier } = self.preflight.rod.kind else {
            return Err(ManualFishingCastOwnerError::MulticatchRequiresExactLoadout);
        };
        if tier == EquipmentTier::Gold || self.bait.plan.consumed_bait_categories != 0 {
            return Err(ManualFishingCastOwnerError::MulticatchRequiresExactLoadout);
        }
        let [embedded] = self.preflight.rod.embedded_enchants.as_slice() else {
            return Err(ManualFishingCastOwnerError::MulticatchRequiresExactLoadout);
        };
        if embedded.enchant != CanonicalEnchant::Multicatch
            || !(1..=MULTICATCH_MAX_LEVEL).contains(&embedded.level)
        {
            return Err(ManualFishingCastOwnerError::MulticatchRequiresExactLoadout);
        }
        Ok(embedded.level)
    }

    pub fn preview_multicatch_base_branch_v1(
        &self,
    ) -> Result<FishingCatchBranch, ManualFishingCastOwnerError> {
        self.multicatch_only_level_v1()?;
        Ok(resolve_manual_fishing_unmodified_base_branch_v1(
            self.preflight.rng,
        )?)
    }

    pub fn preview_multicatch_count_v1(
        &self,
    ) -> Result<ManualFishingMulticatchCountV1, ManualFishingCastOwnerError> {
        let level = self.multicatch_only_level_v1()?;
        Ok(resolve_manual_fishing_multicatch_count_v1(
            self.preflight.rng,
            level,
        )?)
    }

    pub fn preview_multicatch_fish_candidates_v1(
        &self,
    ) -> Result<Vec<FishingFishInstanceDeliveryRequestV1>, ManualFishingCastOwnerError> {
        let count = self.preview_multicatch_count_v1()?;
        let mut candidates = Vec::with_capacity(usize::from(count.fish_count));
        for fish_slot in 0..count.fish_count {
            candidates.push(preview_manual_fishing_unmodified_fish_candidate_v1(
                self.preflight.rng,
                self.preflight.area_access.area,
                fish_slot,
            )?);
        }
        Ok(candidates)
    }

    pub fn preview_multicatch_fish_capability_v1(
        &self,
    ) -> Result<ManualFishingUnmodifiedCapabilityPreviewV1, ManualFishingCastOwnerError> {
        let candidates = self.preview_multicatch_fish_candidates_v1()?;
        let numeric = candidates
            .iter()
            .map(|candidate| candidate.numeric)
            .collect::<Vec<_>>();
        Ok(preview_manual_multicatch_fish_capability_v1(
            self.preflight.area_access.area,
            self.preflight.rod.kind,
            &numeric,
        )?)
    }

    pub fn preview_multicatch_line_stage_v1(
        &self,
    ) -> Result<ManualFishingUnmodifiedLineStageV1, ManualFishingCastOwnerError> {
        let capability = self.preview_multicatch_fish_capability_v1()?;
        Ok(resolve_manual_unmodified_line_stage_v1(
            self.preflight.rng,
            capability,
        )?)
    }

    pub fn preview_multicatch_selected_direct_book_v1(
        &self,
    ) -> Result<FishingDirectBookCandidateV1, ManualFishingCastOwnerError> {
        if self.preview_multicatch_base_branch_v1()? != FishingCatchBranch::Treasure {
            return Err(ManualFishingCastOwnerError::BookRequiresTreasureBranch);
        }
        match self.preview_non_fish_candidate_v1(FishingCatchBranch::Treasure) {
            Err(ManualFishingCastOwnerError::NonFishRoll(
                FishingNonFishRollError::EnchantBookRequiresDedicatedResolver,
            )) => Ok(resolve_manual_fishing_direct_book_candidate_v1(
                self.preflight.rng,
                0,
            )?),
            Ok(_) => Err(ManualFishingCastOwnerError::BookRequiresSelectedEnchantBook),
            Err(other) => Err(other),
        }
    }

    pub async fn stage_multicatch_rod_durability_v1(
        &mut self,
    ) -> Result<AppliedFishingRodDurabilityState, ManualFishingCastOwnerError> {
        self.multicatch_only_level_v1()?;
        if let Some(staged) = &self.staged_durability {
            return Ok(staged.applied.clone());
        }
        let branch = self.preview_multicatch_base_branch_v1()?;
        let resolution = if branch == FishingCatchBranch::Fish
            && matches!(
                self.preview_multicatch_line_stage_v1()?,
                ManualFishingUnmodifiedLineStageV1::LineBroken { .. }
            ) {
            FishingRodDurabilityResolution::LineBreak
        } else {
            FishingRodDurabilityResolution::CompletedCastAttempt {
                ordinary_event_prevented_by_unbreaking: false,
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

    fn ensure_lure_x_only_cast_v1(&self) -> Result<(), ManualFishingCastOwnerError> {
        let EquippedFishingRodKind::Ordinary { tier } = self.preflight.rod.kind else {
            return Err(ManualFishingCastOwnerError::LureXRequiresExactLoadout);
        };
        if tier == EquipmentTier::Gold || self.bait.plan.consumed_bait_categories != 0 {
            return Err(ManualFishingCastOwnerError::LureXRequiresExactLoadout);
        }
        let [embedded] = self.preflight.rod.embedded_enchants.as_slice() else {
            return Err(ManualFishingCastOwnerError::LureXRequiresExactLoadout);
        };
        if embedded.enchant != CanonicalEnchant::Lure
            || embedded.level != canonical_enchant_max_resulting_level(CanonicalEnchant::Lure)
        {
            return Err(ManualFishingCastOwnerError::LureXRequiresExactLoadout);
        }
        Ok(())
    }

    /// Resolves the exact Lure-X-only manual Fishing cooldown through the existing
    /// shared action-speed bucket and canonical Mine/Fish floor.
    pub fn preview_lure_x_cooldown_v1(
        &self,
    ) -> Result<ManualMineFishCooldownPolicy, ManualFishingCastOwnerError> {
        self.ensure_lure_x_only_cast_v1()?;
        lure_x_cooldown_policy_v1()
    }

    pub fn preview_lure_x_base_branch_v1(
        &self,
    ) -> Result<FishingCatchBranch, ManualFishingCastOwnerError> {
        self.ensure_lure_x_only_cast_v1()?;
        Ok(resolve_manual_fishing_unmodified_base_branch_v1(
            self.preflight.rng,
        )?)
    }

    fn preview_lure_x_fish_candidate_v1(
        &self,
        fish_slot: u8,
    ) -> Result<FishingFishInstanceDeliveryRequestV1, ManualFishingCastOwnerError> {
        self.ensure_lure_x_only_cast_v1()?;
        Ok(preview_manual_fishing_unmodified_fish_candidate_v1(
            self.preflight.rng,
            self.preflight.area_access.area,
            fish_slot,
        )?)
    }

    pub fn preview_lure_x_fish_capability_v1(
        &self,
        fish_slot: u8,
    ) -> Result<ManualFishingUnmodifiedCapabilityPreviewV1, ManualFishingCastOwnerError> {
        let candidate = self.preview_lure_x_fish_candidate_v1(fish_slot)?;
        Ok(preview_manual_unmodified_fish_capability_v1(
            self.preflight.area_access.area,
            self.preflight.rod.kind,
            candidate.numeric,
        )?)
    }

    pub fn preview_lure_x_line_stage_v1(
        &self,
        fish_slot: u8,
    ) -> Result<ManualFishingUnmodifiedLineStageV1, ManualFishingCastOwnerError> {
        let candidate = self.preview_lure_x_fish_candidate_v1(fish_slot)?;
        let capability = preview_manual_unmodified_fish_capability_v1(
            self.preflight.area_access.area,
            self.preflight.rod.kind,
            candidate.numeric,
        )?;
        Ok(resolve_manual_unmodified_line_stage_v1(
            self.preflight.rng,
            capability,
        )?)
    }

    pub fn preview_lure_x_selected_direct_book_v1(
        &self,
    ) -> Result<FishingDirectBookCandidateV1, ManualFishingCastOwnerError> {
        if self.preview_lure_x_base_branch_v1()? != FishingCatchBranch::Treasure {
            return Err(ManualFishingCastOwnerError::BookRequiresTreasureBranch);
        }
        match self.preview_non_fish_candidate_v1(FishingCatchBranch::Treasure) {
            Err(ManualFishingCastOwnerError::NonFishRoll(
                FishingNonFishRollError::EnchantBookRequiresDedicatedResolver,
            )) => Ok(resolve_manual_fishing_direct_book_candidate_v1(
                self.preflight.rng,
                0,
            )?),
            Ok(_) => Err(ManualFishingCastOwnerError::BookRequiresSelectedEnchantBook),
            Err(other) => Err(other),
        }
    }

    pub async fn stage_lure_x_rod_durability_v1(
        &mut self,
    ) -> Result<AppliedFishingRodDurabilityState, ManualFishingCastOwnerError> {
        self.ensure_lure_x_only_cast_v1()?;
        if let Some(staged) = &self.staged_durability {
            return Ok(staged.applied.clone());
        }
        let branch = self.preview_lure_x_base_branch_v1()?;
        let resolution = if branch == FishingCatchBranch::Fish
            && matches!(
                self.preview_lure_x_line_stage_v1(0)?,
                ManualFishingUnmodifiedLineStageV1::LineBroken { .. }
            ) {
            FishingRodDurabilityResolution::LineBreak
        } else {
            FishingRodDurabilityResolution::CompletedCastAttempt {
                ordinary_event_prevented_by_unbreaking: false,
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

    fn bait_rack_only_level_v1(&self) -> Result<u8, ManualFishingCastOwnerError> {
        let EquippedFishingRodKind::Ordinary { tier } = self.preflight.rod.kind else {
            return Err(ManualFishingCastOwnerError::BaitRackRequiresExactLoadout);
        };
        if tier == EquipmentTier::Gold || self.bait.plan.consumed_bait_categories != 0 {
            return Err(ManualFishingCastOwnerError::BaitRackRequiresExactLoadout);
        }
        let [embedded] = self.preflight.rod.embedded_enchants.as_slice() else {
            return Err(ManualFishingCastOwnerError::BaitRackRequiresExactLoadout);
        };
        if embedded.enchant != CanonicalEnchant::BaitRack
            || !(1..=BAIT_RACK_MAX_LEVEL).contains(&embedded.level)
        {
            return Err(ManualFishingCastOwnerError::BaitRackRequiresExactLoadout);
        }
        Ok(embedded.level)
    }

    pub fn preview_bait_rack_base_branch_v1(
        &self,
    ) -> Result<FishingCatchBranch, ManualFishingCastOwnerError> {
        self.bait_rack_only_level_v1()?;
        Ok(resolve_manual_fishing_unmodified_base_branch_v1(
            self.preflight.rng,
        )?)
    }

    fn preview_bait_rack_fish_candidate_v1(
        &self,
        fish_slot: u8,
    ) -> Result<FishingFishInstanceDeliveryRequestV1, ManualFishingCastOwnerError> {
        self.bait_rack_only_level_v1()?;
        Ok(preview_manual_fishing_unmodified_fish_candidate_v1(
            self.preflight.rng,
            self.preflight.area_access.area,
            fish_slot,
        )?)
    }

    fn preview_bait_rack_fish_capability_v1(
        &self,
        fish_slot: u8,
    ) -> Result<ManualFishingUnmodifiedCapabilityPreviewV1, ManualFishingCastOwnerError> {
        let candidate = self.preview_bait_rack_fish_candidate_v1(fish_slot)?;
        Ok(preview_manual_unmodified_fish_capability_v1(
            self.preflight.area_access.area,
            self.preflight.rod.kind,
            candidate.numeric,
        )?)
    }

    pub fn preview_bait_rack_line_stage_v1(
        &self,
        fish_slot: u8,
    ) -> Result<ManualFishingUnmodifiedLineStageV1, ManualFishingCastOwnerError> {
        let capability = self.preview_bait_rack_fish_capability_v1(fish_slot)?;
        Ok(resolve_manual_unmodified_line_stage_v1(
            self.preflight.rng,
            capability,
        )?)
    }

    pub fn preview_bait_rack_selected_direct_book_v1(
        &self,
    ) -> Result<FishingDirectBookCandidateV1, ManualFishingCastOwnerError> {
        if self.preview_bait_rack_base_branch_v1()? != FishingCatchBranch::Treasure {
            return Err(ManualFishingCastOwnerError::BookRequiresTreasureBranch);
        }
        match self.preview_non_fish_candidate_v1(FishingCatchBranch::Treasure) {
            Err(ManualFishingCastOwnerError::NonFishRoll(
                FishingNonFishRollError::EnchantBookRequiresDedicatedResolver,
            )) => Ok(resolve_manual_fishing_direct_book_candidate_v1(
                self.preflight.rng,
                0,
            )?),
            Ok(_) => Err(ManualFishingCastOwnerError::BookRequiresSelectedEnchantBook),
            Err(other) => Err(other),
        }
    }

    pub async fn stage_bait_rack_rod_durability_v1(
        &mut self,
    ) -> Result<AppliedFishingRodDurabilityState, ManualFishingCastOwnerError> {
        self.bait_rack_only_level_v1()?;
        if let Some(staged) = &self.staged_durability {
            return Ok(staged.applied.clone());
        }
        let branch = self.preview_bait_rack_base_branch_v1()?;
        let resolution = if branch == FishingCatchBranch::Fish
            && matches!(
                self.preview_bait_rack_line_stage_v1(0)?,
                ManualFishingUnmodifiedLineStageV1::LineBroken { .. }
            ) {
            FishingRodDurabilityResolution::LineBreak
        } else {
            FishingRodDurabilityResolution::CompletedCastAttempt {
                ordinary_event_prevented_by_unbreaking: false,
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

    fn ensure_school_bait_only_cast_v1(&self) -> Result<(), ManualFishingCastOwnerError> {
        let EquippedFishingRodKind::Ordinary { tier } = self.preflight.rod.kind else {
            return Err(ManualFishingCastOwnerError::SchoolBaitRequiresExactLoadout);
        };
        if tier == EquipmentTier::Gold || !self.preflight.rod.embedded_enchants.is_empty() {
            return Err(ManualFishingCastOwnerError::SchoolBaitRequiresExactLoadout);
        }
        if self.bait.plan.consumed_bait_categories != 1 {
            return Err(ManualFishingCastOwnerError::SchoolBaitRequiresExactLoadout);
        }
        let mut consumed = self
            .bait
            .plan
            .entries
            .iter()
            .filter(|entry| entry.action == FishingBaitCastConsumptionAction::ConsumeForCast);
        let Some(entry) = consumed.next() else {
            return Err(ManualFishingCastOwnerError::SchoolBaitRequiresExactLoadout);
        };
        if entry.bait != FishingBait::School || consumed.next().is_some() {
            return Err(ManualFishingCastOwnerError::SchoolBaitRequiresExactLoadout);
        }
        Ok(())
    }

    pub fn preview_school_bait_base_branch_v1(
        &self,
    ) -> Result<FishingCatchBranch, ManualFishingCastOwnerError> {
        self.ensure_school_bait_only_cast_v1()?;
        Ok(resolve_manual_fishing_unmodified_base_branch_v1(
            self.preflight.rng,
        )?)
    }

    pub fn preview_school_bait_quantity_v1(
        &self,
    ) -> Result<ManualFishingSchoolBaitQuantityV1, ManualFishingCastOwnerError> {
        if self.preview_school_bait_base_branch_v1()? != FishingCatchBranch::Fish {
            return Err(ManualFishingCastOwnerError::SchoolBaitRequiresFishBranch);
        }
        Ok(resolve_manual_fishing_school_bait_quantity_v1(
            self.preflight.rng,
            1,
        )?)
    }

    pub fn preview_school_bait_fish_candidates_v1(
        &self,
    ) -> Result<Vec<FishingFishInstanceDeliveryRequestV1>, ManualFishingCastOwnerError> {
        let quantity = self.preview_school_bait_quantity_v1()?;
        let fish_count = quantity.quantity.final_fish_count();
        let mut candidates = Vec::with_capacity(usize::from(fish_count));
        for fish_slot in 0..fish_count {
            candidates.push(preview_manual_fishing_unmodified_fish_candidate_v1(
                self.preflight.rng,
                self.preflight.area_access.area,
                fish_slot,
            )?);
        }
        Ok(candidates)
    }

    pub fn preview_school_bait_fish_capability_v1(
        &self,
    ) -> Result<ManualFishingUnmodifiedCapabilityPreviewV1, ManualFishingCastOwnerError> {
        let candidates = self.preview_school_bait_fish_candidates_v1()?;
        let numeric = candidates
            .iter()
            .map(|candidate| candidate.numeric)
            .collect::<Vec<_>>();
        Ok(preview_manual_school_bait_fish_capability_v1(
            self.preflight.area_access.area,
            self.preflight.rod.kind,
            &numeric,
        )?)
    }

    pub fn preview_school_bait_line_stage_v1(
        &self,
    ) -> Result<ManualFishingUnmodifiedLineStageV1, ManualFishingCastOwnerError> {
        let capability = self.preview_school_bait_fish_capability_v1()?;
        Ok(resolve_manual_unmodified_line_stage_v1(
            self.preflight.rng,
            capability,
        )?)
    }

    pub fn preview_school_bait_selected_direct_book_v1(
        &self,
    ) -> Result<FishingDirectBookCandidateV1, ManualFishingCastOwnerError> {
        if self.preview_school_bait_base_branch_v1()? != FishingCatchBranch::Treasure {
            return Err(ManualFishingCastOwnerError::BookRequiresTreasureBranch);
        }
        match self.preview_non_fish_candidate_v1(FishingCatchBranch::Treasure) {
            Err(ManualFishingCastOwnerError::NonFishRoll(
                FishingNonFishRollError::EnchantBookRequiresDedicatedResolver,
            )) => Ok(resolve_manual_fishing_direct_book_candidate_v1(
                self.preflight.rng,
                0,
            )?),
            Ok(_) => Err(ManualFishingCastOwnerError::BookRequiresSelectedEnchantBook),
            Err(other) => Err(other),
        }
    }

    pub async fn stage_school_bait_rod_durability_v1(
        &mut self,
    ) -> Result<AppliedFishingRodDurabilityState, ManualFishingCastOwnerError> {
        self.ensure_school_bait_only_cast_v1()?;
        if let Some(staged) = &self.staged_durability {
            return Ok(staged.applied.clone());
        }
        let branch = self.preview_school_bait_base_branch_v1()?;
        let resolution = if branch == FishingCatchBranch::Fish
            && matches!(
                self.preview_school_bait_line_stage_v1()?,
                ManualFishingUnmodifiedLineStageV1::LineBroken { .. }
            ) {
            FishingRodDurabilityResolution::LineBreak
        } else {
            FishingRodDurabilityResolution::CompletedCastAttempt {
                ordinary_event_prevented_by_unbreaking: false,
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

    fn ensure_sturdy_bait_only_cast_v1(&self) -> Result<(), ManualFishingCastOwnerError> {
        let EquippedFishingRodKind::Ordinary { tier } = self.preflight.rod.kind else {
            return Err(ManualFishingCastOwnerError::SturdyBaitRequiresExactLoadout);
        };
        if tier == EquipmentTier::Gold || !self.preflight.rod.embedded_enchants.is_empty() {
            return Err(ManualFishingCastOwnerError::SturdyBaitRequiresExactLoadout);
        }
        if self.bait.plan.consumed_bait_categories != 1 {
            return Err(ManualFishingCastOwnerError::SturdyBaitRequiresExactLoadout);
        }
        let mut consumed = self
            .bait
            .plan
            .entries
            .iter()
            .filter(|entry| entry.action == FishingBaitCastConsumptionAction::ConsumeForCast);
        let Some(entry) = consumed.next() else {
            return Err(ManualFishingCastOwnerError::SturdyBaitRequiresExactLoadout);
        };
        if entry.bait != FishingBait::Sturdy || consumed.next().is_some() {
            return Err(ManualFishingCastOwnerError::SturdyBaitRequiresExactLoadout);
        }
        Ok(())
    }

    pub fn preview_sturdy_bait_base_branch_v1(
        &self,
    ) -> Result<FishingCatchBranch, ManualFishingCastOwnerError> {
        self.ensure_sturdy_bait_only_cast_v1()?;
        Ok(resolve_manual_fishing_unmodified_base_branch_v1(
            self.preflight.rng,
        )?)
    }

    fn preview_sturdy_bait_fish_candidate_v1(
        &self,
        fish_slot: u8,
    ) -> Result<FishingFishInstanceDeliveryRequestV1, ManualFishingCastOwnerError> {
        self.ensure_sturdy_bait_only_cast_v1()?;
        Ok(preview_manual_fishing_unmodified_fish_candidate_v1(
            self.preflight.rng,
            self.preflight.area_access.area,
            fish_slot,
        )?)
    }

    pub fn preview_sturdy_bait_fish_capability_v1(
        &self,
        fish_slot: u8,
    ) -> Result<ManualFishingUnmodifiedCapabilityPreviewV1, ManualFishingCastOwnerError> {
        let candidate = self.preview_sturdy_bait_fish_candidate_v1(fish_slot)?;
        Ok(preview_manual_sturdy_bait_fish_capability_v1(
            self.preflight.area_access.area,
            self.preflight.rod.kind,
            candidate.numeric,
        )?)
    }

    pub fn preview_sturdy_bait_line_stage_v1(
        &self,
        fish_slot: u8,
    ) -> Result<ManualFishingUnmodifiedLineStageV1, ManualFishingCastOwnerError> {
        let capability = self.preview_sturdy_bait_fish_capability_v1(fish_slot)?;
        Ok(resolve_manual_sturdy_bait_line_stage_v1(
            self.preflight.rng,
            capability,
        )?)
    }

    pub fn preview_sturdy_bait_selected_direct_book_v1(
        &self,
    ) -> Result<FishingDirectBookCandidateV1, ManualFishingCastOwnerError> {
        if self.preview_sturdy_bait_base_branch_v1()? != FishingCatchBranch::Treasure {
            return Err(ManualFishingCastOwnerError::BookRequiresTreasureBranch);
        }
        match self.preview_non_fish_candidate_v1(FishingCatchBranch::Treasure) {
            Err(ManualFishingCastOwnerError::NonFishRoll(
                FishingNonFishRollError::EnchantBookRequiresDedicatedResolver,
            )) => Ok(resolve_manual_fishing_direct_book_candidate_v1(
                self.preflight.rng,
                0,
            )?),
            Ok(_) => Err(ManualFishingCastOwnerError::BookRequiresSelectedEnchantBook),
            Err(other) => Err(other),
        }
    }

    pub async fn stage_sturdy_bait_rod_durability_v1(
        &mut self,
    ) -> Result<AppliedFishingRodDurabilityState, ManualFishingCastOwnerError> {
        self.ensure_sturdy_bait_only_cast_v1()?;
        if let Some(staged) = &self.staged_durability {
            return Ok(staged.applied.clone());
        }
        let branch = self.preview_sturdy_bait_base_branch_v1()?;
        let resolution = if branch == FishingCatchBranch::Fish
            && matches!(
                self.preview_sturdy_bait_line_stage_v1(0)?,
                ManualFishingUnmodifiedLineStageV1::LineBroken { .. }
            ) {
            FishingRodDurabilityResolution::LineBreak
        } else {
            FishingRodDurabilityResolution::CompletedCastAttempt {
                ordinary_event_prevented_by_unbreaking: false,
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

    fn sharp_hook_only_level_v1(&self) -> Result<u8, ManualFishingCastOwnerError> {
        let EquippedFishingRodKind::Ordinary { tier } = self.preflight.rod.kind else {
            return Err(ManualFishingCastOwnerError::SharpHookRequiresExactLoadout);
        };
        if tier == EquipmentTier::Gold || self.bait.plan.consumed_bait_categories != 0 {
            return Err(ManualFishingCastOwnerError::SharpHookRequiresExactLoadout);
        }
        let [embedded] = self.preflight.rod.embedded_enchants.as_slice() else {
            return Err(ManualFishingCastOwnerError::SharpHookRequiresExactLoadout);
        };
        if embedded.enchant != CanonicalEnchant::SharpHook
            || !(1..=SHARP_HOOK_MAX_LEVEL).contains(&embedded.level)
        {
            return Err(ManualFishingCastOwnerError::SharpHookRequiresExactLoadout);
        }
        Ok(embedded.level)
    }

    pub fn preview_sharp_hook_base_branch_v1(
        &self,
    ) -> Result<FishingCatchBranch, ManualFishingCastOwnerError> {
        self.sharp_hook_only_level_v1()?;
        Ok(resolve_manual_fishing_unmodified_base_branch_v1(
            self.preflight.rng,
        )?)
    }

    fn preview_sharp_hook_fish_candidate_v1(
        &self,
        fish_slot: u8,
    ) -> Result<FishingFishInstanceDeliveryRequestV1, ManualFishingCastOwnerError> {
        self.sharp_hook_only_level_v1()?;
        Ok(preview_manual_fishing_unmodified_fish_candidate_v1(
            self.preflight.rng,
            self.preflight.area_access.area,
            fish_slot,
        )?)
    }

    pub fn preview_sharp_hook_fish_capability_v1(
        &self,
        fish_slot: u8,
    ) -> Result<ManualFishingUnmodifiedCapabilityPreviewV1, ManualFishingCastOwnerError> {
        let level = self.sharp_hook_only_level_v1()?;
        let candidate = self.preview_sharp_hook_fish_candidate_v1(fish_slot)?;
        let baseline = preview_manual_unmodified_fish_capability_v1(
            self.preflight.area_access.area,
            self.preflight.rod.kind,
            candidate.numeric,
        )?;
        Ok(match baseline {
            ManualFishingUnmodifiedCapabilityPreviewV1::OverCapPending {
                ratio,
                line_break,
                ..
            } => ManualFishingUnmodifiedCapabilityPreviewV1::OverCapPending {
                ratio,
                line_break,
                catch_chance: preview_over_cap_catch_chance(ratio, Some(level))?,
            },
            other => other,
        })
    }

    pub fn preview_sharp_hook_line_stage_v1(
        &self,
        fish_slot: u8,
    ) -> Result<ManualFishingUnmodifiedLineStageV1, ManualFishingCastOwnerError> {
        let capability = self.preview_sharp_hook_fish_capability_v1(fish_slot)?;
        Ok(resolve_manual_unmodified_line_stage_v1(
            self.preflight.rng,
            capability,
        )?)
    }

    pub fn preview_sharp_hook_selected_direct_book_v1(
        &self,
    ) -> Result<FishingDirectBookCandidateV1, ManualFishingCastOwnerError> {
        if self.preview_sharp_hook_base_branch_v1()? != FishingCatchBranch::Treasure {
            return Err(ManualFishingCastOwnerError::BookRequiresTreasureBranch);
        }
        match self.preview_non_fish_candidate_v1(FishingCatchBranch::Treasure) {
            Err(ManualFishingCastOwnerError::NonFishRoll(
                FishingNonFishRollError::EnchantBookRequiresDedicatedResolver,
            )) => Ok(resolve_manual_fishing_direct_book_candidate_v1(
                self.preflight.rng,
                0,
            )?),
            Ok(_) => Err(ManualFishingCastOwnerError::BookRequiresSelectedEnchantBook),
            Err(other) => Err(other),
        }
    }

    pub async fn stage_sharp_hook_rod_durability_v1(
        &mut self,
    ) -> Result<AppliedFishingRodDurabilityState, ManualFishingCastOwnerError> {
        self.sharp_hook_only_level_v1()?;
        if let Some(staged) = &self.staged_durability {
            return Ok(staged.applied.clone());
        }
        let branch = self.preview_sharp_hook_base_branch_v1()?;
        let resolution = if branch == FishingCatchBranch::Fish
            && matches!(
                self.preview_sharp_hook_line_stage_v1(0)?,
                ManualFishingUnmodifiedLineStageV1::LineBroken { .. }
            ) {
            FishingRodDurabilityResolution::LineBreak
        } else {
            FishingRodDurabilityResolution::CompletedCastAttempt {
                ordinary_event_prevented_by_unbreaking: false,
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

    fn strengthen_only_level_v1(&self) -> Result<u8, ManualFishingCastOwnerError> {
        let EquippedFishingRodKind::Ordinary { tier } = self.preflight.rod.kind else {
            return Err(ManualFishingCastOwnerError::StrengthenRequiresExactLoadout);
        };
        if tier == EquipmentTier::Gold || self.bait.plan.consumed_bait_categories != 0 {
            return Err(ManualFishingCastOwnerError::StrengthenRequiresExactLoadout);
        }
        let [embedded] = self.preflight.rod.embedded_enchants.as_slice() else {
            return Err(ManualFishingCastOwnerError::StrengthenRequiresExactLoadout);
        };
        if embedded.enchant != CanonicalEnchant::Strengthen
            || !(1..=STRENGTHEN_MAX_LEVEL).contains(&embedded.level)
        {
            return Err(ManualFishingCastOwnerError::StrengthenRequiresExactLoadout);
        }
        Ok(embedded.level)
    }

    pub fn preview_strengthen_base_branch_v1(
        &self,
    ) -> Result<FishingCatchBranch, ManualFishingCastOwnerError> {
        self.strengthen_only_level_v1()?;
        Ok(resolve_manual_fishing_unmodified_base_branch_v1(
            self.preflight.rng,
        )?)
    }

    fn preview_strengthen_fish_candidate_v1(
        &self,
        fish_slot: u8,
    ) -> Result<FishingFishInstanceDeliveryRequestV1, ManualFishingCastOwnerError> {
        self.strengthen_only_level_v1()?;
        Ok(preview_manual_fishing_unmodified_fish_candidate_v1(
            self.preflight.rng,
            self.preflight.area_access.area,
            fish_slot,
        )?)
    }

    pub fn preview_strengthen_fish_capability_v1(
        &self,
        fish_slot: u8,
    ) -> Result<ManualFishingUnmodifiedCapabilityPreviewV1, ManualFishingCastOwnerError> {
        let level = self.strengthen_only_level_v1()?;
        let candidate = self.preview_strengthen_fish_candidate_v1(fish_slot)?;
        Ok(preview_manual_strengthen_fish_capability_v1(
            self.preflight.area_access.area,
            self.preflight.rod.kind,
            candidate.numeric,
            level,
        )?)
    }

    pub fn preview_strengthen_line_stage_v1(
        &self,
        fish_slot: u8,
    ) -> Result<ManualFishingUnmodifiedLineStageV1, ManualFishingCastOwnerError> {
        let capability = self.preview_strengthen_fish_capability_v1(fish_slot)?;
        Ok(resolve_manual_unmodified_line_stage_v1(
            self.preflight.rng,
            capability,
        )?)
    }

    pub fn preview_strengthen_selected_direct_book_v1(
        &self,
    ) -> Result<FishingDirectBookCandidateV1, ManualFishingCastOwnerError> {
        if self.preview_strengthen_base_branch_v1()? != FishingCatchBranch::Treasure {
            return Err(ManualFishingCastOwnerError::BookRequiresTreasureBranch);
        }
        match self.preview_non_fish_candidate_v1(FishingCatchBranch::Treasure) {
            Err(ManualFishingCastOwnerError::NonFishRoll(
                FishingNonFishRollError::EnchantBookRequiresDedicatedResolver,
            )) => Ok(resolve_manual_fishing_direct_book_candidate_v1(
                self.preflight.rng,
                0,
            )?),
            Ok(_) => Err(ManualFishingCastOwnerError::BookRequiresSelectedEnchantBook),
            Err(other) => Err(other),
        }
    }

    pub async fn stage_strengthen_rod_durability_v1(
        &mut self,
    ) -> Result<AppliedFishingRodDurabilityState, ManualFishingCastOwnerError> {
        self.strengthen_only_level_v1()?;
        if let Some(staged) = &self.staged_durability {
            return Ok(staged.applied.clone());
        }
        let branch = self.preview_strengthen_base_branch_v1()?;
        let resolution = if branch == FishingCatchBranch::Fish
            && matches!(
                self.preview_strengthen_line_stage_v1(0)?,
                ManualFishingUnmodifiedLineStageV1::LineBroken { .. }
            ) {
            FishingRodDurabilityResolution::LineBreak
        } else {
            FishingRodDurabilityResolution::CompletedCastAttempt {
                ordinary_event_prevented_by_unbreaking: false,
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

    fn ensure_unbreaking_x_only_cast_v1(&self) -> Result<(), ManualFishingCastOwnerError> {
        let EquippedFishingRodKind::Ordinary { tier } = self.preflight.rod.kind else {
            return Err(ManualFishingCastOwnerError::UnbreakingXRequiresExactLoadout);
        };
        if tier == EquipmentTier::Gold || self.bait.plan.consumed_bait_categories != 0 {
            return Err(ManualFishingCastOwnerError::UnbreakingXRequiresExactLoadout);
        }
        let [embedded] = self.preflight.rod.embedded_enchants.as_slice() else {
            return Err(ManualFishingCastOwnerError::UnbreakingXRequiresExactLoadout);
        };
        if embedded.enchant != CanonicalEnchant::Unbreaking
            || embedded.level != canonical_enchant_max_resulting_level(CanonicalEnchant::Unbreaking)
        {
            return Err(ManualFishingCastOwnerError::UnbreakingXRequiresExactLoadout);
        }
        Ok(())
    }

    /// Resolves the base Fish/Junk/Treasure branch for the narrow Unbreaking-X-only
    /// loadout. Unbreaking X affects only the ordinary Rod wear event, never branch
    /// weights or Fish identity, so the canonical 176/17/7 branch draw remains exact.
    pub fn preview_unbreaking_x_base_branch_v1(
        &self,
    ) -> Result<FishingCatchBranch, ManualFishingCastOwnerError> {
        self.ensure_unbreaking_x_only_cast_v1()?;
        Ok(resolve_manual_fishing_unmodified_base_branch_v1(
            self.preflight.rng,
        )?)
    }

    fn preview_unbreaking_x_fish_candidate_v1(
        &self,
        fish_slot: u8,
    ) -> Result<FishingFishInstanceDeliveryRequestV1, ManualFishingCastOwnerError> {
        self.ensure_unbreaking_x_only_cast_v1()?;
        Ok(preview_manual_fishing_unmodified_fish_candidate_v1(
            self.preflight.rng,
            self.preflight.area_access.area,
            fish_slot,
        )?)
    }

    pub fn preview_unbreaking_x_fish_capability_v1(
        &self,
        fish_slot: u8,
    ) -> Result<ManualFishingUnmodifiedCapabilityPreviewV1, ManualFishingCastOwnerError> {
        let candidate = self.preview_unbreaking_x_fish_candidate_v1(fish_slot)?;
        Ok(preview_manual_unmodified_fish_capability_v1(
            self.preflight.area_access.area,
            self.preflight.rod.kind,
            candidate.numeric,
        )?)
    }

    pub fn preview_unbreaking_x_line_stage_v1(
        &self,
        fish_slot: u8,
    ) -> Result<ManualFishingUnmodifiedLineStageV1, ManualFishingCastOwnerError> {
        let candidate = self.preview_unbreaking_x_fish_candidate_v1(fish_slot)?;
        let capability = preview_manual_unmodified_fish_capability_v1(
            self.preflight.area_access.area,
            self.preflight.rod.kind,
            candidate.numeric,
        )?;
        Ok(resolve_manual_unmodified_line_stage_v1(
            self.preflight.rng,
            capability,
        )?)
    }

    /// Resolves the exact operation-pinned 20% Unbreaking X prevention draw for the
    /// one normal durability event. This is never consulted for a line break.
    pub fn preview_unbreaking_x_ordinary_wear_v1(
        &self,
    ) -> Result<ManualFishingUnbreakingXWearPreviewV1, ManualFishingCastOwnerError> {
        self.ensure_unbreaking_x_only_cast_v1()?;
        Ok(resolve_manual_fishing_unbreaking_x_wear_v1(
            self.preflight.rng,
        )?)
    }

    /// Deterministically previews one base FishInstance candidate from an unmodified cast.
    ///
    /// An active bait, Gold side-grade or any embedded Rod enchant requires later shared
    /// composition; that case fails closed rather than bypassing a modifier. No assets are
    /// issued, and Fish capability/terminal consequences still require the full cast owner.
    pub fn preview_unmodified_fish_candidate_v1(
        &self,
        fish_slot: u8,
    ) -> Result<FishingFishInstanceDeliveryRequestV1, ManualFishingCastOwnerError> {
        self.ensure_unmodified_cast_v1()?;
        Ok(preview_manual_fishing_unmodified_fish_candidate_v1(
            self.preflight.rng,
            self.preflight.area_access.area,
            fish_slot,
        )?)
    }

    /// Previews physical capability for a candidate generated from this same locked
    /// unmodified operation. Over-cap stages remain unresolved and never sample RNG here.
    pub fn preview_unmodified_fish_capability_v1(
        &self,
        fish_slot: u8,
    ) -> Result<ManualFishingUnmodifiedCapabilityPreviewV1, ManualFishingCastOwnerError> {
        let candidate = self.preview_unmodified_fish_candidate_v1(fish_slot)?;
        Ok(preview_manual_unmodified_fish_capability_v1(
            self.preflight.area_access.area,
            self.preflight.rod.kind,
            candidate.numeric,
        )?)
    }

    /// Resolves the pinned LineBreak PPM stage of an unmodified candidate, never a
    /// finished cast. Over-cap line survival still requires catch/escape resolution.
    pub fn preview_unmodified_line_stage_v1(
        &self,
        fish_slot: u8,
    ) -> Result<ManualFishingUnmodifiedLineStageV1, ManualFishingCastOwnerError> {
        let capability = self.preview_unmodified_fish_capability_v1(fish_slot)?;
        Ok(resolve_manual_unmodified_line_stage_v1(
            self.preflight.rng,
            capability,
        )?)
    }

    /// Stages the single unmodified Starter Pool Fish candidate in the still-uncommitted
    /// cast transaction. Starter Pool Fish always lands at the capability stage, so the
    /// physical line-break stage is bypassed. This call does NOT choose the catch branch;
    /// it is a provisional internal composition step, not a completed Fishing cast.
    ///
    /// With no Multicatch/School Bait permitted by the unmodified guard, only fish slot 0
    /// is eligible. The shared unique delivery child ensures repeated staging cannot mint
    /// another ItemInstance. The entire candidate vanishes on pending-owner rollback.
    pub async fn stage_unmodified_starter_pool_fish_v1(
        &mut self,
    ) -> Result<FishingFishInstanceDeliveryReceiptV1, ManualFishingCastOwnerError> {
        if self.preflight.area_access.area != FishingArea::StarterPool {
            return Err(ManualFishingCastOwnerError::ProvisionalFishOutsideStarterPool);
        }
        if self.preview_unmodified_fish_capability_v1(0)?
            != ManualFishingUnmodifiedCapabilityPreviewV1::StarterPoolGuaranteedLanded
        {
            return Err(ManualFishingCastOwnerError::ProvisionalFishOutsideStarterPool);
        }
        let request = self.preview_unmodified_fish_candidate_v1(0)?;
        Ok(deliver_fishing_fish_instance_v1(
            &mut self.tx,
            self.preflight.operation_id,
            self.preflight.player_id,
            request,
        )
        .await?)
    }

    /// Resolves the actual zero-modifier CatchBranch RNG result, then stages its
    /// matching unique Fish or non-book Junk/Treasure and exact successful XP under
    /// the same still-uncommitted transaction.
    ///
    /// This path is deliberately restricted to the unbreakable Starter Basic Rod
    /// in Starter Pool, where Fish physically lands without line risk, and to casts
    /// with no active bait or enchants. Direct Enchant Book outcomes use the dedicated
    /// unique-Book delivery/progression path in the same transaction.
    ///
    /// A same-operation repeated call replays the original item/XP child receipts.
    /// These staged effects persist only if the matching terminal owner finalizes the
    /// operation; otherwise transaction rollback removes them.
    pub async fn stage_unmodified_starter_base_outcome_v1(
        &mut self,
    ) -> Result<PendingManualFishingStarterBaseOutcomeV1, ManualFishingCastOwnerError> {
        if self.preflight.area_access.area != FishingArea::StarterPool
            || self.preflight.rod.kind != EquippedFishingRodKind::StarterBasic
        {
            return Err(ManualFishingCastOwnerError::StarterBaselineRequiresStarterBasic);
        }
        let selected = self.preview_unmodified_base_branch_v1()?;
        match selected {
            FishingCatchBranch::Fish => {
                let delivery = self.stage_unmodified_starter_pool_fish_v1().await?;
                let progression = settle_manual_fishing_successful_progression_v1(
                    &mut self.tx,
                    self.preflight.operation_id,
                    self.preflight.player_id,
                    &ManualFishingSuccessfulProgressionOutcomeV1::Fish {
                        landed_rarities: vec![delivery.rarity],
                    },
                )
                .await?;
                Ok(PendingManualFishingStarterBaseOutcomeV1::Fish {
                    delivery,
                    progression,
                })
            }
            FishingCatchBranch::Junk | FishingCatchBranch::Treasure => {
                match self.stage_non_fish_candidate_v1(selected).await {
                    Ok(staged) => Ok(PendingManualFishingStarterBaseOutcomeV1::NonFish { staged }),
                    Err(ManualFishingCastOwnerError::NonFishRoll(
                        FishingNonFishRollError::EnchantBookRequiresDedicatedResolver,
                    )) => {
                        let candidate = self.preview_unmodified_selected_direct_book_v1()?;
                        let staged = self
                            .stage_direct_book_candidates_v1(vec![candidate])
                            .await?;
                        Ok(PendingManualFishingStarterBaseOutcomeV1::DirectBook { staged })
                    }
                    Err(other) => Err(other),
                }
            }
        }
    }

    /// Stages the Rod consequence of a pinned zero-modifier cast with no user-supplied
    /// outcome or Unbreaking flag. A selected Fish branch resolves LineBreak first;
    /// any surviving/within-capability Fish or non-Fish branch consumes the one
    /// ordinary completed-attempt wear event (Starter Basic stays unbreakable).
    ///
    /// The operation-keyed asset event enforces durable replay, while the transaction-owner
    /// cache also avoids redundant event queries within one attempt. The still-uncommitted transaction
    /// rolls this child back with every other provisional cast mutation unless a matching terminal owner commits.
    pub async fn stage_unmodified_rod_durability_v1(
        &mut self,
    ) -> Result<AppliedFishingRodDurabilityState, ManualFishingCastOwnerError> {
        self.ensure_unmodified_cast_v1()?;
        if let Some(staged) = &self.staged_durability {
            return Ok(staged.applied.clone());
        }
        let branch = self.preview_unmodified_base_branch_v1()?;
        let resolution = if branch == FishingCatchBranch::Fish
            && matches!(
                self.preview_unmodified_line_stage_v1(0)?,
                ManualFishingUnmodifiedLineStageV1::LineBroken { .. }
            ) {
            FishingRodDurabilityResolution::LineBreak
        } else {
            FishingRodDurabilityResolution::CompletedCastAttempt {
                ordinary_event_prevented_by_unbreaking: false,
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

    /// Stages exactly one durability consequence for the narrow Unbreaking-X-only
    /// baseline path. Line-break destruction bypasses Unbreaking entirely; every
    /// other completed attempt uses the versioned Unbreaking wear domain.
    pub async fn stage_unbreaking_x_rod_durability_v1(
        &mut self,
    ) -> Result<AppliedFishingRodDurabilityState, ManualFishingCastOwnerError> {
        self.ensure_unbreaking_x_only_cast_v1()?;
        if let Some(staged) = &self.staged_durability {
            return Ok(staged.applied.clone());
        }
        let branch = self.preview_unbreaking_x_base_branch_v1()?;
        let resolution = if branch == FishingCatchBranch::Fish
            && matches!(
                self.preview_unbreaking_x_line_stage_v1(0)?,
                ManualFishingUnmodifiedLineStageV1::LineBroken { .. }
            ) {
            FishingRodDurabilityResolution::LineBreak
        } else {
            let wear = self.preview_unbreaking_x_ordinary_wear_v1()?;
            FishingRodDurabilityResolution::CompletedCastAttempt {
                ordinary_event_prevented_by_unbreaking: wear.prevented,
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

    /// Composes the actual pinned zero-modifier branch and its physically resolved
    async fn stage_unmodified_landed_fish_v1(
        &mut self,
    ) -> Result<PendingManualFishingUnmodifiedSelectedOutcomeV1, ManualFishingCastOwnerError> {
        let request = self.preview_unmodified_fish_candidate_v1(0)?;
        let delivery = deliver_fishing_fish_instance_v1(
            &mut self.tx,
            self.preflight.operation_id,
            self.preflight.player_id,
            request,
        )
        .await?;
        let progression = settle_manual_fishing_successful_progression_v1(
            &mut self.tx,
            self.preflight.operation_id,
            self.preflight.player_id,
            &ManualFishingSuccessfulProgressionOutcomeV1::Fish {
                landed_rarities: vec![delivery.rarity],
            },
        )
        .await?;
        let durability = self.stage_unmodified_rod_durability_v1().await?;
        Ok(
            PendingManualFishingUnmodifiedSelectedOutcomeV1::LandedFish {
                delivery,
                progression,
                durability,
            },
        )
    }

    /// Fish/Junk/non-book Treasure output, exact successful XP and one Rod event.
    ///
    /// The line-break path destroys the Rod without issuing Fish or successful XP.
    /// A survived over-cap Fish rolls the independent `OverCapCatch` PPM domain: a landed
    /// Fish is delivered exactly like an in-capability catch, while an escape applies only the
    /// single operation-keyed Rod wear event with no Fish or successful XP.
    /// Direct Enchant Book Treasure uses the dedicated unique-Book delivery/progression path.
    ///
    /// This transaction-owned staging method cannot commit the operation or
    /// expose an application adapter; repeated calls replay the same child receipts.
    pub async fn stage_unmodified_selected_outcome_v1(
        &mut self,
    ) -> Result<PendingManualFishingUnmodifiedSelectedOutcomeV1, ManualFishingCastOwnerError> {
        let branch = self.preview_unmodified_base_branch_v1()?;
        match branch {
            FishingCatchBranch::Fish => match self.preview_unmodified_line_stage_v1(0)? {
                ManualFishingUnmodifiedLineStageV1::LineBroken { .. } => {
                    let durability = self.stage_unmodified_rod_durability_v1().await?;
                    Ok(PendingManualFishingUnmodifiedSelectedOutcomeV1::LineBroken { durability })
                }
                ManualFishingUnmodifiedLineStageV1::LineSurvivedOverCapCatchPending { .. } => {
                    let ManualFishingUnmodifiedCapabilityPreviewV1::OverCapPending {
                        catch_chance,
                        ..
                    } = self.preview_unmodified_fish_capability_v1(0)?
                    else {
                        return Err(ManualFishingCastOwnerError::OverCapStageWithoutOverCapPreview);
                    };
                    let draw_ppm = self
                        .preflight
                        .rng
                        .sample_ppm_v1(ManualFishingPpmDrawV1::OverCapCatch)?;
                    match resolve_over_cap_catch_roll_v1(catch_chance, draw_ppm)?.resolution {
                        FishingOverCapCatchRollResolution::Landed => {
                            self.stage_unmodified_landed_fish_v1().await
                        }
                        FishingOverCapCatchRollResolution::Escaped => {
                            let durability = self.stage_unmodified_rod_durability_v1().await?;
                            Ok(
                                PendingManualFishingUnmodifiedSelectedOutcomeV1::OverCapEscaped {
                                    durability,
                                },
                            )
                        }
                    }
                }
                ManualFishingUnmodifiedLineStageV1::LandedWithoutLineRisk => {
                    self.stage_unmodified_landed_fish_v1().await
                }
            },
            FishingCatchBranch::Junk | FishingCatchBranch::Treasure => {
                match self.stage_non_fish_candidate_v1(branch).await {
                    Ok(staged) => {
                        let durability = self.stage_unmodified_rod_durability_v1().await?;
                        Ok(PendingManualFishingUnmodifiedSelectedOutcomeV1::NonFish {
                            staged,
                            durability,
                        })
                    }
                    Err(ManualFishingCastOwnerError::NonFishRoll(
                        FishingNonFishRollError::EnchantBookRequiresDedicatedResolver,
                    )) => {
                        let candidate = self.preview_unmodified_selected_direct_book_v1()?;
                        let staged = self
                            .stage_direct_book_candidates_v1(vec![candidate])
                            .await?;
                        let durability = self.stage_unmodified_rod_durability_v1().await?;
                        Ok(
                            PendingManualFishingUnmodifiedSelectedOutcomeV1::DirectBook {
                                staged,
                                durability,
                            },
                        )
                    }
                    Err(other) => Err(other),
                }
            }
        }
    }

    async fn stage_treasure_x_landed_fish_v1(
        &mut self,
    ) -> Result<PendingManualFishingTreasureXSelectedOutcomeV1, ManualFishingCastOwnerError> {
        let request = self.preview_treasure_x_fish_candidate_v1()?;
        let delivery = deliver_fishing_fish_instance_v1(
            &mut self.tx,
            self.preflight.operation_id,
            self.preflight.player_id,
            request,
        )
        .await?;
        let progression = settle_manual_fishing_successful_progression_v1(
            &mut self.tx,
            self.preflight.operation_id,
            self.preflight.player_id,
            &ManualFishingSuccessfulProgressionOutcomeV1::Fish {
                landed_rarities: vec![delivery.rarity],
            },
        )
        .await?;
        let durability = self.stage_treasure_x_rod_durability_v1().await?;
        Ok(PendingManualFishingTreasureXSelectedOutcomeV1::LandedFish {
            delivery,
            progression,
            durability,
        })
    }

    /// Composes the selected branch for an exact Strengthen-only Rod loadout.
    ///
    /// Strengthen changes only the exact capability ratio. Branch/Fish identity,
    /// non-Fish payloads, successful progression and ordinary wear remain their
    /// canonical baseline owners. A line break stages only Rod destruction; survived
    /// over-cap catch and direct Book delivery remain explicitly pending.
    /// Composes the selected branch for the exact Treasure-X-only loadout.
    ///
    /// Treasure X changes only the outer Treasure relative weight. Fish identity,
    /// capability, internal Treasure results, progression and ordinary Rod wear
    /// keep their existing owners. Combined modifier/cap cases remain fail-closed.
    pub async fn stage_treasure_x_selected_outcome_v1(
        &mut self,
    ) -> Result<PendingManualFishingTreasureXSelectedOutcomeV1, ManualFishingCastOwnerError> {
        let branch = self.preview_treasure_x_branch_v1()?;
        match branch {
            FishingCatchBranch::Fish => match self.preview_treasure_x_line_stage_v1()? {
                ManualFishingUnmodifiedLineStageV1::LineBroken { .. } => {
                    let durability = self.stage_treasure_x_rod_durability_v1().await?;
                    Ok(PendingManualFishingTreasureXSelectedOutcomeV1::LineBroken { durability })
                }
                ManualFishingUnmodifiedLineStageV1::LineSurvivedOverCapCatchPending { .. } => {
                    let ManualFishingUnmodifiedCapabilityPreviewV1::OverCapPending {
                        catch_chance,
                        ..
                    } = self.preview_treasure_x_fish_capability_v1()?
                    else {
                        return Err(ManualFishingCastOwnerError::OverCapStageWithoutOverCapPreview);
                    };
                    let draw_ppm = self
                        .preflight
                        .rng
                        .sample_ppm_v1(ManualFishingPpmDrawV1::OverCapCatch)?;
                    match resolve_over_cap_catch_roll_v1(catch_chance, draw_ppm)?.resolution {
                        FishingOverCapCatchRollResolution::Landed => {
                            self.stage_treasure_x_landed_fish_v1().await
                        }
                        FishingOverCapCatchRollResolution::Escaped => {
                            let durability = self.stage_treasure_x_rod_durability_v1().await?;
                            Ok(
                                PendingManualFishingTreasureXSelectedOutcomeV1::OverCapEscaped {
                                    durability,
                                },
                            )
                        }
                    }
                }
                ManualFishingUnmodifiedLineStageV1::LandedWithoutLineRisk => {
                    self.stage_treasure_x_landed_fish_v1().await
                }
            },
            FishingCatchBranch::Junk | FishingCatchBranch::Treasure => {
                match self.stage_non_fish_candidate_v1(branch).await {
                    Ok(staged) => {
                        let durability = self.stage_treasure_x_rod_durability_v1().await?;
                        Ok(PendingManualFishingTreasureXSelectedOutcomeV1::NonFish {
                            staged,
                            durability,
                        })
                    }
                    Err(ManualFishingCastOwnerError::NonFishRoll(
                        FishingNonFishRollError::EnchantBookRequiresDedicatedResolver,
                    )) => {
                        let candidate = self.preview_treasure_x_selected_direct_book_v1()?;
                        let staged = self
                            .stage_direct_book_candidates_v1(vec![candidate])
                            .await?;
                        let durability = self.stage_treasure_x_rod_durability_v1().await?;
                        Ok(PendingManualFishingTreasureXSelectedOutcomeV1::DirectBook {
                            staged,
                            durability,
                        })
                    }
                    Err(other) => Err(other),
                }
            }
        }
    }

    async fn stage_multi_treasure_landed_fish_v1(
        &mut self,
    ) -> Result<PendingManualFishingMultiTreasureSelectedOutcomeV1, ManualFishingCastOwnerError>
    {
        let request = self.preview_multi_treasure_fish_candidate_v1()?;
        let delivery = deliver_fishing_fish_instance_v1(
            &mut self.tx,
            self.preflight.operation_id,
            self.preflight.player_id,
            request,
        )
        .await?;
        let progression = settle_manual_fishing_successful_progression_v1(
            &mut self.tx,
            self.preflight.operation_id,
            self.preflight.player_id,
            &ManualFishingSuccessfulProgressionOutcomeV1::Fish {
                landed_rarities: vec![delivery.rarity],
            },
        )
        .await?;
        let durability = self.stage_multi_treasure_rod_durability_v1().await?;
        Ok(
            PendingManualFishingMultiTreasureSelectedOutcomeV1::LandedFish {
                delivery,
                progression,
                durability,
            },
        )
    }

    /// Composes the selected baseline branch for the exact Multi-Treasure-only loadout.
    ///
    /// Multi Treasure never changes the outer branch or Fish identity. Non-book
    /// Treasure repetition is already resolved by the shared payload owner. When
    /// the selected category is Enchant Book, this path retains independently
    /// rerolled identity candidates for every repeated slot but issues no Book yet.
    pub async fn stage_multi_treasure_selected_outcome_v1(
        &mut self,
    ) -> Result<PendingManualFishingMultiTreasureSelectedOutcomeV1, ManualFishingCastOwnerError>
    {
        let branch = self.preview_multi_treasure_base_branch_v1()?;
        match branch {
            FishingCatchBranch::Fish => match self.preview_multi_treasure_line_stage_v1()? {
                ManualFishingUnmodifiedLineStageV1::LineBroken { .. } => {
                    let durability = self.stage_multi_treasure_rod_durability_v1().await?;
                    Ok(
                        PendingManualFishingMultiTreasureSelectedOutcomeV1::LineBroken {
                            durability,
                        },
                    )
                }
                ManualFishingUnmodifiedLineStageV1::LineSurvivedOverCapCatchPending { .. } => {
                    let ManualFishingUnmodifiedCapabilityPreviewV1::OverCapPending {
                        catch_chance,
                        ..
                    } = self.preview_multi_treasure_fish_capability_v1()?
                    else {
                        return Err(ManualFishingCastOwnerError::OverCapStageWithoutOverCapPreview);
                    };
                    let draw_ppm = self
                        .preflight
                        .rng
                        .sample_ppm_v1(ManualFishingPpmDrawV1::OverCapCatch)?;
                    match resolve_over_cap_catch_roll_v1(catch_chance, draw_ppm)?.resolution {
                        FishingOverCapCatchRollResolution::Landed => {
                            self.stage_multi_treasure_landed_fish_v1().await
                        }
                        FishingOverCapCatchRollResolution::Escaped => {
                            let durability = self.stage_multi_treasure_rod_durability_v1().await?;
                            Ok(PendingManualFishingMultiTreasureSelectedOutcomeV1::OverCapEscaped { durability })
                        }
                    }
                }
                ManualFishingUnmodifiedLineStageV1::LandedWithoutLineRisk => {
                    self.stage_multi_treasure_landed_fish_v1().await
                }
            },
            FishingCatchBranch::Junk | FishingCatchBranch::Treasure => {
                match self.stage_non_fish_candidate_v1(branch).await {
                    Ok(staged) => {
                        let durability = self.stage_multi_treasure_rod_durability_v1().await?;
                        Ok(
                            PendingManualFishingMultiTreasureSelectedOutcomeV1::NonFish {
                                staged,
                                durability,
                            },
                        )
                    }
                    Err(ManualFishingCastOwnerError::NonFishRoll(
                        FishingNonFishRollError::EnchantBookRequiresDedicatedResolver,
                    )) => {
                        let (_, candidates) =
                            self.preview_multi_treasure_selected_direct_books_v1()?;
                        let staged = self.stage_direct_book_candidates_v1(candidates).await?;
                        let durability = self.stage_multi_treasure_rod_durability_v1().await?;
                        Ok(
                            PendingManualFishingMultiTreasureSelectedOutcomeV1::DirectBook {
                                staged,
                                durability,
                            },
                        )
                    }
                    Err(other) => Err(other),
                }
            }
        }
    }

    async fn stage_multicatch_landed_fish_v1(
        &mut self,
        count: ManualFishingMulticatchCountV1,
    ) -> Result<PendingManualFishingMulticatchSelectedOutcomeV1, ManualFishingCastOwnerError> {
        let requests = self.preview_multicatch_fish_candidates_v1()?;
        let mut deliveries = Vec::with_capacity(requests.len());
        for request in requests {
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
        let durability = self.stage_multicatch_rod_durability_v1().await?;
        Ok(
            PendingManualFishingMulticatchSelectedOutcomeV1::LandedFish {
                count,
                deliveries,
                progression,
                durability,
            },
        )
    }

    /// Composes the selected baseline branch for the exact Multicatch-only loadout.
    ///
    /// Multicatch count is operation-pinned and every fish slot independently rolls
    /// its full FishInstance identity. Aggregate CatchLoad determines capability and
    /// line-break. A landed multi-fish result settles all fish before one progression
    /// receipt and exactly one ordinary Rod durability event.
    pub async fn stage_multicatch_selected_outcome_v1(
        &mut self,
    ) -> Result<PendingManualFishingMulticatchSelectedOutcomeV1, ManualFishingCastOwnerError> {
        let branch = self.preview_multicatch_base_branch_v1()?;
        match branch {
            FishingCatchBranch::Fish => {
                let count = self.preview_multicatch_count_v1()?;
                match self.preview_multicatch_line_stage_v1()? {
                    ManualFishingUnmodifiedLineStageV1::LineBroken { .. } => {
                        let durability = self.stage_multicatch_rod_durability_v1().await?;
                        Ok(
                            PendingManualFishingMulticatchSelectedOutcomeV1::LineBroken {
                                count,
                                durability,
                            },
                        )
                    }
                    ManualFishingUnmodifiedLineStageV1::LineSurvivedOverCapCatchPending {
                        ..
                    } => {
                        let ManualFishingUnmodifiedCapabilityPreviewV1::OverCapPending {
                            catch_chance,
                            ..
                        } = self.preview_multicatch_fish_capability_v1()?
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
                                self.stage_multicatch_landed_fish_v1(count).await
                            }
                            FishingOverCapCatchRollResolution::Escaped => {
                                let durability = self.stage_multicatch_rod_durability_v1().await?;
                                Ok(PendingManualFishingMulticatchSelectedOutcomeV1::OverCapEscaped { count, durability })
                            }
                        }
                    }
                    ManualFishingUnmodifiedLineStageV1::LandedWithoutLineRisk => {
                        self.stage_multicatch_landed_fish_v1(count).await
                    }
                }
            }
            FishingCatchBranch::Junk | FishingCatchBranch::Treasure => {
                match self.stage_non_fish_candidate_v1(branch).await {
                    Ok(staged) => {
                        let durability = self.stage_multicatch_rod_durability_v1().await?;
                        Ok(PendingManualFishingMulticatchSelectedOutcomeV1::NonFish {
                            staged,
                            durability,
                        })
                    }
                    Err(ManualFishingCastOwnerError::NonFishRoll(
                        FishingNonFishRollError::EnchantBookRequiresDedicatedResolver,
                    )) => {
                        let candidate = self.preview_multicatch_selected_direct_book_v1()?;
                        let staged = self
                            .stage_direct_book_candidates_v1(vec![candidate])
                            .await?;
                        let durability = self.stage_multicatch_rod_durability_v1().await?;
                        Ok(
                            PendingManualFishingMulticatchSelectedOutcomeV1::DirectBook {
                                staged,
                                durability,
                            },
                        )
                    }
                    Err(other) => Err(other),
                }
            }
        }
    }

    async fn stage_lure_x_landed_fish_v1(
        &mut self,
        cooldown: ManualMineFishCooldownPolicy,
    ) -> Result<PendingManualFishingLureXSelectedOutcomeV1, ManualFishingCastOwnerError> {
        let request = self.preview_lure_x_fish_candidate_v1(0)?;
        let delivery = deliver_fishing_fish_instance_v1(
            &mut self.tx,
            self.preflight.operation_id,
            self.preflight.player_id,
            request,
        )
        .await?;
        let progression = settle_manual_fishing_successful_progression_v1(
            &mut self.tx,
            self.preflight.operation_id,
            self.preflight.player_id,
            &ManualFishingSuccessfulProgressionOutcomeV1::Fish {
                landed_rarities: vec![delivery.rarity],
            },
        )
        .await?;
        let durability = self.stage_lure_x_rod_durability_v1().await?;
        Ok(PendingManualFishingLureXSelectedOutcomeV1::LandedFish {
            delivery,
            progression,
            durability,
            cooldown,
        })
    }

    /// Composes the selected baseline catch for the exact Lure-X-only loadout.
    ///
    /// Lure changes only the shared action-speed rating, so branch/Fish identity,
    /// capability and durability remain baseline. The returned cooldown is a pure
    /// exact projection; this Lure path remains non-terminal because cooldown persistence is unresolved.
    pub async fn stage_lure_x_selected_outcome_v1(
        &mut self,
    ) -> Result<PendingManualFishingLureXSelectedOutcomeV1, ManualFishingCastOwnerError> {
        let cooldown = self.preview_lure_x_cooldown_v1()?;
        let branch = self.preview_lure_x_base_branch_v1()?;
        match branch {
            FishingCatchBranch::Fish => match self.preview_lure_x_line_stage_v1(0)? {
                ManualFishingUnmodifiedLineStageV1::LineBroken { .. } => {
                    let durability = self.stage_lure_x_rod_durability_v1().await?;
                    Ok(PendingManualFishingLureXSelectedOutcomeV1::LineBroken {
                        durability,
                        cooldown,
                    })
                }
                ManualFishingUnmodifiedLineStageV1::LineSurvivedOverCapCatchPending { .. } => {
                    let ManualFishingUnmodifiedCapabilityPreviewV1::OverCapPending {
                        catch_chance,
                        ..
                    } = self.preview_lure_x_fish_capability_v1(0)?
                    else {
                        return Err(ManualFishingCastOwnerError::OverCapStageWithoutOverCapPreview);
                    };
                    let draw_ppm = self
                        .preflight
                        .rng
                        .sample_ppm_v1(ManualFishingPpmDrawV1::OverCapCatch)?;
                    match resolve_over_cap_catch_roll_v1(catch_chance, draw_ppm)?.resolution {
                        FishingOverCapCatchRollResolution::Landed => {
                            self.stage_lure_x_landed_fish_v1(cooldown).await
                        }
                        FishingOverCapCatchRollResolution::Escaped => {
                            let durability = self.stage_lure_x_rod_durability_v1().await?;
                            Ok(PendingManualFishingLureXSelectedOutcomeV1::OverCapEscaped {
                                durability,
                                cooldown,
                            })
                        }
                    }
                }
                ManualFishingUnmodifiedLineStageV1::LandedWithoutLineRisk => {
                    self.stage_lure_x_landed_fish_v1(cooldown).await
                }
            },
            FishingCatchBranch::Junk | FishingCatchBranch::Treasure => {
                match self.stage_non_fish_candidate_v1(branch).await {
                    Ok(staged) => {
                        let durability = self.stage_lure_x_rod_durability_v1().await?;
                        Ok(PendingManualFishingLureXSelectedOutcomeV1::NonFish {
                            staged,
                            durability,
                            cooldown,
                        })
                    }
                    Err(ManualFishingCastOwnerError::NonFishRoll(
                        FishingNonFishRollError::EnchantBookRequiresDedicatedResolver,
                    )) => {
                        let candidate = self.preview_lure_x_selected_direct_book_v1()?;
                        let staged = self
                            .stage_direct_book_candidates_v1(vec![candidate])
                            .await?;
                        let durability = self.stage_lure_x_rod_durability_v1().await?;
                        Ok(PendingManualFishingLureXSelectedOutcomeV1::DirectBook {
                            staged,
                            durability,
                            cooldown,
                        })
                    }
                    Err(other) => Err(other),
                }
            }
        }
    }

    async fn stage_bait_rack_landed_fish_v1(
        &mut self,
    ) -> Result<PendingManualFishingBaitRackSelectedOutcomeV1, ManualFishingCastOwnerError> {
        let request = self.preview_bait_rack_fish_candidate_v1(0)?;
        let delivery = deliver_fishing_fish_instance_v1(
            &mut self.tx,
            self.preflight.operation_id,
            self.preflight.player_id,
            request,
        )
        .await?;
        let progression = settle_manual_fishing_successful_progression_v1(
            &mut self.tx,
            self.preflight.operation_id,
            self.preflight.player_id,
            &ManualFishingSuccessfulProgressionOutcomeV1::Fish {
                landed_rarities: vec![delivery.rarity],
            },
        )
        .await?;
        let durability = self.stage_bait_rack_rod_durability_v1().await?;
        Ok(PendingManualFishingBaitRackSelectedOutcomeV1::LandedFish {
            delivery,
            progression,
            durability,
        })
    }

    /// Composes the selected baseline branch for the exact Bait-Rack-only loadout.
    ///
    /// Bait Rack changes only active-bait capacity. With zero consumed bait it
    /// cannot alter branch, Fish identity, capability or ordinary Rod wear.
    pub async fn stage_bait_rack_selected_outcome_v1(
        &mut self,
    ) -> Result<PendingManualFishingBaitRackSelectedOutcomeV1, ManualFishingCastOwnerError> {
        self.bait_rack_only_level_v1()?;
        let branch = self.preview_bait_rack_base_branch_v1()?;
        match branch {
            FishingCatchBranch::Fish => match self.preview_bait_rack_line_stage_v1(0)? {
                ManualFishingUnmodifiedLineStageV1::LineBroken { .. } => {
                    let durability = self.stage_bait_rack_rod_durability_v1().await?;
                    Ok(PendingManualFishingBaitRackSelectedOutcomeV1::LineBroken { durability })
                }
                ManualFishingUnmodifiedLineStageV1::LineSurvivedOverCapCatchPending { .. } => {
                    let ManualFishingUnmodifiedCapabilityPreviewV1::OverCapPending {
                        catch_chance,
                        ..
                    } = self.preview_bait_rack_fish_capability_v1(0)?
                    else {
                        return Err(ManualFishingCastOwnerError::OverCapStageWithoutOverCapPreview);
                    };
                    let draw_ppm = self
                        .preflight
                        .rng
                        .sample_ppm_v1(ManualFishingPpmDrawV1::OverCapCatch)?;
                    match resolve_over_cap_catch_roll_v1(catch_chance, draw_ppm)?.resolution {
                        FishingOverCapCatchRollResolution::Landed => {
                            self.stage_bait_rack_landed_fish_v1().await
                        }
                        FishingOverCapCatchRollResolution::Escaped => {
                            let durability = self.stage_bait_rack_rod_durability_v1().await?;
                            Ok(
                                PendingManualFishingBaitRackSelectedOutcomeV1::OverCapEscaped {
                                    durability,
                                },
                            )
                        }
                    }
                }
                ManualFishingUnmodifiedLineStageV1::LandedWithoutLineRisk => {
                    self.stage_bait_rack_landed_fish_v1().await
                }
            },
            FishingCatchBranch::Junk | FishingCatchBranch::Treasure => {
                match self.stage_non_fish_candidate_v1(branch).await {
                    Ok(staged) => {
                        let durability = self.stage_bait_rack_rod_durability_v1().await?;
                        Ok(PendingManualFishingBaitRackSelectedOutcomeV1::NonFish {
                            staged,
                            durability,
                        })
                    }
                    Err(ManualFishingCastOwnerError::NonFishRoll(
                        FishingNonFishRollError::EnchantBookRequiresDedicatedResolver,
                    )) => {
                        let candidate = self.preview_bait_rack_selected_direct_book_v1()?;
                        let staged = self
                            .stage_direct_book_candidates_v1(vec![candidate])
                            .await?;
                        let durability = self.stage_bait_rack_rod_durability_v1().await?;
                        Ok(PendingManualFishingBaitRackSelectedOutcomeV1::DirectBook {
                            staged,
                            durability,
                        })
                    }
                    Err(other) => Err(other),
                }
            }
        }
    }

    async fn stage_school_bait_landed_fish_v1(
        &mut self,
        quantity: ManualFishingSchoolBaitQuantityV1,
    ) -> Result<PendingManualFishingSchoolBaitSelectedOutcomeV1, ManualFishingCastOwnerError> {
        let requests = self.preview_school_bait_fish_candidates_v1()?;
        let mut deliveries = Vec::with_capacity(requests.len());
        for request in requests {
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
        let durability = self.stage_school_bait_rod_durability_v1().await?;
        Ok(
            PendingManualFishingSchoolBaitSelectedOutcomeV1::LandedFish {
                quantity,
                deliveries,
                progression,
                durability,
            },
        )
    }

    /// Composes the selected baseline branch after exactly one School Bait was
    /// consumed. The School proc is sampled only for a Fish branch, then every
    /// resulting same-area fish slot is independently resolved before aggregate
    /// capability and one Rod durability event.
    pub async fn stage_school_bait_selected_outcome_v1(
        &mut self,
    ) -> Result<PendingManualFishingSchoolBaitSelectedOutcomeV1, ManualFishingCastOwnerError> {
        let branch = self.preview_school_bait_base_branch_v1()?;
        match branch {
            FishingCatchBranch::Fish => {
                let quantity = self.preview_school_bait_quantity_v1()?;
                match self.preview_school_bait_line_stage_v1()? {
                    ManualFishingUnmodifiedLineStageV1::LineBroken { .. } => {
                        let durability = self.stage_school_bait_rod_durability_v1().await?;
                        Ok(
                            PendingManualFishingSchoolBaitSelectedOutcomeV1::LineBroken {
                                quantity,
                                durability,
                            },
                        )
                    }
                    ManualFishingUnmodifiedLineStageV1::LineSurvivedOverCapCatchPending {
                        ..
                    } => {
                        let ManualFishingUnmodifiedCapabilityPreviewV1::OverCapPending {
                            catch_chance,
                            ..
                        } = self.preview_school_bait_fish_capability_v1()?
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
                                self.stage_school_bait_landed_fish_v1(quantity).await
                            }
                            FishingOverCapCatchRollResolution::Escaped => {
                                let durability = self.stage_school_bait_rod_durability_v1().await?;
                                Ok(PendingManualFishingSchoolBaitSelectedOutcomeV1::OverCapEscaped { quantity, durability })
                            }
                        }
                    }
                    ManualFishingUnmodifiedLineStageV1::LandedWithoutLineRisk => {
                        self.stage_school_bait_landed_fish_v1(quantity).await
                    }
                }
            }
            FishingCatchBranch::Junk | FishingCatchBranch::Treasure => {
                match self.stage_non_fish_candidate_v1(branch).await {
                    Ok(staged) => {
                        let durability = self.stage_school_bait_rod_durability_v1().await?;
                        Ok(PendingManualFishingSchoolBaitSelectedOutcomeV1::NonFish {
                            staged,
                            durability,
                        })
                    }
                    Err(ManualFishingCastOwnerError::NonFishRoll(
                        FishingNonFishRollError::EnchantBookRequiresDedicatedResolver,
                    )) => {
                        let candidate = self.preview_school_bait_selected_direct_book_v1()?;
                        let staged = self
                            .stage_direct_book_candidates_v1(vec![candidate])
                            .await?;
                        let durability = self.stage_school_bait_rod_durability_v1().await?;
                        Ok(
                            PendingManualFishingSchoolBaitSelectedOutcomeV1::DirectBook {
                                staged,
                                durability,
                            },
                        )
                    }
                    Err(other) => Err(other),
                }
            }
        }
    }

    async fn stage_sturdy_bait_landed_fish_v1(
        &mut self,
    ) -> Result<PendingManualFishingSturdyBaitSelectedOutcomeV1, ManualFishingCastOwnerError> {
        let request = self.preview_sturdy_bait_fish_candidate_v1(0)?;
        let delivery = deliver_fishing_fish_instance_v1(
            &mut self.tx,
            self.preflight.operation_id,
            self.preflight.player_id,
            request,
        )
        .await?;
        let progression = settle_manual_fishing_successful_progression_v1(
            &mut self.tx,
            self.preflight.operation_id,
            self.preflight.player_id,
            &ManualFishingSuccessfulProgressionOutcomeV1::Fish {
                landed_rarities: vec![delivery.rarity],
            },
        )
        .await?;
        let durability = self.stage_sturdy_bait_rod_durability_v1().await?;
        Ok(
            PendingManualFishingSturdyBaitSelectedOutcomeV1::LandedFish {
                delivery,
                progression,
                durability,
            },
        )
    }

    /// Composes the selected baseline branch after exactly one Sturdy Bait was
    /// consumed. Sturdy changes only physical capability and final line-break chance.
    pub async fn stage_sturdy_bait_selected_outcome_v1(
        &mut self,
    ) -> Result<PendingManualFishingSturdyBaitSelectedOutcomeV1, ManualFishingCastOwnerError> {
        let branch = self.preview_sturdy_bait_base_branch_v1()?;
        match branch {
            FishingCatchBranch::Fish => match self.preview_sturdy_bait_line_stage_v1(0)? {
                ManualFishingUnmodifiedLineStageV1::LineBroken { .. } => {
                    let durability = self.stage_sturdy_bait_rod_durability_v1().await?;
                    Ok(PendingManualFishingSturdyBaitSelectedOutcomeV1::LineBroken { durability })
                }
                ManualFishingUnmodifiedLineStageV1::LineSurvivedOverCapCatchPending { .. } => {
                    let ManualFishingUnmodifiedCapabilityPreviewV1::OverCapPending {
                        catch_chance,
                        ..
                    } = self.preview_sturdy_bait_fish_capability_v1(0)?
                    else {
                        return Err(ManualFishingCastOwnerError::OverCapStageWithoutOverCapPreview);
                    };
                    let draw_ppm = self
                        .preflight
                        .rng
                        .sample_ppm_v1(ManualFishingPpmDrawV1::OverCapCatch)?;
                    match resolve_over_cap_catch_roll_v1(catch_chance, draw_ppm)?.resolution {
                        FishingOverCapCatchRollResolution::Landed => {
                            self.stage_sturdy_bait_landed_fish_v1().await
                        }
                        FishingOverCapCatchRollResolution::Escaped => {
                            let durability = self.stage_sturdy_bait_rod_durability_v1().await?;
                            Ok(
                                PendingManualFishingSturdyBaitSelectedOutcomeV1::OverCapEscaped {
                                    durability,
                                },
                            )
                        }
                    }
                }
                ManualFishingUnmodifiedLineStageV1::LandedWithoutLineRisk => {
                    self.stage_sturdy_bait_landed_fish_v1().await
                }
            },
            FishingCatchBranch::Junk | FishingCatchBranch::Treasure => {
                match self.stage_non_fish_candidate_v1(branch).await {
                    Ok(staged) => {
                        let durability = self.stage_sturdy_bait_rod_durability_v1().await?;
                        Ok(PendingManualFishingSturdyBaitSelectedOutcomeV1::NonFish {
                            staged,
                            durability,
                        })
                    }
                    Err(ManualFishingCastOwnerError::NonFishRoll(
                        FishingNonFishRollError::EnchantBookRequiresDedicatedResolver,
                    )) => {
                        let candidate = self.preview_sturdy_bait_selected_direct_book_v1()?;
                        let staged = self
                            .stage_direct_book_candidates_v1(vec![candidate])
                            .await?;
                        let durability = self.stage_sturdy_bait_rod_durability_v1().await?;
                        Ok(
                            PendingManualFishingSturdyBaitSelectedOutcomeV1::DirectBook {
                                staged,
                                durability,
                            },
                        )
                    }
                    Err(other) => Err(other),
                }
            }
        }
    }

    async fn stage_sharp_hook_landed_fish_v1(
        &mut self,
    ) -> Result<PendingManualFishingSharpHookSelectedOutcomeV1, ManualFishingCastOwnerError> {
        let request = self.preview_sharp_hook_fish_candidate_v1(0)?;
        let delivery = deliver_fishing_fish_instance_v1(
            &mut self.tx,
            self.preflight.operation_id,
            self.preflight.player_id,
            request,
        )
        .await?;
        let progression = settle_manual_fishing_successful_progression_v1(
            &mut self.tx,
            self.preflight.operation_id,
            self.preflight.player_id,
            &ManualFishingSuccessfulProgressionOutcomeV1::Fish {
                landed_rarities: vec![delivery.rarity],
            },
        )
        .await?;
        let durability = self.stage_sharp_hook_rod_durability_v1().await?;
        Ok(PendingManualFishingSharpHookSelectedOutcomeV1::LandedFish {
            delivery,
            progression,
            durability,
        })
    }

    /// Composes the selected baseline branch for an exact SharpHook-only Rod loadout.
    ///
    /// SharpHook changes only the over-cap catch chance after line survival. The exact
    /// rational catch chance remains pending because no PPM conversion rule is frozen.
    pub async fn stage_sharp_hook_selected_outcome_v1(
        &mut self,
    ) -> Result<PendingManualFishingSharpHookSelectedOutcomeV1, ManualFishingCastOwnerError> {
        let branch = self.preview_sharp_hook_base_branch_v1()?;
        match branch {
            FishingCatchBranch::Fish => {
                let capability = self.preview_sharp_hook_fish_capability_v1(0)?;
                let line_stage =
                    resolve_manual_unmodified_line_stage_v1(self.preflight.rng, capability)?;
                match (capability, line_stage) {
                    (
                        ManualFishingUnmodifiedCapabilityPreviewV1::OverCapPending {
                            catch_chance,
                            ..
                        },
                        ManualFishingUnmodifiedLineStageV1::LineSurvivedOverCapCatchPending {
                            ..
                        },
                    ) => {
                        let draw_ppm = self
                            .preflight
                            .rng
                            .sample_ppm_v1(ManualFishingPpmDrawV1::OverCapCatch)?;
                        match resolve_over_cap_catch_roll_v1(catch_chance, draw_ppm)?.resolution {
                            FishingOverCapCatchRollResolution::Landed => {
                                self.stage_sharp_hook_landed_fish_v1().await
                            }
                            FishingOverCapCatchRollResolution::Escaped => {
                                let durability = self.stage_sharp_hook_rod_durability_v1().await?;
                                Ok(PendingManualFishingSharpHookSelectedOutcomeV1::OverCapEscaped { durability })
                            }
                        }
                    }
                    (
                        ManualFishingUnmodifiedCapabilityPreviewV1::OverCapPending { .. },
                        ManualFishingUnmodifiedLineStageV1::LineBroken { .. },
                    ) => {
                        let durability = self.stage_sharp_hook_rod_durability_v1().await?;
                        Ok(PendingManualFishingSharpHookSelectedOutcomeV1::LineBroken {
                            durability,
                        })
                    }
                    (
                        ManualFishingUnmodifiedCapabilityPreviewV1::StarterPoolGuaranteedLanded
                        | ManualFishingUnmodifiedCapabilityPreviewV1::WithinRodCapability { .. },
                        ManualFishingUnmodifiedLineStageV1::LandedWithoutLineRisk,
                    ) => self.stage_sharp_hook_landed_fish_v1().await,
                    _ => Err(ManualFishingCastOwnerError::SharpHookCapabilityStageMismatch),
                }
            }
            FishingCatchBranch::Junk | FishingCatchBranch::Treasure => {
                match self.stage_non_fish_candidate_v1(branch).await {
                    Ok(staged) => {
                        let durability = self.stage_sharp_hook_rod_durability_v1().await?;
                        Ok(PendingManualFishingSharpHookSelectedOutcomeV1::NonFish {
                            staged,
                            durability,
                        })
                    }
                    Err(ManualFishingCastOwnerError::NonFishRoll(
                        FishingNonFishRollError::EnchantBookRequiresDedicatedResolver,
                    )) => {
                        let candidate = self.preview_sharp_hook_selected_direct_book_v1()?;
                        let staged = self
                            .stage_direct_book_candidates_v1(vec![candidate])
                            .await?;
                        let durability = self.stage_sharp_hook_rod_durability_v1().await?;
                        Ok(PendingManualFishingSharpHookSelectedOutcomeV1::DirectBook {
                            staged,
                            durability,
                        })
                    }
                    Err(other) => Err(other),
                }
            }
        }
    }

    async fn stage_strengthen_landed_fish_v1(
        &mut self,
    ) -> Result<PendingManualFishingStrengthenSelectedOutcomeV1, ManualFishingCastOwnerError> {
        let request = self.preview_strengthen_fish_candidate_v1(0)?;
        let delivery = deliver_fishing_fish_instance_v1(
            &mut self.tx,
            self.preflight.operation_id,
            self.preflight.player_id,
            request,
        )
        .await?;
        let progression = settle_manual_fishing_successful_progression_v1(
            &mut self.tx,
            self.preflight.operation_id,
            self.preflight.player_id,
            &ManualFishingSuccessfulProgressionOutcomeV1::Fish {
                landed_rarities: vec![delivery.rarity],
            },
        )
        .await?;
        let durability = self.stage_strengthen_rod_durability_v1().await?;
        Ok(
            PendingManualFishingStrengthenSelectedOutcomeV1::LandedFish {
                delivery,
                progression,
                durability,
            },
        )
    }

    pub async fn stage_strengthen_selected_outcome_v1(
        &mut self,
    ) -> Result<PendingManualFishingStrengthenSelectedOutcomeV1, ManualFishingCastOwnerError> {
        let branch = self.preview_strengthen_base_branch_v1()?;
        match branch {
            FishingCatchBranch::Fish => match self.preview_strengthen_line_stage_v1(0)? {
                ManualFishingUnmodifiedLineStageV1::LineBroken { .. } => {
                    let durability = self.stage_strengthen_rod_durability_v1().await?;
                    Ok(PendingManualFishingStrengthenSelectedOutcomeV1::LineBroken { durability })
                }
                ManualFishingUnmodifiedLineStageV1::LineSurvivedOverCapCatchPending { .. } => {
                    let ManualFishingUnmodifiedCapabilityPreviewV1::OverCapPending {
                        catch_chance,
                        ..
                    } = self.preview_strengthen_fish_capability_v1(0)?
                    else {
                        return Err(ManualFishingCastOwnerError::OverCapStageWithoutOverCapPreview);
                    };
                    let draw_ppm = self
                        .preflight
                        .rng
                        .sample_ppm_v1(ManualFishingPpmDrawV1::OverCapCatch)?;
                    match resolve_over_cap_catch_roll_v1(catch_chance, draw_ppm)?.resolution {
                        FishingOverCapCatchRollResolution::Landed => {
                            self.stage_strengthen_landed_fish_v1().await
                        }
                        FishingOverCapCatchRollResolution::Escaped => {
                            let durability = self.stage_strengthen_rod_durability_v1().await?;
                            Ok(
                                PendingManualFishingStrengthenSelectedOutcomeV1::OverCapEscaped {
                                    durability,
                                },
                            )
                        }
                    }
                }
                ManualFishingUnmodifiedLineStageV1::LandedWithoutLineRisk => {
                    self.stage_strengthen_landed_fish_v1().await
                }
            },
            FishingCatchBranch::Junk | FishingCatchBranch::Treasure => {
                match self.stage_non_fish_candidate_v1(branch).await {
                    Ok(staged) => {
                        let durability = self.stage_strengthen_rod_durability_v1().await?;
                        Ok(PendingManualFishingStrengthenSelectedOutcomeV1::NonFish {
                            staged,
                            durability,
                        })
                    }
                    Err(ManualFishingCastOwnerError::NonFishRoll(
                        FishingNonFishRollError::EnchantBookRequiresDedicatedResolver,
                    )) => {
                        let candidate = self.preview_strengthen_selected_direct_book_v1()?;
                        let staged = self
                            .stage_direct_book_candidates_v1(vec![candidate])
                            .await?;
                        let durability = self.stage_strengthen_rod_durability_v1().await?;
                        Ok(
                            PendingManualFishingStrengthenSelectedOutcomeV1::DirectBook {
                                staged,
                                durability,
                            },
                        )
                    }
                    Err(other) => Err(other),
                }
            }
        }
    }

    async fn stage_unbreaking_x_landed_fish_v1(
        &mut self,
    ) -> Result<PendingManualFishingUnbreakingXSelectedOutcomeV1, ManualFishingCastOwnerError> {
        let request = self.preview_unbreaking_x_fish_candidate_v1(0)?;
        let delivery = deliver_fishing_fish_instance_v1(
            &mut self.tx,
            self.preflight.operation_id,
            self.preflight.player_id,
            request,
        )
        .await?;
        let progression = settle_manual_fishing_successful_progression_v1(
            &mut self.tx,
            self.preflight.operation_id,
            self.preflight.player_id,
            &ManualFishingSuccessfulProgressionOutcomeV1::Fish {
                landed_rarities: vec![delivery.rarity],
            },
        )
        .await?;
        let durability = self.stage_unbreaking_x_rod_durability_v1().await?;
        Ok(
            PendingManualFishingUnbreakingXSelectedOutcomeV1::LandedFish {
                delivery,
                progression,
                durability,
            },
        )
    }

    /// Composes the selected branch for the exact Unbreaking-X-only baseline path.
    ///
    /// Catch identity/capability remain the baseline kernels because Unbreaking X is
    /// branch-neutral. Landed Fish and non-Fish outcomes stage the same asset/XP
    /// children as the zero-enchant baseline, while ordinary Rod wear is resolved
    /// through the independent pinned Unbreaking domain. Line break still destroys
    /// the Rod with zero successful XP. Over-cap catch and direct Book delivery stay
    /// explicitly pending. The transaction remains non-committable.
    pub async fn stage_unbreaking_x_selected_outcome_v1(
        &mut self,
    ) -> Result<PendingManualFishingUnbreakingXSelectedOutcomeV1, ManualFishingCastOwnerError> {
        let branch = self.preview_unbreaking_x_base_branch_v1()?;
        match branch {
            FishingCatchBranch::Fish => match self.preview_unbreaking_x_line_stage_v1(0)? {
                ManualFishingUnmodifiedLineStageV1::LineBroken { .. } => {
                    let durability = self.stage_unbreaking_x_rod_durability_v1().await?;
                    Ok(PendingManualFishingUnbreakingXSelectedOutcomeV1::LineBroken { durability })
                }
                ManualFishingUnmodifiedLineStageV1::LineSurvivedOverCapCatchPending { .. } => {
                    let ManualFishingUnmodifiedCapabilityPreviewV1::OverCapPending {
                        catch_chance,
                        ..
                    } = self.preview_unbreaking_x_fish_capability_v1(0)?
                    else {
                        return Err(ManualFishingCastOwnerError::OverCapStageWithoutOverCapPreview);
                    };
                    let draw_ppm = self
                        .preflight
                        .rng
                        .sample_ppm_v1(ManualFishingPpmDrawV1::OverCapCatch)?;
                    match resolve_over_cap_catch_roll_v1(catch_chance, draw_ppm)?.resolution {
                        FishingOverCapCatchRollResolution::Landed => {
                            self.stage_unbreaking_x_landed_fish_v1().await
                        }
                        FishingOverCapCatchRollResolution::Escaped => {
                            let durability = self.stage_unbreaking_x_rod_durability_v1().await?;
                            Ok(
                                PendingManualFishingUnbreakingXSelectedOutcomeV1::OverCapEscaped {
                                    durability,
                                },
                            )
                        }
                    }
                }
                ManualFishingUnmodifiedLineStageV1::LandedWithoutLineRisk => {
                    self.stage_unbreaking_x_landed_fish_v1().await
                }
            },
            FishingCatchBranch::Junk | FishingCatchBranch::Treasure => {
                match self.stage_non_fish_candidate_v1(branch).await {
                    Ok(staged) => {
                        let durability = self.stage_unbreaking_x_rod_durability_v1().await?;
                        Ok(PendingManualFishingUnbreakingXSelectedOutcomeV1::NonFish {
                            staged,
                            durability,
                        })
                    }
                    Err(ManualFishingCastOwnerError::NonFishRoll(
                        FishingNonFishRollError::EnchantBookRequiresDedicatedResolver,
                    )) => {
                        let candidate = self.preview_unbreaking_x_selected_direct_book_v1()?;
                        let staged = self
                            .stage_direct_book_candidates_v1(vec![candidate])
                            .await?;
                        let durability = self.stage_unbreaking_x_rod_durability_v1().await?;
                        Ok(
                            PendingManualFishingUnbreakingXSelectedOutcomeV1::DirectBook {
                                staged,
                                durability,
                            },
                        )
                    }
                    Err(other) => Err(other),
                }
            }
        }
    }

    /// Atomically commits the fully resolved exact Strengthen-I-X-only path.
    ///
    /// Strengthen changes only the exact physical capability ratio. Landed
    /// Fish/Junk/Treasure/Finished-Book keep their existing asset/progression and
    /// ordinary-wear authorities; a line break commits only Rod destruction.
    /// Survived over-cap Fish remains non-terminal.
    pub async fn commit_strengthen_v1(
        mut self,
    ) -> Result<ManualFishingStrengthenTerminalReceiptV1, ManualFishingCastOwnerError> {
        let strengthen_level = self.strengthen_only_level_v1()?;
        let staged = self.stage_strengthen_selected_outcome_v1().await?;
        let outcome = match staged {
            PendingManualFishingStrengthenSelectedOutcomeV1::LandedFish {
                delivery,
                progression,
                durability,
            } => {
                let durability = self.strengthen_terminal_durability_receipt_v1(&durability)?;
                ManualFishingStrengthenTerminalOutcomeV1::Fish {
                    delivery,
                    progression,
                    durability,
                }
            }
            PendingManualFishingStrengthenSelectedOutcomeV1::NonFish { staged, durability } => {
                let durability = self.strengthen_terminal_durability_receipt_v1(&durability)?;
                ManualFishingStrengthenTerminalOutcomeV1::NonFish {
                    delivery: staged.delivery,
                    progression: staged.progression,
                    durability,
                }
            }
            PendingManualFishingStrengthenSelectedOutcomeV1::LineBroken { durability } => {
                let durability = self.strengthen_terminal_durability_receipt_v1(&durability)?;
                ManualFishingStrengthenTerminalOutcomeV1::LineBroken { durability }
            }
            PendingManualFishingStrengthenSelectedOutcomeV1::OverCapEscaped { durability } => {
                let durability = self.strengthen_terminal_durability_receipt_v1(&durability)?;
                ManualFishingStrengthenTerminalOutcomeV1::OverCapEscaped { durability }
            }
            PendingManualFishingStrengthenSelectedOutcomeV1::DirectBook { staged, durability } => {
                let durability = self.strengthen_terminal_durability_receipt_v1(&durability)?;
                ManualFishingStrengthenTerminalOutcomeV1::Book {
                    deliveries: staged.deliveries,
                    progression: staged.progression,
                    durability,
                }
            }
        };
        let receipt = ManualFishingStrengthenTerminalReceiptV1 {
            receipt_kind: ManualFishingTerminalReceiptKindV1::Strengthen,
            operation_id: self.preflight.operation_id,
            player_id: self.preflight.player_id,
            area: self.preflight.area_access.area,
            strengthen_level,
            outcome,
        };
        finalize_manual_fishing_strengthen_v1(&mut self.tx, &receipt).await?;
        self.tx
            .commit()
            .await
            .map_err(ManualFishingStrengthenTerminalError::from)?;
        Ok(receipt)
    }

    fn strengthen_terminal_durability_receipt_v1(
        &self,
        applied: &AppliedFishingRodDurabilityState,
    ) -> Result<FishingRodDurabilityMutationReceiptV1, ManualFishingCastOwnerError> {
        let receipt = self
            .staged_durability
            .as_ref()
            .ok_or(ManualFishingCastOwnerError::StrengthenTerminalDurabilityMissing)?;
        if &receipt.applied != applied {
            return Err(ManualFishingCastOwnerError::StrengthenTerminalDurabilityMismatch);
        }
        Ok(receipt.clone())
    }

    /// Atomically commits fully resolved Bait-Rack-I-III-only outcomes.
    pub async fn commit_bait_rack_v1(
        mut self,
    ) -> Result<ManualFishingBaitRackTerminalReceiptV1, ManualFishingCastOwnerError> {
        let bait_rack_level = self.bait_rack_only_level_v1()?;
        let staged = self.stage_bait_rack_selected_outcome_v1().await?;
        let outcome = match staged {
            PendingManualFishingBaitRackSelectedOutcomeV1::LandedFish {
                delivery,
                progression,
                durability,
            } => ManualFishingModifierTerminalOutcomeV1::Fish {
                deliveries: vec![delivery],
                progression,
                durability: self.modifier_terminal_durability_receipt_v1(&durability)?,
            },
            PendingManualFishingBaitRackSelectedOutcomeV1::NonFish { staged, durability } => {
                ManualFishingModifierTerminalOutcomeV1::NonFish {
                    delivery: staged.delivery,
                    progression: staged.progression,
                    durability: self.modifier_terminal_durability_receipt_v1(&durability)?,
                }
            }
            PendingManualFishingBaitRackSelectedOutcomeV1::LineBroken { durability } => {
                ManualFishingModifierTerminalOutcomeV1::LineBroken {
                    durability: self.modifier_terminal_durability_receipt_v1(&durability)?,
                }
            }
            PendingManualFishingBaitRackSelectedOutcomeV1::OverCapEscaped { durability } => {
                ManualFishingModifierTerminalOutcomeV1::OverCapEscaped {
                    durability: self.modifier_terminal_durability_receipt_v1(&durability)?,
                }
            }
            PendingManualFishingBaitRackSelectedOutcomeV1::DirectBook { staged, durability } => {
                ManualFishingModifierTerminalOutcomeV1::Book {
                    deliveries: staged.deliveries,
                    progression: staged.progression,
                    durability: self.modifier_terminal_durability_receipt_v1(&durability)?,
                }
            }
        };
        let receipt = ManualFishingBaitRackTerminalReceiptV1 {
            receipt_kind: ManualFishingTerminalReceiptKindV1::BaitRack,
            operation_id: self.preflight.operation_id,
            player_id: self.preflight.player_id,
            area: self.preflight.area_access.area,
            bait_rack_level,
            outcome,
        };
        finalize_manual_fishing_bait_rack_v1(&mut self.tx, &receipt).await?;
        self.tx
            .commit()
            .await
            .map_err(ManualFishingModifierTerminalError::from)?;
        Ok(receipt)
    }

    /// Atomically commits fully resolved Multicatch-I-X-only outcomes.
    pub async fn commit_multicatch_v1(
        mut self,
    ) -> Result<ManualFishingMulticatchTerminalReceiptV1, ManualFishingCastOwnerError> {
        let multicatch_level = self.multicatch_only_level_v1()?;
        let staged = self.stage_multicatch_selected_outcome_v1().await?;
        let (multicatch_count, outcome) = match staged {
            PendingManualFishingMulticatchSelectedOutcomeV1::LandedFish {
                count,
                deliveries,
                progression,
                durability,
            } => (
                Some(count),
                ManualFishingModifierTerminalOutcomeV1::Fish {
                    deliveries,
                    progression,
                    durability: self.modifier_terminal_durability_receipt_v1(&durability)?,
                },
            ),
            PendingManualFishingMulticatchSelectedOutcomeV1::NonFish { staged, durability } => (
                None,
                ManualFishingModifierTerminalOutcomeV1::NonFish {
                    delivery: staged.delivery,
                    progression: staged.progression,
                    durability: self.modifier_terminal_durability_receipt_v1(&durability)?,
                },
            ),
            PendingManualFishingMulticatchSelectedOutcomeV1::LineBroken { count, durability } => (
                Some(count),
                ManualFishingModifierTerminalOutcomeV1::LineBroken {
                    durability: self.modifier_terminal_durability_receipt_v1(&durability)?,
                },
            ),
            PendingManualFishingMulticatchSelectedOutcomeV1::OverCapEscaped {
                count,
                durability,
            } => (
                Some(count),
                ManualFishingModifierTerminalOutcomeV1::OverCapEscaped {
                    durability: self.modifier_terminal_durability_receipt_v1(&durability)?,
                },
            ),
            PendingManualFishingMulticatchSelectedOutcomeV1::DirectBook { staged, durability } => (
                None,
                ManualFishingModifierTerminalOutcomeV1::Book {
                    deliveries: staged.deliveries,
                    progression: staged.progression,
                    durability: self.modifier_terminal_durability_receipt_v1(&durability)?,
                },
            ),
        };
        let receipt = ManualFishingMulticatchTerminalReceiptV1 {
            receipt_kind: ManualFishingTerminalReceiptKindV1::Multicatch,
            operation_id: self.preflight.operation_id,
            player_id: self.preflight.player_id,
            area: self.preflight.area_access.area,
            multicatch_level,
            multicatch_count,
            outcome,
        };
        finalize_manual_fishing_multicatch_v1(&mut self.tx, &receipt).await?;
        self.tx
            .commit()
            .await
            .map_err(ManualFishingModifierTerminalError::from)?;
        Ok(receipt)
    }

    /// Atomically commits the fully resolved Lure-X-only manual Fishing cast.
    ///
    /// Lure X changes only action speed, so branch/Fish identity, capability, over-cap and wear
    /// semantics match the baseline; the receipt records the exact shared-bucket cooldown that the
    /// router armed in the same transaction.
    pub async fn commit_lure_x_v1(
        mut self,
    ) -> Result<ManualFishingLureXTerminalReceiptV1, ManualFishingCastOwnerError> {
        let cooldown = self.preview_lure_x_cooldown_v1()?;
        let staged = self.stage_lure_x_selected_outcome_v1().await?;
        let outcome = match staged {
            PendingManualFishingLureXSelectedOutcomeV1::LandedFish {
                delivery,
                progression,
                durability,
                ..
            } => ManualFishingModifierTerminalOutcomeV1::Fish {
                deliveries: vec![delivery],
                progression,
                durability: self.modifier_terminal_durability_receipt_v1(&durability)?,
            },
            PendingManualFishingLureXSelectedOutcomeV1::NonFish {
                staged, durability, ..
            } => ManualFishingModifierTerminalOutcomeV1::NonFish {
                delivery: staged.delivery,
                progression: staged.progression,
                durability: self.modifier_terminal_durability_receipt_v1(&durability)?,
            },
            PendingManualFishingLureXSelectedOutcomeV1::LineBroken { durability, .. } => {
                ManualFishingModifierTerminalOutcomeV1::LineBroken {
                    durability: self.modifier_terminal_durability_receipt_v1(&durability)?,
                }
            }
            PendingManualFishingLureXSelectedOutcomeV1::OverCapEscaped { durability, .. } => {
                ManualFishingModifierTerminalOutcomeV1::OverCapEscaped {
                    durability: self.modifier_terminal_durability_receipt_v1(&durability)?,
                }
            }
            PendingManualFishingLureXSelectedOutcomeV1::DirectBook {
                staged, durability, ..
            } => ManualFishingModifierTerminalOutcomeV1::Book {
                deliveries: staged.deliveries,
                progression: staged.progression,
                durability: self.modifier_terminal_durability_receipt_v1(&durability)?,
            },
        };
        let receipt = ManualFishingLureXTerminalReceiptV1 {
            receipt_kind: ManualFishingTerminalReceiptKindV1::LureX,
            operation_id: self.preflight.operation_id,
            player_id: self.preflight.player_id,
            area: self.preflight.area_access.area,
            cooldown_millis: cooldown.cooldown_millis,
            outcome,
        };
        finalize_manual_fishing_lure_x_v1(&mut self.tx, &receipt).await?;
        self.tx
            .commit()
            .await
            .map_err(ManualFishingModifierTerminalError::from)?;
        Ok(receipt)
    }

    /// Atomically commits fully resolved Multi-Treasure-I-X-only outcomes.
    pub async fn commit_multi_treasure_v1(
        mut self,
    ) -> Result<ManualFishingMultiTreasureTerminalReceiptV1, ManualFishingCastOwnerError> {
        let multi_treasure_level = self.multi_treasure_only_level_v1()?;
        let staged = self.stage_multi_treasure_selected_outcome_v1().await?;
        let outcome = match staged {
            PendingManualFishingMultiTreasureSelectedOutcomeV1::LandedFish {
                delivery,
                progression,
                durability,
            } => ManualFishingModifierTerminalOutcomeV1::Fish {
                deliveries: vec![delivery],
                progression,
                durability: self.modifier_terminal_durability_receipt_v1(&durability)?,
            },
            PendingManualFishingMultiTreasureSelectedOutcomeV1::NonFish { staged, durability } => {
                ManualFishingModifierTerminalOutcomeV1::NonFish {
                    delivery: staged.delivery,
                    progression: staged.progression,
                    durability: self.modifier_terminal_durability_receipt_v1(&durability)?,
                }
            }
            PendingManualFishingMultiTreasureSelectedOutcomeV1::LineBroken { durability } => {
                ManualFishingModifierTerminalOutcomeV1::LineBroken {
                    durability: self.modifier_terminal_durability_receipt_v1(&durability)?,
                }
            }
            PendingManualFishingMultiTreasureSelectedOutcomeV1::OverCapEscaped { durability } => {
                ManualFishingModifierTerminalOutcomeV1::OverCapEscaped {
                    durability: self.modifier_terminal_durability_receipt_v1(&durability)?,
                }
            }
            PendingManualFishingMultiTreasureSelectedOutcomeV1::DirectBook {
                staged,
                durability,
            } => ManualFishingModifierTerminalOutcomeV1::Book {
                deliveries: staged.deliveries,
                progression: staged.progression,
                durability: self.modifier_terminal_durability_receipt_v1(&durability)?,
            },
        };
        let receipt = ManualFishingMultiTreasureTerminalReceiptV1 {
            receipt_kind: ManualFishingTerminalReceiptKindV1::MultiTreasure,
            operation_id: self.preflight.operation_id,
            player_id: self.preflight.player_id,
            area: self.preflight.area_access.area,
            multi_treasure_level,
            outcome,
        };
        finalize_manual_fishing_multi_treasure_v1(&mut self.tx, &receipt).await?;
        self.tx
            .commit()
            .await
            .map_err(ManualFishingModifierTerminalError::from)?;
        Ok(receipt)
    }

    /// Atomically commits fully resolved Sturdy-Bait-only outcomes and its exact
    /// one-unit bait settlement in the same transaction.
    pub async fn commit_sturdy_bait_v1(
        mut self,
    ) -> Result<ManualFishingSturdyBaitTerminalReceiptV1, ManualFishingCastOwnerError> {
        self.ensure_sturdy_bait_only_cast_v1()?;
        let bait_settlement = self.bait.clone();
        let staged = self.stage_sturdy_bait_selected_outcome_v1().await?;
        let outcome = match staged {
            PendingManualFishingSturdyBaitSelectedOutcomeV1::LandedFish {
                delivery,
                progression,
                durability,
            } => ManualFishingModifierTerminalOutcomeV1::Fish {
                deliveries: vec![delivery],
                progression,
                durability: self.modifier_terminal_durability_receipt_v1(&durability)?,
            },
            PendingManualFishingSturdyBaitSelectedOutcomeV1::NonFish { staged, durability } => {
                ManualFishingModifierTerminalOutcomeV1::NonFish {
                    delivery: staged.delivery,
                    progression: staged.progression,
                    durability: self.modifier_terminal_durability_receipt_v1(&durability)?,
                }
            }
            PendingManualFishingSturdyBaitSelectedOutcomeV1::LineBroken { durability } => {
                ManualFishingModifierTerminalOutcomeV1::LineBroken {
                    durability: self.modifier_terminal_durability_receipt_v1(&durability)?,
                }
            }
            PendingManualFishingSturdyBaitSelectedOutcomeV1::OverCapEscaped { durability } => {
                ManualFishingModifierTerminalOutcomeV1::OverCapEscaped {
                    durability: self.modifier_terminal_durability_receipt_v1(&durability)?,
                }
            }
            PendingManualFishingSturdyBaitSelectedOutcomeV1::DirectBook { staged, durability } => {
                ManualFishingModifierTerminalOutcomeV1::Book {
                    deliveries: staged.deliveries,
                    progression: staged.progression,
                    durability: self.modifier_terminal_durability_receipt_v1(&durability)?,
                }
            }
        };
        let receipt = ManualFishingSturdyBaitTerminalReceiptV1 {
            receipt_kind: ManualFishingTerminalReceiptKindV1::SturdyBait,
            operation_id: self.preflight.operation_id,
            player_id: self.preflight.player_id,
            area: self.preflight.area_access.area,
            bait_settlement,
            outcome,
        };
        finalize_manual_fishing_sturdy_bait_v1(&mut self.tx, &receipt).await?;
        self.tx
            .commit()
            .await
            .map_err(ManualFishingModifierTerminalError::from)?;
        Ok(receipt)
    }

    /// Atomically commits fully resolved School-Bait-only outcomes with the exact
    /// proc provenance and one-unit bait settlement.
    pub async fn commit_school_bait_v1(
        mut self,
    ) -> Result<ManualFishingSchoolBaitTerminalReceiptV1, ManualFishingCastOwnerError> {
        self.ensure_school_bait_only_cast_v1()?;
        let bait_settlement = self.bait.clone();
        let staged = self.stage_school_bait_selected_outcome_v1().await?;
        let (school_quantity, outcome) = match staged {
            PendingManualFishingSchoolBaitSelectedOutcomeV1::LandedFish {
                quantity,
                deliveries,
                progression,
                durability,
            } => (
                Some(quantity),
                ManualFishingModifierTerminalOutcomeV1::Fish {
                    deliveries,
                    progression,
                    durability: self.modifier_terminal_durability_receipt_v1(&durability)?,
                },
            ),
            PendingManualFishingSchoolBaitSelectedOutcomeV1::NonFish { staged, durability } => (
                None,
                ManualFishingModifierTerminalOutcomeV1::NonFish {
                    delivery: staged.delivery,
                    progression: staged.progression,
                    durability: self.modifier_terminal_durability_receipt_v1(&durability)?,
                },
            ),
            PendingManualFishingSchoolBaitSelectedOutcomeV1::LineBroken {
                quantity,
                durability,
            } => (
                Some(quantity),
                ManualFishingModifierTerminalOutcomeV1::LineBroken {
                    durability: self.modifier_terminal_durability_receipt_v1(&durability)?,
                },
            ),
            PendingManualFishingSchoolBaitSelectedOutcomeV1::OverCapEscaped {
                quantity,
                durability,
            } => (
                Some(quantity),
                ManualFishingModifierTerminalOutcomeV1::OverCapEscaped {
                    durability: self.modifier_terminal_durability_receipt_v1(&durability)?,
                },
            ),
            PendingManualFishingSchoolBaitSelectedOutcomeV1::DirectBook { staged, durability } => (
                None,
                ManualFishingModifierTerminalOutcomeV1::Book {
                    deliveries: staged.deliveries,
                    progression: staged.progression,
                    durability: self.modifier_terminal_durability_receipt_v1(&durability)?,
                },
            ),
        };
        let receipt = ManualFishingSchoolBaitTerminalReceiptV1 {
            receipt_kind: ManualFishingTerminalReceiptKindV1::SchoolBait,
            operation_id: self.preflight.operation_id,
            player_id: self.preflight.player_id,
            area: self.preflight.area_access.area,
            bait_settlement,
            school_quantity,
            outcome,
        };
        finalize_manual_fishing_school_bait_v1(&mut self.tx, &receipt).await?;
        self.tx
            .commit()
            .await
            .map_err(ManualFishingModifierTerminalError::from)?;
        Ok(receipt)
    }

    fn modifier_terminal_durability_receipt_v1(
        &self,
        applied: &AppliedFishingRodDurabilityState,
    ) -> Result<FishingRodDurabilityMutationReceiptV1, ManualFishingCastOwnerError> {
        let receipt = self
            .staged_durability
            .as_ref()
            .ok_or(ManualFishingCastOwnerError::ModifierTerminalDurabilityMissing)?;
        if &receipt.applied != applied {
            return Err(ManualFishingCastOwnerError::ModifierTerminalDurabilityMismatch);
        }
        Ok(receipt.clone())
    }

    /// Atomically commits fully resolved exact Treasure-X-only outcomes.
    ///
    /// Treasure X changes only the outer catch-branch weighting. The exact-X loadout
    /// is already enforced by the selected-outcome owner, so landed Fish,
    /// Junk/non-book Treasure/direct Finished Book and line break may cross the terminal boundary.
    /// Survived over-cap Fish stays non-terminal.
    pub async fn commit_treasure_x_v1(
        mut self,
    ) -> Result<ManualFishingTreasureXTerminalReceiptV1, ManualFishingCastOwnerError> {
        self.ensure_treasure_x_only_cast_v1()?;
        let staged = self.stage_treasure_x_selected_outcome_v1().await?;
        let outcome = match staged {
            PendingManualFishingTreasureXSelectedOutcomeV1::LandedFish {
                delivery,
                progression,
                durability,
            } => {
                let durability = self.treasure_x_terminal_durability_receipt_v1(&durability)?;
                ManualFishingTreasureXTerminalOutcomeV1::Fish {
                    delivery,
                    progression,
                    durability,
                }
            }
            PendingManualFishingTreasureXSelectedOutcomeV1::NonFish { staged, durability } => {
                let durability = self.treasure_x_terminal_durability_receipt_v1(&durability)?;
                ManualFishingTreasureXTerminalOutcomeV1::NonFish {
                    delivery: staged.delivery,
                    progression: staged.progression,
                    durability,
                }
            }
            PendingManualFishingTreasureXSelectedOutcomeV1::LineBroken { durability } => {
                let durability = self.treasure_x_terminal_durability_receipt_v1(&durability)?;
                ManualFishingTreasureXTerminalOutcomeV1::LineBroken { durability }
            }
            PendingManualFishingTreasureXSelectedOutcomeV1::OverCapEscaped { durability } => {
                let durability = self.treasure_x_terminal_durability_receipt_v1(&durability)?;
                ManualFishingTreasureXTerminalOutcomeV1::OverCapEscaped { durability }
            }
            PendingManualFishingTreasureXSelectedOutcomeV1::DirectBook { staged, durability } => {
                let durability = self.treasure_x_terminal_durability_receipt_v1(&durability)?;
                ManualFishingTreasureXTerminalOutcomeV1::Book {
                    deliveries: staged.deliveries,
                    progression: staged.progression,
                    durability,
                }
            }
        };
        let receipt = ManualFishingTreasureXTerminalReceiptV1 {
            receipt_kind: ManualFishingTerminalReceiptKindV1::TreasureX,
            operation_id: self.preflight.operation_id,
            player_id: self.preflight.player_id,
            area: self.preflight.area_access.area,
            outcome,
        };
        finalize_manual_fishing_treasure_x_v1(&mut self.tx, &receipt).await?;
        self.tx
            .commit()
            .await
            .map_err(ManualFishingTreasureXTerminalError::from)?;
        Ok(receipt)
    }

    fn treasure_x_terminal_durability_receipt_v1(
        &self,
        applied: &AppliedFishingRodDurabilityState,
    ) -> Result<FishingRodDurabilityMutationReceiptV1, ManualFishingCastOwnerError> {
        let receipt = self
            .staged_durability
            .as_ref()
            .ok_or(ManualFishingCastOwnerError::TreasureXTerminalDurabilityMissing)?;
        if &receipt.applied != applied {
            return Err(ManualFishingCastOwnerError::TreasureXTerminalDurabilityMismatch);
        }
        Ok(receipt.clone())
    }

    /// Atomically commits fully resolved exact SharpHook-I-X-only outcomes.
    ///
    /// SharpHook changes only the unresolved post-line-break over-cap catch chance.
    /// Therefore landed within-capability Fish, Junk/non-book Treasure/direct Finished Book and
    /// line break may cross the terminal boundary. Survived over-cap Fish stays non-terminal.
    pub async fn commit_sharp_hook_v1(
        mut self,
    ) -> Result<ManualFishingSharpHookTerminalReceiptV1, ManualFishingCastOwnerError> {
        let sharp_hook_level = self.sharp_hook_only_level_v1()?;
        let staged = self.stage_sharp_hook_selected_outcome_v1().await?;
        let outcome = match staged {
            PendingManualFishingSharpHookSelectedOutcomeV1::LandedFish {
                delivery,
                progression,
                durability,
            } => {
                let durability = self.sharp_hook_terminal_durability_receipt_v1(&durability)?;
                ManualFishingSharpHookTerminalOutcomeV1::Fish {
                    delivery,
                    progression,
                    durability,
                }
            }
            PendingManualFishingSharpHookSelectedOutcomeV1::NonFish { staged, durability } => {
                let durability = self.sharp_hook_terminal_durability_receipt_v1(&durability)?;
                ManualFishingSharpHookTerminalOutcomeV1::NonFish {
                    delivery: staged.delivery,
                    progression: staged.progression,
                    durability,
                }
            }
            PendingManualFishingSharpHookSelectedOutcomeV1::LineBroken { durability } => {
                let durability = self.sharp_hook_terminal_durability_receipt_v1(&durability)?;
                ManualFishingSharpHookTerminalOutcomeV1::LineBroken { durability }
            }
            PendingManualFishingSharpHookSelectedOutcomeV1::OverCapEscaped { durability } => {
                let durability = self.sharp_hook_terminal_durability_receipt_v1(&durability)?;
                ManualFishingSharpHookTerminalOutcomeV1::OverCapEscaped { durability }
            }
            PendingManualFishingSharpHookSelectedOutcomeV1::DirectBook { staged, durability } => {
                let durability = self.sharp_hook_terminal_durability_receipt_v1(&durability)?;
                ManualFishingSharpHookTerminalOutcomeV1::Book {
                    deliveries: staged.deliveries,
                    progression: staged.progression,
                    durability,
                }
            }
        };
        let receipt = ManualFishingSharpHookTerminalReceiptV1 {
            receipt_kind: ManualFishingTerminalReceiptKindV1::SharpHook,
            operation_id: self.preflight.operation_id,
            player_id: self.preflight.player_id,
            area: self.preflight.area_access.area,
            sharp_hook_level,
            outcome,
        };
        finalize_manual_fishing_sharp_hook_v1(&mut self.tx, &receipt).await?;
        self.tx
            .commit()
            .await
            .map_err(ManualFishingSharpHookTerminalError::from)?;
        Ok(receipt)
    }

    fn sharp_hook_terminal_durability_receipt_v1(
        &self,
        applied: &AppliedFishingRodDurabilityState,
    ) -> Result<FishingRodDurabilityMutationReceiptV1, ManualFishingCastOwnerError> {
        let receipt = self
            .staged_durability
            .as_ref()
            .ok_or(ManualFishingCastOwnerError::SharpHookTerminalDurabilityMissing)?;
        if &receipt.applied != applied {
            return Err(ManualFishingCastOwnerError::SharpHookTerminalDurabilityMismatch);
        }
        Ok(receipt.clone())
    }

    /// Atomically commits the fully resolved exact Unbreaking-X-only path.
    ///
    /// Landed Fish/Junk/non-book Treasure/direct Finished Book include their successful children,
    /// the pinned 20% wear preview and the matching operation-keyed durability receipt.
    /// A line break commits Rod destruction without sampling Unbreaking or awarding
    /// successful XP. Survived over-cap Fish remains non-terminal.
    pub async fn commit_unbreaking_x_v1(
        mut self,
    ) -> Result<ManualFishingUnbreakingXTerminalReceiptV1, ManualFishingCastOwnerError> {
        self.ensure_unbreaking_x_only_cast_v1()?;
        let staged = self.stage_unbreaking_x_selected_outcome_v1().await?;
        let outcome = match staged {
            PendingManualFishingUnbreakingXSelectedOutcomeV1::LandedFish {
                delivery,
                progression,
                durability,
            } => {
                let wear = self.preview_unbreaking_x_ordinary_wear_v1()?;
                let durability = self.unbreaking_x_terminal_durability_receipt_v1(&durability)?;
                ManualFishingUnbreakingXTerminalOutcomeV1::Fish {
                    delivery,
                    progression,
                    wear,
                    durability,
                }
            }
            PendingManualFishingUnbreakingXSelectedOutcomeV1::NonFish { staged, durability } => {
                let wear = self.preview_unbreaking_x_ordinary_wear_v1()?;
                let durability = self.unbreaking_x_terminal_durability_receipt_v1(&durability)?;
                ManualFishingUnbreakingXTerminalOutcomeV1::NonFish {
                    delivery: staged.delivery,
                    progression: staged.progression,
                    wear,
                    durability,
                }
            }
            PendingManualFishingUnbreakingXSelectedOutcomeV1::LineBroken { durability } => {
                let durability = self.unbreaking_x_terminal_durability_receipt_v1(&durability)?;
                ManualFishingUnbreakingXTerminalOutcomeV1::LineBroken { durability }
            }
            PendingManualFishingUnbreakingXSelectedOutcomeV1::OverCapEscaped { durability } => {
                let wear = self.preview_unbreaking_x_ordinary_wear_v1()?;
                let durability = self.unbreaking_x_terminal_durability_receipt_v1(&durability)?;
                ManualFishingUnbreakingXTerminalOutcomeV1::OverCapEscaped { wear, durability }
            }
            PendingManualFishingUnbreakingXSelectedOutcomeV1::DirectBook { staged, durability } => {
                let wear = self.preview_unbreaking_x_ordinary_wear_v1()?;
                let durability = self.unbreaking_x_terminal_durability_receipt_v1(&durability)?;
                ManualFishingUnbreakingXTerminalOutcomeV1::Book {
                    deliveries: staged.deliveries,
                    progression: staged.progression,
                    wear,
                    durability,
                }
            }
        };
        let receipt = ManualFishingUnbreakingXTerminalReceiptV1 {
            receipt_kind: ManualFishingTerminalReceiptKindV1::UnbreakingX,
            operation_id: self.preflight.operation_id,
            player_id: self.preflight.player_id,
            area: self.preflight.area_access.area,
            outcome,
        };
        finalize_manual_fishing_unbreaking_x_v1(&mut self.tx, &receipt).await?;
        self.tx
            .commit()
            .await
            .map_err(ManualFishingUnbreakingXTerminalError::from)?;
        Ok(receipt)
    }

    fn unbreaking_x_terminal_durability_receipt_v1(
        &self,
        applied: &AppliedFishingRodDurabilityState,
    ) -> Result<FishingRodDurabilityMutationReceiptV1, ManualFishingCastOwnerError> {
        let receipt = self
            .staged_durability
            .as_ref()
            .ok_or(ManualFishingCastOwnerError::UnbreakingXTerminalDurabilityMissing)?;
        if &receipt.applied != applied {
            return Err(ManualFishingCastOwnerError::UnbreakingXTerminalDurabilityMismatch);
        }
        Ok(receipt.clone())
    }

    /// Atomically commits the fully resolved zero-modifier ordinary non-Gold Rod path.
    ///
    /// Landed Fish/Junk/non-book Treasure carry their already-staged asset,
    /// successful progression and operation-keyed ordinary wear receipt. A line
    /// break commits only Rod destruction. A survived over-cap Fish commits either the
    /// landed Fish or a Rod-wear-only escape; direct Enchant Books use their dedicated delivery.
    pub async fn commit_unmodified_ordinary_v1(
        mut self,
    ) -> Result<ManualFishingUnmodifiedOrdinaryTerminalReceiptV1, ManualFishingCastOwnerError> {
        let EquippedFishingRodKind::Ordinary { tier } = self.preflight.rod.kind else {
            return Err(ManualFishingCastOwnerError::UnmodifiedOrdinaryTerminalRequiresOrdinaryRod);
        };
        if tier == EquipmentTier::Gold {
            return Err(ManualFishingCastOwnerError::UnmodifiedOrdinaryTerminalRequiresOrdinaryRod);
        }
        self.ensure_unmodified_cast_v1()?;

        let staged = self.stage_unmodified_selected_outcome_v1().await?;
        let outcome = match staged {
            PendingManualFishingUnmodifiedSelectedOutcomeV1::LandedFish {
                delivery,
                progression,
                durability,
            } => {
                let durability = self.terminal_durability_receipt_v1(&durability)?;
                ManualFishingUnmodifiedOrdinaryTerminalOutcomeV1::Fish {
                    delivery,
                    progression,
                    durability,
                }
            }
            PendingManualFishingUnmodifiedSelectedOutcomeV1::NonFish { staged, durability } => {
                let durability = self.terminal_durability_receipt_v1(&durability)?;
                ManualFishingUnmodifiedOrdinaryTerminalOutcomeV1::NonFish {
                    delivery: staged.delivery,
                    progression: staged.progression,
                    durability,
                }
            }
            PendingManualFishingUnmodifiedSelectedOutcomeV1::LineBroken { durability } => {
                let durability = self.terminal_durability_receipt_v1(&durability)?;
                ManualFishingUnmodifiedOrdinaryTerminalOutcomeV1::LineBroken { durability }
            }
            PendingManualFishingUnmodifiedSelectedOutcomeV1::OverCapEscaped { durability } => {
                let durability = self.terminal_durability_receipt_v1(&durability)?;
                ManualFishingUnmodifiedOrdinaryTerminalOutcomeV1::OverCapEscaped { durability }
            }
            PendingManualFishingUnmodifiedSelectedOutcomeV1::DirectBook { staged, durability } => {
                let durability = self.terminal_durability_receipt_v1(&durability)?;
                ManualFishingUnmodifiedOrdinaryTerminalOutcomeV1::Book {
                    deliveries: staged.deliveries,
                    progression: staged.progression,
                    durability,
                }
            }
        };
        let receipt = ManualFishingUnmodifiedOrdinaryTerminalReceiptV1 {
            receipt_kind: ManualFishingTerminalReceiptKindV1::UnmodifiedOrdinary,
            operation_id: self.preflight.operation_id,
            player_id: self.preflight.player_id,
            area: self.preflight.area_access.area,
            outcome,
        };
        finalize_manual_fishing_unmodified_ordinary_v1(&mut self.tx, &receipt).await?;
        self.tx
            .commit()
            .await
            .map_err(ManualFishingUnmodifiedOrdinaryTerminalError::from)?;
        Ok(receipt)
    }

    fn terminal_durability_receipt_v1(
        &self,
        applied: &AppliedFishingRodDurabilityState,
    ) -> Result<FishingRodDurabilityMutationReceiptV1, ManualFishingCastOwnerError> {
        let receipt = self
            .staged_durability
            .as_ref()
            .ok_or(ManualFishingCastOwnerError::UnmodifiedOrdinaryTerminalDurabilityMissing)?;
        if &receipt.applied != applied {
            return Err(ManualFishingCastOwnerError::UnmodifiedOrdinaryTerminalDurabilityMismatch);
        }
        Ok(receipt.clone())
    }

    /// Atomically commits the complete no-modifier Starter Pool + Starter Basic
    /// path for Fish, Junk, Treasure payloads, or a direct Finished Enchant Book.
    ///
    /// No other area/Rod/modifier path is authorized by this narrow terminal owner.
    pub async fn commit_unmodified_starter_base_v1(
        mut self,
    ) -> Result<ManualFishingStarterBaseTerminalReceiptV1, ManualFishingCastOwnerError> {
        let staged = self.stage_unmodified_starter_base_outcome_v1().await?;
        let outcome = match staged {
            PendingManualFishingStarterBaseOutcomeV1::Fish {
                delivery,
                progression,
            } => ManualFishingStarterBaseTerminalOutcomeV1::Fish {
                delivery,
                progression,
            },
            PendingManualFishingStarterBaseOutcomeV1::NonFish { staged } => {
                ManualFishingStarterBaseTerminalOutcomeV1::NonFish {
                    delivery: staged.delivery,
                    progression: staged.progression,
                }
            }
            PendingManualFishingStarterBaseOutcomeV1::DirectBook { staged } => {
                ManualFishingStarterBaseTerminalOutcomeV1::Book {
                    deliveries: staged.deliveries,
                    progression: staged.progression,
                }
            }
        };
        let receipt = ManualFishingStarterBaseTerminalReceiptV1 {
            operation_id: self.preflight.operation_id,
            player_id: self.preflight.player_id,
            area: self.preflight.area_access.area,
            outcome,
        };
        finalize_manual_fishing_starter_base_v1(&mut self.tx, &receipt).await?;
        self.tx
            .commit()
            .await
            .map_err(ManualFishingStarterBaseTerminalError::from)?;
        Ok(receipt)
    }

    pub async fn rollback(self) -> Result<(), sqlx::Error> {
        self.tx.rollback().await
    }
}

fn locked_pre_cap_modifiers(
    rod: EquippedFishingRodKind,
    consumed: &[FishingBaitCastConsumptionEntry],
) -> (bool, bool) {
    let treasure_bait_active = consumed.iter().any(|entry| {
        entry.bait == FishingBait::Treasure
            && entry.action == FishingBaitCastConsumptionAction::ConsumeForCast
    });
    let ordinary_gold_rod_active = matches!(
        rod,
        EquippedFishingRodKind::Ordinary {
            tier: EquipmentTier::Gold
        }
    );
    (treasure_bait_active, ordinary_gold_rod_active)
}

/// Begins the stateful manual cast in an *owned* caller-provided PostgreSQL transaction.
///
/// This composes the pinned operation RNG/preflight/locks and actual active bait consumption
/// under one transaction owner, deriving the known pre-cap branch modifiers from locked
/// canonical Rod state and the settled bait receipt, never caller-supplied gameplay flags.
///
/// The returned pending owner may commit only through the explicitly implemented narrow terminal
/// lifecycles; unsupported states remain rollback-owned and fail closed.
/// Creates/resumes the canonical request-key operation and immediately enters
/// authoritative manual-Fishing preflight in the same caller-owned transaction.
///
/// This is the adapter-safe resolver: adapters provide actor/request-key/area only and cannot supply
/// an operation id, player id or RNG root. If operation resolution or preflight fails, the owned
/// transaction drops and the newly inserted PENDING operation is rolled back with every partial
/// preflight mutation. Callers that want automatic supported-route selection should use
/// `commit_supported_manual_fishing_cast_request_v1`.
/// Resolves a request-key cast as either new/PENDING work or an exact typed committed replay.
/// A COMMITTED replay never re-enters preflight, bait, item, progression or RNG mutation; the read
/// transaction is closed first.
pub async fn resolve_manual_fishing_cast_request_v1<'c>(
    mut tx: Transaction<'c, Postgres>,
    discord_user_id: u64,
    external_request_key: &str,
    area: FishingArea,
) -> Result<ManualFishingCastRequestResolutionV1<'c>, ManualFishingCastOwnerError> {
    match resolve_manual_fishing_operation_v1(&mut tx, discord_user_id, external_request_key, area)
        .await?
    {
        ManualFishingOperationResolutionV1::Pending(operation) => begin_manual_fishing_cast_v1(
            tx,
            operation.operation_id,
            operation.player_id,
            operation.area,
        )
        .await
        .map(Box::new)
        .map(ManualFishingCastRequestResolutionV1::Pending),
        ManualFishingOperationResolutionV1::CommittedStarterBase(receipt) => {
            tx.commit()
                .await
                .map_err(ManualFishingOperationError::from)?;
            Ok(ManualFishingCastRequestResolutionV1::CommittedStarterBase(
                receipt,
            ))
        }
        ManualFishingOperationResolutionV1::CommittedUnmodifiedOrdinary(receipt) => {
            tx.commit()
                .await
                .map_err(ManualFishingOperationError::from)?;
            Ok(ManualFishingCastRequestResolutionV1::CommittedUnmodifiedOrdinary(receipt))
        }
        ManualFishingOperationResolutionV1::CommittedStrengthen(receipt) => {
            tx.commit()
                .await
                .map_err(ManualFishingOperationError::from)?;
            Ok(ManualFishingCastRequestResolutionV1::CommittedStrengthen(
                receipt,
            ))
        }
        ManualFishingOperationResolutionV1::CommittedSharpHook(receipt) => {
            tx.commit()
                .await
                .map_err(ManualFishingOperationError::from)?;
            Ok(ManualFishingCastRequestResolutionV1::CommittedSharpHook(
                receipt,
            ))
        }
        ManualFishingOperationResolutionV1::CommittedTreasureX(receipt) => {
            tx.commit()
                .await
                .map_err(ManualFishingOperationError::from)?;
            Ok(ManualFishingCastRequestResolutionV1::CommittedTreasureX(
                receipt,
            ))
        }
        ManualFishingOperationResolutionV1::CommittedBaitRack(receipt) => {
            tx.commit()
                .await
                .map_err(ManualFishingOperationError::from)?;
            Ok(ManualFishingCastRequestResolutionV1::CommittedBaitRack(
                receipt,
            ))
        }
        ManualFishingOperationResolutionV1::CommittedComposed(receipt) => {
            tx.commit()
                .await
                .map_err(ManualFishingOperationError::from)?;
            Ok(ManualFishingCastRequestResolutionV1::CommittedComposed(
                receipt,
            ))
        }
        ManualFishingOperationResolutionV1::CommittedLureX(receipt) => {
            tx.commit()
                .await
                .map_err(ManualFishingOperationError::from)?;
            Ok(ManualFishingCastRequestResolutionV1::CommittedLureX(
                receipt,
            ))
        }
        ManualFishingOperationResolutionV1::CommittedMulticatch(receipt) => {
            tx.commit()
                .await
                .map_err(ManualFishingOperationError::from)?;
            Ok(ManualFishingCastRequestResolutionV1::CommittedMulticatch(
                receipt,
            ))
        }
        ManualFishingOperationResolutionV1::CommittedMultiTreasure(receipt) => {
            tx.commit()
                .await
                .map_err(ManualFishingOperationError::from)?;
            Ok(ManualFishingCastRequestResolutionV1::CommittedMultiTreasure(receipt))
        }
        ManualFishingOperationResolutionV1::CommittedSturdyBait(receipt) => {
            tx.commit()
                .await
                .map_err(ManualFishingOperationError::from)?;
            Ok(ManualFishingCastRequestResolutionV1::CommittedSturdyBait(
                receipt,
            ))
        }
        ManualFishingOperationResolutionV1::CommittedSchoolBait(receipt) => {
            tx.commit()
                .await
                .map_err(ManualFishingOperationError::from)?;
            Ok(ManualFishingCastRequestResolutionV1::CommittedSchoolBait(
                receipt,
            ))
        }
        ManualFishingOperationResolutionV1::CommittedUnbreakingX(receipt) => {
            tx.commit()
                .await
                .map_err(ManualFishingOperationError::from)?;
            Ok(ManualFishingCastRequestResolutionV1::CommittedUnbreakingX(
                receipt,
            ))
        }
    }
}

/// Resolves and commits any currently supported narrow manual-Fishing terminal lifecycle.
///
/// Adapters provide only the external request identity and area. For new/PENDING work, the service
/// derives the terminal route from locked Rod/enchant/bait state and delegates to the corresponding
/// narrow terminal owner. For COMMITTED replay, the existing typed receipt is returned directly.
/// Unsupported modifiers and unresolved physical outcomes fail closed; no fallback route is guessed.
pub async fn commit_supported_manual_fishing_cast_request_v1<'c>(
    tx: Transaction<'c, Postgres>,
    discord_user_id: u64,
    external_request_key: &str,
    area: FishingArea,
) -> Result<ManualFishingSupportedTerminalReceiptV1, ManualFishingCastOwnerError> {
    match resolve_manual_fishing_cast_request_v1(tx, discord_user_id, external_request_key, area)
        .await?
    {
        ManualFishingCastRequestResolutionV1::Pending(pending) => {
            (*pending).commit_supported_terminal_v1().await
        }
        ManualFishingCastRequestResolutionV1::CommittedStarterBase(receipt) => Ok(
            ManualFishingSupportedTerminalReceiptV1::StarterBase(receipt),
        ),
        ManualFishingCastRequestResolutionV1::CommittedUnmodifiedOrdinary(receipt) => Ok(
            ManualFishingSupportedTerminalReceiptV1::UnmodifiedOrdinary(receipt),
        ),
        ManualFishingCastRequestResolutionV1::CommittedStrengthen(receipt) => {
            Ok(ManualFishingSupportedTerminalReceiptV1::Strengthen(receipt))
        }
        ManualFishingCastRequestResolutionV1::CommittedSharpHook(receipt) => {
            Ok(ManualFishingSupportedTerminalReceiptV1::SharpHook(receipt))
        }
        ManualFishingCastRequestResolutionV1::CommittedTreasureX(receipt) => {
            Ok(ManualFishingSupportedTerminalReceiptV1::TreasureX(receipt))
        }
        ManualFishingCastRequestResolutionV1::CommittedBaitRack(receipt) => {
            Ok(ManualFishingSupportedTerminalReceiptV1::BaitRack(receipt))
        }
        ManualFishingCastRequestResolutionV1::CommittedLureX(receipt) => {
            Ok(ManualFishingSupportedTerminalReceiptV1::LureX(receipt))
        }
        ManualFishingCastRequestResolutionV1::CommittedComposed(receipt) => {
            Ok(ManualFishingSupportedTerminalReceiptV1::Composed(receipt))
        }
        ManualFishingCastRequestResolutionV1::CommittedMulticatch(receipt) => {
            Ok(ManualFishingSupportedTerminalReceiptV1::Multicatch(receipt))
        }
        ManualFishingCastRequestResolutionV1::CommittedMultiTreasure(receipt) => Ok(
            ManualFishingSupportedTerminalReceiptV1::MultiTreasure(receipt),
        ),
        ManualFishingCastRequestResolutionV1::CommittedSturdyBait(receipt) => {
            Ok(ManualFishingSupportedTerminalReceiptV1::SturdyBait(receipt))
        }
        ManualFishingCastRequestResolutionV1::CommittedSchoolBait(receipt) => {
            Ok(ManualFishingSupportedTerminalReceiptV1::SchoolBait(receipt))
        }
        ManualFishingCastRequestResolutionV1::CommittedUnbreakingX(receipt) => Ok(
            ManualFishingSupportedTerminalReceiptV1::UnbreakingX(receipt),
        ),
    }
}

pub async fn begin_manual_fishing_cast_request_v1<'c>(
    mut tx: Transaction<'c, Postgres>,
    discord_user_id: u64,
    external_request_key: &str,
    area: FishingArea,
) -> Result<PendingManualFishingCastV1<'c>, ManualFishingCastOwnerError> {
    let operation = lock_or_create_manual_fishing_operation_v1(
        &mut tx,
        discord_user_id,
        external_request_key,
        area,
    )
    .await?;
    begin_manual_fishing_cast_v1(
        tx,
        operation.operation_id,
        operation.player_id,
        operation.area,
    )
    .await
}

pub async fn begin_manual_fishing_cast_v1<'c>(
    mut tx: Transaction<'c, Postgres>,
    operation_id: Uuid,
    player_id: Uuid,
    area: FishingArea,
) -> Result<PendingManualFishingCastV1<'c>, ManualFishingCastOwnerError> {
    let preflight =
        lock_manual_fishing_cast_preflight(&mut tx, operation_id, player_id, area).await?;
    let bait = settle_active_fishing_baits_for_cast(&mut tx, operation_id, player_id).await?;
    let (treasure_bait_active, ordinary_gold_rod_active) =
        locked_pre_cap_modifiers(preflight.rod.kind, &bait.plan.entries);

    Ok(PendingManualFishingCastV1 {
        tx,
        preflight,
        bait,
        pre_cap_branch_weights: fishing_catch_branch_pre_cap_weights_v1(
            treasure_bait_active,
            ordinary_gold_rod_active,
        ),
        staged_durability: None,
        staged_mending: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::FishingBaitCategory;

    fn treasure_bait_entry(
        action: FishingBaitCastConsumptionAction,
    ) -> FishingBaitCastConsumptionEntry {
        FishingBaitCastConsumptionEntry {
            bait: FishingBait::Treasure,
            category: FishingBaitCategory::Treasure,
            available_units_before: 1,
            units_consumed: 1,
            available_units_after: 0,
            action,
        }
    }

    #[test]
    fn only_consumed_treasure_bait_and_true_ordinary_gold_rod_modify_the_bucket() {
        let gold_rod = EquippedFishingRodKind::Ordinary {
            tier: EquipmentTier::Gold,
        };
        let (bait, gold) = locked_pre_cap_modifiers(
            gold_rod,
            &[treasure_bait_entry(
                FishingBaitCastConsumptionAction::ConsumeForCast,
            )],
        );
        assert_eq!((bait, gold), (true, true));

        let weights = fishing_catch_branch_pre_cap_weights_v1(bait, gold);
        assert_eq!(
            (weights.fish, weights.junk, weights.treasure),
            (70_400, 6_120, 3_703)
        );

        let (bait, gold) = locked_pre_cap_modifiers(
            EquippedFishingRodKind::StarterBasic,
            &[treasure_bait_entry(
                FishingBaitCastConsumptionAction::AutoDetachMissingUnit,
            )],
        );
        assert_eq!((bait, gold), (false, false));
        let weights = fishing_catch_branch_pre_cap_weights_v1(bait, gold);
        assert_eq!(
            (weights.fish, weights.junk, weights.treasure),
            (70_400, 6_800, 2_800)
        );
    }
}
