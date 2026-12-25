//! How much traffic the real bot carries, how quickly it answers and what it costs. Ignored by
//! default; run it by name with a release build (`--release`), or the numbers mean little.
//!
//! `GRAPHITE_LOAD_PLAN` is a list of `commands per second:seconds`, `GRAPHITE_LOAD_PLAYERS` the
//! number of accounts. Three ordinary chat messages accompany every command. Commands are sent on
//! a clock, whether or not earlier ones were answered, as real players do.

#![recursion_limit = "256"]

mod support;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::json;
use support::{CHANNEL, Outcome, World, player};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

/// Discord drops an interaction that is not answered in this time.
const DISCORD_LIMIT: Duration = Duration::from_secs(3);

fn setting(name: &str, default: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| default.to_owned())
}

const COMMANDS: [(&str, bool); 16] = [
    ("balance", true),
    ("profile", true),
    ("itembag", true),
    ("mine", false),
    ("fish", false),
    ("shop", false),
    ("quest", false),
    ("leaderboard", false),
    ("stats", true),
    ("market", false),
    ("mine", false),
    ("bank", false),
    ("equipment", true),
    ("events", false),
    ("mg trivia", false),
    ("pay", false),
];

async fn number(world: &World, sql: &'static str) -> i64 {
    sqlx::query_scalar(sql)
        .fetch_one(&world.pool)
        .await
        .unwrap()
}

fn epoch() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn percentile(sorted: &[Duration], hundredths: usize) -> u128 {
    if sorted.is_empty() {
        return 0;
    }
    sorted[(sorted.len() * hundredths / 100).min(sorted.len() - 1)].as_millis()
}

struct Sent {
    kind: String,
    at: Instant,
}

/// One stretch of steady traffic. Returns the share answered in Discord's time.
async fn stretch(world: &World, players: u64, rate: u64, seconds: u64, serial: &mut u64) -> f64 {
    world.take_answers();
    let start = Instant::now();
    println!("PHASE {} rate {rate} for {seconds} s", epoch());
    let mut sent = BTreeMap::new();
    let mut busiest = (0_i64, 0_i64, 0_i64);
    let mut ticker = tokio::time::interval(Duration::from_millis(20));
    // Falling behind means sending more at the next tick, never sending less.
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut done = 0;
    let mut probe = Instant::now();
    while start.elapsed() < Duration::from_secs(seconds) {
        ticker.tick().await;
        let due = u64::try_from(start.elapsed().as_millis()).unwrap() * rate / 1_000;
        while done < due {
            done += 1;
            *serial += 1;
            let n = *serial;
            let from = player(n % players);
            let (name, slash) = COMMANDS[usize::try_from(n * 7 / 3 % 16).unwrap()];
            let text = if name == "pay" {
                format!("g pay <@{}> 1", player((n + 1) % players))
            } else {
                format!("g {name}")
            };
            let at = Instant::now();
            // Several channels, so that no single channel's state decides the result.
            let channel = CHANNEL + n % 40;
            let id = if slash && n.is_multiple_of(2) {
                world.slash_in(channel, from, name, &json!([]))
            } else {
                world.type_in(channel, from, &text)
            };
            sent.insert(
                id,
                Sent {
                    kind: name.to_owned(),
                    at,
                },
            );
            for chat in 0..3 {
                world.type_in(
                    channel,
                    player((n * 31 + chat) % players),
                    "just talking about nothing in particular here",
                );
            }
        }
        if probe.elapsed() > Duration::from_secs(1) {
            probe = Instant::now();
            let now: (i64, i64, i64) = sqlx::query_as(
                "SELECT count(*) FILTER (WHERE state = 'active'), \
                        count(*) FILTER (WHERE wait_event_type = 'Lock'), \
                        count(*) FILTER (WHERE state LIKE 'idle in%') \
                   FROM pg_stat_activity WHERE datname = current_database() \
                    AND application_name <> 'graphite-test'",
            )
            .fetch_one(&world.pool)
            .await
            .unwrap();
            busiest = (
                busiest.0.max(now.0),
                busiest.1.max(now.1),
                busiest.2.max(now.2),
            );
        }
    }
    // Late answers still count as late rather than as missing.
    let mut answers = world.take_answers();
    let drain = Instant::now();
    while sent.keys().any(|id| !answers.contains_key(id))
        && drain.elapsed() < Duration::from_secs(20)
    {
        tokio::time::sleep(Duration::from_millis(100)).await;
        answers.extend(world.take_answers());
    }
    let mut all = Vec::new();
    let mut kinds: BTreeMap<&str, Vec<Duration>> = BTreeMap::new();
    let (mut failed, mut refused) = (0, 0);
    for (id, request) in &sent {
        if let Some((at, outcome)) = answers.get(id) {
            if *outcome == Outcome::Refused {
                refused += 1;
                continue;
            }
            let took = at.saturating_duration_since(request.at);
            all.push(took);
            kinds.entry(&request.kind).or_default().push(took);
            failed += u64::from(*outcome == Outcome::Failed);
        }
    }
    all.sort_unstable();
    let quick = all.iter().filter(|took| **took <= DISCORD_LIMIT).count();
    #[expect(clippy::cast_precision_loss, reason = "a share for people to read")]
    let share = quick as f64 / sent.len().max(1) as f64;
    println!(
        "LOAD {rate}/s: sent {}, answered {}, refused {refused}, in 3 s {:.2}%, internal errors {failed}, \
         p50 {} p95 {} p99 {} max {} ms; DB active {} lock-wait {} idle-in-tx {}; drained in {} ms",
        sent.len(),
        all.len(),
        share * 100.0,
        percentile(&all, 50),
        percentile(&all, 95),
        percentile(&all, 99),
        percentile(&all, 100),
        busiest.0,
        busiest.1,
        busiest.2,
        drain.elapsed().as_millis(),
    );
    for (kind, times) in &mut kinds {
        times.sort_unstable();
        println!(
            "  {kind:<12} {:>6} p50 {:>5} p95 {:>5} p99 {:>5}",
            times.len(),
            percentile(times, 50),
            percentile(times, 95),
            percentile(times, 99)
        );
    }
    share
}

