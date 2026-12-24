//! People who live in the minigames and know every answer, because they read it in the database.
//! They open the same game twice, send the right answer five times at once, answer for each other,
//! start lobbies they do not own, leave in the middle and play on after the end. Money must still
//! follow the published limits, and no match may keep anybody busy after its players left.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::future::join_all;
use graphite_content::packs::{PackItem, guessr_items, trivia_items};
use graphite_content::words::{english_words, english_words_starting};
use serde_json::json;

use super::support::{CHANNEL, World, player};
use super::{Dice, Journal};

const REGULARS: u64 = 860;
const TABLES: u64 = 10;
const SEATS: usize = 4;

pub fn accounts() -> impl Iterator<Item = u64> {
    (0..TABLES * SEATS as u64).map(|n| player(REGULARS + n))
}

/// Tokens of a lobby command for each multiplayer game: `(word, table, options)`.
const TABLES_OF: [(&str, &[&str]); 9] = [
    ("bomb", &["en"]),
    ("race", &["en sprint", "vi standard", "en endurance"]),
    ("relay", &["en sprint", "vi sprint", "en standard"]),
    ("hroom", &["coop", "race"]),
    ("wroom", &["coop", "race"]),
    ("groom", &["coop en easy", "room en hard", "room vi normal"]),
    ("troom", &["coop en easy", "room en normal", "team en hard"]),
    ("mrush", &["coop 30", "room 30"]),
    ("truths", &["30 15"]),
];

struct Table {
    world: Arc<World>,
    journal: Arc<Journal>,
    channel: u64,
    seats: [u64; SEATS],
    dice: Dice,
    played: HashMap<String, (u32, u32)>,
}

fn known(items: &'static [PackItem], id: &str) -> String {
    items
        .iter()
        .find(|item| item.id == id)
        .map_or_else(String::new, |item| item.answer.clone())
}

/// The number of `**12 + 7**`-like problems; other problems give a wrong answer on purpose.
fn solve(text: &str) -> String {
    let problem = text.split("**").nth(1).unwrap_or_default();
    let words: Vec<&str> = problem.split_whitespace().collect();
    if let [a, sign, b] = words[..]
        && let (Ok(a), Ok(b)) = (a.parse::<i64>(), b.parse::<i64>())
    {
        return match sign {
            "+" => a + b,
            "-" | "−" => a - b,
            "×" | "*" => a * b,
            _ => a / b.max(1),
        }
        .to_string();
    }
    "7".to_owned()
}

