//! A local stand-in for Discord's REST API and gateway, and the real bot binary running against
//! it with a database of its own (the bot's sweepers are global, so it cannot share one).
//!
//! Ported from the owner's Serenya-Bot benchmark server. It answers what the bot asks and records
//! what the bot sends; it does not check permissions, rate limits or message limits other than
//! the 2000-character one, so a green run is not a real Discord smoke test.

// Each test binary uses its own part of this module.
#![allow(dead_code)]

use std::collections::HashMap;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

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
pub const VOICE: u64 = 100_000_000_000_006_000;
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
    pub components: Value,
    pub allowed_mentions: Value,
    /// PNG files sent with it.
    pub pictures: u64,
}

/// Everything a person reads: the text, then each embed. Refuses what Discord refuses.
fn visible(data: &Value) -> Option<String> {
    let mut parts = Vec::new();
    let mut part = |value: &Value, limit: usize| {
        let text = value.as_str().unwrap_or("");
        if !text.is_empty() {
            parts.push(text.to_owned());
        }
        text.chars().count() <= limit
    };
    let mut fits = part(&data["content"], 2_000);
    for embed in data["embeds"].as_array().into_iter().flatten() {
        fits &= part(&embed["title"], 256);
        fits &= part(&embed["description"], 4_096);
    }
    (fits && !parts.is_empty()).then(|| parts.join("\n"))
}

/// How the bot answered a request of a load test.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Outcome {
    Answered,
    /// The bot said it was too busy.
    Refused,
    Failed,
}

/// A REST call the bot made.
#[derive(Clone, Debug)]
pub struct Call {
    pub method: String,
    pub path: String,
    pub body: Value,
}

