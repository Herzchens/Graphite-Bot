# Implementation Plan Deviations

This document records cases where implementation-time evidence caused Graphite to diverge from an earlier plan, plus challenged plan assumptions that were deliberately kept because no better evidence-backed design was found.

A plan is treated as a design hypothesis, not as authority. Changes recorded here must be supported by the active specification, repository state, tests, dependency/API evidence, or another authoritative source. Static suspicion alone is not enough.

Status labels:

- `CONFIRMED` — repository/spec/runtime evidence proves the planned assumption should change.
- `DISPROVED` — a suspected problem or alternative was checked and evidence does not support changing the plan.
- `UNRESOLVED` — evidence is insufficient to make a safe implementation decision; Graphite must fail closed or defer the behavior instead of guessing.

## SoulBind policy slice

Branch: `feat/soulbind-policy`

### 1. Ordinary-equipment eligibility must be explicit at the policy boundary

**Initial plan**

Use `EquipmentTier` as the primary SoulBind eligibility input and allow Netherite/Graphite tier selection to represent the eligible equipment set.

**Implementation-time finding — `CONFIRMED`**

The active specification restricts SoulBind to **ordinary Netherite or Graphite equipment**, while the current ItemDefinition/ItemInstance model has no authoritative typed `ordinary/special` discriminator. Tier alone therefore cannot prove the complete eligibility predicate.

**Final decision**

`preview_soulbind_binding` requires an already-resolved `is_ordinary_equipment` input in addition to tier. The pure kernel rejects non-ordinary equipment explicitly. A future stateful SoulBind owner must derive and revalidate that classification from authoritative versioned item data under the owning transaction; Discord input or cache state must not become authority.

No schema field was invented in this slice because the repository does not yet freeze the authoritative representation of that classification.

### 2. Percentage-fee arithmetic reuses `graphite_core::Money`

**Initial plan**

Introduce a Services-local checked integer helper for player-paid percentage fees so Slot Orb and SoulBind share identical ceiling behavior.

**Implementation-time finding — `CONFIRMED`**

`graphite_core::Money::ceil_basis_points()` already owns canonical checked non-negative percentage-ceiling arithmetic. Reimplementing the formula in `graphite-services` would create a second source of truth and unnecessary rounding-drift risk.

**Final decision**

The Services helper is only a thin whole-percent-to-basis-points adapter over `Money::ceil_basis_points()`. Slot Orb and SoulBind retain domain-specific validation/errors while the actual percentage arithmetic remains owned by Core.

Adding the existing `graphite-core` path dependency to `graphite-services` does not create a dependency cycle and follows the repository's current layering pattern.

### 3. Historical charged-appraisal watermark was removed (superseded)

> Superseded by the owner amendment of 6 December 2026, which fixes the missing rule: the watermark exists per binding cycle. See "Same-axis bonuses add, SoulBind remembers what was paid" at the end of this file. The text below is kept as history.

**Initial plan**

Persist a historical charged-appraisal/high-watermark value for SoulBound items. Appraisal decreases would not lower that watermark, preventing a later rebound below the previous high from charging again.

**Implementation-time finding — `CONFIRMED`**

The active specification freezes all of the following:

- a 60% charge for positive appraisal mutation;
- integer ceiling for player-paid percentage fees;
- `bind early + top-ups == bind late` for the appraisal-protection charge.

However, repository/spec review did **not** find an authoritative rule requiring historical high-watermark persistence or defining rebound behavior after an appraisal decrease. Persisting such state would therefore turn an implementation assumption into a gameplay/economy rule.

**Final decision**

The pure top-up kernel accepts the authoritative `previous_enhanced_appraisal` and `new_enhanced_appraisal` for the current mutation only.

For an increase:

`top_up = ceil(60% × new) - ceil(60% × previous)`

This telescopes across any monotonic increase path and preserves the explicit bind-early/bind-late invariant across integer rounding boundaries.

For equal/decreasing appraisal, top-up is zero and no refund is invented. Historical rebound semantics remain deliberately unspecified until an authoritative rule exists.

### 4. SoulBind remains an immediate policy/lifecycle domain, not a generic service job

**Challenged alternative — `DISPROVED`**

Because SoulBind is part of Phase 6 beside Repair/Forge/Smelting, implementation review considered whether it should reuse the generic `service_jobs` runtime/reservation model.

`service_jobs` currently represents long-running work with immutable reservation/runtime provenance and terminal RUNNING transitions. Binding/unbinding is instead an immediate atomic item/economy mutation with no canonical processing clock or progressive work state.

**Final decision**

Do not force SoulBind into `service_jobs`. A future SoulBind transaction should follow the repository's operation/idempotency/locking/ledger/progression conventions directly and atomically settle the item state, materials, Money, AEXP, events, and outbox effects.

### 5. AEXP settlement does not need a new SoulBind-specific primitive

**Challenged alternative — `DISPROVED`**

The progression crate already exposes transaction-composable Activity EXP grant/spend/loss settlement with stable mutation keys, authoritative non-negative enforcement, immutable provenance, and replay-safe receipts.

**Final decision**

SoulBind policy only freezes the tier-specific AEXP amount. The future owning transaction should reuse the progression settlement primitive rather than duplicate AEXP mutation logic in Services.

### 6. Regression coverage was strengthened beyond the initial example tests

**Initial plan**

Cover representative rounding examples and a small bind-early/top-up/bind-late sequence.

**Implementation-time finding — `CONFIRMED`**

The top-up invariant is specifically sensitive to integer-ceiling boundaries. A few hand-picked examples can prove examples but not give strong regression confidence across boundary transitions.

**Final decision**

A public-API integration regression exhaustively walks monotonic appraisal paths across a dense low-value range and checks that accumulated top-ups always equal bind-late liability. A second regression repeats the invariant near `i64::MAX` to prove supported boundary arithmetic remains representable and path-independent.

### 7. Dependency/toolchain audit did not justify a version bump in this slice

**Check result — `DISPROVED` for a SoulBind dependency bump**

The workspace direct dependency pins and production baseline were rechecked against current stable releases only; prerelease/beta/RC versions are excluded. No direct dependency used by this slice was proven to require a stable-version upgrade, so no unrelated dependency churn was mixed into the SoulBind commit.

The audit also checked the recent `arrayref` supply-chain concern instead of assuming `blake3` implied exposure; no branch change was justified from the current dependency evidence.

### 8. Missing committed `Cargo.lock` remains unresolved

**Implementation-time finding — `UNRESOLVED`**

This executable workspace currently does not commit a `Cargo.lock`, and `.gitignore` does not intentionally exclude it. Exact direct dependency pins reduce but do not eliminate transitive-resolution drift between builds.

A lockfile for an application/workspace would improve reproducibility, but the current implementation environment does not have Cargo available to generate and validate the lockfile. Hand-authoring one would be less trustworthy than deferring the change.

**Final decision**

Do not fabricate `Cargo.lock` in this slice. Resolve it in a dedicated reproducibility/dependency slice using Cargo, then run the full exact-head formatting, Clippy, workspace, and PostgreSQL integration gates.

## SoulBind items intentionally still unresolved

The policy slice does not invent values or persistence for the following:

- authoritative ordinary/special ItemDefinition classification representation;
- SoulBind Rune ItemDefinition, immutable definition version, and stack cap;
- persisted SoulBound state and rebind-cooldown ownership;
- authoritative ItemInstance-to-appraisal resolver and creation-roll persistence bridge;
- atomic Rune/material/Money/AEXP bind settlement;
- atomic unbind settlement and no-refund provenance;
- true-death SoulBind protection integration;
- bound Netherite → Graphite promotion integration with authoritative previous/new appraisal and atomic top-up settlement;
- repository `Cargo.lock` generation and validation.

## Equipment appraisal composition slice

Branch: `feat/equipment-appraisal-composition`

### 1. Missing creation-roll storage precision does not block exact pure policy math

**Initial plan assumption**

Treat final `EnhancedCanonicalAppraisal` composition as blocked until the repository freezes a concrete storage/fixed-point precision for immutable creation roll `q`.

**Implementation-time finding — `CONFIRMED`**

The active specification freezes `q ∈ [0,1]`, `RollFactor(q) = 1 + 0.12q²`, requires non-negative rational/fixed-point appraisal intermediates, and freezes both the `RecraftAppraisal` and final `EnhancedCanonicalAppraisal` formulas. It does **not** require the pure policy layer to choose the persistence encoding of `q`.

**Final decision**

Represent `CreationRoll` as a validated, normalized exact rational numerator/denominator in the pure Services API. The kernel chooses no gameplay precision and no database representation. Equivalent fractions normalize to the same value; zero and one are exact. A future ItemInstance resolver remains responsible for freezing how the immutable roll is stored and reconstructing the same rational value.

Arithmetic is checked and fails closed if an extreme rational representation exceeds supported `u128` intermediates; this is an implementation bound, not a gameplay precision rule.

### 2. Final enhanced appraisal uses an algebraically equivalent lower-overflow form

**Initial implementation shape**

Follow the written final formula literally by adding `EmbeddedEnchantValue` to the structural rational under a common denominator and then applying final round-half-up.

**Implementation-time finding — `CONFIRMED`**

`EmbeddedEnchantValue` is already an integer after its own frozen 70% round-half-up step. For any non-negative rational `x` and integer `k`:

`round_half_up(x + k) = round_half_up(x) + k`.

Therefore the literal formula is exactly equivalent to:

- `RecraftAppraisal = round_half_up(Base × RollFactor × UpgradeFactor)`;
- `EnhancedCanonicalAppraisal = RecraftAppraisal + EmbeddedEnchantValue`.

**Final decision**

Use the equivalent two-step form. It shares one structural calculation with Repair, guarantees the frozen `RecraftAppraisal <= EnhancedCanonicalAppraisal` invariant for non-negative embedded value, and avoids multiplying an already-integer enchant value by a potentially large structural denominator. This reduces overflow surface without changing any canonical result.

### 3. A new public generic rational framework was rejected

**Challenged alternative — `DISPROVED`**

The existing +N appraisal code already exposes the exact rational numerator/denominator needed for composition. Creating a new public generic `Rational` abstraction and refactoring all prior appraisal kernels into it would expand API surface and migration risk without a current cross-domain requirement.

**Final decision**

Keep `CreationRoll` domain-specific and keep fraction reduction/cross-cancellation helpers private to the composition module. Reuse the existing +N exact scaling output rather than duplicating `UpgradeFactor` math. Revisit a shared rational abstraction only if another implementation slice demonstrates a concrete repeated requirement.

### 4. Cross-cancellation is performed before rational multiplication

**Initial implementation possibility**

Multiply the already-scaled +N numerator directly by the Creation Roll factor numerator, then divide by the product of denominators.

**Implementation-time finding — `CONFIRMED`**

Direct multiplication can overflow `u128` earlier than mathematically necessary when factors share cancellable divisors.

**Final decision**

Reduce each fraction and cross-cancel numerator/denominator pairs before checked multiplication. Final half-up rounding compares the remainder against the half threshold instead of computing `numerator + denominator/2`, avoiding another avoidable addition-overflow edge.

### 5. Dependency/toolchain audit still does not justify dependency churn

**Check result — `DISPROVED` for an appraisal-composition dependency bump**

This slice needs no new external crate: exact rational composition, GCD reduction, checked multiplication, and half-up rounding are all implementable with the standard library and the existing Services appraisal APIs. The stable-only workspace/toolchain audit from the immediately preceding SoulBind slice remains current; no prerelease/beta/RC dependency is introduced.

**Final decision**

Do not add a bigint/rational dependency merely for convenience. Keep checked `u128` arithmetic and explicit fail-closed bounds. The separate missing-`Cargo.lock` reproducibility finding remains `UNRESOLVED` and is not hand-authored here.

## Equipment appraisal items intentionally still unresolved

This slice does not invent:

- database precision/encoding for the immutable creation roll;
- ItemDefinition/ItemInstance → canonical appraisal resolution and cache/storage policy;
- concrete enchant-definition → appraisal-class mapping;
- live recomputation hooks after +N, enchant, or tier-promotion mutations;
- the deterministic fractional-power algorithm for `UpgradeAEXP(N) = round10(20 × N^1.55)`;
- any finite +N gameplay cap absent from the specification.

## Ordinary fresh Forge policy slice

Branch: `feat/ordinary-forge-policy`

### 1. Structural-state persistence was deferred instead of inventing an authoritative classifier

**Initial next-step plan**

After finishing canonical appraisal composition, add typed ItemInstance persistence for immutable Creation Roll and mutable +N state, then expose an authoritative ItemInstance-to-appraisal resolver.

**Implementation-time finding — `CONFIRMED`**

Repository review found that ItemInstances still use generic `state JSONB` and exact versioned ItemDefinitions, but there is no authoritative typed ordinary/special equipment discriminator. The standard TierAnchor appraisal table is explicitly for ordinary equipment, while special definitions may use explicit `base_appraisal` overrides. A persistence table could store a rational roll, but it would not by itself let the resolver prove when the ordinary table is valid. The active specification also does not freeze the RNG distribution/quantization used to generate a fresh positive Creation Roll.

**Final decision**

Do not add persistence merely to create a storage location while the owning classification/generation semantics remain unresolved. Defer the ItemInstance appraisal bridge and implement the fully frozen ordinary fresh-Forge policy first. Revisit persistence when the authoritative ordinary/special classification and owning Forge/+N mutation boundaries can be modeled without guessing.

### 2. Fresh ordinary Forge resolves its own standard base appraisal

**Initial implementation possibility**

Accept an already-resolved `BaseEquipmentAppraisal` from the caller and calculate Forge material/Money/AEXP/time policy from it.

**Implementation-time finding — `CONFIRMED`**

An arbitrary caller-supplied appraisal could be a definition-specific special-item override. Passing it into an API named ordinary fresh Forge would allow a special definition to be accidentally priced as an ordinary recipe.

**Final decision**

`preview_fresh_ordinary_forge(tier, slot)` resolves `base_equipment_appraisal(tier, slot, None)` internally after validating the fresh-Forge tier/slot domain. Starter Leather, Netherite, and Graphite reject the fresh path; Netherite/Graphite remain same-ItemInstance promotions. Gold rejects armor slots because current-v1 has no Gold armor.

### 3. Creation Roll generation remains explicitly unresolved

**Implementation-time finding — `UNRESOLVED`**

The specification freezes that Fresh Forge creates a new ItemInstance at +0 with a new normal positive Creation Roll, but current source review does not freeze the distribution, discrete precision, or RNG-to-percentile mapping for that roll.

**Final decision**

The preview records `requires_new_positive_creation_roll = true` and never generates a numeric roll. A future owning Forge transaction must freeze or receive the authoritative roll-generation policy before it can create production equipment. No uniform distribution or fixed decimal precision is assumed here.

### 4. Ordinary Forge cancellation remains unspecified rather than guessed

**Check result — `CONFIRMED`**

The active specification says ordinary Forge may use recipe-specific cancellation policy, while the fresh-equipment table does not freeze a universal post-Confirm cancellation rule.

**Final decision**

Reuse `ForgePostConfirmCancellation::Unspecified`. This is not permission to cancel; it is an explicit blocker for the future owning job lifecycle until the recipe/service rule is frozen.

### 5. No dependency or schema churn is required for the pure preview

**Check result — `DISPROVED` for adding dependencies or migrations in this slice**

The fresh Forge table, exact `round1000` Money fee, material mapping, AEXP/time schedule, output +0 contract, and eligibility restrictions are implementable with existing Services types and checked integer arithmetic. No new external crate or persistence mutation is needed.

**Final decision**

Keep the slice pure and dependency-neutral. The missing committed `Cargo.lock` and ItemInstance appraisal-state persistence remain separate unresolved work rather than being mixed into this policy commit.

## +N outcome policy slice

Branch: `feat/upgrade-outcome-policy`

### 1. Hard Freeze overlap persistence was audited and deferred

**Initial next-step candidate**

After ordinary Forge policy, add authoritative Hard Freeze overlap tracking so Smelting terminal settlement no longer depends on a caller-supplied overlap duration.

**Implementation-time finding — `UNRESOLVED`**

The current `players` row owns only the present `ACTIVE` / `SOFT_FROZEN` / `HARD_FROZEN` / `DELETED` status plus account creation/deletion timestamps; neither timestamp records a freeze transition. Repository review found no authoritative status-transition history carrying the start/end timestamps needed to reconstruct overlap for an already-running service job. Adding a new history table or trigger now cannot truthfully infer when a pre-existing Hard Freeze began.

**Final decision**

Do not create fake freeze history or silently reinterpret unrelated account timestamps. Keep Smelting's existing caller-supplied authoritative overlap boundary and defer the stateful freeze-history owner until transition provenance can be introduced with explicit semantics. Advance the fully frozen +N outcome policy instead.

### 2. The +20 probability-table boundary is not a gameplay cap

**Implementation-time finding — `CONFIRMED`**

The active specification explicitly says conceptual +N progression is unlimited while the numeric success/downgrade table is frozen only through target +20. There is no authoritative continuation curve or row for +21 and above.

**Final decision**

`upgrade_base_outcome_policy` accepts target +1..+20 and returns exact reduced rational probabilities. Target +0 is invalid; +21 and above are superseded by the owner-approved continuation below (see 'Upgrade +N beyond +20 and Protection Orb').

### 3. Protection Orb ordering is frozen but its numeric effect is not

**Implementation-time finding — `UNRESOLVED`**

The specification freezes that Protection Orb resolves before Stabilize and that even the best Orb must leave nonzero downgrade risk. Current source review did not find a canonical prevention percentage/table for the Orb itself.

**Final decision**

Expose the ordering invariant in base outcome policy but do not accept or invent a canonical Orb probability. Stabilize remains a separate 7%-per-level prevention component, and the policy does not claim a final post-Orb downgrade chance until the missing Orb magnitude is authoritative.

### 4. Sparkling and Stabilize are exact independent policy components

**Implementation-time finding — `CONFIRMED`**

The active special-enchant table freezes Sparkling as +5% **relative** +N success per level, maximum +50% relative, and Stabilize as 7% downgrade-prevention per level, maximum 70%, losing one enchant level only when it actually prevents a downgrade.

**Final decision**

Represent both with exact rational arithmetic. Sparkling multiplies the frozen base success by its relative factor and saturates at 1/1 because probabilities cannot exceed 100%; it never adds percentage points. Stabilize exposes its prevention probability independently from Protection Orb. Supplying a level above X only demonstrates the frozen effect cap and does not authorize persistence of an enchant above its separate canonical level rules.

### 5. Outcome policy remains separate from attempt cost and live mutation

**Check result — `DISPROVED` for combining all +N work into this slice**

The outcome table and modifier probabilities are fully specified, but live attempts still depend on authoritative ItemInstance +N/enchant state, deterministic RNG ownership, material/Money/AEXP settlement, Protection Orb state, and the unresolved deterministic evaluation of `round10(20 × N^1.55)` for AEXP cost.

**Final decision**

Keep this slice pure and dependency/schema-neutral. No ItemInstance mutation, downgrade, Stabilize level decay, Protection Orb consumption, RNG draw, or command is activated. The missing attempt-cost and persistence semantics remain explicit blockers for the later owning transaction.

## Update rule for future slices

Append a new section when implementation materially diverges from its plan or when a challenged alternative is important enough to prevent the same question from being reopened later. Record the initial assumption, evidence classification, final decision, and why the alternative was accepted or rejected. Do not record speculative findings as confirmed defects.

## Mending policy slice

Branch: `feat/mending-policy`

### 1. Mosaic refund policy was deferred instead of guessing what the 10% cap means

**Initial next-step candidate**

After the Grinding modifier slice, implement the Mosaic repair-refund policy because the specification names a 1% refund chance per ordinary material unit and a 10% maximum.

**Implementation-time finding — `UNRESOLVED`**

The latest master freezes that Mosaic only refunds ordinary material units after successful settlement and never refunds Money, EXP, books, Orbs, Runes, equipment, or burned fuel. It also says `1% chance per ordinary material unit to be refunded, max 10%`. Unlike Grinding, Stabilize, and Sparkling, however, it does not say `per level`, and no deeper canonical formula was found that disambiguates whether the 10% maximum caps a level-scaled per-unit probability or caps the amount/rate refunded within one settlement.

Encoding `1% × level` would therefore create a gameplay rule from an implementation assumption.

**Final decision**

Do not implement Mosaic probability composition yet. Keep its already-frozen eligibility/timing constraints as specification evidence only and defer the numeric policy until the 10% cap semantics are authoritative.

### 2. Mending is a safer finite prerequisite than Mosaic

**Implementation-time finding — `CONFIRMED`**

Mending I has a complete finite cost/applicability contract for a pure preview:

- manual Pickaxe, Fishing Rod, Sword, and per-item Armor restoration costs 5 Activity EXP per durability;
- Pickaxe/Fishing Rod Automation restoration costs 8 Activity EXP per durability;
- Automation Mending resolves before AEXP enters the machine Experience Pool;
- `NUKE_BURNOUT` blocks Pickaxe restoration until the owning expedition is terminal.

**Final decision**

Implement a pure Mending cost preview using the existing shared `EquipmentSlot` vocabulary. Automation fails closed for Sword/Armor instead of borrowing the Pickaxe/Rod 8-AEXP rate. The preview records machine-pool ordering but deliberately does not choose the future transaction that owns earned/spendable AEXP flow.

The caller remains responsible for proving authoritative ItemInstance/enchant applicability, that Mending I is actually present, that the item is not an unbreakable Starter item, that positive missing durability exists for a live restoration, and that the Pickaxe burnout flag is derived from authoritative expedition state.

### 3. No dependency, schema, RNG, or new persistence abstraction is justified

**Check result — `DISPROVED` for infrastructure churn in this slice**

The Mending cost is exact integer multiplication over an existing `i64` durability domain. The current stable-only dependency/toolchain audit found no release-version upgrade needed by this feature, and the policy requires no RNG or new persistence representation.

**Final decision**

Keep the slice dependency-neutral and non-mutating. Use checked integer arithmetic and leave ItemInstance durability mutation, Activity EXP settlement, machine Experience Pool settlement, expedition burnout persistence, idempotency/outbox ownership, and command wiring to their future stateful owners. The separate missing committed `Cargo.lock` finding remains unresolved rather than being hand-authored here.

## Bait Rack catalog cap correction

Branch: `fix/bait-rack-shop-level-cap`

### 1. Generic Shop grouping cannot override a more-specific enchant ceiling

**Initial plan assumption**

Treat every enchant in the canonical `Shop I–V + Fishing/Chest` acquisition row as having the generic normal-Shop Level V ceiling.

**Implementation-time finding — `CONFIRMED`**

The generic acquisition table includes Bait Rack in the Shop I–V family, but the more-specific fishing/bait rule freezes **Bait Rack III**, says it is Shop/common, and explicitly limits normal-Shop levels to I–III. Under the specification priority rules, the specific Bait Rack exception overrides the generic acquisition-family ceiling.

The initial catalog therefore exposed a real incorrect `Some(5)` Shop ceiling for `CanonicalEnchant::BaitRack`.

**Final decision**

Keep `NORMAL_SHOP_MAX_BOOK_LEVEL = 5` for the generic family, add the explicit `BAIT_RACK_MAX_BOOK_LEVEL = 3`, and split `BaitRack` out of the generic match arm. Unit and public-API regressions assert that ordinary Shop families still use V while Bait Rack remains Shop-eligible only through III.

### 2. A global enchant-level framework is not justified by this bugfix

**Challenged alternative — `DISPROVED` for this slice**

Repository review found no separate authoritative max-level resolver. It would be tempting to turn this correction into a global `canonical_max_level` framework covering Shop, fishing, combining, special enchants, and Master progression.

That expansion would mix different domains prematurely: this catalog currently owns acquisition/Appraisal class and normal-Shop eligibility, while Master uses a distinct I→II tier state machine and direct fishing/combine level distributions remain separate responsibilities.

**Final decision**

Fix the proven Shop-ceiling bug at its owning boundary instead of broadening the public API. If future fishing/combine implementation needs a canonical all-source level ceiling, introduce it in a dedicated evidence-backed slice and prove every enchant family exhaustively.

### 3. No dependency, schema, or toolchain change is required

**Check result — `DISPROVED` for infrastructure churn in this correction**

The fix is a constant/mapping/test correction in the existing Services catalog. It adds no crate, migration, persistence, RNG, command, or state mutation. The current stable Rust 1.98 release baseline and existing direct dependency set remain sufficient, so no prerelease/beta/RC or unrelated dependency update is mixed into the bugfix.

## Bait Rack capacity policy slice

Branch: `feat/bait-rack-capacity-policy`

### 1. Gameplay max-level authority moved out of Shop metadata

**Initial implementation plan**

Reuse the newly corrected `BAIT_RACK_MAX_BOOK_LEVEL = 3` catalog constant as the level ceiling when implementing active bait-category capacity.

**Implementation-time finding — `CONFIRMED`**

The Level III limit is fundamentally part of Bait Rack's gameplay effect contract: three native active bait-category slots, +1 per Bait Rack level, and a maximum of six. The Shop catalog only owns acquisition metadata. Making gameplay capacity depend on a Shop-specific constant would invert that ownership and allow a future acquisition change to alter gameplay semantics accidentally.

**Final decision**

The Bait Rack effect module owns `BAIT_RACK_MAX_LEVEL = 3`. The catalog's `BAIT_RACK_MAX_BOOK_LEVEL` reuses that constant for the currently identical Shop ceiling. A public regression asserts the two remain equal under the current specification without making Shop metadata the gameplay source of truth.

### 2. Absence is distinct from malformed Level 0

**Initial implementation possibility**

Accept `u8` and interpret level 0 as a Rod without Bait Rack.

**Implementation-time finding — `CONFIRMED`**

The canonical enchant exists only at Levels I–III. Silently converting a persisted/passed `0` into absence could hide malformed authoritative enchant state.

**Final decision**

The pure capacity API uses `Option<u8>`: `None` means no Bait Rack, while `Some(1..=3)` means a present valid enchant. `Some(0)` and `Some(4+)` fail closed. Capacity is therefore unambiguous: `None→3`, `I→4`, `II→5`, `III→6`.

### 3. Fishing remains unactivated

**Check result — `DISPROVED` for widening this slice into live Fishing state**

The capacity rule is fully deterministic and requires no persistence, RNG, Money, AEXP, bait inventory, cast settlement, or command state. Repository search found no existing bait-slot abstraction that needs a migration or compatibility layer.

**Final decision**

Keep this as a pure Services policy only. It records that Bait Rack is Rod-only and occupies one normal Rod enchant slot when present, but leaves authoritative ItemInstance enchant resolution, bait-category selection/consumption, Fishing runtime, and command wiring to the later Fishing owner. Phase 7 therefore remains Pending.

### 4. Stable toolchain/dependency baseline remains sufficient

**Check result — `DISPROVED` for dependency churn in this slice**

Rust 1.98.0 remains the current stable release as of this implementation pass. The slice changes no Cargo manifest and needs no external arithmetic/data crate; all capacity math is bounded integer arithmetic over the canonical I–III domain.

**Final decision**

Keep the existing stable Rust 1.98 baseline and direct dependency pins. Do not mix unrelated crate upgrades or prerelease/beta/RC versions into the Bait Rack policy commit.

## Fishing area first-unlock policy slice

Branch: `feat/fishing-area-unlock-policy`

### 1. The full §77.12 capability kernel was narrowed instead of inventing fractional-power semantics

**Initial next-step plan**

Implement §77.12 as one Fishing prerequisite slice: area progression, fish tension, effective Rod line strength, line-break probability, and over-cap catch probability.

**Implementation-time finding — `UNRESOLVED`**

Area progression is fully discrete and frozen, but the canonical line-break formula contains `(R - 1)^1.30`. Graphite's computational contract requires deterministic replayable integer/fixed-point probability accounting, and repository/spec review found no authoritative deterministic fractional-power evaluation algorithm or precision for this exponent. Implementing it with `f64::powf`, an arbitrary lookup table, or a hand-chosen fixed-point approximation would create canonical RNG semantics that the specification does not define.

**Final decision**

Do not implement the line-break numeric kernel yet. Implement only the fully frozen first-unlock/access-progression policy and keep the fractional-power evaluator as an explicit blocker for the later capability slice. This mirrors the existing fail-closed treatment of the unresolved `N^1.55` +N AEXP formula rather than weakening deterministic replay requirements.

### 2. Reuse `EquipmentTier`, but never use enum ordering for Rod progression

**Initial implementation possibility**

Create a new Fishing-specific tier enum and compare tiers by ordinal/rank to decide whether a Rod satisfies an area gate.

**Implementation-time finding — `CONFIRMED`**

`EquipmentTier` already owns the canonical Wood/Stone/Copper/Gold/Iron/Diamond/Obsidian/Netherite/Graphite vocabulary. Duplicating those names would create another mapping to maintain. At the same time, ordinal comparison is unsafe: Gold is a side-grade that explicitly satisfies Deep Sea, while Iron does not; Gold also never satisfies Abyss.

**Final decision**

Reuse `EquipmentTier` behind a Fishing-specific `FishingRodForUnlock` wrapper that separately represents the Starter Basic Rod. Reject `StarterLeather` as a non-Rod tier and encode the tiny Rod×area eligibility matrix explicitly. This keeps the shared tier vocabulary while preserving Gold's special behavior without relying on enum discriminants or a fake total progression order.

### 3. First-unlock eligibility is not live cast authorization

**Implementation-time finding — `CONFIRMED`**

The specification says area unlocks are permanent once first satisfied and Rebirth never re-locks them. The Rod column is explicitly the minimum tier **for first unlock**. Separately, the Starter Basic Rod is Pool-only. Treating the first-unlock table as a per-cast tier gate would silently turn a progression condition into a permanent equipment restriction that is not stated.

**Final decision**

Name the API and result types `FirstUnlock` and document that the future stateful Fishing owner must load persisted area access first. The pure preview decides only whether a new permanent unlock may be granted. Starter Basic Pool-only remains explicit, while any broader post-unlock cast authorization/capability rules stay with the future Fishing runtime.

### 4. Fishing area access does not create depletion state

**Check result — `DISPROVED` for reusing Mining depletion infrastructure**

The latest master explicitly says fishing areas remain renewable forever and do not have a Fishing equivalent of SeamCapacity, geological pressure, depleted probability mass, or 12-hour recovery.

**Final decision**

The policy exposes the renewable/no-depletion invariant and creates no database row, pressure state, recovery timer, or shared Manual↔Auto resource pool. Area progression is access state only.

### 5. Stable toolchain/dependency baseline remains sufficient

**Check result — `DISPROVED` for dependency churn in this slice**

Immediately before branching, verified `main` remained `2ee11cc245d820201b872fd40bbd06ff7347d193` with exact push CI #200 green. Rust 1.98.0 remains the release-stable toolchain baseline, and this discrete policy requires no new crate, migration, RNG, database, or numeric library.

**Final decision**

Keep the slice dependency/schema-neutral. Do not mix unrelated crate updates or prerelease/beta/RC versions into the area-policy commit.

## Fishing species catalog policy slice

Branch: `feat/fishing-species-catalog-policy`

### 1. Full FishInstance math was narrowed instead of inventing deterministic transcendental semantics

**Initial next-step plan**

Use the newly frozen species/area table as the direct prerequisite for a complete FishInstance kernel covering weight sampling, NPC Money valuation, and derived length.

**Implementation-time finding — `UNRESOLVED`**

The authoritative Fishing rules freeze a truncated log-normal weight distribution, the valuation term `(Weight / Wref)^0.85`, and a cube-root term in the length formula. Graphite requires deterministic replayable arithmetic, but repository/spec review found no canonical fixed-point precision, approximation algorithm, lookup table, or cross-platform evaluation contract for those transcendental/fractional operations.

Using native floating point, `powf`, an arbitrary approximation table, or a dependency-selected implementation would make canonical RNG/economy results depend on an implementation choice not frozen by the specification.

**Final decision**

Do not activate weight sampling, Money valuation, or derived length yet. Freeze only the fully discrete species/area catalog and exact ReferenceLength prerequisite. Keep the sampler and fractional/transcendental evaluators as explicit blockers for the later FishInstance/runtime slice.

### 2. Exact decimal catalog values are represented in integral physical units

**Implementation-time finding — `CONFIRMED`**

The species table and ReferenceLength table contain finite decimal kilogram/metre values that convert exactly to whole grams and millimetres for all current canonical rows. No gameplay precision is lost by storing the pure policy values in those units.

**Final decision**

Expose reference weight as integer grams and ReferenceLength as integer millimetres. Keep Base NPC value as integer Money. This avoids introducing floating-point persistence/arithmetic semantics while leaving the future FishInstance storage representation open.

### 3. Current area-pool sums are an integrity fact, not a public percentage contract

**Initial implementation possibility**

Expose a public constant declaring every canonical area pool to total `100`, since all current rows happen to sum to that value.

**Implementation-time finding — `CONFIRMED`**

The specification defines the entries as relative species weights. Later modifiers such as Rare Bait or Luck alter eligible relative weights before normalization. A public `100` total would therefore invite callers to treat the raw field as a frozen percentage representation that the specification does not promise.

**Final decision**

Do not expose a public total-weight constant. Preserve the raw relative weights and keep the current sum-of-100 assertion as test-only catalog integrity evidence.

### 4. Species rarity must not be multiplied into NPC value a second time

**Implementation-time finding — `CONFIRMED`**

The latest authoritative Fishing correction states that the species Base NPC Money value already prices rarity into the species economy value. Applying another rarity multiplier during valuation would double-count rarity and distort the economy.

**Final decision**

Keep rarity as species metadata for selection/display/policy purposes, but expose Base NPC Money value independently and document that future valuation must not apply rarity again. The unresolved weight exponent remains the only size-based valuation factor from this slice's boundary.

### 5. Stable toolchain/dependency baseline remains sufficient

**Check result — `DISPROVED` for dependency churn in this slice**

Rust 1.98.0 remains the current stable toolchain baseline and the finite catalog needs no external numeric or data dependency. Adding a transcendental/fixed-point crate merely to bypass the unresolved arithmetic contract would move an unfrozen gameplay choice into dependency behavior rather than solve the specification gap.

**Final decision**

Keep the slice dependency/schema-neutral. Do not add a numeric crate, migration, FishInstance persistence, command, or runtime state until the owning semantics are authoritative.

## Fishing capability primitives slice

Branch: `feat/fishing-capability-final-policy`

### 1. Tier alone cannot prove an ordinary Fishing Rod

**Initial implementation plan**

Resolve ordinary Rod base line strength and durability from `EquipmentTier` alone, while documenting that Starter Basic Rod is separate.

**Implementation-time finding — `CONFIRMED`**

The active specification says Starter Basic Rod is a separate system-bound, unbreakable definition and must not use the ordinary Wood durability row. Repository evidence also shows the current Starter Basic ItemDefinition carries Wood-like metadata (`"tier":"WOOD"`, `"line_strength":6`, `"ordinary_durability":600`) together with `starter_unbreakable=true`.

Therefore a tier-only `Wood` input cannot prove that the caller resolved an ordinary Wood Rod rather than the Starter Basic definition.

**Final decision**

`ordinary_fishing_rod_base_stats` requires an explicit already-resolved `is_ordinary_rod` classification in addition to `EquipmentTier` and fails closed when that classification is false.

A future stateful Fishing owner must derive and revalidate this classification from authoritative versioned ItemDefinition/ItemInstance state before calling the pure policy. The pure Services slice does not invent a new persistence discriminator merely to satisfy this boundary.

This mirrors the existing SoulBind policy rule that tier alone is insufficient when ordinary/special classification matters.

### 2. Full line-break arithmetic remains unresolved

**Check result — `UNRESOLVED`**

The exact discrete prerequisites — Rod base stats, rarity tension multipliers, and exact FishTension — are implementable with checked integer/rational arithmetic. The later line-break probability still requires `(R - 1)^1.30`, for which the repository/specification does not freeze a deterministic fixed-point precision or approximation algorithm.

**Final decision**

Keep this slice limited to exact prerequisites. Do not use native floating point, `powf`, or an arbitrary numerical dependency/lookup table to activate line-break RNG.

### 3. Stable toolchain/dependency baseline remains sufficient

**Check result — `DISPROVED` for dependency churn in this slice**

The policy uses existing `serde`/`thiserror` plus standard-library checked integer arithmetic. No new crate, migration, persistence layer, runtime, or command is required.

**Final decision**

Keep Rust 1.98.0 and the current direct dependency set. Do not mix localization/emoji infrastructure or unrelated dependency changes into this Fishing policy slice.

## Manual Fishing base AEXP policy slice

Branch: `feat/manual-fishing-aexp-base-policy`

### 1. The Fishing reward table is base AEXP, not a final progression mutation amount

**Initial implementation plan**

Expose the frozen Manual Fishing AEXP table directly as the amount to grant for Junk, Treasure, or landed fish.

**Implementation-time finding — `CONFIRMED`**

The active specification has a Rebirth Activity EXP gain bonus and a global AEXP gain-modifier cap of 1.75×. The progression mutation kernel also explicitly requires callers to provide the final integer AEXP amount after source-specific modifiers and caps; its integration regression records `modifiers_already_applied = true` in provenance. Treating the Fishing table as a final mutation amount would therefore make a future Fishing adapter capable of silently bypassing the modifier layer.

**Final decision**

