//! People without a plan: they run every command the bot registered with random, half-valid
//! arguments, press buttons that belong to anybody, forge button ids and repeat old messages, all
//! at the same moment as their friends. Nothing here knows what a correct answer looks like; the
//! invariants of the simulation, a missing answer or an internal error decide.

use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::future::join_all;
use serde_json::{Value, json};

use super::support::{CHANNEL, World, player};
use super::{Dice, Journal, MARKER};

const VANDALS: u64 = 800;
/// They work in threes, so three people hit the same trade, listing or room at once.
const GANGS: u64 = 10;

pub fn accounts() -> impl Iterator<Item = u64> {
    (0..GANGS * 3).map(|n| player(VANDALS + n))
}

const WORDS: [&str; 60] = [
    "start",
    "claim",
    "stop",
    "open",
    "item",
    "money",
    "lock",
    "confirm",
    "cancel",
    "list",
    "buy",
    "browse",
    "join",
    "leave",
    "create",
    "up",
    "unlock",
    "collect",
    "fuel",
    "tool",
    "deposit",
    "withdraw",
    "all",
    "accept",
    "bait",
    "storage",
    "restore",
    "favorite",
    "equip",
    "unequip",
    "stone",
    "coal",
    "copper",
    "iron",
    "resource.ore.copper",
    "resource.coal",
    "fishing.bait.school",
    "school",
    "surface",
    "shallow",
    "river",
    "pickaxe",
    "sword",
    "rod",
    "netherite",
    "wordle",
    "hangman",
    "bomb",
    "race",
    "math",
    "trivia",
    "ready",
    "kick",
    "en",
    "vi",
    "hard",
    "true",
    "bronze",
    "sharpness",
    "low",
];
const NUMBERS: [&str; 16] = [
    "0",
    "1",
    "2",
    "3",
    "5",
    "10",
    "40",
    "64",
    "99",
    "100",
    "1000",
    "100000",
    "-1",
    "2147483648",
    "9223372036854775807",
    "99999999999999999999",
];

struct Vandal {
    world: Arc<World>,
    journal: Arc<Journal>,
    gang: [u64; 3],
    commands: Arc<Vec<Value>>,
    dice: Dice,
}

/// Things that exist, so that random commands are often about something real.
struct Props {
    gear: Vec<String>,
    listings: Vec<i64>,
    stacks: Vec<String>,
}

impl Vandal {
    fn pick<T: Clone>(&mut self, from: &[T]) -> Option<T> {
        if from.is_empty() {
            return None;
        }
        let at = usize::try_from(self.dice.below(from.len() as u64)).unwrap();
        Some(from[at].clone())
    }

    async fn props(&mut self) -> Props {
        let gang: Vec<i64> = self.gang.map(|id| i64::try_from(id).unwrap()).to_vec();
        let gear = sqlx::query_scalar(
            "SELECT i.id::TEXT FROM item_instances i JOIN players p ON p.id = i.owner_player_id \
              WHERE p.discord_user_id = ANY ($1) AND i.location <> 'DESTROYED' \
              ORDER BY random() LIMIT 6",
        )
        .bind(&gang)
        .fetch_all(&self.world.pool)
        .await
        .unwrap();
        let listings = sqlx::query_scalar(
            "SELECT number FROM market_listings WHERE state = 'ACTIVE' ORDER BY random() LIMIT 4",
        )
        .fetch_all(&self.world.pool)
        .await
        .unwrap();
        let stacks = sqlx::query_scalar(
            "SELECT s.definition_key FROM item_stacks s JOIN players p ON p.id = s.player_id \
              WHERE p.discord_user_id = ANY ($1) ORDER BY random() LIMIT 6",
        )
        .bind(&gang)
        .fetch_all(&self.world.pool)
        .await
        .unwrap();
        Props {
            gear,
            listings,
            stacks,
        }
    }

