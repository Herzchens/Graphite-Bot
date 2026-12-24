//! Plays weeks of the economy with the real services and reports whether Money inflates.
//!
//! Every simulated person has a clock of their own inside PostgreSQL, so nobody waits for a
//! cooldown and a day passes in seconds. Ignored by default; it creates its own database.
//!
//! `cargo test --release -p graphite-services --test economy_sim -- --ignored --nocapture` with
//! `DATABASE_URL`, and optionally `GRAPHITE_ECO_DAYS`, `GRAPHITE_ECO_COPIES`, `GRAPHITE_ECO_SEED`.
//! `GRAPHITE_ECO_LATE=1` starts everybody at level 200 with the materials of Obsidian gear.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Display;

use graphite_economy::{BankInterestService, BankService};
use graphite_items::ItemService;
use graphite_services::{
    ALL_MINING_DEPTHS, AdvancedForgeAction, AdvancedForgeStackRecipe, AutomationPurchase,
    EquipmentSlot, EquipmentTier, FishingArea, Machine, ManualMiningOutcome, RepairAction,
    RepairError, SmeltAction, SmeltFuelKind, StorageTrack, UpgradeAttemptAction,
    UpgradeAttemptError, WordleInput, commit_advanced_forge_request_v1,
    commit_automation_fuel_request_v1, commit_automation_purchase_v1, commit_automation_start_v1,
    commit_automation_tool_request_v1, commit_catch_sale_request_v1,
    commit_enchant_book_request_v1, commit_forge_claim_request_v1, commit_forge_start_request_v1,
    commit_lottery_ticket_request_v1, commit_manual_mining_request_v1, commit_miner_collect_v1,
    commit_nether_portal_request_v1, commit_npc_sale_request_v1, commit_quest_claim_request_v1,
    commit_repair_request_v1, commit_shop_buy_request_v1, commit_smelt_request_v1,
    commit_storage_upgrade_request_v1, commit_supported_manual_fishing_cast_request_v1,
    commit_upgrade_attempt_request_v1, commit_wordle_request_v1, forge_recipe,
    issue_miner_challenge, load_machine, load_quest_boards_v1, lottery_sweep_v1,
    parse_enchant_name, settle_due_clan_weeks, shop_book_price, storage_upgrade_quotes_v1,
    wallet_room_v1,
};
use graphite_store::{PgStore, TosDocument};
use sqlx::PgPool;
use uuid::Uuid;

/// Attempts between two decisions, about four minutes of play.
const BLOCK: u32 = 20;
const ARMS: usize = 22;

/// How a person earns and spends.
#[derive(Clone, Copy)]
struct Habit {
    name: &'static str,
    /// Mining and Fishing attempts a day; six are about one minute.
    actions: u32,
    /// Percent of attempts spent fishing.
    fishing: u64,
    /// Percent of the Money above daily needs that goes into upgrades.
    spends: i64,
    games: u32,
    tickets: u32,
    /// Percent of attempts that a script saves: it always picks the best place.
    optimal: bool,
}

#[rustfmt::skip]
const HABITS: [Habit; 7] = [
    Habit { name: "casual, 10 min/day", actions: 60, fishing: 50, spends: 50, games: 2, tickets: 0, optimal: false },
    Habit { name: "regular, 40 min/day", actions: 240, fishing: 50, spends: 60, games: 3, tickets: 0, optimal: false },
    Habit { name: "miner, 2 h/day", actions: 720, fishing: 5, spends: 60, games: 1, tickets: 0, optimal: false },
    Habit { name: "fisher, 2 h/day", actions: 720, fishing: 95, spends: 60, games: 1, tickets: 0, optimal: false },
    Habit { name: "hoarder, 1 h/day", actions: 360, fishing: 50, spends: 0, games: 2, tickets: 0, optimal: true },
    Habit { name: "gambler, 40 min/day", actions: 240, fishing: 50, spends: 20, games: 5, tickets: 6, optimal: false },
    Habit { name: "optimizer, 4 h/day", actions: 1_440, fishing: 50, spends: 70, games: 5, tickets: 0, optimal: true },
];

struct Dice(u64);

impl Dice {
    fn below(&mut self, limit: u64) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut x = self.0;
        x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        (x ^ (x >> 31)) % limit
    }
}

struct Person {
    store: PgStore,
    admin: PgPool,
    habit: Habit,
    discord: u64,
    id: Uuid,
    dice: Dice,
    /// Seconds this person's clock is ahead of the real one.
    ahead: f64,
    keys: u64,
    /// Income per attempt of each place, and the day until which it is refused.
    income: [Option<f64>; ARMS],
    closed: [u32; ARMS],
    /// Index into `TIERS` of the next piece for each of `SLOTS`.
    next: [usize; SLOTS.len()],
    forged: [bool; SLOTS.len()],
    /// Starts at the highest level with the materials of Obsidian gear, and promotes it.
    late: bool,
    promoted: [u32; 2],
    deaths: u32,
    refusals: BTreeMap<String, u64>,
}

macro_rules! run {
    ($me:ident, $f:ident $(, $arg:expr)*) => {{
        let key = $me.key();
        let tx = $me.store.pool().begin().await.unwrap();
        $f(tx, $me.discord, &key $(, $arg)*).await
    }};
}