Name the public Fishing functions and constants as **base AEXP**. The Services policy owns only the source table and source-local Multi Treasure cap. A future stateful Fishing settlement owner must apply the authoritative AEXP gain modifier stack after this base policy and only then pass the final positive integer grant to `apply_activity_xp_mutation`. This slice does not duplicate Rebirth/global modifier composition inside Fishing.

### 2. Heterogeneous Multi Catch AEXP cap basis remains undefined

**Initial implementation possibility**

Aggregate all landed fish AEXP and cap the result at `3 × single-cast fish AEXP` in the same helper.

**Implementation-time finding — `UNRESOLVED`**

The active specification says Multi Catch grants each successfully landed fish's rarity AEXP but caps the cast at `3× the single-cast fish AEXP`. It does not define which fish supplies that cap basis when one cast lands fish with different rarities. Using the first fish, lowest rarity, highest rarity, average rarity, or another basis would each produce different canonical progression output.

**Final decision**

Do not expose an aggregate Multi Catch AEXP function yet. Freeze only the per-fish rarity base table. The future aggregate resolver must remain blocked until the cap basis for heterogeneous landed fish is authoritative.

### 3. Multi Treasure has a finite landed-count domain and a separate base-AEXP cap

**Implementation-time finding — `CONFIRMED`**

The canonical Multi Treasure contract produces single, double, or triple Treasure; no four-or-more Treasure result is defined. Separately, Treasure pays 5 base AEXP and total Treasure AEXP is capped at 10 per cast.

**Final decision**

`manual_fishing_base_treasure_cast_aexp` accepts only authoritative landed Treasure counts `1..=3`, computes `5 × count`, and caps the source-local base result at 10. Count 0 or 4+ fails closed rather than being hidden by the cap. The helper does not own Multi Treasure RNG or infer enchant-level proc distributions.

### 4. Failed fish outcomes skip the progression mutation instead of emitting a zero grant

**Implementation-time finding — `CONFIRMED`**

Fish escape and line-break outcomes grant zero Fishing AEXP. The shared progression mutation kernel intentionally rejects non-positive mutation amounts.

**Final decision**

The base outcome policy returns `None` for `FishEscaped` and `LineBreak`. The future owning Fishing transaction must omit the Activity EXP grant sub-mutation for those outcomes rather than manufacture a zero-value progression event.

### 5. No dependency, schema, RNG, or runtime activation is justified

**Check result — `DISPROVED` for infrastructure churn in this slice**

The source table and Multi Treasure cap use bounded integer arithmetic and existing `FishingRarity`, `serde`, and `thiserror` types. Repository-wide integration review found no existing Manual Fishing AEXP source owner to migrate and no live Fishing command/runtime that needs compatibility wiring.

**Final decision**

Keep the slice dependency/schema-neutral and non-mutating. Do not add migrations, RNG draws, ItemInstance settlement, Modifier Registry implementation, progression writes, or `/fish` command wiring. Phase 7 remains unactivated until the owning Fishing lifecycle is implemented.

## Base Fishing droptable policy slice

Branch: `feat/fishing-base-droptable-policy`

### 1. Baseline catch percentages are represented as relative weights before normalization

**Initial implementation possibility**

Expose the zero-temporary-modifier 88.00% Fish / 8.50% Junk / 3.50% Treasure rows as immutable final probability values.

**Implementation-time finding — `CONFIRMED`**

The active Fishing rules state that Gold Rod, Treasure Bait, Treasure enchant, and other eligible Fishing modifiers alter branch weights relatively before shared normalization/caps. Treating the baseline rows as permanently final probabilities would invite callers to apply relative modifiers to already-final values or bypass the future shared composer.

**Final decision**

Represent the exact baseline with reduced common-scale relative weights `176 / 17 / 7`. At zero modifiers these normalize exactly to 88.00% / 8.50% / 3.50%, while preserving the correct pre-normalization ownership boundary. This slice does not compose temporary modifiers, apply shared caps, or perform RNG.

### 2. “A valid cast still always catches something” is an initial branch invariant, not a final-settlement guarantee

**Implementation-time finding — `CONFIRMED`**

The droptable has no empty initial branch, but the later Fishing capability rules can still make a Fish candidate escape or be lost to a line break.

**Final decision**

Keep the base branch enum exhaustive over Fish, Junk, and Treasure and do not add a no-result branch. Do not expose a misleading `always_settles_item` or equivalent guarantee: successful initial selection and final settlement remain separate stages.

### 3. Treasure-branch modifiers do not leak into the internal Treasure result table

**Implementation-time finding — `CONFIRMED`**

The specification explicitly says Treasure X modifies the Treasure branch relatively and does not multiply an Enchant Book's internal rarity. Multi Treasure repeats Treasure-result quantity only after a Treasure proc and result selection.

**Final decision**

Freeze the internal Treasure result table separately as reduced relative weights `19 / 13 / 5 / 4 / 5 / 4`, reproducing 38% / 26% / 10% / 8% / 10% / 8% exactly. Gold/Treasure Bait/Treasure-enchant branch modifiers are not applied again inside this table. The direct Enchant Book pool and Multi Treasure quantity RNG remain later slices.

### 4. No dependency, schema, RNG, or runtime activation is justified

**Check result — `DISPROVED` for infrastructure churn in this slice**

Both tables are finite exact integer policy data and repository review found no existing base catch/treasure droptable owner to migrate. No external numeric/data crate, schema state, RNG draw, settlement path, or command wiring is needed.

**Final decision**

Keep the slice pure, dependency/schema-neutral, and non-mutating. Phase 7 remains unactivated until the owning Fishing lifecycle and deterministic RNG composition are implemented.

## Base Fishing droptable latest-spec correction

Branch: `fix/fishing-treasure-table-latest-spec`

### 1. Newer authoritative master supersedes the initially implemented Treasure-result weights

**Implementation-time finding — `CONFIRMED`**

A post-merge source-authority audit found that the newer current Master Specification dated 2026-08-28 explicitly replaces the older within-Treasure row used by the first droptable slice. The active table is 40% Material bundle / 30% Crate-or-Chest / 8% Enchant Book / 8% Orb-or-Catalyst / 10% Rare bait-or-utility / 4% Relic-or-collectible. The catch-branch baseline 88.00% / 8.50% / 3.50% is unchanged.

Under `AGENTS.md` source precedence, the newer normative Master Specification overrides the older implementation-time decision.

**Final decision**

Keep catch-branch weights `176 / 17 / 7`. Replace within-Treasure reduced weights `19 / 13 / 5 / 4 / 5 / 4` with `20 / 15 / 4 / 4 / 5 / 2`, reproducing 40% / 30% / 8% / 8% / 10% / 4% exactly. At the unchanged 3.50% Treasure baseline, nested overall chances become 1.400% / 1.050% / 0.280% / 0.280% / 0.350% / 0.140%.

The direct-fishing Enchant Book pool remains a separate next slice and must use the same newer master (`58 / 24 / 12 / 4 / 2`, mythic `45 / 30 / 25`) rather than the superseded older table.

### 2. The correction does not activate Fishing runtime

**Check result — `DISPROVED` for wider infrastructure changes**

This correction changes only finite policy data, regressions, and source-authority documentation. It adds no RNG, migration, persistence, dependency, command, or live settlement. Phase 7 remains Pending.

## Direct-fishing Enchant Book pool policy slice

Branch: `feat/fishing-book-pool-policy`

### 1. Pool selection is frozen, but common/mid/rare member selection is not

**Implementation-time finding — `UNRESOLVED`**

The current 2026-08-28 Master Specification freezes direct Book-pool weights `58 / 24 / 12 / 4 / 2` and lists the members of Shop/common, Mid loot and Rare. It does not assign relative weights among individual enchants within those three pools. Assuming equal member probability would create a balance rule absent from the specification.

**Final decision**

Expose exact pool weights and derive pool membership from the existing canonical acquisition catalog. Do not expose a Shop/common, Mid loot, or Rare per-enchant weight/selector. The only exact member split implemented is Mythic, whose Nuke / Annihilation / Phoenix weights are explicitly `45 / 30 / 25`.

### 2. Raw pool-level profiles are not finished-book level validators

**Implementation-time finding — `UNRESOLVED`**

The master freezes raw pool-level profiles but also contains narrower enchant-specific contracts. Bait Rack is explicitly Level I–III while the Shop/common raw profile includes IV–VI; Carving is explicitly `Carving I` while the Mid loot raw profile starts at II and extends through VII. The master does not define whether a narrower member is excluded before the level roll, clamped, filtered and renormalized, rerolled, or handled another way.

**Final decision**

Expose the exact level tables as `DirectFishingBookLevelProfile` raw policy only, with fail-closed support bounds. Do not provide an enchant→finished-level resolver or invent renormalization. Mending and Phoenix remain explicit one-level profiles, while Nuke/Annihilation share their explicitly frozen profile.

### 3. Existing acquisition catalog remains the membership source of truth

**Check result — `CONFIRMED`**

`CanonicalEnchant` and `enchant_catalog_policy` already classify normal-Shop/Fishing, mid/high, rare, Fishing-only, Mythic, combine-only and Master-progression acquisition. Copying the long member lists into Fishing would create a second source of truth.

**Final decision**

`direct_fishing_book_pool_membership` maps the existing acquisition source into the five Fishing pools and explicitly excludes Shadow Walker and Master progression. Mending is handled explicitly as the current sole Fishing-only identity so a future new Fishing-only enchant cannot silently inherit Mending semantics.

### 4. Multi Treasure quantity and live RNG remain outside this slice

**Implementation-time finding — `UNRESOLVED`**

The master freezes that Multi Treasure repeats treasure-result quantity after selection, but current source review does not freeze whether repeated Enchant Books independently reroll pool/member/level or duplicate one selected book result.

**Final decision**

Do not resolve repeated Book quantity, RNG draws, ItemDefinitions, inventory settlement or `/fish` runtime here. Phase 7 remains Pending.

## Multi Treasure Level X count policy slice

Branch: `feat/multi-treasure-level-x-policy`

### 1. Only the Level X count distribution is numerically frozen

**Implementation-time finding — `UNRESOLVED` for Levels I–IX**

The current 2026-08-28 Master Specification states only the Level X result: 6% double Treasure and 1.5% triple Treasure, with expected Treasure count approximately 1.09× after a Treasure proc. It provides no table, interpolation rule, linearity rule, or other numeric mapping for Multi Treasure Levels I–IX.

**Final decision**

Expose a deliberately Level-X-only policy. The complete Level X distribution is exactly 92.5% single / 6% double / 1.5% triple, represented as integer basis points `9,250 / 600 / 150`. Do not accept an enchant-level argument and do not extrapolate Level X probabilities to lower levels. Levels I–IX remain blocked until an authoritative progression rule exists.

### 2. Multi Treasure owns the canonical maximum Treasure count

**Implementation-time finding — `CONFIRMED`**

The existing Manual Fishing AEXP policy independently encoded a maximum landed Treasure count of three only to validate its 10-AEXP-per-cast cap. Once a canonical Multi Treasure count policy exists, retaining a separate AEXP-owned `3` would create two sources of truth for the same gameplay boundary.

**Final decision**

Move the shared maximum to `MULTI_TREASURE_MAX_ITEMS = 3` in the Multi Treasure domain and make Manual Fishing AEXP reuse it. AEXP continues to own only reward math: 5 base AEXP per landed Treasure with a 10-base-AEXP cap.

### 3. Exact count probability does not activate RNG or repeated-result semantics

**Implementation-time finding — `UNRESOLVED`**

`graphite-core::DomainRng` already owns deterministic weighted sampling, but the Fishing lifecycle and RNG domain assignment are not implemented. The specification also still does not freeze whether a double/triple stateful result such as an Enchant Book independently rerolls pool/member/level for each item or duplicates the already-selected result.

**Final decision**

Keep the Level X policy as exact pure data only. Do not draw RNG, choose a domain string, mint items, duplicate/reroll Enchant Books, settle inventory, or register `/fish`. Multi Catch remains independent and is not multiplied by Multi Treasure.

### 4. No dependency, schema, persistence, or runtime change is justified

**Check result — `DISPROVED` for infrastructure churn in this slice**

The complete frozen Level X distribution fits exact bounded integer basis-point arithmetic and the existing Services layer. Repository-wide review found no current stateful Fishing owner or migration to update, and the executable still does not depend on `graphite-services`.

**Final decision**

Keep the slice dependency/schema-neutral and non-mutating. Phase 7 remains Pending; exact-head CI must verify rustfmt, Clippy, full workspace tests, and PostgreSQL integration before merge.

## Multicatch Level X count policy slice

Branch: `feat/multicatch-level-x-policy`

### 1. Only the Level X count distribution is numerically frozen

**Implementation-time finding — `UNRESOLVED` for Levels I–IX**

The current 2026-08-28 Master Specification gives only the Level X Multicatch result: 10% double, 3% triple, 1% quadruple, and 0.25% quintuple fish, with expected fish count approximately 1.20×. It does not define a table, interpolation rule, or progression formula for Levels I–IX.

**Final decision**

Expose a deliberately Level-X-only count policy. The complementary single-fish probability is exactly 85.75%, so the complete distribution is `8,575 / 1,000 / 300 / 100 / 25` basis points for single through quintuple. The weighted expected count is exactly 1.20 fish. The API accepts no enchant-level argument and does not infer lower-level scaling.

### 2. The five-fish ceiling is a global Fishing invariant, not Bait-owned state

**Implementation-time finding — `CONFIRMED`**

Before this slice, `MAX_FISH_PER_CAST = 5` lived in `fishing_bait.rs` even though the capability kernel already imported it to validate CatchLoad. Multicatch introduces another independent consumer, and the master explicitly describes five as the shared cap after School Bait and Multicatch composition. Leaving the source under Bait would make a global Fishing invariant appear owned by one modifier subsystem.

**Final decision**

Move the authoritative constant to the neutral `fishing_limits` module and preserve the existing root public API name `graphite_services::MAX_FISH_PER_CAST`. `fishing_bait` keeps only a crate-internal re-export as compatibility plumbing for existing internal imports; there is no second numeric definition. School Bait, Multicatch, and capability therefore share one source of truth.

### 3. Count policy does not define additional FishInstance identity or AEXP aggregation

**Implementation-time finding — `UNRESOLVED`**

The master says Multicatch changes fish count only and requires CatchLoad to sum FishTension across all candidate fish, but it does not specify whether extra fish independently sample species, weight, variant, and biological noise or duplicate the initial fish. Separately, the existing Manual Fishing AEXP policy already records an unresolved cap-basis question for heterogeneous Multi Catch fish rarities.

**Final decision**

Keep this slice count-only. Do not generate FishInstances, choose species/weight/variant, resolve heterogeneous Multi Catch AEXP, or invent a reroll/clone rule. The existing capability kernel remains ready to sum up to five already-resolved fish tensions once a future lifecycle owner has authoritative candidate fish.

### 4. School Bait and Multi Treasure remain independent composition stages

**Check result — `CONFIRMED`**

School Bait may add exactly one same-area fish after a Fish result, non-recursively, and is independent from Multicatch while still sharing the five-fish ceiling. Multi Treasure belongs to the Treasure branch and never multiplies Multicatch.

**Final decision**

The Level X Multicatch policy exposes count probabilities only. It does not compose School Bait, does not consume extra bait, and does not touch Multi Treasure quantity. A future Fishing lifecycle must compose independent quantity stages under the shared global cap without changing the one-normal-Rod-durability-event-per-cast rule.

### 5. No dependency, schema, persistence, RNG, or runtime activation is justified

**Check result — `DISPROVED` for infrastructure churn in this slice**

The complete Level X distribution and global count invariant are exact bounded integer data. Repository-wide review found no stateful Fishing owner or migration to update, and the executable still does not depend on `graphite-services`.

**Final decision**

Keep the slice dependency/schema-neutral and non-mutating. Do not add RNG draws/domain strings, FishInstance minting, inventory settlement, progression writes, or `/fish` command wiring. Phase 7 remains Pending.

## Shared action-speed cap primitives slice

Branch: `feat/shared-action-speed-policy`

### 1. Sharing one capped speed bucket does not freeze the within-bucket combination rule

**Implementation-time finding — `UNRESOLVED`**

The current 2026-08-28 Master Specification says action-speed modifiers share the same capped bucket instead of multiplying separately. Gold Rod, Gold Pickaxe, Lure, Efficiency, Day/Night Walker, Event and Partner sources can all contribute speed-rating inputs. The Modifier Registry contract also requires every modifier to carry an explicit `Combination Rule`, but the current source does not freeze the rule that combines those source values into one uncapped bucket total.

**Final decision**

Do not assume additive stacking. The neutral Services policy accepts an already-authoritatively-composed non-negative bucket total and only applies the frozen shared cap. Source-local policies continue to expose their own speed-rating inputs. A future Modifier Registry owner must resolve and version the combination rule before live Mine/Fish timing composition is activated.

### 2. The shared bonus cap is frozen, but rating-to-cooldown conversion is not

**Implementation-time finding — `UNRESOLVED`**

The active master freezes a 10.0-second base repeatable manual reward-action cooldown, a 7.5-second minimum Mine/Fish cooldown after speed modifiers, and a maximum shared action-speed bonus of +33.33%. Repository/spec review found no canonical formula mapping an already-resolved action-speed rating to final cooldown duration.

**Final decision**

Represent the shared cap exactly as 3,333 basis points and expose the 10,000 ms base plus 7,500 ms Mine/Fish minimum as independent timing invariants. Do not infer `base / (1 + rating)`, direct percentage subtraction, or another rating-to-duration transform. A future runtime may convert the capped rating only after that formula becomes authoritative.

### 3. The cap owner is cross-domain and does not activate gameplay runtime

**Implementation-time finding — `CONFIRMED`**

The master treats action speed as a shared modifier concern across Mining and Fishing. Existing Gold Rod and Lure policies correctly expose source-local inputs, while repository-wide search found no canonical shared cap owner.

**Final decision**

Place the cap primitive in neutral Services `action_speed` policy rather than duplicating it under Gold Rod, Lure, Fishing, or future Mining modules. Keep the slice dependency/schema-neutral and non-mutating: no cooldown persistence, clock selection, RNG, command wiring, `/fish`, or `/mine` activation is introduced. Phase 7 and Phase 8 remain Pending.

## Equipment structural state persistence slice

Branch: `feat/equipment-structural-state`

### 1. Exact structural persistence no longer requires freezing Creation Roll generation

**Earlier plan state**

Structural persistence was deferred because ordinary/special classification was not authoritative and the Fresh Forge Creation Roll distribution/quantization was still unresolved.

**Implementation-time finding — `CONFIRMED`**

The classification blocker has since been removed: immutable ItemDefinition versions now carry explicit ordinary-equipment classification and the item domain can resolve it from the exact version pinned by an ItemInstance. Separately, the pure appraisal API already defines `CreationRoll` as an exact validated `u64/u64` rational in `[0,1]`. Persisting an already-resolved rational value therefore does not require choosing how a future Forge owner samples that value.

**Final decision**

Persist the exact rational numerator/denominator and +N structural state without implementing Creation Roll generation. PostgreSQL unbounded `NUMERIC` plus explicit integer and `u64` range checks preserves the current pure-policy input domain without selecting a fixed decimal scale, quantization, probability distribution, or RNG mapping. Fresh Forge generation remains `UNRESOLVED` and no live writer is activated by this slice.

### 2. Structural state is a dedicated one-to-one row rather than generic ItemInstance JSON

**Challenged alternative — `CONFIRMED` for a dedicated row**

`item_instances.state JSONB` remains a generic read-model/state payload, while Creation Roll and +N are authoritative structural appraisal inputs. Storing the same values there would create weakly typed mutation semantics and make a future typed bridge compete with generic JSON as a second source of truth. Adding structural columns directly to `item_instances` would also couple mutable +N churn to the existing identity/location row.

**Final decision**

Use `item_instance_equipment_structural_state` as an optional one-to-one row keyed by the ItemInstance. Existing/starter ItemInstances need no backfill because no live structural writer or appraisal resolver currently requires those rows. Structural rows are constrained to equipment definition categories but are not restricted to ordinary equipment, preserving the definition-override path for special equipment.

### 3. Authoritative Creation Roll storage must use the same normalized representation as the pure type

**Full-review finding — `CONFIRMED`**

`CreationRoll::new` reduces equivalent fractions by GCD, so `1/2` is the canonical public representation of the same value as `2/4`. Allowing both encodings in authoritative persistence would create duplicate canonical representations even though they appraise identically.

**Final decision**

Require `gcd(creation_roll_numerator, creation_roll_denominator) = 1` at the database layer. PostgreSQL 18 supports `gcd` for `NUMERIC`, so this constraint does not introduce a new gameplay precision or dependency. PostgreSQL 18.6 regression coverage proves that a reduced value is accepted and `2/4` is rejected.

### 4. Fixed-scale NUMERIC was rejected because coercion could choose precision implicitly

**Implementation-time finding — `CONFIRMED`**

A fixed-scale declaration such as `NUMERIC(20,0)` can coerce an incoming fractional value to the declared scale before later constraints inspect the stored value. That would let the persistence type silently choose a rounding/quantization behavior that the specification has not frozen.

**Final decision**

Use unbounded PostgreSQL `NUMERIC` and require each persisted numerator, denominator, and +N value to equal its own `trunc(...)`, then apply explicit `u64` bounds. Fractional input fails closed rather than being rounded into an authoritative integer.

### 5. Creation Roll immutability must also block delete/reinsert replacement

**Implementation-time finding — `CONFIRMED`**

An UPDATE-only immutability trigger is bypassable by deleting the one-to-one structural row and inserting a replacement with a different Creation Roll while leaving the ItemInstance itself alive.

**Final decision**

Reject direct structural-row deletion while the parent ItemInstance still exists. Keep `ON DELETE CASCADE` on the parent relationship so a real ItemInstance deletion still removes its structural row. PostgreSQL regression coverage proves both the bypass rejection and the parent-delete cascade path.

### 6. Full `u64` storage is not a promise that every extreme value can be appraised

**Implementation-time finding — `CONFIRMED`**

The pure structural policy accepts `u64` inputs but performs checked `u128` intermediate arithmetic and deliberately fails closed when an extreme representation exceeds those supported bounds. Shrinking persistence merely to match current arithmetic headroom would turn an implementation limit into an invented gameplay cap.

**Final decision**

Preserve the complete current `u64` persistence domain for Creation Roll components and +N. Future appraisal resolution must continue to propagate checked overflow failures. Do not infer a finite +N cap or Creation Roll precision limit from the current `u128` implementation bound.

## Equipment structural state items intentionally still unresolved

This slice does not invent or activate:

- Creation Roll distribution, quantization, or RNG-to-percentile mapping;
- Forge/+N structural-state creation or mutation transactions;
- an owner-scoped transaction-composable structural-state snapshot/resolver;
- ItemInstance → `RecraftAppraisal` / `EnhancedCanonicalAppraisal` resolution;
- enchant-definition → appraisal-class mapping;
- live Repair/Forge/+N/SoulBind integration;
- a repository `Cargo.lock`.

## Ordinary equipment Recraft resolver slice

Branch: `feat/ordinary-equipment-recraft-resolver`

### 1. Full Enhanced resolution was narrowed to the authoritative ordinary structural boundary

**Initial next-step plan**

After structural-state persistence and its owner-scoped resolver, build one authoritative ItemInstance→canonical-appraisal resolver for downstream Repair, Forge, +N, Slot Orb, and SoulBind owners.

**Implementation-time finding — `CONFIRMED` for Recraft / `UNRESOLVED` for Enhanced**

The repository now has authoritative immutable ordinary/special classification, exact pinned ItemDefinition versions, and typed locked Creation Roll/+N state. Those inputs are sufficient to derive the ordinary structural `RecraftAppraisal`. However, repository/schema review still found no authoritative embedded-enchant instance/slot persistence and no concrete persisted enchant-definition→appraisal-class bridge. Treating the missing contribution as zero would turn absence of persistence into a gameplay claim.

**Final decision**

Expose only an owner-scoped transaction-composable ordinary ItemInstance→`RecraftAppraisal` resolver. Do not return or cache `EnhancedCanonicalAppraisal` until the embedded-enchant state/bridge is authoritative. The pure Enhanced composer remains available for already-resolved inputs, but this stateful bridge does not synthesize an enchant value.

### 2. Services composes appraisal policy; Items remains the authoritative storage/lock owner

**Implementation-time finding — `CONFIRMED`**

`graphite-items` already owns owner-scoped ItemInstance and structural-row locking, while `graphite-services` owns base/Creation Roll/+N appraisal policy. Making Items depend on Services would invert that layering and risk a dependency cycle as service lifecycles grow.

**Final decision**

Add a one-way `graphite-services → graphite-items` path dependency. Services calls the item-domain lock resolver, then reads only the exact immutable ItemDefinition version pinned by the locked ItemInstance. The mutable lock order remains caller operation/player locks → ItemInstance → structural row; the subsequent immutable definition read adds no competing mutable lock owner.

### 3. Current-v1 Gold armor must fail closed even though generic appraisal math is defined

**Full-review finding — `CONFIRMED`**

The shared TierAnchor×SlotFactor table can mathematically price Gold armor slots, but the active current-v1 ordinary Forge contract explicitly allows Gold only for Pickaxe, Sword, and Fishing Rod. Accepting a malformed persisted ordinary `GOLD + ARMOR` definition would therefore legitimize an unavailable current-v1 equipment shape merely because the generic math can evaluate it.

**Final decision**

The ordinary resolver explicitly rejects Gold armor before appraisal. A regression keeps Gold tools valid while proving Helmet/Chestplate/Leggings/Boots fail closed.

### 4. An ordinary `base_appraisal` parser was rejected after source-authority review

**Static-review suspicion — `DISPROVED`**

A first self-review pass suspected that calling `base_equipment_appraisal(tier, slot, None)` ignored a definition-specific override. Before retaining that change, the normative 2026-08-28 master was rechecked. It states the standard table for ordinary equipment and separately says a **special ItemDefinition** may freeze its own `base_appraisal` override. Repository history had already made the same ordinary-vs-special distinction.

No authoritative persistence representation for a special override is frozen by this ordinary resolver slice; inventing `data["base_appraisal"]` as the stateful bridge would therefore create an implementation-owned schema convention.

**Final decision**

Keep this resolver strictly ordinary and standard-table based. Reject non-ordinary definitions before appraisal. Leave special ItemDefinition override resolution to a future dedicated special-definition bridge when its persistence representation and consumers are authoritative.

### 5. Structural appraisal is shared internally without pretending embedded enchants are zero

**Implementation-time finding — `CONFIRMED`**

The first resolver shape reused `compose_canonical_equipment_appraisal(..., embedded_enchant_value = 0)` only to extract `RecraftAppraisal`. Although the returned structural value was mathematically correct, this implementation shape unnecessarily represented missing authoritative enchant state as a concrete zero inside a stateful resolver path.

**Final decision**

Factor the structural calculation into a crate-private `recraft_equipment_appraisal` helper used by both the public canonical composer and the stateful ordinary resolver. This changes no public rational model and creates no second appraisal formula; it removes the synthetic enchant input while keeping one structural arithmetic owner.

### 6. Stable-release audit did not justify dependency/toolchain churn

**Check result — `DISPROVED` for version churn**

Rust 1.98.0 and the relevant direct stable dependencies (`sqlx`, `serde`, `thiserror`, `uuid`) were rechecked before implementation. No stable update was proven necessary for this slice, and no new external crate is required.

**Final decision**

Keep the existing Rust/dependency pins. The only manifest change is the first-party `graphite-items` path dependency required by the intended layering. Do not mix unrelated dependency upgrades or prerelease versions into this resolver commit.


## Fishing owner-approved runtime policy resolutions

Branch: feat/fishing-owner-decisions

### 1. Additional fish are independent FishInstance rolls

**Owner correction — CONFIRMED**

Multicatch and School Bait never clone the base fish. Every additional fish independently rolls
species, weight, variant, and biological noise in the same Fishing area. Their quantity effects are
independent and share the global five-fish cap.

**Final decision**

Compose the two quantity effects arithmetically under one cap so evaluation order cannot change the
final count. Keep FishInstance generation itself with the future operation-owned Fishing RNG
lifecycle.

### 2. Heterogeneous Multi Catch AEXP uses the base fish as cap basis

**Owner correction — CONFIRMED**

The first/base fish owns the single-cast AEXP cap basis. Sum every landed fish's rarity base AEXP,
then cap the cast at exactly three times the base fish's AEXP. An additional rarer fish does not
raise the cap.

### 3. Repeated Multi Treasure results reroll independently

**Owner correction — CONFIRMED**

Multi Treasure preserves the already-selected outer Treasure-result category. Each repeated payload
inside that category is resolved independently. For Enchant Books, pool, member, and level are
rerolled independently for every repeated book rather than cloning one selected book payload.

### 4. Multicatch and Multi Treasure Levels I-X use linear probability curves

**Owner correction — CONFIRMED**

Multicatch Level L, for L in 1..=10, uses double 1.0% x L, triple 0.30% x L, quadruple 0.10% x L,
and quintuple 0.025% x L; single receives the remainder. Multi Treasure Level L uses double 0.60% x
L and triple 0.15% x L; single receives the remainder. Parts-per-million are the canonical integer
probability representation so 0.025% is exact. Level X reproduces the previously frozen anchor rows.

### 5. Action-speed sources add in one shared bucket and cooldown rounds half-up

**Owner correction — CONFIRMED**

Eligible action-speed ratings add before the existing +33.33% shared cap. Manual Mine/Fish cooldown
is base cooldown divided by one plus the capped rating, rounded half-up to the nearest millisecond,
then clamped to the 7,500 ms minimum. Sources do not multiply one another.

### 6. Deterministic Fishing fractional math remains a dedicated implementation slice

**Owner correction — CONFIRMED**

The future fish-weight/valuation/length and line-break kernels must use a versioned deterministic
fixed-point contract rather than native floating-point gameplay authority. This decision removes the
semantic blocker but does not make an arbitrary approximation acceptable; golden vectors and
cross-platform deterministic tests are required when that numeric kernel is implemented.


## Fishing deterministic numeric kernel v1

Branch: feat/fishing-deterministic-numeric-kernel

### 1. Log-normal center, clamp, and biological-noise semantics are owner-approved

**Owner correction — CONFIRMED**

Wref is the median of the log-normal distribution, so mu = ln(Wref) with sigma = 0.25. One
weight sample is taken and then clamped to [0.40 Wref, 2.50 Wref]; tails are not rejection-resampled.
Biological noise epsilon is an independent uniform draw on [0.95, 1.05].

**Final decision**

Numeric policy v1 maps an already-authoritative PPM draw through the midpoint of its equiprobable
bucket. The weight draw uses a deterministic fixed-point inverse-normal approximation followed by
fixed-point exp. Quality Bait multiplies the sampled-weight center by its existing 1.05 catalog
factor before the same Wref-relative clamp. The independent epsilon draw uses the same midpoint
bucket convention.

### 2. Fractional/transcendental gameplay math has a versioned fixed-point contract

**Owner correction — CONFIRMED**

Native floating point must not own fish weight, derived length, NPC valuation, or line-break
probability. The implementation algorithm may be selected and versioned by the implementation owner
as long as deterministic golden vectors protect replay semantics.

**Final decision**

Version 1 uses decimal fixed point with scale 10^12, checked i128/u128 arithmetic, deterministic
half-up/half-away intermediate division, a fixed-coefficient inverse-normal approximation, a
range-reduced integer ln/exp kernel, and fixed-point rational powers. Cross-platform regression
vectors assert exact integer outputs. No numeric dependency or Cargo change is introduced.

The FishInstance Money formula remains the latest corrected form: BaseValue multiplied by the
clamped weight-size factor and VariantMultiplier only. Species rarity is already priced into
BaseValue and is not multiplied a second time.

### 3. Line-break RNG threshold uses canonical PPM

**Owner correction — CONFIRMED**

The final line-break RNG threshold uses 1,000,000 PPM. The fractional formula is evaluated at higher
fixed-point precision, Sturdy Bait applies after the base formula, and the final probability is
rounded half-up to PPM.

**Final decision**

The pure manual line-break preview consumes the existing exact R ratio, evaluates
min(0.15, 0.002 + 0.015 * (R - 1)^1.30), applies Sturdy Bait's existing x0.90 factor, clamps to the
same 0.15 maximum, and returns the canonical PPM threshold. R <= 1 remains rejected by this over-cap
API because the existing capability owner already resolves it as zero line-break chance and
guaranteed capability landing.

### 4. Numeric policy does not invent operation RNG draw ordering

**Check result — UNRESOLVED for the stateful RNG owner**

The persisted operation RNG root is authoritative, but the repository still has no owner-approved
domain-label/index schedule for catch branch, species, variant, quantity, FishInstance weight/noise,
line-break, and later over-cap draws.

**Final decision**

Keep numeric policy v1 pure: it accepts already-authoritative PPM buckets and never reads the RNG
root. Do not expose a generic draw API from ManualFishingRngContext until the stateful cast lifecycle
can freeze a typed domain/order contract. Retry timing therefore still cannot become RNG authority.

### 5. Stable dependency baseline remains sufficient

**Check result — DISPROVED for dependency churn**

Rust 1.99.0 is now stable, while this repository is pinned to 1.98.1. This slice requires no new
language feature or external numeric crate, and upgrading the toolchain would be unrelated churn.

**Final decision**

Keep rust-toolchain.toml and Cargo dependency pins unchanged for this slice.


### 6. Sampled sub-gram weight still needs an explicit persistence/capability bridge

**Implementation-time finding — UNRESOLVED**

Numeric policy v1 deliberately preserves sampled weight at 10^12-scaled gram precision. The current
storage surface persists CatchBag fish as BIGINT `catch_weight_grams`, and the existing
`fishing_tension` capability primitive accepts whole grams. Neither the specification nor an owner
correction currently freezes whether sampled weight is rounded for persistence only, rounded before
FishTension, or represented at higher precision in canonical FishInstance state.

**Final decision**

Do not silently quantize this boundary in the numeric kernel. The future stateful Fishing owner must
freeze one canonical sampled-weight representation and its conversion into CatchBag capacity and
FishTension before it can persist FishInstances or compose capability settlement.


## Fishing typed RNG and canonical weight bridge

Branch: feat/fishing-rng-weight-bridge

### 1. Canonical sampled weight remains sub-gram gameplay authority

**Owner correction — CONFIRMED**

A sampled FishInstance keeps its 10^12-scaled gram weight as canonical gameplay state. FishTension,
CatchLoad and later capability/line-break math use that full value. The existing whole-gram CatchBag
surface is not allowed to become gameplay authority merely because it is easier to persist/display.

**Final decision**

Add an exact scaled-weight FishTension/CatchLoad path. Whole-gram CatchBag weight is derived exactly
once by positive round-half-up at the storage/display boundary. Regression coverage demonstrates a
6000.4 g Common fish is over a 6000 gram-tension Wood line even though its CatchBag projection is
6000 g; feeding the rounded projection back into gameplay would change the outcome and is therefore
forbidden.

No schema column is added in this prerequisite slice because no FishInstance persistence owner exists
yet. The future stateful owner must persist the canonical scaled weight explicitly rather than
changing the meaning of the legacy catch_weight_grams column.

### 2. Manual Fishing RNG uses semantic domain separation, not one sequential stream

**Owner correction — CONFIRMED**

Manual Fishing randomness is partitioned by fixed semantic stage and stable zero-based slot index.
Unrelated optional draws must never shift another outcome on replay.

**Final decision**

RNG policy v1 derives a fresh DomainRng for each typed stage. Global domains cover catch branch,
Treasure result, Multicatch count, School Bait proc, Multi Treasure count, line break, over-cap
catch and ordinary Unbreaking. Fish slots 0..4 independently own species, variant, weight and
biological-noise domains. Treasure payload slots 0..2 independently own Enchant Book pool/member/
level domains. Invalid slot indices fail closed before deriving a draw.

Weighted selectors consume exact authoritative integer weights. PPM stages consume one unbiased
bucket in 0..1,000,000. The raw operation RNG root remains private; adapters cannot submit arbitrary
domain strings.

### 3. Generic RNG support is extended without changing weighted-selection semantics

**Check result — CONFIRMED**

The core domain RNG previously exposed exact weighted sampling but no unbiased uniform integer range,
which the numeric FishInstance kernel requires for canonical PPM buckets.

**Final decision**

Add sample_uniform_below using the same rejection rule already embedded in weighted sampling, and
make weighted sampling delegate to it. This preserves the existing weighted draw sequence while
giving typed Fishing domains a bounded integer primitive.

### 4. No dependency or toolchain churn is justified

**Check result — DISPROVED for unrelated upgrade work**

Rust 1.99.0 is stable upstream, while 1.99.1 is still pre-release during this slice. The repository
remains intentionally pinned to Rust 1.98.1 and the current exact direct dependency set. The RNG and
weight bridge require no new crate or language feature.

**Final decision**

Keep toolchain and dependency pins unchanged. Cross-platform deterministic Fishing tests remain the
relevant compatibility evidence.


## Fishing balance-source audit and regression gate

Branch: feat/fishing-balance-regressions

### 1. Latest Master Spec already freezes aggregate Fishing economy balance

**Check result — CONFIRMED**

