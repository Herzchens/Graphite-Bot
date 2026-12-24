# Implementation status

This file is an evidence-based snapshot of what the repository currently implements. It is **not** gameplay/design authority. When this file conflicts with a newer explicit owner correction, the newest normative Master Spec, `docs/PLAN_DEVIATIONS.md`, or executable repository/schema/test evidence, follow the authority order in `AGENTS.md`.

Status sync baseline: phase rows 10-13 and the command list reflect `main` at `a96b1e4` (#260). Other sections are updated by their owning slices.

## Build-order status

| Phase | Scope | Current repository status |
| --- | --- | --- |
| 1 | Identity / ToS / global player / PostgreSQL foundations | Implemented foundation. Global player identity, explicit versioned ToS consent, account deletion with its 14-day cooldown (`/settings delete_account`, migration 0094), migrations, and PostgreSQL-backed startup are present. |
| 2 | Ledger / operations / idempotency / outbox | Implemented core foundation. Operations, request hashes, RNG roots, immutable balanced Money ledger settlement, transactional outbox, Bank deposit/withdraw, Bank interest, and transaction-composable Wallet spend exist. Additional future economy domains still need their owning lifecycles. |
| 3 | Item definitions / instances / storage / equipment | Strong implemented foundation. Immutable pinned ItemDefinition versions, explicit ordinary-equipment classification, ItemInstance ownership, Item Bag/CatchBag/Tool Locker/equipment, pending delivery, structural Creation Roll/+N state, enchant slot capacities, embedded enchants, typed Favorite/Protected flags, and persisted SoulBind state are present. Equip/unequip are live and equip validates the currently implemented equipped-armor enchant conflict family. |
| 4 | Fixed NPC price/content registry | Implemented policy/content foundation through registry v3, including ordinary smelting and advanced Forge stack mappings. NPC liquidation is live through `/sell` (registry `npc_buy_price`, Item Bag stacks, one ledger leg); Shop purchase is live through `/buy` (weekly-limited stock has a PROPOSED per-player cap). Not smoke-tested on real Discord (WordChain included). |
| 5 | Account / Activity progression | Implemented progression foundation. Account XP curve/rewards, transaction-composable Account XP settlement/prelock with exact keyed replay and synchronous Account Level Wallet reward integration, authoritative spendable Activity EXP, transaction-composable AEXP grant/spend/loss and settlement prelock, Rebirth persistence/reset, and fixed-point utility formulas exist. General live progression/chat/gameplay source adapters and progression commands remain pending. |
| 6 | Repair / Forge / Smelt / Enchant / +N / SoulBind | **In progress, mostly live.** `/forge` (including Netherite/Graphite components and promotion), `/repair`, `/smelt`, `/upgrade` (all ordinary gear, Protection Orbs, Stabilize and Sparkling), `/enchant`, `/combine` (Activity EXP and Catalyst boosts, Shadow Walker mutation), `/master`, `/reroll`, `/slot`, `/bind` and `/unbind` are live. Not smoke-tested on real Discord. |
| 7 | Fishing | **In progress, with substantial terminal lifecycle coverage.** Request-key operations, authoritative preflight/RNG, bait settlement, Fish/non-Fish/Finished-Book delivery, progression, Rod consequences, typed operation receipts and transactional terminal audit/outbox exist for the explicitly supported narrow routes. A service-owned terminal router now selects those routes from locked Rod/enchant/bait state instead of caller choice. every modifier loadout of an ordinary Rod (Strengthen, Sharp Hook, Treasure I-X, Unbreaking I-X, Lure I-X, Luck of the Sea I-X, Multicatch, Multi Treasure, Bait Rack, Sturdy/School/Treasure/Rare/Quality Bait, plain Luck, manual Mending I, Gold Rod side-grade) now commits through one composed pipeline with PROPOSED composition formulas (see `PLAN_DEVIATIONS.md`). Automation Mending and shared modifier-cap composition remain fail-closed. `/fish [area]` (also `g fish`) is now exposed by owner instruction; it only reaches the supported terminal router, so unsupported loadouts are rejected before any mutation. |
| 8 | Mining / depletion | **In progress.** `/mine` commits expeditions from Surface to Obsidian Chasm with Starter or ordinary gear (including Gold side-grades, +N tools and armor, Netherite and Graphite): operating cost, pressure, encounters, kill rewards, true-death settlement, one net ledger leg and replay. Composed tool enchants: Efficiency, Fortune, Treasure, Smelt, Trench, Nuke, Unbreaking and Mending. `/forge portal` (10 Obsidian, once per account) unlocks the Nether depths. Not smoke-tested on real Discord. |
| 9 | Combat / monsters / death protection | **In progress.** Armor damage allocation and Unbreaking, encounter pools, mob stats and rewards, a replayable encounter engine and true-death settlement are wired into `/mine`. Composed: Sword tiers and +N, Gold Petrify, every Sword and armor enchant except the upgrade helpers, monster gear, Totem, Nine Life, Phoenix and Guardian. Concrete chest item pools remain pending. Not smoke-tested on real Discord. |
| 10 | Quest / stats / achievements / profile | **In progress.** `/quest` (personal Daily/Weekly boards, co-op contracts, the server weekly quest and the global weekly objective, PROPOSED goals; migration 0093), `/profile` statistics and the global `/leaderboard` with opt-out are live. `/profile` shows PROPOSED cosmetic achievement tiers derived from committed operations. Rewarding or secret achievements, titles and showcase selection remain pending. Not smoke-tested on real Discord. |
| 11 | Market / Trade / Pay | **In progress.** `/pay`, `/market` (stackable registry resources) and `/trade` (Money and stackable resources with escrow) are live. Unique items and Catch Bag lots are not tradeable; whether Market/Trade Money counts toward the `/pay` 24h cap is an open owner decision. Not smoke-tested on real Discord. |
| 12 | Clan | **In progress.** `/clan` membership lifecycle and weekly progression/decay/reward settlement are live. Owner rename (PROPOSED fee, cooldown and old-name reservation) is live. Five weekly Clan quests (PROPOSED goals and rewards) add Weekly Clan XP. Quest rerolls with member votes and Owner escalation are implemented. Crates, top-contributor extras and chat contribution remain pending. Not smoke-tested on real Discord. |
| 13 | Automation | **Started.** `/autominer` and `/autofisher` unlock and track upgrades are live. The 32-Coal hopper can be loaded and emptied. Each machine has its one tool slot (install, swap, remove). Auto Miner trips with a Start challenge and collection are implemented with PROPOSED readings; Drill is applied. Auto Fisher trips (fish, junk and treasure including Enchant Books) and the combined AEXP cap are implemented; every Rod enchant is accepted. Not smoke-tested on real Discord. |
| 14 | Events / modifier registry | **Started (policy kernel only).** Canonical caps, applicability matrix, snapshot semantics and capped same-axis combination. No event scheduler, downtime clock or persistence, and existing Fishing/Mining bonus code is not yet routed through it. |
| 15 | Anti-cheat / CAPTCHA | **Started.** Policy kernel (ladder, detector lifecycle, challenge-token binding, verdict presentation) plus operator case storage (migration 0066): `GRAPHITE_OPERATOR_IDS` (empty = nobody) and `g op case open|escalate|verdict|release|show` (DM replies); SOFT_FREEZE and above block the account per scope. Case durations (temporary 15m/1h/24h, sanctions 1/7/30 days, permanent only at the top rung after a guilty verdict), a DM-only 30-day appeal flow (`g appeal`) and compensation records for false positives are live (migration 0070). A rule-based AutomationRisk detector (`AUTOMATION_INTERVAL`, lifecycle DRAFT to ACTIVE via `g op detector`, starts at DRAFT so it is off) and the Discord-native text verification tier (`g verify`) are live (migration 0071); the strong web tier exists only as a bound single-use token API with no hosted page or provider. An EconomyRisk detector (`ECONOMY_FUNNEL`, migration 0081, also starts at DRAFT) flags accounts paid by many fresh accounts and only ever requests verification. Freezes also block room games. No Chat/Exploit/Account detectors, exploit rollback or embed yet. |
| — | Minigames | **Started.** `/minigame` runs Hangman Solo, Wordle Solo and Math Rush Solo (arithmetic only, PROPOSED bands) on the shared Money/EXP envelope. Operator events (`g op event`: DRAFT/SCHEDULED/ACTIVE/PAUSED/ENDED/CANCELLED; Activity EXP and action-speed families, wired into manual Mining and Fishing AEXP and Mining speed) are live with downtime compensation. Two Truths reports (`/minigame input:truths report`, operator review via `g op report`, 30-day evidence retention) are live. Math Rush Co-op (2-6) and Room (2-16) (`g mg mrush`, 30-180 s, no rewards) are live. Typing Relay (`g mg relay`, 2-8 players, co-op, no rewards) is live. Hangman Co-op and Race (`g mg hroom`, 2-8 players, no rewards) are live. Wordle Co-op and Race (`g mg wroom`, 2-8 players, no rewards) are live. Typing Race Room (`g mg race`, 2-8 players, no rewards) shares its prompt engine. Typing Race Solo (`g mg typing`, EN/VI, three classes, generated prompts) is live. Bomb Party (`g mg bomb`, 2-8 players) and Two Truths and a Lie (`g mg truths`, 3-12 players, private statements/votes via slash) run without rewards on a shared match/lease container. Daily Wordle (`g mg daily`) and Daily Hangman (`g mg daily hangman`) are live: once per day, 2,500 Money each from the Daily pool. WordChain (EN/VI) runs in channels enabled with `/minigame input:wordchain en|vi|off` (Manage Channels). Trivia and Guessr content packs (`graphite_content::packs`, 815 Trivia items and 390 Guessr flag items, en and vi, Wikidata CC0 with entity ids and difficulty tiers) are built and validated; Trivia Solo (`g mg trivia [en|vi] [easy|normal|hard|expert] [1-20]`, then `g mg answer <text>`, practice with zero rewards) uses the Trivia pack; Ambient Open Trivia (`/minigame input:ambient en|vi|off` with Manage Channels; activity-gated persisted scheduler, 10 questions per hour per guild, Easy 800 to Expert 3,000 Money to the first exact correct registered answer) is live in code; Trivia Co-op and Room (`g mg troom create [coop|room] [en|vi] [easy|normal|hard|expert]`, `join`, `start`, `leave`, answers as plain channel messages, five rounds, NON_MONETARY) are implemented; Trivia Team-v-Team (`g mg troom create team ...`, even 4-8 players in two equal teams) is implemented; Guessr Solo for flags (`g mg guessr [en|vi] [easy|normal|hard|expert]`, `g mg guess <country>`, `g mg guessr reveal`) pays Money/AEXP/Account XP on the shared envelope; Guessr Streak for flags (`g mg streak [en|vi]`, `g mg sguess <country>`) settles once at the first miss; Daily Guessr for flags (`g mg daily guessr [en|vi]`, `g mg daily guess <country>`, five questions, 800 Money per correct answer from the Daily pool) is implemented; Guessr Co-op and Room for flags (`g mg groom create [coop|room] [en|vi] [easy|normal|hard|expert]`, `join`, `start`, `leave`, `guess <country>`; five rounds, NON_MONETARY) are implemented; every non-flag family is not. Werewolf is playable in TEXT MODE only (`g mg werewolf create|join|start|leave`; private actions through `/minigame input:werewolf role|bite|protect|poison|inspect|hunt|pair|heal|nominate|early|vote|done`, 6-16 players, no rewards) on the pure rules engine (`graphite_services::werewolf`) with a persisted phase machine (staged night call script, Day nomination/runoff/defense/final vote, GAME_OVER reveal, forfeit on leave). It is NOT the specified Voice Werewolf: the narration pipeline exists as a library (`werewolf_narration.rs`: cue texts in Vietnamese and English, MP3 validation, custom voice pack loading, gTTS fetch with a validated on-disk cache) but nothing calls it yet; no voice room or mute control, no audio playback, no Voice Integrity Controller, no secret Wolf discussion surface, no reports or SYSTEM_PAUSED recovery. A player can be in only one Minigame at a time, solo or multiplayer. Other games and reward holds are not implemented. Command answers are tested end to end against a local stand-in for Discord (`apps/graphite-bot/tests/discord_e2e.rs`). Not smoke-tested on real Discord. |
| 16 | Dedicated design-gated systems | Not active implementation work until their design gate is cleared. Casino and Warden are currently Deferred by explicit owner correction; Deferred systems do not block non-deferred implementation work. |

## Live Discord surface

The executable registers the commands listed in `README.md`.

Text commands use the `g`, `graphite`, server-chosen, or bot-mention prefixes. SoulBind removal also accepts the canonical text token `unbind` and alias `ub`.

Server settings, profile privacy, Net Worth, the server leaderboard and the notification inbox with DM or channel delivery are live (migration 0091). Quest, event and achievement notifications have no source yet.

A feature/policy helper existing in a crate does **not** make its gameplay command live. Registered commands cover only the scope described in the phase table above, and none has been smoke-tested on real Discord.

## Phase 6: current authoritative implementation

### Equipment classification, structural state, and appraisal

The repository now has the state required to resolve ordinary equipment authoritatively inside a caller-owned PostgreSQL transaction:

- immutable ItemDefinition versions carry explicit `is_ordinary_equipment` classification;
- ItemInstances pin an exact immutable definition version;
- owner-scoped resolution locks the ItemInstance and derives classification from that pinned version;
- normalized structural state persists an exact reduced Creation Roll rational and mutable +N level;
- Normal/class and Special/universal enchant slot capacities are persisted per ItemInstance;
- embedded enchants persist canonical identity plus resulting level in typed child rows;
- ordinary Recraft and Enhanced Canonical Appraisal resolvers lock their child state deterministically and fail closed on malformed/impossible persistence.

Canonical appraisal arithmetic remains exact/integer/rational where required: standard base appraisal, Creation Roll, +N appraisal factor, embedded-enchant contribution, Recraft appraisal, and Enhanced appraisal do not use floating-point gameplay authority.

Creation Roll **generation** is still not implemented because the authoritative RNG distribution/quantization mapping is not frozen. Persisting and reading an exact roll does not authorize inventing its generation distribution.

### Enchant state

Implemented foundations include:

- canonical enchant identity/key mapping and conflict scope;
- ordinary enchant placement and slot-family policy;
- authoritative standard finished-book Apply preflight;
- authoritative embedded-enchant Apply state writer;
- exact embedded-enchant removal state writer for an already-proven-removable selection;
- authoritative Slot Orb preflight and successful slot-capacity writer;
- equipped-armor loadout validation for the implemented Guardian / Nine Life / Phoenix conflict family;
- equip-time validation of the prospective equipped armor loadout;
- dormant loadout-scoped survival-core enchant state is allowed on unequipped ordinary armor and validated at activation/equip boundaries;
- standard combine-base and selected special-enchant policy kernels.

These pieces do **not** yet form a live `/enchant` owner. Remaining lifecycle work includes authoritative book/Orb inventory settlement, Money/AEXP where applicable, deterministic operation RNG, full operation/outbox finalization, and unresolved removal/combine semantics where the active sources do not freeze numeric behavior.

`/enchant remove` uses PROPOSED values for the removal fee and the recovery chance (see `PLAN_DEVIATIONS.md`); the exact state writer stays free of any pricing.

### +N upgrade
Implemented:

- exact +N appraisal factor arithmetic;
- frozen +1..+20 base outcome rows;
- Sparkling relative success policy;
- Stabilize downgrade-prevention policy;
- authoritative ordinary upgradeability in the locked appraisal snapshot;
- transaction-composable resolved +N level writer for an already-resolved outcome.

Not implemented as a live attempt:

- complete attempt resource/Money/AEXP settlement;
- deterministic operation-owned RNG composition with all applicable modifiers;
- Protection Orb final numeric prevention composition where the active source does not freeze the missing magnitude;
- deterministic canonical evaluation for `UpgradeAEXP(N) = round10(20 × N^1.55)`;
- Discord command/lifecycle.

The frozen outcome table ending at +20 is **not** a gameplay cap. Above +20 the current probability authority fails closed because no continuation rows/rule are frozen; the repository must not extrapolate or silently inherit +20 probabilities.

### SoulBind

Persisted and authoritative SoulBind infrastructure is now present:

- one-to-one per-ItemInstance SoulBind bound/rebind-cooldown state;
- parent-lock serialization for SoulBind child writes;
- transaction-composable bind/unbind state transitions;
- typed ItemInstance Favorite/Protected flags included in the locked SoulBind snapshot;
- authoritative bind preflight foundation;
- authoritative unbind preflight;
- transaction-composable Wallet spend primitive;
- atomic unbind settlement;
- full service-owned unbind lifecycle with operation/idempotency resolution, exact committed replay, immutable Money ledger, immutable asset event, typed operation receipt, and transactional outbox;
- live Discord `/unbind` plus text `unbind` / `ub` adapter.

The live unbind path derives current Enhanced Canonical Appraisal under the owning transaction, requires the item to be currently SoulBound with Favorite and Protected cleared, charges `ceil(20% × current Enhanced Canonical Appraisal)` from **Wallet only**, refunds no prior binding resources, writes the seven-day per-item rebind cooldown, and commits all canonical effects atomically. Bank is not auto-pulled for this service fee. Replaying the same external Discord delivery returns the committed operation result instead of charging or rewriting state again; reusing the same idempotency key for different input fails closed.

SoulBind **binding** is live through `/bind` for Netherite/Graphite equipment in the Tool Locker (Rebirth >= 1).

True-death SoulBind protection and bound Netherite → Graphite promotion/top-up integration are also not yet complete lifecycle integrations.

### Repair

The pure Repair economic policy and authoritative ordinary Recraft appraisal reader exist, including frozen ordinary tier/slot material math and cancellation refund policy. No live Repair owner currently reserves/settles equipment, materials, Money/AEXP, job timing, modifiers, terminal delivery, operation/outbox, or Discord command.

Starter Leather is repaired by `/repair` at a PROPOSED flat price (one Leather per missing Integrity point, 100 Money, one minute), because the canonical Repair ratio table freezes no Leather ratio. The pure Repair kernel still rejects that tier.

### Forge

Implemented policy/content foundations cover ordinary fresh Forge and advanced Forge/promotion contracts, including same-ItemInstance promotion identity and durability projection. Transactional stack consumption now exists as a reusable primitive.

A live Forge owner is still blocked by unresolved/unfinished lifecycle authority, including fresh Creation Roll generation, complete resource/Money/AEXP settlement, operation-owned RNG for probabilistic outcomes, job/cancellation semantics where applicable, production ItemDefinition/resource bridges, terminal delivery/audit/outbox, and bound-equipment SoulBind top-up integration for positive appraisal promotion.

### Smelting

Implemented foundations include:

- ordinary Smelting heat/fuel/time/AEXP policy;
- versioned ordinary-smelting recipe mappings;
- service-job identity and reservation provenance;
- transaction-composable stack reservation;
- immutable tickless runtime snapshots;
- freeze-aware progress projection interface;
- pure terminal consequence planning;
- transaction-composable exact-version capacity-safe Item Bag delivery/pending delivery.

Smelting is not live. The remaining owner must freeze/resolve production resource ItemDefinitions and stack caps, recipe/output identity, authoritative Hard Freeze overlap tracking, atomic terminal output/raw/fuel/AEXP settlement, operation/outbox finalization, and the higher-level Confirm/command path. No preview/planner is permission to mint output or mutate assets by itself.

## Phase 7: Fishing foundation already present

Fishing is no longer accurately described as having zero implementation. The Services crate contains substantial pure policy/routing work plus authoritative persistent Fishing prerequisites, including current foundations for:

- permanent per-account access for non-default Fishing areas, with Starter Pool implicit by default;
- authoritative first-unlock resolution from persisted Account XP/Rebirth and the currently equipped Rod;
- area unlock policy;
- canonical species and per-area pools, with exact v1 unique Fish ItemDefinitions for every canonical species;
- fish variants;
- catch/treasure branch tables;
- bait catalog/effects, persisted active-bait selection, and transaction-composable per-cast bait consumption/auto-detach;
- rod capability, line strength, catch load, tension and over-cap resolution;
- rod durability and Unbreaking-X policy;
- authoritative transaction-composable durability mutation for the currently equipped Rod after normal wear, Unbreaking prevention, or line-break consequence has already been resolved;
- multicatch and multi-treasure;
- rod Level-X effects;
- Gold rod side-grade modifiers;
- direct fishing enchant-book pool/member/level-resolution weights;
- manual fishing AEXP outcome policy plus transaction-composable successful-cast progression settlement for the frozen 2 Account XP and exact Junk/Treasure/fish-rarity AEXP rewards;
- transaction-composable Account XP and Activity EXP settlement prelocks composed by manual-cast preflight for the future owning cast lifecycle;
- operation-bound manual-Fishing RNG context that pins the persisted operation root under lock, keeps the raw seed private, and exposes only versioned typed semantic-domain draws with stable fish/Treasure slot indices.

The access owner persists only non-default area grants and checks persisted access before current qualification, so later Account Level/Rebirth/Rod changes do not re-lock an already-open area. First unlocks resolve the equipped Rod from the authoritative equipment slot and the exact immutable ItemDefinition version pinned by the ItemInstance; request-provided tier metadata is never authority. Starter Basic remains a separate Pool-only per-cast capability rule rather than a way to qualify a first non-Pool unlock.

The durability writer is a caller-owned transaction primitive rather than a cast owner. It re-resolves and locks the current `FISHING_ROD`, derives ordinary/special identity from the pinned immutable ItemDefinition version, uses an expected-current-durability token to reject stale state, applies exactly one ordinary durability point for a resolved normal cast unless Unbreaking already prevented it, and persists zero durability together with `is_broken` for a resolved line break or final durability point. Starter Basic preserves its canonical NULL-durability unbreakable representation and is accepted only in Starter Pool; line-break consequences fail closed in Starter Pool.

Manual-cast preflight now pins the persisted operation RNG root before extending the transaction through Account XP reward state, area qualification, Activity EXP, and Rod state. This preserves the effective cross-domain order `operation -> player -> balance -> progression -> item`, retains those authoritative row locks in the caller-owned transaction, and gives the future Services-owned cast composition an operation-owned persisted RNG source rather than allowing Discord input, wall-clock timing, or unrelated RNG streams to become authority. The returned progression snapshots are not permission to settle independently or to reuse stale state outside that transaction. The RNG context now exposes only versioned typed Fishing semantic draws: every stage and stable slot derives independently from the same persisted operation root, so unrelated draws cannot shift replay outcomes.

This remains **pre-command Fishing infrastructure**, not a live Fishing system, but the
stateful lifecycle is no longer only provisional. The current executable boundary is:

- external request identity is resolved into the canonical `MANUAL_FISHING_CAST` v1 operation;
  request-key replay reuses the persisted RNG root and typed COMMITTED result;
- preflight owns authoritative area access, progression locks, current equipped Rod/enchant state and
  active-bait settlement in one PostgreSQL transaction;
- deterministic semantic RNG domains own branch/payload/book/fish/quantity/line-break draws already
  frozen by policy, while retry never changes those draws;
- FishInstance, Junk/Treasure payload and Finished Enchant Book delivery are transaction-composable,
  version-pinned and capacity-safe, including lossless pending overflow and exact replay identity;
- successful progression, ordinary/Unbreaking Rod consequences, terminal operation transition,
  terminal asset audit and transactional `fishing.cast.completed` outbox are composed by typed
  terminal owners;
- fully resolved narrow terminal routes currently include Starter Basic, unmodified ordinary,
  Unbreaking X, Strengthen I-X, SharpHook I-X, Treasure X, Bait Rack I-III, Multicatch I-X,
  Multi Treasure I-X, Sturdy Bait and School Bait. Direct Finished Enchant Books are terminal on
  these routes and Multi Treasure preserves independently rerolled Book identities;
- `commit_supported_manual_fishing_cast_request_v1` is the service-owned integration boundary for
  those routes. It derives the route from locked Rod/enchant/bait state, commits PENDING work through
  the corresponding narrow owner, and returns the same typed receipt on COMMITTED replay. Callers do
  not select a terminal method or provide gameplay modifier flags.

The remaining general-cast blockers are deliberately fail-closed rather than approximated:
survived over-cap Fish uses the owner-approved half-up PPM mapping and independent `OverCapCatch` RNG domain (Multicatch/School Bait roll once for the whole batch under a proposed formula); Lure X now commits terminally with the persisted 8,696 ms cooldown;
Lure X has exact speed math but no authoritative persistent manual-cooldown lifecycle; Mending I has
an exact AEXP-per-durability rate but no frozen manual trigger/restore-amount/source ordering; and
Gold Rod, Quality/Rare/Treasure bait, Luck of the Sea, Luck and other multi-source modifier cases
still require the shared Fishing cap/normalization owner. Unsupported lower-level curves and combined
modifier states are likewise not inferred. Consequently no adapter may register or expose live
`/fish` yet.

## Important cross-cutting invariants already enforced

- PostgreSQL is authoritative canonical state; caches/read models are never mutation truth.
- Player and operation identifiers use UUIDv7.
- External Discord delivery keys are used for mutation idempotency; request hashes detect conflicting key reuse.
- Operation rows persist RNG root material before future domain-separated draws are required.
- Manual Fishing preflight pins the persisted operation RNG root under the owning operation lock and keeps the raw seed private; the returned context exposes only the frozen typed semantic-domain API, so arbitrary caller domain strings and shared sequential-stream drift cannot become RNG authority.
- High-value mutation owners use caller-owned PostgreSQL transactions and commit canonical state, ledger/audit records, operation result, and outbox atomically where their full lifecycle is implemented.
- Wallet/Bank/liability and Activity EXP non-negative constraints fail closed at authoritative boundaries.
- Money ledger history is immutable and balanced.
- Bank deposit/withdraw/interest behavior is operation-idempotent and uses deterministic integer/fixed-point arithmetic.
- Item definitions are immutable/versioned and ItemInstances pin exact versions.
- Owner-scoped ItemInstance resolution retains locks only for the caller transaction; classification/appraisal snapshots must not be cached and reused as later mutation authority.
- Capacity-safe stack delivery never silently drops valid assets; overflow becomes keyed pending delivery.
- Concurrent storage mutations serialize before capacity projection.
- Equip/unequip is operation-idempotent and equipment consistency is database constrained.
- Equipped armor enchant conflicts are validated at the active-loadout boundary for the currently implemented conflict family.
- Creation Roll persistence is exact and immutable after creation; generation distribution is deliberately not guessed.
- +N persistence supports the current `u64` representation domain but checked appraisal/policy arithmetic may fail closed on unsupported extreme inputs; representation bounds are not gameplay caps.
- SoulBind child writes serialize through the parent ItemInstance lock.
- SoulBind unbind is now an atomic Wallet/item/ledger/audit/outbox operation with committed replay semantics.
- Account XP settlement is transaction-composable and mutation-keyed; exact replay returns the stored child receipt, cap handling and Account Level reward projection share the canonical progression arithmetic owner, and any synchronous level Money reward uses the existing balanced `LEVEL_REWARD` ledger authority.
- Account XP prelock acquires balance before progression/item state for cross-domain owners that may synchronously pay an Account Level reward; an owning operation with a pre-existing monetary ledger row fails closed under the current one-ledger-row-per-operation schema.
- Activity EXP grant/spend/loss is transaction-composable, mutation-keyed, and source-modifier calculation remains outside the generic settlement kernel to prevent double application.
- Rebirth preserves Activity EXP and resets only the account-cycle XP state defined by the progression owner.
- Permanent Fishing-area access is per account, persists only non-default areas, and is resolved before current unlock qualification so later progression/equipment changes cannot re-lock an unlocked area.
- Fishing Rod durability mutation serializes on the owning operation/player/current ItemInstance/equipment slot, fails closed on stale or malformed state, preserves Starter Basic as Pool-only unbreakable state, and writes zero durability together with Broken state.

## Deliberately unavailable / fail-closed boundaries

The following must not be inferred from nearby policy code:

- SoulBound items pay the 60% appraisal top-up in `/upgrade`, `/enchant` and tier promotion.
- Combine boosts and enchants not listed as composed are unavailable.
- `/slot` is live: it attempts the next locked slot with the frozen Slot Orb table; an Orb in the Item Bag is used first, otherwise it is bought at the point of use (PROPOSED).
- +N works on every ordinary slot. Armor gains Integrity, a Rod gains line strength, Swords and Pickaxes gain their main stat; +50 is a PROPOSED technical ceiling.
- `/forge orb` makes the Enchant Catalyst and both Slot Orbs from fishing fragments; the Shop sells Protection Orbs.
- `/fish` is unavailable despite substantial Fishing policy, permanent area-access state, progression settlement prelocks, pinned operation RNG context, and transaction-composable Rod-durability state work.
- Manual Fishing RNG/preflight now rejects operations whose persisted `kind`/`policy_version` are not the canonical `MANUAL_FISHING_CAST` v1 contract, preventing a pending operation from another gameplay domain from being reused as Fishing RNG authority.
- Services can now create or resume the canonical PENDING manual-Fishing operation from `(Discord actor, external request key, area)`: request hashing is domain-separated and area-scoped, player/kind/version/provenance conflicts fail closed, RNG root creation is one-time, and the caller transaction still owns rollback. COMMITTED replay remains intentionally blocked until a typed terminal Fishing receipt exists.
- A request-owned cast entrypoint now composes that operation resolver directly with Fishing preflight/bait settlement in the same transaction. Adapters no longer need to provide operation/player/RNG identities for pre-terminal work; failed/prepared casts still roll back because the returned pending owner deliberately has no commit path.
- The no-modifier Starter Pool + Starter Basic path can now atomically commit Fish, Junk/non-book Treasure, and direct Finished Enchant Book outcomes into the typed v1 operation result, one terminal asset/audit event and one transactional `fishing.cast.completed` outbox row. Direct Books are unique versioned ItemInstances delivered to bounded Item Bag capacity with lossless pending overflow; all other Rod/area/modifier paths remain pre-terminal.
- A matching request-key retry can now deserialize and integrity-check that committed Starter Basic v1 receipt before any new Fishing preflight/RNG/item/progression mutation. Adapter-safe request resolution returns either a PENDING cast owner or the exact committed typed receipt; malformed/mismatched committed JSON fails closed.
- A zero-modifier ordinary non-Gold Rod cast can now terminally commit landed Fish/Junk/non-book Treasure/direct Finished Enchant Book outcomes with their asset/progression children plus the operation-keyed normal Rod-wear receipt, while line break commits Rod destruction with no successful XP. Survived over-cap Fish resolves through the independent `OverCapCatch` RNG domain. The typed receipt has explicit kind tagging and exact request-key COMMITTED replay.
- The narrow ordinary non-Gold Rod + Unbreaking X-only path can now keep canonical baseline catch odds while resolving the exact operation-pinned 20% normal-wear prevention draw. Lower Unbreaking levels, Gold Rod and any other modifier remain fail-closed; line-break destruction bypasses Unbreaking. Its selected-outcome path now also composes landed Fish/Junk/non-book Treasure assets and successful progression with the same replay-safe Unbreaking durability receipt; line-break and direct-Book boundaries remain explicit.
 The fully resolved variants can now also commit atomically into an explicitly tagged Unbreaking-X terminal receipt: landed Fish/non-Fish/direct Finished Book outcomes persist the pinned 20% wear draw with matching durable Rod receipt, line break commits destruction without successful XP, and request-key retry replays the exact committed receipt. Survived over-cap Fish resolves through the independent `OverCapCatch` RNG domain.
- Strengthen I-X now has a narrow selected-outcome owner and terminal contract: it keeps baseline branch/Fish identity, feeds the authoritative +4% line-strength-per-level rational into capability/line-break routing, and fully resolved landed Fish/Junk/non-book Treasure/direct Finished Book or line-break outcomes can commit atomically with the exact Strengthen level, typed operation receipt, operation-keyed ordinary Rod wear, terminal audit/outbox and request-key replay. Survived over-cap Fish resolves through the independent `OverCapCatch` RNG domain; Gold, bait, and additional enchant combinations remain fail-closed.
- SharpHook I-X now has a narrow selected-outcome owner and terminal contract: baseline branch/Fish identity and line-break stay unchanged, while over-cap Fish uses the exact +2 percentage-points-per-level rational catch policy. Fully resolved within-capability Fish, Junk/non-book Treasure, direct Finished Book and line-break outcomes can commit atomically with the exact SharpHook level, typed operation receipt, operation-keyed ordinary Rod consequence, terminal audit/outbox and request-key replay. Survived over-cap Fish resolves through the independent `OverCapCatch` RNG domain using the half-up PPM conversion; Gold, bait and additional enchants remain fail-closed.
- Sturdy Bait now has a selected-outcome owner and terminal contract for an ordinary non-Gold Rod with no enchants and exactly one consumed Sturdy unit: branch/Fish identity remain baseline, effective line strength uses x1.10, and final line-break chance uses x0.90 through the existing fixed-point/PPM kernel. Fully resolved Fish, Junk/non-book Treasure, direct Finished Book and line-break outcomes atomically persist the exact bait-settlement receipt, output/progression, one ordinary Rod consequence, terminal audit/outbox and request-key replay; retry cannot consume a second bait unit, reissue a Book, or wear the Rod twice. Survived over-cap Fish resolves through the independent `OverCapCatch` RNG domain; other consumed bait, Gold Rod and Rod enchants fail closed.
- School Bait now has a selected-outcome owner and terminal contract for an ordinary non-Gold Rod with no enchants and exactly one consumed School unit: the frozen 2/25 proc maps exactly to 80,000 PPM, adds at most one independently rolled same-area fish on Fish branches, aggregates CatchLoad across the resulting one or two fish, settles successful Fish progression once, and keeps one Rod durability event. Fully resolved Fish/non-Fish/direct Finished Book/line-break outcomes atomically persist exact bait settlement plus the School quantity draw when applicable, terminal audit/outbox and request-key replay; retry cannot consume another bait unit, reroll quantity, or reissue a Book. The School proc is not sampled on non-Fish branches; survived over-cap Fish now resolves for the whole rolled school through one `OverCapCatch` roll (proposed formula); other consumed bait, Gold Rod and Rod enchants remain fail-closed.
- `/combine` is live for two same-level books using the frozen base table, extra Activity EXP, the Enchant Catalyst and the Shadow Walker mutation, with exact fee confirmation, deterministic outcome draws and request-key replay.
- Manual Mining composes Sharpness and Unbreaking on Swords, Efficiency, Fortune, Smelt and Unbreaking on Pickaxes, and Protection and Unbreaking on armor; `/enchant` accepts only these on that gear. Levels I-IX scale linearly (PROPOSED).
- Lure X now has a narrow selected-outcome owner for an ordinary non-Gold Rod with no bait or other enchants: its frozen +15% speed rating feeds the existing shared action-speed bucket and produces the exact 8,696 ms manual cooldown without changing branch/Fish/capability semantics. Levels I-IX and combined loadouts are now served by the composed route under the owner-approved linear per-level policy (PROPOSED, see `PLAN_DEVIATIONS.md`); Gold Rods also use the composed route.
- Bait Rack I-III now also has a no-consumed-bait selected-outcome owner and terminal contract: its capacity-only enchant state leaves baseline catch/Fish/capability semantics unchanged. Fully resolved Fish, Junk/non-book Treasure, direct Finished Book and line-break outcomes atomically persist the exact Bait Rack level, existing asset/progression/Rod children, terminal audit/outbox and request-key replay. Survived over-cap Fish resolves through the independent `OverCapCatch` RNG domain; Gold, consumed bait and additional enchants remain fail-closed.
- Multicatch I-X now has a selected-outcome owner and terminal contract: its pinned PPM count produces 1-5 independently rolled FishInstance candidates, aggregate CatchLoad owns capability/line-break, successful multi-fish landing settles one progression receipt using the base-fish AEXP cap basis, and the cast still applies exactly one ordinary Rod durability event. Fully resolved Fish/non-Fish/direct Finished Book/line-break outcomes atomically persist exact level plus validated count-draw provenance when a Fish quantity exists, terminal audit/outbox and request-key replay without rerolling, reissuing a Book, or second wear. Survived over-cap Fish resolves through the independent `OverCapCatch` RNG domain; Gold, bait and additional enchants remain fail-closed.
- Multi Treasure I-X now has a selected-outcome owner and terminal contract: the existing pinned repetition count drives independently rerolled Treasure payloads, successful Treasure progression uses the landed-count cap, and Fish/Junk remain baseline with one ordinary Rod event. Repeated direct Finished Enchant Books now become 1-3 independent typed unique ItemInstances with contiguous treasure-slot provenance and can commit atomically with the exact Multi Treasure level; request-key replay returns the same item identities without reissue. Survived over-cap Fish resolves through the independent `OverCapCatch` RNG domain; Gold, bait and additional enchants remain fail-closed.
- Treasure X now has a narrow selected-outcome owner and terminal contract for an ordinary non-Gold Rod with no bait or additional enchants: the exact +80% relative Treasure multiplier is normalized as integer CatchBranch weights `880:85:63` (Fish:Junk:Treasure) on the pinned branch RNG domain, while Fish identity/capability and internal Treasure results keep their existing owners. Fully resolved Fish, Junk/non-book Treasure, direct Finished Book and line-break outcomes can commit atomically with typed Treasure-X provenance, progression, one operation-keyed ordinary Rod consequence, terminal audit/outbox and request-key replay. Survived over-cap Fish resolves through the independent `OverCapCatch` RNG domain; lower Treasure levels and combined modifier/cap cases remain fail-closed.
- Luck of the Sea X now has exact pre-cap inputs for both affected axes: Junk relative weight uses the frozen -30% factor and Rare-or-better species rows use the frozen +60% factor. It deliberately does not normalize/sample either pool or create a selected-outcome owner until shared Fishing modifier-cap composition is authoritative.
- Direct Fishing Enchant Books now have an authoritative asset lifecycle instead of identity-only preview state: `enchant.book.finished` is a non-stackable versioned unique ItemDefinition, each issued Book has immutable typed `(enchant_key, level)` child state, one unique ItemInstance consumes one Item Bag slot, full bags preserve the exact item in TEMP_OVERFLOW through an item-linked PENDING delivery, and a FIFO claim owner moves the same item into Item Bag when capacity exists. Delivery and claim are operation-keyed/replay-safe; an older unresolved unique Item Bag delivery blocks later unique issuance to bound overflow. Fishing Book terminal receipts validate contiguous treasure slots, canonical pool/level membership, exact Book definition/version, Treasure AEXP landed count, progression ownership and pending linkage before commit. Transfer/NPC/discard flags stay fail-closed until those Book lifecycles have separate authority.
- `/discard` and `/trash` give a 24-hour recovery window for Item Bag stacks and Tool Locker equipment (at most 10 entries). `/storage` sells Wallet, Item Bag and Catch Bag capacity, and Money above the Wallet capacity moves to the Bank. Eligible chat earns Account XP once a minute; `/chatxp` blocks a channel.
- `/lottery` runs one shared ten-ticket round with an automatic draw. `/buy` lists the Shop and sells Enchant Books I-V and Blank Enchant Books; `/enchant remove` takes an enchant off and can try to save it. `/forge alloy` and `/open` convert stacks, and `/sell` accepts fishing junk and relics. Expired Market listings return by themselves.
- resources without authoritative production ItemDefinition stack caps must not be activated merely because content/policy keys exist.
- Casino and Warden are Deferred and must stay unavailable until the owner explicitly reactivates/designs them.

- `/quest` is live for personal Daily/Weekly boards (view, claim all completed, reroll), co-op contracts, the server weekly quest and the global weekly objective, with PROPOSED objective goals.

- `/profile` shows level, Activity EXP and statistics derived from committed operations; `/leaderboard` is the global Account level board with opt-out. Per-guild boards, Net Worth, showcase and Achievements are not implemented.

- `/market` is live for stackable registry resources (browse, list, partial buy, cancel/reclaim). Unique items, Catch Bag lots and Direct Trade are not implemented.

- `/trade` is live for Money and stackable resources with escrow, revisioned confirmation, fee and timeout. Unique items are not tradeable.

- `/autominer` and `/autofisher` offer unlock, upgrades, Coal and the tool slot; both machines run trips; the Radar size-tail bias is not applied.

- `/clan` covers creation, join modes, roles, kick/leave/transfer/disband and a derived weekly contribution view. A maintenance tick settles weekly progression, decay and member/owner rewards. Clan quests, crates, chat contribution and rename are not implemented.

## Maintenance rule

Update this file when a merged slice materially changes what is actually executable, persisted, or authoritatively transaction-composable. Do not copy every pure helper into the phase table, and do not describe a preview/preflight/writer as a live feature unless an owning lifecycle and application adapter actually expose the complete safe mutation path.