const SLOTS: [EquipmentSlot; 7] = [
    EquipmentSlot::Pickaxe,
    EquipmentSlot::FishingRod,
    EquipmentSlot::Sword,
    EquipmentSlot::Helmet,
    EquipmentSlot::Chestplate,
    EquipmentSlot::Leggings,
    EquipmentSlot::Boots,
];
/// Pickaxe, Rod and Sword: what everybody forges. Armor is forged in late play only.
const TOOLS: usize = 3;
/// Inputs of Netherite and Graphite that late players keep instead of selling.
const RARE: [(&str, i64); 6] = [
    ("resource.netherite_scrap", 64),
    ("resource.ingot.gold", 16),
    ("resource.ingot.titanium", 200),
    ("resource.ingot.tungsten", 200),
    ("resource.gem.onyx", 400),
    ("resource.gem.diamond", 400),
];
const TIERS: [EquipmentTier; 6] = [
    EquipmentTier::Stone,
    EquipmentTier::Copper,
    EquipmentTier::Iron,
    EquipmentTier::Diamond,
    EquipmentTier::Obsidian,
    EquipmentTier::Netherite,
];

impl Person {
    fn key(&mut self) -> String {
        self.keys += 1;
        format!("eco:{}:{}", self.discord, self.keys)
    }

    /// A refusal is part of play; it is counted, and a database error stops the run.
    fn refused(&mut self, what: &str, error: &impl Display) {
        let text: String = error
            .to_string()
            .chars()
            .map(|c| if c.is_ascii_digit() { '#' } else { c })
            .collect();
        assert!(!text.contains("database error"), "{what}: {error}");
        *self
            .refusals
            .entry(format!("{what}: {text:.90}"))
            .or_default() += 1;
    }

    async fn pass(&mut self, seconds: f64) {
        self.ahead += seconds;
        sqlx::query("UPDATE sim_clock SET ahead = make_interval(secs => $2) WHERE who = $1")
            .bind(format!("p{}", self.discord))
            .bind(self.ahead)
            .execute(&self.admin)
            .await
            .unwrap();
    }

    async fn money(&self) -> (i64, i64) {
        sqlx::query_as("SELECT wallet, bank FROM player_balances WHERE player_id = $1")
            .bind(self.id)
            .fetch_one(self.store.pool())
            .await
            .unwrap()
    }

    async fn held(&self, key: &str) -> i64 {
        sqlx::query_scalar(
            "SELECT COALESCE(SUM(quantity), 0)::BIGINT FROM item_stacks \
              WHERE player_id = $1 AND definition_key = $2 AND location = 'ITEM_BAG'",
        )
        .bind(self.id)
        .bind(key)
        .fetch_one(self.store.pool())
        .await
        .unwrap()
    }

    /// The gear of this slot that is not a starter, best first: `(id, equipped, durability share)`.
    async fn gear(&self, slot: EquipmentSlot) -> Vec<(Uuid, bool, f64)> {
        let family = match slot {
            EquipmentSlot::Pickaxe => "equipment.pickaxe.%",
            EquipmentSlot::Sword => "equipment.sword.%",
            EquipmentSlot::Helmet => "equipment.armor.%.helmet",
            EquipmentSlot::Chestplate => "equipment.armor.%.chest",
            EquipmentSlot::Leggings => "equipment.armor.%.legs",
            EquipmentSlot::Boots => "equipment.armor.%.boots",
            EquipmentSlot::FishingRod => "equipment.rod.%",
        };
        sqlx::query_as(
            "SELECT i.id, i.location = 'EQUIPPED', \
                    (i.current_durability::FLOAT8 / NULLIF(i.max_durability, 0))::FLOAT8 \
               FROM item_instances i \
              WHERE i.owner_player_id = $1 AND i.definition_key LIKE $2 \
                AND i.definition_key NOT LIKE '%.starter' \
                AND i.location IN ('EQUIPPED', 'TOOL_LOCKER') \
              ORDER BY i.created_at DESC",
        )
        .bind(self.id)
        .bind(family)
        .fetch_all(self.store.pool())
        .await
        .unwrap()
    }

    async fn equip(&mut self, item: Uuid) {
        let key = self.key();
        let items = ItemService::new(self.store.clone());
        if let Err(error) = items.equip(self.discord, item, &key).await {
            self.refused("equip", &error);
        }
    }

    async fn equip_starter(&mut self, family: &str) {
        let starter: Option<Uuid> = sqlx::query_scalar(
            "SELECT id FROM item_instances WHERE owner_player_id = $1 AND location = 'TOOL_LOCKER' \
                AND definition_key LIKE $2 AND definition_key LIKE '%.starter' LIMIT 1",
        )
        .bind(self.id)
        .bind(format!("equipment.{family}.%"))
        .fetch_optional(self.store.pool())
        .await
        .unwrap();
        if let Some(starter) = starter {
            self.equip(starter).await;
        }
    }

    fn slots(&self) -> usize {
        if self.late { SLOTS.len() } else { TOOLS }
    }