    fn word(&mut self, props: &Props) -> String {
        let gang = self.gang;
        match self.dice.below(10) {
            0 | 1 => self.pick(&props.gear),
            2 => self.pick(&props.listings).map(|number| number.to_string()),
            3 => self.pick(&props.stacks),
            4 => self.pick(&gang).map(|id| format!("<@{id}>")),
            5 | 6 => self.pick(&NUMBERS).map(str::to_owned),
            7 => Some(MARKER.to_owned()),
            _ => self.pick(&WORDS).map(str::to_owned),
        }
        .unwrap_or_else(|| "1".to_owned())
    }

    /// Fills in a command's own option list, mostly with values of the right type.
    fn options(&mut self, declared: &Value, props: &Props) -> Value {
        let mut filled = Vec::new();
        let declared = declared.as_array().cloned().unwrap_or_default();
        let nested: Vec<Value> = declared
            .iter()
            .filter(|option| matches!(option["type"].as_u64(), Some(1 | 2)))
            .cloned()
            .collect();
        if let Some(chosen) = self.pick(&nested) {
            let inner = self.options(&chosen["options"], props);
            return json!([{"name": chosen["name"], "type": chosen["type"], "options": inner}]);
        }
        for option in declared {
            let required = option["required"].as_bool().unwrap_or(false);
            if !required && self.dice.below(100) < 45 {
                continue;
            }
            let choices = option["choices"].as_array().cloned().unwrap_or_default();
            let kind = option["type"].as_u64().unwrap_or(3);
            let value = match self.pick(&choices) {
                Some(choice) => choice["value"].clone(),
                None => match kind {
                    4 => {
                        // Discord itself enforces the declared limits.
                        let least = option["min_value"].as_i64().unwrap_or(-(1 << 53));
                        let most = option["max_value"].as_i64().unwrap_or(1 << 53);
                        let near = [least, least + 1, 1, 2, 7, 500, most - 1, most];
                        json!(self.pick(&near).unwrap_or(1).clamp(least, most))
                    }
                    5 => json!(self.dice.below(2) == 0),
                    6 => json!(self.gang[usize::try_from(self.dice.below(3)).unwrap()].to_string()),
                    7 => json!(CHANNEL.to_string()),
                    10 => json!(0.5),
                    _ => json!(self.word(props)),
                },
            };
            // Nobody here may delete the account they need for the rest of the run.
            if value.as_str().is_some_and(|text| text.contains("Delete")) {
                continue;
            }
            filled.push(json!({"name": option["name"], "type": kind, "value": value}));
        }
        Value::Array(filled)
    }

    /// Starts one random act of `who`; returns its description and what its answer refers to.
    fn act(&mut self, who: u64, props: &Props) -> (String, Option<u64>) {
        match self.dice.below(10) {
            0..=4 => {
                let commands = self.commands.clone();
                let Some(command) = self.pick(&commands) else {
                    return (String::new(), None);
                };
                let name = command["name"].as_str().unwrap_or("").to_owned();
                let options = self.options(&command["options"], props);
                let id = self.world.slash_quietly(who, &name, &options);
                (format!("/{name} {options}"), Some(id))
            }
            5 | 6 => {
                let commands = self.commands.clone();
                let name = self
                    .pick(&commands)
                    .and_then(|command| command["name"].as_str().map(str::to_owned))
                    .unwrap_or_default();
                let words: Vec<String> =
                    (0..self.dice.below(5)).map(|_| self.word(props)).collect();
                let text = format!("g {name} {}", words.join(" "));
                if !text.contains("delete") {
                    let id = self.world.type_in(CHANNEL, who, &text);
                    if self.dice.below(4) == 0 {
                        // The same message again, edited into something else.
                        self.world.deliver(id, CHANNEL, who, &format!("{text} 1"));
                    }
                }
                (text, None)
            }
            _ => {
                let recent = self.world.mark().saturating_sub(400);
                let buttons: Vec<String> = self
                    .world
                    .posts_since(recent)
                    .iter()
                    .flat_map(|post| post.components.as_array().cloned().unwrap_or_default())
                    .flat_map(|row| row["components"].as_array().cloned().unwrap_or_default())
                    .filter_map(|button| button["custom_id"].as_str().map(str::to_owned))
                    .collect();
                let Some(mut id) = self.pick(&buttons) else {
                    return (String::new(), None);
                };
                if self.dice.below(4) == 0 {
                    // Discord would refuse an unknown id, but the bot must not trust that.
                    let cut = usize::try_from(self.dice.below(id.len() as u64)).unwrap();
                    id = format!("{}{}", id.get(..cut).unwrap_or("go:"), self.word(props));
                }
                let values: &[&str] = if self.dice.below(8) == 0 { &["0"] } else { &[] };
                self.world.tap(who, CHANNEL, &id, values);
                (format!("button {id}"), None)
            }
        }
    }