async fn register(world: &World, players: u64) {
    world.go_lean();
    println!("BOT {} at {}", world.bot_id(), epoch());
    let began = Instant::now();
    // At a pace the bot keeps up with; whoever was refused asks again.
    let mut waiting: Vec<u64> = (0..players).collect();
    while !waiting.is_empty() {
        assert!(
            began.elapsed() < Duration::from_secs(600),
            "registrations stalled"
        );
        let mut asked = Vec::new();
        for few in waiting.chunks(10) {
            for number in few {
                let id = world.dm_quietly(player(*number), "g register accept 1");
                asked.push((id, *number));
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        tokio::time::sleep(Duration::from_secs(3)).await;
        let answers = world.take_answers();
        waiting = asked
            .into_iter()
            .filter(|(id, _)| answers.get(id).map(|a| a.1) != Some(Outcome::Answered))
            .map(|(_, number)| number)
            .collect();
    }
    println!("{players} accounts in {} ms", began.elapsed().as_millis());
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "heavy: measures the machine it runs on"]
async fn traffic_is_answered_in_time() {
    let connections = setting("GRAPHITE_DB_MAX_CONNECTIONS", "32")
        .parse()
        .unwrap();
    let Some(world) = World::start_with("load", connections).await else {
        return;
    };
    let players: u64 = setting("GRAPHITE_LOAD_PLAYERS", "2000").parse().unwrap();
    register(&world, players).await;
    sqlx::query("UPDATE player_balances SET wallet = 1000000")
        .execute(&world.pool)
        .await
        .unwrap();
    if let Ok(path) = std::env::var("GRAPHITE_LOAD_SQL") {
        let sql = std::fs::read_to_string(path).unwrap();
        let began = Instant::now();
        sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
            .execute(&world.pool)
            .await
            .unwrap();
        println!("history added in {} s", began.elapsed().as_secs());
    }
    let mut serial = 0;
    let mut worst = 1.0_f64;
    for step in setting("GRAPHITE_LOAD_PLAN", "50:20,100:20,200:20,400:20").split(',') {
        let (rate, seconds) = step.split_once(':').expect("rate:seconds");
        let share = stretch(
            &world,
            players,
            rate.parse().unwrap(),
            seconds.parse().unwrap(),
            &mut serial,
        )
        .await;
        worst = worst.min(share);
        assert!(world.bot_running(), "the bot died under load");
    }
    println!("worst share answered in time: {:.2}%", worst * 100.0);
    assert_eq!(
        number(
            &world,
            "SELECT count(*) FROM ledger_transactions t WHERE \
              (SELECT sum(amount) FROM ledger_postings p WHERE p.transaction_id = t.id) <> 0"
        )
        .await,
        0,
        "Money appeared or vanished under load"
    );
}

/// What stands between the bot and the database.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Road {
    Open,
    /// Nothing arrives, and nobody is told: a paused server or a dead switch.
    Frozen,
    /// Connections break and new ones are refused.
    Closed,
}

/// Carries bytes while the road is open. A connection from before the age changed stays dead without
/// a word, as after a failover or when a firewall forgot it.
async fn road(listener: TcpListener, target: String, state: watch::Receiver<(Road, u32)>) {
    while let Ok((mut near, _)) = listener.accept().await {
        let (target, mut state) = (target.clone(), state.clone());
        tokio::spawn(async move {
            let (now, born) = *state.borrow();
            if now == Road::Closed {
                return;
            }
            let Ok(mut far) = TcpStream::connect(target).await else {
                return;
            };
            let (mut up, mut down) = ([0; 16_384], [0; 16_384]);
            loop {
                let (road, age) = *state.borrow_and_update();
                if road == Road::Closed {
                    return;
                }
                if road == Road::Frozen || age != born {
                    if state.changed().await.is_err() {
                        return;
                    }
                    continue;
                }
                tokio::select! {
                    _ = state.changed() => {}
                    read = near.read(&mut up) => match read {
                        Ok(n) if n > 0 => if far.write_all(&up[..n]).await.is_err() { return },
                        _ => return,
                    },
                    read = far.read(&mut down) => match read {
                        Ok(n) if n > 0 => if near.write_all(&down[..n]).await.is_err() { return },
                        _ => return,
                    },
                }
            }
        });
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "heavy: takes the database away from the bot for minutes"]
async fn the_bot_recovers_when_the_database_does() {
    let Ok(url) = std::env::var("DATABASE_URL") else {
        return;
    };
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let near = listener.local_addr().unwrap().to_string();
    let far = url
        .split_once('@')
        .and_then(|(_, rest)| rest.split_once('/'))
        .expect("postgres://user:password@host:port/name")
        .0
        .to_owned();
    let (change, state) = watch::channel((Road::Open, 0));
    let change = Arc::new(change);
    tokio::spawn(road(listener, far.clone(), state));
    let world = World::start_through("load", 32, |url| url.replacen(&far, &near, 1))
        .await
        .unwrap();
    let players = 500;
    register(&world, players).await;
    let mut serial = 0;
    stretch(&world, players, 50, 10, &mut serial).await;
    let mut bad = Vec::new();
    for (what, road, age) in [
        ("the server is frozen for 40 s", Road::Frozen, 0),
        ("the server is gone for 40 s", Road::Closed, 0),
    ] {
        println!("FAULT {what}");
        change.send_replace((road, age));
        stretch(&world, players, 50, 40, &mut serial).await;
        change.send_replace((Road::Open, age));
        println!("FAULT over");
        // Whoever waited may still time out.
        tokio::time::sleep(Duration::from_secs(15)).await;
        let share = stretch(&world, players, 50, 20, &mut serial).await;
        assert!(world.bot_running(), "the bot died: {what}");
        if share < 0.99 {
            bad.push(format!("{what}: only {:.0}% answered after", share * 100.0));
        }
    }
    println!("FAULT every connection silently dies, twelve times, at work");
    let forgetful = tokio::spawn({
        let change = change.clone();
        async move {
            for age in 1..=12 {
                tokio::time::sleep(Duration::from_millis(2_900)).await;
                change.send_replace((Road::Open, age));
            }
        }
    });
    stretch(&world, players, 100, 40, &mut serial).await;
    forgetful.await.unwrap();
    println!("FAULT over");
    tokio::time::sleep(Duration::from_secs(75)).await;
    let share = stretch(&world, players, 100, 20, &mut serial).await;
    if share < 0.99 {
        bad.push(format!("only {:.0}% answered after", share * 100.0));
    }
    let clocks: f64 = sqlx::query_scalar(
        "SELECT EXTRACT(EPOCH FROM clock_timestamp() - heartbeat_at)::float8 FROM minigame_system",
    )
    .fetch_one(&world.pool)
    .await
    .unwrap();
    println!("the clock of the games ran {clocks:.1} s ago");
    if clocks > 5.0 {
        bad.push(format!("the clock of the games stopped {clocks:.0} s ago"));
    }
    assert!(bad.is_empty(), "{bad:#?}");
}

/// Whoever got no answer was not charged, and whoever was charged got an answer.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "heavy: needs a crowd at work when the bot is stopped"]
async fn a_polite_stop_finishes_the_commands_in_progress() {
    let Some(world) = World::start_with("load", 32).await else {
        return;
    };
    register(&world, 400).await;
    sqlx::query("UPDATE player_balances SET wallet = 1000000")
        .execute(&world.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE players SET created_at = now() - INTERVAL '60 days', rebirth_count = 1")
        .execute(&world.pool)
        .await
        .unwrap();
    world.take_answers();
    let sent: Vec<u64> = (0..300)
        .map(|n| {
            let text = format!("g pay <@{}> 7", player(n + 1));
            world.type_in(CHANNEL + n % 40, player(n), &text)
        })
        .collect();
    tokio::time::sleep(Duration::from_millis(150)).await;
    let began = Instant::now();
    let status = world.stop_politely().await.expect("the bot stops");
    println!(
        "stopped in {} ms with {status}",
        began.elapsed().as_millis()
    );
    assert!(status.success());
    let answers = world.take_answers();
    let paid = number(
        &world,
        "SELECT count(*) FROM operations WHERE kind = 'PAY' AND state = 'COMMITTED'",
    )
    .await;
    let answered = sent
        .iter()
        .filter(|id| answers.get(id).is_some_and(|a| a.1 == Outcome::Answered))
        .count();
    println!("{paid} payments, {answered} answers of {}", sent.len());
    assert!(paid > 0, "nothing was in progress");
    assert_eq!(usize::try_from(paid).unwrap(), answered);
}

/// Copies what the veterans really did, backwards over two years, until each has `$COPIES` operations.
const YEARS_OF_PLAY: &str = r"
BEGIN;
SET LOCAL session_replication_role = replica;
SET LOCAL statement_timeout = 0;
CREATE TEMP TABLE veteran ON COMMIT DROP AS
    SELECT id, discord_user_id, row_number() OVER (ORDER BY discord_user_id) AS n
      FROM players WHERE discord_user_id NOT IN (NEWCOMER);
CREATE TEMP TABLE sample ON COMMIT DROP AS
    SELECT id, row_number() OVER (ORDER BY id) - 1 AS n FROM operations
     WHERE state = 'COMMITTED' AND kind NOT IN ('ACCOUNT_REGISTER', 'BANK_INTEREST');
CREATE TEMP TABLE copy ON COMMIT DROP AS
    SELECT uuidv7(-(k * INTERVAL '63072000 s' / COPIES + INTERVAL '2 minutes')) AS id, s.id AS source,
           v.id AS player_id, v.discord_user_id,
           now() - (k * INTERVAL '63072000 s' / COPIES + INTERVAL '2 minutes') AS at
      FROM veteran v CROSS JOIN generate_series(1, COPIES) k
      JOIN sample s ON s.n = (k * 31 + v.n) % (SELECT count(*) FROM sample);
CREATE INDEX ON copy (source);
INSERT INTO operations SELECT r.* FROM copy c JOIN operations o ON o.id = c.source
    CROSS JOIN LATERAL jsonb_populate_record(o, jsonb_build_object('id', c.id,
        'external_request_key', 'old:' || c.id, 'player_id', c.player_id,
        'actor_discord_user_id', c.discord_user_id, 'created_at', c.at, 'committed_at', c.at)) r;
INSERT INTO progression_events SELECT r.* FROM copy c JOIN progression_events e ON e.operation_id = c.source
    CROSS JOIN LATERAL jsonb_populate_record(e, jsonb_build_object('id', gen_random_uuid(),
        'operation_id', c.id, 'player_id', c.player_id, 'created_at', c.at)) r;
INSERT INTO asset_events SELECT r.* FROM copy c JOIN asset_events e ON e.operation_id = c.source
    CROSS JOIN LATERAL jsonb_populate_record(e, jsonb_build_object('id', gen_random_uuid(),
        'operation_id', c.id, 'player_id', c.player_id, 'created_at', c.at)) r;
CREATE TEMP TABLE ledger ON COMMIT DROP AS
    SELECT uuidv7(c.at - now()) AS id, t.id AS source, c.id AS operation_id, c.player_id, c.at
      FROM copy c JOIN ledger_transactions t ON t.operation_id = c.source;
INSERT INTO ledger_transactions SELECT r.* FROM ledger l JOIN ledger_transactions t ON t.id = l.source
    CROSS JOIN LATERAL jsonb_populate_record(t, jsonb_build_object('id', l.id,
        'operation_id', l.operation_id, 'created_at', l.at)) r;
INSERT INTO ledger_postings (transaction_id, sequence, player_id, account_kind, amount)
    SELECT l.id, p.sequence, CASE WHEN p.player_id IS NOT NULL THEN l.player_id END, p.account_kind, p.amount
      FROM ledger l JOIN ledger_postings p ON p.transaction_id = l.source;
INSERT INTO item_instances SELECT r.* FROM veteran v CROSS JOIN generate_series(1, COPIES / 2) k
    CROSS JOIN LATERAL (SELECT * FROM item_instances WHERE catch_weight_grams IS NOT NULL LIMIT 1) i
    CROSS JOIN LATERAL jsonb_populate_record(i::item_instances, jsonb_build_object('id', gen_random_uuid(),
        'owner_player_id', v.id, 'location', 'DESTROYED', 'created_at', now() - k * INTERVAL '20 minutes')) r;
INSERT INTO notifications (player_id, category, kind, event_key, params)
    SELECT v.id, 'SYSTEM', 'ROLLBACK', 'old:' || k, '{}' FROM veteran v, generate_series(1, COPIES / 20) k;
INSERT INTO bank_lots (id, player_id, principal_remaining, deposited_at, created_by_operation_id)
    SELECT gen_random_uuid(), c.player_id, 1, c.at, c.id FROM copy c JOIN operations o ON o.id = c.source
     WHERE o.kind = 'BANK_DEPOSIT';
UPDATE player_balances b SET bank = (SELECT COALESCE(sum(principal_remaining), 0) FROM bank_lots l
     WHERE l.player_id = b.player_id);
COMMIT;
ANALYZE;
";

/// Slow enough for the limit on commands per person.
const PACE: Duration = Duration::from_millis(1_500);

/// What a player who has been here for years waits for, next to a newcomer.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "heavy: writes years of play for a dozen accounts"]
async fn an_old_account_is_as_quick_as_a_new_one() {
    let Some(world) = World::start_with("veteran", 32).await else {
        return;
    };
    let (veteran, newcomer) = (player(1), player(99));
    let clan: Vec<u64> = (1..=12).map(player).collect();
    for user in clan.iter().chain([&newcomer]) {
        world.dm(*user, "g register accept 1").await;
    }
    for sql in [
        "UPDATE player_balances SET wallet = 100000000",
        "UPDATE player_progression SET account_xp = 160000, activity_xp_points = 10000000",
        "UPDATE players SET created_at = now() - INTERVAL '2 years'",
    ] {
        sqlx::query(sql).execute(&world.pool).await.unwrap();
    }
    // A new Wallet is too small for the price of a clan.
    world.say(veteran, "g settings auto_pull on").await;
    println!(
        "{}",
        world.say(veteran, "g clan create OLD Old hands").await
    );
    println!("{}", world.say(veteran, "g clan mode open").await);
    for user in &clan[1..] {
        println!("{}", world.say(*user, "g clan join OLD").await);
    }
    let partner = clan[1];
    for user in [veteran, partner, newcomer] {
        for round in 0..3 {
            for text in [
                "g mine",
                "g fish",
                "g sell catch",
                "g bank deposit 100",
                "g bank withdraw 500",
                "g buy item:coal quantity:1",
                "g mg wordle",
                "g mg math",
                "g mg trivia",
            ] {
                world.say(user, text).await;
                tokio::time::sleep(PACE).await;
            }
            world
                .say(user, &format!("g pay <@{}> {}", clan[5], 10 + round))
                .await;
            tokio::time::sleep(PACE).await;
        }
    }
    let copies = setting("GRAPHITE_LOAD_OLD_OPERATIONS", "60000");
    let sql = YEARS_OF_PLAY
        .replace("COPIES", &copies)
        .replace("NEWCOMER", &newcomer.to_string());
    let began = Instant::now();
    sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
        .execute(&world.pool)
        .await
        .unwrap();
    println!("history added in {} s", began.elapsed().as_secs());
    let mut slow = Vec::new();
    for text in [
        "g profile",
        "g stats",
        "g level",
        "g activity",
        "g achievements",
        "g title",
        "g notifications",
        "g balance",
        "g bank",
        "g bank deposit 100",
        "g bank withdraw 500",
        "g transactions",
        "g itembag",
        "g catchbag",
        "g aquarium",
        "g pokedex",
        "g locker",
        "g equipment",
        "g storage",
        "g trash",
        "g lottery",
        "g settings",
        "g fish",
        "g mine",
        "g bait",
        "g quest",
        "g quest coop",
        "g quest world",
        "g leaderboard",
        "g leaderboard money",
        "g leaderboard activity",
        "g market",
        "g market history",
        "g trade",
        "g autominer",
        "g autofisher",
        "g clan",
        "g mg wordle",
        "g mg math",
        "g mg trivia",
        "g mg daily hangman",
        "g mg guessr",
        "g events",
        "g case",
        "g forge",
        "g smelt",
        "g upgrade",
        "g rebirth",
        "g shop",
        "g npc",
        "g sell catch",
        "g pay <@100000000000000006> 11",
    ] {
        let mut took = Vec::new();
        for user in [veteran, newcomer] {
            let at = Instant::now();
            let answer = world.say(user, text).await;
            took.push(at.elapsed());
            if user == veteran {
                println!("{text}: {}", answer.lines().next().unwrap_or_default());
            }
        }
        println!(
            "OLD {:>6} ms, new {:>6} ms  {text}",
            took[0].as_millis(),
            took[1].as_millis()
        );
        tokio::time::sleep(PACE).await;
        if took[0] > Duration::from_millis(500) && took[0] > took[1] * 3 {
            slow.push(format!("{text}: {} ms", took[0].as_millis()));
        }
    }
    // The background work of a minute.
    tokio::time::sleep(Duration::from_secs(60)).await;
    assert!(world.bot_running());
    assert!(slow.is_empty(), "slow for old accounts: {slow:#?}");
}