struct Shared {
    calls: Mutex<Vec<Call>>,
    /// Who sits in which voice room, and whether the server muted them.
    voice: Mutex<HashMap<u64, (u64, bool)>>,
    /// Joining a voice room is ignored, as when Discord's voice servers are down.
    voice_down: AtomicBool,
    audit: Mutex<Vec<Value>>,
    posts: Mutex<Vec<Post>>,
    commands: Mutex<Vec<Value>>,
    reactions: Mutex<Vec<(u64, String)>>,
    /// Whether channels refuse files, as without the Attach Files permission.
    no_files: AtomicBool,
    /// Load tests: keep only when each request was answered, and how.
    lean: AtomicBool,
    answers: Mutex<HashMap<u64, (Instant, Outcome)>>,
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
            "colors": {"primary_color": 0, "secondary_color": null, "tertiary_color": null},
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

/// A short MP3 of ten silent frames.
fn clip() -> Vec<u8> {
    let mut clip = Vec::new();
    for _ in 0..10 {
        clip.extend_from_slice(&[0xFF, 0xFB, 0x90, 0x00]);
        clip.resize(clip.len() + 413, 0);
    }
    clip
}

/// A message sent with files: its JSON part, with the number of PNG files as `pictures`.
fn form(body: &[u8]) -> Value {
    let find = |from: usize, what: &[u8]| {
        body[from..]
            .windows(what.len())
            .position(|window| window == what)
            .map(|at| from + at)
    };
    let part = || {
        let name = find(0, b"name=\"payload_json\"")?;
        let start = find(name, b"\r\n\r\n")? + 4;
        serde_json::from_slice(&body[start..find(start, b"\r\n--")?]).ok()
    };
    let mut data: Value = part().unwrap_or(Value::Null);
    if data.is_object() {
        let files = body
            .windows(8)
            .filter(|window| *window == b"\x89PNG\r\n\x1a\n")
            .count();
        data["pictures"] = json!(files);
    }
    data
}

fn voice_state(user: u64, channel: Option<u64>, mute: bool) -> Value {
    json!({
        "guild_id": GUILD.to_string(), "channel_id": channel.map(|id| id.to_string()),
        "user_id": user.to_string(), "member": full_member(user), "session_id": "voice",
        "deaf": false, "mute": mute, "self_deaf": false, "self_mute": false, "self_video": false,
        "suppress": false, "request_to_speak_timestamp": null,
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
        let body: Value = serde_json::from_slice(&body).unwrap_or_else(|_| form(&body));
        if target.starts_with("/translate_tts") {
            let clip = clip();
            let head = format!("HTTP/1.1 200 X\r\nContent-Length: {}\r\n\r\n", clip.len());
            stream.write_all(head.as_bytes()).await?;
            stream.write_all(&clip).await?;
            continue;
        }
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
    if method != "GET" && !shared.lean.load(Ordering::Relaxed) {
        shared.calls.lock().unwrap().push(Call {
            method: method.to_owned(),
            path: path.to_owned(),
            body: body.clone(),
        });
        shared.arrived.notify_waiters();
    }
    match (method, parts.as_slice()) {
        ("GET", ["guilds", _]) => (200, guild()),
        ("GET", ["guilds", _, "audit-logs"]) => (
            200,
            json!({
                "audit_log_entries": *shared.audit.lock().unwrap(), "users": [], "webhooks": [],
                "integrations": [], "threads": [], "application_commands": [],
                "auto_moderation_rules": [], "guild_scheduled_events": [],
            }),
        ),
        ("PATCH", ["guilds", _, "members", _]) => {
            if let Some(mute) = body["mute"].as_bool() {
                // Discord changes a mute only for people in a voice room.
                if !shared.set_mute(number(3), mute) {
                    return (400, json!({"code": 40032, "message": "Not in voice"}));
                }
            }
            (200, full_member(number(3)))
        }
        ("POST", ["guilds", _, "channels"] | ["channels", _, "threads"]) => {
            let mut channel = text_channel(shared.snowflake());
            channel["type"] = body["type"].clone();
            channel["name"] = body["name"].clone();
            (201, channel)
        }
        ("PATCH" | "DELETE", ["channels", _]) => (200, text_channel(number(1))),
        ("PATCH", ["channels", _, "messages", _]) => (
            200,
            message(
                number(3),
                number(1),
                BOT,
                body["content"].as_str().unwrap_or(""),
            ),
        ),
        ("PUT" | "DELETE", ["channels", _, "thread-members", _])
        | ("DELETE", ["channels", _, "messages", _])
        | ("POST", ["channels", _, "messages", "bulk-delete"]) => (204, Value::Null),
        // The answer to a deferred interaction; its token names the interaction.
        ("PATCH", ["webhooks", _, token, "messages", "@original"]) => {
            let content = visible(body).unwrap_or_default();
            let content = content.as_str();
            shared.record(Post {
                channel: CHANNEL,
                content: content.to_owned(),
                embeds: body["embeds"].clone(),
                reply_to: None,
                interaction: token.strip_prefix("token").and_then(|id| id.parse().ok()),
                ephemeral: true,
                components: body["components"].clone(),
                allowed_mentions: body["allowed_mentions"].clone(),
                pictures: body["pictures"].as_u64().unwrap_or(0),
            });
            (200, message(shared.snowflake(), CHANNEL, BOT, content))
        }
        ("POST", ["interactions", _, _, "callback"]) if body["type"] == 5 => (204, Value::Null),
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
            let Some(content) = visible(data) else {
                return (
                    400,
                    json!({"code": 50035, "message": "Invalid Form Body", "errors": {}}),
                );
            };
            shared.record(Post {
                channel: CHANNEL,
                content,
                embeds: data["embeds"].clone(),
                reply_to: None,
                interaction: Some(number(1)),
                ephemeral: data["flags"].as_u64().unwrap_or(0) & 64 != 0,
                components: data["components"].clone(),
                allowed_mentions: data["allowed_mentions"].clone(),
                pictures: body["pictures"].as_u64().unwrap_or(0),
            });
            (204, Value::Null)
        }
        ("POST", ["channels", _, "messages"])
            if body["pictures"].as_u64() > Some(0) && shared.no_files.load(Ordering::Relaxed) =>
        {
            (
                403,
                json!({"code": 50013, "message": "Missing Permissions"}),
            )
        }
        ("POST", ["channels", _, "messages"]) => {
            // Discord refuses these, and a bot that ignores the error would look silent.
            let Some(content) = visible(body) else {
                return (
                    400,
                    json!({"code": 50035, "message": "Invalid Form Body", "errors": {}}),
                );
            };
            let content = content.as_str();
            shared.record(Post {
                channel: number(1),
                content: content.to_owned(),
                embeds: body["embeds"].clone(),
                reply_to: id_of(&body["message_reference"]["message_id"]),
                interaction: None,
                ephemeral: false,
                components: body["components"].clone(),
                allowed_mentions: body["allowed_mentions"].clone(),
                pictures: body["pictures"].as_u64().unwrap_or(0),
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
    fn emit(&self, kind: &str, data: Value) {
        // Nobody listens while the bot restarts; what is sent then is lost, as on Discord.
        let _ = self.events.send((kind.to_owned(), data));
    }

    fn set_mute(&self, user: u64, mute: bool) -> bool {
        let mut voice = self.voice.lock().unwrap();
        let Some(seat) = voice.get_mut(&user) else {
            return false;
        };
        seat.1 = mute;
        self.emit("VOICE_STATE_UPDATE", voice_state(user, Some(seat.0), mute));
        true
    }

    fn record(&self, post: Post) {
        if self.lean.load(Ordering::Relaxed) {
            if let Some(id) = post.reply_to.or(post.interaction) {
                let outcome = if post.content.contains("Internal error") {
                    Outcome::Failed
                } else if post.content.contains("very busy right now") {
                    Outcome::Refused
                } else {
                    Outcome::Answered
                };
                let mut answers = self.answers.lock().unwrap();
                answers.entry(id).or_insert((Instant::now(), outcome));
            }
            return;
        }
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
                    // The bot joins or leaves a voice room.
                    Some(4) if !shared.voice_down.load(Ordering::Relaxed) => {
                        let channel = id_of(&packet["d"]["channel_id"]);
                        shared.emit("VOICE_STATE_UPDATE", voice_state(BOT, channel, false));
                        if channel.is_some() {
                            shared.emit(
                                "VOICE_SERVER_UPDATE",
                                json!({"token": "voice", "guild_id": GUILD.to_string(),
                                    "endpoint": "127.0.0.1:9"}),
                            );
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
    base: String,
    url: String,
    connections: u32,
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

/// The real bot binary, pointed at the stand-in.
fn spawn_bot(base: &str, url: &str, connections: u32) -> Child {
    Command::new(env!("CARGO_BIN_EXE_graphite-bot"))
        // Away from the repository, so that no developer .env is read.
        .current_dir(std::env::temp_dir())
        .envs(HashMap::from([
            ("DISCORD_TOKEN", "e2e".to_owned()),
            ("DATABASE_URL", url.to_owned()),
            ("GRAPHITE_E2E_DISCORD", base.to_owned()),
            ("GRAPHITE_IDENTITY_HMAC_KEY_HEX", "ab".repeat(32)),
            ("GRAPHITE_TOS_VERSION", "1".to_owned()),
            ("GRAPHITE_TOS_URL", "https://example.invalid/tos".to_owned()),
            ("GRAPHITE_TOS_SHA256_HEX", "cd".repeat(32)),
            ("GRAPHITE_OPERATOR_IDS", OPERATOR.to_string()),
            (
                "GRAPHITE_VERIFY_URL",
                "https://verify.example.com/".to_owned(),
            ),
            (
                "GRAPHITE_TTS_CACHE",
                std::env::temp_dir()
                    .join("graphite-e2e-tts")
                    .to_string_lossy()
                    .into_owned(),
            ),
            ("RUST_LOG", "warn".to_owned()),
            ("GRAPHITE_DB_MAX_CONNECTIONS", connections.to_string()),
        ]))
        .env_remove("GRAPHITE_DEV_GUILD_ID")
        .stdin(Stdio::null())
        .spawn()
        .unwrap()
}

impl World {
    /// Starts everything, or returns `None` when no test database is configured. The bot gets a
    /// single database connection, so that code asking for a second one while it holds the first
    /// fails here, rather than blocking the whole bot on a busy evening.
    pub async fn start(name: &str) -> Option<Self> {
        Self::start_with(name, 1).await
    }

    pub async fn start_with(name: &str, connections: u32) -> Option<Self> {
        Self::start_through(name, connections, str::to_owned).await
    }

    /// The bot reaches the database at the address `route` makes of the real one.
    pub async fn start_through(
        name: &str,
        connections: u32,
        route: impl FnOnce(&str) -> String,
    ) -> Option<Self> {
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
            calls: Mutex::default(),
            voice: Mutex::default(),
            voice_down: AtomicBool::new(false),
            audit: Mutex::default(),
            posts: Mutex::default(),
            commands: Mutex::default(),
            reactions: Mutex::default(),
            no_files: AtomicBool::new(false),
            lean: AtomicBool::new(false),
            answers: Mutex::default(),
            arrived: Notify::new(),
            events: broadcast::channel(65_536).0,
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

        let pool = PgPool::connect_lazy(&format!("{url}?application_name=graphite-test")).unwrap();
        let url = route(&url);
        let world = Self {
            shared,
            pool,
            bot: Mutex::new(spawn_bot(&base, &url, connections)),
            base,
            url,
            connections,
        };
        world.ready().await;
        Some(world)
    }

    /// Kills the bot without warning and starts it again on the same database.
    pub async fn restart(&self) {
        {
            let mut bot = self.bot.lock().unwrap();
            bot.kill().unwrap();
            bot.wait().unwrap();
            self.shared.commands.lock().unwrap().clear();
            *bot = spawn_bot(&self.base, &self.url, self.connections);
        }
        self.ready().await;
    }

    async fn ready(&self) {
        let world = self;
        let mut starts = 0;
        // Commands are registered last, once every worker runs.
        tokio::time::timeout(Duration::from_secs(120), async {
            loop {
                let arrived = world.shared.arrived.notified();
                if !world.shared.commands.lock().unwrap().is_empty() {
                    break;
                }
                let _ = tokio::time::timeout(Duration::from_millis(200), arrived).await;
                let exited = world.bot.lock().unwrap().try_wait().unwrap();
                if exited.is_some() {
                    // A database that fails during the start ends the bot; a supervisor tries again.
                    // Without injected faults, the bot must start at once.
                    let faults = std::env::var("GRAPHITE_SIM_FAULTS").is_ok_and(|on| on == "1");
                    starts += 1;
                    assert!(
                        faults && starts < 5,
                        "the bot keeps exiting at startup: {exited:?}"
                    );
                    *world.bot.lock().unwrap() =
                        spawn_bot(&world.base, &world.url, world.connections);
                }
            }
        })
        .await
        .expect("the bot registers its commands");
    }

    /// The commands the bot registered.
    pub fn commands(&self) -> Vec<Value> {
        self.shared.commands.lock().unwrap().clone()
    }

    fn emit(&self, kind: &str, data: Value) {
        self.shared.emit(kind, data);
    }

    /// Someone joins, changes or leaves a voice room.
    pub fn sit(&self, user: u64, channel: Option<u64>) {
        let mut voice = self.shared.voice.lock().unwrap();
        let mute = voice.get(&user).is_some_and(|seat| seat.1);
        match channel {
            Some(channel) => voice.insert(user, (channel, mute)),
            None => voice.remove(&user),
        };
        self.emit("VOICE_STATE_UPDATE", voice_state(user, channel, mute));
    }

    /// A moderator lifts a server mute; Discord notes it in the audit log.
    pub fn unmute_by(&self, moderator: u64, user: u64) {
        let id = self.shared.snowflake();
        self.shared.audit.lock().unwrap().push(json!({
            "id": id.to_string(), "action_type": 24, "user_id": moderator.to_string(),
            "target_id": user.to_string(),
            "changes": [{"key": "mute", "old_value": true, "new_value": false}],
        }));
        assert!(self.shared.set_mute(user, false));
    }

    pub fn is_muted(&self, user: u64) -> bool {
        self.shared.voice.lock().unwrap()[&user].1
    }

    /// Drops the bot out of its voice room and keeps it out, or lets it join again.
    pub fn voice_down(&self, down: bool) {
        self.shared.voice_down.store(down, Ordering::Relaxed);
        if down {
            self.emit("VOICE_STATE_UPDATE", voice_state(BOT, None, false));
        }
    }

    /// Every changing REST call so far.
    pub fn calls(&self) -> Vec<Call> {
        self.shared.calls.lock().unwrap().clone()
    }

    /// Waits until `check` holds.
    pub async fn until(&self, what: &str, check: impl Fn() -> bool) {
        let done = tokio::time::timeout(PATIENCE * 2, async {
            while !check() {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        });
        assert!(
            done.await.is_ok(),
            "{what} never happened: {:#?}",
            self.calls()
        );
    }

    /// Presses a button, or picks `values` in a menu, and returns the bot's answer.
    pub async fn click(&self, from: u64, channel: u64, custom_id: &str, values: &[&str]) -> Post {
        let mark = self.mark();
        let id = self.tap(from, channel, custom_id, values);
        self.wait_for(mark, custom_id, |post| post.interaction == Some(id))
            .await
    }

    /// Presses a button without waiting; returns the interaction id.
    pub fn tap(&self, from: u64, channel: u64, custom_id: &str, values: &[&str]) -> u64 {
        let id = self.shared.snowflake();
        let mut who = member();
        who["user"] = user(from);
        let kind = if values.is_empty() { 2 } else { 3 };
        self.emit(
            "INTERACTION_CREATE",
            json!({
                "id": id.to_string(), "application_id": BOT.to_string(), "type": 3,
                "data": {"custom_id": custom_id, "component_type": kind, "values": values},
                "guild_id": GUILD.to_string(), "channel_id": channel.to_string(),
                "channel": text_channel(channel), "member": who, "token": format!("token{id}"),
                "message": message(self.shared.snowflake(), channel, BOT, "board"),
                "version": 1, "app_permissions": EVERYTHING, "locale": "en-US",
                "guild_locale": "en-US", "entitlements": [],
                "authorizing_integration_owners": {"0": GUILD.to_string()}, "context": 0,
                "attachment_size_limit": 26_214_400,
            }),
        );
        id
    }

    /// Uses the button with this label under an answer.
    pub async fn press(&self, from: u64, post: &Post, label: &str) -> Post {
        let id = post.components[0]["components"]
            .as_array()
            .and_then(|buttons| buttons.iter().find(|button| button["label"] == label))
            .and_then(|button| button["custom_id"].as_str())
            .unwrap_or_else(|| panic!("no button {label} under {post:#?}"));
        self.click(from, post.channel, id, &[]).await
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
        self.deliver(id, channel, from, text);
        id
    }

    /// Delivers one message event; Discord may deliver the same id again.
    pub fn deliver(&self, id: u64, channel: u64, from: u64, text: &str) {
        let mut data = message(id, channel, from, text);
        data["guild_id"] = json!(GUILD.to_string());
        data["member"] = member();
        self.emit("MESSAGE_CREATE", data);
    }

    /// The bot's answer to a message, or `None` when none comes in time.
    pub async fn answer(&self, mark: usize, id: u64) -> Option<Post> {
        tokio::time::timeout(PATIENCE, async {
            loop {
                let arrived = self.shared.arrived.notified();
                let found = self.shared.posts.lock().unwrap()[mark..]
                    .iter()
                    .find(|post| post.reply_to == Some(id))
                    .cloned();
                if let Some(post) = found {
                    return post;
                }
                let _ = tokio::time::timeout(Duration::from_millis(200), arrived).await;
            }
        })
        .await
        .ok()
    }

    /// Types `text` in a server channel and returns the bot's reply to it.
    pub async fn say_in(&self, channel: u64, from: u64, text: &str) -> String {
        let mark = self.mark();
        let id = self.type_in(channel, from, text);
        self.wait_for(mark, text, |post| post.reply_to == Some(id))
            .await
            .content
    }

    /// Like `say`, with everything that came with the answer.
    pub async fn say_post(&self, from: u64, text: &str) -> Post {
        let mark = self.mark();
        let id = self.type_in(CHANNEL, from, text);
        self.wait_for(mark, text, |post| post.reply_to == Some(id))
            .await
    }

    /// From now on, only `take_answers` knows what the bot sent.
    pub fn go_lean(&self) {
        self.shared.lean.store(true, Ordering::Relaxed);
    }

    /// When each request was answered since the last call, and how.
    pub fn take_answers(&self) -> HashMap<u64, (Instant, Outcome)> {
        std::mem::take(&mut *self.shared.answers.lock().unwrap())
    }

    pub fn bot_id(&self) -> u32 {
        self.bot.lock().unwrap().id()
    }

    /// Asks the bot to stop, as a service manager does, and waits for it.
    #[cfg(unix)]
    pub async fn stop_politely(&self) -> Option<std::process::ExitStatus> {
        let id = self.bot_id().to_string();
        assert!(Command::new("kill").arg(id).status().unwrap().success());
        for _ in 0..200 {
            if let Some(status) = self.bot.lock().unwrap().try_wait().unwrap() {
                return Some(status);
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        None
    }

    pub fn bot_running(&self) -> bool {
        self.bot.lock().unwrap().try_wait().unwrap().is_none()
    }

    pub fn refuse_files(&self, refuse: bool) {
        self.shared.no_files.store(refuse, Ordering::Relaxed);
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

    /// Like `dm`, but an answer that never comes is an empty string.
    pub async fn try_dm(&self, from: u64, text: &str) -> String {
        let mark = self.mark();
        self.dm_quietly(from, text);
        let deadline = tokio::time::Instant::now() + PATIENCE;
        while tokio::time::Instant::now() < deadline {
            let arrived = self.shared.arrived.notified();
            let channel = from + DM_OFFSET;
            if let Some(post) = self
                .posts_since(mark)
                .into_iter()
                .find(|post| post.channel == channel)
            {
                return post.content;
            }
            let _ = tokio::time::timeout(Duration::from_millis(200), arrived).await;
        }
        String::new()
    }

    /// Sends the bot a direct message without waiting for anything.
    pub fn dm_quietly(&self, from: u64, text: &str) -> u64 {
        let id = self.shared.snowflake();
        self.emit("MESSAGE_CREATE", message(id, from + DM_OFFSET, from, text));
        id
    }

    /// Runs a slash command and returns the bot's answer.
    pub async fn slash(&self, from: u64, name: &str, options: Value) -> Post {
        let mark = self.mark();
        let id = self.slash_quietly(from, name, &options);
        self.wait_for(mark, name, |post| post.interaction == Some(id))
            .await
    }

    /// The answer to an interaction, or `None` when none comes in time.
    pub async fn answered(&self, mark: usize, id: u64) -> Option<Post> {
        let deadline = tokio::time::Instant::now() + PATIENCE;
        while tokio::time::Instant::now() < deadline {
            let arrived = self.shared.arrived.notified();
            let found = self.shared.posts.lock().unwrap()[mark..]
                .iter()
                .find(|post| post.interaction == Some(id))
                .cloned();
            if found.is_some() {
                return found;
            }
            let _ = tokio::time::timeout(Duration::from_millis(200), arrived).await;
        }
        None
    }

    /// Runs a slash command without waiting; returns the interaction id.
    pub fn slash_quietly(&self, from: u64, name: &str, options: &Value) -> u64 {
        self.slash_in(CHANNEL, from, name, options)
    }

    pub fn slash_in(&self, channel: u64, from: u64, name: &str, options: &Value) -> u64 {
        let id = self.shared.snowflake();
        let mut who = member();
        who["user"] = user(from);
        self.emit(
            "INTERACTION_CREATE",
            json!({
                "id": id.to_string(), "application_id": BOT.to_string(), "type": 2,
                "data": {"id": "7000", "name": name, "type": 1, "options": options},
                "guild_id": GUILD.to_string(), "channel_id": channel.to_string(),
                "channel": text_channel(channel), "member": who, "token": format!("token{id}"),
                "version": 1, "app_permissions": EVERYTHING, "locale": "en-US",
                "guild_locale": "en-US", "entitlements": [],
                "authorizing_integration_owners": {"0": GUILD.to_string()}, "context": 0,
                "attachment_size_limit": 26_214_400,
            }),
        );
        id
    }
}

/// The direct-message channel of a player.
#[must_use]
pub const fn dm_channel(user: u64) -> u64 {
    user + DM_OFFSET
}
