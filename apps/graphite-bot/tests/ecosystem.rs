//! A crowd of fake players on the fake Discord, using the real bot the way a busy server would.
//!
//! It looks for what single-feature tests cannot show: races between features and players. Run:
//! `cargo test -p graphite-bot --features e2e --test ecosystem -- --ignored --nocapture`.
//! `GRAPHITE_SIM_SECONDS`, `GRAPHITE_SIM_PLAYERS` and `GRAPHITE_SIM_SEED` change its size. The
//! seed fixes what players choose to do, not the order in which the bot gets to it.

#![recursion_limit = "256"]

mod support;

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use support::{CHANNEL, World, player};

/// No persona can mine, sell or use this, so its total never changes.
const MARKER: &str = "resource.netherite_scrap";
const MARKERS_EACH: i64 = 40;
const MONEY_EACH: i64 = 200_000;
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
    Reader,
    Chaos,
}

const ROLES: [Role; 9] = [
    Role::Miner,
    Role::Fisher,
    Role::Merchant,
    Role::Barterer,
    Role::Banker,
    Role::Clanmate,
    Role::Gamer,
    Role::Reader,
    Role::Chaos,
];

#[derive(Default)]
struct Journal {
    answered: AtomicU64,
    slowest_ms: AtomicU64,
    /// Answers by role and first line, digits removed, so one kind of answer is one row.
    kinds: Mutex<BTreeMap<String, u64>>,
    problems: Mutex<Vec<String>>,
}

impl Journal {
    fn problem(&self, text: String) {
        self.problems.lock().unwrap().push(text);
    }
}

async fn ask(world: &World, journal: &Journal, role: &str, from: u64, text: &str) -> String {
    let mark = world.mark();
    let started = Instant::now();
    let id = world.type_in(CHANNEL, from, text);
    let Some(post) = world.answer(mark, id).await else {
        journal.problem(format!("no answer to {from}: {text}"));
        return String::new();
    };
    let took = u64::try_from(started.elapsed().as_millis()).unwrap();
    journal.answered.fetch_add(1, Ordering::Relaxed);
    journal.slowest_ms.fetch_max(took, Ordering::Relaxed);
    if post.content.contains("right now") || post.content.contains("nternal error") {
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
    post.content
}

/// What this player types next.
fn plan(role: Role, number: u64, crowd: u64, dice: &mut Dice) -> String {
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
        (Role::Miner, 5..=6) => "g sell cobblestone all".to_owned(),
        (Role::Miner, _) => dice
            .pick(&["g quest claim all", "g smelt copper 5", "g sell stone all"])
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
            let pair = player((number + 9) % crowd.max(1));
            match step {
                0..=1 => format!("g trade open <@{pair}>"),
                2 => format!("g trade money {}", 100 + dice.below(5_000)),
                3 => format!("g trade item {MARKER} {}", 1 + dice.below(3)),
                4..=5 => "g trade lock".to_owned(),
                6..=7 => format!("g trade confirm {}", 1 + dice.below(8)),
                _ => "g trade cancel".to_owned(),
            }
        }
        (Role::Banker, 0..=2) => format!("g bank deposit {}", 1 + dice.below(20_000)),
        (Role::Banker, 3..=4) => format!("g bank withdraw {}", 1 + dice.below(10_000)),
        (Role::Banker, 5) => "g lottery 1".to_owned(),
        (Role::Banker, _) => format!("g pay <@{other}> {}", 1 + dice.below(3_000)),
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
    let role = ROLES[usize::try_from(number).unwrap() % ROLES.len()];
    let name = format!("{role:?}");
    let me = player(number);
    let mut dice = Dice(seed ^ (number << 32));
    while Instant::now() < until {
        // Slower than the limit of one command a second, or answers would be withheld.
        tokio::time::sleep(Duration::from_millis(1_100 + dice.below(900))).await;
        let _open = gate.read().await;
        let text = plan(role, number, crowd, &mut dice);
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
        ask(&world, &journal, &name, me, &text).await;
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
                 ON s.id = o.session_id WHERE s.state = 'OPEN' AND o.player_id = x.id), 0)",
        ),
        (
            "ledger transactions that do not balance",
            "SELECT count(*) FROM (SELECT 1 FROM ledger_postings GROUP BY transaction_id \
                 HAVING SUM(amount) <> 0) t",
        ),
        (
            "operations left pending",
            "SELECT count(*) FROM operations WHERE state = 'PENDING'",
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
                  WHERE i.definition_key = 'resource.netherite_scrap'), 0) \
              + COALESCE((SELECT SUM(quantity) FROM pending_asset_deliveries \
                  WHERE definition_key = 'resource.netherite_scrap' AND state = 'PENDING'), 0))::BIGINT",
    )
    .await;
    if total != markers {
        problems.push(format!("{total} marker items instead of {markers}"));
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
         UPDATE player_progression SET account_xp = 3000000, activity_xp_points = 200000; \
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
         INSERT INTO item_stacks (player_id, definition_key, definition_version, location, quantity) \
             SELECT id, '{MARKER}', 1, 'ITEM_BAG', {MARKERS_EACH} FROM players; \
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
    ask(
        world,
        journal,
        "race",
        racer(30),
        "g clan create RACE Racing Club",
    )
    .await;
    ask(world, journal, "race", racer(30), "g clan mode open").await;
    let mut lines: Vec<_> = (31..40)
        .map(|n| (racer(n), "g clan join RACE".to_owned()))
        .collect();
    lines.insert(4, (racer(30), "g clan disband confirm".to_owned()));
    together(world, journal, &lines).await;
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

#[tokio::test(flavor = "multi_thread")]
#[ignore = "heavy: a crowd of players for minutes; run it by name"]
async fn a_busy_server_stays_consistent() {
    let Some(world) = World::start("ecosystem").await else {
        return;
    };
    let world = Arc::new(world);
    let crowd = setting("GRAPHITE_SIM_PLAYERS", 90);
    let seconds = setting("GRAPHITE_SIM_SECONDS", 180);
    let seed = setting("GRAPHITE_SIM_SEED", 20_261_224);
    assert!(crowd < RACERS, "the crowd is numbered below the racers");
    let mut users: Vec<u64> = (0..crowd).map(player).collect();
    users.extend((0..40).map(|n| player(RACERS + n)));
    settle_in(&world, &users).await;
    let markers = i64::try_from(users.len()).unwrap() * MARKERS_EACH;
    let journal = Arc::new(Journal::default());
    let mut problems = Vec::new();
    check(&world, markers, &mut problems).await;
    assert!(
        problems.is_empty(),
        "the starting state is wrong: {problems:#?}"
    );

    let gate = Arc::new(tokio::sync::RwLock::new(()));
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
    directed_races(&world, &journal).await;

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

    for person in people {
        if let Err(error) = person.await {
            journal.problem(format!("a player crashed: {error}"));
        }
    }
    tokio::time::sleep(Duration::from_secs(3)).await;
    check(&world, markers, &mut problems).await;
    problems.extend(journal.problems.lock().unwrap().drain(..));
    for (kind, count) in journal.kinds.lock().unwrap().iter() {
        println!("{count:>6}  {kind}");
    }
    println!(
        "seed {seed}: {} answers, slowest {} ms",
        journal.answered.load(Ordering::Relaxed),
        journal.slowest_ms.load(Ordering::Relaxed)
    );
    assert!(
        problems.is_empty(),
        "{} problems: {problems:#?}",
        problems.len()
    );
}
