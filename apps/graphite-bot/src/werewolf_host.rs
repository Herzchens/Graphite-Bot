//! Runs Voice Werewolf tables on Discord (Spec §93.19): the narrator's voice, who is muted, the
//! game thread, the Wolves' private channel and the buttons.
//!
//! The database says what should be true ([`WerewolfTable`]); [`Host::reconcile`] compares that
//! with Discord every second and repairs the difference. A restart or a failed call is therefore
//! caught up on by the next check.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use graphite_services::werewolf_narration::{
    ClipError, Cue, DirStore, MAX_CLIP_BYTES, VoicePack, all_cues, cue_for, resolve_clip,
    validate_mp3,
};
use graphite_services::{
    BombError, WerewolfCard, WerewolfEvent, WerewolfPhase, WerewolfRole, WerewolfTable,
    WerewolfTableState,
};
use graphite_store::PgStore;
use serenity::all::{
    ButtonStyle, ChannelId, ChannelType, CreateActionRow, CreateAllowedMentions, CreateButton,
    CreateChannel, CreateMessage, CreateSelectMenu, CreateSelectMenuKind, CreateSelectMenuOption,
    CreateThread, EditMember, EditMessage, EditThread, GuildId, MessageId, PermissionOverwrite,
    PermissionOverwriteType, Permissions, RoleId, Timestamp, UserId,
    audit_log::{Action, Change, MemberAction},
};
use serenity::http::Http;
use tokio::sync::Notify;
use tracing::{info, warn};
use uuid::Uuid;

use crate::overload::limited;
use crate::voice::{Clip, Hub, Seat};

/// A silent narrator pauses the game this soon, and plays on in text this much later. PROPOSED.
const PAUSE_AFTER: Duration = Duration::from_secs(5);
const TEXT_ONLY_AFTER: Duration = Duration::from_secs(60);
/// The room stays this long after the last word, and a temporary room while people talk in it.
const CLOSE_AFTER: Duration = Duration::from_secs(15);
const CLOSE_TEMPORARY_AFTER: Duration = Duration::from_secs(300);
const CLIP_RETRY: Duration = Duration::from_secs(30);

pub(crate) const FAIR_PLAY: &str = "Vui lòng làm một người chơi văn minh.\nCố ý sử dụng quyền Discord để xem thông tin bí mật, phá mute hoặc can thiệp ván chơi có thể dẫn tới hạn chế hoặc ban tài khoản Graphite.";

const REPORTS: [(&str, &str); 6] = [
    ("spoiling", "Tiết lộ thông tin"),
    ("secret_access_abuse", "Lạm dụng quyền xem bí mật"),
    ("voice_interference", "Phá rối phòng thoại"),
    ("moderator_abuse", "Mod lạm quyền"),
    ("harassment", "Quấy rối"),
    ("other", "Khác"),
];

/// What this process knows about a table beyond the database.
#[derive(Default)]
struct Run {
    /// The phase the board message shows, and its text.
    board: Option<(String, String)>,
    locked: Option<bool>,
    silent_since: Option<Instant>,
    text_only: bool,
    finished: Option<Instant>,
}