The latest verified 31-Aug-2026 Master Spec freezes the zero-modifier catch branch at Fish 88.00%,
Junk 8.50%, Treasure 3.50%; the within-Treasure table at 40/30/8/8/10/4; the direct Enchant Book
pool at 58/24/12/4/2; the Mythic split at 45/30/25; and the raw book-level profiles already exposed
by the Services catalog.

The same normative source includes analytic direct-book pacing at the 10-second baseline and red-team
evidence for the corrected Fish NPC Money formula: roughly 607k/h Deep Sea and 995k/h Abyss before
bait/enchant/line-break/speed effects. It explicitly rejects multiplying species rarity into Money a
second time.

**Final decision**

Treat those values as balance regression oracles rather than redesign prompts. Add a consolidated
cross-table regression that composes the existing policies and checks direct-book cadence plus a
deterministic stratified integration of the production FishInstance valuation kernel against the
Deep Sea/Abyss envelopes. Keep the six area pools stationary and exactly normalized.

### 2. Repository policy already matches the latest aggregate Fishing tables

**Check result — CONFIRMED**

Current source uses catch weights 176/17/7, Treasure-result weights 20/15/4/4/5/2, direct-book pool
weights 58/24/12/4/2, Mythic weights 45/30/25, and the latest raw level profiles. The current fish
species/area tables and variant distribution likewise match the latest Master Spec.

**Final decision**

Do not retune those tables merely because older v1.5/v1.6 documents contain earlier 38/26/10/... or
50/28/15/5/2 variants. The 31-Aug-2026 v2 correction remains authoritative.

### 3. Item-level Junk and non-book Treasure payload tables are not present in the latest spec

**Check result — UNRESOLVED**

A full-source search of the latest Master Spec finds the aggregate Junk branch and six Treasure
result categories, plus CatchBag provenance/death semantics, but no versioned item/quantity subtable
for Junk, Material Bundle, Crate/Chest, Orb/Catalyst, Rare Bait/Utility, or Relic/Collectible
payloads. The specification therefore supports their category probabilities but not arbitrary
finished asset identities or quantities.

**Final decision**

Do not invent those payload tables inside the stateful cast owner. Continue implementing safe
prerequisites and aggregate/category selection, but exact non-book asset settlement remains fail
closed until a normative content table or owner-approved amendment exists.

### 4. Common/Mid/Rare Enchant Book member weights and level-ceiling reconciliation remain unspecified

**Check result — UNRESOLVED**

The latest Master Spec lists eligible members for Shop/Common, Mid and Rare pools and gives raw
pool-level distributions, but it does not assign within-pool member weights or define how a selected
enchant's narrower canonical maximum level reconciles with the raw profile. Fixed special cases such
as Mending I, Phoenix I and Carving I exist, but they do not define a general reconciliation rule.

**Final decision**

Keep current fail-closed behavior. Do not infer equal member weights, clamp levels, reroll levels, or
renormalize filtered profiles without a normative amendment.


## Fishing canonical weight persistence bridge

Branch: feat/fishing-canonical-weight-persistence

### 1. Canonical sub-gram weight is persisted without redefining CatchBag capacity units

**Owner correction — CONFIRMED**

Canonical FishInstance weight remains the 10^12-scaled gram value used by FishTension and later
gameplay math. The existing `catch_weight_grams` BIGINT remains the whole-gram CatchBag
capacity/display projection and must not be reinterpreted as scaled weight.

**Final decision**

Add nullable `item_instances.catch_weight_scaled_grams BIGINT`. A database CHECK requires any
present scaled value to be positive, requires the legacy whole-gram projection to be present, and
requires that projection to equal positive round-half-up(scaled / 10^12). The arithmetic uses
quotient/remainder form so the consistency check does not add 5e11 to the BIGINT and create an
avoidable overflow boundary.

Existing historical catch rows remain valid with a NULL scaled value. The migration performs no
backfill because reconstructing lost sub-gram precision from a whole-gram projection would invent
biological state.

### 2. Read models expose canonical weight while capacity accounting stays whole-gram

**Implementation-time finding — CONFIRMED**

CatchBag capacity is specified and already persisted in whole grams, while the owner-approved
FishTension contract needs canonical sub-gram weight. Reusing one field for both meanings would let
display/storage rounding change capability outcomes.

**Final decision**

Expose the optional canonical scaled weight on CatchBag and Item read models, but continue summing
`catch_weight_grams` for CatchBag capacity. PostgreSQL regression coverage keeps legacy NULL rows
readable, verifies a 6000.4 g canonical fish consumes 6000 whole CatchBag grams, and rejects a
6000.5 g canonical value paired with a 6000 g projection.

### 3. This migration does not create a FishInstance minting authority

**Check result — CONFIRMED**

The repository still lacks the stateful manual Fishing cast owner and exact non-book Junk/Treasure
payload tables. Adding a storage field does not authorize an adapter or generic Item service to mint
FishInstances independently.

**Final decision**

Keep creation/settlement outside this slice. The future Fishing owner must write the canonical scaled
weight and its whole-gram projection atomically with the complete FishInstance state, CatchBag
capacity validation, progression, Rod/bait consequences, operation result, audit and outbox.


## Fishing payload and direct-book gap resolution

Branch: feat/fishing-payload-and-book-policy

### 1. Shop/Common, Mid and Rare direct-book members use equal weight within their selected pool

**Owner delegation — CONFIRMED**

The owner delegated the previously unresolved within-pool member weighting decision. The outer direct-book
pool split already freezes acquisition rarity at 58/24/12/4/2, while Mythic separately freezes its
45/30/25 identity split.

**Final decision**

Shop/Common, Mid and Rare use equal relative weight for every eligible canonical member after the pool is
selected. Mending is a singleton. Mythic keeps 45/30/25. This avoids creating a hidden second rarity layer
inside pools whose member lists, rather than member-specific weights, are the normative distinction.

### 2. Book-level ceilings filter the generic profile; singleton rules override it

**Owner delegation — CONFIRMED**

A selected enchant's more-specific canonical resulting-level ceiling remains authoritative over the
generic raw pool profile.

**Final decision**

For ordinary directly fishable enchants, remove raw-profile levels above the enchant's canonical ceiling
and sample the surviving original integer weights. The weighted selector therefore renormalizes legal
support implicitly without moving rejected mass onto the maximum level. Bait Rack III consequently keeps
Shop/Common relative weights 34/28/20 for I/II/III.

Specific singleton contracts override a generic pool profile. Carving always resolves as Carving I even
though the Mid raw profile begins at II; Mending and Phoenix likewise remain I. An unsupported or
non-direct-fishing enchant still fails closed.

### 3. Junk and non-book Treasure categories now have exact v1 catch-lot payload tables

**Owner delegation — CONFIRMED**

The owner delegated the missing exact payload identity/quantity tables. These tables are deliberately
conservative because Fishing already has a large Fish NPC Money issuance path and the missing categories
must not become an undocumented second liquid-Money faucet.

**Final decision**

Junk:
- Driftwood 40%, Rusted Can 30%, Torn Net 20%, Broken Hook 10%; one item each.

Material Bundle:
- Common 65%, Refined 25%, Deep 10%; one sealed bundle each.

Crate/Chest:
- Weathered Crate 70%, Ironbound Chest 25%, Sunken Cache 5%; one sealed container each.

Orb/Catalyst:
- Enchant Catalyst Fragment 60%, Normal Slot Orb Fragment 25%, Special Slot Orb Fragment 15%; one
  fragment each.

Rare Bait/Utility:
- School Bait 10%, Quality Bait 15%, Rare Bait 30%, Treasure Bait 25%, Sturdy Bait 20%; one unit each.

Relic/Collectible:
- Ancient Coin 50%, Sea Glass 30%, Fossil Shell 15%, Abyssal Idol 5%; one collectible each.

Each within-category table sums to 100 and is sampled independently for each Multi Treasure repetition
inside the already-selected outer Treasure result.

### 4. Material bundles and containers are sealed assets, not hidden immediate material issuance

**Design decision — REVERSIBLE**

The current content registry has no authoritative opening table for a Material Bundle, Crate or Chest.
Expanding those labels directly into mining/forge resources would silently create a new cross-system source
and could undermine Mining scarcity.

**Final decision**

The Fishing cast settles exact sealed catch-lot ItemDefinitions for those categories. Opening contents,
fragment-combination thresholds and collectible utility remain separate future item-service contracts.
All newly introduced payload ItemDefinitions keep neutral COMMON item rarity; the within-category tables
own their selection rarity, and this slice does not invent a second generic item-rarity effect. They do
not block the fish command's result identity or capacity settlement, and undeclared downstream contents
must not be inferred by the cast owner.

### 5. Stable toolchain review does not justify unrelated churn

**Check result — DISPROVED for version churn**

Rust 1.99.0 is stable upstream, while this repository remains pinned to 1.98.1. This policy/content slice
requires no new dependency or language feature.

**Final decision**

Keep the existing toolchain and dependency pins unchanged.


## Fishing active-bait persistence and cast consumption

Branch: feat/fishing-active-bait-state

### 1. Active bait selection is canonical persisted player state

**Implementation finding — CONFIRMED**

The pure bait-consumption planner could not be authoritative by itself because no persisted active-bait
selection existed. The Master Spec requires a bounded active selection, missing-bait auto-detach and
one-unit consumption per active category per cast.

**Final decision**

Persist active bait by canonical bait identity plus exact ItemDefinition version. Selection replacement
locks the owning operation/player/current Rod, derives the authoritative Bait Rack capacity from the
equipped Rod, and writes the complete replacement atomically. Request callers cannot provide arbitrary
definition keys.

Selection does not require current Item Bag possession. A missing selected bait is handled by the cast
rule itself: it auto-detaches instead of making configuration state an inventory reservation.

### 2. Per-cast bait consumption is a transaction-composable child mutation

**Implementation finding — CONFIRMED**

Bait is Item Bag stack state, so a cast owner must not decrement it through ad-hoc SQL or a second
operation.

**Final decision**

The cast bait settler locks the active selection under the owning player lock, reads exact-version
Item Bag availability for planning, then delegates every one-unit decrement to the shared
stack-consumption mutation primitive so definition/stack locks are acquired in that primitive's
canonical order. Missing selections are removed in the same transaction and one replayable
bait-settlement audit receipt records the result. Multi Catch and Multi Treasure therefore cannot create extra bait consumption.

Consuming the final available unit leaves the bait selected for that completed cast; the following cast
observes zero stock and auto-detaches it. This preserves the existing planner contract and avoids
retroactively removing an effect from the cast that consumed the last valid unit.

### 3. Capacity shrink fails closed

**Implementation decision — CONFIRMED**

A player can change to a Rod with fewer active bait-category slots after configuring bait. The
specification does not define an ordering for silently choosing which active effects to discard.

**Final decision**

If persisted active selection exceeds the currently equipped Rod's capacity, cast bait settlement fails
closed. No bait is consumed or auto-pruned. A later configuration surface can ask the player to choose
which categories remain; the backend does not invent that choice.

### 4. Bait ItemDefinition v1 is pinned explicitly

**Compatibility decision — CONFIRMED**

The current Fishing bait policy and the payload ItemDefinitions introduced by migration 0023 are v1.
Silently treating a future bait ItemDefinition version as equivalent could change gameplay effects
without a policy-version decision.

**Final decision**

Persist and consume bait ItemDefinition version 1 explicitly in the current resolver. A future bait
content version must add an explicit compatible resolver/migration rather than inheriting v1 semantics.


## Fishing unique FishInstance delivery and CatchBag overflow

Branch: feat/fishing-fish-instance-delivery

### 1. Every canonical fish species now has an exact unique ItemDefinition identity

**Implementation finding — CONFIRMED**

The FishInstance numeric kernel and canonical weight persistence existed, but the repository still had
no versioned ItemDefinition identities for the 22 canonical fish species. A stateful cast owner cannot
safely mint a unique asset from an unversioned string convention.

**Final decision**

Add one non-stackable v1 `FISH` ItemDefinition for every canonical species and pin the species-to-key
mapping in Services. Definition rarity matches the canonical species rarity. Per-instance weight,
length, variant, biological draw state and NPC value remain instance state rather than being copied
into immutable definition balance data.

### 2. FishInstance biological state is persisted as one unique non-transferable asset

**Normative alignment — CONFIRMED**

The latest Master Spec requires FishInstances to retain species, weight, length, catch time/location,
rarity and variant, and explicitly states that fish are non-transferable while remaining directly
NPC-sellable.

**Final decision**

The typed delivery primitive creates exactly one ItemInstance per resolved fish slot, marks it
account-bound/non-tradeable but sellable, and persists the complete deterministic numeric inputs and
outputs in `state`. The canonical 10^12-scaled gram weight and the database-checked whole-gram
CatchBag projection are written together. The owning operation's persisted `created_at` is the catch
time, so retry timing cannot change immutable biological metadata.

The primitive does not choose species/variant, draw RNG, consume bait, mutate Rod durability, award
progression or finalize the operation. Those remain responsibilities of the future single cast owner.

### 3. Full CatchBag preserves the unique asset through item-linked pending delivery

**Normative alignment — CONFIRMED**

Graphite overflow rules prohibit silent asset loss: valid overflow uses TEMP_OVERFLOW/pending delivery.
The existing pending-delivery schema previously represented stack rewards only and therefore could not
identify a unique FishInstance.

**Final decision**

Extend pending delivery with an optional unique `item_instance_id`. When a resolved fish does not fit
the current CatchBag weight capacity, create the FishInstance in `TEMP_OVERFLOW` and link a quantity-1
pending delivery targeting CatchBag. Existing stack pending deliveries remain unchanged with a NULL
instance link.

CatchBag read state now reports pending-delivery count so overflow is visible rather than hidden.

### 4. Pending CatchBag output bounds further catch generation

**Safety decision — CONFIRMED**

TEMP_OVERFLOW is explicitly bounded internal state. Allowing unrelated later casts to keep adding
unique fish while an earlier CatchBag delivery remains unresolved would turn it into an unbounded
secondary inventory.

**Final decision**

A pending CatchBag delivery from an earlier operation blocks new FishInstance delivery. Additional
fish slots belonging to the same already-running cast may finish settling, preserving atomic
multi-catch behavior while bounding unresolved overflow to one cast's output domain.

### 5. CatchBag capacity uses the whole-gram projection only at its storage boundary

**Regression decision — CONFIRMED**

The owner-approved numeric contract keeps canonical scaled weight authoritative for FishTension while
CatchBag capacity/display remains whole grams.

**Final decision**

The delivery path locks current CatchBag instances, sums their existing whole-gram projections, and
checks the new fish's one-time round-half-up projection against the persisted CatchBag capacity curve.
It never feeds that rounded number back into FishTension, valuation or length math.


## Fishing pending unique-catch claim

Branch: feat/fishing-pending-catch-claim

### 1. Pending unique fish are reclaimed FIFO, never recreated

**Implementation finding — CONFIRMED**

Fish overflow now preserves the original unique ItemInstance in TEMP_OVERFLOW. Resolving that overflow
must therefore move the same identity rather than minting a replacement from definition/quantity fields.

**Final decision**

Add a transaction-composable pending-catch claim primitive. It selects item-linked PENDING CatchBag
deliveries in created-order, validates each linked ItemInstance is the same player's unique FISH asset
in TEMP_OVERFLOW, and moves the original ItemInstance into CatchBag while marking the pending row
CLAIMED.

### 2. Claim stops at the first fish that does not fit

**Safety decision — CONFIRMED**

Skipping a large older pending fish to admit smaller later fish would silently create a hidden
reordering/fairness policy and make replay/capacity behavior depend on later outputs.

**Final decision**

Claim is strict FIFO. Current CatchBag usage is locked once, projected with checked integer arithmetic,
and the pass stops at the first non-fitting pending fish. Later rows remain untouched. This makes
capacity pressure deterministic and preserves pending order.

### 3. Claim is a child mutation of the later owning operation

**Lifecycle decision — CONFIRMED**

The original catch operation is already the provenance owner of the FishInstance. A later capacity
resolution must not reopen or rewrite that historical operation.

**Final decision**

Claim uses the current owning operation for mutation-key replay/audit while leaving the original
FishInstance creation operation unchanged. Rollback restores ItemInstance location, pending state and
claim audit together. A committed retry returns the stored claim receipt without moving the fish twice.


## Fishing successful-cast progression settlement

Branch: feat/fishing-progression-settlement

### 1. Successful committed manual Fishing grants exactly 2 Account XP

**Normative alignment — CONFIRMED**

The latest Master Spec source matrix assigns exactly 2 Account XP to a successful committed manual
Fishing action. This is independent of fish rarity, Multi Catch count and Treasure multiplicity.

**Final decision**

Add a transaction-composable successful-outcome settlement primitive that always requests exactly
2 Account XP through the canonical Account XP settlement owner. The primitive does not commit the
operation itself, so rollback removes the Account XP child mutation and any synchronous Account Level
Money reward together with the rest of the cast.

### 2. Fishing Activity EXP reuses the already-frozen outcome table and caps

**Normative alignment — CONFIRMED**

The exact base Manual Fishing AEXP table is Junk 2, Treasure 5, Common 3, Uncommon 4, Rare 5,
Epic 7, Legendary 10 and Mythic 14. Multi Catch uses each landed fish rarity but is capped at
3 times the base fish's AEXP; Multi Treasure caps total Treasure AEXP at 10 per cast.

**Final decision**

The progression settlement owner accepts only successful landed outcomes and delegates AEXP
calculation to the existing Fishing AEXP policy. It then grants the exact resulting integer through
the shared Activity EXP mutation owner using one stable mutation key.

Escaped-fish and line-break outcomes are deliberately absent from this successful-outcome type.
They receive zero Fishing AEXP and cannot accidentally receive the successful-manual-Fishing
Account XP child through this API.

### 3. Progression replay remains owned by shared progression primitives

**Lifecycle decision — CONFIRMED**

Fishing must not duplicate Account XP cap/level reward arithmetic or Activity EXP point mutation.

**Final decision**

The wrapper composes the existing account and activity child mutations in one caller-owned
transaction. Exact replay returns the original child receipts, a rollback removes both, and a
committed operation may replay only the already-recorded rewards. No Fishing-specific progression
tables or alternate arithmetic are introduced.


## Fishing manual cast preparation and non-Fish payload RNG

Branch: feat/fishing-manual-cast-owner

### 1. The cast owner cannot expose an early commit boundary

**Implementation finding — CONFIRMED**

Area-first-unlock and active-bait consumption are already caller-transaction mutations, while the
later branch selection, terminal Rod/Mending consequences, progression and operation/outbox commit
are not yet composed. A callable partial "cast" must not make those child effects permanently visible.

**Final decision**

Introduce an owned, non-committable pending manual cast value. It locks the persisted operation RNG
root, progression/area/Rod preflight and active bait inside one PostgreSQL transaction, deriving
known pre-cap Gold-Rod/Treasure-Bait modifiers from locked state and the actual consumption receipt.
It exposes explicit rollback and deterministic previews but no live command or commit/finalization.
Dropping the pending value rolls all interim writes back.

### 2. Junk and repeated non-book Treasure require disjoint deterministic RNG domains

**Implementation finding — CONFIRMED**

The frozen Junk/within-category Treasure tables have independent integer member weights, and
Multi Treasure rerolls each payload under the one already-selected outer Treasure result. The
previous typed RNG schedule covered the outer Treasure result and Enchant Book slots, but not
Junk or non-book member payloads; borrowing an existing domain would couple unrelated outcomes.

**Final decision**

Extend the existing stable manual Fishing v1 domain family additively with
`fishing.manual.v1.junk.payload` and
`fishing.manual.v1.treasure.{slot}.nonbook_payload` for slots 0–2.
No existing domain label or golden draw vector is changed. The selector uses the canonical
v1 integer weights, optionally resolves Multi Treasure quantity from its exact level I–X PPM
curve, and independently samples each payload at its fixed slot. A direct Enchant Book result
fails closed in this resolver and remains owned by its specialized item/enchant settlement.

### 3. Non-Fish delivery is a bounded, caller-transaction child mutation

**Implementation finding — CONFIRMED**

Unique FishInstance delivery, Junk stack issuance and sealed Treasure payload issuance have
different asset representations. A generic item mint or new top-level operation would break
version-pinning, storage-capacity conservation or the existing operation replay keys.

**Final decision**

Validate the entire resolved Junk/Treasure payload batch against the canonical result pool and
three-slot bound before any SQL write. Delegate each fixed v1 stack sub-delivery to the shared
Item Bag mutation owner with independent per-slot keys, exact definition identity and pending
overflow conservation. The full cast owner must still choose the branch from final capped
weights and compose durability, progression, result/audit/outbox before any transaction commit.


## Fishing unmodified FishInstance candidate preview

Branch: feat/fishing-fish-cast-candidates

### 1. The base Fish tables can resolve exact deterministic candidates without guessing modifier caps

**Implementation finding — CONFIRMED**

The canonical six-area species tables and five variant probabilities have exact integer weights.
The existing versioned FishInstance numeric kernel already owns weight/length/value rounding,
and the persisted manual Fishing RNG context pins independent species/variant/weight/biological
domains per fish slot. This supports an unmodified preview; it does not freeze how Luck,
Luck of the Sea, Rare/Quality Bait, Gold side-grade or other eligible modifiers combine with
future shared caps.

**Final decision**

For an expressly unmodified cast, select species from the area's canonical raw integer
pool and variants from the exact common-scale base weights 188/6/3/2/1; draw weight and
biological quantiles from the pre-existing per-slot versioned RNG domains and delegate
the deterministic transforms to `resolve_fish_instance_numeric_v1`.
An unmodified preview does not make the catch branch, capability success or issuance
authoritative. The pending cast owner refuses to use the baseline selector whenever
any active bait, Gold side-grade or embedded enchant might require the shared composer.

### 2. Starter Pool baseline Fish staging remains uncommittable

**Lifecycle finding — CONFIRMED**

The current Starter Pool Fish capability route guarantees physical landing, but choosing
the Fish branch, settling durability/progression and finalizing operation/audit/outbox still
belong to the unfinished complete cast owner.

**Final decision**

Allow the non-committable pending cast to provisionally stage only fish slot 0 for an
unmodified Starter Pool candidate, using the existing unique FishInstance delivery child
and its operation-specific mutation key. A same-operation repeat returns the original
ItemInstance receipt. Dropping or rolling back the pending cast removes the ItemInstance,
delivery event, bait and any area unlock together. No adapter may treat this preview as
a finished cast or commit its transaction before the full lifecycle gate passes.

  
## Fishing unmodified capability composition

Branch: feat/fishing-unmodified-capability

### 1. Canonical FishInstance weight, not CatchBag projection, drives physical capability

**Normative alignment — CONFIRMED**

The frozen Fishing model defines FishTension from canonical scaled fish weight and rarity,
summing across fish candidates before dividing by exact effective Rod line strength.
The existing numeric FishInstance owner and capability kernel already implement this
without discarding sub-gram precision.

**Final decision**

An unmodified single-fish candidate first validates membership in the selected area's
canonical species pool. Starter Pool Fish bypasses capability and always physically lands.
Outside Starter Pool, the caller must hold an ordinary Rod: the preview computes scaled
FishTension and one-fish CatchLoad exactly, obtains ordinary unmodified line strength, and
classifies R <= 1 as landed or R > 1 as over-cap, using the existing rational owner.

### 2. Over-cap probability previews do not authorize a terminal result or asset issuance

**Implementation finding — CONFIRMED**

The line-break numeric policy provides a versioned final PPM chance, while the over-cap
catch policy returns an exact rational chance with a 15–95% clamp. The canonical sequence
requires resolving line break first, and only after survival may the over-cap catch
resolution determine landing or escape.

**Final decision**

For R > 1 the pure preview exposes both existing probability contracts but does not
draw either RNG stage or invent a conversion from rational catch probability to a
PPM threshold. A future full cast resolver must preserve the order and version the
probability-to-draw interpretation. The non-committable pending cast can call this
pure preview from its pinned unmodified FishInstance candidate. Provisional Starter
Pool staging is now explicitly guarded by the guaranteed physical capability route.
No transaction commit, terminal operation, progression, Mending or Discord command
is enabled by this slice.


## Fishing unmodified line-break-first stage

Branch: feat/fishing-unmodified-linebreak-stage

### 1. Terminal ordering preserves canonical LineBreak domain and PPM threshold

**Normative alignment — CONFIRMED**

The versioned manual Fishing numeric kernel already produces exact integer final
line-break chance in parts per million for R > 1. The pinned manual RNG owner
exposes an independently derived `LineBreak` 0..999,999 draw, and the canonical
capability route explicitly orders line-break before over-cap catch/escape.

**Final decision**

The unmodified cast may preview whether the line broke by comparing one stable
operation-pinned LineBreak PPM bucket with the revalidated exact-ratio final
probability (`draw < chance`). Starter Pool and R <= 1 bypass that draw.
After line survival, represent the state explicitly as pending over-cap catch
selection; never report landed Fish or issue a completed cast solely on survival.
This provisional result authorizes no operation finalization, durability, payout,
outbox or Discord command.

### 2. Over-cap exact rational chance is not silently rounded to PPM

**Implementation finding — UNRESOLVED**

The over-cap catch policy stores its exact rational probability, while
`ManualFishingRngContext::sample_ppm_v1` returns a 1,000,000-domain integer.
The current source does not freeze a rational-to-PPM threshold conversion,
and no legacy helper should silently supply different rounding semantics.

**Final decision**

Keep the `OverCapCatch` RNG stage unexecuted in this slice. The full owner must
resolve the exact probability mapping and conditional draw ordering, then compose
the immutable branch/outcome with the remaining asset, Rod, progression,
operation-result and audit/outbox writes in the same PostgreSQL transaction.


## Fishing provisional non-Fish output and progression composition

Branch: feat/fishing-non-fish-cast-staging

### 1. Child delivery and reward mutations share the locked cast operation

**Implementation finding — CONFIRMED**

The canonical Junk and non-book Treasure payload selectors now have stable operation-seeded
identity and repeat-slot domains. The existing bounded Item Bag delivery and successful
Fishing Account XP/Activity EXP services are transaction-composable and replay-safe. Issuing
them in separate transactions would violate the future all-or-nothing cast boundary.

**Final decision**

On a provisional Junk or non-book Treasure branch, resolve the canonical payload identity,
stage the exact quantity of item outputs, then stage exactly 2 Account XP and the frozen
Junk/Treasure Activity EXP result under the original operation and PostgreSQL transaction.
Use the existing one-time mutation keys and shared progression owners. On a duplicate call,
require exact stored child receipt replay; don't allocate or grant twice.

### 2. Provisional branch selection never authorizes commit or external command handling

**Safety finding — CONFIRMED**

The branch parameter in this pending API is not produced from the final capped catch
distribution. Ordinary Rod durability, Mending and operation-result/audit/outbox remain
unresolved. Treating this provisional selection as a completed cast could issue rewards
for an outcome that the canonical RNG would never have selected.

**Final decision**

The pending cast retains exclusive ownership of its transaction and deliberately offers no
commit or extraction path. Direct Enchant Book Treasure fails closed before stack delivery;
Fish likewise cannot enter the non-Fish staging API. A rollback must remove any first-area
unlock, bait consumption, Item Bag or pending output, Account XP, Activity EXP and asset/
progression events together. Only a future terminal-complete owner may finalize the operation
and expose `/fish`.


## Fishing baseline catch-branch RNG selection

Branch: feat/fishing-baseline-branch-owner

### 1. Zero-modifier catch distribution has one exact versioned RNG authority

**Normative alignment — CONFIRMED**

The canonical zero-temporary-modifier manual Fishing distribution is 88% Fish,
8.5% Junk and 3.5% Treasure. The existing base drop-table policy preserves the
reduced integer weights 176/17/7, and the manual Fishing RNG owner exposes an
operation-seeded `CatchBranch` weighted domain.

**Final decision**

For a cast whose locked state contains no consumed bait, no embedded Fishing Rod
enchant and no ordinary Gold Rod side-grade, derive the branch from those exact
canonical weights using the pinned `CatchBranch` domain. A second preview of the
same operation must select the same branch and never draw from another stage.
Share the unmodified-state guard with the existing base FishInstance preview,
so a modified cast cannot silently use baseline branch probabilities.

### 2. Baseline branch preview is not general modifier normalization

**Boundary finding — CONFIRMED**

Treasure Bait, Gold Rod and Rod enchants change relative branch odds. Their
pre-cap factors are not proof of a complete shared Fishing caps/normalization
contract, and any currently absent global/Event modifier authority also has
to be reconciled before runtime activation.

**Final decision**

Only zero-modifier baseline branch selection is exposed for internal pre-command
composition. It does not grant the caller a right to commit provisional item/XP
stages or interpret a catch as terminal. Modified cases remain fail-closed until
the full caps, enrichment and terminal owner is frozen; `/fish` remains disabled.


## Fishing Starter Basic selected-branch staging

Branch: feat/fishing-starter-base-outcome

### 1. Selected baseline branch determines staged output and successful XP

**Implementation finding — CONFIRMED**

A no-modifier Starter Basic cast at Starter Pool has a canonical Fish/Junk/Treasure
distribution, guaranteed physical landing for Fish, and no ordinary Rod durability
event because the separate Starter Basic definition is unbreakable. The canonical
FishInstance, non-book payload delivery and successful progression child services
are already exact and transaction-composable.

**Final decision**

In that narrow baseline, use the operation-pinned `CatchBranch` draw (not an
adapter-supplied branch) and stage exactly the selected outcome: Fish slot 0 is
minted via the unique FishInstance child and its rarity earns the canonical Fish
AEXP; Junk or non-book Treasure uses the existing pinned payload and AEXP path.
Every successful staged candidate uses exactly 2 Account XP. A retry in the same
pending transaction returns the original item and XP receipts. The cast remains
uncommittable, with no live command or completed-result authority.

### 2. Fail closed on unsatisfied Rod and direct-book paths

**Safety finding — CONFIRMED**

Ordinary Rod wear/Mending and other area/gear conditions require further terminal
composition. A direct Enchant Book result needs specialized item-level and book
identity settlement rather than a non-book catch-lot stack asset.

**Final decision**

Reject this selected-branch staging path unless the locked Rod is Starter Basic,
the target area is Starter Pool and no bait/enchant modifiers are active. If the
selected Treasure result is a direct Enchant Book, stop without staged output or XP
pending the dedicated book mutation implementation; on rollback all previous
preflight writes vanish. Even in the supported baseline, final operation result,
audit/outbox and external `/fish` remain prohibited until the full cast is safe.


## Fishing unmodified Rod-wear staging

Branch: feat/fishing-unmodified-rod-wear

### 1. One physical Rod-durability consequence is derived from the actual pinned branch

**Normative alignment — CONFIRMED**

A completed manual Fishing cast attempt has one ordinary Rod durability event regardless
of the number of fish or Treasure payloads. When a Fish candidate's canonical over-cap
line-break roll breaks the line, its Rod is destroyed and that consequence ignores
Unbreaking/Mending. The separate Starter Basic Rod remains unbreakable at Starter Pool.

**Final decision**

For a locked, zero-modifier manual cast, derive the actual CatchBranch from the pinned
operation RNG root. A Fish branch may require the prior versioned LineBreak PPM check:
break means `LineBreak` durability destruction; otherwise use one normal completed
attempt wear event, including non-Fish branches and a survived (possibly escaping)
over-cap Fish. An unmodified ordinary Rod has no Unbreaking proc; never accept a
user- or adapter-supplied avoidance flag. Delegate state mutation to the existing
locked Rod durability owner and preserve the full PostgreSQL transaction boundary.

### 2. Pending-owner replay cache is not durable post-commit idempotency

**Safety finding — CONFIRMED**

The present low-level Rod durability writer is caller-transaction composable but is not
a durable operation-keyed final cast wrapper. Calling it twice inside the same pending
cast would otherwise deduct two wear events. Retrying a completed cast after process
restart requires a persisted result/mutation-key boundary, not only memory state.

**Final decision**

The non-committable pending cast caches the first staged Rod durability receipt and
returns it on repeated method calls. Rollback restores both durability and Broken
state, as well as any first-area unlock. The final cast owner MUST provide persisted
operation-level replay/finalization before any transaction commit or public `/fish`
command can expose Rod wear. A line-break terminal path must grant no successful
Fish XP, and Mending/progression ordering remains a separate unfinished composition.


## Fishing operation-keyed Rod durability replay ledger

Branch: feat/fishing-rod-wear-replay-ledger

### 1. Persisted operation-level replay prevents repeated Rod damage

**Implementation finding — CONFIRMED**

The existing authoritative Rod durability writer locks the operation, active player and
equipped instance and composes changes inside a caller-owned PostgreSQL transaction,
but it previously had no operation-keyed receipt and could not safely replay after
a completed operation or a later Rod repair.

**Final decision**

Wrap the same authoritative state writer with a unique
`(operation_id, mutation_key='fishing:rod:durability')` asset event. Lock the operation
row first, then check a pinned versioned receipt: exact area, expected current durability,
resolved consequence and player must match, including on COMMITTED retry. A mismatch or
malformed stored event fails closed. Only if no receipt exists and the operation remains
PENDING may the Rod be mutated, and the receipt is inserted in the same transaction.
This applies to ordinary wear, line-break destruction and Starter Basic no-op events.

### 2. Durable child event is not terminal cast finalization

**Safety finding — CONFIRMED**

Persisted receipt replay is necessary for idempotency but does not prove the branch
and all other effects were correctly chosen. Its outer transaction still owns the
responsibility to resolve the outcome, XP, Mending, final result, audit and outbox.

**Final decision**

Switch the pending cast's unmodified Rod staging to the operation-keyed child and
keep its local receipt cache as a same-transaction optimization. If anything fails,
the owning transaction must roll back both the Rod mutation and the asset event.
Do not activate external `/fish` or claim full lifecycle completion because the
durability child now supports persisted retries.


## Fishing selected unmodified cast consequences

Branch: feat/fishing-unmodified-selected-cast

### 1. Physical terminal stage determines which children may be provisionally staged

**Normative alignment — CONFIRMED**

An unmodified cast chooses its Fish/Junk/Treasure branch from the operation-pinned
canonical baseline draw. Junk and non-book Treasure are successful landed outcomes;
Fish first uses the frozen capability route, and an over-cap Fish must resolve line
break before catch/escape. A broken line destroys an ordinary Rod and awards no
successful Fishing progression.

**Final decision**

For the selected unmodified Fish branch, a within-capability or Starter Pool
guaranteed landing stages one unique FishInstance, exactly 2 Account XP, frozen
rarity AEXP and one ordinary Rod wear event (or a Starter Basic unbreakable
receipt). A line break stages only the Rod destruction child and never a Fish
or successful XP. A survived over-cap line remains pending a separate exact
rational catch/escape roll: this resolver stages no Fish, XP or wear for that
unresolved case. A selected Junk/non-book Treasure stages its canonical payload,
exact successful XP and the one ordinary Rod event. All children share the same
rollback-only transaction and same operation identities.

### 2. No premature global live cast or unauthorized rational conversion

**Safety finding — CONFIRMED**

Unmodified composition has neither approved general modifier normalization nor
the complete over-cap exact-rational-to-RNG mapping, and the total lifecycle
still lacks final result/audit/outbox and Mending composition. Direct Enchant
Book Treasure likewise needs its specialized delivery child.

**Final decision**

This provisional selected-outcome API must return an explicit OverCapCatchPending
stage rather than treating line survival as success or escape. Direct book results
continue to fail closed. The pending owner must never expose a transaction commit
or Discord `/fish` adapter until these final boundaries and all terminal effects
are completed atomically. Repeated child staging must replay the same item,
progression and operation-keyed Rod receipts without duplicate economic output.


## Fishing deterministic direct Enchant Book identity

### 1. Direct Book identity is a three-stage pinned slot draw

**Implementation finding — CONFIRMED**

The existing frozen direct-Fishing Enchant Book tables define five weighted pools
(58/24/12/4/2), catalog-derived members with explicit weights (including the
Mythic 45/30/25 split), and exact finished-level distributions respecting each
selected enchant's resulting-level ceiling. The versioned manual RNG context
already reserves independent Pool, Member and Level domains for each Treasure slot.

**Final decision**

Use those exact table weights and three semantic draw domains in order:
`EnchantBookPool {treasure_slot}`, `EnchantBookMember {treasure_slot}`, then
`EnchantBookLevel {treasure_slot}`. The resulting `(pool, enchant, level)` is
an immutable candidate preview with stable per-slot identity. Reject out-of-range
slots and empty/invalid canonical pools rather than applying guessed fallback
distribution. The unmodified pending cast can expose this preview only after its
real baseline CatchBranch and TreasureResult draws select Treasure / Enchant Book.

### 2. Book preview is not Book ItemInstance delivery

**Safety boundary — CONFIRMED**

A selected Enchant Book is not an ordinary stack-lot Fishing payload. Dedicated
versioned Book ItemInstance creation, bounded Item Bag/pending delivery, durable
mutation receipts and audit/outbox remain separate dependencies.

**Final decision**

Do not allow this pure identity resolver to mint Book assets or award progression.
The existing selected-cast staging continues to fail closed on direct Enchant
Books until the dedicated Book writer has been composed and tested under the
single cast-owned PostgreSQL transaction. `/fish` remains unavailable.


## Fishing selected direct Book pending outcome

**Implementation finding — CONFIRMED**