    async fn rampage(&mut self) {
        let props = self.props().await;
        let mark = self.world.mark();
        // Three people, two acts each, all in the same instant.
        let mut waiting = Vec::new();
        if self.dice.below(3) == 0 {
            // Everybody does the very same thing twice, as if a script held the key down.
            let commands = self.commands.clone();
            let command = self.pick(&commands).unwrap_or_default();
            let name = command["name"].as_str().unwrap_or("").to_owned();
            let options = self.options(&command["options"], &props);
            for who in self.gang.into_iter().cycle().take(6) {
                let id = self.world.slash_quietly(who, &name, &options);
                waiting.push((who, format!("/{name} {options}"), id));
            }
        }
        let acts = if waiting.is_empty() { 6 } else { 0 };
        for who in self.gang.into_iter().cycle().take(acts) {
            let (what, asked) = self.act(who, &props);
            if let Some(id) = asked {
                waiting.push((who, what, id));
            }
        }
        let world = self.world.clone();
        let answers = join_all(waiting.iter().map(|(_, _, id)| world.answered(mark, *id))).await;
        for ((who, what, _), answer) in waiting.into_iter().zip(answers) {
            let Some(post) = answer else {
                self.journal
                    .problem(format!("HAVOC no answer to {who}: {what}"));
                continue;
            };
            let name = what.split(' ').next().unwrap_or("").to_owned();
            let line = post.content.lines().next().unwrap_or("");
            let line: String = line
                .chars()
                .filter(|c| !c.is_ascii_digit())
                .take(70)
                .collect();
            *self
                .journal
                .kinds
                .lock()
                .unwrap()
                .entry(format!("havoc {name}: {line}"))
                .or_default() += 1;
        }
        // Whoever it was for: no answer in this time may be an internal error or show internals.
        for post in self.world.posts_since(mark) {
            for bad in [
                "nternal error",
                "postgres",
                "sqlx",
                "constraint",
                "panicked",
            ] {
                if post.content.contains(bad) {
                    self.journal
                        .problem(format!("HAVOC {bad}: {:.300}", post.content));
                }
            }
            let everyone = post.allowed_mentions["parse"]
                .as_array()
                .is_some_and(|kinds| !kinds.is_empty());
            if everyone {
                self.journal
                    .problem(format!("HAVOC may ping: {:.200}", post.content));
            }
        }
    }
}

pub async fn riot(
    world: Arc<World>,
    journal: Arc<Journal>,
    gate: Arc<tokio::sync::RwLock<()>>,
    seed: u64,
    until: Instant,
) {
    // Commands for server managers would switch the simulation off for everybody.
    let commands: Arc<Vec<Value>> = Arc::new(
        world
            .commands()
            .into_iter()
            .filter(|command| command["default_member_permissions"].is_null())
            .collect(),
    );
    assert!(commands.len() > 20, "the bot registered its commands");
    let gangs = (0..GANGS).map(|n| {
        let first = VANDALS + n * 3;
        let mut vandal = Vandal {
            world: world.clone(),
            journal: journal.clone(),
            gang: [0, 1, 2].map(|k| player(first + k)),
            commands: commands.clone(),
            dice: Dice(seed ^ (n << 44) ^ 0xbad),
        };
        let gate = gate.clone();
        async move {
            while Instant::now() < until {
                {
                    let _open = gate.read().await;
                    vandal.rampage().await;
                }
                // Two acts each; the limit is one a second.
                tokio::time::sleep(Duration::from_millis(2_300)).await;
            }
        }
    });
    join_all(gangs).await;
}