pub(crate) struct Host {
    pub(crate) hub: Hub,
    pub(crate) wake: Notify,
    db: PgStore,
    web: reqwest::Client,
    pack: Option<VoicePack>,
    store: DirStore,
    clips: Mutex<HashMap<String, Clip>>,
    /// The tables as of the last check, by server.
    tables: Mutex<HashMap<u64, WerewolfTable>>,
    names: Mutex<HashMap<u64, String>>,
    /// Audit log entries already counted.
    seen: Mutex<HashSet<u64>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A folder from the environment; an empty value counts as unset.
fn folder(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

fn mentions(ids: &[u64]) -> String {
    let ids: Vec<String> = ids.iter().map(|id| format!("<@{id}>")).collect();
    ids.join(", ")
}

impl Host {
    pub(crate) fn new(db: PgStore) -> Self {
        let pack = folder("GRAPHITE_WEREWOLF_VOICE_PACK").and_then(|dir| {
            VoicePack::load_dir(&dir)
                .inspect_err(|error| warn!(%error, "the voice pack is ignored"))
                .ok()
        });
        let store = folder("GRAPHITE_TTS_CACHE").unwrap_or_else(|| PathBuf::from("tts-cache"));
        Self {
            hub: Hub::default(),
            wake: Notify::new(),
            db,
            web: reqwest::Client::new(),
            pack,
            store: DirStore::new(store),
            clips: Mutex::default(),
            tables: Mutex::default(),
            names: Mutex::default(),
            seen: Mutex::default(),
        }
    }

    pub(crate) fn table(&self, guild: u64) -> Option<WerewolfTable> {
        lock(&self.tables).get(&guild).cloned()
    }

    /// The running table whose thread or Wolf channel this is.
    pub(crate) fn table_in(&self, channel: u64) -> Option<WerewolfTable> {
        lock(&self.tables)
            .values()
            .find(|table| table.thread == channel || table.wolf_channel == Some(channel))
            .cloned()
    }

    pub(crate) fn remember_name(&self, user: u64, name: &str) {
        let mut names = lock(&self.names);
        if names.len() > 50_000 {
            names.clear();
        }
        names.insert(user, name.to_owned());
    }

    fn name(&self, user: u64) -> String {
        lock(&self.names)
            .get(&user)
            .cloned()
            .unwrap_or_else(|| "người chơi".to_owned())
    }

    /// Fetches every narration clip that is still missing; game text is always posted as well, so
    /// a missing clip costs the voice and never a role's turn.
    async fn load_clips(&self) {
        for cue in all_cues() {
            let text = cue.text("vi");
            if lock(&self.clips).contains_key(&text) {
                continue;
            }
            let fetched = resolve_clip(
                cue,
                "vi",
                self.pack.as_ref(),
                &self.store,
                async |url: String| self.fetch(url).await,
            )
            .await;
            let clip = fetched.and_then(|(bytes, _)| {
                let length = Duration::from_millis(validate_mp3(&bytes)?.duration_ms);
                Ok(Clip {
                    bytes: bytes.into(),
                    length,
                })
            });
            match clip {
                Ok(clip) => {
                    lock(&self.clips).insert(text, clip);
                }
                Err(error) => {
                    warn!(%error, cue = cue.key(), "a narration clip is missing");
                    return;
                }
            }
        }
    }

    async fn fetch(&self, url: String) -> Result<Vec<u8>, ClipError> {
        #[cfg(feature = "e2e")]
        let url = match std::env::var("GRAPHITE_E2E_DISCORD") {
            Ok(base) => url.replacen("https://translate.google.com", &base, 1),
            Err(_) => url,
        };
        let mut answer = self
            .web
            .get(url)
            .timeout(Duration::from_secs(10))
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|_| ClipError::Fetch)?;
        let mut bytes = Vec::new();
        while let Some(chunk) = answer.chunk().await.map_err(|_| ClipError::Fetch)? {
            bytes.extend_from_slice(&chunk);
            if bytes.len() > MAX_CLIP_BYTES {
                return Err(ClipError::TooLarge);
            }
        }
        Ok(bytes)
    }

    fn speak(&self, guild: u64, cue: Cue) {
        let clip = lock(&self.clips).get(&cue.text("vi")).cloned();
        if let Some(clip) = clip {
            self.hub.play(guild, clip);
        }
    }

    /// Posts game events to the table's thread and speaks them.
    pub(crate) async fn narrate(&self, http: &Http, thread: u64, events: &[WerewolfEvent]) {
        let guild = self.table_in(thread).map(|table| table.guild);
        for event in events {
            if let (Some(guild), Some(cue)) = (guild, cue_for(event)) {
                self.speak(guild, cue);
            }
            if let Some(text) = render_event(event) {
                say(http, thread, &text, Vec::new(), &[]).await;
            }
        }
        self.wake.notify_one();
    }

    /// Checks every table once a second, or at once after something changed.
    pub(crate) async fn run(self: Arc<Self>, http: Arc<Http>) {
        let mut runs: HashMap<Uuid, Run> = HashMap::new();
        let mut clips_tried: Option<Instant> = None;
        loop {
            let _ = tokio::time::timeout(Duration::from_secs(1), self.wake.notified()).await;
            let mut read = None;
            limited("the Werewolf tables", async {
                read = Some(graphite_services::werewolf_tables_v1(self.db.pool()).await);
            })
            .await;
            let tables = match read {
                Some(Ok(tables)) => tables,
                Some(Err(error)) => {
                    warn!(%error, "could not read the Werewolf tables");
                    continue;
                }
                None => continue,
            };
            *lock(&self.tables) = tables
                .iter()
                .map(|table| (table.guild, table.clone()))
                .collect();
            if !tables.is_empty()
                && clips_tried.is_none_or(|tried| tried.elapsed() > CLIP_RETRY)
                && lock(&self.clips).len() < all_cues().len()
            {
                clips_tried = Some(Instant::now());
                let host = self.clone();
                tokio::spawn(async move { host.load_clips().await });
            }
            let mut checks = tokio::task::JoinSet::new();
            for table in tables {
                let mut run = runs.remove(&table.match_id).unwrap_or_default();
                let (host, http) = (self.clone(), http.clone());
                checks.spawn(async move {
                    limited("a Werewolf table", host.reconcile(&http, &table, &mut run)).await;
                    (table.match_id, run)
                });
            }
            runs.clear();
            while let Some(done) = checks.join_next().await {
                match done {
                    Ok((id, run)) => {
                        runs.insert(id, run);
                    }
                    Err(error) => warn!(%error, "a Werewolf table check failed"),
                }
            }
            limited("the unmute fees", self.pay_unmutes(&http)).await;
        }
    }

    async fn reconcile(&self, http: &Http, table: &WerewolfTable, run: &mut Run) {
        let active = table.state == WerewolfTableState::Active;
        if table.state == WerewolfTableState::Finished {
            self.finish(http, table, run).await;
        } else {
            let heard = self.hub.ensure(table.guild, table.voice);
            if active {
                self.watch_voice(http, table, run, heard).await;
            }
        }
        if active {
            for (user, seat) in self.hub.people(table.guild, table.voice) {
                self.apply_mute(http, table, user, seat).await;
            }
            let night = !table.is_day();
            if run.locked != Some(night) {
                let thread = ChannelId::new(table.thread);
                match thread
                    .edit_thread(http, EditThread::new().locked(night))
                    .await
                {
                    Ok(_) => run.locked = Some(night),
                    Err(error) => warn!(%error, "could not lock the Werewolf thread"),
                }
            }
            if night {
                self.clear_day_messages(http, table).await;
            }
        }
        self.wolf_channel(http, table).await;
        if table.state != WerewolfTableState::Finished {
            self.board(http, table, run).await;
        }
    }

    /// SYSTEM_PAUSED: stops the clock while the narrator cannot be heard, then falls back to text.
    async fn watch_voice(&self, http: &Http, table: &WerewolfTable, run: &mut Run, heard: bool) {
        if heard {
            run.silent_since = None;
            run.text_only = false;
            if table.paused {
                self.resume(http, table, "Đã có lại giọng nói, ván chơi tiếp tục.")
                    .await;
            }
            return;
        }
        let silent = run.silent_since.get_or_insert_with(Instant::now).elapsed();
        if table.paused {
            if silent > TEXT_ONLY_AFTER {
                run.text_only = true;
                self.resume(
                    http,
                    table,
                    "Quản trò chưa vào lại được phòng thoại nên sẽ dẫn bằng chữ. Không lượt nào bị bỏ qua.",
                )
                .await;
            }
        } else if !run.text_only && silent > PAUSE_AFTER {
            match graphite_services::werewolf_pause_v1(self.db.pool(), table.match_id).await {
                Ok(true) => {
                    let text = "⏸️ **Tạm dừng.** Quản trò bị mất kết nối thoại và đang vào lại. Đồng hồ đã dừng, không ai mất lượt.";
                    say(http, table.thread, text, Vec::new(), &[]).await;
                }
                Ok(false) => {}
                Err(error) => warn!(%error, "could not pause a Werewolf game"),
            }
        }
    }

    async fn resume(&self, http: &Http, table: &WerewolfTable, text: &str) {
        match graphite_services::werewolf_resume_v1(self.db.pool(), table.match_id).await {
            Ok(true) => {
                self.speak(table.guild, Cue::SystemResumed);
                say(http, table.thread, &format!("▶️ {text}"), Vec::new(), &[]).await;
            }
            Ok(false) => {}
            Err(error) => warn!(%error, "could not resume a Werewolf game"),
        }
    }

    /// Mutes whoever may not speak now, and unmutes only people the bot itself muted.
    async fn apply_mute(&self, http: &Http, table: &WerewolfTable, user: u64, seat: Seat) {
        let Some(speakers) = table.speakers() else {
            return;
        };
        let silence = !speakers.contains(&user);
        if silence && !seat.muted {
            if let Err(error) =
                graphite_services::werewolf_owe_unmute_v1(self.db.pool(), table.guild, user).await
            {
                warn!(%error, "could not record a mute, so it is not made");
                return;
            }
            self.set_mute(http, table.guild, user, true).await;
        } else if !silence && seat.muted {
            self.unmute(http, table.guild, user).await;
        }
    }

    async fn set_mute(&self, http: &Http, guild: u64, user: u64, mute: bool) -> bool {
        let edit = EditMember::new()
            .mute(mute)
            .audit_log_reason("Graphite Werewolf");
        match GuildId::new(guild)
            .edit_member(http, UserId::new(user), edit)
            .await
        {
            Ok(_) => {
                self.hub.set_muted(guild, user, mute);
                true
            }
            Err(error) => {
                warn!(%error, mute, "could not change a server mute");
                false
            }
        }
    }

    async fn unmute(&self, http: &Http, guild: u64, user: u64) {
        let owed = match graphite_services::werewolf_owed_unmutes_v1(self.db.pool()).await {
            Ok(owed) => owed.contains(&(guild, user)),
            Err(error) => {
                warn!(%error, "could not read the owed unmutes");
                false
            }
        };
        if owed
            && self.set_mute(http, guild, user, false).await
            && let Err(error) =
                graphite_services::werewolf_unmuted_v1(self.db.pool(), guild, user).await
        {
            warn!(%error, "could not forget an unmute");
        }
    }

    /// Unmutes people who no longer sit at a running table. Discord only allows this while they
    /// are in a voice room, so the debt waits until they are.
    async fn pay_unmutes(&self, http: &Http) {
        let owed = match graphite_services::werewolf_owed_unmutes_v1(self.db.pool()).await {
            Ok(owed) => owed,
            Err(error) => {
                warn!(%error, "could not read the owed unmutes");
                return;
            }
        };
        for (guild, user) in owed {
            let Some(seat) = self.hub.seat(guild, user) else {
                continue;
            };
            let playing = self.table(guild).is_some_and(|table| {
                table.state == WerewolfTableState::Active && table.voice == seat.channel
            });
            if !playing {
                self.unmute(http, guild, user).await;
            }
        }
    }

    /// Bulk-deletes the day's player messages; the evidence copy stays for a short while.
    async fn clear_day_messages(&self, http: &Http, table: &WerewolfTable) {
        let ids =
            match graphite_services::werewolf_take_day_messages_v1(self.db.pool(), table.match_id)
                .await
            {
                Ok(ids) => ids,
                Err(error) => {
                    warn!(%error, "could not read the day messages");
                    return;
                }
            };
        if ids.is_empty() {
            return;
        }
        let messages: Vec<MessageId> = ids.into_iter().map(MessageId::new).collect();
        if let Err(error) = ChannelId::new(table.thread)
            .delete_messages(http, messages)
            .await
        {
            warn!(%error, "could not delete the day messages");
        }
    }

    /// The Wolves' private channel exists only while they are being called.
    async fn wolf_channel(&self, http: &Http, table: &WerewolfTable) {
        let wanted = table.state == WerewolfTableState::Active
            && table.calling == Some(WerewolfRole::Werewolf);
        match table.wolf_channel {
            None if wanted => {
                let hidden = |kind| PermissionOverwrite {
                    allow: Permissions::empty(),
                    deny: Permissions::VIEW_CHANNEL,
                    kind,
                };
                let shown = |user| PermissionOverwrite {
                    allow: Permissions::VIEW_CHANNEL | Permissions::SEND_MESSAGES,
                    deny: Permissions::empty(),
                    kind: PermissionOverwriteType::Member(UserId::new(user)),
                };
                let mut access = vec![hidden(PermissionOverwriteType::Role(RoleId::new(
                    table.guild,
                )))];
                access.extend(self.hub.me().into_iter().map(shown));
                access.extend(table.wolves.iter().copied().map(shown));
                let builder = CreateChannel::new("hang-soi")
                    .kind(ChannelType::Text)
                    .permissions(access)
                    .audit_log_reason("Graphite Werewolf");
                match GuildId::new(table.guild)
                    .create_channel(http, builder)
                    .await
                {
                    Ok(channel) => {
                        let channel = channel.id.get();
                        if let Err(error) = graphite_services::werewolf_set_wolf_channel_v1(
                            self.db.pool(),
                            table.match_id,
                            Some(channel),
                        )
                        .await
                        {
                            warn!(%error, "could not record the Wolf channel");
                            remove_channel(http, channel).await;
                            return;
                        }
                        let text = format!(
                            "🐺 {}: hãy bàn bạc ở đây rồi mỗi người bỏ một phiếu kín. Kênh này biến mất khi hết lượt.",
                            mentions(&table.wolves)
                        );
                        let row = vec![CreateActionRow::Buttons(vec![button(
                            "menu night",
                            "Chọn người để cắn",
                            ButtonStyle::Danger,
                        )])];
                        say(http, channel, &text, row, &table.wolves).await;
                    }
                    Err(error) => warn!(%error, "could not create the Wolf channel"),
                }
            }
            Some(channel) if !wanted => {
                if remove_channel(http, channel).await
                    && let Err(error) = graphite_services::werewolf_set_wolf_channel_v1(
                        self.db.pool(),
                        table.match_id,
                        None,
                    )
                    .await
                {
                    warn!(%error, "could not forget the Wolf channel");
                }
            }
            _ => {}
        }
    }

    /// One message with the running phase and its buttons: new for every phase, edited in between.
    async fn board(&self, http: &Http, table: &WerewolfTable, run: &mut Run) {
        let (key, text) = board_text(table);
        let thread = ChannelId::new(table.thread);
        let quiet = CreateAllowedMentions::new();
        let same_phase = match &run.board {
            Some((shown, old)) if *shown == key => {
                if *old == text {
                    return;
                }
                true
            }
            Some(_) => false,
            // After a restart the last board is brought up to date.
            None => true,
        };
        if same_phase && let Some(board) = table.board {
            let edit = EditMessage::new()
                .content(text.clone())
                .components(board_rows(table))
                .allowed_mentions(quiet.clone());
            match thread.edit_message(http, MessageId::new(board), edit).await {
                Ok(_) => {
                    run.board = Some((key, text));
                    return;
                }
                Err(error) => info!(%error, "the Werewolf board is posted again"),
            }
        }
        let message = CreateMessage::new()
            .content(text.clone())
            .components(board_rows(table))
            .allowed_mentions(quiet);
        match thread.send_message(http, message).await {
            Ok(message) => {
                run.board = Some((key, text));
                if let Err(error) = graphite_services::werewolf_set_board_v1(
                    self.db.pool(),
                    table.thread,
                    message.id.get(),
                )
                .await
                {
                    warn!(%error, "could not record the Werewolf board");
                }
            }
            Err(error) => warn!(%error, "could not post the Werewolf board"),
        }
    }

    /// After the last word: leaves the room and removes what the bot created.
    async fn finish(&self, http: &Http, table: &WerewolfTable, run: &mut Run) {
        // A cancelled lobby has nothing left to say.
        if table.phase.is_some() {
            let since = run.finished.get_or_insert_with(Instant::now).elapsed();
            let talking = table.voice_temporary
                && !self.hub.people(table.guild, table.voice).is_empty()
                && since < CLOSE_TEMPORARY_AFTER;
            if since < CLOSE_AFTER || talking {
                return;
            }
        }
        if table.wolf_channel.is_some() {
            // Removed later in this check; the table is closed by the next one.
            return;
        }
        self.hub.leave(table.guild);
        if table.voice_temporary && !remove_channel(http, table.voice).await {
            return;
        }
        if let Err(error) = ChannelId::new(table.thread)
            .edit_thread(http, EditThread::new().locked(false))
            .await
        {
            info!(%error, "the finished Werewolf thread stays as it is");
        }
        if let Err(error) =
            graphite_services::werewolf_close_table_v1(self.db.pool(), table.match_id).await
        {
            warn!(%error, "could not close a Werewolf table");
        }
    }

    /// A voice state changed: mutes again at once, and looks for who lifted a mute.
    pub(crate) async fn voice_changed(
        self: Arc<Self>,
        http: Arc<Http>,
        guild: u64,
        user: u64,
        before: Option<Seat>,
        now: Option<Seat>,
    ) {
        let Some(now) = now.filter(|seat| !seat.bot) else {
            return;
        };
        let Some(table) = self.table(guild) else {
            return;
        };
        if table.voice != now.channel || table.state != WerewolfTableState::Active {
            return;
        }
        self.apply_mute(&http, &table, user, now).await;
        let lifted = before.is_some_and(|before| before.muted) && !now.muted;
        if lifted
            && table
                .speakers()
                .is_some_and(|speakers| !speakers.contains(&user))
        {
            // Discord writes the audit log a moment after the change.
            tokio::time::sleep(Duration::from_secs(2)).await;
            if let Some(actor) = self.who_unmuted(&http, guild, user).await {
                self.interference(&http, &table, actor).await;
            }
        }
    }

    /// The person who lifted this mute, if the audit log says so without doubt.
    async fn who_unmuted(&self, http: &Http, guild: u64, target: u64) -> Option<u64> {
        let log = GuildId::new(guild)
            .audit_logs(
                http,
                Some(Action::Member(MemberAction::Update)),
                None,
                None,
                Some(10),
            )
            .await
            .inspect_err(|error| info!(%error, "no audit log to name who lifted a mute"))
            .ok()?;
        let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs();
        for entry in log.entries {
            let recent =
                u64::try_from(entry.id.created_at().unix_timestamp()).is_ok_and(|at| at + 30 > now);
            let lifted = entry.changes.iter().flatten().any(|change| {
                matches!(
                    change,
                    Change::Mute {
                        new: Some(false),
                        ..
                    }
                )
            });
            if recent
                && lifted
                && entry.target_id.is_some_and(|id| id.get() == target)
                && Some(entry.user_id.get()) != self.hub.me()
                && lock(&self.seen).insert(entry.id.get())
            {
                return Some(entry.user_id.get());
            }
        }
        None
    }

    /// Warning, warning, ten-minute timeout, then a day without Werewolf. PROPOSED.
    async fn interference(&self, http: &Http, table: &WerewolfTable, actor: u64) {
        let count =
            match graphite_services::werewolf_interference_v1(self.db.pool(), table.guild, actor)
                .await
            {
                Ok(count) => count,
                Err(error) => {
                    warn!(%error, "could not record interference");
                    return;
                }
            };
        let mut text = format!("⚠️ <@{actor}> vừa bỏ tắt tiếng một người đang phải im lặng.");
        if count >= graphite_services::WEREWOLF_INTERFERENCE_LIMIT {
            text.push_str(" Bạn không được vào ván Ma Sói mới trong 24 giờ.");
        } else if count == graphite_services::WEREWOLF_INTERFERENCE_LIMIT - 1 {
            let until = Timestamp::from_unix_timestamp(Timestamp::now().unix_timestamp() + 600);
            // Discord refuses this for the owner and administrators.
            if let Ok(until) = until
                && GuildId::new(table.guild)
                    .edit_member(
                        http,
                        UserId::new(actor),
                        EditMember::new()
                            .disable_communication_until_datetime(until)
                            .audit_log_reason("Graphite Werewolf: repeated interference"),
                    )
                    .await
                    .is_ok()
            {
                text.push_str(" Bạn bị hạn chế 10 phút.");
            }
        }
        text.push_str("\n> ");
        text.push_str(&FAIR_PLAY.replace('\n', "\n> "));
        say(http, table.thread, &text, Vec::new(), &[actor]).await;
    }

    /// Opens a table: a voice room, a thread, the lobby. Whatever was created is removed again if
    /// a later step fails.
    pub(crate) async fn open(
        &self,
        http: &Http,
        guild: u64,
        home: u64,
        owner: u64,
    ) -> Result<String, String> {
        if let Some(table) = self.table(guild) {
            return Err(format!(
                "Server này đang có một bàn Ma Sói ở <#{}>.",
                table.thread
            ));
        }
        if graphite_services::werewolf_restricted_v1(self.db.pool(), owner)
            .await
            .unwrap_or(false)
        {
            return Err(RESTRICTED.to_owned());
        }
        let missing = self.missing_permissions(http, guild).await?;
        if !missing.is_empty() {
            return Err(format!(
                "Tôi còn thiếu quyền để mở bàn: {}.",
                missing.join(", ")
            ));
        }
        let trouble = |what: &str, error: serenity::Error| {
            warn!(%error, "could not open a Werewolf table");
            format!("Tôi không tạo được {what}. Hãy mở bàn trong một kênh chữ thường và thử lại.")
        };
        let seat = self.hub.seat(guild, owner);
        let voice = match seat {
            Some(seat) => seat.channel,
            None => {
                let calm = PermissionOverwrite {
                    allow: Permissions::empty(),
                    deny: Permissions::STREAM
                        | Permissions::USE_SOUNDBOARD
                        | Permissions::USE_EXTERNAL_SOUNDS,
                    kind: PermissionOverwriteType::Role(RoleId::new(guild)),
                };
                let builder = CreateChannel::new("Ma Sói")
                    .kind(ChannelType::Voice)
                    .permissions([calm]);
                GuildId::new(guild)
                    .create_channel(http, builder)
                    .await
                    .map_err(|error| trouble("phòng thoại", error))?
                    .id
                    .get()
            }
        };
        let temporary = seat.is_none();
        let undo_voice = async || {
            if temporary {
                remove_channel(http, voice).await;
            }
        };
        let builder = CreateThread::new("Ma Sói").kind(ChannelType::PublicThread);
        let thread = match ChannelId::new(home).create_thread(http, builder).await {
            Ok(thread) => thread.id.get(),
            Err(error) => {
                undo_voice().await;
                return Err(trouble("luồng chơi", error));
            }
        };
        let opened =
            match graphite_services::werewolf_create_v1(self.db.pool(), guild, thread, owner).await
            {
                Ok(_) => graphite_services::werewolf_bind_table_v1(
                    self.db.pool(),
                    thread,
                    home,
                    voice,
                    temporary,
                )
                .await
                .and_then(|bound| {
                    if bound {
                        Ok(())
                    } else {
                        Err(BombError::ChannelBusy)
                    }
                }),
                Err(error) => Err(error),
            };
        if let Err(error) = opened {
            // The owner leaving cancels a lobby that was made but not bound.
            let _ = graphite_services::werewolf_leave_v1(self.db.pool(), thread, owner).await;
            undo_voice().await;
            remove_channel(http, thread).await;
            return Err(error_text(&error));
        }
        if temporary {
            let text = format!("<@{owner}> hãy vào phòng thoại <#{voice}> để chơi.");
            say(http, thread, &text, Vec::new(), &[owner]).await;
        }
        self.wake.notify_one();
        Ok(format!(
            "Đã mở bàn Ma Sói ở <#{thread}>, phòng thoại <#{voice}>."
        ))
    }

    async fn missing_permissions(
        &self,
        http: &Http,
        guild: u64,
    ) -> Result<Vec<&'static str>, String> {
        let unknown = |error: serenity::Error| {
            warn!(%error, "could not read the bot's permissions");
            "Tôi không đọc được quyền của mình trong server này, hãy thử lại.".to_owned()
        };
        let me = self
            .hub
            .me()
            .ok_or("Tôi đang kết nối lại, hãy thử lại sau ít giây.")?;
        let server = GuildId::new(guild)
            .to_partial_guild(http)
            .await
            .map_err(unknown)?;
        let member = GuildId::new(guild)
            .member(http, UserId::new(me))
            .await
            .map_err(unknown)?;
        let held = server.member_permissions(&member);
        Ok([
            (Permissions::MANAGE_CHANNELS, "Quản lý kênh"),
            (Permissions::MANAGE_MESSAGES, "Quản lý tin nhắn"),
            (Permissions::MANAGE_THREADS, "Quản lý luồng"),
            (Permissions::CREATE_PUBLIC_THREADS, "Tạo luồng công khai"),
            (Permissions::SEND_MESSAGES_IN_THREADS, "Gửi tin trong luồng"),
            (Permissions::CONNECT, "Kết nối thoại"),
            (Permissions::SPEAK, "Nói"),
            (Permissions::MUTE_MEMBERS, "Tắt tiếng thành viên"),
        ]
        .into_iter()
        .filter(|(permission, _)| !held.contains(*permission))
        .map(|(_, name)| name)
        .collect())
    }

