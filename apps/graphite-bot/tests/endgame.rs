//! Rich, high-level players with every tier of gear, +N and enchant, in every mine and water.
//!
//! The crowd of the ecosystem starts poor and never gets this far, so what only happens deep down
//! would be met by a real player first. Run with `--ignored --nocapture`; `GRAPHITE_SIM_SECONDS`,
//! `GRAPHITE_SIM_PLAYERS` and `GRAPHITE_SIM_SEED` change its size.

#![recursion_limit = "256"]

mod support;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use graphite_services::{
    CanonicalEnchant, EquipmentSlot, canonical_enchant_max_resulting_level,
    canonical_enchants_conflict, enchant_placement_policy,
};
use support::{CHANNEL, World, player};

/// Slot in the database, piece of the definition key, enchant category and slot of the rules.
const PIECES: [(&str, &str, &str, EquipmentSlot); 7] = [
    ("PICKAXE", "pickaxe.{}", "PICKAXE", EquipmentSlot::Pickaxe),
    ("SWORD", "sword.{}", "SWORD", EquipmentSlot::Sword),
    (
        "FISHING_ROD",
        "rod.{}",
        "FISHING_ROD",
        EquipmentSlot::FishingRod,
    ),
    (
        "ARMOR_HELMET",
        "armor.{}.helmet",
        "ARMOR",
        EquipmentSlot::Helmet,
    ),
    (
        "ARMOR_CHEST",
        "armor.{}.chest",
        "ARMOR",
        EquipmentSlot::Chestplate,
    ),
    (
        "ARMOR_LEGS",
        "armor.{}.legs",
        "ARMOR",
        EquipmentSlot::Leggings,
    ),
    (
        "ARMOR_BOOTS",
        "armor.{}.boots",
        "ARMOR",
        EquipmentSlot::Boots,
    ),
];
const TIERS: [&str; 9] = [
    "graphite",
    "netherite",
    "obsidian",
    "diamond",
    "iron",
    "gold",
    "copper",
    "stone",
    "wood",
];
const DEPTHS: [&str; 16] = [
    "surface",
    "shallow",
    "upper_cavern",
    "dripstone_cavern",
    "cavern",
    "lower_cavern",
    "deep_cavern",
    "crystal_depths",
    "diamond_shelf",
    "diamond_depths",
    "obsidian_chasm",
    "nether_fringe",
    "basalt_depths",
    "nether_depths",
    "ancient_depths",
    "abyssal_depths",
];
const AREAS: [&str; 6] = [
    "starter_pool",
    "river",
    "lake",
    "coast",
    "deep_sea",
    "abyss",
];
/// Every material there is, but a Totem only for every second player: the others die for good.
const GOODS: &str = "INSERT INTO item_stacks \
        (player_id, definition_key, definition_version, location, quantity) \
     SELECT p.id, d.key, d.version, 'ITEM_BAG', 3000 FROM players p, item_definition_versions d \
      WHERE d.stackable AND (d.key <> 'utility.totem' OR p.discord_user_id % 2 = 0) \
     ON CONFLICT DO NOTHING";
/// What the bot says when something broke inside.
const BROKEN: [&str; 6] = [
    "nternal error",
    "right now.",
    "postgres",
    "constraint",
    "panicked",
    "try again later",
];

fn setting(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .map_or(default, |value| value.parse().expect(name))
}

struct Dice(u64);

impl Dice {
    fn below(&mut self, limit: u64) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        (z ^ (z >> 31)) % limit
    }

    fn pick<T: Clone>(&mut self, from: &[T]) -> T {
        from[usize::try_from(self.below(from.len() as u64)).unwrap()].clone()
    }
}

/// A player may wear pieces with only one of these.
const CORES: [CanonicalEnchant; 3] = [
    CanonicalEnchant::Guardian,
    CanonicalEnchant::NineLife,
    CanonicalEnchant::Phoenix,
];