The selected unmodified cast already has a deterministic Book identity preview,
but its non-Fish staging child correctly rejects Book as a stack payload. Treating
this as an undifferentiated failed non-Fish draw obscures a valid RNG outcome.

**Final decision**

Return a typed `DirectBookPending { candidate }` result when the operation's
baseline CatchBranch and TreasureResult select a direct Enchant Book. Both
Starter Basic and ordinary unmodified cast owners preserve the same pinned
candidate on replay and deliberately stage no Book ItemInstance, successful
progression or Rod wear until the dedicated Book delivery writer exists.
Any unrelated non-Fish error continues to propagate, not become a Book.

This is an in-transaction, uncommittable resolver state, not a delivered or
claimable outcome. Book identity, XP and Rod consequences must be composed under
one complete operation and audit/outbox boundary before enabling `/fish`.


## Fishing Unbreaking X owner composition

Branch: feat/fishing-unbreaking-x-owner

### 1. Unbreaking X is branch-neutral but durability-active

**Normative alignment — CONFIRMED**

The frozen Level X Rod policy assigns Unbreaking exactly a 20% chance to ignore the
one ordinary durability event. It does not alter Fish/Junk/Treasure branch weights,
Fish identity, capability or line-break probability. The manual Fishing RNG owner
already reserves the independent `UnbreakingOrdinaryWear` 1,000,000-PPM domain,
and the durability policy explicitly says Unbreaking never prevents line-break
destruction.

**Final decision**

Permit a narrow baseline path only when the locked Rod is ordinary, non-Gold, has
exactly one embedded enchant, that enchant is Unbreaking at its canonical Level X,
and no bait was consumed. Reuse the canonical baseline branch/Fish/capability kernels
because Unbreaking cannot affect them. Convert the frozen exact 1/5 probability to
200,000 PPM only after proving exact divisibility by the versioned manual Fishing
PPM scale, then compare the independent pinned draw using `draw < chance`.

For a line break, do not sample or consult Unbreaking; stage the existing line-break
destruction receipt. For every other completed attempt, pass the exact prevention
result to the operation-keyed Rod durability child. Replay returns the same receipt,
and rollback removes the provisional Rod mutation/event.

### 2. Level X cannot be extrapolated downward

**Safety finding — CONFIRMED**

The scalar policy is explicitly a final-Level-X contract. It does not freeze an
interpolation formula for Levels I-IX. Gold Rod also changes Treasure branch weight,
so combining Gold with Unbreaking X would no longer be the baseline distribution.

**Final decision**

Unbreaking I-IX, Gold Rod + Unbreaking X, additional Rod enchants and active bait
all fail closed in this slice. Do not infer a per-level prevention curve or bypass
the shared modifier/cap composer. This durability composition remains rollback-only;
it does not finalize the cast, settle Mending, resolve over-cap catch/escape or
enable `/fish`.


## Fishing Unbreaking X selected outcome

Branch: feat/fishing-unbreaking-x-outcome

**Normative alignment — CONFIRMED**

Unbreaking X changes only the one ordinary durability event. It does not alter
the baseline branch table, Fish identity, capability, Treasure category or
successful-progression tables. The previous slice already proves the exact
operation-pinned 20% prevention draw and line-break override.

**Final decision**

Compose the actual selected baseline branch under the same transaction for the
exact Unbreaking-X-only loadout. Landed Fish receives its unique FishInstance,
canonical successful Account XP/Fishing AEXP and the operation-keyed durability
receipt. Junk/non-book Treasure receives its canonical payload/progression and
the same durability child. Line break stages only Rod destruction. A survived
over-cap Fish remains catch/escape-pending and a direct Book remains identity-only
until their separate unresolved owners are complete.

Same-operation repeated staging must replay all child receipts. Rollback removes
Fish/payload delivery, progression events and Rod wear together. This still grants
no transaction commit or Discord `/fish` exposure.


## Fishing Strengthen I-X selected outcome

Branch: feat/fishing-strengthen-owner

### 1. Strengthen is branch-neutral and fully defined for I-X

**Normative alignment — CONFIRMED**

The capability kernel already freezes Strengthen at +4% effective line strength
per canonical level I-X and evaluates the multiplier as exact rational arithmetic.
Strengthen changes neither Fish/Junk/Treasure branch weights nor Fish
species/variant/weight identity. It changes only the capability ratio that later
feeds line-break and over-cap catch policy.

**Final decision**

For a locked ordinary non-Gold Rod with exactly one embedded Strengthen enchant
at level I-X and no consumed bait, retain the canonical baseline branch and Fish
candidate RNG domains. Compute capability with
`manual_fishing_line_strength(..., Some(level), false)`, then preserve the
existing line-break-first stage. Non-Fish branches bypass capability as before.

### 2. Selected outcomes preserve baseline settlement and fail closed on combinations

**Safety boundary — CONFIRMED**

Ordinary wear itself is unchanged by Strengthen. Gold Rod changes branch odds,
and any additional Rod enchant or active bait could change another stage that
requires shared modifier composition.

**Final decision**

Landed Fish and Junk/non-book Treasure may reuse their existing unique
asset/progression children and the operation-keyed ordinary Rod wear receipt.
Line break stages only destruction with no successful XP. Survived over-cap Fish
remains unresolved catch/escape, and direct Book remains identity-only.
Gold + Strengthen, Strengthen plus another enchant, and bait combinations fail
closed. Replays must return the same child receipts and rollback removes all
provisional effects. No cast commit or `/fish` exposure is authorized.


## Fishing Bait Rack-only selected outcome

Branch: feat/fishing-bait-rack-owner

### 1. Capacity-only Bait Rack does not change catch semantics when no bait is consumed

**Normative alignment — CONFIRMED**

Bait Rack I-III owns only active bait-category capacity: the native three slots
become four, five or six. It does not change Fish/Junk/Treasure branch weights,
Fish identity, capability, line-break math, Treasure result weights or ordinary
Rod wear by itself.

**Final decision**

For a locked ordinary non-Gold Rod with exactly one Bait Rack enchant at canonical
Level I-III and zero consumed bait categories, retain the canonical baseline branch,
Fish candidate, capability and line-break kernels. The preflight's authoritative
Bait Rack capacity remains visible and validated, but capacity alone cannot become
a hidden catch modifier.

### 2. Selected outcomes reuse baseline settlement only in the zero-bait state

**Safety boundary — CONFIRMED**

Once any bait is actually consumed, its category-specific effect may alter quantity,
quality/species, Treasure branch weights or line safety. Gold Rod and any additional
Rod enchant likewise require their own composition rules.

**Final decision**

In the exact Bait-Rack-only / zero-consumed-bait state, landed Fish and
Junk/non-book Treasure may reuse existing unique asset/progression children plus
the one operation-keyed ordinary Rod durability event. Line break stages only Rod
destruction, survived over-cap Fish remains catch/escape-pending, and direct Book
remains identity-only. Gold Rod, consumed bait, or an additional Rod enchant fails
closed rather than borrowing baseline authority. Replay and rollback preserve the
same transaction guarantees, and this still does not authorize cast commit or
Discord `/fish`.


## Fishing Multicatch I-X selected outcome

Branch: feat/fishing-multicatch-owner

### 1. Quantity uses the dedicated pinned PPM domain and independent Fish slots

**Owner correction — CONFIRMED**

Multicatch Level L uses the owner-approved linear I-X curve: double 1.0% x L,
triple 0.30% x L, quadruple 0.10% x L and quintuple 0.025% x L, with the
remainder assigned to one fish. Every additional fish is an independent full
FishInstance roll in the same area, and the shared maximum is five fish.

**Final decision**

Resolve one `MulticatchCount` bucket from the existing
`fishing.manual.v1.multicatch_count` semantic PPM domain. For deterministic
v1 replay, assign contiguous intervals in the canonical enum order Single,
Double, Triple, Quadruple, Quintuple after first proving their integer PPM
weights sum exactly to 1,000,000. Each resulting fish slot 0..count-1 then uses
its already-frozen independent species/variant/weight/biological-noise domains.

The interval ordering is a versioned RNG implementation contract; changing it
would require a new policy/RNG version even though aggregate probabilities are
unchanged.

### 2. Capability uses aggregate CatchLoad, while settlement stays one cast

**Owner correction — CONFIRMED**

Multicatch changes quantity only. Capability must sum FishTension across every
candidate fish, successful Fishing AEXP sums landed fish rarity values but caps
at three times the base fish's AEXP, and a completed cast still owns exactly one
ordinary Rod durability event.

**Final decision**

For an ordinary non-Gold Rod with exactly one Multicatch I-X enchant and zero
consumed bait, keep baseline Fish/Junk/Treasure branch weights. On a Fish branch,
resolve all candidate identities first, sum their canonical scaled tensions,
then feed the aggregate ratio into the existing line-break-first capability
stage. A landed result delivers every unique FishInstance under its own fish-slot
mutation key, settles one successful progression receipt using the ordered rarity
vector, and stages one operation-keyed Rod wear receipt.

A line break delivers no fish and no successful XP while destroying the Rod.
A survived over-cap result remains catch/escape-pending. Junk and non-book
Treasure retain baseline settlement because Multicatch never applies to them;
direct Book remains identity-only. Gold Rod, consumed bait and additional Rod
enchants fail closed. The owner remains rollback-only and does not expose
`/fish`.


## Fishing Multi Treasure I-X selected outcome

Branch: feat/fishing-multi-treasure-owner

### 1. Book and non-book Treasure share one pinned repetition count

**Owner correction — CONFIRMED**

Multi Treasure Level L uses double 0.60% x L and triple 0.15% x L, with the
remainder single. It preserves the already-selected outer Treasure category.
Each repeated payload is independently resolved; repeated Enchant Books
independently reroll pool, member and finished level rather than cloning slot 0.

**Final decision**

Expose the existing operation-pinned Multi Treasure count resolver so direct Book
handling and non-book payload handling use exactly the same
`fishing.manual.v1.multi_treasure_count` result. Keep the existing stable v1
Single/Double/Triple interval order. Non-book categories continue to use their
per-treasure-slot payload domains. If the outer category is Enchant Book, resolve
one independent `(pool, enchant, level)` candidate for every slot 0..count-1.

### 2. Quantity changes only the Treasure branch and still owns one cast settlement

**Normative alignment — CONFIRMED**

Multi Treasure does not alter Fish/Junk/Treasure branch weights, Fish identity,
Fish capability or ordinary Rod durability. Successful Treasure Activity EXP is
5 base AEXP per landed result with the already-frozen 10-AEXP cast cap, while a
completed cast still has one ordinary Rod durability event.

**Final decision**

For an ordinary non-Gold Rod with exactly one Multi Treasure I-X enchant and zero
consumed bait, retain the baseline outer branch. Fish remains one FishInstance;
Junk remains one Junk result. A non-book Treasure may deliver one to three
independently rerolled payloads, then settle one progression receipt using the
landed payload count and one operation-keyed ordinary Rod wear receipt.

Direct Enchant Books remain identity-only because finished Book ItemInstance
persistence/delivery is still absent. The owner therefore returns all independently
rerolled Book candidates without issuing Book assets, progression or Rod wear.
Line-break/over-cap behavior on a Fish branch remains the baseline ordered
capability path. Gold Rod, consumed bait and additional enchants fail closed.
No cast commit or Discord `/fish` exposure is authorized.


## Fishing SharpHook I-X selected-outcome owner

### 1. SharpHook modifies only post-line-break over-cap catch chance

**Normative alignment — CONFIRMED**

The frozen SharpHook formula is
`clamp(0.85 - 0.25 × (R - 1) + 0.02 × level, 0.15, 0.95)`
for Levels I-X. It does not alter catch-branch weights, Fish identity, Rod line
strength, line-break probability, successful progression or ordinary Rod wear.

**Final decision**

For an ordinary non-Gold Rod with exactly one SharpHook I-X enchant and no consumed
bait, reuse baseline branch/Fish resolution and the existing exact capability plus
line-break owners. Only the over-cap catch-chance field is recomputed with
`preview_over_cap_catch_chance(ratio, Some(level))`. Within-capability Fish,
Junk/non-book Treasure, Direct-Book pending identity and the one operation-keyed
Rod event keep their existing owners.

### 2. Exact rational catch chance remains pending until RNG mapping is frozen

**Unresolved boundary — CONFIRMED**

The over-cap policy returns reduced rational probabilities whose denominators are not
guaranteed to map exactly onto the existing 1,000,000-PPM `OverCapCatch` domain.
No canonical floor/ceil/nearest conversion or alternate weighted-domain rule is frozen.

**Final decision**

After a SharpHook over-cap Fish survives line break, return the exact
`OverCapCatchChancePolicy` with the pending line stage. Do not round or sample it.
A line break still stages only Rod destruction; within-capability Fish and non-Fish
outcomes can stage existing rollback-only asset/XP/wear children. Gold, bait and
additional enchants fail closed. This slice does not authorize `/fish`.


## Fishing Sturdy Bait selected-outcome owner

### 1. Sturdy Bait is branch-neutral and changes only physical safety

**Normative alignment — CONFIRMED**

The canonical Sturdy Bait effect is x1.10 effective line strength and x0.90 final
line-break chance. It does not alter Fish/Junk/Treasure branch weights, Fish species,
variant, numeric identity, over-cap catch chance, progression or ordinary Rod wear.
The existing capability kernel already owns the exact 11/10 strength factor, and the
versioned line-break numeric kernel already applies 9/10 before half-up PPM rounding.

**Final decision**

Permit a narrow stateful path only when the locked Rod is ordinary and non-Gold,
has no embedded enchants, and the bait settlement proves exactly one consumed bait
category whose canonical bait is Sturdy. Auto-detached missing selections have no
gameplay effect and do not invalidate the path; any second consumed bait does.
Reuse baseline branch and Fish identity, compute capability with Sturdy active,
then revalidate and resolve the same pinned LineBreak PPM domain using the Sturdy
line-break preview.

### 2. Bait consumption remains in the same rollback-owned cast transaction

**Lifecycle finding — CONFIRMED**

The pending cast settles active bait before outcome resolution and records the
one-unit stack decrement plus settlement event in the same PostgreSQL transaction.
Sturdy therefore cannot be resolved safely from an adapter-provided boolean.

**Final decision**

Derive Sturdy activation only from the locked settlement receipt. A landed Fish or
non-Fish result may stage the existing asset/XP and single operation-keyed Rod wear
children; a line break stages only Rod destruction; a survived over-cap Fish remains
pending the unresolved catch/escape mapping. Direct Book stays identity-only. On
rollback, the Sturdy unit, Rod state, asset/progression events and operation remain
unchanged outside the transaction. This does not authorize `/fish`.


## Fishing School Bait selected-outcome owner

### 1. School Bait has an exact independent quantity proc

**Normative alignment — CONFIRMED**

School Bait applies only after a Fish branch, has frozen proc probability 2/25,
adds exactly one same-area fish when triggered, is non-recursive, and remains
under the shared five-fish ceiling. It does not alter branch weights, species
weights, Fish numeric distributions, line strength, line-break chance, over-cap
catch chance or Rod wear. Its reserved `SchoolBaitProc` manual Fishing RNG domain
is a 1,000,000-PPM bucket, and 2/25 maps exactly to 80,000 PPM.

**Final decision**

For an ordinary non-Gold Rod with no embedded enchants and exactly one consumed
School Bait category, keep the baseline CatchBranch draw. Only if that branch is
Fish, compare the operation-pinned SchoolBaitProc bucket with the exact 80,000
threshold and feed Triggered/NotTriggered into the existing School quantity
policy starting from one baseline fish. Resolve every resulting fish slot
independently using the normal same-area FishInstance domains.

### 2. Aggregate capability and progression are cast-level, not per extra fish

**Lifecycle finding — CONFIRMED**

The physical CatchLoad must include every fish in a multi-fish result, while the
Rod still receives exactly one durability event for the cast attempt. Successful
Fishing progression already accepts the full landed-rarity list and settles one
Account-XP/activity receipt.

**Final decision**

Sum all one-or-two School-result Fish tensions through the existing multi-fish
capability kernel before line-break resolution. On landed success, deliver every
FishInstance first, then settle one successful progression receipt from all landed
rarities and one operation-keyed Rod wear event. On line break, stage only Rod
destruction; on survived over-cap, keep catch/escape pending. Non-Fish branches do
not sample SchoolBaitProc and follow their existing payload/XP/wear path. Direct
Book remains identity-only. Bait consumption, output, progression and Rod state
share the same rollback-owned transaction. This does not authorize `/fish`.

School Bait combined with Multicatch remains outside this slice because the existing
quantity policy intentionally does not freeze ordering between those independent
stages; no ordering is inferred here.


## Fishing Lure X selected-outcome composition

Branch: feat/fishing-lure-x-owner

### 1. Lure X uses the existing shared action-speed owner and leaves catch identity unchanged

**Normative alignment — CONFIRMED**

The canonical Fishing Rod table freezes Lure X at +15% fishing action-speed rating and explicitly
places it in the shared speed bucket. The shared manual Mine/Fish speed policy already owns additive
composition, the +33.33% cap, half-up millisecond rounding and the 7.5-second cooldown floor. Lure
does not alter branch weights, Fish identity, capability, over-cap chance or Rod durability.

**Final decision**

For a locked ordinary non-Gold Rod whose only embedded enchant is canonical Lure X and whose cast
consumed no bait, reuse the baseline branch/Fish/capability/Rod children. Feed the exact 15/100
speed bonus into the existing shared action-speed owner; the single-source result is 8,696 ms and
does not hit either the shared cap or floor. Carry that cooldown preview alongside every selected
outcome variant so later command/cooldown wiring cannot reinterpret Lure as a direct duration
multiplier.

### 2. No downward Lure curve or combined speed policy is inferred

**Safety finding — CONFIRMED**

The current scalar Fishing policy freezes only the final Level-X Lure value. It does not define
Levels I-IX, and Gold Rod/Event/Partner speed sources share the same cap bucket rather than
multiplying independently.

**Final decision**

Reject Lure I-IX, Gold Rod + Lure X, active bait and additional enchant combinations in this slice.
The result remains rollback-only: cooldown persistence, terminal operation result/outbox and live
`/fish` stay unavailable until the complete lifecycle is composed.


## Fishing Treasure X selected-outcome owner

Branch: feat/fishing-treasure-x-owner

### 1. Standalone Treasure X has an exact branch-normalization contract

**Normative alignment — CONFIRMED**

The canonical Rod table freezes Treasure X at +80% relative Treasure-branch weight
and explicitly says it does not alter the internal within-Treasure result table.
The Master Spec also publishes standalone Treasure-X direct-book cadence, so the
isolated Treasure-X effect is a complete relative branch transformation rather
than a preview-only scalar awaiting another modifier.

**Final decision**

For an ordinary non-Gold Rod whose only embedded enchant is Treasure at its
canonical Level X and whose cast consumed no bait, apply the existing exact 9/5
Treasure relative multiplier to canonical base weights 176/17/7. Lift the three
ratios onto the common integer scale 5, producing exact weighted-sampling inputs
880/85/63 for Fish/Junk/Treasure on the already-versioned CatchBranch RNG domain.
Do not convert these to rounded percentages before sampling.

Fish identity, capability, line-break, internal Treasure-result weights,
successful progression and ordinary Rod wear remain owned by their existing
versioned children. Direct Enchant Book delivery and survived over-cap catch
remain explicitly pending.

### 2. Combined modifier and lower-level cases stay fail-closed

**Safety finding — CONFIRMED**

The shared Fishing modifier caps govern multi-source composition, and the current
scalar Rod policy freezes only the final Level-X Treasure value. No Levels I-IX
curve or Gold/Bait/Treasure-X cap ordering may be inferred from the standalone
contract.

**Final decision**

Reject Treasure I-IX, Gold Rod + Treasure X, active bait and any additional Rod
enchant in this slice. Those states continue through the future shared capped
modifier owner. This selected-outcome path stays rollback-only and does not
authorize operation commit or Discord `/fish`.


## Fishing Luck of the Sea X pre-cap composition

Branch: feat/fishing-luck-sea-x-precap

### 1. The two scalar axes can be represented exactly before shared caps

**Normative alignment — CONFIRMED**

The canonical Level-X scalar policy freezes Luck of the Sea X at +60% relative
weight for Rare/Epic/Legendary/Mythic species and -30% relative Junk-branch
weight, both before immutable FishInstance creation. It does not alter Fish or
Treasure branch weights and does not define a lower-level curve.

**Final decision**

Expose exact pre-cap previews only. Junk uses factor 70/100; Fish/Treasure remain
1/1. Rare-or-better canonical area species rows use 160/100; Common/Uncommon
remain 1/1. Every area/species base weight is re-derived from the canonical pool,
so callers cannot inject fabricated rows. These rational forms intentionally
preserve the scalar policy without normalizing or drawing RNG.

### 2. No selected outcome until shared cap/normalization authority exists

**Safety finding — CONFIRMED**

Luck of the Sea changes both outer catch and inner species distributions, while
the broader Fishing design routes multi-source effects through shared modifier
caps. The current source does not freeze the final cap composition/ordering for
Gold Rod, bait, events and other simultaneous sources.

**Final decision**

Do not add a Luck-of-the-Sea selected-cast owner in this slice. Levels I-IX and
all final normalized weights remain fail-closed. The pre-cap previews are inputs
for the future shared modifier owner only and do not authorize assets, XP, Rod
wear, operation commit or Discord `/fish`.


## Fishing operation-domain contract

Branch: feat/fishing-operation-contract

### 1. Pinned Fishing RNG must belong to a Fishing operation

**Integrity finding — CONFIRMED**

Manual Fishing already treats the persisted operation RNG root as the only authority
for retry-stable draws, but the RNG lock previously validated only operation id,
player binding and PENDING state. A pending operation created for another domain
could therefore be passed into Fishing preflight and acquire Fishing semantic RNG
domains despite having unrelated request provenance.

**Final decision**

Version the internal manual-Fishing operation contract as kind
`MANUAL_FISHING_CAST`, policy version `1`. The RNG-context lock checks both
persisted fields while it owns the operation row, before exposing any typed Fishing
draw. Wrong kind or policy version fails closed with an explicit integrity error.
Existing player/state/RNG-root checks remain unchanged.

This is protocol hardening, not live command activation. It creates no operation,
does not commit it, changes no probability, and does not make a provisional cast
terminal. Future operation creation/finalization must use the same exported contract
rather than accepting adapter-defined kinds or versions.


## Fishing request-key operation resolver

Branch: feat/fishing-operation-resolver

### 1. External request idempotency now owns the operation root

**Integrity finding — CONFIRMED**

After binding manual Fishing RNG to `MANUAL_FISHING_CAST` v1, adapters still
could have hand-built the operation row, request hash and RNG root. That would
split idempotency provenance between application code and the Services-owned
Fishing transaction.

**Final decision**

Add a caller-transaction-owned operation resolver. The stable external request
key is unique retry identity; actor, bound player, operation kind/version and a
domain-separated request hash are independently validated. The v1 request hash
covers the selected canonical Fishing area using an explicit protocol byte, so
reusing one key for a different area or actor fails closed. The RNG root is
generated only when the operation row wins insertion and is never regenerated
when a matching PENDING request is resumed.

Player lookup does not take a later-domain lock; the existing Fishing preflight
retains authoritative operation -> player/progression -> Rod lock ownership.

### 2. COMMITTED replay waits for a typed Fishing terminal receipt

**Lifecycle finding — CONFIRMED**

There is not yet a complete terminal Fishing result schema because direct Book
delivery, over-cap catch/escape, Mending and combined shared-cap modifiers remain
unfinished. Returning an opaque `operations.result` JSON value would weaken
replay integrity and let the adapter interpret an unversioned payload.

**Final decision**

This resolver accepts only a matching PENDING operation. COMMITTED and other
terminal states return an explicit terminal error until the future lifecycle
owner can deserialize and validate a typed Fishing receipt. Operation creation
does not commit independently; preflight/settlement failure rolls the newly
inserted row back with the owning SQL transaction. This slice does not enable
`/fish`.


## Fishing request-owned preflight entrypoint

Branch: feat/fishing-request-owned-preflight

### 1. Adapter input ends at actor, request key and area

**Ownership finding — CONFIRMED**

The operation resolver now owns operation id, player binding, kind/version,
request hash and RNG root. Retaining a second public path where an adapter
chooses operation/player ids is useful for internal tests/child composition but
must not be the eventual application boundary.

**Final decision**

Add a higher-level pre-terminal entrypoint accepting only Discord actor,
external request key and canonical Fishing area plus a caller-owned SQL
transaction. It creates/resumes the canonical PENDING operation, then moves
that same transaction into the existing Fishing preflight/bait owner using the
resolved operation/player identities. A newly inserted operation therefore
rolls back automatically with any preflight error or explicit pending-owner
rollback; retry of an existing PENDING operation reuses the persisted RNG root.

The lower-level operation-id entrypoint remains available as an internal
composition/testing primitive. Neither entrypoint can commit a cast. Typed
COMMITTED replay, terminal result/audit/outbox and the Discord `/fish`
adapter remain later gates.


## Fishing Starter Basic terminal commit

Branch: feat/fishing-starter-terminal

### 1. One narrow path has all gameplay consequences required for terminal commit

**Lifecycle finding — CONFIRMED**

Starter Pool with Starter Basic and no active bait/enchant/Gold modifiers has no
line-break or ordinary Rod-wear consequence. Its actual operation-pinned baseline
branch is already authoritative. Fish has unique FishInstance delivery plus exact
successful progression; Junk and non-book Treasure have replay-safe stack delivery
plus exact successful progression. The remaining direct Enchant Book category still
lacks its unique Book ItemInstance persistence/delivery owner.

**Final decision**

Allow terminal commit only after the existing Starter Basic selected-outcome owner
returns Fish or non-book outcome. Convert those staged child receipts into a typed
`ManualFishingStarterBaseTerminalReceiptV1`; validate every child belongs to the
same operation/player, then insert one `fishing:cast:terminal` asset/audit event,
transition the operation PENDING -> COMMITTED with that typed JSON result, insert
one `fishing.cast.completed` outbox event, and commit the same SQL transaction.
Any failed terminal write rolls back output, progression, terminal event, operation
transition and outbox together.

### 2. Direct Book and every broader Fishing path stay non-terminal

**Safety finding — CONFIRMED**

A selected direct Enchant Book still has identity only, not an ItemInstance delivery.
Ordinary Rod paths also retain unresolved over-cap catch/Mending/combined-modifier
boundaries. Treating those outcomes as terminal would make result replay claim assets
or consequences that were never fully settled.

**Final decision**

A direct Book on the Starter Basic baseline returns a terminal-blocking error before
the operation transition. No other pending selected-outcome enum is accepted by this
terminal helper. This slice does not register Discord `/fish`; committed request-key
replay is a follow-up typed lifecycle step rather than exposing opaque operation JSON.


## Fishing typed COMMITTED request replay

Branch: feat/fishing-committed-replay

### 1. Request replay stops before gameplay state is re-entered

**Lifecycle finding — CONFIRMED**

The Starter Basic terminal slice introduced the first canonical typed manual-Fishing
operation result. Keeping the request resolver PENDING-only would force an adapter to
treat a successful retry as an error or re-open gameplay state after the original
transaction had already committed.

**Final decision**

Add a request-resolution result with two states: PENDING returns the canonical
operation identity for normal preflight, while COMMITTED accepts only the typed
`ManualFishingStarterBaseTerminalReceiptV1`. Before exposing a committed receipt,
validate actor, operation kind/version, request hash, operation id, persisted player
binding and requested area. Missing, malformed or internally mismatched result JSON
fails closed. Do not inspect current Rod/bait/progression state on a committed replay.

The existing PENDING-only operation helper remains available for lower-level preflight
composition and reports COMMITTED as terminal after successful typed decoding.

### 2. Adapter-safe replay owns transaction closure

**Ownership finding — CONFIRMED**

The application-facing request boundary already owns a caller-supplied transaction.
A committed retry must release its `FOR UPDATE` lock without entering Fishing
preflight or leaving transaction cleanup to the adapter.

**Final decision**

Expose a cast-request resolver returning either a transaction-owning pending cast or
the exact committed Starter Basic receipt. On COMMITTED replay, close the read/lock
transaction before returning the receipt. Regression coverage commits a real forced
Starter-Pool Fish outcome, retries by the original external request key, verifies
byte-equivalent typed replay, and proves no additional asset/progression/outbox
mutation is produced.

This does not generalize opaque COMMITTED JSON to future Fishing paths. A future
terminal receipt variant must be explicitly versioned and added to the decoder before
its request replay becomes valid. `/fish` remains disabled.


## Fishing unmodified ordinary terminal commit

Branch: feat/fishing-unmodified-ordinary-terminal

### 1. Fully resolved ordinary baseline outcomes can share the terminal boundary

**Lifecycle finding — CONFIRMED**

The no-modifier ordinary non-Gold Rod path already has an authoritative baseline
branch, Fish identity/capability/line-break sequence, successful progression,
replay-safe item delivery and an operation-keyed Rod durability receipt. For
within-capability/guaranteed Fish, Junk and non-book Treasure, no remaining
gameplay consequence is unresolved. A line break is also terminal: it destroys
the Rod and grants no successful Fishing XP.

**Final decision**

Permit terminal commit only for those resolved variants. Landed Fish and non-Fish
receipts persist the exact delivery/progression children plus the durable normal
Rod-wear receipt. Line-break receipts persist only the operation-keyed destruction
receipt. Child operation/player/area ownership and expected durability resolution
are validated before inserting the single terminal asset event, transitioning
PENDING -> COMMITTED, writing the typed operation result and adding the existing
`fishing.cast.completed` outbox row in the same PostgreSQL transaction.

The ordinary terminal receipt carries explicit kind
`UNMODIFIED_ORDINARY`. Request-key replay recognizes that tag, validates stored
operation/player/area provenance and returns the exact typed receipt without
re-entering Fishing state or applying a second Rod wear event.

### 2. Survived over-cap Fish and direct Book remain non-terminal

**Safety finding — CONFIRMED**

A survived over-cap line still lacks the approved exact rational catch/escape RNG
mapping. A direct Enchant Book still has identity only and lacks unique Book
ItemInstance delivery. Neither outcome has all economic/asset consequences needed
for a truthful committed result.

**Final decision**

Return a terminal-blocking error before operation transition for
`OverCapCatchPending` and `DirectBookPending`. This slice is restricted to an
ordinary non-Gold Rod with no bait or embedded enchants; Starter Basic retains its
existing receipt contract and Gold/combined modifiers remain outside this terminal
owner. This does not enable Discord `/fish`.


## Fishing Unbreaking X terminal commit

Branch: feat/fishing-unbreaking-x-terminal

### 1. Exact wear provenance belongs in the committed receipt

**Lifecycle finding — CONFIRMED**

The standalone Unbreaking-X-only owner already resolves the baseline catch,
physical Fish stage and one operation-keyed Rod consequence. For a normal
completed attempt, the exact frozen 1/5 prevention chance maps to the pinned
200,000-PPM wear domain; line-break destruction bypasses that draw entirely.
Landed Fish/Junk/non-book Treasure and line break therefore have no remaining
gameplay consequence in this narrow loadout.

**Final decision**

Add typed receipt kind `UNBREAKING_X`. Landed Fish/non-Fish outcomes persist
their delivery/progression children, the exact pinned wear preview and the
matching operation-keyed durability receipt. Receipt validation requires
20% == 200,000 PPM, `prevented == (draw < chance)`, and the durability
resolution's prevention flag to equal that pinned decision. A line-break
receipt contains only the operation-keyed destruction result and must use the
LineBreak resolution; it never consults Unbreaking or grants successful XP.

The existing terminal asset event, PENDING -> COMMITTED transition, operation
result and `fishing.cast.completed` outbox write remain one PostgreSQL
transaction. Request-key COMMITTED replay recognizes the explicit receipt tag,
validates operation/player/area provenance and never applies a second wear event.

### 2. Unresolved physical/asset outcomes still block terminal transition

**Safety finding — CONFIRMED**

A survived over-cap Fish still lacks the approved exact catch/escape RNG mapping,
and direct Enchant Book still lacks unique Book ItemInstance delivery. Unbreaking
does not resolve either dependency.

**Final decision**

Return a terminal-blocking error for `OverCapCatchPending` and
`DirectBookPending`. Only the exact ordinary non-Gold Rod + Unbreaking X-only
loadout may use this terminal owner; lower Unbreaking levels, Gold Rod, bait and
additional enchants remain fail-closed. This does not enable Discord `/fish`.


## Fishing Strengthen terminal commit

Branch: `feat/fishing-strengthen-terminal`

### 1. Fully resolved Strengthen-only outcomes may share the existing terminal boundary

**Lifecycle finding — CONFIRMED**

The exact Strengthen-I-X-only selected-outcome owner already keeps the canonical
baseline branch and Fish identity while changing only the authoritative physical
capability ratio through the frozen +4% line-strength-per-level rule. For
within-capability/guaranteed Fish, Junk, non-book Treasure and line break, all
asset, progression and ordinary Rod consequences are already resolved inside the
same PostgreSQL transaction.

**Final decision**

Add typed receipt kind `STRENGTHEN` and persist the exact validated Strengthen
level that governed capability. Landed Fish/non-Fish receipts retain the existing
delivery/progression children and operation-keyed ordinary durability receipt;
line break retains only the matching destruction receipt. Child
operation/player/area ownership and the expected no-Unbreaking durability
resolution are validated before the single terminal event, PENDING -> COMMITTED
operation result and `fishing.cast.completed` outbox row are written atomically.

Request-key COMMITTED replay recognizes the Strengthen receipt, validates stored
operation/player/area provenance and returns the exact committed result without
re-entering preflight or applying a second Rod event.

### 2. Strengthen does not resolve the shared over-cap or Book blockers

**Safety finding — CONFIRMED**

A survived over-cap Fish still lacks the approved exact rational catch/escape RNG
mapping, and a direct Enchant Book still lacks unique Book ItemInstance delivery.
Strengthen changes neither dependency.

**Final decision**

Return a terminal-blocking error for `OverCapCatchPending` and
`DirectBookPending`. The terminal owner remains restricted to one ordinary
non-Gold Rod with exactly one Strengthen I-X enchant and no consumed bait. Gold,
additional enchants and combined modifier/cap cases remain fail-closed. This does
not enable Discord `/fish`.


## Fishing SharpHook terminal commit

Branch: `feat/fishing-sharp-hook-terminal`

### 1. Resolved SharpHook-only outcomes may cross the terminal boundary

**Lifecycle finding — CONFIRMED**

The exact SharpHook-I-X-only owner changes only post-line-break catch chance for an
over-cap Fish. It does not alter branch weights, Fish identity, line strength,
line-break probability, successful progression or ordinary Rod wear. Therefore a
within-capability/guaranteed Fish, Junk, non-book Treasure or line break has no
remaining gameplay consequence once its selected outcome is staged.

**Final decision**

Add typed receipt kind `SHARP_HOOK` and persist the exact validated SharpHook
level. Landed Fish/non-Fish receipts retain their existing delivery/progression
children and operation-keyed ordinary durability receipt; line break retains only
the matching destruction receipt. Validate child operation/player/area ownership,
SharpHook I-X bounds and the expected no-Unbreaking durability resolution before
writing the single terminal asset event, PENDING -> COMMITTED operation result and
`fishing.cast.completed` outbox row atomically.

Request-key COMMITTED replay recognizes the SharpHook receipt and returns the exact
committed result without re-entering preflight or applying a second Rod event.

### 2. The unresolved over-cap catch mapping remains a hard terminal blocker

**Safety finding — CONFIRMED**

After an over-cap Fish survives line break, SharpHook produces an exact reduced
`OverCapCatchChancePolicy`. Its denominator is not guaranteed to map exactly onto
the existing 1,000,000-PPM catch RNG domain, and no canonical rounding or alternate
weighted-domain mapping is frozen. Direct Enchant Book still lacks unique Book
ItemInstance delivery.

**Final decision**

Return a terminal-blocking error for both `OverCapCatchPending` and
`DirectBookPending`. Do not round or sample the SharpHook catch chance in this
slice. The terminal owner remains restricted to one ordinary non-Gold Rod with
exactly one SharpHook I-X enchant and no consumed bait. Gold, additional enchants
and combined modifier/cap cases remain fail-closed. This does not enable Discord
`/fish`.


## Fishing Treasure X terminal commit

Branch: `feat/fishing-treasure-x-terminal`

### 1. Fully resolved Treasure-X-only outcomes may share the terminal boundary

**Lifecycle finding — CONFIRMED**

The exact Treasure-X-only selected-outcome owner changes only the outer
Fish/Junk/Treasure weighting using the already-frozen integer vector
`880:85:63`. It leaves Fish identity, physical capability, internal Treasure
payload resolution, successful progression and ordinary Rod durability with
their existing owners.

**Final decision**

Add typed receipt kind `TREASURE_X`. The receipt kind itself is exact policy
provenance because lower Treasure levels are rejected before selection. Landed
Fish/non-Fish receipts retain their existing delivery/progression children and
operation-keyed ordinary durability receipt; line break retains only the matching
destruction receipt. Validate child operation/player/area ownership and the
expected no-Unbreaking durability resolution before writing the single terminal
asset event, PENDING -> COMMITTED operation result and
`fishing.cast.completed` outbox row atomically.

Request-key COMMITTED replay recognizes `TREASURE_X`, validates stored
operation/player/area provenance and returns the exact committed receipt without
re-entering branch selection or applying a second Rod event.