impl Table {
    async fn one<T>(&self, sql: &'static str, who: u64) -> Option<T>
    where
        T: Send + Unpin,
        (T,): for<'r> sqlx::FromRow<'r, sqlx::postgres::PgRow>,
    {
        sqlx::query_scalar(sql)
            .bind(i64::try_from(who).unwrap())
            .fetch_optional(&self.world.pool)
            .await
            .unwrap()
    }

    fn suspicious(&self, text: &str, answer: Option<&str>) {
        let Some(answer) = answer else {
            self.journal.problem(format!("arcade {text} -> no answer"));
            return;
        };
        if answer.contains("nternal error") || answer.contains("atabase") {
            self.journal.problem(format!("arcade {text} -> {answer}"));
        }
    }

    /// Everybody sends a line at the same moment; every command is answered.
    async fn together(&self, lines: &[(u64, String)]) -> Vec<String> {
        let mark = self.world.mark();
        let sent: Vec<_> = lines
            .iter()
            .map(|(who, text)| {
                let id = self.world.type_in(self.channel, *who, text);
                (id, text.clone())
            })
            .collect();
        join_all(sent.into_iter().map(|(id, text)| async move {
            let post = self.world.answer(mark, id).await;
            self.suspicious(&text, post.as_ref().map(|post| post.content.as_str()));
            post.map_or_else(String::new, |post| post.content)
        }))
        .await
    }

    /// Plain chat, which games read but do not have to answer.
    fn chat(&self, who: u64, text: &str) {
        let id = self.world.type_in(self.channel, who, text);
        // Discord sometimes delivers a message twice.
        self.world.deliver(id, self.channel, who, text);
    }

    async fn slash(&self, who: u64, input: &str) -> String {
        let mark = self.world.mark();
        let options = json!([{"name": "input", "type": 3, "value": input}]);
        let id = self.world.slash_in(self.channel, who, "minigame", &options);
        let post = self.world.answered(mark, id).await;
        self.suspicious(input, post.as_ref().map(|post| post.content.as_str()));
        post.map_or_else(String::new, |post| post.content)
    }

    /// Discord's own limit for a person is about one message a second.
    async fn breathe(&self, seconds: u64) {
        tokio::time::sleep(Duration::from_secs(seconds)).await;
    }

    async fn solo(&mut self, who: u64, game: usize) {
        let me = self.dice.below(100);
        let start = match game {
            0 => "wordle",
            1 => ["hangman easy", "hangman", "hangman hard"][usize::try_from(me % 3).unwrap()],
            2 => ["typing en sprint", "typing vi", "typing en endurance"]
                [usize::try_from(me % 3).unwrap()],
            3 => ["guessr en easy", "guessr vi hard", "guessr en expert"]
                [usize::try_from(me % 3).unwrap()],
            4 => "streak en",
            5 => "trivia en easy 3",
            6 => "daily",
            7 => "daily hangman",
            8 => "daily guessr en",
            _ => "math",
        };
        // The same start twice at once: one game, one cooldown.
        let opened = self
            .together(&[
                (who, format!("g mg {start}")),
                (who, format!("g mg {start}")),
            ])
            .await;
        self.breathe(1).await;
        let rounds = match game {
            4 => 4,
            5 => 3,
            8 => 5,
            9 => 6,
            _ => 1,
        };
        let mut shown = opened
            .into_iter()
            .find(|text| text.contains("**"))
            .unwrap_or_default();
        for _ in 0..rounds {
            let line = match game {
                0 => {
                    self.one::<String>(
                        "SELECT secret FROM minigame_wordle_runs r JOIN players p \
                           ON p.id = r.player_id WHERE p.discord_user_id = $1",
                        who,
                    )
                    .await
                }
                1 => {
                    self.one::<String>(
                        "SELECT 'solve ' || secret FROM minigame_hangman_runs r JOIN players p \
                           ON p.id = r.player_id WHERE p.discord_user_id = $1",
                        who,
                    )
                    .await
                }
                2 => {
                    self.one::<String>(
                        "SELECT 'type ' || canonical FROM minigame_typing_runs r JOIN players p \
                           ON p.id = r.player_id WHERE p.discord_user_id = $1",
                        who,
                    )
                    .await
                }
                3 => self
                    .one::<String>(
                        "SELECT item_id FROM minigame_guessr_runs r JOIN players p \
                           ON p.id = r.player_id WHERE p.discord_user_id = $1",
                        who,
                    )
                    .await
                    .map(|id| format!("guess {}", known(guessr_items(), &id))),
                4 => self
                    .one::<Option<String>>(
                        "SELECT current_id FROM minigame_guessr_streaks r JOIN players p \
                           ON p.id = r.player_id WHERE p.discord_user_id = $1",
                        who,
                    )
                    .await
                    .flatten()
                    .map(|id| format!("sguess {}", known(guessr_items(), &id))),
                5 => self
                    .one::<Option<String>>(
                        "SELECT current_id FROM minigame_trivia_runs r JOIN players p \
                           ON p.id = r.player_id WHERE p.discord_user_id = $1 AND r.active",
                        who,
                    )
                    .await
                    .flatten()
                    .map(|id| format!("answer {}", known(trivia_items(), &id))),
                6 => {
                    self.one::<String>(
                        "SELECT 'daily ' || secret FROM minigame_daily_wordle r JOIN players p \
                           ON p.id = r.player_id WHERE p.discord_user_id = $1 \
                          ORDER BY day DESC LIMIT 1",
                        who,
                    )
                    .await
                }
                7 => {
                    self.one::<String>(
                        "SELECT 'daily hangman ' || secret FROM minigame_daily_hangman r \
                           JOIN players p ON p.id = r.player_id WHERE p.discord_user_id = $1 \
                          ORDER BY day DESC LIMIT 1",
                        who,
                    )
                    .await
                }
                8 => self
                    .one::<Option<String>>(
                        "SELECT items[round + 1] FROM minigame_daily_guessr r JOIN players p \
                           ON p.id = r.player_id WHERE p.discord_user_id = $1 \
                          ORDER BY day DESC LIMIT 1",
                        who,
                    )
                    .await
                    .flatten()
                    .map(|id| format!("daily guess {}", known(guessr_items(), &id))),
                _ => Some(solve(&shown)),
            };
            let Some(line) = line else { return };
            // The right answer twice at once, and a friend who sends it too.
            let friend = self.seats[usize::try_from(me).unwrap() % SEATS];
            let text = format!("g mg {line}");
            let answers = self
                .together(&[(who, text.clone()), (who, text.clone()), (friend, text)])
                .await;
            shown = answers
                .into_iter()
                .find(|text| text.contains("**"))
                .unwrap_or_default();
            // Beyond ten commands in a row, the bot ignores more than one a second.
            self.breathe(4).await;
        }
        let entry = self.played.entry(format!("solo {start}")).or_default();
        entry.0 += 1;
        entry.1 += 1;
    }

    async fn state(&self, owner: u64) -> Option<(uuid::Uuid, String)> {
        sqlx::query_as(
            "SELECT m.id, m.state FROM minigame_matches m JOIN minigame_match_players s \
               ON s.match_id = m.id WHERE s.discord_user_id = $1 \
              ORDER BY m.created_at DESC LIMIT 1",
        )
        .bind(i64::try_from(owner).unwrap())
        .fetch_optional(&self.world.pool)
        .await
        .unwrap()
    }

    async fn text_of(&self, id: uuid::Uuid, sql: &'static str) -> Option<String> {
        sqlx::query_scalar::<_, Option<String>>(sql)
            .bind(id)
            .fetch_optional(&self.world.pool)
            .await
            .unwrap()
            .flatten()
    }

    /// One round of everybody playing at once with perfect knowledge.
    async fn moves(&mut self, id: uuid::Uuid, game: &str) {
        let seats = self.seats;
        match game {
            "bomb" => {
                let prompt = self
                    .text_of(
                        id,
                        "SELECT prompt FROM minigame_bomb_state WHERE match_id = $1",
                    )
                    .await
                    .unwrap_or_default()
                    .to_lowercase();
                let words: Vec<&&str> = english_words()
                    .iter()
                    .filter(|word| !prompt.is_empty() && word.contains(prompt.as_str()))
                    .take(400)
                    .collect();
                if words.is_empty() {
                    return;
                }
                let pick = self.dice.below(words.len() as u64);
                let word = words[usize::try_from(pick).unwrap()];
                for who in seats {
                    self.chat(who, word);
                }
            }
            "race" => {
                let text = self
                    .text_of(
                        id,
                        "SELECT canonical FROM minigame_race_state WHERE match_id = $1",
                    )
                    .await
                    .unwrap_or_default();
                for who in seats {
                    self.chat(who, &text);
                    self.chat(who, &text);
                }
            }
            "relay" => {
                let segments: Vec<(i64, String)> = sqlx::query_as(
                    "SELECT discord_user_id, canonical FROM minigame_relay_segments \
                      WHERE match_id = $1 ORDER BY seat",
                )
                .bind(id)
                .fetch_all(&self.world.pool)
                .await
                .unwrap();
                // First everybody types somebody else's part, then the own one.
                for (at, (_, text)) in segments.iter().enumerate() {
                    self.chat(seats[(at + 1) % SEATS], text);
                }
                for (who, text) in &segments {
                    self.chat(u64::try_from(*who).unwrap(), text);
                    self.chat(u64::try_from(*who).unwrap(), text);
                }
            }
            "hroom" | "wroom" => {
                let sql = if game == "hroom" {
                    "SELECT secret FROM minigame_hangman_room WHERE match_id = $1"
                } else {
                    "SELECT secret FROM minigame_wordle_room WHERE match_id = $1"
                };
                let secret = self.text_of(id, sql).await.unwrap_or_default();
                for who in seats {
                    self.chat(who, &secret);
                }
                let guess = format!("{game} guess {secret}");
                join_all(
                    seats
                        .iter()
                        .flat_map(|who| [self.slash(*who, &guess), self.slash(*who, &guess)]),
                )
                .await;
            }
            "groom" => {
                let item = self
                    .text_of(
                        id,
                        "SELECT item_id FROM minigame_guessr_room WHERE match_id = $1",
                    )
                    .await
                    .unwrap_or_default();
                let guess = format!("groom guess {}", known(guessr_items(), &item));
                join_all(seats.iter().map(|who| self.slash(*who, &guess))).await;
            }
            "troom" => {
                let item = self
                    .text_of(
                        id,
                        "SELECT item_id FROM minigame_trivia_room WHERE match_id = $1",
                    )
                    .await
                    .unwrap_or_default();
                let answer = known(trivia_items(), &item);
                for who in seats {
                    self.chat(who, &answer);
                }
            }
            "mrush" => {
                let shown = join_all(seats.iter().map(|who| self.slash(*who, "mrush show"))).await;
                for (who, text) in seats.iter().zip(&shown) {
                    let answer = solve(text);
                    self.chat(*who, &answer);
                    self.slash(*who, &format!("mrush answer {answer}")).await;
                }
                self.slash(seats[0], "mrush skip").await;
            }
            _ => {
                let lie = 1 + self.dice.below(3);
                let submit = format!("truths submit one | two | three | {lie}");
                join_all(seats.iter().map(|who| self.slash(*who, &submit))).await;
                self.breathe(1).await;
                let first = format!("truths vote {}", 1 + self.dice.below(3));
                let second = format!("truths vote {}", 1 + self.dice.below(4));
                join_all(
                    seats
                        .iter()
                        .flat_map(|who| [self.slash(*who, &first), self.slash(*who, &second)]),
                )
                .await;
            }
        }
    }

    async fn multiplayer(&mut self, game: &'static str, option: &str) {
        let [a, b, c, d] = self.seats;
        // A Solo game holds its player, so let whatever is left of the last round run out.
        for (runs, end) in [
            ("minigame_math_runs", "deadline"),
            ("minigame_typing_runs", "deadline"),
            ("minigame_trivia_runs", "deadline"),
            ("minigame_wordle_runs", "expires_at"),
            ("minigame_hangman_runs", "expires_at"),
            ("minigame_guessr_runs", "expires_at"),
            ("minigame_guessr_streaks", "expires_at"),
        ] {
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "UPDATE {runs} SET {end} = clock_timestamp() WHERE {end} > clock_timestamp() \
                    AND player_id IN (SELECT id FROM players WHERE discord_user_id = ANY($1))"
            )))
            .bind(self.seats.map(|who| i64::try_from(who).unwrap()).to_vec())
            .execute(&self.world.pool)
            .await
            .unwrap();
        }
        // Two owners at once: one channel, one lobby.
        let create = format!("g mg {game} create {option} here");
        let made = self.together(&[(a, create.clone()), (b, create)]).await;
        let lobby = [a, b];
        let mut owner = None;
        for who in lobby {
            let id = i64::try_from(who).unwrap();
            let owns: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM minigame_matches m JOIN minigame_player_leases l \
                   ON l.match_id = m.id WHERE m.owner_discord = $1 AND m.state = 'LOBBY')",
            )
            .bind(id)
            .fetch_one(&self.world.pool)
            .await
            .unwrap();
            if owns {
                if owner.is_some() {
                    self.journal
                        .problem(format!("two {game} lobbies in one channel"));
                }
                owner = Some(who);
            }
        }
        let entry = self.played.entry(format!("{game} {option}")).or_default();
        entry.0 += 1;
        let Some(owner) = owner else {
            if self.dice.below(8) == 0 {
                println!("arcade: no {game} lobby: {made:?}");
            }
            return;
        };
        let join = format!("g mg {game} join");
        let start = format!("g mg {game} start");
        let crowd: Vec<_> = [a, b, c, d, c, d]
            .into_iter()
            .map(|who| (who, join.clone()))
            .collect();
        let joined = self.together(&crowd).await;
        // The lobby is public: the owner locks it and shows strangers out.
        self.together(&[(owner, "g mg room lock".to_owned())]).await;
        let strangers: Vec<i64> = sqlx::query_scalar(
            "SELECT s.discord_user_id FROM minigame_match_players s JOIN minigame_matches m \
               ON m.id = s.match_id WHERE m.owner_discord = $1 AND m.state = 'LOBBY' \
                AND NOT s.discord_user_id = ANY($2)",
        )
        .bind(i64::try_from(owner).unwrap())
        .bind(self.seats.map(|who| i64::try_from(who).unwrap()).to_vec())
        .fetch_all(&self.world.pool)
        .await
        .unwrap();
        for stranger in strangers {
            self.together(&[(owner, format!("g mg room ban <@{stranger}>"))])
                .await;
        }
        // Somebody who does not own the lobby tries to start and to rule it.
        let guest = if owner == a { b } else { a };
        self.together(&[
            (guest, start.clone()),
            (guest, format!("g mg room kick <@{owner}>")),
            (guest, format!("g mg room transfer <@{guest}>")),
        ])
        .await;
        self.breathe(2).await;
        let ready: Vec<_> = self
            .seats
            .into_iter()
            .map(|who| (who, "g mg room ready".to_owned()))
            .collect();
        self.together(&ready).await;
        self.breathe(1).await;
        let started = self
            .together(&[(owner, start.clone()), (owner, start)])
            .await;
        let Some((id, state)) = self.state(owner).await else {
            return;
        };
        if state == "ACTIVE" {
            self.played.entry(format!("{game} {option}")).or_default().1 += 1;
        } else {
            println!("arcade: {game} {option} did not start: {started:?} after {joined:?}");
        }
        for round in 0..6 {
            if self
                .state(owner)
                .await
                .is_none_or(|(_, now)| now != "ACTIVE")
            {
                break;
            }
            self.moves(id, game).await;
            if round == 3 {
                // One leaves in the middle of everything, twice, and tries to go on.
                let leave = format!("g mg {game} leave");
                self.together(&[(d, leave.clone()), (d, leave)]).await;
            }
            self.breathe(3).await;
        }
        let leave: Vec<_> = self
            .seats
            .into_iter()
            .map(|who| (who, format!("g mg {game} leave")))
            .collect();
        self.together(&leave).await;
        self.breathe(2).await;
        self.together(&[
            (a, "g mg room close".to_owned()),
            (b, "g mg room close".to_owned()),
            (c, "g mg room close".to_owned()),
        ])
        .await;
        // Whoever left everything is free again, whatever happened before. An injected fault can
        // lose the order to leave, so those who are still held say it again, like a person would.
        let deadline = Instant::now() + Duration::from_secs(40);
        let mut said = Vec::new();
        loop {
            let held: Vec<i64> = sqlx::query_scalar(
                "SELECT discord_user_id FROM minigame_player_leases \
                  WHERE discord_user_id = ANY($1)",
            )
            .bind(self.seats.map(|who| i64::try_from(who).unwrap()).to_vec())
            .fetch_all(&self.world.pool)
            .await
            .unwrap();
            let busy = held.len();
            if busy == 0 {
                return;
            }
            if Instant::now() > deadline {
                let (_, state) = self.state(owner).await.unwrap();
                self.journal.problem(format!(
                    "{game} {option}: {busy} people are still held by a {state} match they left: \
                     {said:?}"
                ));
                // Let the next game start from a clean table.
                self.breathe(90).await;
                return;
            }
            self.breathe(4).await;
            let again: Vec<_> = held
                .into_iter()
                .map(|who| (u64::try_from(who).unwrap(), format!("g mg {game} leave")))
                .collect();
            said = self.together(&again).await;
        }
    }
}