    /// Materials of the next pieces of gear, which are not sold.
    fn wanted(&self) -> HashMap<&'static str, i64> {
        let mut wanted = HashMap::from([("resource.coal", if self.late { 800 } else { 40 })]);
        if self.late {
            wanted.extend(RARE);
        }
        for (slot, next) in SLOTS.iter().zip(self.next).take(self.slots()) {
            if let Some(tier) = TIERS.get(next)
                && let Ok(recipe) = forge_recipe(*tier, *slot)
            {
                for (key, units) in recipe.materials {
                    *wanted.entry(key).or_default() += units;
                }
            }
        }
        wanted
    }

    async fn sell(&mut self) {
        if let Err(error) = run!(self, commit_catch_sale_request_v1) {
            self.refused("sell catch", &error);
        }
        let wanted = self.wanted();
        let stacks: Vec<(String, i64)> = sqlx::query_as(
            "SELECT s.definition_key, SUM(s.quantity)::BIGINT FROM item_stacks s \
               JOIN active_content_registry a ON TRUE JOIN npc_price_entries n \
                 ON n.policy_version = a.version AND n.content_key = s.definition_key \
              WHERE s.player_id = $1 AND s.location = 'ITEM_BAG' AND n.npc_buy_price IS NOT NULL \
              GROUP BY 1",
        )
        .bind(self.id)
        .fetch_all(self.store.pool())
        .await
        .unwrap();
        for (key, held) in stacks {
            let ingot = key.replace(".ore.", ".ingot.");
            let keep = wanted
                .get(key.as_str())
                .or_else(|| wanted.get(ingot.as_str()))
                .copied()
                .unwrap_or(0);
            if held > keep
                && let Err(error) = run!(self, commit_npc_sale_request_v1, &key, Some(held - keep))
            {
                self.refused("sell", &error);
            }
        }
    }

    /// After a true death: back to starter gear, forge the same tiers again, and keep away from
    /// the place for a week.
    async fn recover(&mut self, arm: usize, day: u32) {
        self.deaths += 1;
        for (at, family) in ["pickaxe", "rod", "sword"].into_iter().enumerate() {
            if self.gear(SLOTS[at]).await.is_empty() {
                // Dying again before the new piece is forged loses nothing more.
                if std::mem::take(&mut self.forged[at]) {
                    self.next[at] = self.next[at].saturating_sub(1);
                }
                self.equip_starter(family).await;
            }
        }
        self.closed[arm..16].fill(day + 7);
    }

    async fn attempt(&mut self, arm: usize, day: u32) -> bool {
        self.pass(10.1).await;
        let error = if arm < 16 {
            match run!(
                self,
                commit_manual_mining_request_v1,
                ALL_MINING_DEPTHS[arm]
            ) {
                Ok(receipt) => {
                    if receipt.outcome == ManualMiningOutcome::TrueDeath {
                        self.recover(arm, day).await;
                    }
                    return true;
                }
                Err(error) => error.to_string(),
            }
        } else {
            use FishingArea as A;
            let area = [
                A::StarterPool,
                A::River,
                A::Lake,
                A::Coast,
                A::DeepSea,
                A::Abyss,
            ][arm - 16];
            match run!(self, commit_supported_manual_fishing_cast_request_v1, area) {
                Ok(_) => return true,
                Err(error) => error.to_string(),
            }
        };
        self.refused(if arm < 16 { "mine" } else { "fish" }, &error);
        let error = error.to_lowercase();
        if error.contains("broken") {
            let family = ["pickaxe", "rod", "sword"]
                .into_iter()
                .find(|family| error.contains(family));
            self.equip_starter(family.unwrap_or("sword")).await;
        }
        false
    }

    /// Usually the best known place, sometimes a neighbour of it.
    fn choose(&mut self, day: u32, fishing: bool) -> usize {
        let places = if fishing { 16..22 } else { 0..16 };
        let open: Vec<usize> = places.filter(|arm| self.closed[*arm] <= day).collect();
        let best = open
            .iter()
            .copied()
            .filter(|arm| self.income[*arm].is_some())
            .max_by(|a, b| self.income[*a].partial_cmp(&self.income[*b]).unwrap());
        let first = if fishing { 16 } else { 0 };
        let Some(best) = best else { return first };
        if self.dice.below(100) < 20 {
            let deeper = open.iter().copied().find(|arm| *arm > best);
            return deeper.unwrap_or(best);
        }
        best
    }

    async fn play(&mut self, day: u32) {
        let mut left = self.habit.actions;
        while left > 0 {
            let fishing = if self.habit.optimal && self.dice.below(100) < 80 {
                let top = |range: std::ops::Range<usize>| {
                    range
                        .filter_map(|arm| self.income[arm])
                        .fold(0.0_f64, f64::max)
                };
                top(16..22) > top(0..16)
            } else {
                self.dice.below(100) < self.habit.fishing
            };
            let arm = self.choose(day, fishing);
            self.sell().await;
            let before = self.money().await;
            let mut done = 0;
            for _ in 0..BLOCK.min(left) {
                if self.attempt(arm, day).await {
                    done += 1;
                } else if done == 0 {
                    break;
                }
            }
            self.sell().await;
            let after = self.money().await;
            left = left.saturating_sub(BLOCK);
            if done == 0 {
                self.closed[arm] = day + 1;
                continue;
            }
            #[allow(clippy::cast_precision_loss)]
            let earned = (after.0 + after.1 - before.0 - before.1) as f64 / f64::from(done);
            let known = self.income[arm].unwrap_or(earned);
            self.income[arm] = Some(known * 0.7 + earned * 0.3);
        }
    }

    async fn smelt(&mut self) {
        for (key, units) in self.wanted() {
            let Some(metal) = key.strip_prefix("resource.ingot.") else {
                continue;
            };
            let ore = format!("resource.ore.{metal}");
            let missing = units - self.held(key).await;
            let have = self.held(&ore).await.min(missing);
            if have <= 0 {
                continue;
            }
            if self.held("resource.coal").await < 10 {
                let _ = run!(self, commit_shop_buy_request_v1, "resource.coal", 10);
            }
            let start = SmeltAction::Start {
                input_key: ore,
                units: have,
                fuel: SmeltFuelKind::Coal,
            };
            if let Err(error) = run!(self, commit_smelt_request_v1, &start) {
                self.refused("smelt", &error);
                continue;
            }
            self.pass(3_600.0).await;
            if let Err(error) = run!(self, commit_smelt_request_v1, &SmeltAction::Claim) {
                self.refused("smelt claim", &error);
            }
        }
    }

    /// Forges the next Pickaxe, Rod or Sword, buying what is missing when it is cheap enough.
    async fn forge(&mut self, day: u32) {
        for (at, slot) in SLOTS.into_iter().enumerate().take(self.slots()) {
            let next = self.next[at];
            let Some(tier) = TIERS.get(next).copied() else {
                continue;
            };
            let Ok(recipe) = forge_recipe(tier, slot) else {
                continue;
            };
            let cost = recipe.cost.money_cost;
            let (wallet, bank) = self.money().await;
            if wallet + bank < cost * 5 / 4 {
                continue;
            }
            let mut ready = true;
            for (key, units) in &recipe.materials {
                let missing = units - self.held(key).await;
                if missing > 0 && self.habit.spends > 0 {
                    let _ = run!(self, commit_shop_buy_request_v1, key, missing);
                }
                ready &= self.held(key).await >= *units;
            }
            if !ready {
                continue;
            }
            match run!(self, commit_forge_start_request_v1, tier, slot, cost) {
                Ok(_) => {}
                Err(error) => {
                    self.refused("forge", &error);
                    continue;
                }
            }
            self.pass(6.0 * 3_600.0).await;
            if let Err(error) = run!(self, commit_forge_claim_request_v1) {
                self.refused("forge claim", &error);
                continue;
            }
            self.next[at] = next + 1;
            self.forged[at] = true;
            let newest = self.gear(slot).await[0].0;
            self.equip(newest).await;
            for closed in &mut self.closed {
                *closed = if *closed > day + 1 { *closed } else { 0 };
            }
        }
    }

    async fn repair(&mut self) {
        let items = ItemService::new(self.store.clone());
        let mut waiting = Vec::new();
        for slot in SLOTS.into_iter().take(self.slots()) {
            let Some((item, equipped, share)) = self.gear(slot).await.first().copied() else {
                continue;
            };
            if share > 0.6 {
                if !equipped {
                    self.equip(item).await;
                }
                continue;
            }
            if equipped {
                let key = self.key();
                if let Err(error) = items.unequip(self.discord, item, &key).await {
                    self.refused("unequip", &error);
                    continue;
                }
            }
            let ask = |money| RepairAction::Start {
                item_id: item,
                confirmed_money_cost: money,
            };
            match run!(self, commit_repair_request_v1, ask(-1)) {
                Err(RepairError::Quote {
                    money,
                    units,
                    material,
                    ..
                }) => {
                    let missing = units - self.held(material).await;
                    if missing > 0 {
                        let _ = run!(self, commit_shop_buy_request_v1, material, missing);
                    }
                    match run!(self, commit_repair_request_v1, ask(money)) {
                        Ok(_) => {}
                        Err(error) => self.refused("repair", &error),
                    }
                }
                Err(error) => self.refused("repair quote", &error),
                Ok(_) => {}
            }
            waiting.push(item);
        }
        if waiting.is_empty() {
            return;
        }
        self.pass(8.0 * 3_600.0).await;
        if let Err(error) = run!(self, commit_repair_request_v1, RepairAction::Claim) {
            self.refused("repair claim", &error);
        }
        for item in waiting {
            self.equip(item).await;
        }
    }

    async fn spend(&mut self) {
        let (wallet, bank) = self.money().await;
        let mut budget = (wallet + bank) / 100 * self.habit.spends;
        // Room first: a full Wallet sends income to the Bank, which charges to give it back.
        if let Ok(Some(room)) = wallet_room_v1(self.store.pool(), self.discord).await
            && room.wallet * 10 > room.capacity * 8
        {
            let quotes = storage_upgrade_quotes_v1(self.store.pool(), self.discord)
                .await
                .unwrap_or_default();
            for quote in quotes {
                if quote.track == StorageTrack::Wallet && quote.money_cost <= budget {
                    match run!(
                        self,
                        commit_storage_upgrade_request_v1,
                        quote.track,
                        quote.money_cost
                    ) {
                        Ok(_) => budget -= quote.money_cost,
                        Err(error) => self.refused("storage", &error),
                    }
                }
            }
        }
        for slot in SLOTS.into_iter().take(TOOLS) {
            let Some((item, equipped, _)) = self.gear(slot).await.first().copied() else {
                continue;
            };
            if equipped {
                let key = self.key();
                let items = ItemService::new(self.store.clone());
                if let Err(error) = items.unequip(self.discord, item, &key).await {
                    self.refused("unequip", &error);
                    continue;
                }
            }
            for _ in 0..15 {
                let mut action = UpgradeAttemptAction {
                    item_id: item,
                    confirmed_target_level: 0,
                    confirmed_money_cost: -1,
                    orb: None,
                };
                let quote = run!(self, commit_upgrade_attempt_request_v1, action);
                let Err(UpgradeAttemptError::Quote {
                    target,
                    money,
                    units,
                    material,
                    ..
                }) = quote
                else {
                    if let Err(error) = quote {
                        self.refused("upgrade quote", &error);
                    }
                    break;
                };
                if money > budget {
                    break;
                }
                let missing = i64::try_from(units).unwrap() - self.held(material).await;
                if missing > 0
                    && let Err(error) = run!(self, commit_shop_buy_request_v1, material, missing)
                {
                    self.refused("buy for upgrade", &error);
                    break;
                }
                action.confirmed_target_level = target;
                action.confirmed_money_cost = money;
                match run!(self, commit_upgrade_attempt_request_v1, action) {
                    Ok(receipt) => budget -= receipt.money_spent,
                    Err(error) => {
                        self.refused("upgrade", &error);
                        break;
                    }
                }
            }
            self.equip(item).await;
        }
    }

    /// Buys the best Shop books that fit the budget for the tools in use, and applies them.
    async fn enchant(&mut self) {
        const WISHES: [(EquipmentSlot, [&str; 3]); TOOLS] = [
            (
                EquipmentSlot::Pickaxe,
                ["efficiency", "fortune", "unbreaking"],
            ),
            (
                EquipmentSlot::FishingRod,
                ["lure", "luck of the sea", "unbreaking"],
            ),
            (
                EquipmentSlot::Sword,
                ["sharpness", "sweeping edge", "unbreaking"],
            ),
        ];
        let (wallet, bank) = self.money().await;
        let mut budget = (wallet + bank) / 100 * self.habit.spends;
        for (slot, names) in WISHES {
            let Some((item, ..)) = self.gear(slot).await.first().copied() else {
                continue;
            };
            for name in names {
                let key = name.replace(' ', "_").to_uppercase();
                let has: Option<i16> = sqlx::query_scalar(
                    "SELECT level FROM item_instance_embedded_enchants \
                      WHERE item_instance_id = $1 AND enchant_key = $2",
                )
                .bind(item)
                .bind(&key)
                .fetch_optional(self.store.pool())
                .await
                .unwrap();
                let enchant = parse_enchant_name(name).unwrap();
                let least = u8::try_from(has.unwrap_or(0)).unwrap() + 1;
                let Some((level, price)) = (least..=5)
                    .rev()
                    .filter_map(|level| Some((level, shop_book_price(enchant, level)?)))
                    .find(|(_, price)| *price <= budget)
                else {
                    continue;
                };
                if !self.afford(price).await {
                    continue;
                }
                let book = format!("{name} {level}");
                let book = match run!(self, commit_shop_buy_request_v1, &book, 1) {
                    Ok(receipt) => receipt.book_id.unwrap(),
                    Err(error) => {
                        self.refused("book", &error);
                        continue;
                    }
                };
                budget -= price;
                if let Err(error) = run!(self, commit_enchant_book_request_v1, book, item, 0) {
                    self.refused("enchant", &error);
                }
            }
        }
    }

    /// Runs one advanced Forge job to its end; false when it cannot start.
    async fn advanced(&mut self, action: AdvancedForgeAction, hours: f64) -> bool {
        if let Err(error) = run!(self, commit_advanced_forge_request_v1, action) {
            self.refused("advanced forge", &error);
            return false;
        }
        self.pass(hours * 3_600.0 + 60.0).await;
        match run!(
            self,
            commit_advanced_forge_request_v1,
            AdvancedForgeAction::Collect
        ) {
            Ok(receipt) => receipt.succeeded,
            Err(error) => {
                self.refused("advanced collect", &error);
                false
            }
        }
    }

    async fn craft(&mut self, recipe: AdvancedForgeStackRecipe, hours: f64) -> bool {
        let confirmed = true;
        self.advanced(AdvancedForgeAction::Craft { recipe, confirmed }, hours)
            .await
    }

    /// Takes what a purchase needs out of the Bank, whose fee is a sink of its own.
    async fn afford(&mut self, money: i64) -> bool {
        let (wallet, bank) = self.money().await;
        if wallet >= money {
            return true;
        }
        let missing = (money - wallet).max(1_000);
        if bank < missing * 11 / 10 {
            return false;
        }
        let key = self.key();
        let service = BankService::new(self.store.clone());
        if let Err(error) = service
            .withdraw(self.discord, missing * 11 / 10, &key)
            .await
        {
            self.refused("withdraw", &error);
        }
        self.money().await.0 >= money
    }

    /// Obsidian becomes Netherite, and Netherite becomes Graphite, one step a day.
    async fn promote(&mut self) {
        use AdvancedForgeStackRecipe as Recipe;
        let mut order = Vec::new();
        for slot in SLOTS {
            let Some((item, equipped, _)) = self.gear(slot).await.first().copied() else {
                continue;
            };
            let key: String =
                sqlx::query_scalar("SELECT definition_key FROM item_instances WHERE id = $1")
                    .bind(item)
                    .fetch_one(self.store.pool())
                    .await
                    .unwrap();
            if key.contains(".obsidian") {
                order.push((0, item, equipped));
            } else if key.contains(".netherite") {
                order.push((1, item, equipped));
            }
        }
        order.sort_by_key(|(step, ..)| *step);
        let Some((step, item, equipped)) = order.first().copied() else {
            return;
        };
        let ready = if step == 0 {
            let scrap = self.held("resource.netherite_scrap").await;
            if self.held("material.netherite_billet").await > 0 {
                true
            } else if scrap >= 4 && self.afford(170_000).await {
                let gold = 4 - self.held("resource.ingot.gold").await;
                if gold > 0 {
                    let _ = run!(
                        self,
                        commit_shop_buy_request_v1,
                        "resource.ingot.gold",
                        gold
                    );
                }
                self.craft(Recipe::NetheriteBillet, 0.25).await
            } else {
                false
            }
        } else {
            self.graphite_billet().await
        };
        let price = if step == 0 { 150_000 } else { 1_800_000 };
        if !ready || !self.afford(price).await {
            return;
        }
        let items = ItemService::new(self.store.clone());
        let key = self.key();
        if equipped && let Err(error) = items.unequip(self.discord, item, &key).await {
            self.refused("unequip", &error);
            return;
        }
        let action = AdvancedForgeAction::Promote {
            item_id: item,
            confirmed: true,
        };
        if self.advanced(action, 4.0).await {
            self.promoted[step] += 1;
        }
        self.equip(item).await;
    }

    /// Works towards twenty Graphite Layers and the billet made of them.
    async fn graphite_billet(&mut self) -> bool {
        use AdvancedForgeStackRecipe as Recipe;
        if self.held("material.graphite_billet").await > 0 {
            return true;
        }
        for _ in 0..12 {
            if self.held("material.graphite_layer").await >= 20 {
                return self.afford(500_000).await && self.craft(Recipe::GraphiteBillet, 2.0).await;
            }
            if !self.afford(20_000).await {
                return false;
            }
            if self.held("material.graphitic_precursor").await == 0
                && !self.craft(Recipe::GraphitePrecursor, 0.2).await
            {
                return false;
            }
            self.craft(Recipe::GraphiteLayer, 0.5).await;
        }
        false
    }

    async fn machine(&mut self) {
        let miner = Machine::Miner;
        let Ok(view) = load_machine(self.store.pool(), self.discord, miner).await else {
            return;
        };
        if !view.unlocked {
            if view.activity_xp_points > miner.unlock_cost() * 2 {
                let unlock = AutomationPurchase::Unlock;
                let cost = miner.unlock_cost();
                if let Err(error) = run!(self, commit_automation_purchase_v1, miner, unlock, cost) {
                    self.refused("machine unlock", &error);
                }
            }
            return;
        }
        let _ = run!(self, commit_miner_collect_v1);
        self.sell().await;
        // An older Pickaxe works in the machine.
        let spare = self
            .gear(EquipmentSlot::Pickaxe)
            .await
            .into_iter()
            .find(|(_, equipped, share)| !equipped && *share > 0.1);
        if view.tool_item_id.is_none() {
            let Some((item, ..)) = spare else { return };
            if let Err(error) = run!(self, commit_automation_tool_request_v1, miner, Some(item)) {
                self.refused("machine tool", &error);
                return;
            }
        }
        if view.fuel_coal < 8 {
            let _ = run!(self, commit_shop_buy_request_v1, "resource.coal", 16);
            if let Err(error) = run!(self, commit_automation_fuel_request_v1, miner, 16) {
                self.refused("machine fuel", &error);
            }
        }
        let (left, right) = issue_miner_challenge(self.store.pool(), self.discord, 0)
            .await
            .unwrap();
        let key = self.key();
        if let Err(error) = commit_automation_start_v1(
            self.store.pool(),
            self.discord,
            &key,
            miner,
            0,
            i32::from(left) + i32::from(right),
        )
        .await
        {
            self.refused("machine start", &error);
        }
    }

    async fn games(&mut self) {
        for _ in 0..self.habit.games {
            self.pass(900.0).await;
            if let Err(error) = run!(
                self,
                commit_wordle_request_v1,
                WordleInput::Start { hard: false }
            ) {
                self.refused("wordle", &error);
                return;
            }
            let secret: String =
                sqlx::query_scalar("SELECT secret FROM minigame_wordle_runs WHERE player_id = $1")
                    .bind(self.id)
                    .fetch_one(self.store.pool())
                    .await
                    .unwrap();
            // Three out of four games are won, on the third or fourth guess.
            let filler = ["crane", "sloth", "pudgy", "image", "whack", "fjord"];
            let win = self.dice.below(4) > 0;
            for (n, guess) in filler.iter().enumerate() {
                self.pass(20.0).await;
                let guess = if win && n == 3 {
                    secret.as_str()
                } else {
                    guess
                };
                if let Err(error) = run!(
                    self,
                    commit_wordle_request_v1,
                    WordleInput::Guess(guess.to_owned())
                ) {
                    self.refused("wordle guess", &error);
                    break;
                }
                if win && n == 3 {
                    break;
                }
            }
        }
    }

    async fn day(&mut self, day: u32) {
        // Mornings start at the same hour for everybody.
        #[allow(clippy::cast_precision_loss)]
        self.pass((f64::from(day) * 86_400.0 - self.ahead).max(0.0))
            .await;
        BankInterestService::new(self.store.clone())
            .accrue_interest(self.discord)
            .await
            .unwrap();
        if let Err(error) =
            load_quest_boards_v1(self.store.pool().begin().await.unwrap(), self.discord).await
        {
            self.refused("quests", &error);
        }
        self.machine().await;
        self.play(day).await;
        self.games().await;
        if let Err(error) = run!(self, commit_quest_claim_request_v1) {
            self.refused("quest claim", &error);
        }
        for _ in 0..self.habit.tickets {
            if self.money().await.0 < 40_000 {
                break;
            }
            if let Err(error) = run!(self, commit_lottery_ticket_request_v1, None, 1) {
                self.refused("lottery", &error);
            }
            self.pass(400.0).await;
            lottery_sweep_v1(self.store.pool()).await.unwrap();
        }
        if self.held("resource.obsidian").await >= 10 {
            let _ = run!(self, commit_nether_portal_request_v1);
        }
        self.repair().await;
        self.smelt().await;
        self.forge(day).await;
        if self.late {
            self.promote().await;
        }
        self.spend().await;
        self.enchant().await;
        // What is not needed soon earns interest.
        let wallet = self.money().await.0;
        if wallet > 5_000 {
            let key = self.key();
            let bank = BankService::new(self.store.clone());
            if let Err(error) = bank.deposit(self.discord, wallet * 7 / 10, &key).await {
                self.refused("deposit", &error);
            }
        }
    }
}

