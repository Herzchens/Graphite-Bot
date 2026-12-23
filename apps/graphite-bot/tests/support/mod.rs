//! A local stand-in for Discord's REST API and gateway, and the real bot binary running against
//! it with a database of its own (the bot's sweepers are global, so it cannot share one).
//!
//! Ported from the owner's Serenya-Bot benchmark server. It answers what the bot asks and records
//! what the bot sends; it does not check permissions, rate limits or message limits other than
//! the 2000-character one, so a green run is not a real Discord smoke test.

use std::collections::HashMap;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use sqlx::{Connection, PgConnection, PgPool};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, broadcast};
use tokio_tungstenite::tungstenite::Message;

pub const BOT: u64 = 100_000_000_000_001_000;
pub const GUILD: u64 = 100_000_000_000_002_000;
pub const CHANNEL: u64 = 100_000_000_000_004_000;
pub const OPERATOR: u64 = 100_000_000_000_009_999;
/// Direct-message channels are numbered after their recipient.
const DM_OFFSET: u64 = 1_000_000;
const EVERYTHING: &str = "1125899906842623";
const TS: &str = "2026-01-01T00:00:00.000000+00:00";
const DISCORD_EPOCH_MS: u64 = 1_420_070_400_000;
const PATIENCE: Duration = Duration::from_secs(20);

/// A user id old enough to pass any account-age rule.
#[must_use]
pub const fn player(number: u64) -> u64 {
    100_000_000_000_005_000 + number
}

/// Something the bot sent.
#[derive(Clone, Debug)]
pub struct Post {
    pub channel: u64,
    pub content: String,
    pub embeds: Value,
    /// The message this one replies to.
    pub reply_to: Option<u64>,
    /// The interaction this one answers.
    pub interaction: Option<u64>,
    pub ephemeral: bool,
}

struct Shared {
    posts: Mutex<Vec<Post>>,
    commands: Mutex<Vec<Value>>,
    reactions: Mutex<Vec<(u64, String)>>,
    arrived: Notify,
    events: broadcast::Sender<(String, Value)>,
    sequence: AtomicU64,
    gateway: String,
}

impl Shared {
    fn snowflake(&self) -> u64 {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let ms = u64::try_from(now.as_millis()).unwrap() - DISCORD_EPOCH_MS;
        (ms << 22) | (self.sequence.fetch_add(1, Ordering::Relaxed) % 4096)
    }
}

fn user(id: u64) -> Value {
    json!({
        "id": id.to_string(), "username": format!("user{id}"), "discriminator": "0",
        "global_name": format!("User {id}"), "avatar": null, "bot": id == BOT, "system": false,
        "public_flags": 0, "flags": 0,
    })
}

fn member() -> Value {
    json!({
        "nick": null, "avatar": null, "roles": [], "joined_at": TS, "premium_since": null,
        "deaf": false, "mute": false, "flags": 0, "pending": false, "permissions": EVERYTHING,
    })
}

fn full_member(id: u64) -> Value {
    let mut full = member();
    full["user"] = user(id);
    full["guild_id"] = json!(GUILD.to_string());
    full
}

fn text_channel(id: u64) -> Value {
    json!({
        "id": id.to_string(), "guild_id": GUILD.to_string(), "type": 0, "name": "text",
        "position": 0, "permission_overwrites": [], "nsfw": false, "parent_id": null, "flags": 0,
        "topic": null, "last_message_id": null, "rate_limit_per_user": 0,
    })
}

