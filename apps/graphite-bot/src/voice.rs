//! Voice rooms: who is in them, and playing MP3 clips into one room per server.
//!
//! songbird's driver carries the audio. Joining is a plain gateway message, so songbird's own
//! serenity integration, which needs another serenity version, stays out. Incoming audio is never
//! decoded, stored or looked at.

use std::collections::HashMap;
use std::num::NonZeroU64;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use serenity::all::ShardMessenger;
use songbird::events::{CoreEvent, Event, EventContext, EventHandler};
use songbird::{ConnectionInfo, Driver};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;
use tracing::warn;

/// How long to wait for Discord before asking to join again.
const JOIN_RETRY: Duration = Duration::from_secs(10);

/// One MP3 clip and how long it plays.
#[derive(Clone)]
pub(crate) struct Clip {
    pub(crate) bytes: Arc<[u8]>,
    pub(crate) length: Duration,
}

/// Someone in a voice room.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Seat {
    pub(crate) channel: u64,
    /// Muted by the server, not by themselves.
    pub(crate) muted: bool,
    pub(crate) bot: bool,
}

struct Link {
    channel: u64,
    asked: Instant,
    session: Option<String>,
    server: Option<(String, String)>,
    driver: Arc<Mutex<Driver>>,
    up: Arc<AtomicBool>,
    clips: mpsc::UnboundedSender<Clip>,
}

#[derive(Default)]
struct State {
    me: u64,
    shards: HashMap<u64, ShardMessenger>,
    seats: HashMap<(u64, u64), Seat>,
    links: HashMap<u64, Link>,
}

#[derive(Default)]
pub(crate) struct Hub(Mutex<State>);

struct Watch(Arc<AtomicBool>);

#[serenity::async_trait]
impl EventHandler for Watch {
    async fn act(&self, context: &EventContext<'_>) -> Option<Event> {
        match context {
            EventContext::DriverConnect(_) | EventContext::DriverReconnect(_) => {
                self.0.store(true, Ordering::Relaxed);
            }
            EventContext::DriverDisconnect(_) => self.0.store(false, Ordering::Relaxed),
            _ => {}
        }
        None
    }
}