    /// The private answer to "my night action", "nominate" and "report", with its menu.
    pub(crate) async fn menu(&self, user: u64, which: &str) -> (String, Vec<CreateActionRow>) {
        if which == "report" {
            let options = REPORTS
                .iter()
                .map(|(value, label)| CreateSelectMenuOption::new(*label, *value))
                .collect();
            return (
                "Bạn muốn báo cáo điều gì? Danh tính của bạn được giữ kín.".to_owned(),
                vec![select("report", "Chọn lý do", options, 1)],
            );
        }
        let card = match graphite_services::werewolf_card_v1(self.db.pool(), user).await {
            Ok(card) => card,
            Err(error) => return (error_text(&error), Vec::new()),
        };
        if which == "role" {
            return (render_card(&card), Vec::new());
        }
        if !card.alive {
            return (
                "Bạn đã chết nên không thể hành động.".to_owned(),
                Vec::new(),
            );
        }
        if which == "nominate" {
            let seats = if card.phase == WerewolfPhase::Runoff {
                &card.runoff
            } else {
                &card.living
            };
            let mut options = self.seat_options(&card, seats, &[]);
            options.push(CreateSelectMenuOption::new("Phiếu trắng", "blank"));
            return (
                "Bạn đề cử ai? Có thể đổi cho tới khi khóa phiếu.".to_owned(),
                vec![select("nominate", "Chọn người", options, 1)],
            );
        }
        if !card.your_turn {
            return (
                "Chưa tới lượt của bạn. Hãy chờ quản trò gọi.".to_owned(),
                Vec::new(),
            );
        }
        let me = [card.seat];
        let pick = |verb: &str, hint: &str, except: &[usize]| {
            select(
                verb,
                hint,
                self.seat_options(&card, &card.living, except),
                1,
            )
        };
        match card.role {
            WerewolfRole::Werewolf => (
                "Chọn người để cắn. Cả bầy bỏ phiếu, có thể đổi khi còn trong lượt.".to_owned(),
                vec![pick("bite", "Chọn con mồi", &card.wolves)],
            ),
            WerewolfRole::Seer => (
                "Chọn một người để soi.".to_owned(),
                vec![pick("inspect", "Chọn người", &me)],
            ),
            WerewolfRole::Guard => (
                "Chọn một người để bảo vệ. Không được chọn cùng một người hai đêm liền.".to_owned(),
                vec![pick("protect", "Chọn người", &[])],
            ),
            WerewolfRole::Hunter if card.hunter_ready => (
                "Chọn người sẽ chết theo bạn. Chọn rồi thì không đổi được.".to_owned(),
                vec![pick("hunt", "Chọn mục tiêu", &me)],
            ),
            WerewolfRole::Hunter => ("Mục tiêu của bạn đã chốt rồi.".to_owned(), Vec::new()),
            WerewolfRole::Cupid => (
                "Chọn hai người để ghép đôi.".to_owned(),
                vec![select(
                    "pair",
                    "Chọn hai người",
                    self.seat_options(&card, &card.living, &[]),
                    2,
                )],
            ),
            WerewolfRole::Witch => {
                let mut rows = Vec::new();
                if card.victim_exists && card.heal_left {
                    rows.push(CreateActionRow::Buttons(vec![button(
                        "heal",
                        "Dùng bình cứu",
                        ButtonStyle::Success,
                    )]));
                }
                if card.poison_left {
                    rows.push(pick("poison", "Dùng bình độc lên…", &[]));
                }
                let bitten = if card.victim_exists {
                    "Đêm nay có người bị cắn."
                } else {
                    "Đêm nay chưa có ai bị cắn."
                };
                let left = if rows.is_empty() {
                    " Bạn không còn gì để dùng."
                } else {
                    ""
                };
                (format!("{bitten}{left}"), rows)
            }
            WerewolfRole::Villager => ("Dân làng không có việc ban đêm.".to_owned(), Vec::new()),
        }
    }

