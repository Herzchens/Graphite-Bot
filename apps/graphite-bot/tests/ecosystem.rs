//! A crowd of fake players on the fake Discord, using the real bot the way a busy server would.
//!
//! It looks for what single-feature tests cannot show: races between features and players. Run:
//! `cargo test -p graphite-bot --features e2e --test ecosystem -- --ignored --nocapture`.
//! `GRAPHITE_SIM_SECONDS`, `GRAPHITE_SIM_PLAYERS` and `GRAPHITE_SIM_SEED` change its size. The
//! seed fixes what players choose to do, not the order in which the bot gets to it.

#![recursion_limit = "256"]

mod support;

#[path = "ecosystem/arcade.rs"]
mod arcade;
#[path = "ecosystem/havoc.rs"]
mod havoc;
#[path = "ecosystem/raid.rs"]
mod raid;

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use support::{CHANNEL, OPERATOR, Post, World, player};

/// No persona can mine, sell or use this, so its total never changes.
const MARKER: &str = "resource.netherite_scrap";
const MARKERS_EACH: i64 = 40;
/// Enough for a founder to pay for a clan.
const MONEY_EACH: i64 = 900_000;
/// Players of the directed races; the crowd is numbered below them.
const RACERS: u64 = 900;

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

    fn pick<'a>(&mut self, from: &[&'a str]) -> &'a str {
        from[usize::try_from(self.below(from.len() as u64)).unwrap()]
    }
}

#[derive(Clone, Copy, Debug)]
enum Role {
    Miner,
    Fisher,
    Merchant,
    Barterer,
    Banker,
    Clanmate,
    Gamer,
    Smith,
    Machinist,
    Reader,
    Chaos,
}

const ROLES: [Role; 11] = [
    Role::Miner,
    Role::Fisher,
    Role::Merchant,
    Role::Barterer,
    Role::Banker,
    Role::Clanmate,
    Role::Gamer,
    Role::Smith,
    Role::Machinist,
    Role::Reader,
    Role::Chaos,
];

/// How a person plays, whatever they play. Everybody keeps one nature for the whole run.
struct Nature {
    name: &'static str,
    /// Shortest pause between commands and how much longer it can be, in milliseconds.
    pace: (u64, u64),
    /// Out of 100: tries again at once after a refusal.
    stubborn: u64,
    /// Out of 100: does something from another way of playing.
    curious: u64,
    /// Out of 100: sends a command twice or mistypes it.
    clumsy: u64,
    /// Out of 100: goes away for a while.
    restless: u64,
    /// Multiplies the amounts this person deals in.
    bold: u64,
}

#[rustfmt::skip]
const NATURES: [Nature; 8] = [
    Nature { name: "grinder", pace: (1_050, 150), stubborn: 60, curious: 3, clumsy: 2, restless: 0, bold: 1 },
    Nature { name: "casual", pace: (2_500, 5_000), stubborn: 5, curious: 30, clumsy: 5, restless: 6, bold: 1 },
    Nature { name: "whale", pace: (1_500, 1_500), stubborn: 20, curious: 10, clumsy: 2, restless: 2, bold: 40 },
    Nature { name: "miser", pace: (2_000, 2_000), stubborn: 10, curious: 5, clumsy: 0, restless: 2, bold: 1 },
    Nature { name: "explorer", pace: (1_300, 1_200), stubborn: 5, curious: 80, clumsy: 5, restless: 1, bold: 2 },
    Nature { name: "impatient", pace: (1_050, 50), stubborn: 95, curious: 5, clumsy: 25, restless: 1, bold: 3 },
    Nature { name: "beginner", pace: (3_000, 4_000), stubborn: 30, curious: 40, clumsy: 35, restless: 3, bold: 1 },
    Nature { name: "drop-in", pace: (1_100, 900), stubborn: 10, curious: 15, clumsy: 5, restless: 25, bold: 5 },
];

#[derive(Default)]
struct Journal {
    answered: AtomicU64,
    slowest_ms: AtomicU64,
    /// Answers by role and first line, digits removed, so one kind of answer is one row.
    kinds: Mutex<BTreeMap<String, u64>>,
    problems: Mutex<Vec<String>>,
    /// One conversation with the operator at a time, so answers are not mixed up.
    operator: tokio::sync::Mutex<()>,
    score: Mutex<raid::Score>,
    /// Database connections are being cut and the bot killed on purpose.
    faults: std::sync::atomic::AtomicBool,
    lost: AtomicU64,
}

impl Journal {
    fn problem(&self, text: String) {
        // While faults are injected, one lost answer is expected; damaged data never is.
        let lost = [
            "no answer",
            "nternal error",
            "right now.",
            "could not open a case",
            "confirm simulated exploit -> Rollback: ",
            "silenced the bot",
            "somebody else waited",
            "the founder is GONE",
        ];
        if self.faults.load(Ordering::Relaxed) && lost.iter().any(|sign| text.contains(sign)) {
            self.lost.fetch_add(1, Ordering::Relaxed);
            return;
        }
        self.problems.lock().unwrap().push(text);
    }
}

async fn ask(world: &World, journal: &Journal, role: &str, from: u64, text: &str) -> String {
    ask_post(world, journal, role, from, text)
        .await
        .map_or_else(String::new, |post| post.content)
}