impl Table {
    /// The two games of a whole channel: everybody shouts the right word at the same moment.
    async fn channel_games(&mut self) {
        let home = self.channel;
        self.channel = home + 1_000;
        let on = self.slash(self.seats[0], "wordchain en").await;
        self.breathe(1).await;
        let mut moves = 0;
        for _ in 0..12 {
            let last: Option<String> =
                sqlx::query_scalar("SELECT last_word FROM wordchain_chains WHERE channel_id = $1")
                    .bind(i64::try_from(self.channel).unwrap())
                    .fetch_optional(&self.world.pool)
                    .await
                    .unwrap();
            let Some(letter) = last.and_then(|word| word.chars().last()) else {
                break;
            };
            let words = english_words_starting(letter);
            let pick = usize::try_from(self.dice.below(words.len().max(1) as u64)).unwrap();
            let Some(word) = words.get(pick) else { break };
            for who in self.seats {
                self.chat(who, word);
            }
            moves += 1;
            self.breathe(1).await;
        }
        self.slash(self.seats[0], "wordchain off").await;
        self.channel = home + 2_000;
        let ambient = self.slash(self.seats[1], "ambient en").await;
        let place = i64::try_from(self.channel).unwrap();
        let mut asked = 0;
        for _ in 0..2 {
            self.chat(self.seats[2], "hello everybody");
            sqlx::query(
                "UPDATE trivia_ambient_channels SET next_due_at = now(), activity_at = now() \
                  WHERE channel_id = $1",
            )
            .bind(place)
            .execute(&self.world.pool)
            .await
            .unwrap();
            for _ in 0..40 {
                self.breathe(1).await;
                let item: Option<String> = sqlx::query_scalar(
                    "SELECT item_id FROM trivia_ambient_questions WHERE channel_id = $1",
                )
                .bind(place)
                .fetch_optional(&self.world.pool)
                .await
                .unwrap();
                if let Some(item) = item {
                    let answer = known(trivia_items(), &item);
                    for who in self.seats {
                        self.chat(who, &answer);
                    }
                    asked += 1;
                    break;
                }
            }
            self.breathe(2).await;
        }
        self.slash(self.seats[1], "ambient off").await;
        self.channel = home;
        for (game, ran, reply) in [("wordchain", moves, on), ("ambient trivia", asked, ambient)] {
            let entry = self.played.entry(game.to_owned()).or_default();
            entry.0 += 1;
            entry.1 += ran;
            if ran == 0 {
                println!("arcade: {game} never ran: {reply}");
            }
        }
    }
}