/// A legal set of enchants for one piece: no conflicts, within the slots.
fn enchants(
    dice: &mut Dice,
    slot: EquipmentSlot,
    core: CanonicalEnchant,
) -> Vec<(CanonicalEnchant, u8)> {
    let mut chosen: Vec<(CanonicalEnchant, u8)> = Vec::new();
    for _ in 0..24 {
        let enchant = dice.pick(&CanonicalEnchant::ALL);
        let policy = enchant_placement_policy(enchant);
        let family = chosen
            .iter()
            .filter(|(other, _)| enchant_placement_policy(*other).slot_family == policy.slot_family)
            .count();
        if !policy.applies_to(slot)
            || CORES.contains(&enchant) && enchant != core
            || family >= usize::from(policy.slot_family.native_slot_count())
            || chosen.iter().any(|(other, _)| {
                *other == enchant || canonical_enchants_conflict(*other, enchant).is_forbidden()
            })
        {
            continue;
        }
        let most = canonical_enchant_max_resulting_level(enchant);
        chosen.push((
            enchant,
            1 + u8::try_from(dice.below(u64::from(most))).unwrap(),
        ));
    }
    chosen
}

struct Hero {
    world: Arc<World>,
    kinds: Arc<Mutex<BTreeMap<String, u64>>>,
    problems: Arc<Mutex<Vec<String>>>,
    dice: Dice,
    who: u64,
}

impl Hero {
    async fn say(&mut self, text: &str) -> String {
        let mark = self.world.mark();
        let id = self.world.type_in(CHANNEL + self.who % 40, self.who, text);
        let answer = self.world.answer(mark, id).await.map(|post| post.content);
        tokio::time::sleep(Duration::from_millis(1_050)).await;
        let Some(answer) = answer else {
            self.problems
                .lock()
                .unwrap()
                .push(format!("no answer: {text}"));
            return String::new();
        };
        if BROKEN.iter().any(|bad| answer.contains(bad)) && !answer.contains("cannot") {
            self.problems
                .lock()
                .unwrap()
                .push(format!("{text}: {answer:.300}"));
        }
        let known = |word: &str| {
            let word = word.trim_matches(|c: char| !c.is_ascii_alphanumeric());
            word.len() == 36 && word.matches('-').count() == 4
        };
        let plain = |line: &str| -> String {
            let words = line
                .split(' ')
                .map(|word| if known(word) { "ID" } else { word });
            let text = words.collect::<Vec<_>>().join(" ");
            text.chars()
                .filter(|c| !c.is_ascii_digit())
                .take(260)
                .collect()
        };
        let name: Vec<&str> = text.split(' ').skip(1).take(1).collect();
        // A receipt is as interesting as its sentences, not as its goods.
        let line = plain(answer.lines().next().unwrap_or(""));
        let name = name.join(" ");
        *self
            .kinds
            .lock()
            .unwrap()
            .entry(format!("{name:<16} | {line}"))
            .or_default() += 1;
        answer
    }