async fn ask_post(
    world: &World,
    journal: &Journal,
    role: &str,
    from: u64,
    text: &str,
) -> Option<Post> {
    let mark = world.mark();
    let started = Instant::now();
    let id = world.type_in(CHANNEL, from, text);
    let Some(post) = world.answer(mark, id).await else {
        journal.problem(format!("no answer to {from}: {text}"));
        return None;
    };
    let took = u64::try_from(started.elapsed().as_millis()).unwrap();
    journal.answered.fetch_add(1, Ordering::Relaxed);
    journal.slowest_ms.fetch_max(took, Ordering::Relaxed);
    // "You cannot do that right now: <reason>" is an ordinary refusal.
    if post.content.trim_end().ends_with("right now.") || post.content.contains("nternal error") {
        journal.problem(format!("{from}: {text} -> {}", post.content));
    }
    let command: Vec<&str> = text.split_whitespace().take(3).collect();
    let line = post.content.lines().next().unwrap_or("");
    let line: String = line
        .chars()
        .filter(|c| !c.is_ascii_digit())
        .take(90)
        .collect();
    *journal
        .kinds
        .lock()
        .unwrap()
        .entry(format!("{role} {}: {line}", command.join(" ")))
        .or_default() += 1;
    Some(post)
}

/// What this player types next.
fn plan(role: Role, number: u64, crowd: u64, bold: u64, dice: &mut Dice) -> String {
    let other = player(dice.below(crowd));
    let read = dice.pick(&[
        "g balance",
        "g itembag",
        "g quest",
        "g profile",
        "g lb",
        "g market",
        "g events",
        "g tx",
        "g stats",
        "g achievements",
        "g title",
        "g equipment",
        "g shop",
        "g notifications",
        "g level",
        "g locker",
        "g catchbag",
        "g pokedex",
    ]);
    // Clans are numbered by founder; everybody else aims for one of them.
    let clan = format!("C{}", dice.below(4));
    let text = match (role, dice.below(10)) {
        (_, 9) | (Role::Reader, _) => read.to_owned(),
        (Role::Miner, 0..=4) => "g mine".to_owned(),
        (Role::Miner, 5..=6) => "g sell stone all".to_owned(),
        (Role::Miner, _) => dice
            .pick(&["g quest claim", "g smelt claim", "g sell wood_log all"])
            .to_owned(),
        (Role::Fisher, 0..=6) => "g fish".to_owned(),
        (Role::Fisher, _) => "g sell catch".to_owned(),
        (Role::Merchant, 0..=2) => {
            format!(
                "g market list {MARKER} {} {}",
                1 + dice.below(4),
                50 + dice.below(200)
            )
        }
        (Role::Merchant, 3..=7) => format!("g market buy {} 1", 1 + dice.below(crowd)),
        (Role::Merchant, _) => format!("g market cancel {}", 1 + dice.below(crowd)),
        // Neighbours of the same trade meet often, so sessions really complete.
        (Role::Barterer, step) => {
            let pair = player((number + 11) % crowd.max(1));
            match step {
                0..=1 => format!("g trade open <@{pair}>"),
                2 => format!("g trade money {}", 100 + dice.below(5_000 * bold)),
                3 => format!("g trade item {MARKER} {}", 1 + dice.below(3)),
                4..=5 => "g trade lock".to_owned(),
                6..=7 => format!("g trade confirm {}", 1 + dice.below(8)),
                _ => "g trade cancel".to_owned(),
            }
        }
        (Role::Banker, 0..=2) => format!("g bank deposit {}", 1 + dice.below(20_000 * bold)),
        (Role::Banker, 3..=4) => format!("g bank withdraw {}", 1 + dice.below(10_000 * bold)),
        (Role::Banker, 5) => "g lottery 1".to_owned(),
        (Role::Banker, _) => {
            format!("g pay <@{other}> {}", 1 + dice.below(3_000 * bold))
        }
        (Role::Clanmate, 0) => format!("g clan create {clan} Clan {clan}"),
        (Role::Clanmate, 1..=3) => format!("g clan join {clan}"),
        (Role::Clanmate, 4) => "g clan leave".to_owned(),
        (Role::Clanmate, 5) => format!("g clan kick <@{other}>"),
        (Role::Clanmate, 6) => format!("g clan transfer <@{other}>"),
        (Role::Clanmate, 7) => "g clan mode open".to_owned(),
        (Role::Clanmate, _) => "g clan".to_owned(),
        (Role::Gamer, _) => dice
            .pick(&[
                "g mg bomb create",
                "g mg bomb join",
                "g mg bomb leave",
                "g mg bomb start",
                "g mg hangman easy",
                "g mg e",
                "g mg wordle",
                "g mg crane",
                "g mg math algebra",
                "g mg records",
                "g mg trivia",
            ])
            .to_owned(),
        // `{gear}` becomes the number of a piece of this player's own equipment.
        (Role::Smith, step) => match step {
            0..=1 => "g upgrade {gear}".to_owned(),
            2 => "g repair {gear}".to_owned(),
            3 => dice
                .pick(&[
                    "g forge copper pickaxe",
                    "g forge copper boots",
                    "g forge alloy bronze",
                ])
                .to_owned(),
            4 => "g smelt resource.ore.copper 8 coal".to_owned(),
            5 => dice
                .pick(&[
                    "g forge claim",
                    "g repair claim",
                    "g smelt claim",
                    "g smelt stop",
                ])
                .to_owned(),
            6 => format!("g market list {{gear}} 1 {}", 500 + dice.below(500)),
            7 => format!("g market buy {} 1", 1 + dice.below(crowd)),
            _ => dice.pick(&["g equip {gear}", "g unequip sword"]).to_owned(),
        },
        (Role::Machinist, _) => {
            let machine = dice.pick(&["am", "af"]);
            let step = dice.pick(&[
                "unlock",
                "up bait",
                "up storage",
                "fuel 4",
                "start 0",
                "collect",
                "",
            ]);
            format!("g {machine} {step}").trim_end().to_owned()
        }
        (Role::Chaos, _) => dice
            .pick(&[
                "g pay <@1> 5",
                "g pay x -5",
                "g market buy 999999",
                "g market list coal -1 0",
                "g trade confirm 99999999999",
                "g sell all 9223372036854775807",
                "g bank deposit 0",
                "g clan kick <@0>",
                "g mg 💣",
                "g enchant ' or 1=1 --",
                "g quest claim 99",
                "g forge \u{202e}\u{0}",
                "g title @everyone",
                "g upgrade",
                "g open",
                "g",
            ])
            .to_owned(),
    };
    // "g" alone is no command; it would never be answered.
    if text == "g" {
        "g help".to_owned()
    } else {
        text
    }
}