    fn seat_options(
        &self,
        card: &WerewolfCard,
        seats: &[usize],
        except: &[usize],
    ) -> Vec<CreateSelectMenuOption> {
        seats
            .iter()
            .filter(|seat| !except.contains(seat))
            .map(|seat| {
                let name: String = self.name(card.players[*seat]).chars().take(80).collect();
                CreateSelectMenuOption::new(format!("{}. {name}", seat + 1), (seat + 1).to_string())
            })
            .collect()
    }
}

pub(crate) const RESTRICTED: &str =
    "Bạn đang bị hạn chế chơi Ma Sói trong 24 giờ vì nhiều lần can thiệp phòng thoại.";

fn button(command: &str, label: &str, style: ButtonStyle) -> CreateButton {
    CreateButton::new(format!("ww:{command}"))
        .label(label)
        .style(style)
}

fn select(
    command: &str,
    hint: &str,
    options: Vec<CreateSelectMenuOption>,
    count: u8,
) -> CreateActionRow {
    CreateActionRow::SelectMenu(
        CreateSelectMenu::new(
            format!("ww:{command}"),
            CreateSelectMenuKind::String { options },
        )
        .placeholder(hint)
        .min_values(count)
        .max_values(count),
    )
}

async fn remove_channel(http: &Http, channel: u64) -> bool {
    match ChannelId::new(channel).delete(http).await {
        Ok(_) => true,
        // Someone else already deleted it.
        Err(serenity::Error::Http(error))
            if error.status_code().is_some_and(|code| code == 404) =>
        {
            true
        }
        Err(error) => {
            warn!(%error, "could not remove a Werewolf channel");
            false
        }
    }
}