fn setting(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

/// A database whose `now()` and `clock_timestamp()` follow the clock of the connected person.
async fn clocked_database(url: &str) -> String {
    const NAME: &str = "graphite_economy_sim";
    let admin = PgPool::connect(url).await.unwrap();
    for sql in [
        format!("DROP DATABASE IF EXISTS {NAME} WITH (FORCE)"),
        format!("CREATE DATABASE {NAME}"),
        format!("ALTER DATABASE {NAME} SET search_path = public, pg_catalog"),
        format!("ALTER DATABASE {NAME} SET synchronous_commit = off"),
    ] {
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .execute(&admin)
            .await
            .unwrap();
    }
    let (base, _) = url.rsplit_once('/').unwrap();
    let url = format!("{base}/{NAME}");
    let pool = PgPool::connect(&url).await.unwrap();
    let clock = "SELECT ahead FROM public.sim_clock \
                  WHERE who = current_setting('application_name')";
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "CREATE UNLOGGED TABLE public.sim_clock (who TEXT PRIMARY KEY, ahead INTERVAL NOT NULL); \
         CREATE FUNCTION public.now() RETURNS TIMESTAMPTZ LANGUAGE sql STABLE AS \
         $$ SELECT pg_catalog.now() + COALESCE(({clock}), '0') $$; \
         CREATE FUNCTION public.clock_timestamp() RETURNS TIMESTAMPTZ LANGUAGE sql VOLATILE AS \
         $$ SELECT pg_catalog.clock_timestamp() + COALESCE(({clock}), '0') $$;"
    )))
    .execute(&pool)
    .await
    .unwrap();
    url
}