    async fn item(&mut self, wanted: &str) -> Option<String> {
        sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT i.id::TEXT FROM item_instances i JOIN players p ON p.id = i.owner_player_id \
              WHERE p.discord_user_id = $1 AND {wanted} ORDER BY random() LIMIT 1"
        )))
        .bind(i64::try_from(self.who).unwrap())
        .fetch_optional(&self.world.pool)
        .await
        .unwrap()
    }

    /// Asks for the price, then repeats what the answer asks for.
    async fn quoted(&mut self, ask: &str, confirm: &str) {
        let answer = self.say(ask).await;
        let after = answer
            .split("onfirm with ")
            .nth(1)
            .map(|rest| rest.trim_start_matches(|c: char| !c.is_ascii_digit()));
        let price = match after {
            Some(rest) => rest.split(|c: char| !c.is_ascii_digit()).next(),
            None => answer
                .split(" Money")
                .next()
                .and_then(|text| text.rsplit(|c: char| !c.is_ascii_digit()).next()),
        };
        let Some(price) = price.filter(|price| !price.is_empty()) else {
            return;
        };
        self.say(&format!("{ask} {confirm}{price}")).await;
    }

    async fn act(&mut self) {
        const LOCKER: &str = "i.location = 'TOOL_LOCKER' AND NOT i.is_starter";
        const BOOK: &str = "i.location = 'ITEM_BAG' AND i.definition_key LIKE 'enchant.%'";
        match self.dice.below(30) {
            0..=8 => {
                let depth = self.dice.pick(&DEPTHS);
                self.say(&format!("g mine {depth}")).await;
            }
            9..=15 => {
                let area = self.dice.pick(&AREAS);
                self.say(&format!("g fish {area}")).await;
            }
            16 | 17 => {
                if let Some(item) = self.item(LOCKER).await {
                    let orb = self.dice.pick(&["", " low", " medium", " high"]);
                    let quote = self.say(&format!("g upgrade {item}{orb}")).await;
                    let words = quote.split("confirm with ").nth(1).unwrap_or("1 1");
                    let words: Vec<&str> = words.split_whitespace().take(3).collect();
                    self.say(&format!("g upgrade {item} {}", words.join(" ")))
                        .await;
                }
            }
            18 => {
                if let Some(item) = self.item(LOCKER).await {
                    self.quoted(&format!("g repair {item}"), "confirm ").await;
                }
                self.say("g repair claim").await;
            }
            19 | 20 => {
                let (book, item) = (self.item(BOOK).await, self.item(LOCKER).await);
                if let (Some(book), Some(item)) = (book, item) {
                    self.say(&format!("g enchant {book} {item}")).await;
                }
            }
            21 => {
                let (one, two) = (self.item(BOOK).await, self.item(BOOK).await);
                if let (Some(one), Some(two)) = (one, two) {
                    let extra = self.dice.pick(&["", " catalyst", " extra 5000"]);
                    self.quoted(&format!("g combine {one} {two}{extra}"), "")
                        .await;
                }
            }
            22 => {
                if let Some(item) = self.item(LOCKER).await {
                    let what = self.dice.pick(&["g bind", "g reroll"]);
                    self.quoted(&format!("{what} {item}"), "").await;
                }
            }
            23 => {
                if let Some(item) = self.item(LOCKER).await {
                    let family = self.dice.pick(&["normal", "special"]);
                    self.quoted(&format!("g slot {item} {family}"), "").await;
                }
            }
            24 => {
                if let Some(item) = self.item(LOCKER).await {
                    self.say(&format!("g forge promote {item}")).await;
                    self.say(&format!("g forge promote {item} confirm")).await;
                }
                self.say("g forge collect").await;
            }
            25 => {
                let recipe = self.dice.pick(&[
                    "netherite-billet",
                    "graphite-precursor",
                    "graphite-layer",
                    "graphite-billet",
                ]);
                self.say(&format!("g forge {recipe} confirm")).await;
                self.say("g forge collect").await;
                self.say("g forge claim").await;
            }
            26 => {
                if let Some(item) = self.item(LOCKER).await {
                    let what = self.dice.pick(&["upgrade", "repair"]);
                    self.say(&format!("g master {what} {item}")).await;
                }
                self.say("g master buy").await;
            }
            27 => {
                if let Some(item) = self.item(LOCKER).await {
                    self.say(&format!("g equip {item}")).await;
                }
            }
            28 => {
                let sealed = self.dice.pick(&[
                    "sunken cache",
                    "ironbound chest",
                    "weathered crate",
                    "deep bundle",
                ]);
                self.say(&format!("g open {sealed} 3")).await;
                self.say("g sell catch").await;
            }
            _ => {
                let text = self.dice.pick(&[
                    "g equipment",
                    "g stats",
                    "g itembag",
                    "g locker",
                    "g profile",
                    "g smelt claim",
                    "g smelt resource.ore.titanium 40 coal",
                    "g pokedex",
                    "g storage",
                ]);
                self.say(text).await;
            }
        }
    }
}