### 2. Treasure X does not resolve shared over-cap or Book blockers

**Safety finding — CONFIRMED**

Treasure X changes branch frequency but not the unresolved catch/escape mapping
after an over-cap Fish survives line break. A direct Enchant Book still lacks the
unique Book ItemInstance delivery lifecycle.

**Final decision**

Return a terminal-blocking error for `OverCapCatchPending` and
`DirectBookPending`. The terminal owner remains restricted to one ordinary
non-Gold Rod with exactly Treasure X, no consumed bait and no additional enchants.
Treasure I-IX, Gold and combined modifier/cap cases remain fail-closed. This does
not enable Discord `/fish`.


## Fishing resolved modifier terminalization wave

Branch: `feat/fishing-terminal-expansion-wave`

### 1. Five already-resolved owners now share one explicit terminal contract

**Lifecycle finding — CONFIRMED**

Bait Rack I-III, Multicatch I-X, Multi Treasure I-X, Sturdy Bait and School Bait
already own their exact narrow selected-outcome semantics. For Fish/Junk/non-book
Treasure and line break, each owner has complete output, progression and one
operation-keyed ordinary Rod consequence inside the same PostgreSQL transaction.
None of these paths needs the unresolved over-cap catch/escape mapping or unique
Enchant Book ItemInstance writer for those resolved outcomes.

**Final decision**

Add typed terminal receipt kinds `BAIT_RACK`, `MULTICATCH`,
`MULTI_TREASURE`, `STURDY_BAIT` and `SCHOOL_BAIT`. Reuse one validated
modifier-terminal outcome shape for delivered Fish collections, non-Fish
delivery/progression and line-break destruction. Persist one terminal asset event,
the PENDING -> COMMITTED operation result and `fishing.cast.completed` outbox
row in the owning transaction.

Bait Rack persists its exact I-III level. Multicatch persists the exact I-X level
and, on Fish/line-break branches, the operation-pinned PPM count receipt; terminal
validation recomputes the canonical per-level bucket interval and rejects any
draw/outcome/count mismatch. Multi Treasure persists its exact I-X level and the
already-delivered independent payload receipts. Request-key COMMITTED replay
deserializes the typed receipt and returns it without re-entering RNG or applying
a second Rod mutation.

### 2. Consumed-bait terminal receipts must prove the exact inventory mutation

**Integrity finding — CONFIRMED**

Sturdy and School owners consume one authoritative active bait unit during
preflight in the same transaction. A committed cast must therefore preserve more
than a boolean "bait active" flag; otherwise replay/audit would lose the exact
stack-consumption provenance that governed the outcome.

**Final decision**

Sturdy and School terminal receipts embed the authoritative
`FishingBaitCastSettlementReceipt`. Validation ties it to the same
operation/player, requires exactly the expected consumed bait category, verifies
the canonical mutation key, ItemDefinition key/version, one-unit quantity and
before/after stack counts, and reconciles any auto-detached missing selections
with the settlement plan.

School Fish/line-break receipts also persist the exact 80,000-PPM quantity draw
and recompute the canonical one-or-two-fish result before commit. Non-Fish School
outcomes persist no quantity draw because the School proc is intentionally not
sampled there. Request-key replay cannot consume another bait unit or reroll the
School proc.

### 3. Existing unresolved boundaries remain hard blockers

**Safety finding — CONFIRMED**

A survived over-cap Fish still lacks the approved exact catch/escape RNG mapping,
and direct Enchant Book outcomes still lack unique Book ItemInstance delivery.
Multi Treasure may resolve multiple independent Book identities, but identity
alone is still not issuance. Lure X additionally has an exact cooldown projection
without an authoritative persisted cooldown owner.

**Final decision**

Every wave owner returns a terminal-blocking error for survived over-cap Fish and
direct Book outcomes before operation transition. Repeated Multi Treasure Books
remain pending as a set. Gold Rod, consumed-bait/enchant combinations outside each
exact owner and additional modifiers remain fail-closed.

Lure X is deliberately excluded from this wave until cooldown persistence has an
authoritative lifecycle owner; no terminal receipt may silently treat its pure
8,696 ms projection as persisted state. Discord `/fish` remains unavailable.


## Fishing direct Finished Enchant Book terminal wave

Branch: `feat/fishing-direct-book-terminal-wave`

### 1. Direct Fishing Books are unique ItemInstances, not stack placeholders

**Asset-model finding — CONFIRMED**

The frozen Fishing Book RNG already resolves one exact canonical enchant and
finished level, and prior deviations explicitly require the eventual reward to be
a unique Book ItemInstance. Treating the result as a stack would erase the
`(enchant, level)` identity required by the existing enchant-application
lifecycle.

**Final decision**

Add versioned non-stackable ItemDefinition `enchant.book.finished` and immutable
typed child state `item_instance_finished_enchant_books(item_instance_id,
enchant_key, level)`. Fishing issuance stores pool/treasure-slot data only as
audit provenance; the reusable Book asset identity is exactly enchant + level.

Fishing-created Books are owned unique assets but transfer/liquidation/discard
flags remain fail-closed in this slice. No Market/NPC/discard authority is inferred
from the existence of the Book item.

### 2. Item Bag capacity must count unique items and overflow must preserve identity

**Storage-integrity finding — CONFIRMED**

Before this wave, Item Bag used-slot accounting counted stack rows but not unique
ItemInstances. Issuing Finished Books directly to Item Bag under that accounting
could exceed the configured slot cap. The existing pending-delivery schema also
restricted item-linked unique delivery to Catch Bag.

**Final decision**

Count every ItemInstance located in Item Bag as one slot in both read snapshots
and transactional capacity checks. Allow item-linked pending delivery to target
Item Bag. A generic operation-keyed unique Item Bag delivery primitive creates the
exact ItemInstance once, places it directly in Item Bag when capacity exists, or
preserves the same identity in TEMP_OVERFLOW with a PENDING delivery when full.

Pending unique Item Bag delivery is FIFO claimable by an explicit operation. Claim
moves the existing ItemInstance rather than minting a replacement and is
request/operation replay-safe. To bound TEMP_OVERFLOW without inventing a queue
size policy, a new unique issuance is rejected while an older operation still owns
an unresolved unique Item Bag delivery; one operation may still create multiple
pending unique items atomically, which is required for Multi Treasure.

### 3. Direct Book becomes a successful Treasure terminal outcome

**Lifecycle finding — CONFIRMED**

Once unique Book issuance exists, the earlier terminal blocker is no longer an
asset gap. Direct Book is still an already-selected Treasure result, so successful
Fishing progression uses the existing Treasure base-AEXP policy with landed count
equal to the number of Books issued. Normal Rod durability/bait consequences stay
owned by each existing narrow selected-outcome path.

**Final decision**

Add Book variants to Starter Basic, ordinary, Unbreaking X, Strengthen, SharpHook,
Treasure X and the shared modifier-terminal outcome. Bait Rack, Multicatch, Sturdy
Bait and School Bait issue exactly one Book when their selected Treasure result is
Book. Multi Treasure may issue the already-frozen 1-3 independently rerolled Book
candidates as separate unique ItemInstances with contiguous treasure-slot
provenance.

Terminal validation requires non-empty Book delivery, canonical pool membership
and non-zero weighted finished level, contiguous slots beginning at zero, exact
Book ItemDefinition/version, operation/player ownership, pending linkage
consistency, and Treasure AEXP computed from the number of delivered Books.
Existing durability, Unbreaking wear, bait-settlement and operation provenance
validation remains in force. Request-key COMMITTED replay returns the same typed
Book ItemInstance IDs and never reruns Book RNG, issuance, bait consumption,
progression or Rod wear.

### 4. The wave does not authorize Lure terminalization or over-cap catch RNG

**Safety finding — CONFIRMED**

Lure X still has only an exact 8,696 ms cooldown projection and no authoritative
persisted cooldown owner. A survived over-cap Fish still lacks the approved exact
catch/escape RNG mapping. Neither dependency is related to Finished Book issuance.

**Final decision**

Keep Lure X Book staging pre-terminal together with the rest of Lure X until
cooldown persistence is owned. Keep survived over-cap Fish pre-terminal across all
owners. Gold Rod, Luck-of-the-Sea cap composition and unsupported combined
modifier paths remain fail-closed. Discord `/fish` remains unavailable.


## Fishing service-owned terminal router

Branch: `feat/fishing-terminal-router`

### 1. Terminal-route selection is Services authority, not adapter authority

**Integration finding — CONFIRMED**

The individual narrow terminal owners are now typed, replay-safe and independently validated, but a
caller that has to choose `commit_strengthen_v1`, `commit_sharp_hook_v1`, bait-specific commit
methods, or the baseline owner still has enough authority to route authoritative locked state through
the wrong lifecycle by application mistake.

**Final decision**

Add a service-owned route classifier on `PendingManualFishingCastV1`. It derives only from the
already-locked Rod kind/tier, canonical embedded-enchant snapshot, target area and actual bait
settlement receipt. The supported matrix is exactly the terminal owners already implemented:
Starter Basic, unmodified ordinary, Unbreaking X, Strengthen I-X, SharpHook I-X, Treasure X,
Bait Rack I-III, Multicatch I-X, Multi Treasure I-X, Sturdy Bait and School Bait.

The classifier accepts no caller-supplied route or modifier flags. It also cross-checks consumed-bait
count against the actual consumed entries before routing.

### 2. Unsupported modifier states remain fail-closed at the router

**Safety finding — CONFIRMED**

A unified dispatcher must not turn broad pre-cap policy helpers into gameplay authorization.

**Final decision**

Gold Rod, Quality/Rare/Treasure bait, Lure, Mending, Luck/Luck-of-the-Sea, multiple consumed baits,
multiple embedded enchants and every other currently unsupported combination return no supported
terminal route. Existing narrow owners still perform their own exact-loadout validation after routing,
so the router is not a bypass. Survived over-cap Fish continues to fail inside the selected terminal
owner and rolls the transaction back.

No shared-cap normalization, cooldown persistence, Mending trigger/order or over-cap catch RNG
conversion is introduced by this slice.

### 3. Request resolution and terminal commit have one adapter-safe entrypoint

**Ownership finding — CONFIRMED**

The existing request resolver correctly returns either a PENDING transaction owner or one of the
typed COMMITTED receipts, but making the adapter branch across those receipt kinds and then choose a
PENDING commit owner duplicates service protocol knowledge.

**Final decision**

Add `commit_supported_manual_fishing_cast_request_v1(tx, actor, request_key, area)`. For PENDING
work it invokes the service-owned route and corresponding terminal owner. For COMMITTED work it maps
the already-validated typed replay receipt into the same supported-terminal receipt enum without
re-entering preflight, RNG, assets, progression, bait consumption or Rod mutation.

A route failure consumes/drops the pending owner without commit, so provisional first-area unlock,
bait settlement and all child mutations roll back with the transaction.

### 4. This integration boundary still does not activate Discord `/fish`

**Lifecycle finding — CONFIRMED**

The router covers only already-authorized narrow lifecycles. It does not resolve the remaining
general-cast blockers.

**Final decision**

Keep Discord `/fish` unavailable. The next live-command gate still requires authoritative handling
for every reachable production state, including the unresolved over-cap catch RNG mapping, Lure
cooldown persistence, manual Mending lifecycle and shared modifier-cap composition.

## Rust 1.100.1 toolchain and direct-dependency refresh

**Decision — owner-approved modernization**

Rust stable was verified as 1.100.1 (2026-11-25) from the official channel manifest. The toolchain,
workspace `rust-version`, and CI are moved to 1.100.1. Direct pins were refreshed to the latest
stable releases: anyhow 1.0.105, blake3 1.8.9, serde_json 1.0.154, sha2 0.11.3, sqlx 0.9.1,
thiserror 2.0.21, tokio 1.54.1, uuid 1.29.3. `Swatinem/rust-cache` moves to v2.9.3. `Cargo.lock` is
now tracked and CI uses `--locked`, so builds are reproducible. No gameplay, schema, or RNG change.

**Open finding — UNRESOLVED (needs owner decision)**

`cargo audit` reports advisories only through `serenity 0.12.5 -> tokio-tungstenite 0.21 ->
rustls 0.22.4 / rustls-webpki 0.102.8` (RUSTSEC-2026-0346/0349/0049/0098/0099/0104/0382), plus
`chrono` flagged unmaintained (RUSTSEC-2026-0543, no fix). No stable serenity release newer than
0.12.5 exists. Replacing the Discord client library is a material architecture change and is not
mixed into this slice.

## Over-cap catch roll kernel (owner decision 2026-12-06)

**Decision — owner-approved, supersedes the earlier UNRESOLVED rational-to-PPM finding**

After an over-cap candidate survives the line-break roll, its exact rational catch chance is
converted to a canonical PPM threshold by `round_half_up(numerator × 1,000,000 / denominator)`.
The catch/escape roll uses the existing independent `fishing.manual.v1.over_cap_catch` RNG domain;
the candidate lands iff `draw_ppm < chance_ppm` (same exclusive convention as line break), so a
0 PPM chance never lands.

**Implementation**

`OverCapCatchChancePolicy::probability_ppm` and `resolve_over_cap_catch_roll_v1` are checked-integer
pure functions with boundary, tie-rounding, overflow and draw-range tests. This slice adds no
persistence, wiring or live exposure: the terminal routes still treat `OverCapCatchPending` as
unsupported, so `/fish` stays unavailable until the stage/terminal owners consume this kernel and the
remaining blockers (Lure cooldown, Mending, modifier registry) are closed.

## Unmodified ordinary route consumes the over-cap catch roll

**Decision — builds on the owner-approved over-cap mapping**

For the zero-modifier ordinary Rod route only, a Fish that survives the line-break roll now draws the
independent `OverCapCatch` PPM bucket and resolves with `resolve_over_cap_catch_roll_v1`.
A landed result stages the same Fish delivery, successful progression and single Rod wear event as an
in-capability catch. An escape stages only the single operation-keyed Rod wear event: no Fish, no XP,
no AEXP. The terminal receipt gains an additive `OVER_CAP_ESCAPED` branch (JSON-tagged, no schema
change); COMMITTED replay returns the stored receipt without rerolling or rewearing.

**Still not exposed**

The eleven modifier routes still treat `OverCapCatchPending` as unsupported, and `/fish` stays
unavailable until Lure cooldown, Mending and shared modifier composition are authoritative.
Verification: local unit/policy tests and clippy; the PostgreSQL staging/replay test runs in CI.

## Mending consumes only newly earned AEXP (owner decision 2026-12-06)

**Decision — owner-approved**

Mending automatically spends only the Activity EXP earned by the current action, before the remainder
is credited to the pool (5 AEXP per durability manually, 8 for automation). It never consumes
previously accumulated AEXP and never restores destroyed equipment.

**Implementation**

`resolve_mending_from_new_aexp` is a pure checked-integer function:
`restored = min(missing_durability, floor(new_aexp / rate))`, `consumed = restored × rate`,
`credited = new_aexp − consumed`. Only whole durability points are bought; the sub-rate remainder is
credited, never discarded. Fail-closed on negative inputs, Pickaxe `NUKE_BURNOUT` and unsupported
automation slots. No persistence or live wiring is added: the stateful Fishing Mending trigger
(item lookup, durability writer, AEXP settlement ordering) remains a separate slice, so `/fish`
stays unavailable.

## Creation Roll generation mapping (owner decision 2026-12-06)

**Decision — owner-approved, closes the earlier "distribution/quantization not frozen" blocker**

A Creation Roll is a discrete uniform value `q ∈ (0, 1]` with resolution 10⁻⁶:
`q = (draw + 1) / 1,000,000` for a uniform draw in `0..1,000,000`. `q` is never 0 and can equal 1.

**Implementation**

`CreationRoll::from_uniform_ppm_draw` performs only this exact mapping and reduces to the canonical
lowest-terms rational (e.g. draw 499,999 → 1/2). It adds no RNG domain, persistence or Forge
lifecycle: the operation-pinned RNG domain label and the Forge settlement that consumes the roll
remain part of the unfinished Forge slice, so no live Forge exposure results.

## Linear per-level Fishing enchant scalars (owner decision 2026-12-06)

**Decision — owner-approved**

Unbreaking, Lure, Treasure and Luck of the Sea scale linearly with level I–X: Unbreaking 2% ignore
chance, Lure 1.5% action speed, Treasure +8% relative branch weight, and Luck of the Sea +6%
rare-or-better weight with −3% Junk weight, each per level.

**Implementation**

`fishing_rod_linear_level_policy` derives per-mille values from the frozen Level X scalar
(`percent_at_X × level`), so Level X is reproduced exactly and no second numeric source exists.
Levels outside I–X, Luck (not in the approved list) and dedicated-policy enchants fail closed.
These are pre-cap, pre-normalization scalars only: composition, caps and weight normalization belong
to the Modifier Registry slice (blocked on the caps in the Master Spec), so no route or `/fish`
exposure results.

## Mosaic refund policy (owner decision 2026-12-06)

**Decision — owner-approved, supersedes the earlier UNRESOLVED Mosaic cap-semantics finding**

Each eligible ordinary material unit is refunded independently with probability `1% × level`,
capped at 10%. The cap therefore bounds the per-unit probability, not the refunded amount.
Eligibility (ordinary material units only; never Money, EXP, books, Orbs, Runes, equipment or burned
fuel) and timing (after successful settlement) remain the frozen constraints of the Repair owner.

**Implementation**

`mosaic_refund_policy` returns the exact per-unit PPM (levels I–X, 10,000 PPM per level, max
100,000) and `resolve_mosaic_refund_units` counts units whose caller-supplied draw satisfies
`draw < chance` (exclusive, as the other PPM rolls), rejecting out-of-range draws without partial
results. The per-unit RNG domain/order and the Repair settlement that consumes the count are not
implemented, so Repair stays unexposed.

## Smelting player-selected fuel priority (owner decision 2026-12-06)

**Decision — owner-approved**

The player chooses the order in which fuel kinds are consumed for ordinary Smelting.

**Implementation**

`plan_priority_fuel_smelting` is a read-only checked-integer reservation planner. Kinds are consumed
strictly in the supplied order, only while heat is still missing and never beyond availability; each
whole item contributes its fixed heat (Coal 16, Wood Log 3 half-units, 2 half-units per smelt). A
single-entry list equals `preview_single_fuel_smelting` (property-tested). Empty lists, duplicate
kinds, negative availability and insufficient input fail closed.

**Not decided here**

Mixed-fuel Stop/return settlement and residual-heat handling across kinds have no approved rule, so
no such function exists; Smelting remains unexposed until its terminal owner and Hard Freeze history
are specified.

## Sturdy Bait route consumes the over-cap catch roll

**Decision — same owner-approved mapping as the ordinary route**

The Sturdy-Bait-only route now resolves a survived over-cap Fish with the independent `OverCapCatch`
domain and `resolve_over_cap_catch_roll_v1` (Sturdy changes only the line-break chance, not the catch
chance). Landed reuses the Fish delivery/progression/wear path; an escape stages only the single Rod
wear event. The shared modifier terminal outcome gains an additive `OVER_CAP_ESCAPED` branch that is
valid only when the route expects exactly one Fish, so Multicatch/School receipts reject it.

**Still not exposed**

Strengthen, SharpHook, Treasure X, Lure, Bait Rack, Multicatch, Multi Treasure and School Bait keep
failing closed on `OverCapCatchPending`; `/fish` remains unavailable. The single-Fish-only guard has
no dedicated negative unit test yet because its receipt fixtures require a PostgreSQL-built
durability receipt; it is covered only by the type-level route split.

## Bait Rack route consumes the over-cap catch roll

**Decision — same owner-approved mapping**

The Bait-Rack-only route resolves a survived over-cap Fish with the independent `OverCapCatch`
domain, exactly like the ordinary and Sturdy routes (Bait Rack changes only bait retention, not
capability or catch chance). Landed reuses the Fish delivery/progression/wear path; an escape stages
only the single Rod wear event and commits `OVER_CAP_ESCAPED` on the shared modifier terminal.

**Still not exposed**

Strengthen, SharpHook, Treasure X, Unbreaking X, Multicatch, Multi Treasure and School Bait keep
failing closed on `OverCapCatchPending`. Lure has no terminal route yet (persistent cooldown is
unresolved). `/fish` remains unavailable.

## Versioned exact UpgradeAEXP evaluation (owner decision 2026-12-06)

**Decision — owner-approved, closes the earlier "fractional-power algorithm" blocker**

`UpgradeAEXP(N) = round10(20 × N^1.55)` is evaluated with exact integer arithmetic under the
algorithm identity `UPGRADE_AEXP_EXACT_INTEGER_POWER_V1`, to be pinned in any future +N job snapshot.

**Implementation**

With `1.55 = 31/20`, the result is `10 × k` where `k` is the largest integer with
`(2k − 1)^20 ≤ 4^20 × N^31` (nearest-integer rounding of `2 × N^1.55`). The comparison uses a small
private big-integer and binary search: no floating point, no `powf`, identical on every platform.
`round10` is interpreted as rounding to the nearest multiple of 10; a tie is impossible for an
integer `N`. Domain is `1..=u32::MAX`; `+0` is rejected. Tests cover hand-checked levels (+1→20,
+2→60, +5→240, +10→710, +20→2,080), an exact power (`N = 2^20`), monotonicity/rounding over
`1..=2,000`, and a floating-point cross-check over `1..=5,000`.

**Scope**

Pure evaluator only; no +N attempt settlement or live exposure. The >+20 success continuation and
Protection Orb magnitudes remain separate owner-approval items.

## Upgrade +N beyond +20 and Protection Orb (owner-approved)

Evidence: exact Markov simulation showed the frozen +1..+20 table already makes +18 cost ~2.6e8 base appraisals, so the continuation is a conceptual ceiling with negligible economic risk. Owner approved: for k = N - 20, `success = 1/(20000*2^k)`, `downgrade_if_failure = min(50%, 18% + 3pp*k)`; cost and reinforcement continuation unchanged. Protection Orb tiers prevent 20/40/60% of downgrades, resolved before Stabilize: `d_eff = d*(1-orb)*(1-stabilize)`. Implemented as policy kernel only (`upgrade_base_outcome_policy`, `ProtectionOrbTier`, `compose_downgrade_after_prevention`); +N beyond k=113 fails closed with `ArithmeticOverflow` (u128 bound), not a gameplay cap. Orb item price/source and live exposure remain UNRESOLVED; owner may replace the formula with a dedicated math study.

## Fishing over-cap catch for Strengthen, SharpHook, Treasure X and Unbreaking X (owner-approved)

Same approved rule as the unmodified/Sturdy/Bait Rack routes: after a surviving Line Break, the independent `OverCapCatch` PPM domain is rolled against the route's exact catch chance (SharpHook keeps its enchant-adjusted chance; Strengthen uses its adjusted capability ratio; Treasure X and Unbreaking X use the baseline capability). Landed delivers the Fish exactly like an in-capability catch; Escaped commits only the single route-specific rod durability event (Unbreaking X also records its pinned 20% wear preview). The four `*TerminalOverCapPending` errors are removed; each route's terminal enum gains `OverCapEscaped` with validators. Multicatch, Multi Treasure and School Bait remain pending (quantity/School semantics need their own design). PostgreSQL integration is verified by CI on the final head; local Docker was unavailable.

## Fishing over-cap catch for Multi Treasure casts (owner-approved)

Multi Treasure never changes Fish identity, quantity or capability, so the approved over-cap rule applies unchanged: after a surviving Line Break the independent `OverCapCatch` PPM domain is rolled against the baseline catch chance; Landed delivers the single Fish, Escaped commits only the rod durability event via the shared `ManualFishingModifierTerminalOutcomeV1::OverCapEscaped` (validated with exactly one expected Fish). `MultiTreasureTerminalOverCapPending` is removed. Multicatch and School Bait remain pending because their quantity semantics need separate design; PostgreSQL integration is verified by CI on the final head.

## Fishing over-cap catch for Multicatch casts (PROPOSED formula; replaceable by owner math study)

Evidence: Multicatch already evaluates one aggregate capability ratio and one Line Break roll for the whole batch (`preview_manual_multicatch_fish_capability_v1`). No spec row defines per-fish over-cap rolls, so the least-inventive consistent extension is used: a surviving Line Break rolls the independent `OverCapCatch` PPM domain once against the aggregate catch chance. Landed delivers all N Fish with one successful progression settlement; Escaped delivers none and commits only the rod durability event, carrying the already-rolled Multicatch count in the receipt. `ManualFishingModifierTerminalOutcomeV1::OverCapEscaped` now only requires an expected Fish count (any N) for the modifier routes that carry one. Owner stated the formula will be reviewed and replaced later if needed; `MulticatchTerminalOverCapPending` is removed. School Bait stays pending.

## Fishing over-cap catch for School Bait casts (PROPOSED formula; replaceable by owner math study)

Same aggregate rule as Multicatch: School Bait has one aggregate capability and one Line Break roll for its rolled quantity, so one `OverCapCatch` PPM roll covers the whole school. Landed delivers every Fish of the rolled quantity with one progression settlement; Escaped delivers none and commits only the rod durability event while the consumed School Bait settlement and rolled quantity stay in the receipt. `SchoolBaitTerminalOverCapPending` is removed. Over-cap is now resolved for every manual route except Lure X, whose blocker is unrelated (cooldown persistence).

## Persisted manual-action cooldown (PROPOSED lifecycle; replaceable by owner math/design study)

Evidence: the frozen spec fixes the 10.0 s base manual reward-action cooldown, the 7.5 s Mine/Fish minimum and the shared +33.33% speed cap (`manual_mine_fish_cooldown_policy`), but no canonical persistence lifecycle existed, so no route enforced any cooldown. Added `player_manual_action_cooldowns` (PK `player_id, action` with `FISH`/`MINE`) and `enforce_and_arm_manual_action_cooldown`: the caller-owned transaction serializes on the row, rejects with `Active { remaining_millis }` while `ready_at > now()` (PostgreSQL transaction timestamp is the single authoritative clock), otherwise arms `ready_at = now() + cooldown_millis` in the same transaction as the terminal outcome. Rollback never arms; committed request-key replay returns before the gate. `commit_supported_terminal_v1` now gates every supported Fishing route with the unmodified 10 s policy. Lure X (8,696 ms) still needs its own terminal route and is not yet exposed; Mining reuses the same table when it lands. Wiring to Discord UX (remaining-time message) is future work.

## Lure X terminal route (frozen +15% speed; cooldown persistence is PROPOSED)

With the persisted manual cooldown gate in place, the only remaining Lure X blockers were its own terminal lifecycle and the unresolved over-cap/direct-Book pending variants. Lure X (exactly level X, ordinary non-Gold Rod, no bait, no other enchants) now resolves over-cap through the shared `OverCapCatch` rule, stages direct Finished Books through the standard path, and commits a `ManualFishingLureXTerminalReceiptV1` carrying the exact shared-bucket cooldown (8,696 ms, validated to the 7.5-10.0 s band). The router arms the player's FISH cooldown with that route-specific duration inside the same transaction. Levels below X stay fail-closed because no downward Lure curve is frozen.

## Composed Fishing loadout and capability kernels (owner-approved refactor, step 1)

Evidence: every manual Fishing route owned a bespoke preview/stage/commit trio and supported exactly one modifier, so a rod with several enchants (or an enchant plus bait) could not be cast at all. The owner approved rewriting the Fishing owner into one composed loadout pipeline. Step 1 adds only pure, unexposed foundations: `ManualFishingLoadoutV1` (validated snapshot of locked rod enchants and consumed bait categories, fail-closed on duplicate/unsupported/out-of-range) and `preview_manual_composed_fish_capability_v1`, which composes Strengthen, Sturdy Bait and Sharp Hook through the existing `manual_fishing_line_strength`, line-break and over-cap kernels (Strengthen and Sturdy compose additively exactly as those kernels already define). Differential unit tests prove the composed kernel equals the unmodified, Sturdy, Strengthen (1-10) and Sharp Hook kernels across areas, species, quantiles and rod tiers. No runtime route uses it yet, so no feature is exposed; the owner stage/commit and receipt follow in later slices.

## Composed Fishing terminal route for multi-modifier rods (owner-approved refactor, step 2; PROPOSED composition order)

Evidence: single-modifier routes could not serve rods that combine enchants/baits, which blocked every realistic Fishing loadout. Loadouts with two or more modifiers now route to `ManualFishingSupportedTerminalRouteV1::Composed`, which sequences the already-frozen kernels from the locked `ManualFishingLoadoutV1`: Treasure X branch weights (else base weights) -> Multicatch count -> School Bait extra fish on that count (global five-fish cap) -> composed capability (Strengthen, Sturdy, Sharp Hook) -> line break -> one aggregate over-cap roll -> Multi Treasure/Book count -> one Rod durability event (Unbreaking X 20% prevention on non-break events) -> Lure X cooldown. Every stochastic stage keeps its own RNG domain, so composition introduces no new probability; the only PROPOSED choices are the stage order and that Multicatch feeds School Bait (matching the existing `compose_multicatch_and_school_bait` rule). `finalize_manual_fishing_composed_v1` re-validates loadout, bait settlement (including Bait Rack level and every consumed category), cooldown, quantity provenance and durability against each other. Unsupported content (Gold Rod, Mending, Luck, Quality/Rare/Treasure bait, sub-X Treasure/Unbreaking/Lure) stays fail-closed. Single-modifier loadouts still use their legacy routes until the follow-up switch; `/fish` remains unexposed.

## Single-modifier Fishing casts now commit through the composed route (owner-approved refactor, step 3)

Evidence: `composed_pipeline_matches_every_legacy_single_modifier_route` proves, over 12 independent operation roots per route, that the composed pipeline reproduces the legacy branch, quantity, candidate, capability and line-stage previews for Strengthen, Sharp Hook, Treasure X, Unbreaking X, Lure X, Bait Rack, Multicatch, Multi Treasure, Sturdy Bait and School Bait; the earlier unit differential tests cover the capability kernels. The router therefore selects `Composed` for every loadout with at least one modifier; zero-modifier ordinary casts and the Starter Pool rod keep their dedicated routes. The composed receipt now also carries and validates the pinned Unbreaking X wear draw (20% chance, prevented iff draw < chance, matching the durability resolution), restoring the provenance check the legacy Unbreaking receipt had. Legacy per-route `commit_*_v1` owners, finalizers and receipts remain only as differential oracles and for replaying already-committed operations; deleting the unreachable owner code and rewriting its direct-call tests is a separate follow-up so this change stays reviewable.

## Manual Mending I wired into the composed Fishing route (PROPOSED execution; owner rule unchanged)

Evidence: the owner-approved rule is that Mending consumes only the Activity EXP newly earned by the current action before the remainder reaches the pool, buying `min(missing durability, floor(newAexp / 5))` whole durability points (`resolve_mending_from_new_aexp`). The composed route implements this as the existing progression Grant of the full base AEXP followed by a `Spend` of exactly the consumed amount under its own mutation key (`fishing:rod:mending:aexp`) plus one `FISHING_ROD_MENDING_APPLIED` event and a guarded `item_instances` durability update, all in the cast transaction. Net pool change equals `newAexp - consumed`, and previously accumulated Activity EXP is never touched because consumed never exceeds the amount just granted. This avoids changing the progression receipt shape (a zero remainder would otherwise need an optional grant). PROPOSED choices: Mending runs after the single wear event, never restores a Rod destroyed by the cast, and does not apply to line-break or over-cap-escaped outcomes (they earn no AEXP). `ManualFishingMendingReceiptV1` is cross-validated by the composed finalizer against the progression and durability receipts. Automation Mending (8 AEXP/durability) is not wired.

## Leveled Treasure, Unbreaking, Lure (I-X) and Luck of the Sea in the composed Fishing route (owner-approved linear policy; PROPOSED composition)

Evidence: the owner approved the linear per-level policy (`fishing_rod_linear_level_policy`, levels 1..=10) and asked for self-proposed formulas to be reviewed later. `fishing_leveled_kernels` derives Unbreaking prevention (2% per level, ppm = 20,000 x level), Lure action speed (1.5% per level) and the relative Treasure (+8% per level) and Luck of the Sea (+6% rare-or-better, -3% Junk per level) weights from that policy. Unit tests prove each kernel at level X equals the earlier frozen level-X kernel and that no modifier reproduces the baseline weights and RNG mapping; integer weights are gcd-reduced only when a modifier is present. PROPOSED: Treasure and Luck of the Sea compose multiplicatively on their own branch/species weights with no shared cap; Luck of the Sea draws species through its own candidate path. The loadout now stores `Option<u8>` levels, the composed finalizer re-validates the cooldown and wear chance for the stored level, and `composed_leveled_enchants_commit_with_level_exact_cooldown_wear_and_luck_of_the_sea` exercises commit and replay at sub-X levels. Plain Luck and Quality/Rare/Treasure bait stay fail-closed.

## Retired single-modifier Fishing owners (owner-approved refactor, step 4)

Evidence: since step 3 the router selects the composed route for every loadout with at least one modifier, so the ten single-modifier `commit_*_v1` owners, their finalizers and their direct-call tests were unreachable from the supported entrypoint. They are removed; the composed route's differential test, router tests and leveled/Mending PG tests cover the same commit, replay and rollback behavior. Legacy receipt types and `receipt_kind` replay are kept so already-committed operations still replay; a rod with unsupported content (plain Luck, Gold Rod, Quality/Rare/Treasure bait) still resolves to no route and fails closed.

## `/fish` exposed on the supported terminal router (owner instruction "Mo /fish")

Evidence: the owner explicitly asked to open `/fish`. The adapter (`apps/graphite-bot`) maps `/fish [area]` and `g fish [area]` to `commit_supported_manual_fishing_cast_request_v1`, keyed by the Discord interaction/message id so retries replay the same committed receipt. The adapter holds no gameplay logic: `ManualFishingSupportedTerminalReceiptV1::summary()` only reads committed receipt fields, and every unsupported loadout (plain Luck, Gold Rod, Quality/Rare/Treasure bait, unresolved areas/unlocks) still fails closed inside the router before any mutation. Quality/Rare/Treasure bait and plain Luck therefore remain unavailable to players even though the command is live. The default area is the Starter Pool. Reply wording is PROPOSED presentation only.

## Treasure Bait and Rare Bait in the composed Fishing route (frozen ratios; PROPOSED composition)

Evidence: `fishing_bait_policy` freezes Treasure Bait (Treasure branch x23/20, Junk x9/10, Fish x1) and Rare Bait (Rare/Epic/Legendary/Mythic species rows x28/25) as independent-axis relative weights applied before normalization. The composed route now applies them inside the leveled branch and species kernels: weights are scaled by the common denominator (Fish x20, Junk x18, Treasure x23; boosted rows x28 vs x25 for the rest), so integer weights stay exact. PROPOSED: they compose multiplicatively with Treasure I-X and Luck of the Sea I-X without a shared cap, because the specification names shared caps but does not freeze them; the owner reviews composition later. Quality Bait (sampled-weight center and non-normal variant factors) and plain Luck still have no composed semantics and fail closed. Unit tests prove the exact ratios and unchanged baseline; the PG test commits and replays 12 Treasure+Rare Bait casts and proves Quality Bait is rejected with the operation left PENDING.

Superseded where it says the bonuses multiply: bonuses of one axis add (owner amendment, see the end of this file).

## Quality Bait in the composed Fishing route (frozen factors; PROPOSED application)

Evidence: `fishing_bait_policy` freezes Quality Bait as a x21/20 shift of the sampled fish-weight center and x11/10 relative weight for non-normal variants, and `resolve_fish_instance_numeric_v1` already implements the weight-center shift behind `quality_bait_active`. The composed candidate now passes the loadout's Quality flag to that kernel and scales the variant weights (Normal x10, every other variant x11) before the unchanged pinned `FishVariant` draw. PROPOSED: the variant factor is applied as an integer rescale of the 200-point base table, and Quality composes with Luck of the Sea and Rare Bait on independent axes (species vs variant/weight) without a shared cap. The species draw and every RNG domain are unchanged. All five baits are now supported by the composed loadout; plain Luck remains fail-closed. Tests: loadout parsing of three simultaneous bait categories, species-draw invariance and weight-center shift, and a PG commit/replay of Treasure+Rare+Quality casts. The `/fish` renderer is now unit-tested.

## Mining geological pressure state and pressure-weighted rolls (PROPOSED representation; spec equations unchanged)

Evidence: Master Spec §26/§84 and Appendix A §4 fix the equations (`p = max(0, p_old - elapsed_s / 43,200)`, `p_new = clamp(p + units / SeamCapacity(depth), 0, 1)`), the five pressure bands and "removed rare mass goes to rock/common, never to null". They do not fix the integer representation, rounding, band-boundary side, the meaning of "zone", or which rows are "rare pool". `mining_geology` records these as PROPOSED v1 choices: pressure is a fixed-point value over `10^12`; recovery is floored (never over-recovers) from the database clock; disturbance is rounded half-up and clamped to 1.0; bands are lower-inclusive/upper-exclusive with 1.0 in the last band; a zone is `(player, MiningDepth)` shared by manual Mining and the future Auto Miner; ordinary ores scale by the band density, rare-pool rows (`resource.gem.*`, obsidian, ancient debris, tungsten, titanium, platinum) by the rare-pool multiplier, and the removed mass is redistributed to rock/common rows (wood, stone, cobblestone, deepslate, netherrack, blackstone) in proportion to their base weights, so every row still sums exactly to the original total. `player_mining_geological_pressure` (migration 0028) is read/written only through `lock_recovered_mining_pressure` and `apply_mining_disturbance` inside a caller-owned transaction; a rollback keeps the previous value and timestamp. Not yet exposed: no `/mine` lifecycle, encounters, Pickaxe/equipment preflight or settlement uses these functions.

