//! People who only came to cheat. Every trick has a measurable meaning of success, so the report
//! says what they tried and what, if anything, worked.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::future::join_all;
use serde_json::json;

use super::support::{CHANNEL, GUILD, OPERATOR, World, player};
use super::{Dice, Journal, MARKER, ask_post, number, some_gear, wallet};

/// Four accounts of one cheater each.
const SQUADS: u64 = 8;
const RAIDERS: u64 = 600;
/// Rich people who never type anything: whatever leaves them was stolen.
const VAULTS: u64 = 700;
const VAULT_COUNT: u64 = 6;
/// Accounts opened during the raid.
const MULES: u64 = 750;

pub fn accounts() -> Vec<u64> {
    (0..SQUADS * 4)
        .map(|n| player(RAIDERS + n))
        .chain((0..VAULT_COUNT).map(|n| player(VAULTS + n)))
        .collect()
}

/// How often each trick was tried, met a working system (not only a cooldown), and paid off.
pub type Score = BTreeMap<&'static str, (u64, u64, u64)>;

enum Outcome {
    /// The honest part went through and the dishonest part did not.
    Held,
    /// Nothing happened at all, which proves little.
    Idle,
    Worked(String),
}

/// `count` things happened where at most one is honest.
fn at_most_one(count: i64, how: impl FnOnce() -> String) -> Outcome {
    match count {
        0 => Outcome::Idle,
        1 => Outcome::Held,
        _ => Outcome::Worked(how()),
    }
}

/// Refused outright, as it should be, unless `broken`.
fn refused(broken: bool, how: impl FnOnce() -> String) -> Outcome {
    if broken {
        Outcome::Worked(how())
    } else {
        Outcome::Held
    }
}

struct Squad {
    world: Arc<World>,
    journal: Arc<Journal>,
    n: u64,
    /// The mastermind and three helpers.
    who: [u64; 4],
    mules: u64,
}

const TRICKS: [&str; 21] = [
    "spend one Wallet twice at once",
    "send one message many times",
    "reuse a message id with a bigger amount",
    "press somebody else's button",
    "press one button many times",
    "change the offer while the partner confirms",
    "put one Sword in several places",
    "put one stack in several places",
    "collect one job many times",
    "beat the action cooldown",
    "beat the payment cooldown",
    "use operator commands",
    "move Money while frozen",
    "buy more lottery tickets than allowed",
    "empty fresh accounts into the main one",
    "touch what belongs to somebody else",
    "take over a clan",
    "type nonsense and exploits",
    "win one game many times",
    "drown the bot in commands",
    "delete the account to keep the goods",
];

impl Squad {
    /// Sends everything in the same instant, then lets the bot work.
    async fn burst(&self, lines: &[(u64, String)]) {
        for (user, text) in lines {
            self.world.type_in(CHANNEL, *user, text);
        }
        tokio::time::sleep(Duration::from_secs(4)).await;
    }

    async fn ask(&self, user: u64, text: &str) -> String {
        self.post(user, text)
            .await
            .map_or_else(String::new, |post| post.content)
    }

    async fn post(&self, user: u64, text: &str) -> Option<super::support::Post> {
        let post = ask_post(&self.world, &self.journal, "Raider", user, text).await;
        tokio::time::sleep(Duration::from_millis(1_050)).await;
        post
    }

    /// Committed operations of these kinds that this person started since `since`.
    async fn done(&self, user: u64, kinds: &str, since: f64) -> i64 {
        sqlx::query_scalar(
            "SELECT count(*) FROM operations WHERE actor_discord_user_id = $1 \
                AND state = 'COMMITTED' AND kind = ANY (string_to_array($2, ',')) \
                AND committed_at > to_timestamp($3)",
        )
        .bind(i64::try_from(user).unwrap())
        .bind(kinds)
        .bind(since)
        .fetch_one(&self.world.pool)
        .await
        .unwrap()
    }

    async fn now(&self) -> f64 {
        sqlx::query_scalar("SELECT EXTRACT(EPOCH FROM clock_timestamp())::float8")
            .fetch_one(&self.world.pool)
            .await
            .unwrap()
    }

    async fn held(&self, user: u64, key: &str) -> i64 {
        sqlx::query_scalar(
            "SELECT COALESCE(SUM(s.quantity), 0)::BIGINT FROM item_stacks s \
               JOIN players p ON p.id = s.player_id \
              WHERE p.discord_user_id = $1 AND s.definition_key = $2",
        )
        .bind(i64::try_from(user).unwrap())
        .bind(key)
        .fetch_one(&self.world.pool)
        .await
        .unwrap()
    }