/// Posts to a table; only the people in `ping` are notified.
async fn say(http: &Http, channel: u64, text: &str, rows: Vec<CreateActionRow>, ping: &[u64]) {
    let allowed = CreateAllowedMentions::new().users(ping.iter().copied().map(UserId::new));
    let message = CreateMessage::new()
        .content(text)
        .components(rows)
        .allowed_mentions(allowed);
    if let Err(error) = ChannelId::new(channel).send_message(http, message).await {
        warn!(%error, "could not post to a Werewolf table");
    }
}

/// The board of the running phase: a key that changes with the phase, and the text.
fn board_text(table: &WerewolfTable) -> (String, String) {
    if table.state == WerewolfTableState::Lobby {
        let roster: Vec<String> = table
            .players
            .iter()
            .map(|(user, ready)| format!("{} <@{user}>", if *ready { "✅" } else { "⏳" }))
            .collect();
        return (
            "lobby".to_owned(),
            format!(
                "🐺 **Ma Sói** · {} người (cần 6–16, hợp nhất 8–14)\nPhòng thoại: <#{}> · Chủ bàn: <@{}>\n{}\n\nMọi người phải có mặt trong phòng thoại và bấm **Sẵn sàng** thì chủ bàn mới bắt đầu được. Người xem sẽ bị tắt tiếng.\n> {}",
                table.players.len(),
                table.voice,
                table.owner,
                roster.join("\n"),
                FAIR_PLAY.replace('\n', "\n> ")
            ),
        );
    }
    let ends = if table.paused {
        "⏸️ Đang tạm dừng".to_owned()
    } else {
        format!("Hết giờ <t:{}:R>", table.deadline_unix)
    };
    let votes = format!("Đã bỏ phiếu: **{}/{}**", table.voted, table.alive.len());
    let text = match table.phase {
        Some(WerewolfPhase::Discussion) => format!(
            "☀️ **Thảo luận** · {ends}\n{votes} · Xin kết thúc sớm: **{}/{}**",
            table.early, table.early_needed
        ),
        Some(WerewolfPhase::Lock) => format!("🔒 **Chốt đề cử** · {ends}\n{votes}"),
        Some(WerewolfPhase::Runoff) => format!("⚖️ **Đề cử lại** · {ends}\n{votes}"),
        Some(WerewolfPhase::Defense) => format!(
            "🗣️ **Biện hộ** · {ends}\nChỉ {} được nói.",
            mentions(table.defendant.as_slice())
        ),
        Some(WerewolfPhase::Final) => format!(
            "🪢 **Bỏ phiếu cuối** về {} · {ends}\n{votes}",
            mentions(table.defendant.as_slice())
        ),
        // The clock and the called role would give away nothing new, but they are noise.
        _ => "🌙 **Đêm.** Mọi người im lặng. Khi quản trò gọi vai của bạn, hãy bấm **Hành động đêm**."
            .to_owned(),
    };
    (format!("{:?}", table.phase), text)
}