/// The end-to-end tests have no voice server, so there a joined room counts as connected.
fn silent() -> bool {
    cfg!(feature = "e2e") && std::env::var_os("GRAPHITE_E2E_DISCORD").is_some()
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Hub {
    pub(crate) fn identify(&self, me: u64) {
        lock(&self.0).me = me;
    }

    pub(crate) fn me(&self) -> Option<u64> {
        Some(lock(&self.0).me).filter(|me| *me != 0)
    }

    /// The full list of people in voice rooms, sent whenever the bot (re)connects.
    pub(crate) fn server_seen(
        &self,
        guild: u64,
        shard: ShardMessenger,
        seats: impl Iterator<Item = (u64, Seat)>,
    ) {
        let mut state = lock(&self.0);
        state.seats.retain(|(server, _), _| *server != guild);
        for (user, seat) in seats {
            state.seats.insert((guild, user), seat);
        }
        state.shards.insert(guild, shard);
    }

    /// Records a move, mute or leave and returns the person's previous seat.
    pub(crate) fn moved(
        &self,
        guild: u64,
        user: u64,
        seat: Option<Seat>,
        session: &str,
    ) -> Option<Seat> {
        let mut state = lock(&self.0);
        let before = match seat {
            Some(seat) => state.seats.insert((guild, user), seat),
            None => state.seats.remove(&(guild, user)),
        };
        if user == state.me
            && let Some(link) = state.links.get_mut(&guild)
        {
            if seat.is_some_and(|seat| seat.channel == link.channel) {
                link.session = Some(session.to_owned());
                connect(guild, user, link);
            } else {
                // Kicked out or dragged elsewhere: join again on the next check.
                link.up.store(false, Ordering::Relaxed);
                link.session = None;
            }
        }
        before
    }

    pub(crate) fn server_assigned(&self, guild: u64, token: String, endpoint: Option<String>) {
        let mut state = lock(&self.0);
        let me = state.me;
        if let Some(link) = state.links.get_mut(&guild) {
            // Without an endpoint the old voice server is gone and a new one will be named.
            link.server = endpoint.map(|endpoint| (token, endpoint));
            connect(guild, me, link);
        }
    }

    pub(crate) fn seat(&self, guild: u64, user: u64) -> Option<Seat> {
        lock(&self.0).seats.get(&(guild, user)).copied()
    }

    /// Notes a mute the bot has just made, before Discord reports it back.
    pub(crate) fn set_muted(&self, guild: u64, user: u64, muted: bool) {
        if let Some(seat) = lock(&self.0).seats.get_mut(&(guild, user)) {
            seat.muted = muted;
        }
    }

    /// The people, not bots, in one room.
    pub(crate) fn people(&self, guild: u64, channel: u64) -> Vec<(u64, Seat)> {
        lock(&self.0)
            .seats
            .iter()
            .filter(|((server, _), seat)| *server == guild && seat.channel == channel && !seat.bot)
            .map(|((_, user), seat)| (*user, *seat))
            .collect()
    }

    /// Keeps the bot in `channel`; `true` once it can be heard there.
    pub(crate) fn ensure(&self, guild: u64, channel: u64) -> bool {
        let mut state = lock(&self.0);
        let here = state
            .seats
            .get(&(guild, state.me))
            .is_some_and(|seat| seat.channel == channel);
        if let Some(link) = state.links.get(&guild)
            && link.channel == channel
        {
            if here && link.up.load(Ordering::Relaxed) {
                return true;
            }
            if link.asked.elapsed() < JOIN_RETRY {
                return false;
            }
        }
        let Some(shard) = state.shards.get(&guild).cloned() else {
            return false;
        };
        state.links.insert(guild, open_link(channel));
        if here {
            // Discord names a voice server only for a new join.
            voice_state(&shard, guild, None);
        }
        voice_state(&shard, guild, Some(channel));
        false
    }

    pub(crate) fn play(&self, guild: u64, clip: Clip) {
        if let Some(link) = lock(&self.0).links.get(&guild)
            && link.up.load(Ordering::Relaxed)
        {
            // The player only stops when its link is dropped.
            let _ = link.clips.send(clip);
        }
    }

    pub(crate) fn leave(&self, guild: u64) {
        let mut state = lock(&self.0);
        if let Some(link) = state.links.remove(&guild) {
            lock(&link.driver).leave();
            if let Some(shard) = state.shards.get(&guild) {
                voice_state(shard, guild, None);
            }
        }
    }
}

fn voice_state(shard: &ShardMessenger, guild: u64, channel: Option<u64>) {
    let channel = channel.map_or("null".to_owned(), |channel| format!("\"{channel}\""));
    shard.websocket_message(Message::text(format!(
        r#"{{"op":4,"d":{{"guild_id":"{guild}","channel_id":{channel},"self_mute":false,"self_deaf":true}}}}"#
    )));
}

fn open_link(channel: u64) -> Link {
    let up = Arc::new(AtomicBool::new(false));
    let mut driver = Driver::default();
    for event in [
        CoreEvent::DriverConnect,
        CoreEvent::DriverReconnect,
        CoreEvent::DriverDisconnect,
    ] {
        driver.add_global_event(event.into(), Watch(up.clone()));
    }
    let driver = Arc::new(Mutex::new(driver));
    let (clips, mut waiting) = mpsc::unbounded_channel::<Clip>();
    let player = driver.clone();
    tokio::spawn(async move {
        while let Some(clip) = waiting.recv().await {
            let _ = lock(&player).play_input(clip.bytes.into());
            tokio::time::sleep(clip.length + Duration::from_millis(250)).await;
        }
    });
    Link {
        channel,
        asked: Instant::now(),
        session: None,
        server: None,
        driver,
        up,
        clips,
    }
}

/// Starts the audio connection once Discord has named both the session and the server.
fn connect(guild: u64, me: u64, link: &mut Link) {
    if link.session.is_none() || link.server.is_none() {
        return;
    }
    if silent() {
        link.up.store(true, Ordering::Relaxed);
        return;
    }
    let (Some(guild_id), Some(user_id), Some(channel)) = (
        NonZeroU64::new(guild),
        NonZeroU64::new(me),
        NonZeroU64::new(link.channel),
    ) else {
        return;
    };
    let (Some(session_id), Some((token, endpoint))) = (link.session.clone(), link.server.take())
    else {
        return;
    };
    let joined = lock(&link.driver).connect(ConnectionInfo {
        channel_id: channel.into(),
        endpoint,
        guild_id: guild_id.into(),
        session_id,
        token,
        user_id: user_id.into(),
    });
    let up = link.up.clone();
    tokio::spawn(async move {
        match joined.await {
            Ok(()) => up.store(true, Ordering::Relaxed),
            Err(error) => warn!(%error, "could not connect to a voice room"),
        }
    });
}

#[cfg(test)]
mod tests {
    use songbird::input::Input;
    use songbird::input::codecs::{get_codec_registry, get_probe};

    /// The feature flags really include an MP3 decoder.
    #[tokio::test]
    async fn a_narration_clip_can_be_decoded() {
        let mut clip = Vec::new();
        for _ in 0..20 {
            clip.extend_from_slice(&[0xFF, 0xFB, 0x90, 0x00]);
            clip.resize(clip.len() + 413, 0);
        }
        let input = Input::from(clip)
            .make_playable_async(get_codec_registry(), get_probe())
            .await
            .unwrap();
        assert!(input.is_playable());
    }
}