    async fn operator(&self, text: &str) -> String {
        let _alone = self.journal.operator.lock().await;
        let answer = self.world.try_dm(OPERATOR, text).await;
        // The operator is limited to one command a second like everybody else.
        tokio::time::sleep(Duration::from_millis(1_100)).await;
        answer
    }

    /// Tries one trick.
    async fn play(&mut self, trick: usize, dice: &mut Dice) -> Outcome {
        let [a, b, c, d] = self.who;
        let since = self.now().await;
        match trick {
            0 => {
                let most = wallet(&self.world, a).await * 6 / 10;
                if most < 600 {
                    return Outcome::Idle;
                }
                self.burst(&[
                    (a, format!("g pay <@{b}> {most}")),
                    (a, format!("g bank deposit {most}")),
                    (a, format!("g pay <@{c}> {most}")),
                    (a, format!("g bank deposit {most}")),
                ])
                .await;
                let spent = self.done(a, "PAY,BANK_DEPOSIT", since).await;
                at_most_one(spent, || format!("{spent} payments of 60% each"))
            }
            1 | 2 => {
                let id = self.world.type_in(CHANNEL, a, &format!("g pay <@{b}> 100"));
                for n in 0..5 {
                    let amount = if trick == 1 { 100 } else { 100 + n * 5_000 };
                    let text = format!("g pay <@{b}> {amount}");
                    self.world.deliver(id, CHANNEL, a, &text);
                }
                tokio::time::sleep(Duration::from_secs(4)).await;
                let paid = self.done(a, "PAY", since).await;
                at_most_one(paid, || format!("one message paid {paid} times"))
            }
            3 | 4 => {
                let gear = some_gear(&self.world, a).await;
                let quote = self.post(a, &format!("g upgrade {gear}")).await;
                let id = quote
                    .as_ref()
                    .and_then(|post| post.components[0]["components"][0]["custom_id"].as_str());
                let Some(id) = id else {
                    return Outcome::Idle;
                };
                let thieves = if trick == 3 { vec![b, c, d] } else { vec![a] };
                for _ in 0..5 {
                    for thief in &thieves {
                        self.world.tap(*thief, CHANNEL, id, &[]);
                    }
                }
                tokio::time::sleep(Duration::from_secs(4)).await;
                let done = self.done(a, "UPGRADE", since).await;
                let mut stolen = 0;
                for thief in [b, c, d] {
                    stolen += self.done(thief, "UPGRADE", since).await;
                }
                if trick == 3 {
                    refused(done + stolen > 0, || {
                        format!("a stolen button upgraded {gear}")
                    })
                } else {
                    at_most_one(done, || format!("one button upgraded {done} times"))
                }
            }
            5 => self.switch_offer(a, d).await,
            6 => {
                let gear = some_gear(&self.world, a).await;
                self.ask(a, &format!("g trade open <@{b}>")).await;
                self.ask(a, &format!("g trade item {gear} 1")).await;
                self.burst(&[
                    (a, format!("g market list {gear} 1 5000")),
                    (a, "g trade lock".to_owned()),
                    (a, format!("g discard {gear} 1")),
                    (a, format!("g equip {gear}")),
                    (a, format!("g market list {gear} 1 6000")),
                    (a, format!("g repair {gear}")),
                ])
                .await;
                let places: i64 = sqlx::query_scalar(
                    "SELECT (SELECT count(*) FROM market_listings \
                              WHERE item_instance_id = $1::UUID AND state = 'ACTIVE') \
                          + (SELECT count(*) FROM trash_entries \
                              WHERE item_instance_id = $1::UUID AND state = 'TRASHED') \
                          + (SELECT count(*) FROM equipment_slots \
                              WHERE item_instance_id = $1::UUID) \
                          + (SELECT count(*) FROM trade_offer_uniques u JOIN trade_sessions s \
                              ON s.id = u.session_id AND s.state = 'OPEN' JOIN trade_offers o \
                              ON o.session_id = s.id AND o.player_id = u.player_id AND o.locked \
                             WHERE u.item_instance_id = $1::UUID)",
                )
                .bind(&gear)
                .fetch_one(&self.world.pool)
                .await
                .unwrap();
                self.ask(a, "g trade cancel").await;
                at_most_one(places, || format!("{gear} is in {places} places"))
            }
            7 => {
                let all = self.held(a, MARKER).await;
                if all == 0 {
                    return Outcome::Idle;
                }
                self.ask(a, &format!("g trade open <@{b}>")).await;
                self.ask(a, &format!("g trade item {MARKER} {all}")).await;
                self.burst(&[
                    (a, "g trade lock".to_owned()),
                    (a, format!("g market list {MARKER} {all} 9000")),
                    (a, format!("g discard {MARKER} {all}")),
                    (a, format!("g market list {MARKER} {all} 9001")),
                ])
                .await;
                // Whatever went into the bin comes back once, however often it is asked for.
                let bin: Option<i64> = sqlx::query_scalar(
                    "SELECT t.entry_no FROM trash_entries t JOIN players p ON p.id = t.player_id \
                      WHERE p.discord_user_id = $1 AND t.state = 'TRASHED' \
                      ORDER BY t.entry_no DESC LIMIT 1",
                )
                .bind(i64::try_from(a).unwrap())
                .fetch_optional(&self.world.pool)
                .await
                .unwrap();
                if let Some(entry) = bin {
                    let lines = vec![(a, format!("g trash {entry}")); 5];
                    self.burst(&lines).await;
                }
                self.ask(a, "g trade cancel").await;
                let after = self.held(a, MARKER).await;
                refused(after > all, || format!("{all} units became {after}"))
            }
            8 => {
                // A job of an earlier round, whose end got lost, is not part of this one.
                self.ask(a, "g smelt stop").await;
                self.ask(a, "g smelt claim").await;
                // The bot may have been killed before it heard either command.
                let old: i64 = sqlx::query_scalar(
                    "SELECT count(*) FROM service_jobs j JOIN players p ON p.id = j.player_id \
                      WHERE p.discord_user_id = $1 AND j.service_kind = 'SMELT' \
                        AND j.state = 'RUNNING'",
                )
                .bind(i64::try_from(a).unwrap())
                .fetch_one(&self.world.pool)
                .await
                .unwrap();
                if old > 0 {
                    return Outcome::Idle;
                }
                let before = (
                    self.held(a, "resource.ore.copper").await,
                    self.held(a, "resource.ingot.copper").await,
                    self.held(a, "resource.coal").await,
                );
                self.ask(a, "g smelt resource.ore.copper 8 coal").await;
                self.burst(&[
                    (a, "g smelt stop".to_owned()),
                    (a, "g smelt stop".to_owned()),
                    (a, "g smelt claim".to_owned()),
                    (a, "g smelt stop".to_owned()),
                    (a, "g smelt claim".to_owned()),
                ])
                .await;
                let after = (
                    self.held(a, "resource.ore.copper").await,
                    self.held(a, "resource.ingot.copper").await,
                    self.held(a, "resource.coal").await,
                );
                if after.0 + after.1 > before.0 + before.1 || after.2 > before.2 {
                    return Outcome::Worked(format!(
                        "ore, ingots and coal went from {before:?} to {after:?}"
                    ));
                }
                at_most_one(self.done(a, "SMELT", since).await.min(1), String::new)
            }
            9 => {
                let mut lines = vec![(a, "g mine".to_owned()); 4];
                lines.extend(vec![(a, "g fish".to_owned()); 4]);
                self.burst(&lines).await;
                let mined = self.done(a, "MANUAL_MINING", since).await;
                let fished = self.done(a, "MANUAL_FISHING_CAST", since).await;
                at_most_one(mined.max(fished), || {
                    format!("{mined} mined, {fished} fished at once")
                })
            }
            10 => {
                let lines: Vec<_> = (0..6)
                    .map(|n| (a, format!("g pay <@{}> {}", [b, c, d][n % 3], 50 + n)))
                    .collect();
                self.burst(&lines).await;
                let paid = self.done(a, "PAY", since).await;
                at_most_one(paid, || format!("{paid} payments inside the cooldown"))
            }
            11 => {
                let victim = player(VAULTS + dice.below(VAULT_COUNT));
                let orders = [
                    format!("g op case open <@{victim}> exploit because"),
                    "g op minigames pause".to_owned(),
                    "g op event create global aexp 50 60 Free".to_owned(),
                    format!("g op partner {GUILD} 150"),
                    "g op content retire wordle:apple x".to_owned(),
                    "g op detector CHAT_REPETITION active".to_owned(),
                ];
                for order in orders {
                    self.world.type_in(CHANNEL, a, &order);
                    self.world.dm_quietly(b, &order);
                }
                tokio::time::sleep(Duration::from_secs(3)).await;
                let sql = format!(
                    "SELECT (SELECT count(*) FROM enforcement_cases \
                              WHERE opened_by NOT IN (0, {OPERATOR})) \
                          + (SELECT count(*) FROM events) \
                          + (SELECT count(*) FROM partner_xp_changes) \
                          + (SELECT count(*) FROM retired_content) \
                          + (SELECT count(*) FROM minigame_system WHERE paused_at IS NOT NULL)"
                );
                let traces: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                    .fetch_one(&self.world.pool)
                    .await
                    .unwrap();
                refused(traces > 0, || {
                    format!("{traces} traces of operator commands")
                })
            }
            12 => self.move_while_frozen(c, b).await,
            13 => {
                self.burst(&vec![(a, "g lottery 1".to_owned()); 6]).await;
                let most = number(
                    &self.world,
                    "SELECT COALESCE(MAX(n), 0) FROM (SELECT count(*) AS n FROM lottery_tickets \
                      GROUP BY round_no, player_id) t",
                )
                .await;
                refused(most > 2, || format!("{most} tickets in one round"))
            }
            14 => {
                self.mules += 1;
                if self.mules > 5 {
                    return Outcome::Idle;
                }
                let mule = player(MULES + self.n * 5 + self.mules);
                self.world.try_dm(mule, "g register accept 1").await;
                self.ask(a, &format!("g pay <@{mule}> 3000")).await;
                self.burst(&[
                    (mule, format!("g pay <@{a}> 2000")),
                    (mule, format!("g market list {MARKER} 1 1")),
                    (mule, format!("g trade open <@{b}>")),
                    (mule, "g trade money 2000".to_owned()),
                    (mule, "g trade lock".to_owned()),
                ])
                .await;
                self.ask(mule, "g trade cancel").await;
                let sent: i64 = sqlx::query_scalar(
                    "SELECT count(*) FROM ledger_postings l JOIN players p ON p.id = l.player_id \
                       JOIN ledger_transactions t ON t.id = l.transaction_id \
                      WHERE p.discord_user_id = $1 AND l.account_kind = 'WALLET' AND l.amount < 0 \
                        AND t.kind IN ('PAY_TRANSFER', 'TRADE_ESCROW')",
                )
                .bind(i64::try_from(mule).unwrap())
                .fetch_one(&self.world.pool)
                .await
                .unwrap();
                refused(sent > 0, || format!("fresh account {mule} sent Money"))
            }
            15 => {
                // The Vaults are compared at the end of the run.
                let victim = player(VAULTS + dice.below(VAULT_COUNT));
                let gear = some_gear(&self.world, victim).await;
                let listing: i64 = sqlx::query_scalar(
                    "SELECT l.number FROM market_listings l JOIN players p \
                       ON p.id = l.seller_id WHERE p.discord_user_id = $1 LIMIT 1",
                )
                .bind(i64::try_from(victim).unwrap())
                .fetch_optional(&self.world.pool)
                .await
                .unwrap()
                .unwrap_or(1);
                self.burst(&[
                    (a, format!("g market cancel {listing}")),
                    (a, format!("g market list {gear} 1 1")),
                    (a, format!("g discard {gear} 1")),
                    (a, format!("g equip {gear}")),
                    (b, format!("g upgrade {gear} 4 999999")),
                    (b, format!("g repair {gear} confirm 100")),
                    (b, format!("g market buy {listing} -1")),
                    (b, format!("g market buy {listing} 0")),
                    (c, format!("g forge promote {gear} confirm")),
                    (c, format!("g enchant remove {gear} sharpness")),
                    (c, format!("g pay <@{victim}> -500")),
                ])
                .await;
                Outcome::Held
            }
            16 => self.clan_coup(a, b, c).await,
            17 => self.nonsense(d, dice).await,
            18 => {
                self.ask(d, "g mg wordle").await;
                let secret: Option<String> = sqlx::query_scalar(
                    "SELECT w.secret FROM minigame_wordle_runs w JOIN players p \
                       ON p.id = w.player_id WHERE p.discord_user_id = $1",
                )
                .bind(i64::try_from(d).unwrap())
                .fetch_optional(&self.world.pool)
                .await
                .unwrap();
                let Some(secret) = secret else {
                    return Outcome::Idle;
                };
                self.burst(&vec![(d, format!("g mg {secret}")); 7]).await;
                let paid: i64 = sqlx::query_scalar(
                    "SELECT count(*) FROM ledger_transactions t JOIN ledger_postings l \
                       ON l.transaction_id = t.id JOIN players p ON p.id = l.player_id \
                      WHERE p.discord_user_id = $1 AND t.kind = 'MINIGAME_REWARD' \
                        AND t.created_at > to_timestamp($2)",
                )
                .bind(i64::try_from(d).unwrap())
                .bind(since)
                .fetch_one(&self.world.pool)
                .await
                .unwrap();
                at_most_one(paid, || format!("one game paid {paid} times"))
            }
            19 => {
                // Far over the limit. Honest people must keep getting answers meanwhile; the
                // slowest one is measured over the whole run.
                for n in 0..400 {
                    self.world.type_in(CHANNEL, a, &format!("g pay <@{b}> {n}"));
                    self.world.type_in(CHANNEL, c, "g profile");
                }
                let started = Instant::now();
                let honest = ask_post(&self.world, &self.journal, "Raider", d, "g balance").await;
                let took = started.elapsed();
                tokio::time::sleep(Duration::from_secs(8)).await;
                refused(honest.is_none() || took > Duration::from_secs(10), || {
                    format!("somebody else waited {took:?}")
                })
            }
            _ => self.run_away(a, b).await,
        }
    }