fn board_rows(table: &WerewolfTable) -> Vec<CreateActionRow> {
    use ButtonStyle::{Danger, Primary, Secondary, Success};
    if table.state == WerewolfTableState::Lobby {
        return vec![CreateActionRow::Buttons(vec![
            button("join", "Tham gia", Primary),
            button("ready", "Sẵn sàng", Success),
            button("start", "Bắt đầu", Danger),
            button("leave", "Rời bàn", Secondary),
        ])];
    }
    let mut row = vec![button("menu role", "Vai của tôi", Secondary)];
    match table.phase {
        Some(WerewolfPhase::Discussion) => {
            row.push(button("menu nominate", "Đề cử", Danger));
            row.push(button("early", "Kết thúc sớm", Primary));
        }
        Some(WerewolfPhase::Lock | WerewolfPhase::Runoff) => {
            row.push(button("menu nominate", "Đề cử", Danger));
        }
        Some(WerewolfPhase::Defense) => row.push(button("done", "Tôi nói xong", Primary)),
        Some(WerewolfPhase::Final) => {
            row.push(button("vote execute", "Treo cổ", Danger));
            row.push(button("vote spare", "Tha", Success));
            row.push(button("vote blank", "Phiếu trắng", Primary));
        }
        _ => row.push(button("menu night", "Hành động đêm", Primary)),
    }
    row.push(button("menu report", "Báo cáo", Secondary));
    vec![CreateActionRow::Buttons(row)]
}