fn guild() -> Value {
    json!({
        "id": GUILD.to_string(), "name": "guild", "icon": null, "icon_hash": null, "splash": null,
        "discovery_splash": null, "owner_id": OPERATOR.to_string(), "afk_channel_id": null,
        "afk_timeout": 300, "widget_enabled": false, "widget_channel_id": null,
        "verification_level": 0, "default_message_notifications": 0, "explicit_content_filter": 0,
        "roles": [{
            "id": GUILD.to_string(), "name": "@everyone", "color": 0, "hoist": false, "icon": null,
            "unicode_emoji": null, "position": 0, "permissions": EVERYTHING, "managed": false,
            "mentionable": false, "flags": 0,
        }],
        "emojis": [], "features": [], "mfa_level": 0, "application_id": null,
        "system_channel_id": null, "system_channel_flags": 0, "rules_channel_id": null,
        "max_presences": null, "max_members": 500_000, "vanity_url_code": null,
        "description": null, "banner": null, "premium_tier": 0, "premium_subscription_count": 0,
        "preferred_locale": "en-US", "public_updates_channel_id": null,
        "max_video_channel_users": 25, "max_stage_video_channel_users": 50, "nsfw_level": 0,
        "stickers": [], "premium_progress_bar_enabled": false, "safety_alerts_channel_id": null,
        "joined_at": TS, "large": false, "unavailable": false, "member_count": 2,
        "voice_states": [], "members": [full_member(BOT)], "channels": [text_channel(CHANNEL)],
        "threads": [], "presences": [], "stage_instances": [], "guild_scheduled_events": [],
    })
}

fn message(id: u64, channel: u64, author: u64, content: &str) -> Value {
    json!({
        "id": id.to_string(), "channel_id": channel.to_string(), "author": user(author),
        "content": content, "timestamp": TS, "edited_timestamp": null, "tts": false,
        "mention_everyone": false, "mentions": [], "mention_roles": [], "attachments": [],
        "embeds": [], "pinned": false, "type": 0, "flags": 0, "components": [],
    })
}

async fn serve_rest(shared: Arc<Shared>, stream: TcpStream) -> std::io::Result<()> {
    let mut stream = BufReader::new(stream);
    loop {
        let mut head = String::new();
        if stream.read_line(&mut head).await? == 0 {
            return Ok(());
        }
        let mut length = 0;
        loop {
            let mut line = String::new();
            stream.read_line(&mut line).await?;
            let line = line.trim_end();
            if line.is_empty() {
                break;
            }
            if let Some((name, value)) = line.split_once(':')
                && name.eq_ignore_ascii_case("content-length")
            {
                length = value.trim().parse().unwrap_or(0);
            }
        }
        let mut body = vec![0; length];
        stream.read_exact(&mut body).await?;
        let mut words = head.split_whitespace();
        let (method, target) = (words.next().unwrap_or(""), words.next().unwrap_or(""));
        let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        let (status, answer) = route(&shared, method, target, &body);
        let answer = if status == 204 {
            String::new()
        } else {
            answer.to_string()
        };
        let kind = if answer.is_empty() {
            ""
        } else {
            "Content-Type: application/json\r\n"
        };
        let head = format!(
            "HTTP/1.1 {status} X\r\n{kind}Content-Length: {}\r\n\r\n",
            answer.len()
        );
        stream
            .write_all(format!("{head}{answer}").as_bytes())
            .await?;
    }
}

fn id_of(value: &Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| value.as_str().and_then(|text| text.parse().ok()))
}