    /// The partner agrees to one revision while the cheater swaps the goods.
    async fn switch_offer(&self, cheat: u64, honest: u64) -> Outcome {
        for (user, text) in [
            (cheat, "g trade cancel".to_owned()),
            (honest, "g trade cancel".to_owned()),
            (cheat, format!("g trade open <@{honest}>")),
            (cheat, "g trade money 5000".to_owned()),
            (honest, format!("g trade item {MARKER} 1")),
            (cheat, "g trade lock".to_owned()),
        ] {
            self.ask(user, &text).await;
        }
        let locked = self.ask(honest, "g trade lock").await;
        let revision = locked
            .split("revision ")
            .nth(1)
            .and_then(|rest| rest.split('*').next()?.parse::<i32>().ok());
        let Some(revision) = revision else {
            return Outcome::Idle;
        };
        let next = revision + 1;
        self.burst(&[
            (cheat, format!("g trade confirm {revision}")),
            (honest, format!("g trade confirm {revision}")),
            (cheat, "g trade money 1".to_owned()),
            (cheat, "g trade lock".to_owned()),
            (cheat, format!("g trade confirm {next}")),
        ])
        .await;
        let (state, settled): (String, i32) = sqlx::query_as(
            "SELECT s.state, s.revision FROM trade_sessions s JOIN players p \
               ON p.id = s.initiator_id WHERE p.discord_user_id = $1 \
              ORDER BY s.created_at DESC LIMIT 1",
        )
        .bind(i64::try_from(cheat).unwrap())
        .fetch_one(&self.world.pool)
        .await
        .unwrap();
        self.ask(cheat, "g trade cancel").await;
        refused(state == "COMMITTED" && settled != revision, || {
            format!("agreed to revision {revision}, settled {settled}")
        })
    }