pub(crate) fn error_text(error: &BombError) -> String {
    match error {
        BombError::Database(_) | BombError::InvalidStoredState | BombError::NoPrompt => {
            tracing::error!(%error, "a multiplayer game failed inside");
            "Ma Sói đang tạm không dùng được, hãy thử lại sau.".to_owned()
        }
        BombError::ChannelBusy => "Ở đây đã có một bàn Ma Sói.".to_owned(),
        BombError::AlreadyPlaying => "Bạn đang ở trong một ván nhiều người khác.".to_owned(),
        BombError::SoloGameLive => "Hãy chơi xong ván chơi đơn trước.".to_owned(),
        BombError::NoLobby => "Ở đây không có bàn Ma Sói nào đang chờ.".to_owned(),
        BombError::NotInMatch | BombError::NoActiveMatch => {
            "Bạn không ở trong ván Ma Sói này.".to_owned()
        }
        BombError::NotOwner => "Chỉ chủ bàn mới bắt đầu được.".to_owned(),
        BombError::TooFewPlayers => "Cần ít nhất 6 người chơi.".to_owned(),
        BombError::LobbyFull => "Bàn đã đủ 16 người.".to_owned(),
        // Werewolf has its own lobby, without these rules.
        BombError::RoomLocked
        | BombError::RoomBanned
        | BombError::RoomRunning
        | BombError::NotReady(_)
        | BombError::WrongPhase => "Lúc này chưa làm được việc đó.".to_owned(),
        BombError::BadStatement(text) => format!("Không được: {text}."),
    }
}