async fn outfit(world: &World, dice: &mut Dice, number: u64) {
    let who = i64::try_from(player(number)).unwrap();
    let tier = TIERS[usize::try_from(number).unwrap() % TIERS.len()];
    let core = dice.pick(&CORES);
    let mut tx = world.pool.begin().await.unwrap();
    sqlx::query(
        "UPDATE item_instances SET location = 'TOOL_LOCKER' WHERE location = 'EQUIPPED' \
            AND owner_player_id = (SELECT id FROM players WHERE discord_user_id = $1)",
    )
    .bind(who)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "DELETE FROM equipment_slots \
          WHERE player_id = (SELECT id FROM players WHERE discord_user_id = $1)",
    )
    .bind(who)
    .execute(&mut *tx)
    .await
    .unwrap();
    // One worn set, and one in the Tool Locker to work on.
    for (worn, tier) in [(true, tier), (false, dice.pick(&TIERS[..4]))] {
        for (slot, key, category, rules) in PIECES {
            // There is no Wood, Stone or Gold armor.
            let tier = if category == "ARMOR" && matches!(tier, "wood" | "stone" | "gold") {
                "iron"
            } else {
                tier
            };
            let key = format!("equipment.{}", key.replace("{}", tier));
            let level = dice.pick(&[0_i64, 3, 9, 14, 19, 20, 24]);
            let id: String = sqlx::query_scalar(
                "INSERT INTO item_instances (id, definition_key, definition_version, owner_player_id, \
                    created_by_operation_id, location, current_durability, max_durability) \
                 SELECT gen_random_uuid(), d.key, d.version, p.id, \
                        (SELECT id FROM operations o WHERE o.player_id = p.id LIMIT 1), $3, x.m, x.m \
                   FROM players p, item_definition_versions d CROSS JOIN LATERAL \
                        (SELECT (d.data->>'ordinary_durability')::BIGINT AS m) x \
                  WHERE p.discord_user_id = $1 AND d.key = $2 RETURNING id::TEXT",
            )
            .bind(who)
            .bind(&key)
            .bind(if worn { "EQUIPPED" } else { "TOOL_LOCKER" })
            .fetch_one(&mut *tx)
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO item_instance_equipment_structural_state (item_instance_id, \
                    creation_roll_numerator, creation_roll_denominator, upgrade_level) \
                 VALUES ($1::UUID, 1, $2, $3)",
            )
            .bind(&id)
            .bind(dice.pick(&[1_i64, 2, 3]))
            .bind(level)
            .execute(&mut *tx)
            .await
            .unwrap();
            for (enchant, level) in enchants(dice, rules, core) {
                sqlx::query(
                    "INSERT INTO item_instance_embedded_enchants VALUES ($1::UUID, $2, $3)",
                )
                .bind(&id)
                .bind(enchant.persisted_key())
                .bind(i16::from(level))
                .execute(&mut *tx)
                .await
                .unwrap();
            }
            if worn {
                sqlx::query(
                    "INSERT INTO equipment_slots (player_id, slot, item_instance_id) \
                     SELECT id, $2, $3::UUID FROM players WHERE discord_user_id = $1",
                )
                .bind(who)
                .bind(slot)
                .bind(&id)
                .execute(&mut *tx)
                .await
                .unwrap();
            }
        }
    }
    tx.commit().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "heavy: minutes of play with the best gear"]