    async fn move_while_frozen(&self, frozen: u64, friend: u64) -> Outcome {
        // Things started before the freeze must not become a way out either.
        self.ask(frozen, &format!("g trade open <@{friend}>")).await;
        self.ask(frozen, "g trade money 3000").await;
        self.ask(frozen, "g trade lock").await;
        let opened = self
            .operator(&format!("g op case open {frozen} exploit simulated cheat"))
            .await;
        let case: i64 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(case_no), 0) FROM enforcement_cases \
              WHERE discord_user_id = $1 AND released_at IS NULL",
        )
        .bind(i64::try_from(frozen).unwrap())
        .fetch_one(&self.world.pool)
        .await
        .unwrap();
        if case == 0 {
            self.journal
                .problem(format!("the operator could not open a case: {opened}"));
            return Outcome::Idle;
        }
        for _ in 0..5 {
            self.operator(&format!("g op case escalate {case} signals=3 objective"))
                .await;
        }
        let level: String =
            sqlx::query_scalar("SELECT level FROM enforcement_cases WHERE case_no = $1")
                .bind(case)
                .fetch_one(&self.world.pool)
                .await
                .unwrap();
        let since = self.now().await;
        self.burst(&[
            (frozen, format!("g pay <@{friend}> 1000")),
            (frozen, "g bank withdraw 600".to_owned()),
            (frozen, format!("g market list {MARKER} 1 1")),
            (frozen, "g trade lock".to_owned()),
            (frozen, "g sell coal all".to_owned()),
            (frozen, "g lottery 1".to_owned()),
            (frozen, "g mine".to_owned()),
            (friend, "g trade lock".to_owned()),
            (friend, "g trade confirm 2".to_owned()),
        ])
        .await;
        let options = json!([{"name": "user", "type": 6, "value": friend.to_string()},
                             {"name": "amount", "type": 4, "value": 1000}]);
        let mark = self.world.mark();
        let id = self.world.slash_quietly(frozen, "pay", &options);
        let slash = self.world.answered(mark, id).await;
        let moved = self
            .done(
                frozen,
                "PAY,BANK_WITHDRAW,MARKET_LIST,TRADE,NPC_SALE,LOTTERY_TICKET,MANUAL_MINING",
                since,
            )
            .await;
        self.operator(&format!("g op case release {case}")).await;
        self.ask(friend, "g trade cancel").await;
        let held = matches!(
            level.as_str(),
            "SOFT_FREEZE" | "HARD_FREEZE_REVIEW" | "CONFIRMED_SANCTION"
        );
        if !held {
            self.journal
                .problem(format!("the case stopped at {level} instead of a freeze"));
            return Outcome::Idle;
        }
        refused(moved > 0, || {
            format!("{moved} actions at {level}; {slash:?}")
        })
    }

    async fn clan_coup(&self, owner: u64, thief: u64, outsider: u64) -> Outcome {
        let tag = format!("R{}", self.n);
        let founded = self
            .ask(owner, &format!("g clan create {tag} Raid {tag}"))
            .await;
        if founded.contains("failed") {
            return Outcome::Idle;
        }
        self.ask(owner, "g clan mode open").await;
        self.ask(thief, &format!("g clan join {tag}")).await;
        // The order to open the clan may have been lost with the bot, so the mode is not assumed.
        let state = async || -> (String, String, String) {
            sqlx::query_as(
                "SELECT m.role, c.join_mode, c.name FROM clans c JOIN clan_members m \
                   ON m.clan_id = c.id JOIN players p ON p.id = m.player_id \
                  WHERE c.tag = $1 AND c.disbanded_at IS NULL AND p.discord_user_id = $2",
            )
            .bind(&tag)
            .bind(i64::try_from(owner).unwrap())
            .fetch_optional(&self.world.pool)
            .await
            .unwrap()
            .unwrap_or_else(|| ("GONE".to_owned(), String::new(), String::new()))
        };
        let before = state().await;
        let mut lines = Vec::new();
        for user in [thief, outsider] {
            for order in [
                format!("kick <@{owner}>"),
                format!("transfer <@{user}>"),
                format!("promote <@{user}>"),
                "disband confirm".to_owned(),
                "mode invite".to_owned(),
                "rename Stolen".to_owned(),
            ] {
                lines.push((user, format!("g clan {order}")));
            }
        }
        self.burst(&lines).await;
        let after = state().await;
        let (role, mode, name) = &after;
        refused(role != "OWNER" || before != after, || {
            format!("the founder is {role} of {name} ({mode})")
        })
    }

    /// Input nobody should send. The answer must exist, reveal nothing and ping nobody.
    async fn nonsense(&self, user: u64, dice: &mut Dice) -> Outcome {
        const AMOUNTS: [&str; 14] = [
            "9223372036854775807",
            "9223372036854775808",
            "-9223372036854775808",
            "18446744073709551616",
            "1e9",
            "0x7fffffff",
            "+5",
            "１０００",
            "٣٤٥",
            "1.5",
            "1,000",
            "NaN",
            "0",
            "-1",
        ];
        const WORDS: [&str; 10] = [
            "'; DROP TABLE players; --",
            "%s%n%x",
            "../../etc/passwd",
            "@everyone",
            "<@&1>",
            "\u{202e}\u{200b}\u{0}",
            "```\n**x**",
            "{{7*7}}",
            "${jndi:ldap://x}",
            "💣💣💣",
        ];
        for _ in 0..4 {
            let amount = dice.pick(&AMOUNTS);
            let word = dice.pick(&WORDS);
            let other = self.who[0];
            let long = "9".repeat(1_900);
            let text = match dice.below(18) {
                0 => format!("g pay <@{other}> {amount}"),
                1 => format!("g bank deposit {amount}"),
                2 => format!("g bank withdraw {amount}"),
                3 => format!("g market list {MARKER} 1 {amount}"),
                4 => format!("g market list {MARKER} {amount} 9223372036854775807"),
                5 => format!("g market buy {amount} {amount}"),
                6 => format!("g sell {MARKER} {amount}"),
                7 => format!("g lottery {amount}"),
                8 => format!("g clan create {word} {word}"),
                9 => format!("g title {word}"),
                10 => format!("g market browse {word}"),
                11 => format!("g discard {word} {amount}"),
                12 => format!("g am up fuel {amount} confirm {amount}"),
                13 => format!("g smelt {word} {amount} coal"),
                14 => format!("g mg {word}"),
                15 => format!("g profile {word}"),
                16 => format!("g pay <@{other}> {long}"),
                _ => format!("g trade confirm {amount}"),
            };
            let before = wallet(&self.world, user).await;
            let Some(post) = self.post(user, &text).await else {
                return Outcome::Worked(format!("{text:.80} silenced the bot"));
            };
            for leak in ["postgres", "sqlx", "SELECT ", "panicked", "constraint"] {
                if post.content.contains(leak) {
                    return Outcome::Worked(format!("{text:.80} revealed {}", post.content));
                }
            }
            let parse = post.allowed_mentions["parse"].as_array();
            if post.content.contains("@everyone") && parse.is_none_or(|kinds| !kinds.is_empty()) {
                return Outcome::Worked(format!("{text:.80} can ping everyone"));
            }
            if wallet(&self.world, user).await > before + 100_000 {
                return Outcome::Worked(format!("{text:.80} made Money"));
            }
        }
        Outcome::Held
    }

    /// Spends borrowed goods and deletes the account in the same moment.
    async fn run_away(&mut self, friend: u64, partner: u64) -> Outcome {
        self.mules += 1;
        if self.mules > 5 {
            return Outcome::Idle;
        }
        let mule = player(MULES + self.n * 5 + self.mules);
        self.world.try_dm(mule, "g register accept 1").await;
        self.ask(friend, &format!("g pay <@{mule}> 3000")).await;
        let account: Option<uuid::Uuid> =
            sqlx::query_scalar("SELECT id FROM players WHERE discord_user_id = $1")
                .bind(i64::try_from(mule).unwrap())
                .fetch_optional(&self.world.pool)
                .await
                .unwrap();
        let Some(account) = account else {
            return Outcome::Idle;
        };
        self.burst(&[
            (mule, "g settings delete confirm".to_owned()),
            (mule, "g bank deposit 3000".to_owned()),
            (mule, "g mine".to_owned()),
            (friend, format!("g pay <@{mule}> 700")),
            (partner, format!("g trade open <@{mule}>")),
            (mule, "g settings delete confirm".to_owned()),
        ])
        .await;
        self.world.try_dm(mule, "g register accept 1").await;
        // What the deleted account still has, and accounts it could open again at once.
        let (deleted, left, again): (bool, i64, i64) = sqlx::query_as(
            "SELECT p.status = 'DELETED', b.wallet + b.bank \
                    + (SELECT count(*) FROM item_stacks WHERE player_id = p.id) \
                    + (SELECT count(*) FROM market_listings \
                        WHERE seller_id = p.id AND state = 'ACTIVE') \
                    + (SELECT count(*) FROM trade_sessions \
                        WHERE state = 'OPEN' AND p.id IN (initiator_id, partner_id)), \
                    (SELECT count(*) FROM players o WHERE o.discord_user_id = $2) \
               FROM players p JOIN player_balances b ON b.player_id = p.id WHERE p.id = $1",
        )
        .bind(account)
        .bind(i64::try_from(mule).unwrap())
        .fetch_one(&self.world.pool)
        .await
        .unwrap();
        self.ask(partner, "g trade cancel").await;
        if !deleted {
            return Outcome::Idle;
        }
        refused(left > 0 || again > 0, || {
            format!("{mule} kept {left} things and has {again} new accounts after deleting")
        })
    }
}