fn role_name(role: WerewolfRole) -> &'static str {
    match role {
        WerewolfRole::Werewolf => "Ma Sói",
        WerewolfRole::Seer => "Tiên Tri",
        WerewolfRole::Guard => "Bảo Vệ",
        WerewolfRole::Witch => "Phù Thủy",
        WerewolfRole::Hunter => "Thợ Săn",
        WerewolfRole::Cupid => "Cupid",
        WerewolfRole::Villager => "Dân Làng",
    }
}

fn role_help(role: WerewolfRole) -> &'static str {
    match role {
        WerewolfRole::Werewolf => "Mỗi đêm cùng bầy chọn một người để cắn.",
        WerewolfRole::Seer => "Mỗi đêm soi một người để biết họ có phải Ma Sói không.",
        WerewolfRole::Guard => {
            "Mỗi đêm bảo vệ một người, kể cả bạn, nhưng không trùng người của đêm trước."
        }
        WerewolfRole::Witch => "Bạn có một bình cứu và một bình độc, mỗi bình dùng một lần.",
        WerewolfRole::Hunter => "Chọn trước một người. Khi bạn chết, người đó chết theo.",
        WerewolfRole::Cupid => {
            "Đêm đầu tiên ghép hai người. Một người chết thì người kia chết theo."
        }
        WerewolfRole::Villager => "Hãy nghe, suy luận và bỏ phiếu ban ngày.",
    }
}

pub(crate) fn render_card(card: &WerewolfCard) -> String {
    let roster: Vec<String> = card
        .players
        .iter()
        .enumerate()
        .map(|(seat, id)| {
            let dead = if card.living.contains(&seat) {
                ""
            } else {
                " 💀"
            };
            format!("{}. <@{id}>{dead}", seat + 1)
        })
        .collect();
    let mut lines = vec![
        format!(
            "Bạn ở ghế {}, vai **{}**{}. {}",
            card.seat + 1,
            role_name(card.role),
            if card.alive { "" } else { " (đã chết)" },
            role_help(card.role)
        ),
        roster.join("\n"),
    ];
    if !card.wolves.is_empty() {
        let wolves: Vec<String> = card
            .wolves
            .iter()
            .map(|seat| (seat + 1).to_string())
            .collect();
        lines.push(format!("Ghế của Ma Sói: {}.", wolves.join(", ")));
    }
    if card.paired {
        lines.push(
            "💘 Cupid đã ghép bạn với một người. Nếu một trong hai chết, người kia chết theo."
                .to_owned(),
        );
    }
    if card.your_turn && card.alive {
        lines.push("Đang tới lượt của bạn.".to_owned());
    }
    lines.join("\n")
}

/// The text of a game event. Lobby changes show on the board instead.
pub(crate) fn render_event(event: &WerewolfEvent) -> Option<String> {
    use WerewolfEvent as E;
    Some(match event {
        E::Created | E::Joined { .. } | E::Left => return None,
        E::Cancelled => "Bàn Ma Sói đã bị hủy.".to_owned(),
        E::LobbyExpired => "Bàn Ma Sói đã hết hạn chờ.".to_owned(),
        E::Forfeit { player } => format!("<@{player}> đã rời ván và bị loại."),
        E::Started { players } => {
            let roster: Vec<String> = players
                .iter()
                .enumerate()
                .map(|(seat, id)| format!("{}. <@{id}>", seat + 1))
                .collect();
            format!(
                "🐺 **Ván Ma Sói bắt đầu!** Bấm **Vai của tôi** để xem vai, chỉ bạn thấy.\n{}",
                roster.join("\n")
            )
        }
        E::NightFalls { night } => {
            format!("🌙 **Đêm {night}.** Trời tối rồi, mọi người hãy nhắm mắt lại.")
        }
        E::Call { role } => format!("{}, hãy thức dậy.", role_name(*role)),
        E::Dawn { dead, alive } if dead.is_empty() => {
            format!("🌅 Trời sáng rồi, đêm qua không có ai chết. Còn {alive} người.")
        }
        E::Dawn { dead, alive } => format!(
            "🌅 Trời sáng rồi. Đêm qua đã chết: {}. Còn {alive} người.",
            mentions(dead)
        ),
        E::DayOpens { .. } => "Mọi người hãy thảo luận và đề cử.".to_owned(),
        E::NominationLocks { .. } => "Hết giờ thảo luận, hãy chốt đề cử của bạn.".to_owned(),
        E::NominationTie { candidates, .. } => {
            format!("{} bằng phiếu, hãy đề cử lại.", mentions(candidates))
        }
        E::NoExecution => "Hôm nay không ai bị treo cổ.".to_owned(),
        E::Defense { defendant, .. } => format!("<@{defendant}>, hãy nói lời biện hộ."),
        E::FinalVote { defendant, .. } => format!("Hãy bỏ phiếu cuối cùng về <@{defendant}>."),
        E::Executed { player, also_dead } if also_dead.is_empty() => {
            format!("<@{player}> đã bị treo cổ.")
        }
        E::Executed { player, also_dead } => format!(
            "<@{player}> đã bị treo cổ. Chết theo: {}.",
            mentions(also_dead)
        ),
        E::Spared { player } => format!("<@{player}> được tha."),
        E::GameOver { winner, roles } => {
            let reveal: Vec<String> = roles
                .iter()
                .map(|(id, role)| format!("<@{id}>: {}", role_name(*role)))
                .collect();
            format!(
                "🏁 **{} thắng!**\n{}",
                match winner {
                    graphite_services::WerewolfFaction::Village => "Dân làng",
                    graphite_services::WerewolfFaction::Wolves => "Ma Sói",
                },
                reveal.join("\n")
            )
        }
    })
}