async fn number(pool: &PgPool, sql: &'static str) -> i64 {
    sqlx::query_scalar(sql).fetch_one(pool).await.unwrap()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "takes many minutes; see the module documentation"]
async fn weeks_of_play_and_the_supply_of_money() {
    let Ok(url) = std::env::var("DATABASE_URL") else {
        return;
    };
    let days = u32::try_from(setting("GRAPHITE_ECO_DAYS", 30)).unwrap();
    let copies = setting("GRAPHITE_ECO_COPIES", 3);
    let seed = setting("GRAPHITE_ECO_SEED", 1);
    let url = clocked_database(&url).await;
    let store = PgStore::connect(&url).await.unwrap();
    store.migrate().await.unwrap();
    store
        .ensure_tos_document(&TosDocument {
            version: 1,
            document_url: "https://example.invalid/tos/v1".to_owned(),
            document_sha256: [9; 32],
        })
        .await
        .unwrap();
    let admin = store.pool().clone();
    let late = setting("GRAPHITE_ECO_LATE", 0) == 1;
    let mut people = Vec::new();
    for n in 0..copies * HABITS.len() as u64 {
        let discord = 5_000 + n;
        sqlx::query("INSERT INTO sim_clock VALUES ($1, '0')")
            .bind(format!("p{discord}"))
            .execute(&admin)
            .await
            .unwrap();
        let own = PgStore::connect(&format!("{url}?application_name=p{discord}"))
            .await
            .unwrap();
        let mut identity = [7_u8; 32];
        identity[..8].copy_from_slice(&n.to_be_bytes());
        own.register_player(discord, 1, &identity, &format!("eco:register:{discord}"))
            .await
            .unwrap();
        let id = sqlx::query_scalar("SELECT id FROM players WHERE discord_user_id = $1")
            .bind(i64::try_from(discord).unwrap())
            .fetch_one(&admin)
            .await
            .unwrap();
        people.push(Person {
            store: own,
            admin: admin.clone(),
            habit: HABITS[usize::try_from(n).unwrap() % HABITS.len()],
            discord,
            id,
            dice: Dice(seed ^ (n << 32)),
            ahead: 0.0,
            keys: 0,
            income: [None; ARMS],
            closed: [0; ARMS],
            next: [if late { 4 } else { 0 }; SLOTS.len()],
            forged: [false; SLOTS.len()],
            late,
            promoted: [0; 2],
            deaths: 0,
            refusals: BTreeMap::new(),
        });
    }

    if late {
        // Level 200 and enough Obsidian for one full set; no Money is given.
        sqlx::raw_sql(
            "UPDATE players SET created_at = now() - INTERVAL '90 days'; \
             UPDATE player_progression SET account_xp = 172370, activity_xp_points = 200000; \
             UPDATE player_storage_profiles SET wallet_level = 40, item_bag_level = 40, \
                    catch_bag_level = 40; \
             INSERT INTO item_stacks (player_id, definition_key, definition_version, location, \
                    quantity) SELECT id, v.key, 1, 'ITEM_BAG', v.units FROM players, (VALUES \
                    ('resource.obsidian', 120), ('resource.wood.log', 60)) v(key, units)",
        )
        .execute(&admin)
        .await
        .unwrap();
    }
    println!(
        "day;supply;created;destroyed;{}",
        HABITS.map(|h| h.name).join(";")
    );
    let mut flows = (0, 0);
    for day in 1..=days {
        let mut tasks = Vec::new();
        for mut person in people.drain(..) {
            tasks.push(tokio::spawn(async move {
                person.day(day).await;
                person
            }));
        }
        for task in tasks {
            people.push(task.await.unwrap());
        }
        settle_due_clan_weeks(&admin).await.unwrap();
        let created = number(
            &admin,
            "SELECT COALESCE(-SUM(amount), 0)::BIGINT FROM ledger_postings \
              WHERE account_kind = 'SYSTEM' AND amount < 0",
        )
        .await;
        let destroyed = number(
            &admin,
            "SELECT COALESCE(SUM(amount), 0)::BIGINT FROM ledger_postings \
              WHERE account_kind = 'SYSTEM' AND amount > 0",
        )
        .await;
        let supply = number(
            &admin,
            "SELECT SUM(wallet + bank)::BIGINT FROM player_balances",
        )
        .await;
        assert_eq!(
            supply,
            created - destroyed,
            "the ledger explains every Money"
        );
        let mut worth = Vec::new();
        for habit in HABITS {
            let mut sum = 0;
            for person in people
                .iter()
                .filter(|person| person.habit.name == habit.name)
            {
                let (wallet, bank) = person.money().await;
                sum += wallet + bank;
            }
            worth.push((sum / i64::try_from(copies).unwrap()).to_string());
        }
        println!(
            "{day};{supply};{};{};{}",
            created - flows.0,
            destroyed - flows.1,
            worth.join(";")
        );
        flows = (created, destroyed);
    }

    println!("\nMoney by reason over the whole run (created / destroyed)");
    let reasons: Vec<(String, String, i64, i64)> = sqlx::query_as(
        "SELECT t.kind, COALESCE(o.kind, '-'), \
                COALESCE(-SUM(p.amount) FILTER (WHERE p.amount < 0), 0)::BIGINT, \
                COALESCE(SUM(p.amount) FILTER (WHERE p.amount > 0), 0)::BIGINT \
           FROM ledger_transactions t JOIN ledger_postings p ON p.transaction_id = t.id \
           LEFT JOIN operations o ON o.id = t.operation_id \
          WHERE p.account_kind = 'SYSTEM' GROUP BY 1, 2 ORDER BY 3 DESC, 4 DESC",
    )
    .fetch_all(&admin)
    .await
    .unwrap();
    for (kind, operation, created, destroyed) in reasons {
        println!("{created:>14} {destroyed:>14}  {kind} ({operation})");
    }
    println!("\nCreated by quests, levels, sales and the rest, by week");
    let weeks: Vec<(i32, String, i64)> = sqlx::query_as(
        "SELECT (EXTRACT(EPOCH FROM t.created_at - (SELECT min(created_at) FROM players)) \
                 / 604800)::INT, t.kind, SUM(-p.amount)::BIGINT \
           FROM ledger_transactions t JOIN ledger_postings p ON p.transaction_id = t.id \
          WHERE p.account_kind = 'SYSTEM' GROUP BY 1, 2 ORDER BY 1, 3 DESC",
    )
    .fetch_all(&admin)
    .await
    .unwrap();
    for (week, kind, net) in weeks {
        println!("week {week}: {net:>14}  {kind}");
    }
    println!("\nState of each person at the end");
    for person in &people {
        let level: i64 =
            sqlx::query_scalar("SELECT account_xp FROM player_progression WHERE player_id = $1")
                .bind(person.id)
                .fetch_one(&admin)
                .await
                .unwrap();
        let best = (0..ARMS)
            .filter_map(|arm| person.income[arm].map(|income| (arm, income)))
            .max_by(|a, b| a.1.partial_cmp(&b.1).unwrap());
        println!(
            "{:<22} money {:?} xp {level} next tiers {:?} promoted {:?} deaths {} best place {best:?}",
            person.habit.name,
            person.money().await,
            person.next,
            person.promoted,
            person.deaths,
        );
    }
    let mut refusals = BTreeMap::new();
    for person in &people {
        for (what, times) in &person.refusals {
            *refusals.entry(what.clone()).or_insert(0) += times;
        }
    }
    println!("\nRefusals");
    for (what, times) in refusals {
        println!("{times:>7}  {what}");
    }
}