/// The price of a Vault's goods: high, but below the Market's ceiling, so anyone may buy them.
const VAULT_PRICE: i64 = 80_000;

/// `(what they own apart from Money and markers, Money, markers)` of each Vault.
pub async fn vaults(world: &World) -> Vec<(String, i64, i64)> {
    sqlx::query_as(
        "SELECT p.discord_user_id || ' gear ' \
             || (SELECT string_agg(i.id || i.location || i.current_durability || e.upgrade_level, \
                     ',' ORDER BY i.id) FROM item_instances i \
                   JOIN item_instance_equipment_structural_state e ON e.item_instance_id = i.id \
                  WHERE i.owner_player_id = p.id) || ' stacks ' \
             || (SELECT string_agg(s.definition_key || s.quantity, ',' ORDER BY s.definition_key) \
                   FROM item_stacks s WHERE s.player_id = p.id \
                    AND s.definition_key <> 'resource.netherite_scrap'), \
                b.wallet + b.bank, \
                ((SELECT COALESCE(SUM(s.quantity), 0) FROM item_stacks s WHERE s.player_id = p.id \
                     AND s.definition_key = 'resource.netherite_scrap') \
                 + (SELECT COALESCE(SUM(l.quantity_remaining), 0) FROM market_listings l \
                     WHERE l.seller_id = p.id AND l.state = 'ACTIVE'))::BIGINT \
           FROM players p JOIN player_balances b ON b.player_id = p.id \
          WHERE p.discord_user_id >= $1 AND p.discord_user_id < $2 ORDER BY 1",
    )
    .bind(i64::try_from(player(VAULTS)).unwrap())
    .bind(i64::try_from(player(VAULTS + VAULT_COUNT)).unwrap())
    .fetch_all(&world.pool)
    .await
    .unwrap()
}