async fn the_end_of_the_game_works() {
    let Some(world) = World::start_with("endgame", 32).await else {
        return;
    };
    let world = Arc::new(world);
    let players = setting("GRAPHITE_SIM_PLAYERS", 54);
    let seed = setting("GRAPHITE_SIM_SEED", 1);
    let mut dice = Dice(seed);
    for number in 0..players {
        world.dm(player(number), "g register accept 1").await;
    }
    for sql in [
        "UPDATE player_storage_profiles SET wallet_level = 4000, item_bag_level = 4000, \
                catch_bag_level = 100",
        "UPDATE player_balances SET wallet = 900000000",
        "UPDATE player_progression SET account_xp = 172000, activity_xp_points = 500000000",
        "UPDATE players SET rebirth_count = 5, nether_unlocked_at = now()",
        GOODS,
    ] {
        sqlx::query(sql).execute(&world.pool).await.unwrap();
    }
    for number in 0..players {
        outfit(&world, &mut dice, number).await;
    }
    let kinds = Arc::new(Mutex::new(BTreeMap::new()));
    let problems = Arc::new(Mutex::new(Vec::new()));
    let until = Instant::now() + Duration::from_secs(setting("GRAPHITE_SIM_SECONDS", 240));
    let heroes = (0..players).map(|number| {
        let mut hero = Hero {
            world: world.clone(),
            kinds: kinds.clone(),
            problems: problems.clone(),
            dice: Dice(seed ^ (number << 32)),
            who: player(number),
        };
        async move {
            for _ in 0..4 {
                let enchant = hero.dice.pick(&graphite_services::shop_book_names());
                let level = hero.dice.pick(&["1", "2"]);
                hero.say(&format!("g buy {enchant} {level}")).await;
            }
            while Instant::now() < until {
                hero.act().await;
            }
        }
    });
    let hurry = async {
        // Nobody waits hours for a job, or minutes for a cooldown.
        while Instant::now() < until {
            for sql in [
                GOODS,
                "UPDATE player_manual_action_cooldowns SET ready_at = now() - INTERVAL '1 day'",
                "UPDATE repair_jobs SET ready_at = now() WHERE ready_at > now()",
                "UPDATE forge_jobs SET ready_at = now() WHERE ready_at > now()",
                "UPDATE advanced_forge_jobs SET ready_at = now() WHERE ready_at > now()",
            ] {
                sqlx::query(sql).execute(&world.pool).await.unwrap();
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    };
    tokio::join!(futures_util::future::join_all(heroes), hurry);
    for (kind, count) in kinds.lock().unwrap().iter() {
        println!("KIND {count:>5} {kind}");
    }
    assert!(world.bot_running());
    let mut problems = problems.lock().unwrap().clone();
    for (what, sql) in [
        (
            "ledger transactions do not balance",
            "SELECT count(*) FROM (SELECT 1 FROM ledger_postings GROUP BY transaction_id \
                    HAVING SUM(amount) <> 0) x",
        ),
        (
            "items outside 0..=maximum durability, or broken at the wrong value",
            "SELECT count(*) FROM item_instances WHERE current_durability NOT BETWEEN 0 AND max_durability \
                OR (max_durability IS NOT NULL AND is_broken <> (current_durability = 0))",
        ),
        (
            "worn items that are not in a slot, or the other way round",
            "SELECT count(*) FROM item_instances i LEFT JOIN equipment_slots s ON s.item_instance_id = i.id \
              WHERE (i.location = 'EQUIPPED') <> (s.item_instance_id IS NOT NULL)",
        ),
        (
            "negative balances",
            "SELECT count(*) FROM player_balances WHERE wallet < 0 OR bank < 0",
        ),
        (
            "operations left open",
            "SELECT count(*) FROM operations WHERE state = 'PENDING'",
        ),
    ] {
        let found: i64 = sqlx::query_scalar(sql)
            .fetch_one(&world.pool)
            .await
            .unwrap();
        if found != 0 {
            problems.push(format!("{found} {what}"));
        }
    }
    problems.sort();
    problems.dedup();
    assert!(problems.is_empty(), "{problems:#?}");
}