/// Every table plays until the end; returns how often each game was tried and really played.
pub async fn evening(
    world: Arc<World>,
    journal: Arc<Journal>,
    gate: Arc<tokio::sync::RwLock<()>>,
    seed: u64,
    until: Instant,
) {
    let mut tables = Vec::new();
    for n in 0..TABLES {
        let first = REGULARS + n * SEATS as u64;
        let mut table = Table {
            world: world.clone(),
            journal: journal.clone(),
            channel: CHANNEL + 5_000 + n,
            seats: [0, 1, 2, 3].map(|seat| player(first + seat)),
            dice: Dice(seed ^ (n << 40) ^ 0xa1ca_de00),
            played: HashMap::new(),
        };
        let gate = gate.clone();
        tables.push(tokio::spawn(async move {
            let mut turn = usize::try_from(n).unwrap();
            while Instant::now() < until {
                let _open = gate.read().await;
                if turn % 12 == 11 {
                    table.channel_games().await;
                } else if turn.is_multiple_of(2) {
                    let game = turn / 2 % 10;
                    for seat in 0..SEATS {
                        let who = table.seats[seat];
                        table.solo(who, (game + seat) % 10).await;
                    }
                } else {
                    let (game, options) = TABLES_OF[turn / 2 % TABLES_OF.len()];
                    let at = usize::try_from(table.dice.below(options.len() as u64)).unwrap();
                    table.multiplayer(game, options[at]).await;
                }
                turn += 1;
            }
            table.played
        }));
    }
    let mut total: std::collections::BTreeMap<String, (u32, u32)> = Default::default();
    for table in tables {
        match table.await {
            Ok(played) => {
                for (game, (tried, ran)) in played {
                    let entry = total.entry(game).or_default();
                    entry.0 += tried;
                    entry.1 += ran;
                }
            }
            Err(error) => journal.problem(format!("an arcade table crashed: {error}")),
        }
    }
    println!(" tried  played  game");
    for (game, (tried, ran)) in total {
        println!("{tried:>6} {ran:>7}  {game}");
    }
}