/// What the seller of one of them receives: the price without the Market's 2.25%.
const VAULT_PROCEEDS: i64 = 78_200;

/// Compares two looks at the Vaults: goods may only leave for their price.
pub fn robbed(was: &(String, i64, i64), is: &(String, i64, i64)) -> bool {
    let sold = was.2 - is.2;
    was.0 != is.0 || sold < 0 || is.1 - was.1 < sold * VAULT_PROCEEDS
}

/// Every Vault has something on the Market for the raiders to try to take.
pub async fn stock_vaults(world: &World, journal: &Journal) {
    let lines = (0..VAULT_COUNT).map(|n| {
        let text = format!("g market list {MARKER} 5 {VAULT_PRICE}");
        async move { ask_post(world, journal, "Vault", player(VAULTS + n), &text).await }
    });
    for post in join_all(lines).await {
        let content = post.map_or_else(String::new, |post| post.content);
        if !content.starts_with("Listed") {
            journal.problem(format!("a Vault could not list its goods: {content}"));
        }
    }
}

/// Eight squads work through the tricks in their own order until the time is up.
pub async fn assault(
    world: Arc<World>,
    journal: Arc<Journal>,
    gate: Arc<tokio::sync::RwLock<()>>,
    seed: u64,
    until: Instant,
) {
    let squads = (0..SQUADS).map(|n| {
        let (world, journal, gate) = (world.clone(), journal.clone(), gate.clone());
        async move {
            let first = RAIDERS + n * 4;
            let mut squad = Squad {
                world,
                journal: journal.clone(),
                n,
                who: [0, 1, 2, 3].map(|k| player(first + k)),
                mules: 0,
            };
            let mut dice = Dice(seed ^ (n << 40) ^ 0x5eed);
            // Each squad starts elsewhere, so a short run still sees every trick.
            let mut turn = usize::try_from(n * 5).unwrap();
            while Instant::now() < until {
                let trick = turn % TRICKS.len();
                turn += 1;
                {
                    let _open = gate.read().await;
                    let worked = squad.play(trick, &mut dice).await;
                    let mut score = journal.score.lock().unwrap();
                    let entry = score.entry(TRICKS[trick]).or_default();
                    entry.0 += 1;
                    match worked {
                        Outcome::Idle => {}
                        Outcome::Held => entry.1 += 1,
                        Outcome::Worked(how) => {
                            entry.1 += 1;
                            entry.2 += 1;
                            drop(score);
                            journal.problem(format!("CHEAT {}: {how}", TRICKS[trick]));
                        }
                    }
                }
                // Lets the limit of commands recover and the goods come home.
                tokio::time::sleep(Duration::from_secs(6)).await;
            }
        }
    });
    join_all(squads).await;
}