fn route(shared: &Shared, method: &str, target: &str, body: &Value) -> (u16, Value) {
    let path = target.split('?').next().unwrap_or("");
    let path = path.strip_prefix("/api/v10").unwrap_or(path);
    let parts: Vec<&str> = path.trim_matches('/').split('/').collect();
    let number = |index: usize| {
        parts
            .get(index)
            .and_then(|part| part.parse::<u64>().ok())
            .unwrap_or(0)
    };
    match (method, parts.as_slice()) {
        ("GET", ["gateway", ..]) => (
            200,
            json!({"url": shared.gateway, "shards": 1, "session_start_limit":
                {"total": 1000, "remaining": 1000, "reset_after": 0, "max_concurrency": 1}}),
        ),
        ("GET", ["users", "@me"]) => (200, user(BOT)),
        ("GET", ["users", _]) => (200, user(number(1))),
        ("POST", ["users", "@me", "channels"]) => {
            let recipient = id_of(&body["recipient_id"]).unwrap_or(0);
            (
                200,
                json!({"id": (recipient + DM_OFFSET).to_string(), "type": 1,
                    "last_message_id": null, "recipients": [user(recipient)]}),
            )
        }
        ("PUT", ["applications", .., "commands"]) => {
            let commands = body.as_array().cloned().unwrap_or_default();
            let answer = commands
                .iter()
                .enumerate()
                .map(|(index, command)| {
                    let mut command = command.clone();
                    command["id"] = json!((7_000 + index).to_string());
                    command["application_id"] = json!(BOT.to_string());
                    command["version"] = json!("1");
                    // Discord fills in the default, CHAT_INPUT.
                    if command["type"].is_null() {
                        command["type"] = json!(1);
                    }
                    command
                })
                .collect();
            *shared.commands.lock().unwrap() = commands;
            shared.arrived.notify_waiters();
            (200, Value::Array(answer))
        }
        ("POST", ["interactions", _, _, "callback"]) => {
            let data = &body["data"];
            shared.record(Post {
                channel: CHANNEL,
                content: data["content"].as_str().unwrap_or("").to_owned(),
                embeds: data["embeds"].clone(),
                reply_to: None,
                interaction: Some(number(1)),
                ephemeral: data["flags"].as_u64().unwrap_or(0) & 64 != 0,
            });
            (204, Value::Null)
        }
        ("POST", ["channels", _, "messages"]) => {
            let content = body["content"].as_str().unwrap_or("");
            // Discord refuses these, and a bot that ignores the error would look silent.
            if content.chars().count() > 2000
                || (content.is_empty() && body["embeds"].as_array().is_none_or(Vec::is_empty))
            {
                return (
                    400,
                    json!({"code": 50035, "message": "Invalid Form Body", "errors": {}}),
                );
            }
            shared.record(Post {
                channel: number(1),
                content: content.to_owned(),
                embeds: body["embeds"].clone(),
                reply_to: id_of(&body["message_reference"]["message_id"]),
                interaction: None,
                ephemeral: false,
            });
            (200, message(shared.snowflake(), number(1), BOT, content))
        }
        ("PUT", ["channels", _, "messages", _, "reactions", emoji, "@me"]) => {
            shared
                .reactions
                .lock()
                .unwrap()
                .push((number(3), (*emoji).to_owned()));
            (204, Value::Null)
        }
        ("GET", ["channels", _]) => (200, text_channel(number(1))),
        ("GET", ["guilds", _, "members", _]) => (200, full_member(number(3))),
        _ => (
            404,
            json!({"code": 0, "message": format!("{method} {path}")}),
        ),
    }
}

impl Shared {
    fn record(&self, post: Post) {
        self.posts.lock().unwrap().push(post);
        self.arrived.notify_waiters();
    }
}

async fn serve_gateway(shared: Arc<Shared>, stream: TcpStream) {
    let Ok(mut socket) = tokio_tungstenite::accept_async(stream).await else {
        return;
    };
    let mut events = shared.events.subscribe();
    let mut sequence = 0_u64;
    let hello = json!({"op": 10, "d": {"heartbeat_interval": 41_250}});
    if socket.send(Message::text(hello.to_string())).await.is_err() {
        return;
    }
    loop {
        let mut outgoing = Vec::new();
        tokio::select! {
            incoming = socket.next() => {
                let Some(Ok(frame)) = incoming else { return };
                let Ok(text) = frame.to_text() else { continue };
                let packet: Value = serde_json::from_str(text).unwrap_or(Value::Null);
                match packet["op"].as_u64() {
                    Some(1) => outgoing.push(json!({"op": 11})),
                    Some(2) => {
                        for (kind, data) in [
                            ("READY", json!({
                                "v": 10, "user": user(BOT), "session_id": "session",
                                "guilds": [{"id": GUILD.to_string(), "unavailable": true}],
                                "resume_gateway_url": shared.gateway, "shard": [0, 1],
                                "application": {"id": BOT.to_string(), "flags": 0},
                            })),
                            ("GUILD_CREATE", guild()),
                        ] {
                            sequence += 1;
                            outgoing.push(json!({"op": 0, "t": kind, "s": sequence, "d": data}));
                        }
                    }
                    Some(6) => outgoing.push(json!({"op": 9, "d": false})),
                    _ => {}
                }
            }
            event = events.recv() => {
                let Ok((kind, data)) = event else { return };
                sequence += 1;
                outgoing.push(json!({"op": 0, "t": kind, "s": sequence, "d": data}));
            }
        }
        for packet in outgoing {
            if socket
                .send(Message::text(packet.to_string()))
                .await
                .is_err()
            {
                return;
            }
        }
    }
}