async fn live(
    world: Arc<World>,
    journal: Arc<Journal>,
    gate: Arc<tokio::sync::RwLock<()>>,
    number: u64,
    crowd: u64,
    seed: u64,
    until: Instant,
) {
    let trade = ROLES[usize::try_from(number).unwrap() % ROLES.len()];
    // 8 natures against 11 roles: every pairing appears once in 88 people.
    let nature = &NATURES[usize::try_from(number).unwrap() % NATURES.len()];
    let me = player(number);
    let mut dice = Dice(seed ^ (number << 32));
    while Instant::now() < until {
        if dice.below(100) < nature.restless {
            tokio::time::sleep(Duration::from_secs(5 + dice.below(15))).await;
        }
        // Never faster than one command a second, or answers would be withheld.
        let (least, more) = nature.pace;
        tokio::time::sleep(Duration::from_millis(least + dice.below(more))).await;
        let _open = gate.read().await;
        let role = if dice.below(100) < nature.curious {
            ROLES[usize::try_from(dice.below(ROLES.len() as u64)).unwrap()]
        } else {
            trade
        };
        let name = format!("{role:?}");
        let mut text = plan(role, number, crowd, nature.bold, &mut dice);
        if dice.below(100) < nature.clumsy {
            if dice.below(2) == 0 {
                // An impatient second copy: a new message, not a redelivery.
                world.type_in(CHANNEL, me, &text);
                tokio::time::sleep(Duration::from_secs(1)).await;
            } else {
                text.push_str("  0");
            }
        }
        if text.contains("{gear}") {
            text = text.replace("{gear}", &some_gear(&world, me).await);
        }
        if matches!(role, Role::Chaos) {
            // The same event twice, and a button that belongs to somebody else.
            if dice.below(4) == 0 {
                let id = world.type_in(CHANNEL, me, "g mine");
                world.deliver(id, CHANNEL, me, "g mine");
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
            let recent = world.mark().saturating_sub(40);
            let button = world.posts_since(recent).into_iter().find_map(|post| {
                let id = post.components[0]["components"][0]["custom_id"].as_str()?;
                Some((post.channel, id.to_owned()))
            });
            if let Some((channel, id)) = button {
                world.tap(me, channel, &id, &[]);
                world.tap(me, channel, &id, &[]);
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        }
        let mut answer = ask_post(&world, &journal, &name, me, &text).await;
        *journal
            .kinds
            .lock()
            .unwrap()
            .entry(format!("nature {}", nature.name))
            .or_default() += 1;
        let refused = answer.as_ref().is_some_and(|post| {
            ["cannot", "failed", "rejected"]
                .iter()
                .any(|word| post.content.contains(word))
        });
        if refused && dice.below(100) < nature.stubborn {
            tokio::time::sleep(Duration::from_millis(1_100)).await;
            answer = ask_post(&world, &journal, &name, me, &text).await;
        }
        // The machine asks for a small sum before it leaves.
        if let Some(post) = &answer
            && let Some(sum) = post.content.split("start 0 <").nth(1)
        {
            let numbers = sum.split(|c: char| !c.is_ascii_digit());
            let numbers: Vec<u64> = numbers.filter_map(|n| n.parse().ok()).take(2).collect();
            tokio::time::sleep(Duration::from_millis(1_100)).await;
            let solved = format!("{text} {}", numbers.iter().sum::<u64>());
            ask(&world, &journal, &name, me, &solved).await;
        }
        // A preview is accepted with its first button, twice, as an impatient person does.
        if matches!(role, Role::Smith | Role::Machinist)
            && let Some(post) = answer
            && let Some(button) = post.components[0]["components"][0]["custom_id"].as_str()
        {
            tokio::time::sleep(Duration::from_millis(1_100)).await;
            world.tap(me, post.channel, button, &[]);
            world.tap(me, post.channel, button, &[]);
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    }
}

async fn number(world: &World, sql: &'static str) -> i64 {
    sqlx::query_scalar(sql)
        .fetch_one(&world.pool)
        .await
        .unwrap()
}

/// Rules that must hold whenever nobody is in the middle of something.
async fn check(world: &World, markers: i64, problems: &mut Vec<String>) {
    for (what, sql) in [
        (
            "wallets that differ from the ledger",
            "SELECT count(*) FROM player_balances b WHERE b.wallet <> COALESCE((SELECT \
                 SUM(p.amount) FROM ledger_postings p WHERE p.player_id = b.player_id \
                 AND p.account_kind = 'WALLET'), 0)",
        ),
        (
            "banks that differ from the ledger",
            "SELECT count(*) FROM player_balances b WHERE b.bank <> COALESCE((SELECT \
                 SUM(p.amount) FROM ledger_postings p WHERE p.player_id = b.player_id \
                 AND p.account_kind = 'BANK'), 0)",
        ),
        (
            "banks that differ from their deposits",
            "SELECT count(*) FROM player_balances b WHERE b.bank <> COALESCE((SELECT \
                 SUM(l.principal_remaining) FROM bank_lots l WHERE l.player_id = b.player_id), 0)",
        ),
        (
            "players whose trade escrow differs from their open offer",
            "SELECT count(*) FROM players x WHERE COALESCE((SELECT SUM(p.amount) \
                 FROM ledger_postings p WHERE p.player_id = x.id AND p.account_kind = 'ESCROW'), 0) \
               <> COALESCE((SELECT SUM(o.money) FROM trade_offers o JOIN trade_sessions s \
                 ON s.id = o.session_id WHERE s.state = 'OPEN' AND o.locked AND o.player_id = x.id), 0)",
        ),
        (
            "ledger transactions that do not balance",
            "SELECT count(*) FROM (SELECT 1 FROM ledger_postings GROUP BY transaction_id \
                 HAVING SUM(amount) <> 0) t",
        ),
        (
            "pieces of equipment in Market escrow without an open listing, or the reverse",
            "SELECT count(*) FROM (SELECT id FROM item_instances WHERE location = 'MARKET_ESCROW') i \
               FULL JOIN (SELECT item_instance_id AS id FROM market_listings \
                 WHERE state = 'ACTIVE' AND item_instance_id IS NOT NULL) l USING (id) \
              WHERE i.id IS NULL OR l.id IS NULL",
        ),
        (
            "pieces of equipment in trade escrow without a locked offer",
            "SELECT count(*) FROM item_instances i WHERE i.location = 'TRADE_ESCROW' \
                AND NOT EXISTS (SELECT 1 FROM trade_offer_uniques u JOIN trade_sessions s \
                  ON s.id = u.session_id AND s.state = 'OPEN' JOIN trade_offers o \
                  ON o.session_id = u.session_id AND o.player_id = u.player_id AND o.locked \
                 WHERE u.item_instance_id = i.id)",
        ),
        (
            "players whose debt differs from its history",
            "SELECT count(*) FROM player_balances b WHERE b.liability <> COALESCE((SELECT \
                 SUM(e.delta) FROM liability_events e WHERE e.player_id = b.player_id), 0) \
                AND EXISTS (SELECT 1 FROM players p WHERE p.id = b.player_id \
                  AND p.status <> 'DELETED')",
        ),
        (
            "negative stacks or Wallets",
            "SELECT (SELECT count(*) FROM item_stacks WHERE quantity <= 0) \
                  + (SELECT count(*) FROM player_balances WHERE wallet < 0 OR bank < 0)",
        ),
        (
            "operations left pending",
            "SELECT count(*) FROM operations WHERE state = 'PENDING'",
        ),
        (
            // Everybody starts with 40 markers and 60 of five materials; true deaths are journalled.
            "stacks that differ from the journal of asset events",
            "SELECT count(*) FROM (SELECT player_id, definition_key AS key, SUM(quantity) AS n \
                 FROM item_stacks GROUP BY 1, 2) s FULL JOIN (SELECT player_id, \
                 payload->'receipt'->>'definition_key' AS key, \
                 SUM(CASE event_kind WHEN 'STACK_SUBCONSUMPTION_CONSUMED' THEN -1 ELSE 1 END \
                     * (payload->'receipt'->>'quantity')::BIGINT) AS n FROM asset_events \
                  WHERE event_kind IN ('STACK_SUBCONSUMPTION_CONSUMED', 'STACK_SUBDELIVERY_DELIVERED') \
                  GROUP BY 1, 2) e USING (player_id, key) JOIN players p ON p.id = player_id \
              WHERE p.status <> 'DELETED' AND p.discord_user_id < 100000000000005750 \
                AND COALESCE(s.n, 0) <> COALESCE(e.n, 0) + CASE \
                    WHEN key = 'resource.netherite_scrap' THEN 40 \
                    WHEN key IN ('resource.coal', 'resource.ore.copper', 'resource.ingot.copper', \
                                 'resource.ingot.iron', 'resource.wood.log') THEN 60 ELSE 0 END",
        ),
        (
            "players paid for one Daily game more than once a day",
            "SELECT count(*) FROM (SELECT o.player_id FROM ledger_transactions t \
                 JOIN operations o ON o.id = t.operation_id \
                WHERE t.kind = 'MINIGAME_REWARD' AND o.kind LIKE 'MINIGAME_DAILY%' \
                GROUP BY o.player_id, o.kind, (t.created_at AT TIME ZONE 'Asia/Bangkok')::DATE \
               HAVING count(*) > 1) x",
        ),
        (
            // A bucket of 10,000 that refills with 12.5 a second.
            "players above the published Minigame income",
            "SELECT count(*) FROM (SELECT p.player_id FROM ledger_postings p \
                 JOIN ledger_transactions t ON t.id = p.transaction_id \
                 JOIN operations o ON o.id = t.operation_id JOIN players u ON u.id = p.player_id \
                WHERE t.kind = 'MINIGAME_REWARD' AND o.kind NOT LIKE 'MINIGAME_DAILY%' \
                GROUP BY p.player_id HAVING SUM(p.amount) > 10000 + 12.5 * EXTRACT(EPOCH FROM \
                    now() - (SELECT min(created_at) FROM operations WHERE kind = 'SIM_GIFT'))) x",
        ),
        (
            "games paid more often than their start cooldown allows",
            "SELECT count(*) FROM (SELECT o.player_id FROM ledger_transactions t \
                 JOIN operations o ON o.id = t.operation_id JOIN (VALUES \
                    ('MINIGAME_WORDLE', 90), ('MINIGAME_HANGMAN', 75), ('MINIGAME_TYPING', 90), \
                    ('MINIGAME_GUESSR', 90), ('MINIGAME_MATH_RUSH', 90), \
                    ('MINIGAME_GUESSR_STREAK', 600)) c(kind, wait) ON c.kind = o.kind \
                WHERE t.kind = 'MINIGAME_REWARD' GROUP BY o.player_id, o.kind, c.wait \
               HAVING count(*) > 1 + EXTRACT(EPOCH FROM now() - (SELECT min(created_at) \
                    FROM operations WHERE kind = 'SIM_GIFT')) / c.wait) x",
        ),
        (
            "rewards from games that never pay",
            "SELECT count(*) FROM ledger_transactions t JOIN operations o ON o.id = t.operation_id \
              WHERE t.kind = 'MINIGAME_REWARD' AND o.kind NOT IN ('MINIGAME_WORDLE', \
                    'MINIGAME_HANGMAN', 'MINIGAME_TYPING', 'MINIGAME_GUESSR', \
                    'MINIGAME_GUESSR_STREAK', 'MINIGAME_MATH_RUSH', 'MINIGAME_DAILY_WORDLE', \
                    'MINIGAME_DAILY_HANGMAN', 'MINIGAME_DAILY_GUESSR', 'MINIGAME_WORDCHAIN', \
                    'MINIGAME_TRIVIA_AMBIENT', 'MINIGAME_REWARD_RELEASE')",
        ),
        (
            "transfers that created Money",
            "SELECT count(*) FROM ledger_transactions t JOIN ledger_postings p \
                 ON p.transaction_id = t.id WHERE p.account_kind = 'SYSTEM' AND p.amount < 0 \
                AND t.kind IN ('PAY_TRANSFER', 'BANK_DEPOSIT', 'BANK_WITHDRAW', 'MARKET_SALE', \
                 'TRADE_ESCROW', 'TRADE_RELEASE', 'TRADE_SETTLEMENT', 'WALLET_SPEND')",
        ),
        (
            "payments inside the sender's cooldown",
            "SELECT count(*) FROM (SELECT created_at - lag(created_at) OVER (PARTITION BY \
                 sender_id ORDER BY created_at) AS gap FROM player_pay_transfers) t \
              WHERE gap < INTERVAL '4900 milliseconds'",
        ),
        (
            "clans without exactly one owner",
            "SELECT count(*) FROM clans c WHERE c.disbanded_at IS NULL AND 1 <> (SELECT count(*) \
                 FROM clan_members m WHERE m.clan_id = c.id AND m.role = 'OWNER')",
        ),
        (
            "players in two open trades",
            "SELECT count(*) FROM (SELECT p FROM trade_sessions, \
                 LATERAL (VALUES (initiator_id), (partner_id)) v(p) WHERE state = 'OPEN' \
                 GROUP BY p HAVING count(*) > 1) t",
        ),
        (
            "game seats held by finished matches",
            "SELECT count(*) FROM minigame_player_leases l JOIN minigame_matches m \
                 ON m.id = l.match_id WHERE m.ended_at IS NOT NULL",
        ),
        (
            "deadlocks",
            "SELECT deadlocks FROM pg_stat_database WHERE datname = current_database()",
        ),
    ] {
        let found = number(world, sql).await;
        if found != 0 {
            problems.push(format!("{found} {what}"));
        }
    }
    let total = number(
        world,
        "SELECT (COALESCE((SELECT SUM(quantity) FROM item_stacks \
                  WHERE definition_key = 'resource.netherite_scrap'), 0) \
              + COALESCE((SELECT SUM(quantity_remaining) FROM market_listings \
                  WHERE definition_key = 'resource.netherite_scrap' AND state = 'ACTIVE'), 0) \
              + COALESCE((SELECT SUM(i.quantity) FROM trade_offer_items i JOIN trade_sessions s \
                  ON s.id = i.session_id AND s.state = 'OPEN' \
                  JOIN trade_offers o ON o.session_id = i.session_id \
                  AND o.player_id = i.player_id AND o.locked \
                  WHERE i.definition_key = 'resource.netherite_scrap'), 0) \
              + COALESCE((SELECT SUM(quantity) FROM trash_entries \
                  WHERE definition_key = 'resource.netherite_scrap' AND state = 'TRASHED'), 0) \
              + COALESCE((SELECT SUM(quantity) FROM pending_asset_deliveries \
                  WHERE definition_key = 'resource.netherite_scrap' AND state = 'PENDING'), 0) \
              + COALESCE((SELECT SUM((payload->'receipt'->>'quantity')::BIGINT) FROM asset_events \
                  WHERE payload->>'source' IN ('NPC_SALE', 'MANUAL_MINING_TRUE_DEATH') \
                    AND payload->'receipt'->>'definition_key' = 'resource.netherite_scrap'), 0) \
              + COALESCE((SELECT SUM(40 + COALESCE((SELECT SUM(CASE e.event_kind \
                      WHEN 'STACK_SUBCONSUMPTION_CONSUMED' THEN -1 ELSE 1 END \
                      * (e.payload->'receipt'->>'quantity')::BIGINT) FROM asset_events e \
                     WHERE e.player_id = p.id AND e.payload->'receipt'->>'definition_key' \
                           = 'resource.netherite_scrap'), 0)) FROM players p \
                  JOIN operations o ON o.player_id = p.id AND o.kind = 'SIM_GIFT' \
                 WHERE p.status = 'DELETED'), 0))::BIGINT",
    )
    .await;
    if total != markers {
        problems.push(format!("{total} marker items instead of {markers}"));
    }
}

/// Any piece of this player's equipment, or a number that belongs to nobody.
async fn some_gear(world: &World, user: u64) -> String {
    sqlx::query_scalar::<_, String>(
        "SELECT i.id::TEXT FROM item_instances i JOIN players p ON p.id = i.owner_player_id \
          WHERE p.discord_user_id = $1 AND i.location IN ('TOOL_LOCKER', 'EQUIPPED') \
          ORDER BY i.definition_key <> 'equipment.sword.iron', random() LIMIT 1",
    )
    .bind(i64::try_from(user).unwrap())
    .fetch_optional(&world.pool)
    .await
    .unwrap()
    .unwrap_or_else(|| "00000000-0000-7000-8000-000000000000".to_owned())
}

/// An operator undoes payments while people keep using the Money.
async fn undo(
    world: Arc<World>,
    journal: Arc<Journal>,
    gate: Arc<tokio::sync::RwLock<()>>,
    until: Instant,
) {
    while Instant::now() < until {
        tokio::time::sleep(Duration::from_secs(3)).await;
        let _open = gate.read().await;
        let payment: Option<String> = sqlx::query_scalar(
            "SELECT o.id::TEXT FROM operations o WHERE o.kind = 'PAY' AND o.state = 'COMMITTED' \
                AND o.actor_discord_user_id < 100000000000005900 \
                AND NOT EXISTS (SELECT 1 FROM operation_rollbacks r \
                                 WHERE r.source_operation_id = o.id) \
              ORDER BY o.committed_at DESC LIMIT 1",
        )
        .fetch_optional(&world.pool)
        .await
        .unwrap();
        let Some(payment) = payment else {
            continue;
        };
        let text = format!("g op rollback {payment} confirm simulated exploit");
        let answer = {
            let _alone = journal.operator.lock().await;
            world.try_dm(OPERATOR, &text).await
        };
        let first = answer.lines().next().unwrap_or("");
        let line: String = first.chars().filter(|c| !c.is_ascii_hexdigit()).collect();
        if answer.is_empty() {
            journal.problem(format!("{text} -> no answer"));
        } else if answer.contains("nternal error") || answer.contains("atabase") {
            journal.problem(format!("{text} -> {answer}"));
        }
        *journal
            .kinds
            .lock()
            .unwrap()
            .entry(format!("Operator rollback: {line}"))
            .or_default() += 1;
    }
}

async fn wallet(world: &World, user: u64) -> i64 {
    sqlx::query_scalar(
        "SELECT b.wallet FROM player_balances b JOIN players p ON p.id = b.player_id \
          WHERE p.discord_user_id = $1",
    )
    .bind(i64::try_from(user).unwrap())
    .fetch_one(&world.pool)
    .await
    .unwrap()
}

/// Opens accounts, then gives everybody Money through the ledger and marker items.
async fn settle_in(world: &World, users: &[u64]) {
    for group in users.chunks(25) {
        let replies = futures_util::future::join_all(
            group.iter().map(|u| world.dm(*u, "g register accept 1")),
        )
        .await;
        for reply in replies {
            assert!(reply.starts_with("Graphite account ready"), "{reply}");
        }
    }
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "BEGIN; \
         UPDATE players SET created_at = now() - INTERVAL '60 days'; \
         UPDATE player_progression SET account_xp = 172370, activity_xp_points = 200000; \
         CREATE TEMP TABLE gift ON COMMIT DROP AS SELECT id AS player_id, \
             gen_random_uuid() AS op, gen_random_uuid() AS tx FROM players; \
         INSERT INTO operations (id, external_request_key, player_id, kind, state, policy_version, \
             request_hash, rng_root, committed_at) \
         SELECT op, 'sim:gift:' || player_id, player_id, 'SIM_GIFT', 'COMMITTED', 1, \
             decode(repeat('00', 32), 'hex'), decode(repeat('00', 32), 'hex'), now() FROM gift; \
         INSERT INTO ledger_transactions (id, operation_id, kind) SELECT tx, op, 'SIM_GIFT' FROM gift; \
         INSERT INTO ledger_postings (transaction_id, sequence, player_id, account_kind, amount) \
             SELECT tx, 0, player_id, 'WALLET', {MONEY_EACH} FROM gift \
             UNION ALL SELECT tx, 1, NULL, 'SYSTEM', -{MONEY_EACH} FROM gift; \
         UPDATE player_balances SET wallet = wallet + {MONEY_EACH}; \
         UPDATE player_storage_profiles SET wallet_level = 40; \
         INSERT INTO item_stacks (player_id, definition_key, definition_version, location, quantity) \
             SELECT id, '{MARKER}', 1, 'ITEM_BAG', {MARKERS_EACH} FROM players \
             UNION ALL SELECT id, v.key, 1, 'ITEM_BAG', 60 FROM players, (VALUES \
                 ('resource.coal'), ('resource.ore.copper'), ('resource.ingot.copper'), \
                 ('resource.ingot.iron'), ('resource.wood.log')) v(key); \
         CREATE TEMP TABLE sword ON COMMIT DROP AS SELECT gen_random_uuid() AS id, player_id, op \
             FROM gift, generate_series(1, 3); \
         INSERT INTO item_instances (id, definition_key, definition_version, owner_player_id, \
             created_by_operation_id, location, current_durability, max_durability) \
             SELECT id, 'equipment.sword.iron', 1, player_id, op, 'TOOL_LOCKER', 80, 100 FROM sword; \
         INSERT INTO item_instance_equipment_structural_state (item_instance_id, \
             creation_roll_numerator, creation_roll_denominator, upgrade_level, \
             normal_enchant_slot_capacity, special_enchant_slot_capacity) \
             SELECT id, 1, 2, 3, 4, 3 FROM sword; \
         COMMIT;"
    )))
    .execute(&world.pool)
    .await
    .unwrap();
}