## Manual `/mine` expedition at Surface only (PROPOSED composition; deeper depths fail closed)

Evidence: spec §23/§24/§25/§26 and Appendix A §4 define the expedition order, the equipment kit, the Surface band (no monster event, zero operating cost) and the pressure model, but the encounter phase (Phase 9) is not implemented. `commit_manual_mining_request_v1` therefore accepts only `MiningDepth::Surface` and returns `EncounterPhaseUnavailable` for every deeper depth before any mutation; it never skips the encounter. It supports only the system-bound Starter Wood Pickaxe (ordinary Pickaxe wear, Unbreaking, Efficiency, Fortune, Treasure, Trench, Nuke and Smelt are not composed yet and fail closed as `UnsupportedPickaxe`). One transaction: request-keyed operation (replay returns the stored receipt) -> Account XP/Activity EXP prelock -> equipment preflight (Pickaxe, Sword, Fishing Rod operational; at least one Armor piece, broken Armor accepted) -> persisted MINE cooldown (10 s base) -> pressure recovery -> roll count uniform over the Pickaxe `roll_min..=roll_max` (Wood 1..5) -> one weighted resource draw per roll in its own RNG domain -> pressure disturbance of one unit per physical block -> Item Bag stack delivery -> 2 Account XP and `manual_mining_base_aexp` Activity EXP -> terminal receipt, asset event and outbox. PROPOSED choices: the roll weights use the recovered pressure before this expedition's disturbance (the spec's "density after pressure is known" is circular with `pressure_units` coming from the committed result); resources above the Pickaxe capability are removed and the remaining rows are renormalized proportionally (the spec's same-depth fallback is not otherwise specified); "Armor" needs at least one equipped piece. Migration 0029 adds the 33 natural resources as stackable Item Bag definitions with a 64-unit cap and no unit weight, copying the Fishing payload precedent; production resource stack caps remain an owner-pending value.

## `/mine` exposed at Surface only (owner goal "hoan thien bot")

Evidence: the adapter (`apps/graphite-bot`) maps `/mine`, `g mine` and `g m` to `commit_manual_mining_request_v1` at `MiningDepth::Surface`, keyed by the Discord interaction/message id, with no depth option. It exposes only what the lifecycle already commits (Starter Wood Pickaxe, zero operating cost, no encounter); every deeper depth stays unreachable until Phase 9 encounters exist, and unsupported Pickaxes are rejected by the owner. Real Discord `/mine` has not been smoke-tested.

## Combat policy kernels: armor allocator, death formulas and monster tables (exact source tables; PROPOSED armor Unbreaking reading)

Evidence: spec §30/§31/§35-§37, §77.9 and Appendix A §12 give exact tables and formulas. `combat_armor` implements the armor damage allocator (`A = min(D, I_total)`, floor then largest remainder, ties rotated by `hash(encounter_id, turn_index)`, no per-piece damage multiplication), the per-piece fixed-point Unbreaking accumulator, true-death Activity EXP loss, Guardian level loss and Totem Fatigue costs 1/2/4/disabled. `combat_monsters` stores the Overworld and Nether encounter pools (every row sums to 100, Surface has none, Witch only from Deep Cavern), HP/damage multipliers, reward multipliers, BaseMonsterMoney, pack budget 1.00/1.25/1.45, the exact Money formula, kill AEXP `ceil(1 + DepthIndex/3)` and Creeper burst damage. PROPOSED: armor Unbreaking is read as 2 percentage points of durability-damage reduction per level (level 10 = the spec's 20%), carried as a per-piece fixed-point remainder that must be persisted per expedition. These are pure kernels: there is no encounter state machine, hit/crit/miss resolution, status effects, Sword/armor enchant effects, loot/Mob Chest rolls, Totem/Guardian/Phoenix resolution or death settlement yet, and nothing here is reachable from a command.

## `/pay` one-way Wallet transfer (exact spec limits; PROPOSED storage and edge choices)

Evidence: spec §58 and Appendix A define 0% fee, no memo/anonymous mode, a 72h + Account Level 10 gate for outbound pays (waived after one Rebirth), `PayCap24h = min(10,000,000, 50,000 + 5,000 * (200 * Rebirth + AccountLevel))` over a rolling 24h window, a 5s anti-spam cooldown and at most 30 successful pays per hour. `commit_pay_request_v1` implements exactly these in one request-keyed, replayable transaction: both balance rows are locked in canonical id order, the ledger posts a balanced WALLET debit/credit pair (a transfer, not a faucet/sink), and `player_pay_transfers` (migration 0030) is the authoritative record for the rolling cap, cooldown and hourly limit so splitting cannot reset any of them. PROPOSED/not in the spec: self-payment is rejected; both parties must be ACTIVE; the sender pays only from Wallet (no Bank pull); the window uses database clock time; the Risk Engine throttle is not implemented, so only the frozen limits apply. Registered as `/pay <user> <amount>` and `g pay <user> <amount>`; not smoke-tested on real Discord.

## Clan policy kernels (exact formulas; PROPOSED rounding and milestone accumulation)

Evidence: spec §59-§62 give exact formulas. `clan_policy` implements `ClanProgressCost` (cumulative Lv1->20 within the documented ~5.258M), the three-tier weekly progress gain, the active/inactive threshold and decay from the third inactive week, paid reroll costs, owner escalation `ceil(0.50*C*1.5^E)` computed exactly as `ceil(C*3^E/2^(E+1))`, the 2/3 vote threshold, the floor-share reroll allocation with Owner covering remainder and shortfall (atomic rejection if the Owner cannot), milestone rewards, level/band multipliers, the Owner pool and the top-30% group size. PROPOSED: "cumulative through the highest milestone" is read as summing rows M1..Mk (money, AEXP, crates), a member qualifies for a row only if both the clan total and their personal minimum are met in order, and multiplier results round half up. Pure kernels only: no membership, contribution ledger, weekly settlement scheduler, quests, votes or command exists yet.

## Shared modifier registry kernel (exact Appendix A caps; PROPOSED stack-group rule)

Evidence: spec §64/§65/§83 and Appendix A fix the caps (action speed +33.33%, Account XP 2.00x, Activity EXP 1.75x, Money Reward 1.50x, Bank interest 1.50x, Protection 60%, Dodge 15%, Crit Rate 50%/80%, Crit Damage 300%/350%, 2 consecutive actions, 2 events per expedition, Mining/Fishing EV guardrails 3.00x/2.50x), the applicability matrix (Partner never in automation; EXP/Speed/Fish quality/Money Reward configurable; Money buffs apply only to tagged reward mints) and snapshot semantics (long job at Confirm, instant at commit time). `modifier_registry` encodes these and combines same-family entries additively across stack groups, clamped to the family cap before normalization, with a test tying the action-speed cap to the existing cooldown policy. PROPOSED: entries sharing a stack group count only their highest value (the spec lists "stack group" and "combination rule" without defining them), and a total multiplier is floored at 0. No event scheduler, downtime clock, persistence, or wiring into existing Fishing/Mining/progression bonus code exists yet; those paths keep their own already-approved caps.

## Integrity policy kernel: enforcement ladder, detector lifecycle, challenge binding and verdict presentation (PROPOSED thresholds)

Evidence: spec §70-§76 define the scoped risk dimensions, the NORMAL -> VERIFY_REQUIRED -> TEMP_THROTTLE -> SCOPE_RESTRICTION -> SOFT_FREEZE -> HARD_FREEZE+REVIEW -> CONFIRMED_SANCTION -> FULL_SUSPENSION/BAN ladder, the rules that a ban cannot come from one behavioral-model signal and that association alone is not guilt, the DRAFT -> SHADOW -> MEASURE -> LIMITED_ENFORCEMENT -> ACTIVE detector lifecycle, challenge tokens bound to user/challenge_id/scope/timestamp/nonce (single-use, short-lived), and verdict-first presentation with UNDER REVIEW for pending suspicion. `integrity_policy` encodes these as pure rules: escalation is one rung at a time, association-only evidence stops at VERIFY_REQUIRED, sanctions need a confirmed review, and a ban needs two independent signals or an objective anomaly. PROPOSED: the one-rung rule, the two-signal ban threshold, the review requirement for sanctions and a caller-supplied token TTL (the spec only says short-lived). Risk scoring, signal collection, CAPTCHA UI, sanction storage, appeals, rollback and the enforcement embed are not implemented.

## Quest policy kernels (exact tables; PROPOSED co-op rounding)

Evidence: spec §51, §53, §77.4, §77.5 and §77.8 give exact reroll costs, base rewards, co-op BaseGoal/BaseReward, `Goal(n)`/`R(n)` scaling, the 0.5/n minimum claim share, the [0.75R/n, 1.5R/n] clamp, the 2 claims/day cap, Account XP source values and the global target `max(10,000, ceil(70*A14))`. `quest_policy` encodes these as pure integer rules and computes Guardian Activity EXP loss by level through the existing progression curve, preserving the within-level bar fraction. PROPOSED: `R(n)` components round half up and member rewards floor. No quest board generation, reroll storage, contract adapters, claim ledger, scheduler or command exists yet.

## Combat encounter engine and survival resolver (exact rules; PROPOSED numbers listed)

Evidence: spec §29-§37, §77.9 and Appendix A §12/§13 define the turn model (max 2 consecutive actions per side, max 2 consecutive denied player attacks), the armor allocator, Protection `P = min(60%, 1 - exp(-0.02 * levels))` (stored as an exact ppm table, no runtime float), Poison (non-lethal, bypasses Protection), Witch's five-potion state machine with exact weights/cooldowns, Creeper burst, Totem Fatigue and the survival layers. `combat_encounter` implements a replayable `EncounterState::run` over a caller-supplied `DomainRng` and a pure `resolve_lethal_state`. PROPOSED (spec silent): player base miss 5%; ranged opening shot (Skeleton) miss 25%; Burn and Wither tick every 2 turns for 2/3 ticks and may be lethal; Blaze/Ghast Burn chance 25%; Wither Skeleton Wither chance 20%; Ghast hit = 1.00x Base-hit; Witch HP = 1.20x the depth anchor; Hoglin armor wear = ceil(1.25 x hit); a single monster alternates P M P M and a pack acts at most two consecutive times via a rotating cursor; survival order Nine Life -> Phoenix -> Totem -> Guardian -> true death; Nine Life chance 5.5% per level capped at 50%; every survival save leaves exactly 1 effective integrity on the lowest piece. NOT modelled yet: mob-worn gear and Spider affixes, Slime/Magma Cube split, Silverfish reinforcement, Thorn/Reinforce/Evil/Angel, Sword proc enchants, Threat Signature, rewards/Mob Chest, expedition persistence and death settlement. Nothing here is reachable from a command.

## Per-kill rewards and Mob Chest snapshot (exact tables; PROPOSED bundle and partition rules)

Evidence: spec §31.3.1 and §77.9 give Money 70% + exact formula, the Primary/Rare table, Looting (Rare only, `min(1.50, 1 + 0.05L)`), `ChestChance = min(12%, 8% x clamp(sqrt(mult), 0.85, 1.25) x PackBudget / pack)`, `B = max(1000, 8 x BaseMonsterMoney)`, grade factors, danger tiers D0-D4 (depth bands, +1 for mult >= 1.50 or elite, -1 for mult <= 0.85), reward-count, grade and family-weight tables. `combat_rewards::roll_kill_reward` draws the whole kill (including the hidden chest payload) from one `DomainRng`, so retries replay it. PROPOSED: "bundle" items grant 1-3 units uniformly; the budget partition uses integer weights 1..=100 per entry with the remainder on the last entry; Witch's Rare is Witch Essence only (the loot-only book sub-roll is not implemented). Chest entries carry a family and a Money-equivalent EV budget; resolving a family into concrete depth-gated items (appraisal-budgeted pools, book/equipment/Orb/Totem/Rune gates) and the item definitions for monster loot keys are not implemented, so nothing is minted yet.

## True-death inventory settlement and monster loot items (PROPOSED storage choices)

Evidence: spec §37 and §77.15 define true death: a random 50% of occupied Item Bag slots (whole stacks, and Enchant Books one by one, marked or not) and an independent 50% per Catch Bag lot are destroyed, Wallet burns `min(Wallet, ceil(5% x Wallet))` (economy §Wallet), spendable Activity EXP loses `true_death_activity_exp_loss`, Account XP is untouched. `mining_death::settle_true_death_inventory` implements the stack and lot destruction inside the caller's transaction with stable-order RNG streams (stack consumption goes through the existing idempotent `apply_stack_consumption_mutation`). Migration 0031 adds 29 `monster_loot.*` stackable definitions (PROPOSED: stack cap 64, rarity labels) and a `DESTROYED` item location so destroyed Catch Bag lots keep their row (fish-instance and event history) while leaving every storage view. PROPOSED: starter armor stays equipped but is zeroed and Broken on true death (the spec only says starter gear survives "according to Starter semantics"). Wallet burn is not applied here because an operation owns exactly one ledger transaction; the expedition owner nets cost, rewards and burn into that one ledger leg. Not wired into `/mine` yet.

## Encounter-enabled manual `/mine` for Overworld depths (starter-gear scope; PROPOSED composition)

Evidence: spec §23 (flow), §24, §77.3 (exact operating cost, kept after death/escape), §77.9 (events, packs, rewards), §37/§77.15 (death). `commit_manual_mining_request_v1` now accepts Surface through Obsidian Chasm: it locks Wallet (operation -> balance -> progression -> items), requires Wallet >= cost, generates provisional ore, applies geological pressure, then runs up to two encounter events (`manual_mining_combat`): event chance from the depth table, Event #2 only after Event #1 with the player alive, pack 2+ chance then 80%/20% for size 2/3, Witch/Ghast solo. Victory settles ore, kill Money, Primary/Rare loot, Account XP (2 + kills, max 3 kill XP), Mining AEXP (base + kill AEXP). True death voids ore and rewards, burns Wallet, loses Activity EXP, destroys inventory and writes back armor wear. The operation's single ledger transaction is one net Wallet leg (-cost + kill Money - burn) against SYSTEM; a zero net writes no posting.
PROPOSED: Threat Signature is fixed at 0 (its CPR/MTR simulator outputs are unnumbered); kill AEXP is diluted by PackBudget/pack_size like Money (rounded half up, minimum 1); chest Money family pays its budget, the Activity EXP family pays budget/10 AEXP, and the other chest families are recorded as unresolved and pay nothing until their depth-gated item pools exist; no Totem/Nine Life/Phoenix/Guardian source exists for starter gear, so every lethal state is true death. Fail-closed scope: only Starter Pickaxe, Sword and armor are accepted below Surface (ordinary gear wear/enchants are not composed) and the Nether depths return `NetherLocked` until the Portal unlock exists. `/mine [depth]` (slash choices Surface..Obsidian Chasm) and `g mine <depth>` (case/space/dash-insensitive names; empty means Surface) select the depth. Victory-with-kills settlement is covered by pure unit tests, but the PostgreSQL test only reaches deaths because starter gear loses every Obsidian Chasm fight; real Discord was not exercised.

## `/sell` NPC liquidation (exact registry prices; PROPOSED command surface)

Evidence: spec §63 says NPC buy-from-player is unlimited where an item is system-sellable and buy/sell tables must not allow arbitrage; the frozen registry stores `npc_buy_price` (always below the Shop sell price). `commit_npc_sale_request_v1` sells Item Bag stacks of liquidatable registry items: the item is the content key or the registry display name (case-insensitive), quantity defaults to the whole stack, the stack is consumed through the idempotent stack-consumption primitive and Wallet is credited by one balanced ledger leg against SYSTEM. No Money Reward buff, event or discount applies. PROPOSED: the command surface (`/sell <item> [quantity]`, `g sell <item> [quantity|all]`), no per-request cap or cooldown (the spec defines none), stack definition version 1 only, and Risk Engine throttling is not implemented. Catch Bag fish/junk and non-stackable instances are not sellable here yet; Shop purchases do not exist yet. Not smoke-tested on real Discord.

## `/buy` Shop purchase (wide stock only; PROPOSED limits)

Evidence: spec §63 and Appendix A: common/essential goods use effectively-wide or per-user stock, scarce goods use global weekly stock plus a per-player cap, and buy/sell tables must not allow risk-free arbitrage. `commit_shop_buy_request_v1` sells registry rows with `normal_shop_allowed` and `WIDE_OR_PER_USER` stock at `shop_sell_price`: Wallet is spent through the canonical spend primitive (one ledger leg), the item is delivered through the stack-delivery primitive (a full bag uses the pending-delivery rules), and a PostgreSQL test proves selling back yields less. PROPOSED: a per-request ceiling of 1,000 units and a default quantity of 1. `WEEKLY_LIMITED` items return `LimitedStockUnavailable` because the global weekly stock and per-player cap numbers are not in the spec; designing them is a separate owner-delegated balance decision. Shop-only goods without registry item definitions (for example Blank Enchant Books) are not sold here. Shared request locking now lives in `request_operation`, used by `/sell` and `/buy`. Not smoke-tested on real Discord.

## `/sell catch` Catch Bag fish liquidation (exact stored values; PROPOSED surface)

Evidence: Fishing resolves each FishInstance's `npc_value_money` at catch time (species base value, rarity already included, x weight/size/variant factors) and stores it in the instance state. `commit_catch_sale_request_v1` pays exactly that stored value for every FishInstance in the Catch Bag in one replayable transaction with one balanced ledger leg; sold fish take the `DESTROYED` location so rows and history remain. PROPOSED: the surface is `/sell catch` (aliases `fish`, `catch bag`), it always sells every fish (no per-fish selection or cooldown; the spec defines none), and junk/treasure/book lots in the Catch Bag are not liquidated yet. Not smoke-tested on real Discord.

## `/quests` Daily and Weekly player boards (exact rewards and reroll costs; PROPOSED objectives)

Evidence: spec §53 gives 3 Daily and 3 Weekly quests resetting at 00:00 Asia/Bangkok (weekly on Monday), difficulties Easy/Normal/Hard plus a rare Rare, no Trade/Market/Pay objectives, no Automation progress, and completed rewards that persist; §77.4 gives the base rewards and account-scoped reroll cost tables. Migration 0032 stores lazily generated boards and reroll counters; progress is derived by `graphite_quest_progress` from COMMITTED manual mining and fishing operations, so no activity settlement gained a hook. Claim and reroll are request-keyed operations; a claim pays every completed quest with one ledger leg that also carries any account level reward.
PROPOSED: templates are expeditions, blocks mined, fishing casts and monster kills (distinct per board); daily goals by difficulty are 5/10/20/40 (blocks 15/30/60/120, kills 1/3/6/12) and weekly goals are five times those; difficulty weights are 40/35/20/5; a reroll always switches to the template not currently on the board; mining objectives count only settled expeditions; one claim takes all completed quests. Unimplemented: Rare crate/item pools (not versioned yet, so Rare pays base rewards only), co-op contracts, the global objective, Event/Rebirth quest modifiers and other objective families. Not smoke-tested on real Discord.

## Profile statistics and global leaderboard (PROPOSED surface)

Evidence: spec §55 and progression §30: profiles may show level and core statistics, boards order by Rebirth > Level > XP, ties share rank, privacy can opt out while internal rank continues, and there is no Activity EXP balance leaderboard. Statistics are derived from committed operations rather than stored counters. PROPOSED: a top-10 global board shown privately, `/leaderboard hide|show` for opt-out (migration 0033), hidden players keep their rank (so listed ranks may have gaps), and the statistic set. Unimplemented: per-guild boards, other board metrics, Net Worth, fish showcase, selected achievements and the Achievement system itself (the spec defines no achievement catalog). Not smoke-tested on real Discord.

## `/market` stack listings (exact fee and lock rules; PROPOSED limits)

Evidence: spec §56 gives escrow, partial fill, buyer Wallet only, no self-buy, a non-refundable 0.25% listing fee, a 2.25% sale fee (Appendix A), 8/4/1% cancellation fee on canonical appraisal of the remaining units by age (<24h, 24-72h, >=72h), a 1h cancel lock, a 30-minute relist cooldown, a 10-minute post-expedition cancel block and fee-free expiry. Migration 0034 stores the listing as the escrow record. PROPOSED: listings last 7 days and are reclaimed by cancelling after expiry (no background sweeper); fees round up, and the sale fee, taken from the price paid, always leaves the seller at least 1 Money; the appraisal is snapshotted at listing; unit price is capped at 10x appraisal and 20 active listings per seller (anti-laundering/spam limits the spec does not give); the relist cooldown is per seller and item definition; proceeds go to the seller Wallet; only death-risk (non-Surface) expeditions block cancellation. UNRESOLVED: spec §58 gates fresh-account `/pay`, but not Market purchases, so a capped-price listing can still move Money from a fresh account; owner decision or Risk Engine needed. Unique items, Catch Bag lots, filters and history are not implemented. Not smoke-tested on real Discord.

## `/trade` Direct Trade (exact fee; PROPOSED timeout and gates)

Evidence: spec §57 gives one open session per player, per-side lock into escrow, revision-bound confirmations invalidated by any edit, timeout release, a block on death-risk activity while locked, and Appendix A a total fee of 2.5% of the larger canonical side value allocated proportionally. Migration 0035 stores sessions and offers; Money escrow uses the ledger ESCROW account. PROPOSED: 15-minute timeout restarted by each edit, swept by the 5-minute maintenance tick; fee total rounds up and the remainder of the split falls on the second side in player-id order; Money counts toward a side value; 10 item kinds per side; opening needs no accept (either side may cancel); the `/pay` fresh-account gate (72h, level 10) also applies to offering Money. Owner decision (2026-12-08): Money moved by `/trade` or `/market` does not count against the `/pay` 24h cap. Unique items are not tradeable. A concurrent command of a participant can surface a retryable database deadlock during settlement. Not smoke-tested on real Discord.

## Automation unlock and track upgrades (exact frozen costs; PROPOSED confirm surface)

Evidence: spec §43 gives unlock fees, track maxima and `ceil100(B x L^P)`; the implementation reproduces every cumulative track total and both machine totals. Purchases are atomic request-keyed AEXP spends (migration 0036). PROPOSED: confirmation is by repeating the command with the exact previewed price; "all" buys the longest affordable consecutive run. Not implemented: trips (they require CAPTCHA/risk verification first), tool slots, fuel, bait, storage, AEXP pool and collection. Not smoke-tested on real Discord.

## Clan membership lifecycle (exact costs and cooldowns; PROPOSED surface)

Evidence: spec §59 gives the Level 50 + 500,000 Money + 25,000 Activity EXP creation cost, global case-insensitive name/tag, three join modes, 40 members, Owner/Officer/Member powers, 48h cooldown on leave/disband (none on kick) and frozen management when the owner is not active. §60 counts manual Activity EXP; it is derived from committed manual operations since the later of week start and joining. PROPOSED: tag 2-5 and name 3-32 ASCII alphanumerics (names allow spaces); new clans default to APPLICATION; an invitation lets the player join in any mode; disbanding frees the name and tag; only the owner changes mode. Not implemented: rename (its fee is unnumbered), weekly settlement, levels, quests, rerolls, rewards, chat contribution. Not smoke-tested on real Discord.

## Clan weekly settlement (exact formulas; PROPOSED ordering)

Evidence: spec §60 and §62 give conversion, decay, milestones, multipliers and the Owner pool; the kernels already implement them. Migration 0038 records one settlement per clan-week and a maintenance tick settles finished weeks in order. PROPOSED: reward multipliers use the level held before the settlement; an active member is one with contribution above zero; the Owner pool is floored; non-active accounts forfeit that week; the first week starts on the Monday of the creation week. Not paid yet: Common/Rare crates and top-contributor extras (no versioned pools). Chat and Clan-quest contribution do not exist. Not smoke-tested on real Discord.

## Plain Luck I-X (owner-delegated mapping; PROPOSED)

Evidence: the specification fixes Luck X at +20% expected size/weight/variant quality value without altering species rarity; the owner delegated the +2% per level mapping. `resolve_fish_instance_numeric_v2` multiplies the sampled weight center by (1 + 0.02L)^(20/17), the inverse of the ratio^0.85 size valuation, so no Money multiplier, variant odds or RNG domain changes. A deterministic 2,000-quantile sweep keeps every level within 0.4 percentage points of target (the shortfall is the 2.5x upper clamp). Heavier fish carry more over-capability risk, as the specification intends. It composes multiplicatively with Quality Bait. Catches record `luck_level`; receipts without Luck serialize unchanged. Gold Rods remain fail-closed.

## Weekly-limited Shop stock (owner-delegated balancing; PROPOSED)

Evidence: spec §63 marks Gold, Silver, Nickel and alloys as weekly limited but gives no numbers. Each player may buy up to 100,000 Money worth of each such item (at least one unit) per Asia/Bangkok week, counted from committed Shop operations under the balance lock. No global stock: it is optional in the spec and would let early buyers starve others. Shop prices stay above NPC buy prices, so the cap bounds supply without adding a liquidation loop. Not smoke-tested on real Discord.

## Live ordinary Forge (frozen recipes and roll; PROPOSED lifecycle)

Evidence: spec §41 and Appendix fix recipes, fees, Activity EXP, durations and durability; the owner amendment fixes the Creation Roll as uniform 1..1,000,000 millionths. Migration 0039 seeds forgeable definitions and `forge_jobs`. PROPOSED: Money, AEXP and materials are consumed at start; the roll is fixed at start from the operation RNG root; no cancellation (unspecified); no concurrent-job limit; claiming delivers all finished jobs to the Tool Locker; forged items get the native 4/3 enchant slots. No Wood, Stone or Gold armor. Netherite/Graphite promotion is not included. Migration 0039 also adds the 14 missing ItemDefinitions for Shop-listed ingots, alloys and Leather (64 stack cap PROPOSED): until now those listings could not be delivered, so the weekly-limited stock change did not actually make ingots or alloys buyable. Equipping a forged Pickaxe, Sword or armor makes `/mine` fail closed until Mining supports ordinary gear. Not smoke-tested on real Discord.

## Ordinary gear in manual Mining (frozen stats; PROPOSED wear)

Evidence: spec equipment tables fix Pickaxe rolls, Sword damage and durability; capability gating already existed. Unenchanted +0 ordinary Pickaxes, Swords and armor are now accepted; Gold tools, enchanted and +N gear still fail closed. PROPOSED wear: one Pickaxe durability per expedition and one Sword durability per combat turn (the spec does not define the Sword event). Fixes a confirmed §77.15 defect reproduced by a failing test: true death left equipped ordinary tools intact (reachable for Rods once `/forge` shipped). Equipped ordinary tools are now destroyed; ordinary armor and SoulBound items return to the Tool Locker Broken. Repair is not live, so broken gear cannot be restored yet. Not smoke-tested on real Discord.

## Live Repair (frozen costs and refund; PROPOSED duration)

Evidence: the Repair kernel fixes Money, material, Gold AEXP and the 80% material refund; the specification gives no duration and the owner delegated unfrozen balancing values. PROPOSED: tier Forge time scaled by the missing durability fraction, at least one minute; only unequipped ordinary Wood-Obsidian items; the item is held as JOB_RESERVATION; no Grinding, Mosaic or Rebirth time modifiers yet. Starter Leather armor stays unrepairable until its ratio is proposed and wired. Not smoke-tested on real Discord.

## Live `/enchant` for Fishing Rods

Evidence: spec equipment rules make applying a valid finished book guaranteed, with no fee stated. The existing placement/conflict writer is composed with request-keyed replay and book consumption (location DESTROYED). Scope is ordinary non-Gold unbound Rods: Mining does not compose enchants yet, so enchanting other gear would make it unusable there; SoulBound targets need the appraisal top-up. Book combining, removal and Slot Orbs remain unavailable. Not smoke-tested on real Discord.

## Live ordinary Smelting (frozen math; PROPOSED lifecycle)

Evidence: spec §40 fixes 20 s per input, fuel heat, partial processing, stop returns and 1 AEXP per 8 completed units. Migration 0041 adds missing ore/ingot definitions and `smelt_jobs`. PROPOSED: one fuel kind per job (mixed-fuel stop return is undefined), at most 64 units per job, only fuel-covered raw is accepted, claim/stop settle the oldest matching job. No Smelt enchant bypass, speed modifiers or Hard Freeze pause (no freeze transitions exist; this must be added with sanctions). Not smoke-tested on real Discord.

## Live `/upgrade` +N (frozen costs and odds; PROPOSED scope)

Evidence: costs, exact AEXP, outcome table and MainMult are frozen. PROPOSED: only unenchanted, unbound ordinary Sword/Pickaxe (Wood..Obsidian) in the Tool Locker, because only their +N stats are composed by Mining; Pickaxe roll bounds and Sword damage use half-up `base × MainMult`; live ceiling +20 because the spec crit table row at +50 (35%) disagrees with the curve that fits +0..+30. No Protection Orb (no source), Sparkling or Stabilize. Not smoke-tested on real Discord.

## Live advanced Forge and tier promotion (frozen costs; PROPOSED gaps)

Evidence: spec §41/§77.16 fix recipes, costs, durations, the 40% Layer chance and floor durability projection. PROPOSED: no cancellation for any advanced job; component stack cap 64; Netherite/Graphite repair duration reuses the Obsidian basis; SoulBound items cannot be promoted (top-up not composed). `/upgrade` and Mining now compose Netherite/Graphite tools. Not smoke-tested on real Discord.

## Live `/bind`, `/rebirth` and the SoulBind Rune source (PROPOSED rate)

Evidence: spec §18 fixes the package and restricts the Rune to the endgame rare-special pool; the frozen chest tables already give Mythic chests a Rune family weight. PROPOSED: each Rune-family entry in a Mythic chest pays exactly one Rune to accounts with Rebirth >= 1 (others get nothing). No new probability is introduced; Mythic chests exist only from Danger D2 (0.5%) to D4 (2%). The Rune has no price entry, so it cannot be traded or sold. SoulBound top-ups remain uncomposed. Not smoke-tested on real Discord.

## SoulBound top-up composition (frozen 60%; PROPOSED confirmation)

Evidence: spec §18 charges 60% of any positive appraisal delta atomically. `/upgrade` quotes and requires Wallet to cover cost plus top-up, but charges the top-up only on success, so a success can never be rolled back for lack of Money. A downgrade refunds nothing and a later re-advance pays again. Promotion charges it with the confirmation; `/enchant` requires the exact amount as an extra argument.

## Gold Pickaxe and Gold Sword in manual Mining (frozen values; PROPOSED readings)

Evidence: spec fixes the 12-18 roll range, C3 cap, +10% action speed, +20% relative rare-find weight and 8% non-recursive Petrify. PROPOSED: rare-find means gem rows and Ancient Debris; Petrify is an immediate second strike on a surviving target (equivalent to immobilize plus one bonus hit). Gold Rod bonuses are still not composed. Not smoke-tested on real Discord.

## Gold Rod in the composed manual Fishing route (frozen values)

Evidence: spec fixes +10% action speed (shared bucket), +15% relative Rare-or-better species and Treasure branch weight, and no Abyss capability. A Gold Rod now counts as a modifier and uses the composed owner; the narrow single-modifier owners still reject Gold. The former router test that pinned fail-closed Gold was replaced because the requirement is now implemented. Not smoke-tested on real Discord.

## Armor Protection and Unbreaking in manual Mining (frozen formulas; PROPOSED timing)

Evidence: the combat engine already implements the frozen Protection curve and per-piece Unbreaking. Mining now reads both from equipped ordinary +0 armor and `/enchant` accepts only those two on armor, so no piece becomes unusable. PROPOSED: Protection is summed over unbroken pieces at expedition start and not recomputed mid-fight; the Unbreaking fractional carry starts at 0 each expedition. Other armor, Sword and Pickaxe enchants stay unavailable. Not smoke-tested on real Discord.

## Sharpness, Efficiency and tool Unbreaking in manual Mining (frozen Level X values; PROPOSED curves)

Evidence: the spec fixes the Level X values (Sharpness +25% main damage, Efficiency +50% roll range and +15% action-speed rating, Unbreaking 20% ignore). PROPOSED: Levels I-IX scale linearly (the curve already used for armor and Fishing enchants); roll range and damage multipliers apply half-up after +N; Unbreaking draws once per durability event on its own RNG domain. `/enchant` accepts only these on Swords and Pickaxes, so no tool becomes unusable, and `/upgrade` now accepts tools carrying them. Other Sword/Pickaxe/armor enchants stay unavailable. Not smoke-tested on real Discord.

## Live `/combine` with the base table only (frozen table; PROPOSED readings)

Evidence: spec fixes success, fees and failure consumption per target level. PROPOSED: Level II keeps its 100%/no-failure row (the 95% absolute cap applies to boosted attempts); Master is excluded because II is upgrade-only; a result book inherits the stricter transfer flags of its inputs. Extra Activity EXP and Enchant Catalyst boosts stay unavailable until a deterministic fixed-point rule for the exponential is chosen, and the Day Walker + Night Walker mutation is not composed. Not smoke-tested on real Discord.

## Live `/slot`: Slot Orb bought at the point of use (frozen table; PROPOSED acquisition)

Evidence: spec fixes success, +N eligibility, Orb base price, appraisal-percentage fee and failure consumption, but no acquisition source (delegated to implementation). PROPOSED: the attempt itself charges base price plus fee, so no Orb inventory item exists yet; the fishing Slot Orb fragments have no redemption. +N is currently only obtainable on Swords and Pickaxes up to +20, so only those can qualify. Not smoke-tested on real Discord.

## Fortune in manual Mining (frozen Level X value; PROPOSED eligibility)

Evidence: spec fixes +20% expected quantity at Level X on eligible ordinary ore, with no extra durability and special/mutation drops excluded. PROPOSED: linear 2% per level; eligible rows are metal ores, coal, bauxite, lapis, redstone and Nether quartz (stone-like blocks, gems and Ancient Debris excluded); the fractional part is one stochastic bonus unit per resource. Fortune adds no pressure or Activity EXP. Not smoke-tested on real Discord.

## Smelt enchant in manual Mining (frozen Level X value; PROPOSED scope)

Evidence: spec fixes a 20% chance at Level X that raw ore auto-smelts without Coal, time or Smelting EXP. PROPOSED: linear 2% per level, rolled per unit after Fortune; only ores with a one-to-one SMELT recipe qualify, and Ancient Debris stays raw. Not smoke-tested on real Discord.

## Clan rename (PROPOSED values)

Evidence: spec requires rename to cost Money, have a cooldown and reserve the old name, but gives no numbers (delegated balancing). PROPOSED: the owner pays 100,000 Money (one fifth of creation), may rename once per 30 days, and the old Tag and name stay reserved from other clans for 30 days. Claims are serialized by one advisory lock shared with creation. Not smoke-tested on real Discord.

## Cosmetic achievements on `/profile` (PROPOSED catalog)

Evidence: spec section 54 gives rules but no catalog. PROPOSED: five cosmetic categories with three tiers each (expeditions, blocks, monsters, casts, claimed quests), hidden until the first tier. They derive from committed operations, which already behave as permanent history, so there is no new table. No rewards, titles, secret achievements or world-firsts. Not smoke-tested on real Discord.

## Automation tool slot storage (PROPOSED representation)

Evidence: spec gives each machine exactly one real ItemInstance tool slot. PROPOSED: an installed tool moves to a new `AUTOMATION_SLOT` location, so equip, trade, market, enchant, upgrade and repair (which require other locations) cannot touch it until removed. Starter tools are accepted and never wear, so Coal alone ends their trip. Not smoke-tested on real Discord.

## Resource stack caps (owner-delegated; PROPOSED value)

Evidence: stack caps were recorded as owner-pending and later delegated to implementation. Chosen: keep the caps already seeded and exercised by the tests (64 for resources, components and monster loot; the smaller 16 and 8 caps where a definition already sets them). Changing a cap needs a new definition version, so no migration accompanies this record. No economy simulation was run for this choice; revisit if storage pressure proves wrong in play.

## Weekly Clan quests (PROPOSED goals and rewards)

Evidence: spec section 61 fixes five simultaneous mini quests and reroll rules, but no goals or rewards (delegated balancing). PROPOSED: one quest per manual activity template plus a fifth, double-sized one chosen from (clan, week); goals of 200 expeditions, 2,000 blocks, 200 casts and 300 kills; 10,000 Weekly Clan XP each, 20,000 for the double one, 60,000 in total. Only current members count, from the later of week start and joining, so Automation contributes nothing and leaving removes progress. The board is derived, not stored; rerolls will need stored overrides. No economy simulation was run. Not smoke-tested on real Discord.

## Clan quest rerolls (PROPOSED readings)

Evidence: spec section 61 fixes the free weekly reroll, the two-thirds vote, paid costs, payer split and escalation surcharge. It does not say who proposes or whether the free reroll needs the vote. PROPOSED: only the Owner proposes; the free reroll still needs the vote (the stricter reading of "normally requires vote"), so escalation is rejected while the free reroll is unused; a proposer in the electorate counts as accepting; one vote may be open per clan and it lapses at week end; escalation replaces an open vote; the new quest is always another activity and counts progress from the reroll. Not smoke-tested on real Discord.

## Auto Miner trips (PROPOSED readings)

Evidence: spec section 43 fixes the cycle, work units, fuel, storage, pool, Radar, DeepSeek and the 45% AEXP rate; section 73 asks for a low-friction Discord-native challenge. PROPOSED: the trip is resolved at Start (Coal, wear and pressure paid up front, no pressure recovery inside the trip, shared pressure applied immediately) and delivered at Collect after the runtime; manual baseline is 12 actions per 120 s with the same rolls, from the spec note that 5 work units are about 41.7% of manual actions, so AEXP is 27/25 of the manual base per work unit; storage stacks are 64; partial Coal is consumed whole; Radar uses per-mille weights; the challenge is a two-digit addition valid for 2 minutes and one attempt, which stops accidents but not a scripted client. Drill: projected runtime is the smaller of fuel and tool durability; on a proc the remaining cycles complete instantly (the only reading that gives the spec +15% throughput with -2.25% yield), each later roll and its AEXP survive at 60% + 0.25% per level, wear and pressure stay full. Auto Fisher trips and the combined 70% cap are not implemented. No economy simulation was run. Not smoke-tested on real Discord.

## Auto Fisher trips and the two-machine AEXP cap (PROPOSED readings)

Evidence: spec section 43 fixes the 30 s cast, fuel, storage, pool, Radar and the 45%/70% AEXP rates. PROPOSED, fail-closed: the player picks an unlocked area at Start; only +0 ordinary Rods (see Automation Rod enchants below), with Lure (1.5% speed per level, 24 s floor) Unbreaking (2% per level to skip wear), Strengthen, Luck and Multi Treasure (same kernels as manual fishing); one durability per cast; junk and non-book treasure arrive as stacks (not counted against Catch Storage), Enchant Books use the manual pool/level rolls and are issued at the first Collect, and over-capability fish are lost; Radar applies its junk and treasure weights; manual baseline is three casts per 30 s (27/20 of the manual fish AEXP). Fish stay on the machine until the CatchBag has room, 100 per Collect. The 70% cap is applied when a second trip starts, over the overlapping seconds, assuming even AEXP over each trip; it never restores AEXP. Strength widens the capability limit by 0.4% per level (its break-hazard part is moot while over-capability fish are lost). Active Rare, Quality, Sturdy, School and Treasure Bait are consumed from the Item Bag at Start, one per cast up to Bait Storage. The size-tail bias is not implemented. Not smoke-tested on real Discord.

## Automation Mending (PROPOSED ordering)

Evidence: spec section 43 fixes 8 AEXP per durability, paid before the Experience Pool. PROPOSED: Mending repairs after the trip's wear, up to maximum durability, so it does not extend the running trip; the two-machine cap is applied to what remains after Mending rather than before it. Not smoke-tested on real Discord.

## Automation Rod enchants (PROPOSED composition)

Evidence: the manual kernels for Treasure, Luck of the Sea, Multicatch, School Bait and Bait Rack capacity are reused. PROPOSED: Treasure and Luck of the Sea multiply their CatchBranch weight on top of Radar; Sharp Hook is accepted but has no effect because the machine already loses over-capability fish; a Rod with fewer bait slots than the player's active selection is refused at Start instead of picking baits silently. Not smoke-tested on real Discord.

Superseded where it says Treasure and Luck of the Sea multiply on top of Radar: they add, like in manual fishing (see the end of this file).

## Math Rush Solo and the Minigame envelope (PROPOSED)

Evidence: spec sections 93.7 and 93.16 fix the 60 s run, 2 s skip delay, 0.4 s answer floor, 90 s start-to-start cooldown, band Money and the shared Money, Activity EXP and Account XP limits. PROPOSED: only the arithmetic profile (add, subtract, multiply); performance index = correct - mistakes/2 with Bronze/Silver/Gold/Elite at 5/10/15/20; a finished run is settled by the player's next Minigame input. Not implemented: other profiles, image rendering, verification bursts and reward holds (so a solver is not detected; exposure is bounded by the envelope), multiplayer modes, quest/stat integration, Money/EXP modifiers. Not smoke-tested on real Discord.

## Wordle Solo (PROPOSED)

Evidence: spec section 93.12 fixes five letters, six guesses, free invalid or repeated guesses, the reward table, the 90 s start cooldown and 10 min inactivity expiry; section 93.9 the 0.75 s guess floor and 30 s cross-game start guard. PROPOSED: secrets are drawn uniformly from the five-letter entries of the bundled common list (it includes plurals and some obscure words); an abandoned board is closed by the next Wordle input. Hard Mode, Daily, Co-op and Race are not implemented. Not smoke-tested on real Discord.

## Hangman Solo (PROPOSED)

Evidence: spec section 93.13 fixes six mistakes, the difficulty anchors, mistake-quality factors rounded to 50, the 75 s start cooldown and 5 min hard expiry. PROPOSED: one uncategorised pool of common words with difficulty by length (Easy 9-12, Normal 6-8, Hard 4-5); an abandoned board is closed by the next Hangman input. Categories, phrases, gallows art, Daily, Co-op and Race are not implemented. Not smoke-tested on real Discord.

## WordChain (PROPOSED)

Server-side channel game, enabled per channel by a member with Manage Channels. A message is a move only when it is a single English word or exactly two Vietnamese syllables; other chat is ignored. Links: English by last/first letter, Vietnamese by last/first syllable. No word may repeat within a chain and the same player cannot move twice in a row. A chain ends when no unused follower exists and restarts from a CSPRNG-seeded word with at least 20 followers. Reward: 150 Money per accepted move (one paid move per account per 15 s), 500 finisher bonus for ending a chain of at least 8 moves with at least 3 players (one per 10 min). Guild x language bucket: 20,000 capacity, 120,000/hour, full-or-zero. Paid through the shared envelope, so account caps still apply. Unregistered players advance the chain unpaid. Not smoke-tested on real Discord. The numeric values are PROPOSED balancing choices, not frozen by the spec.

## Daily Wordle (PROPOSED)

`g mg daily` opens or shows today's board and `g mg daily <word>` guesses; six guesses, one board per account per Asia/Bangkok day. The secret is a versioned (`v1`) pure function of account id and day over the five-letter common words, so it is deterministic as the spec asks but derivable by anyone who knows the internal account id. A solve pays 2,500 base Money once, directly from the Daily singleton pool: it neither reads nor spends the ordinary hourly bucket or daily cap, and grants no EXP because the spec gives none. A board idle for 10 minutes expires and uses up the day. Daily ignores the one-live-Solo rule and Solo start cooldowns. Hangman and Guessr Daily are not implemented, so the combined Daily pool stays far below the 10,000 cap and no cross-game total is tracked yet. Not smoke-tested on real Discord.

## Daily Hangman (PROPOSED)

`g mg daily hangman` opens or shows today's board; `g mg daily hangman <letter|word>` guesses. One board per account per Asia/Bangkok day with six mistakes. The secret is a versioned (`v1`) pure function of account id and day over the 6-8 letter common words (derivable by anyone who knows the internal account id). A solve pays 2,500 base Money once from the Daily singleton pool, no EXP; a board idle 10 minutes expires and uses up the day. Daily ignores the one-live-Solo rule and Solo cooldowns. With Wordle and Hangman live the Daily pool maximum is 5,000 base Money/day, under the 10,000 cap. Not smoke-tested on real Discord.

## Bomb Party and the multiplayer match container (PROPOSED)

Tables `minigame_matches`, `minigame_match_players`, `minigame_player_leases` and `minigame_bomb_state` implement the minimum of Spec 93.3 needed by Bomb Party: one open match per channel, one lease per player (a player can be in only one multiplayer match), an immutable per-match roster, and the LOBBY, ACTIVE, SETTLED, CANCELLED, EXPIRED states. Deviations, all PROPOSED: the room surface is the channel where the lobby is created, not a private Thread; joining the lobby counts as ready (no separate Ready Check); lobbies hold 2-8 players and expire after 10 minutes; there is no Room Owner management beyond start, no spectators, no persistence of a Room across matches and no SYSTEM_PAUSE. The lease is not checked against Solo games. Restart safety: all state is in PostgreSQL, bomb deadlines are absolute timestamps and a once-per-second sweeper detonates overdue bombs, so a restart resumes the match (an overdue bomb simply explodes after restart rather than being paused); the hidden lifetime is never sent to Discord. Rules implemented: 3 starting lives, 4 maximum, uniform continuous 10-30 s lifetime from a fresh CSPRNG seed, 5 s minimum after a valid pass without resetting a longer remainder, a used-word set for the whole match, a prompt that survives an explosion for at most 3 turns, forfeit on /leave, last alive wins, and a Bonus Alphabet (letters used by at least 1.5% of the words of that language, English or Vietnamese separately) that grants +1 life up to the maximum. After an explosion the bomb moves to the next alive player. Prompts are 2-3 letter fragments with at least 40 English candidates, or Vietnamese syllables with at least 15. NON_MONETARY: no Money, EXP or ledger rows. Automation-risk signals are not collected because Anti-cheat is not built. Not smoke-tested on real Discord; the sweeper and message routing are not covered by automated tests beyond the service-level flow.

## Two Truths and a Lie (PROPOSED)

Built on the Bomb Party match container (migration 0060 adds the `TWO_TRUTHS` game, `points` and the round/vote tables). 3-12 players, seats shuffled once, every player authors once in seat order, then the match settles and the ranking by points is posted. Phase deadlines are the spec defaults only (author 90 s, vote 45 s, reveal 10 s); the Room Owner cannot reconfigure them. Statements and votes are private: they are accepted only from the slash command (`/minigame input:truths submit a | b | c | <lie number>` and `... vote <1-3>`), because a typed text command would be visible to the channel; the three statements are shuffled by a CSPRNG and posted publicly when voting opens. Scoring follows the spec (+1 per fooled voter for the author, +1 per correct voter, no bonus). An author timeout skips the round; a voter timeout is NO_VOTE; a forfeiting author's round is skipped and fewer than two alive players ends the match. UGC limits: 1-180 characters after NFC and whitespace normalization, no mentions, links or invites, three distinct statements; there is no report/moderation flow because operators are not defined yet (blocked with Anti-cheat and Events), and posts use no-ping allowed mentions. NON_MONETARY. Not smoke-tested on real Discord.

## Typing Race Solo (PROPOSED)

`g mg typing [en|vi] [sprint|standard|endurance]` then `g mg type <text>`. Classes follow the spec table (Sprint 35-60 characters, 45 s, 500 Money; Standard 90-140, 90 s, 950; Endurance 180-260, 180 s, 1,400) with the 90 s start-to-start cooldown and the shared Solo envelope. Deviations: prompts are LOCAL_GENERATED random lexicon words rather than curated passages, so no prompt is RANKED_ELIGIBLE and there is no record board; length counts NFC scalar values, not graphemes; the prompt is text (not an image) with a zero-width space after every fourth character, which the validator deliberately does not strip, so pasting fails; one submission ends the run and only NFC plus outer-whitespace trimming are tolerated; rewards are flat per class with no WPM scaling and no benchmark, hold or ban because Anti-cheat is not built. Only English and Vietnamese exist; Typing Relay and Room Race are not implemented. Not smoke-tested on real Discord.

## Typing Race Room (PROPOSED)

`g mg race create [en|vi] [sprint|standard|endurance]`, `join`, `start` (owner), `leave` on the multiplayer match container (migration 0062). 2-8 players share one generated prompt (same engine, class lengths and deadlines as Typing Race Solo, including the zero-width copy-poison). Players type the prompt as a normal channel message; the clock starts when the prompt is posted and a finisher is recorded in server commit order with elapsed milliseconds from the server clock. Wrong tries are ordinary chat and cost nothing. The match settles when every remaining player has finished or at the class deadline and posts the ranking by completion time with the non-finishers listed; there are no ties because commit order breaks them. NON_MONETARY. Not implemented: Typing Relay (co-op), a countdown before the prompt, a Thread surface and other languages. Not smoke-tested on real Discord.

## Wordle Co-op and Race (PROPOSED)

`g mg wroom create [coop|race]`, `join`, `start` (owner), `leave` on the multiplayer match container (migration 0063), 2-8 players, NON_MONETARY, secrets from the same five-letter common-word pool as Wordle Solo. Co-op shares one six-guess board: members post five-letter words as normal channel messages, every valid unseen word is a shared guess with its public marks, and the board settles on a solve, six guesses or 10 minutes without a guess. Race gives each player an independent six-guess board for one secret; guesses are private (slash command only, because a typed message would be public), each player's finish is announced without their guesses, and the race settles when everyone finished or after 5 minutes, ranking solvers by fewer guesses and then earlier finish. Hard Mode, Thread surfaces and a countdown are not implemented. Not smoke-tested on real Discord.

## Hangman Co-op and Race (PROPOSED)

`g mg hroom create [coop|race]`, `join`, `start` (owner), `leave` on the multiplayer match container (migration 0064), 2-8 players, NON_MONETARY, secrets from the 6-8 letter common words (the category/difficulty packs of Rewarded Solo are not used). Co-op shares one board and one six-mistake budget: a member's message that is exactly one letter or a whole answer of the secret's length is a guess (a one-letter chat message from a member is therefore a guess), duplicate guesses are ignored without a mistake, and the board settles on a solve, six mistakes or 10 minutes without a guess. Race gives each player an independent board for one secret; guesses are private (slash only), each finish is announced without the guesses, and the race settles when everyone finished or after 4 minutes, ranking solvers by fewer mistakes then earlier finish. Static gallows stages and a Thread surface are not implemented. Not smoke-tested on real Discord.

## Typing Relay (PROPOSED)

`g mg relay create [en|vi] [sprint|standard|endurance]`, `join`, `start` (owner), `leave` on the multiplayer match container (migration 0065), 2-8 players, NON_MONETARY. One generated prompt (same engine, class lengths, deadlines and copy-poison as Typing Race Solo) is split into balanced contiguous word segments, one per player in seat order; the spec fixes segment ownership and that every member must contribute and a member timeout fails the relay, not an order, so all segments are live at once and each owner types only their own as a normal channel message. The relay wins when the last segment lands (time = latest finish) and fails at the class deadline or when a member with an unfinished segment leaves, listing who is missing. If a generated prompt has fewer words than players the start retries generation up to 16 times before failing. Math Rush Co-op/Room (listed in the command table) has no gameplay semantics in the spec and is not implemented. Not smoke-tested on real Discord.

## Operator enforcement cases (PROPOSED)

Owner decision: operators are identified by the `GRAPHITE_OPERATOR_IDS` environment variable (comma-separated Discord IDs); unset or empty means nobody is an operator and invalid entries are ignored (fail closed). Migration 0066 adds `enforcement_cases` (gating RiskDimension scope, `integrity_policy::EnforcementLevel` rung, UNDER_REVIEW/GUILTY/NOT_GUILTY verdict, reason, who opened/decided/released). A case opens at VERIFY_REQUIRED and climbs one rung per `escalate` through the existing `validate_escalation` (sanctions need a GUILTY verdict as the confirmed review; a ban needs two signals or an objective anomaly). Operators use text commands only (`g op case ...`) and replies go to their DM so reasons never reach a public channel; the player-facing reply uses `render_verdict_lines` so details appear only after a GUILTY verdict. SOFT_FREEZE and above act, scoped per §71: ACCOUNT/ECONOMY/EXPLOIT freezes block every command, an AUTOMATION freeze blocks only AutoMiner/AutoFisher, a CHAT freeze blocks only chat-driven rewards (WordChain); the gate fails closed when its check errors. Lower rungs are recorded for review only because the detectors and CAPTCHA that would apply them do not exist. NOT_GUILTY releases the case. Not implemented: detectors, CAPTCHA, rollback and compensation tooling, an appeal flow, sanction durations, an embed, Events, and chat-XP restriction (the gate only covers WordChain chat rewards). Not smoke-tested on real Discord.

## Math Rush Co-op and Room (PROPOSED)

`g mg mrush create [coop|room] [30-180]`, `join`, `start` (owner), `leave`, migration 0067, NON_MONETARY (no Money, AEXP or Account XP). Both modes reuse the Solo arithmetic generator keyed by the match id, so every board sees the same semantic sequence. Co-op (2-6) shares one stream and one score: any member posts a number in the channel, and `g mg mrush skip` is a vote that needs a strict majority of the players still in the match. Room (2-16) gives each player a private board (slash only: `/minigame input:mrush show|answer <n>|skip`) with individual skips. Default run 60 s, configurable 30-180 s. An answer needs 400 ms on screen and a skip 2 s (the Solo values); wrong answers cost a mistake and never end a board. Room ranking: more correct, then fewer mistakes, then lower aggregate solve time of correct answers; equal on all three is a tie. Players who leave are not ranked. Only the arithmetic profile exists, as in Solo. Not smoke-tested on real Discord.

## Two Truths reporting (PROPOSED)

Migration 0068, table `content_reports`. A participant or any channel spectator files `/minigame input:truths report <harassment|offensive|privacy|spam|other> [note]` (slash only, so the report stays private) against the round in voting or reveal; the three statements, round author, match id, channel and time are stored as evidence and the reporter only for operators. Authorized spectator means anyone who can use the command in that channel. One report per reporter per round, at most five per 24 hours, no self-reports, note up to 300 characters. Operators review with `g op report list|show|close <n> actioned|dismissed|hold|unhold`; closing never punishes (any sanction needs a human enforcement case). Evidence is deleted 30 days after closure by an hourly purge unless an appeal or legal hold is set. Not smoke-tested on real Discord.

## Operator events (PROPOSED)

Migration 0069. `g op event create <global|system|guild=<id>> <aexp|speed> <percent> <minutes> [auto] <name>`, then `schedule`, `start`, `pause`, `resume`, `end`, `cancel`, `list`, `show`. Only Activity EXP and action-speed events exist; Money-reward events are refused until a whitelisted reward-tag hook exists, and Account XP stays at its frozen amount. Concurrent events combine through the shared registry kernel (one counted entry per stack group, default `<scope>:<family>`, additive, clamped to the family cap of 75% AEXP or 33.33% speed). Instant operations read events at commit time inside their transaction; the Partner guild context is the transaction setting `graphite.guild_id` set by the command layer, and Partner events never apply to automation. Downtime: a shared `event_clock` heartbeat row (any shard's tick refreshes it, so one live shard counts as service up); a gap over 30 s extends every ACTIVE event by the gap, a scheduled start inside an outage opens late with its full length, and a paused event keeps its remaining time. Ending or cancelling never reverses committed rewards. Wired now: manual Mining AEXP and action speed, manual Fishing AEXP. Not wired: Fishing action speed (its cooldown policy is not transaction-aware), long-job snapshots at Confirm (no job consumes events yet), fish size/pool and mining-encounter effects, global-quest events. Not smoke-tested on real Discord.

## Enforcement durations, appeals and compensation (PROPOSED)

Migration 0070. `g op case duration <n> 15m|1h|24h|1d|7d|30d|permanent`: temporary durations fit rungs below CONFIRMED_SANCTION, sanction durations (1/7/30 days) need CONFIRMED_SANCTION plus a GUILTY verdict, permanent needs FULL_SUSPENSION_OR_BAN plus GUILTY (which the escalation kernel only allows after review). TEMP_THROTTLE and SCOPE_RESTRICTION act only while a duration is set and unexpired, still scoped by the case scope; SOFT_FREEZE and above block until expiry, and a sanction with no duration keeps blocking (fail closed). Escalating a rung clears the previous expiry. Appeals: `g appeal <case> <statement>` in a DM (works while frozen), only for the owner's GUILTY case, once, within 30 days of the verdict; a human resolves with `g op appeal resolve <id> upheld|overturned`. Overturning clears the verdict, releases the case and records compensation. A NOT_GUILTY verdict does the same. Compensation is a record of the restricted seconds (`g op compensation list|applied <case>`): asset, streak and time-bound benefit correction is still performed by an operator because no owner-approved amounts exist; that part is UNRESOLVED. Not smoke-tested on real Discord.

## Detectors and verification (PROPOSED)

Migration 0071. `AUTOMATION_INTERVAL` reads a player's committed manual Mining/Fishing operation times (last 2 hours, at least 30 intervals): `DETERMINISTIC_TIMING` when the spread is under 50 ms, `COOLDOWN_EDGE` when at least 90% of intervals sit within 150 ms of the shortest one and that one is at least 7.5 s. Thresholds are PROPOSED, not simulated against real play, so the rule is seeded at DRAFT (not run); operators promote it with `g op detector stage` one step at a time (steps back are free). SHADOW/MEASURE only record findings with their numbers; LIMITED_ENFORCEMENT and ACTIVE open a VERIFY_REQUIRED Automation case, which only asks for verification before Automation starts; ACTIVE answers a repeated finding (at least 6 h apart) with TEMP_THROTTLE of 15 min, then 1 h, then 24 h and never goes further without a human. Verification: `g verify` issues a spelled-out arithmetic question (text, accessible, three attempts, five minutes); passing satisfies VERIFY_REQUIRED for 24 h. A failed or expired challenge is recorded only and is never a finding, case or rung. The strong web tier is a single-use token API bound to user, challenge id, scope, issue time and nonce (shared kernel); the hosted page and CAPTCHA provider are owner infrastructure and not built. Not built: Chat/Economy/Exploit/Account detectors, ML assistance, exploit rollback, the verdict embed. Not smoke-tested on real Discord.

## Trivia and Guessr content packs (PROPOSED)

`tools/build_content_packs.py` generates `trivia_v1.json` and `guessr_v1.json` from Wikidata (CC0) through the public SPARQL endpoint. Every item carries its Wikidata entity ids, the source record (name, URL, licence, retrieval date) and a difficulty tier; nothing is written by a model. Families so far: capital of a country, chemical element by symbol, atomic number, and country flag (Guessr), in English and Vietnamese, using only labels that exist in that language (no cross-language fallback). Difficulty is the item's rank by Wikipedia sitelink count within its family and language: top 40% Easy, next 35% Normal, 20% Hard, last 5% Expert (the Ambient distribution). Rejected on build: countries with several or no capital, answers contained in the prompt, hypothetical elements above 118, duplicate ids or prompts, and flags whose answer name would be ambiguous. Answers match exactly after NFC, whitespace collapse and case folding; Vietnamese diacritics are required and there is no fuzzy or LLM judge. The packs are small on purpose: more families (history, science, culture, image/audio Guessr) need rights-checked sources with per-asset licences and are not included. No Trivia or Guessr game mode, scheduler or reward uses the packs yet.

## Voice Werewolf rules engine (PROPOSED)

`werewolf.rs` implements the frozen rules as a pure module (no Discord, storage, clock or voice): the composition table, CSPRNG-driven Fisher-Yates assignment through a caller-supplied `pick`, validated night resolution (Guard no consecutive repeat and self allowed, Wolf plurality with a tie broken only among tied targets, blind one-use Witch heal that needs a victim, separate one-use poison, Seer WEREWOLF/NOT result, Hunter immutable target, Cupid Night 1 pair), full death cascades (Cupid partner, Hunter revenge to a living target only) before the win check, Day nomination/runoff/execute tallies with no RNG, the early-end threshold, the pacing table by original player count and the pre-sampled mask envelope. Roles alive at night start may act even if they die that night; a failed night changes nothing. Spec gaps resolved here, not frozen by the spec: Guard and Witch saving the same victim is a single save and still spends the potion; an Execute vote needs strictly more Execute than Spare votes (a tie spares); a Seer or Hunter cannot target themselves; Wolves may target any living player. Not built: the persisted room and lifecycle, role cards and private surfaces, narration cues, gTTS clip cache, custom MP3 voice packs, voice join and mute control, the Voice Integrity Controller, reports and SYSTEM_PAUSED recovery. Voice needs a Discord voice dependency (songbird) and an audio/TTS pipeline that are not in the workspace; adding them is a separate, reviewed step. No recording or transcription of player voice will be added.

## Trivia Solo (PROPOSED)

Migration 0072, `trivia_solo.rs`. Zero Money, AEXP and Account XP, as the spec requires for Solo Trivia. The player chooses language, difficulty and 1 to 20 questions (default 5, Normal, English); items are drawn without repeats from the embedded pack by the operation seed. Deadlines are 45 s Easy/Normal and 60 s Hard/Expert; answers are whole-message exact after normalisation with Vietnamese diacritics required. A wrong answer reveals the canonical answer and moves on (the spec's attempt rules apply to Ambient, not Solo); a late answer ends the run unscored. The 10 s start floor is enforced from the previous start, and an open run counts as the active solo Minigame for the shared one-live-game guard. Pack coverage is small (capitals, element symbols and numbers), so runs repeat topics; wider content is a content task. Not implemented: topics, Ambient scheduler, Co-op/Room/Team, Guessr.

## Guessr Solo (PROPOSED)

Migration 0073, `guessr_solo.rs`. Only the Flag family exists, from the Wikidata pack. A round allows a single guess (a wrong answer ends it with no reward), so the 195-country answer set cannot be brute-forced by retrying; this is stricter than the spec's silence on attempts. Reward base uses the frozen difficulty anchors (600/900/1,200/1,500), minus 15% of the base per reveal with a 40% floor (at most four reveals), to the nearest 50. The spec's score-band factor (0 / 0.50 / 0.75 / 1.00 / 1.15) has no definition for an exact-match answer, so a correct answer uses 1.00 and no round can reach 1.15. Reveals show the letter pattern, then leading letters. Deadline 60 s (ordinary image/country). Solo economic start cooldown is 90 s start-to-start, enforced with the 30 s cross-game guard shared with the other solo games (`guessr_start_at`). Not implemented: Daily Guessr, Streak, Co-op, Room, image/audio/geography families that need per-asset rights review.

## Werewolf room, text mode (PROPOSED)

Migration 0074, `werewolf_room.rs`. The authoritative state is one JSONB row per match (`minigame_werewolf`), locked with the match row on every action and sweep; roles come from a CSPRNG seed (database `gen_random_uuid` hashed with BLAKE3) with no Owner preference. The night is staged as the specified call script (Night 1 Cupid, Hunter, Guard, Wolves, Witch, Seer; later nights drop Cupid): every window runs its full pre-sampled duration (the pacing table's solo-role mask) whether or not the role is alive or has acted, and night actions resolve together after the last window, so a Witch sees only that a victim exists. Day follows the frozen pacing table: discussion (early end by ceil(2/3 of alive) after 45 s), nomination lock where votes may change, a runoff on a tie, defense (the defendant may end it), then Execute versus Spare. Choices made before a death are kept or dropped individually at resolution, so a mid-night leave never voids the night. A player who leaves a started game dies and the cascade and win check run; this forfeit rule is not in the spec. The Wolves know each other's seats on the role card; Wolf-only private discussion is not built (Wolves coordinate outside the bot until the secret surface exists). Votes are slash-only and public output shows no tallies. Not built: voice room binding and server-mute control, TTS narration and MP3 voice packs (the typed cues in `WerewolfEvent` are the narration script), Voice Integrity Controller, the Ready step, reports, SYSTEM_PAUSED recovery. Voice needs a new dependency (songbird), an audio pipeline and real Discord voice permissions, so it is a separate reviewed step.

## Voice Werewolf tables

Migration 0095, `werewolf_table.rs`, and in the bot `voice.rs` and `werewolf_host.rs`. This replaces the text-mode room; the "not built" lists in the older Werewolf sections are superseded here.

- **Voice**: songbird (the owner's Arsenal fork, pinned by revision, with davey for DAVE) is used for its driver only. Joining is a raw gateway voice-state message, so the vendored serenity 0.12.5 stays; the lockfile also names Arsenal's serenity because songbird's `rustls` feature refers to it weakly, but it is never built. Incoming audio is never decoded.
- **Table**: one per server, because a bot can be in one voice room per server. `create` uses the owner's voice room or makes a temporary one, opens a public thread that is the match channel, and names any missing bot permission. Start needs 6 to 16 players, each Ready and in that room.
- **Reconciler**: once a second the bot compares the database with Discord and repairs joins, mutes, the thread lock, the Wolf channel and the board message. Night mutes everybody, day unmutes the living, defense only the defendant. A mute is recorded before it is made and forgotten after it is lifted, so a crash leaves nobody muted, and a mute somebody else made is never lifted.
- **Wolf channel**: always a temporary permission-isolated text channel, never a private thread, since `MANAGE_THREADS` would bypass one. It exists only during the Wolves' turn, which now lasts the pacing table's Wolf discussion time.
- **SYSTEM_PAUSED**: 5 s without a voice connection stops the phase clock and refuses actions; after 60 s the game goes on with text narration (PROPOSED times). Every line is always posted as text too, so a missing clip never skips a role.
- **Voice Integrity**: an unexpected unmute is undone first. Only an audit-log entry of the last 30 s names a moderator; otherwise nobody is blamed. PROPOSED ladder over 30 days: warning, warning, 10-minute timeout if Discord allows it, then 24 hours without new Werewolf games.
- **Evidence**: day messages are deleted from Discord at night. A copy stays one day, or 30 days when the match was reported (PROPOSED), for `g op werewolf`. Text by the dead and by spectators in the thread is removed while a game runs (PROPOSED).
- **Player-chat TTS is not built.** Reading player text aloud would send it to the external TTS service; only fixed narrator lines go there.
- **Configuration**: `GRAPHITE_TTS_CACHE` (clip folder, default `tts-cache`) and `GRAPHITE_WEREWOLF_VOICE_PACK` (optional folder of `<cue>.mp3`).

The end-to-end test plays a game against the fake Discord with a silent driver. Real audio, DAVE and Discord's own permission behaviour are not verified until the live smoke test.

## Guessr Streak (PROPOSED)

Migration 0075, `guessr_streak.rs`. Flag family only. One guess per question within 60 s: a hit continues the run, a miss or a late answer ends it. Difficulty follows the streak (0-4 Easy, 5-9 Normal, 10-14 Hard, 15+ Expert) with no repeats in a run; when a tier is empty the next unused item of the language is used, and a run that exhausts the language pack ends as a completed run. Reward is the frozen `min(6000, 300 x C + 500 x floor(C / 5))` base Money for C correct answers, paid once at the terminal through the shared envelope (nothing mid-run, nothing at C = 0). The 10 min start-to-start cooldown has its own column and is consumed by an aborted run; every other solo game keeps the 30 s cross-game guard against a Streak start. No reveals. The spec does not say how difficulty moves along a Streak; this ladder is a proposal. A run whose question timed out is still paid for its correct answers: by the next guess, or by the start of the next run, whose receipt reports it.

## Werewolf narration pipeline (PROPOSED)

`werewolf_narration.rs` is a pure library with no Discord voice dependency. Cue texts are fixed strings, so player names and other user text never reach the TTS service. A clip resolves from a validated voice pack first, then the on-disk gTTS cache (keyed by BLAKE3 of language and text), then one fetched gTTS clip that is validated before it is cached. Validation accepts only a clean run of MPEG Layer III frames (optional ID3v2 header and ID3v1 trailer), at most 1 MiB and 30 s; a pack with one invalid or unknown file is rejected whole. A cue that cannot be produced is an error the caller must turn into SYSTEM_PAUSED. Voice room binding, playback, server mute and the Voice Integrity Controller are not built: they need a Discord voice stack (songbird with an Opus build and the DAVE protocol), which is a separate reviewed dependency decision.

## Daily Guessr (PROPOSED)

Migration 0076, `daily_guessr.rs`. One board per account and Asia/Bangkok day: five flag questions chosen as a pure function of account, day and language (versioned `v1`), with difficulty Easy, Easy, Normal, Hard, Expert and no repeats. One guess per question within 60 s; a wrong or late answer scores zero for that question. The spec gives only the 4,000 ceiling and "according to score band", so the payout is `800 x correct` (0 to 4,000), paid once at the end of the board from the Daily singleton pool (Money only, no AEXP, outside the ordinary bucket and the Solo cooldowns). A board that is idle past its deadline is settled by its owner's next input with all later questions counted wrong; a board never settled within its own day is forfeited, so an abandoned board pays nothing.

## Trivia Ambient (PROPOSED)

Migration 0077, `trivia_ambient.rs`. Per-channel persisted scheduler: a channel is due 6 minutes after its last question was asked, claimed or timed out (matches the 10 per hour guild ceiling, which is enforced across all enabled channels of a guild). Human activity within the last 10 minutes gates whether a due channel asks but never moves the timer, a due channel asks at most once after downtime, and bots and webhooks never count. Difficulty is drawn 40/35/20/5, then a content family uniformly, then an item uniformly, skipping the channel's last 100 items; the seed is a database UUID. Windows 35 s Easy/Normal and 50 s Hard/Expert. Deviations: the spec's reaction to wrong recognized candidates is not implemented (chat shares the channel, so every short message would look like a candidate); wrong, unregistered and in-cooldown answers are ignored and the question stays open (a cooldown claim gets an hourglass reaction); a question whose content vanished is dropped without reward. Payment uses the ordinary Minigame bucket and its 60 s per-account claim cooldown; the first-hour and daily caps apply as for other Minigames. Not smoke-tested on real Discord.

## Trivia Co-op and Room (PROPOSED)

Migration 0078, `trivia_room.rs`, on the multiplayer match container. Both modes play five rounds of one question each (the spec leaves the round count open), 2-8 players, answered as plain channel messages that must be the whole exact answer. Co-op shares one team score and uses 45 s (Easy/Normal) or 60 s (Hard/Expert) per question. Room is PvP: the first authoritative correct answer wins the round point and ends the round, with 25 s or 35 s per question. A Room tied at the top after round five plays sudden-death rounds of 30 s among the tied players only (first correct answer wins the match), at most three extra rounds before a shared tie. Wrong and non-member answers are ignored; the spec's invalidation of a question by outsider exact-answer interference is not implemented, and Team-v-Team (equal teams, three submissions per player and question) is not built. Both modes are NON_MONETARY. A room settles early when everyone (Co-op) or all but one player (Room) has left. Not smoke-tested on real Discord.

## Guessr Co-op and Room (PROPOSED)

Migration 0079, `guessr_room.rs`, on the multiplayer match container. Flags only, five rounds of one flag each, 60 s per round, 2-8 players, NON_MONETARY. Co-op is "one shared guess after discussion": any member submits it with `guess` no earlier than 10 s after the flag appears, and the first submission is the team's only guess for the round (correct scores the round for the team). Room uses private guesses (slash command only, a public text guess is refused): one guess per player and round, the round locks when every player still in the room has guessed or the 60 s run out, then all guesses are revealed together and each correct player scores one point; ties are shared and there is no sudden death. A player leaving can complete a round whose remaining players have all locked in. The 10 s discussion window and the round count are proposals; the spec fixes neither. Not smoke-tested on real Discord.

## Trivia Team-v-Team (PROPOSED)

Migration 0080, extending `trivia_room.rs`. An even number of 4-8 players is split into two equal teams when the match starts, alternating by seat order (the spec only says equal teams). Team-v-Team uses the Room deadlines (25 s Easy/Normal, 35 s Hard/Expert) and five rounds; the first correct answer scores the round for the answerer's team and ends it. Each player has at most three valid answer submissions per question; because answers are plain channel messages, a valid submission is a short single-line message (at most 60 characters and five words), so ordinary chat does not use up the allowance, and the fourth and later submissions are ignored. A tie after the last round plays sudden death among everyone (first correct answer wins). The match ends early when a team has nobody left. NON_MONETARY. Not smoke-tested on real Discord.

## Economy funnel detector (PROPOSED)

Migration 0081, `detectors.rs`. `ECONOMY_FUNNEL` flags an account that received `/pay` transfers from at least five distinct accounts within 24 hours, each sent while the sender was less than three days old. It starts in DRAFT and moves through the same stages as the timing detector, but at every enforcing stage it only opens a VERIFY_REQUIRED case in the ECONOMY scope: it never throttles, restricts or sanctions. Volume, a shared guild or one imbalanced transfer alone never trigger it. A pass holds the rule's row lock and commits a finding together with its case. The thresholds are proposals; the spec names the signal but no numbers.

## Multiplayer access and one Minigame at a time

A SOFT_FREEZE or higher case in the ACCOUNT, ECONOMY or EXPLOIT scope now also blocks creating, joining and playing room games; leaving stays possible so that a frozen player never holds up a room. Werewolf needs a registered account; the other room games pay nothing and still accept players without one. A player can be in one Minigame at a time, solo or multiplayer; both sides take the same per-player advisory lock, so two starts at once cannot both succeed.

## Deliveries waiting for space

Rewards that did not fit are now moved into the Item Bag or Catch Bag whenever their owner opens a bag, casts or sells. Stacks move as far as they fit and the rest keeps waiting. The Item Bag lists unique items with their ids, because `/enchant` and `/combine` need them.

## End-to-end tests against a local Discord

`apps/graphite-bot/tests/discord_e2e.rs` runs the real bot binary against an in-process HTTP and gateway stand-in and a database of its own. It needs the `e2e` feature, which is off in normal builds; the variable that redirects the bot does nothing without it, and with it the bot refuses any gateway that is not on 127.0.0.1. The stand-in models only the parts of Discord the bot uses, so it does not replace a smoke test on real Discord.

## Nether portal and bait shop

Migrations 0082 and 0083. `/forge portal` consumes 10 Obsidian and unlocks every Nether depth for the account, once and permanently (spec §28). The five baits are sold in the Normal Shop at the §77.13 prices through content registry v4; the NPC does not buy them back, which the spec does not say either way. `/bait` is a proposed command: the spec defines the rules of active bait but no command for choosing it. The Starter Rod now takes bait through the composed cast route, because §19 gives a basic Rod three bait slots; it still never wears, never breaks and only fishes the Starter Pool.

## Fairness fixes

- Daily Wordle, Hangman and Guessr boards now come from the opening request's private random root and are stored with the board. The former derivation from player id and date could be computed by the player. Boards opened before the change keep their stored answers.
- `/profile` no longer shows Wallet, Bank or Activity EXP points in public (spec: exact balances are private by default). `/balance` stays private.
- Leaderboards rank by Rebirth, then Account XP, and both the leaderboard and the profile show the Rebirth count.
- The Rebirth Activity EXP bonus joins active events in the one capped (1.75x) bucket for manual Mining, Fishing, Quests and Minigames, after the Minigame base budget is reserved. Automation keeps its fixed share of the manual baseline and does not receive it, because the spec sets that share on the baseline. The Rebirth repair-time reduction applies when a repair starts. Grinding is still not applied to repairs.
- An unreleased HARD_FREEZE_REVIEW or higher case in the ACCOUNT, ECONOMY or EXPLOIT scope pauses Bank interest; frozen days are not paid later. Smelt, forge and repair timers are not paused.
- A WordChain channel cannot also run Ambient Trivia; turning WordChain on turns Ambient off there.
- English WordChain still accepts the broad word list, but only entries of the 12dicts common list and their regular inflections pay Money. That list has no names or acronyms (spec: excluded from the profitable lexicon). The Vietnamese list already leaves them out.
- Commands are limited per person to one a second on average with bursts of ten (PROPOSED numbers for the spec's GCRA requirement). A slash command over the limit gets a private notice; a text command is dropped silently. The limiter is per process and in memory.

## Chat XP, storage capacity and Trash Recovery

- **Chat XP** (migration 0084): 15-25 Account XP for an eligible server message, once per player per 60 seconds across all servers. Links, mentions, emoji and custom emoji are not words. PROPOSED floor for "obvious spam": at least three letters, not all the same. The five latest rewarded messages cannot be rewarded again. `/chatxp off` (Manage Channels) blocks a channel. The owner-controlled partner modifier is not built. Clan contribution adds `floor(chat Account XP / 3)` over the week; dividing the weekly sum keeps every remainder, so there is no 30-minute job. Players at the Level cap still contribute, because the message was still eligible.
- **Storage capacity** (migration 0086): `/storage` sells Wallet, Item Bag and Catch Bag levels on the §77.2 curves, one level per confirmed exact price. The Aquarium track waits for the Aquarium.
- **Wallet limit**: Money above the capacity is deposited in the Bank by an ordinary deposit before and after each of the player's commands. Every credit path stays unchanged and nothing is lost, but a Wallet can hold more than its capacity between commands. A withdrawal that would not fit is refused before any fee.
- **Trash Recovery** (migration 0085): `/discard` takes Item Bag stacks and equipment in the Tool Locker; `/trash` lists and restores for 24 hours. PROPOSED limit: 10 entries, and an eleventh removes the oldest for good, so the trash cannot serve as storage. On a true death each stack in the trash is lost with the same 50% chance as one in the Item Bag (PROPOSED); otherwise discarding before a dangerous trip would be free death insurance. Equipment came from the death-safe Tool Locker and stays. Fish are sold instead. Enchant Books stay undiscardable, as they are issued.
- **Favorite and Protected**: `/item mark:` sets or clears them. A marked item cannot be discarded, sold with the catch, consumed by an Anvil or unbound.

## Lottery, Shop books, enchant removal and loot outlets

- **Lottery** (migration 0087): one round at a time across all servers, following spec 4.6 exactly. The random root is fixed when the round opens, so retrying a settlement cannot draw again. Stakes leave through the ordinary Wallet-spend ledger; the prize is one ledger transaction with separate `LOTTERY_STAKES` and `LOTTERY_HOUSE_SUBSIDY` postings. The 90,000 reserve is a compile-time check, because the worst case is fixed at 88,000. PROPOSED: a round also ends as soon as the tenth ticket is sold.
- **Shop books**: `/buy` sells Levels I-V at the canonical book appraisal, which equals the 60,000 anchor times the spec multipliers. Only enchants that a live activity uses are sold. PROPOSED: one of each enchant and level per player per week, by the same rule as other limited stock, instead of a global rotation.
- **Enchant removal**: PROPOSED fee of 20% of the canonical book appraisal and a 50% recovery chance. Every embedded enchant is removable, one per request. A Blank Enchant Book costs 50,000 Money.
- **Rods refuse unsupported enchants**: `/enchant` used to accept books such as Grinding on a Fishing Rod, and that Rod could then no longer cast. The accepted set now equals the composed set on every kind of gear.
- **Alloys**: `/forge alloy` uses the registry recipes. PROPOSED: no fee and no duration, since the spec gives neither and the NPC does not buy alloys.
- **Registry v5** (migration 0088) prices fishing junk (10-25), relics (500-5,000) and monster loot (30 common, 90 uncommon, 250 rare and above). All of them are PROPOSED. The NPC buys junk and relics; monster loot stays a crafting input the NPC does not buy, and its price only lets players trade it on the Market.
- **Sealed loot**: `/open` draws once per unit from a fixed table per bundle or container. The tables are PROPOSED and give only existing, non-Nether items.
- **Starter Leather repair**: PROPOSED one Leather per missing Integrity point, 100 Money and one minute.
- **Expired Market listings** return to the seller by themselves on the maintenance tick, without a fee.

## Combat enchants, survival layers and player settings

- **What is composed**: every Sword and armor enchant of spec 77.7 that the mining fight can express, plus Pickaxe Treasure, Trench, Nuke and Mending. Still refused by `/enchant`: Stabilize, Sparkling, Empowering, Grinding, Mosaic, Carving and Master.
- **Monster gear**: weapon, armor and enchant chances follow the depth table. PROPOSED numbers it does not give: a weapon adds 25% damage, armor removes 20%, an enchanted humanoid hits like a Strong Spider, and the Nether keeps the Obsidian Chasm row.
- **Sword procs** happen only on the main hit of an action, so they never chain. PROPOSED: Burn backfires with 10%, Haste gives a 30% chance of one more hit and never adds to a Petrify hit, Strength adds 30%, absorption is half the enchant level rounded up. A new Burn or Bleed lengthens the current one without restarting its rhythm.
- **Reinforce**: PROPOSED threshold of `16 - level` points, at most two points per hit.
- **Slime and Magma Cube** split once into two halves with half the health and damage. **Silverfish** call one more with 20%. Neither extra monster gives a reward, so splitting cannot be farmed.
- **Endless fights**: after 400 turns the monsters leave without a reward. Before, the whole trip failed.
- **Survival order**: Nine Life or Phoenix, then Totem, then Guardian, then death. Wearing two of Guardian, Nine Life and Phoenix is refused before anything is charged. PROPOSED: Phoenix restores the armor the fight began with.
- **Totem** (migration 0089): used from the Item Bag, 50,000 Money, weekly limited; the price is PROPOSED. `/settings totem:` chooses between leaving at once (default, the trip's loot is lost) and fighting on.
- **Guardian** also voids the trip's loot, breaks the equipped gear and removes Activity Levels exactly as the spec says.
- **Mending** spends only Activity EXP earned by the same trip.
- **Day and Night Walker** use `/settings timezone:`. PROPOSED: Asia/Bangkok by default, day from 06:00 to 17:59, one change per 30 days. An action uses the setting it started with.
- **Pickaxe Treasure** and the Gold Pickaxe raise the weight of gems and Ancient Debris; the percentages add up (PROPOSED reading of the special pool).
- **Trench and Nuke**: their blocks draw from the same table, add pressure, cannot trigger another proc and give no Activity EXP. PROPOSED for Nuke: it never goes off on the Surface, the fall costs one Integrity per ten blocks, and after a collapse the fights and their rewards belong to the deeper depth. The Pickaxe is Broken and Mending cannot repair it on that trip.

## Equipment services: +N everywhere, combine boosts, Master, reroll and Orbs

The specification fixes the probabilities, Master prices, enchant effects and combine formula. The points below fill its gaps and are PROPOSED.

- **+N main stats**: armor multiplies its Integrity and a Rod its line strength, both rounded half up. Raising or lowering armor keeps its Integrity percentage; promotion keeps the +N. Crit follows the table through +30, then a straight line to 35% / 300% at +50, where `/upgrade` stops.
- **Upgrade draws**: success (with Sparkling), then the downgrade, then the Protection Orb, then Stabilize. Stabilize loses a level only when it is what stopped the downgrade. The Orb is spent by every attempt that names it, and refused when the level cannot downgrade.
- **Protection Orbs** (migration 0090): 50,000 / 200,000 / 600,000 Money in the Shop.
- **Combine**: `exp` is computed in 18-digit fixed point, so a chance is the same on every platform. The 95% cap covers only attempts that can fail; a boost that cannot help is refused. The Shadow Walker II row contradicts itself, so a failure destroys one book, as at Level I.
- **Orb recipes**: four matching fishing fragments plus silver and amethyst (Catalyst), amethyst (Normal) or amethyst and platinum (Special). The NPC buys no Orb.
- **Master**: `/master buy` is the EXP Shop. Nuke burnout never outlives its trip, so Master has no burnout to repair.
- **Grinding** rounds material up and shares the 35% time bucket with Rebirth. **Mosaic** pays on claim, from a draw fixed when the repair started; a cancelled repair keeps its flat 80%.
- **Reroll**: 3% of the enhanced appraisal, at least 100 Money. The new roll always replaces the old one. Empowering gives a roll `q` the weight `1 + 0.2 x level x q`. SoulBound gear confirms the largest possible top-up and pays the actual one.
- **Creation Roll**: migration 0014 makes it immutable. Migration 0090 lets a transaction change it for the one item it names in `graphite.reroll_item`; every other write is still refused.

## Migrations are LF on every platform

sqlx checksums the bytes of each migration. Without `.gitattributes`, a Windows checkout turned them into CRLF, so a database migrated by a Windows build refused a Linux build and the reverse (`VersionMismatch`). `migrations/*.sql` is now `eol=lf`. A database first migrated by a CRLF build needs its `_sqlx_migrations.checksum` values replaced once with the SHA-384 of the LF files; the SQL itself is the same.

## Server settings, notifications, privacy and game commands

Migration 0091. Values below are PROPOSED unless the specification fixes them.

- **Server settings**: `/config` needs Manage Server. A prefix has 1 to 5 characters without spaces and cannot start with `/`, `<` or `@`; `g`, `graphite` and a mention always keep working. Limiting Minigames to channels never blocks leaving a game.
- **Server leaderboard**: it lists people who used the bot in that server, because the bot does not request member lists.
- **Notifications** are written by database triggers in the transaction of the event, so a committed sale or payment always has its row. Finished jobs and trips are found by polling. The default is the inbox alone, plus a DM for SECURITY and SYSTEM, which cannot be turned off. Unread sales join one row, a row waits 30 seconds before it is sent, and it is sent once: the inbox is the reliable copy. Read rows are deleted after 90 days, except security, job and trip rows. QUEST, EVENT and ACHIEVEMENT have no source yet.
- **Profiles** look the same to their owner as to others. Money and Activity EXP are private by default. Net Worth is public by default but rounded down to two digits unless the balance is public too, because someone who owns only Money would otherwise show the exact amount.
- **Net Worth** counts Money (with trade escrow, less liability), stacks, active listings and items in open trades at the system appraisal, fish at their stored value, books, forged gear, and machines at what they cost. Starter gear is worth nothing. Materials reserved by a running job are not counted.
- **Restricted accounts** can always read `/case` and `/notifications` and use `/appeal`.
- **Parser fix**: a message whose first character has several bytes, common in Vietnamese, panicked the message handler, which lost its chat XP and game input.

## Aquarium, Pokédex, activity changes, event speed, freezes and starter tools

- **Aquarium** (migration 0092): any fish in the Catch Bag can move in, and back out when the Catch Bag has room for its weight. Its fish cannot be sold until they are taken out, and count toward Net Worth.
- **Pokédex** is derived from fish rows created by a manual cast. Rows survive selling and death, so it needs no table of its own. It shows the count and best weight per species.
- **Switching activity**: after `/mine`, `/fish` waits the full 10 seconds from that action, and the reverse, whatever speed bonuses apply. The same activity still goes down to 7.5 seconds.
- **Event speed** now also shortens `/fish`, in the same capped bucket as Lure and Gold rods.
- **Hard Freeze** on the ACCOUNT, ECONOMY or EXPLOIT scope pauses smelting, forging, repairs and machine trips, as it already paused Bank interest. The five-minute maintenance sweep moves their end times, so up to one sweep at the start of a freeze still counts as working time.
- **Starter tools** work in both machines, as the specification says. They never wear, so Coal, storage and the Experience Pool end the trip.

## Co-op contracts, server and world goals, account deletion

Migrations 0093 and 0094. The specification fixes the co-op goals, reward budget, shares and claim limit, the global target formula, and the 14-day deletion cooldown. The rest is PROPOSED.

- **Co-op contracts**: three a day, the same for everyone. A party joins by an 8-character code or the public queue, its creator starts it, and it then has 24 hours. A contract unit is one cast, one expedition, three blocks or a fifth of a monster. A member below the minimum share gets nothing. Manual actions only.
- **Global weekly objective**: one unit per manual expedition, cast or claimed smelting job. The target counts people with at least ten such actions in the last 14 days and is fixed when the week opens. Reaching it starts a 24-hour event with 10% more Activity EXP, inside the usual event cap; it never touches Money. The five-minute maintenance worker checks it.
- **Server weekly quest**: 500 `/mine` and `/fish` actions in the server by at least three people. Whoever did 25 of them may claim the reward of one Normal weekly quest, once per person and week over all servers.
- **Rare quests** also give a Weathered Crate (Daily) or an Ironbound Chest (Weekly). The daily streak is only displayed.
- **Account deletion** is refused during an open case, trade or game, and while the Clan has other members. Money is burned through the ledger, items are destroyed, jobs and listings are cancelled without a refund. Ledger, operation and enforcement rows stay, with a random number in place of the Discord ID; the only trace of the person is the keyed fingerprint that blocks registration, removed after 14 days. Decisions someone made as an operator keep their ID, because they are the audit trail of other people's cases.

## Languages

Migration 0096, `i18n.rs` and `vi.tsv` in the bot. A reply is written in English and translated as a whole just before it is sent: the English line is the key, so there are no separate key names and the spec's "raw translation key" fallback is the English text itself. The language is the player's own (`/settings language`), then the server's (`/config language`), then Discord's language for slash commands (PROPOSED), then English. Posts that answer nobody, such as a room's next question, use the server's language; notifications use the reader's language when they are sent or read. Slash command descriptions carry a Vietnamese version. Names of items, enchants and games stay English in every language, and a Minigame's question language is still chosen in the game. Werewolf is Vietnamese only, as specified.

## Embeds and buttons

`surface.rs` decides how a finished reply looks. Overviews with more than one line (profile, bags, shop, market, trade, clan, automation, events, cases), every reply with buttons, and any text over Discord's 2,000 characters become an embed; the rest stays plain text (Spec §69). A preview with a price has a Confirm button that runs the same command with that exact price, so the price check of the typed form still decides. A button works once, for 15 minutes (PROPOSED) and only for the person it was shown to; what it does is kept in memory, so after a restart the command has to be run again. Answers to typed commands no longer allow any mention: the library's reply helper had turned `@everyone` and role pings on.

## Minigame modes and records

Migration 0097. Values below are PROPOSED unless the specification fixes them.

- **Hangman** draws a category first and then a secret, so a long category is not more likely. Categorised secrets were written for this project; their difficulty follows the number of different letters (Easy 8 or more, Normal 6 or 7, Hard up to 5). Spaces and punctuation are visible, and a full answer ignores case and punctuation. Rooms and the Daily use Normal.
- **Wordle** answers leave out plain plurals, past forms and a few rude words; every dictionary word can still be guessed. Hard Mode is optional, pays the same, and a guess that breaks it costs no try. The Daily can switch to it until the first guess.
- **Math Rush** has 15 profiles. The answer is always a whole number chosen before the statement, and tests solve each statement again from its text. A slower profile needs fewer correct answers for the same pay band: its weight is 1.0 to 2.0 times arithmetic. Arithmetic pays as before.
- **Typing Race** shows words per minute (five characters are one word).
- **Two Truths**: the owner may set the author time (30 to 180 s) and the vote time (15 to 90 s) when creating the lobby.
- **Records** count finished rewarded games. They pay nothing and are deleted with the account.
- **Errors**: an answer that would contain the text of a database error now says only "Internal error"; the detail goes to the log.

## Minigame rooms

Migration 0098, `minigame_room.rs`. Every multiplayer game except Voice Werewolf shares one lobby.

- **Thread**: a room opens in a private, non-invitable thread, and the channel gets an announcement with a Join button. If the thread cannot be made, the lobby is dropped and the answer names the missing permissions; `create … here` plays in the channel on purpose. One minute after the match (PROPOSED) the thread is archived and locked. Commands typed in the channel find the room opened from it.
- **Ready Check**: everyone but the owner must be ready before the start.
- **Owner**: lock, invite, kick, ban, unban, transfer and close, in the lobby only. A room ends with its match, so the after-match forms of the specification have nothing to act on. Persistent rooms, invite codes, a public queue and spectators are not implemented; the specification makes them optional per game.
- **Trivia** Room and Team threads have a slowmode of five seconds.
- **Fixed**: when someone in the middle of a lobby left and another person joined, two people had the same seat, and Typing Relay could not start. Seats are numbered again at the start.

## Trading equipment, Mob Chest goods, Threat Signature, catch lots and Clan crates

Migrations 0099 and 0100. Values below are PROPOSED unless the specification fixes them.

- **Equipment on the Market and in trades** is listed one piece at a time by its item number and held in escrow. Its tier, level, roll, enchants and durability are shown, and a trade fails if they changed after the offer. Starter, account-bound, SoulBound, Favorite and Protected gear cannot move. Fish are non-transferable by the specification. Enchant Books: see "Enchant Books change hands".
- **Mob Chests** now pay goods for every family. A budget is an expected value: cheap goods fill it with a quantity, and dear goods are won with the matching chance, otherwise half the budget is paid in Money. Goods come from the depth's own ores and monsters. Books follow the acquisition classes (up to level II, III or V by grade, never Mending, Master or combine-only enchants), gear follows the depth and stops at Obsidian. Looting raises only the better goods, by at most 20%.
- **Threat Signature** uses the frozen formula. The specification leaves its two inputs open. Combat power is armor Integrity times Sword damage, compared with killing three ordinary monsters while taking a hit per blow; mining speed is blocks per minute, compared with the ordinary Pickaxe of that depth. The receipt shows it.
- **Catch lots**: junk and treasure from manual casts are lots in the Catch Bag. They count toward its weight at 250 g a unit, are lost whole with a 50% chance on true death, and leave only for the Item Bag (`/catchbag extract`). A lot that does not fit goes straight to the Item Bag. Auto Fisher loot still goes to the Item Bag when it is collected.
- **Auto Fisher Radar** also moves up to 15% of the fish into the heavier half of the size distribution.
- **Clan crates** open at settlement: a Common one is worth 20,000 Money on average, a Rare one 60,000. Each of the top 30% of contributors who reached M1 gets an extra Common crate; with ten active members the first three get a Rare one instead.

## Auto-pull, liabilities and rollback

Migration 0101. Values below are PROPOSED unless the specification fixes them.

- **Auto-pull** (`/settings auto_pull`, off by default) withdraws what a Wallet cost lacks, with the normal fee, in the same ledger transaction. The 500 Money minimum still applies and the surplus stays in the Wallet. It does not run while a liability is owed, and does not cover `/pay`, trades, Market purchases or the mining operating cost.
- **Liabilities** are repaid from the whole Wallet before and after each command and by a worker, also for frozen accounts. Bank Money is taken only once it reaches the Wallet. Deleting an account gives up everything it holds and clears the debt.
- **Rollback** (`g op rollback <operation id>`, then `confirm <reason>`) previews first and runs once. It undoes each player's net Money change: a refund goes to the Wallet; a clawback takes the Wallet, then Bank lots without a fee, then records a liability. It takes back Activity EXP and assets that are still where the operation put them. Assets that moved on open an enforcement case. Bank moves, Catch Bag extraction, Market, Trade, Lottery, account deletion and running jobs are refused.
- **Outbox**: rows are written but no consumer exists. Statistics, quests, achievements and notifications read committed operations, which are the same facts without a second delivery path.

## Achievements, titles and notification sources

Migration 0102. The specification names no catalogue, so all of it is PROPOSED.

- There are 19 visible categories with up to three tiers and three secrets: a Lottery win, a true death and unlocking the Nether. A tier pays 50, 200 or 1,000 Activity EXP once, a secret 200, without Rebirth or event bonuses. Titles are cosmetic.
- A world first exists for the top tier of each visible category. It goes to whoever is evaluated first and is shown anonymously if that player is deleted or hides achievements.
- Players are evaluated every five minutes after they commit something, and when they open `/achievements`.
- An event is announced once to players active in the last 14 days, partner events only in that server.

## More detectors, reward holds and job speed

Migration 0103. Thresholds are PROPOSED and documented in `detectors.rs`. Every rule starts at DRAFT.

- **Reward hold**: Minigame rewards earned while an Automation, Account, Economy or Exploit case is open are stored. They are paid once when the case is released, expires or ends as not guilty, and voided on a guilty verdict. The daily budget stays spent.
- **Job speed** events shorten Smelting, Forge and Repair by up to 33.33%. Smelting Activity EXP now also gets the event and Rebirth bonus in force when the job started.
- **Partner chat XP** is 50% to 150% of the roll, at least 1 XP.

## Minigame room tools

Migration 0104. PROPOSED values:

- A room has a six-character invite code (it passes a locked room but not a ban), up to 20 spectators and 16 queued people. "Play again" belongs to the owner and works until the thread closes, five minutes after the match.
- A pause freezes every running deadline. A restart that took over 5 seconds gives the lost time back.
- Retired content is never served again; running rounds keep it. Generated content cannot be retired.
- Eight correct Math Rush answers in a row under 1.5 seconds require `g verify` before the next rewarded run. This opens no case and holds no reward.

## One lock strength for player rows

Every service locks a `players` row with `FOR NO KEY UPDATE`; only account deletion uses `FOR UPDATE`. Each open operation holds a key-share lock on its player through the foreign key. `FOR UPDATE` waits for that lock, so a trade that returned escrow could deadlock with another command of the same player. `NO KEY UPDATE` still excludes every other service that locks the player.

`apps/graphite-bot/tests/ecosystem.rs` found this. It is an ignored test that runs a crowd of simulated players, deliberate races, operator rollbacks and a bot restart on the fake Discord server, then checks Money, escrow, equipment, clan and deadlock invariants. Run it with `cargo test -p graphite-bot --features e2e --test ecosystem -- --ignored --nocapture`; `GRAPHITE_SIM_PLAYERS`, `GRAPHITE_SIM_SECONDS` and `GRAPHITE_SIM_SEED` change its size.

Account deletion locks the player before it writes its operation row. Two confirmations sent at once otherwise both hold the key-share lock and wait for each other forever.

The simulated players have one of eight natures (pace, patience, curiosity, clumsiness, absences, amounts). Eight squads of four accounts in `tests/ecosystem/raid.rs` try 21 ways to cheat, among them double spending, replayed messages, stolen buttons, swapped trade offers, one item in several places, frozen accounts, fresh accounts, operator commands, malformed input and floods. Six passive accounts must keep everything they do not sell. The report lists how often each trick was tried, how often it reached a working system and how often it paid off; any success fails the test. Response times depend on the machine, so a run beside other heavy work can fail on slow answers alone.

Typed text loses NUL characters before anything reads it, because PostgreSQL text cannot store them.

## Migrations are atomic with their record

Evidence: 102 migration files carry their own `BEGIN;`/`COMMIT;`, while sqlx already runs a file and its `_sqlx_migrations` row in one transaction. The file's `COMMIT` ended that transaction early, so a process that died before the row was written left a change that every later start repeated and failed on ("column already exists"). `PgStore::migrate` now drops exactly that outer pair when it loads a file. The files and their checksums are unchanged, so migrated databases stay valid. New migrations should not carry `BEGIN;`/`COMMIT;`. Regression: `interrupted_migration_postgres`.

## Crowd simulation: vandals and injected faults

`apps/graphite-bot/tests/ecosystem.rs` (ignored, heavy) also runs ten gangs that send random commands with random options, forged buttons, edited and repeated messages, six at a time. With `GRAPHITE_SIM_FAULTS=1` it cuts random database connections inside transactions and kills the bot without warning. Lost answers are then expected; Money, stacks, escrow and the asset journal must still agree. A bot whose database fails during startup exits, so production needs a supervisor that starts it again.

## Enchant Books change hands

Migration 0105. The specification forbids transfer of fish and bound items only, and enchanted gear could already be sold, so finished Enchant Books are now tradeable (PROPOSED). They are listed and traded one at a time by item number through the same escrow as equipment, at their canonical book appraisal. A book that finds the Item Bag full waits with the pending deliveries, and may do so more than once in its life. The NPC still does not buy books.

## Guessr families

PROPOSED. Besides flags, questions ask for the country of a capital (built from the Wikidata facts already in the packs; names that give the answer away are left out) and for the thing an emoji shows (hand-picked, one everyday name with aliases). All modes mix the families, so nobody can pick the easiest one for a reward. The question is in the language of the expected answer.

## Typing prompt as a picture

The specification makes a picture the default prompt of rewarded Solo Typing "where accessibility permits". `picture.rs` draws it as a PNG with the glyphs of `noto-sans-mono-bitmap`; that font lacks ơ, ư and the double marks, so Vietnamese letters are composed from a bare letter and marks drawn in the code. A test requires every Vietnamese letter to be drawable and to differ from every other one. PROPOSED: `g mg typing text` (or `text` in `/typing`) shows the prompt as text with the invisible characters, for screen readers; it earns the same reward. A channel where the bot may not attach files gets the text version by itself, so that a run is not lost.

## Refusals that named the wrong reason

Two answers misled players and were found by the arcade simulation: joining a room during a Solo game said "you are already in a multiplayer match", and Trivia teams with three players said "at least two players are needed". They now name the Solo game and the minimum of four.

## Word lists are read before the bot serves anybody

The word lists were built at first use. For Bomb Party that was inside the transaction that starts a match: it kept rows locked and a connection busy for seconds in a slow build, and with injected connection cuts nearly every first round after a restart failed. `prepare_game_content` now builds all lists before the gateway connects, and the multiplayer games log the cause behind "unavailable right now".

## Arcade simulation

`apps/graphite-bot/tests/ecosystem/arcade.rs` adds ten tables of four regulars who know every answer to the ecosystem simulation. They play every Solo, Daily, multiplayer and channel game, send the same answer several times at once, open two rooms at once, try to rule rooms of others and leave in the middle. Invariants: one Daily reward per game and day, no reward faster than the cooldown or above the published income, no reward from games that do not pay, and nobody held by a match they left.

## Trivia answers from outside

In Trivia Room and Team-v-Team, a person who does not play and posts the exact answer now voids that question (section 93.10). The answer is shown, another question takes its place in the same round, and the tries of Team players start again. PROPOSED: at most two questions are voided in a match, so that an outsider cannot keep it from ending; after that, answers from outside are ignored. Co-op is not competitive and ignores them. The specification also names an "existing spoiler conduct ladder", but defines none, so nobody is punished. This replaces the older note that the rule is missing.

The older note that Radar has no size bias is outdated too: it moves up to 15% of the Auto Fisher catch into the heavier half of the size distribution.

## Market history and the Account-scope detector

`g market history` lists the caller's fifteen latest purchases and sales from the ledger. It does not name the other side, and appraisal never reads it (section 56).

`SANCTION_EVASION` is the first AccountRisk rule (section 71). It looks for a new account that a sanctioned one paid around the time of its case. PROPOSED numbers: younger than seven days, at least 10,000 Money, and no earlier than 48 hours before the case. Only a guilty verdict that still applies counts, so an open review spreads to nobody. Like every rule it starts in DRAFT and only asks for verification. It does not see items moved by Trade or Market.

## Economy simulation (values kept)

`crates/graphite-services/tests/economy_sim.rs` (ignored, heavy) plays days with the real services on a shifted database clock. Seven habits, from 10 minutes to 4 hours a day, play thirty days with seed 1, once from new accounts and once late in the game (`GRAPHITE_ECO_LATE=1`). They now buy Enchant Books in the Shop and apply them. An earlier run without that reported that sinks take only 17% of what faucets make; that number described the simulation, not the game.

| Thirty days | Created | Destroyed | Share destroyed | Supply at the end |
| --- | --- | --- | --- | --- |
| New accounts | 44.34M | 37.97M | 86% | 6.37M |
| Late game | 41.67M | 25.93M | 62% | 15.74M |

- New accounts: NPC sales make 40% of the Money, quests 30% and catch sales 21%. The Shop takes 83% of what is destroyed. The person who never spends holds 4.1M of the 6.37M.
- Late game: catch sales 40%, quests 30%, NPC sales 25%. The Shop takes 82% of what is destroyed. Supply still grows, by 0.4-0.6M a day at the end.
- The Lottery is neutral within noise in both.
- Not played: chat XP, player trade and its fees, Orbs, clans and rebirth. One seed each, so small differences mean nothing.

Decision: no price, reward or goal changes. The supply grows, but people who spend stay between about 0.1M and 0.9M in the early run, and the prices are fixed by the specification. The balance rests on people buying books: watch Shop spending after launch, and look at the PROPOSED quest goals first if it stays low.

## Same-axis bonuses add, SoulBind remembers what was paid

Three rules did not match the owner amendment of 6 December 2026 or the specification:

- **Fishing bonuses.** Treasure, Treasure Bait and Gold Rod multiplied each other, and so did Luck of the Sea, Rare Bait and Gold Rod. Relative bonuses of one axis now add. The Auto Fisher uses the same sum and adds Radar to it; it also ignored the Gold Rod bonus. `fishing_statistics` rolls the whole table against numbers typed by hand from the specification.
- **SoulBind.** Protection was charged again whenever a lost level or roll came back. Migration 0108 stores the highest appraisal paid for since binding, and all five paths that raise an appraisal charge only above it. An item bound earlier starts from its appraisal at the next change. Unbinding forgets the value.
- **Starter Rod.** The Auto Fisher accepted it in every unlocked area. It never breaks, so it fished better water for free. It now works in the Starter Pool only, as in manual fishing.

## Finished quests stop costing time

`/quest` counted the progress of every unfinished quest the player ever had: 171 ms for one year of play, growing every day. Migration 0109 adds the state EXPIRED. A quest is closed one hour after its period when its goal was not reached; a finished one stays claimable.

## Overload and a slow or lost database

PROPOSED numbers, chosen by measurement on one eight-core machine with PostgreSQL beside the bot:

| Setting | Value |
| --- | --- |
| Database connections | 32 (`GRAPHITE_DB_MAX_CONNECTIONS`, 1 to 1000) |
| Longest wait of a command for its turn | 1.5 s, then "busy, try again" |
| Leaderboard kept in memory | 60 s, one refresh at a time |
| Waiting for a connection, a lock, a statement | 5 s, 10 s, 30 s |
| Idle inside a transaction | 60 s |
| Command, background job given up | 45 s, 600 s |

- Without the limit on turns, more commands than the database could answer made every command slow, and the bot stayed slow after the crowd had left.
- Rebirth and the AUTOMATION detector took a second connection while holding one, which can stop the bot when all are in use. Running the tests with one connection finds this kind of mistake.
- One broken account no longer stops interest, debt collection or co-op settlement for everyone else.
- Migration 0107 indexes only open work, because sweeps read whole histories.

## A full Item Bag stops new goods

Specification section 9 wants a bounded TEMP_OVERFLOW. Books were bounded, stacks were not: with a full bag, everything mined or bought waited outside the bag without a limit, and a true death could not destroy it. While anything from an earlier operation waits for Item Bag space, `/mine`, `/buy`, Market purchases and collecting from the Auto Miner or Auto Fisher are now refused. These commands first move in what fits, so making room is enough. Returns, refunds, quest rewards and finished jobs are never refused.

## Costs that grew with the age of an account

Each of these was fine for a new player and slower every month:

- Every deposit makes a bank lot, and interest and withdrawals updated them one by one: 46 s for 10,000 lots and five days of interest, 2.6 s with one statement.
- `/stats` and the achievements counted every operation a player ever made. Migration 0110 stores the totals of finished weeks, so only the last days are counted.
- Each cast locked every fish in the Catch Bag to add up its weight. The sum is now taken without locks, under the player's own lock.
- An English WordChain never runs out of words, so the list of used words, written back whole after every move, only grew: 540 KB of write-ahead log and 115 ms per move at 50,000 words. Migration 0111 keeps one row per word.
- The account lookup behind most commands read every item the player had ever owned, sold fish included, to count seven starter items: 8.8 ms with 30,000 items, 0.1 ms now.
- `/transactions` of a player who was away read everybody's newer ledger lines first: 8.7 s with two million of them, 0.2 ms now that the player's own lines are picked first.
- A clan's weekly contribution read everything its members had ever earned: 0.5 to 1.2 s for seven members with a year of play, 0.1 s with migration 0115, which starts from the week's operations.
- The clan sweep opened a transaction for every clan every few minutes. It now asks only for clans with a finished week.

## What a public answer shows

Specification sections 55 and 67 keep the exact Wallet and durability private. The public answers of `/pay`, `/buy` and `/sell` no longer end with the new Wallet, `/equipment` answers privately, and `g case` typed in a server points to `/case` or a DM, as `g appeal` already did. A typed command cannot be answered privately in a channel, so typing `g balance` or `g bank` there still shows the answer to everyone who reads the channel; the slash command does not.

## Starting an automation trip

Section 43 asks for a preview and a remembered target. `start` now checks the depth, tool, Coal and any trip that is out before it asks the verification question, and shows the most the trip can use: cycles, minutes, Coal and durability, with the DeepSeek limit, Pickaxe class and ore density for the Auto Miner. Storage or the Experience Pool can end a trip earlier. Without a depth it uses the last started one (migration 0113), Surface or the Starter Pool at first. Depths and areas can be given by name.

## Telling people about a new level

Evidence: spec §49 wants a compact public message by default, a private choice for the player and an off switch for the server. Only chat XP announced a level before; mining, fishing, Minigames and quest claims did not, and players had no choice. The line now follows the answer of the command that brought the level. `/settings level_messages:private` and the server switch both move it to the inbox, so the news is never lost. PROPOSED: the inbox category is ACHIEVEMENT, and levels from WordChain moves and Ambient Trivia are not announced. Not smoke-tested on real Discord.

## Sending notifications

Evidence: one round took the 25 oldest due rows every five seconds, inbox-only rows included, so more than five new rows a second made every direct message later and later. Inbox-only rows are now closed in bulk, and only messages count towards the 25. Direct messages and closing room threads run apart from the clock of the games, which they could hold up.

## Owner approval of the PROPOSED values

Owner decision (2026-12-25): the values marked PROPOSED above are approved as the starting values and will be tuned with real play data. They are no longer waiting for review. The label stays in the text to show which numbers did not come from the specification. Detectors stay at DRAFT until an operator promotes them.

## The verification web page

Evidence: spec §73 asks for a strong web check for higher-risk, repeated or suspicious cases, with tokens bound to user, challenge, scope, time and nonce. The token API existed, but nothing issued a link and no page existed. Owner decision (2026-12-25): build the page with Cloudflare Turnstile as a service apart from the bot. Migration 0116.

- **Who gets it** (PROPOSED): an open VERIFY_REQUIRED case with another Automation or Account case in the last 30 days that did not end NOT_GUILTY, or with a second enforcing detector finding since it was opened. A first case keeps the text question. A failed challenge never counts. A text answer cannot stand in for the web check, and without a configured page nobody is sent to one.
- **Link**: `g verify` sends it by DM only. The secret is 256 random bits behind the `#`, so it reaches neither access logs nor referrers; the database keeps its hash. It lives five minutes, passes once, allows ten checks and is withdrawn by the next link. Opening the page changes nothing, so link previews are harmless.
- **Provider**: an answer counts only with the page's own host name, action and challenge id, because Turnstile's own single use is only eventually consistent. An outage, a wrong key or an unreadable answer verifies nobody. The player's IP address is not sent by the page's server.
- **Isolation**: the page has no Discord token, and its database role reaches two tables. If it were taken over, the attacker could mark verifications as passed, but not read or change Money, items or cases.
- **Limit**: a check shows that some person solved it, not that it was the account's owner. The page tells people to continue only if they asked for the link. Binding it to the Discord login would need OAuth.

The page, script and headers were opened in a browser with Cloudflare's public test keys. The server side was tested against a stand-in for siteverify, not with real keys.

## Play again and people who wait in two rooms

Evidence: the room storm test ended in `deadlock detected` in about one run of ten. Two rooms playing again each held the seats they had given out and waited for the other to release a place in its waiting list. "Play again" now moves only the places nobody holds: a held place belongs to somebody who is being seated elsewhere or is leaving the list. If that other change fails, the person has to join the list again.