/// The bot under test, connected to its own Discord and its own database.
pub struct World {
    shared: Arc<Shared>,
    pub pool: PgPool,
    bot: Mutex<Child>,
}

impl Drop for World {
    fn drop(&mut self) {
        if let Ok(bot) = self.bot.get_mut() {
            let _ = bot.kill();
            let _ = bot.wait();
        }
    }
}

/// `postgres://…/name` with another database name.
fn with_database(url: &str, name: &str) -> String {
    let (server, _) = url.rsplit_once('/').expect("DATABASE_URL names a database");
    format!("{server}/{name}")
}

impl World {
    /// Starts everything, or returns `None` when no test database is configured.
    pub async fn start(name: &str) -> Option<Self> {
        let Ok(url) = std::env::var("DATABASE_URL") else {
            assert!(
                std::env::var_os("CI").is_none(),
                "DATABASE_URL must be set in CI"
            );
            return None;
        };
        let database = format!("graphite_e2e_{name}");
        let mut admin = PgConnection::connect(&url).await.unwrap();
        for statement in [
            format!("DROP DATABASE IF EXISTS {database} WITH (FORCE)"),
            format!("CREATE DATABASE {database}"),
        ] {
            sqlx::raw_sql(sqlx::AssertSqlSafe(statement))
                .execute(&mut admin)
                .await
                .unwrap();
        }
        admin.close().await.unwrap();
        let url = with_database(&url, &database);

        let rest = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let gateway = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let shared = Arc::new(Shared {
            posts: Mutex::default(),
            commands: Mutex::default(),
            reactions: Mutex::default(),
            arrived: Notify::new(),
            events: broadcast::channel(1024).0,
            sequence: AtomicU64::new(0),
            gateway: format!("ws://{}", gateway.local_addr().unwrap()),
        });
        let base = format!("http://{}", rest.local_addr().unwrap());
        let state = shared.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = rest.accept().await {
                tokio::spawn(serve_rest(state.clone(), stream));
            }
        });
        let state = shared.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = gateway.accept().await {
                tokio::spawn(serve_gateway(state.clone(), stream));
            }
        });

        let bot = Command::new(env!("CARGO_BIN_EXE_graphite-bot"))
            // Away from the repository, so that no developer .env is read.
            .current_dir(std::env::temp_dir())
            .envs(HashMap::from([
                ("DISCORD_TOKEN", "e2e".to_owned()),
                ("DATABASE_URL", url.clone()),
                ("GRAPHITE_E2E_DISCORD", base),
                ("GRAPHITE_IDENTITY_HMAC_KEY_HEX", "ab".repeat(32)),
                ("GRAPHITE_TOS_VERSION", "1".to_owned()),
                ("GRAPHITE_TOS_URL", "https://example.invalid/tos".to_owned()),
                ("GRAPHITE_TOS_SHA256_HEX", "cd".repeat(32)),
                ("GRAPHITE_OPERATOR_IDS", OPERATOR.to_string()),
                ("RUST_LOG", "warn".to_owned()),
            ]))
            .env_remove("GRAPHITE_DEV_GUILD_ID")
            .stdin(Stdio::null())
            .spawn()
            .unwrap();
        let world = Self {
            shared,
            pool: PgPool::connect_lazy(&url).unwrap(),
            bot: Mutex::new(bot),
        };
        // Commands are registered last, once every worker runs.
        tokio::time::timeout(Duration::from_secs(120), async {
            loop {
                let arrived = world.shared.arrived.notified();
                if !world.shared.commands.lock().unwrap().is_empty() {
                    break;
                }
                let _ = tokio::time::timeout(Duration::from_millis(200), arrived).await;
                let exited = world.bot.lock().unwrap().try_wait().unwrap();
                assert!(exited.is_none(), "the bot exited at startup: {exited:?}");
            }
        })
        .await
        .expect("the bot registers its commands");
        Some(world)
    }

    /// The commands the bot registered.
    pub fn commands(&self) -> Vec<Value> {
        self.shared.commands.lock().unwrap().clone()
    }

    fn emit(&self, kind: &str, data: Value) {
        self.shared.events.send((kind.to_owned(), data)).unwrap();
    }

    /// Everything posted after the first `mark` posts.
    pub fn posts_since(&self, mark: usize) -> Vec<Post> {
        self.shared.posts.lock().unwrap()[mark..].to_vec()
    }

    pub fn mark(&self) -> usize {
        self.shared.posts.lock().unwrap().len()
    }

    /// The first post after `mark` that satisfies `wanted`.
    pub async fn wait_for(&self, mark: usize, what: &str, wanted: impl Fn(&Post) -> bool) -> Post {
        let found = tokio::time::timeout(PATIENCE, async {
            loop {
                let arrived = self.shared.arrived.notified();
                if let Some(post) = self.posts_since(mark).into_iter().find(|post| wanted(post)) {
                    return post;
                }
                let _ = tokio::time::timeout(Duration::from_millis(200), arrived).await;
            }
        })
        .await;
        found.unwrap_or_else(|_| {
            panic!(
                "no answer to {what}; the bot posted {:#?}",
                self.posts_since(mark)
            )
        })
    }

    /// Types `text` in a server channel without waiting; returns the message id.
    pub fn type_in(&self, channel: u64, from: u64, text: &str) -> u64 {
        let id = self.shared.snowflake();
        let mut data = message(id, channel, from, text);
        data["guild_id"] = json!(GUILD.to_string());
        data["member"] = member();
        self.emit("MESSAGE_CREATE", data);
        id
    }

    /// Types `text` in a server channel and returns the bot's reply to it.
    pub async fn say_in(&self, channel: u64, from: u64, text: &str) -> String {
        let mark = self.mark();
        let id = self.type_in(channel, from, text);
        self.wait_for(mark, text, |post| post.reply_to == Some(id))
            .await
            .content
    }

    pub async fn say(&self, from: u64, text: &str) -> String {
        self.say_in(CHANNEL, from, text).await
    }

    /// Sends the bot a direct message and returns the next thing it writes to that player.
    pub async fn dm(&self, from: u64, text: &str) -> String {
        let mark = self.mark();
        let data = message(self.shared.snowflake(), from + DM_OFFSET, from, text);
        self.emit("MESSAGE_CREATE", data);
        self.wait_for(mark, text, |post| post.channel == from + DM_OFFSET)
            .await
            .content
    }

    /// Runs a slash command and returns the bot's answer.
    pub async fn slash(&self, from: u64, name: &str, options: Value) -> Post {
        let mark = self.mark();
        let id = self.shared.snowflake();
        let mut who = member();
        who["user"] = user(from);
        self.emit(
            "INTERACTION_CREATE",
            json!({
                "id": id.to_string(), "application_id": BOT.to_string(), "type": 2,
                "data": {"id": "7000", "name": name, "type": 1, "options": options},
                "guild_id": GUILD.to_string(), "channel_id": CHANNEL.to_string(),
                "channel": text_channel(CHANNEL), "member": who, "token": format!("token{id}"),
                "version": 1, "app_permissions": EVERYTHING, "locale": "en-US",
                "guild_locale": "en-US", "entitlements": [],
                "authorizing_integration_owners": {"0": GUILD.to_string()}, "context": 0,
                "attachment_size_limit": 26_214_400,
            }),
        );
        self.wait_for(mark, name, |post| post.interaction == Some(id))
            .await
    }
}

/// The direct-message channel of a player.
#[must_use]
pub const fn dm_channel(user: u64) -> u64 {
    user + DM_OFFSET
}