/// Everybody types at once; the answers come back in the order of the senders.
async fn together(world: &World, journal: &Journal, lines: &[(u64, String)]) -> Vec<String> {
    futures_util::future::join_all(
        lines
            .iter()
            .map(|(user, text)| ask(world, journal, "race", *user, text)),
    )
    .await
}

async fn directed_races(world: &World, journal: &Journal) {
    let racer = |n: u64| player(RACERS + n);
    let expect = |holds: bool, what: &str, answers: &[String]| {
        if !holds {
            journal.problem(format!("race: {what}: {answers:#?}"));
        }
    };

    // Twelve buyers, one unit.
    let listed = ask(
        world,
        journal,
        "race",
        racer(0),
        &format!("g market list {MARKER} 1 100"),
    )
    .await;
    let listing = listed
        .split('#')
        .nth(1)
        .and_then(|rest| rest.split(':').next())
        .unwrap_or("0")
        .to_owned();
    let lines: Vec<_> = (1..=12)
        .map(|n| (racer(n), format!("g market buy {listing} 1")))
        .collect();
    let answers = together(world, journal, &lines).await;
    let bought = answers.iter().filter(|a| a.starts_with("Bought")).count();
    expect(bought == 1, "one buyer gets the last unit", &answers);

    // One message delivered five times pays once.
    let (from, to) = (racer(1), racer(2));
    let (before, had) = (wallet(world, from).await, wallet(world, to).await);
    let text = format!("g pay <@{to}> 1000");
    let mark = world.mark();
    let id = world.type_in(CHANNEL, from, &text);
    for _ in 0..4 {
        world.deliver(id, CHANNEL, from, &text);
    }
    let first = world.answer(mark, id).await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    let paid = (
        before - wallet(world, from).await,
        wallet(world, to).await - had,
    );
    expect(
        paid.0 >= 1_000 && paid.0 < 2_000 && paid.1 > 0 && paid.1 <= 1_000,
        &format!("a redelivered payment is made once: {paid:?}"),
        &[format!("{first:?}")],
    );

    // Five payments that would each take most of the Wallet, sent at once.
    let (from, to) = (racer(3), racer(4));
    let amount = wallet(world, from).await * 6 / 10;
    let lines: Vec<_> = (0..5)
        .map(|_| (from, format!("g pay <@{to}> {amount}")))
        .collect();
    let before = wallet(world, from).await;
    let answers = together(world, journal, &lines).await;
    expect(
        before - wallet(world, from).await < amount * 2,
        "a Wallet is not spent twice",
        &answers,
    );

    // Payments in both directions lock two people in opposite order.
    for _ in 0..3 {
        let lines: Vec<_> = (0..12)
            .map(|n| {
                let (from, to) = (racer(n), racer(if n % 2 == 0 { n + 1 } else { n - 1 }));
                (from, format!("g pay <@{to}> 10"))
            })
            .collect();
        together(world, journal, &lines).await;
        tokio::time::sleep(Duration::from_secs(5)).await;
    }

    // Confirming and cancelling the same trade.
    let mut finished = 0;
    for round in 0..4 {
        let (a, b) = (racer(20 + round * 2), racer(21 + round * 2));
        for (user, text) in [
            (a, format!("g trade open <@{b}>")),
            (a, "g trade money 5000".to_owned()),
            (b, format!("g trade item {MARKER} 2")),
            (a, "g trade lock".to_owned()),
        ] {
            ask(world, journal, "race", user, &text).await;
        }
        let locked = ask(world, journal, "race", b, "g trade lock").await;
        let revision = locked
            .split("revision ")
            .nth(1)
            .and_then(|rest| rest.split('*').next())
            .unwrap_or("0")
            .to_owned();
        let confirm = format!("g trade confirm {revision}");
        ask(world, journal, "race", a, &confirm).await;
        let answers = together(
            world,
            journal,
            &[(b, confirm), (a, "g trade cancel".to_owned())],
        )
        .await;
        let done = answers.iter().any(|a| a.contains("Trade completed"));
        let cancelled = answers.iter().any(|a| a.contains("Trade cancelled"));
        expect(done != cancelled, "a trade ends one way", &answers);
        finished += u32::from(done);
    }
    println!("trade races won by the confirmation: {finished} of 4");

    // One founder and one person joining while the clan is disbanded.
    let founded = ask(
        world,
        journal,
        "race",
        racer(30),
        "g clan create RACE Racing Club",
    )
    .await;
    let open = ask(world, journal, "race", racer(30), "g clan mode open").await;
    expect(
        !founded.contains("failed") && !open.contains("failed"),
        "a clan is founded",
        &[founded, open],
    );
    let mut lines: Vec<_> = (31..40)
        .map(|n| (racer(n), "g clan join RACE".to_owned()))
        .collect();
    lines.insert(4, (racer(30), "g clan disband confirm".to_owned()));
    let answers = together(world, journal, &lines).await;
    let joined = answers.iter().filter(|a| !a.contains("failed")).count();
    println!("clan race: {joined} of 10 commands went through");
    let ghosts = number(
        world,
        "SELECT count(*) FROM clan_members m JOIN clans c ON c.id = m.clan_id \
          WHERE c.disbanded_at IS NOT NULL",
    )
    .await;
    expect(
        ghosts == 0,
        "nobody stays in a disbanded clan",
        &[ghosts.to_string()],
    );
}

/// Cuts random database connections in the middle of whatever they do, and kills the bot now and
/// then without waiting for anybody.
async fn faults(world: Arc<World>, seed: u64, until: Instant) -> (u64, u64) {
    let mut dice = Dice(seed ^ 0xdead);
    let mut turn = 0_u32;
    let (mut cut, mut kills) = (0, 0);
    while Instant::now() < until {
        tokio::time::sleep(Duration::from_millis(400 + dice.below(1_600))).await;
        turn += 1;
        if turn.is_multiple_of(40) {
            world.restart().await;
            kills += 1;
            continue;
        }
        cut += sqlx::query(
            "SELECT pg_terminate_backend(pid) FROM (SELECT pid FROM pg_stat_activity \
              WHERE datname = current_database() AND pid <> pg_backend_pid() \
                AND application_name <> 'graphite-test' AND xact_start IS NOT NULL \
              ORDER BY random() LIMIT 2) victims",
        )
        .execute(&world.pool)
        .await
        .map_or(0, |done| done.rows_affected());
    }
    (cut, kills)
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "heavy: a crowd of players for minutes; run it by name"]
async fn a_busy_server_stays_consistent() {
    let Some(world) = World::start_with("ecosystem", 32).await else {
        return;
    };
    let world = Arc::new(world);
    let crowd = setting("GRAPHITE_SIM_PLAYERS", 90);
    let seconds = setting("GRAPHITE_SIM_SECONDS", 180);
    let seed = setting("GRAPHITE_SIM_SEED", 20_261_224);
    assert!(crowd < 600, "the crowd is numbered below the raiders");
    let mut users: Vec<u64> = (0..crowd).map(player).collect();
    users.extend((0..40).map(|n| player(RACERS + n)));
    users.extend(raid::accounts());
    users.extend(havoc::accounts());
    users.extend(arcade::accounts());
    settle_in(&world, &users).await;
    let markers = i64::try_from(users.len()).unwrap() * MARKERS_EACH;
    let journal = Arc::new(Journal::default());
    let mut problems = Vec::new();
    check(&world, markers, &mut problems).await;
    assert!(
        problems.is_empty(),
        "the starting state is wrong: {problems:#?}"
    );

    raid::stock_vaults(&world, &journal).await;
    let vaults = raid::vaults(&world).await;
    assert!(!vaults.is_empty());
    let gate = Arc::new(tokio::sync::RwLock::new(()));
    let inject = setting("GRAPHITE_SIM_FAULTS", 0) == 1;
    journal.faults.store(inject, Ordering::Relaxed);
    let until = Instant::now() + Duration::from_secs(seconds);
    let people: Vec<_> = (0..crowd)
        .map(|number| {
            tokio::spawn(live(
                world.clone(),
                journal.clone(),
                gate.clone(),
                number,
                crowd,
                seed,
                until,
            ))
        })
        .collect();
    let operator = tokio::spawn(undo(world.clone(), journal.clone(), gate.clone(), until));
    let raiders = tokio::spawn(raid::assault(
        world.clone(),
        journal.clone(),
        gate.clone(),
        seed,
        until,
    ));
    let arcade = tokio::spawn(arcade::evening(
        world.clone(),
        journal.clone(),
        gate.clone(),
        seed,
        until,
    ));
    let vandals = tokio::spawn(havoc::riot(
        world.clone(),
        journal.clone(),
        gate.clone(),
        seed,
        until,
    ));
    directed_races(&world, &journal).await;
    let faults = inject.then(|| tokio::spawn(faults(world.clone(), seed, until)));

    // Half way, the bot dies in the middle of payments and comes back.
    tokio::time::sleep(Duration::from_secs(seconds / 4)).await;
    {
        let _closed = gate.write().await;
        let sent: Vec<_> = (0..40)
            .map(|n| {
                let from = player(RACERS + n);
                let text = format!("g pay <@{}> 7", player(RACERS + (n + 1) % 40));
                (world.type_in(CHANNEL, from, &text), from, text)
            })
            .collect();
        tokio::time::sleep(Duration::from_millis(60)).await;
        world.restart().await;
        // Discord delivers again what the bot never acknowledged.
        for (id, from, text) in &sent {
            world.deliver(*id, CHANNEL, *from, text);
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
        let twice = number(
            &world,
            "SELECT count(*) FROM (SELECT actor_discord_user_id FROM operations \
              WHERE kind = 'PAY' AND state = 'COMMITTED' \
                AND committed_at > now() - INTERVAL '30 seconds' \
                AND actor_discord_user_id >= 100000000000005900 \
              GROUP BY 1 HAVING count(*) > 1) t",
        )
        .await;
        if twice != 0 {
            journal.problem(format!("{twice} payments were made twice across a restart"));
        }
    }

    for person in people
        .into_iter()
        .chain([operator, raiders, vandals, arcade])
    {
        if let Err(error) = person.await {
            journal.problem(format!("a player crashed: {error}"));
        }
    }
    if let Some(faults) = faults {
        let (cut, kills) = faults.await.unwrap();
        println!("injected faults: {cut} connections cut, {kills} kills of the bot");
        assert!(cut > 0 && kills > 0, "no faults were injected");
    }
    tokio::time::sleep(Duration::from_secs(3)).await;
    check(&world, markers, &mut problems).await;
    for (was, is) in vaults.iter().zip(raid::vaults(&world).await) {
        if raid::robbed(was, &is) {
            problems.push(format!("CHEAT a Vault was robbed: {was:?} -> {is:?}"));
        }
    }
    println!("{:>6} {:>6} {:>7}  trick", "tried", "landed", "worked");
    for (trick, (tried, landed, worked)) in journal.score.lock().unwrap().iter() {
        println!("{tried:>6} {landed:>6} {worked:>7}  {trick}");
    }
    problems.extend(journal.problems.lock().unwrap().drain(..));
    for (kind, count) in journal.kinds.lock().unwrap().iter() {
        println!("{count:>6}  {kind}");
    }
    println!(
        "seed {seed}: {} answers, {} lost to injected faults, slowest {} ms",
        journal.answered.load(Ordering::Relaxed),
        journal.lost.load(Ordering::Relaxed),
        journal.slowest_ms.load(Ordering::Relaxed)
    );
    assert!(
        problems.is_empty(),
        "{} problems: {problems:#?}",
        problems.len()
    );
}
