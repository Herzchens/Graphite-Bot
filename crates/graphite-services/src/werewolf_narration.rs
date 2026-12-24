//! Voice Werewolf narration pipeline (Spec §93.19), without any Discord voice dependency.
//!
//! This module turns the typed room events into narration cues, gives each cue its
//! Vietnamese (default) or English text, and resolves a cue to an MP3 clip: a validated custom voice
//! pack clip first, otherwise a gTTS clip that is fetched once and cached on disk. Every clip is
//! validated as MPEG Layer III audio of bounded size and length before it is stored or played. It
//! never records or transcribes player voice, and cue texts are fixed strings: player names and
//! other user-controlled text are never sent to a TTS service. If no clip can be produced the caller
//! must treat that as SYSTEM_PAUSED rather than skip the cue.
//!
//! Joining the voice room, playing the clips and muting people is the bot's part.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use thiserror::Error;

use crate::werewolf::{Faction, Role};
use crate::werewolf_room::WerewolfEvent;

/// One spoken line of the moderator.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Cue {
    NightFalls,
    Call(Role),
    DawnQuiet,
    DawnDeaths(usize),
    DayOpens,
    NominationLocks,
    NominationTie,
    NoExecution,
    Defense,
    FinalVote,
    Executed,
    Spared,
    GameOver(Faction),
    SystemPaused,
    SystemResumed,
}

/// Every cue with a fixed key; `DawnDeaths` is keyed by count class so packs stay finite.
pub const ALL_KEYS: [&str; 23] = [
    "night_falls",
    "call_werewolf",
    "call_seer",
    "call_guard",
    "call_witch",
    "call_hunter",
    "call_cupid",
    "call_villager",
    "dawn_quiet",
    "dawn_deaths_1",
    "dawn_deaths_many",
    "day_opens",
    "nomination_locks",
    "nomination_tie",
    "no_execution",
    "defense",
    "final_vote",
    "executed",
    "spared",
    "game_over_village",
    "game_over_wolves",
    "system_paused",
    "system_resumed",
];

/// Every cue a game can need, so all clips can be fetched before it starts.
#[must_use]
pub fn all_cues() -> Vec<Cue> {
    use Role::{Cupid, Guard, Hunter, Seer, Werewolf, Witch};
    let mut cues: Vec<Cue> = [Werewolf, Seer, Guard, Witch, Hunter, Cupid]
        .map(Cue::Call)
        .to_vec();
    // Two wolves, a poison, a Hunter's shot and a Cupid pair can fall in one night.
    cues.extend((1..=6).map(Cue::DawnDeaths));
    cues.extend([
        Cue::NightFalls,
        Cue::DawnQuiet,
        Cue::DayOpens,
        Cue::NominationLocks,
        Cue::NominationTie,
        Cue::NoExecution,
        Cue::Defense,
        Cue::FinalVote,
        Cue::Executed,
        Cue::Spared,
        Cue::GameOver(Faction::Village),
        Cue::GameOver(Faction::Wolves),
        Cue::SystemPaused,
        Cue::SystemResumed,
    ]);
    cues
}

impl Cue {
    /// Stable id used for voice pack file names (`<key>.mp3`) and the clip cache.
    #[must_use]
    pub fn key(self) -> &'static str {
        match self {
            Self::NightFalls => "night_falls",
            Self::Call(Role::Werewolf) => "call_werewolf",
            Self::Call(Role::Seer) => "call_seer",
            Self::Call(Role::Guard) => "call_guard",
            Self::Call(Role::Witch) => "call_witch",
            Self::Call(Role::Hunter) => "call_hunter",
            Self::Call(Role::Cupid) => "call_cupid",
            Self::Call(Role::Villager) => "call_villager",
            Self::DawnQuiet => "dawn_quiet",
            Self::DawnDeaths(1) => "dawn_deaths_1",
            Self::DawnDeaths(_) => "dawn_deaths_many",
            Self::DayOpens => "day_opens",
            Self::NominationLocks => "nomination_locks",
            Self::NominationTie => "nomination_tie",
            Self::NoExecution => "no_execution",
            Self::Defense => "defense",
            Self::FinalVote => "final_vote",
            Self::Executed => "executed",
            Self::Spared => "spared",
            Self::GameOver(Faction::Village) => "game_over_village",
            Self::GameOver(Faction::Wolves) => "game_over_wolves",
            Self::SystemPaused => "system_paused",
            Self::SystemResumed => "system_resumed",
        }
    }

    /// The spoken text. `"vi"` is the default; any other value falls back to English.
    #[must_use]
    pub fn text(self, lang: &str) -> String {
        if lang == "vi" {
            self.text_vi()
        } else {
            self.text_en()
        }
    }

    fn text_vi(self) -> String {
        match self {
            Self::NightFalls => "Trời tối rồi, mọi người hãy nhắm mắt lại.".to_owned(),
            Self::Call(Role::Werewolf) => "Ma sói, hãy thức dậy.".to_owned(),
            Self::Call(Role::Seer) => "Tiên tri, hãy thức dậy.".to_owned(),
            Self::Call(Role::Guard) => "Bảo vệ, hãy thức dậy.".to_owned(),
            Self::Call(Role::Witch) => "Phù thủy, hãy thức dậy.".to_owned(),
            Self::Call(Role::Hunter) => "Thợ săn, hãy thức dậy.".to_owned(),
            Self::Call(Role::Cupid) => {
                "Cupid dậy đi, hãy chọn hai đứa gay để ghép thành một cặp.".to_owned()
            }
            Self::Call(Role::Villager) => "Dân làng, hãy giữ im lặng.".to_owned(),
            Self::DawnQuiet => "Trời sáng rồi, đêm qua không có ai chết.".to_owned(),
            Self::DawnDeaths(1) => "Trời sáng rồi, đêm qua có một người chết.".to_owned(),
            Self::DawnDeaths(count) => format!("Trời sáng rồi, đêm qua có {count} người chết."),
            Self::DayOpens => "Mọi người hãy thảo luận.".to_owned(),
            Self::NominationLocks => "Hết giờ thảo luận, hãy chốt đề cử của bạn.".to_owned(),
            Self::NominationTie => "Có nhiều người bằng phiếu, bỏ phiếu lại.".to_owned(),
            Self::NoExecution => "Hôm nay không ai bị treo cổ.".to_owned(),
            Self::Defense => "Người bị đề cử, hãy nói lời biện hộ.".to_owned(),
            Self::FinalVote => "Hãy bỏ phiếu cuối cùng.".to_owned(),
            Self::Executed => "Người bị đề cử đã bị treo cổ.".to_owned(),
            Self::Spared => "Người bị đề cử được tha.".to_owned(),
            Self::GameOver(Faction::Village) => "Trò chơi kết thúc, dân làng thắng.".to_owned(),
            Self::GameOver(Faction::Wolves) => "Trò chơi kết thúc, ma sói thắng.".to_owned(),
            Self::SystemPaused => "Hệ thống tạm dừng, vui lòng chờ.".to_owned(),
            Self::SystemResumed => "Trò chơi tiếp tục.".to_owned(),
        }
    }

    fn text_en(self) -> String {
        match self {
            Self::NightFalls => "Night falls. Everyone, close your eyes.".to_owned(),
            Self::Call(role) => format!("{}, wake up.", role_en(role)),
            Self::DawnQuiet => "Dawn breaks. Nobody died tonight.".to_owned(),
            Self::DawnDeaths(1) => "Dawn breaks. One player died tonight.".to_owned(),
            Self::DawnDeaths(count) => format!("Dawn breaks. {count} players died tonight."),
            Self::DayOpens => "Everyone, discuss.".to_owned(),
            Self::NominationLocks => "Discussion is over. Lock in your nomination.".to_owned(),
            Self::NominationTie => "There is a tie. Vote again.".to_owned(),
            Self::NoExecution => "Nobody is executed today.".to_owned(),
            Self::Defense => "Nominated player, speak in your defense.".to_owned(),
            Self::FinalVote => "Cast your final vote.".to_owned(),
            Self::Executed => "The nominated player is executed.".to_owned(),
            Self::Spared => "The nominated player is spared.".to_owned(),
            Self::GameOver(Faction::Village) => "Game over. The Village wins.".to_owned(),
            Self::GameOver(Faction::Wolves) => "Game over. The Werewolves win.".to_owned(),
            Self::SystemPaused => "The system is paused. Please wait.".to_owned(),
            Self::SystemResumed => "The game resumes.".to_owned(),
        }
    }
}

const fn role_en(role: Role) -> &'static str {
    match role {
        Role::Werewolf => "Werewolves",
        Role::Seer => "Seer",
        Role::Guard => "Guard",
        Role::Witch => "Witch",
        Role::Hunter => "Hunter",
        Role::Cupid => "Cupid",
        Role::Villager => "Villagers",
    }
}

/// The cue (if any) a room event is narrated with. Lobby and bookkeeping events are text only.
#[must_use]
pub fn cue_for(event: &WerewolfEvent) -> Option<Cue> {
    Some(match event {
        WerewolfEvent::NightFalls { .. } => Cue::NightFalls,
        WerewolfEvent::Call { role } => Cue::Call(*role),
        WerewolfEvent::Dawn { dead, .. } if dead.is_empty() => Cue::DawnQuiet,
        WerewolfEvent::Dawn { dead, .. } => Cue::DawnDeaths(dead.len()),
        WerewolfEvent::DayOpens { .. } => Cue::DayOpens,
        WerewolfEvent::NominationLocks { .. } => Cue::NominationLocks,
        WerewolfEvent::NominationTie { .. } => Cue::NominationTie,
        WerewolfEvent::NoExecution => Cue::NoExecution,
        WerewolfEvent::Defense { .. } => Cue::Defense,
        WerewolfEvent::FinalVote { .. } => Cue::FinalVote,
        WerewolfEvent::Executed { .. } => Cue::Executed,
        WerewolfEvent::Spared { .. } => Cue::Spared,
        WerewolfEvent::GameOver { winner, .. } => Cue::GameOver(*winner),
        _ => return None,
    })
}

/// Largest accepted clip, in bytes.
pub const MAX_CLIP_BYTES: usize = 1_048_576;
/// Longest accepted clip, in milliseconds.
pub const MAX_CLIP_MS: u64 = 30_000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Mp3Info {
    pub frames: usize,
    pub duration_ms: u64,
}

#[derive(Debug, Eq, Error, PartialEq)]
pub enum ClipError {
    #[error("the clip is empty")]
    Empty,
    #[error("the clip is larger than 1 MiB")]
    TooLarge,
    #[error("the clip is not MPEG Layer III audio")]
    NotMp3,
    #[error("the clip is longer than 30 seconds")]
    TooLong,
    #[error("the clip has data that is not audio")]
    TrailingData,
    #[error("the clip could not be fetched")]
    Fetch,
    #[error("the clip store failed")]
    Store,
}

/// MPEG audio frame header fields needed to walk a stream.
struct Frame {
    length: usize,
    samples: u64,
    sample_rate: u64,
}

const BITRATES_V1: [u64; 15] = [
    0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320,
];
const BITRATES_V2: [u64; 15] = [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160];

fn parse_frame(header: [u8; 4]) -> Option<Frame> {
    if header[0] != 0xFF || header[1] & 0xE0 != 0xE0 {
        return None;
    }
    let version = (header[1] >> 3) & 0b11; // 00 = 2.5, 01 = reserved, 10 = 2, 11 = 1
    let layer = (header[1] >> 1) & 0b11; // 01 = Layer III
    let bitrate_index = usize::from(header[2] >> 4);
    let rate_index = usize::from((header[2] >> 2) & 0b11);
    let padding = u64::from((header[2] >> 1) & 1);
    if version == 0b01 || layer != 0b01 || bitrate_index == 0 || bitrate_index == 15 {
        return None;
    }
    if rate_index == 3 {
        return None;
    }
    let (bitrate, rate, samples, factor) = match version {
        0b11 => (
            BITRATES_V1[bitrate_index],
            [44_100, 48_000, 32_000][rate_index],
            1_152,
            144,
        ),
        0b10 => (
            BITRATES_V2[bitrate_index],
            [22_050, 24_000, 16_000][rate_index],
            576,
            72,
        ),
        _ => (
            BITRATES_V2[bitrate_index],
            [11_025, 12_000, 8_000][rate_index],
            576,
            72,
        ),
    };
    let length = usize::try_from(factor * bitrate * 1_000 / rate + padding).ok()?;
    (length >= 4).then_some(Frame {
        length,
        samples,
        sample_rate: rate,
    })
}

/// Validates `bytes` as an MP3 clip: bounded size, a clean run of MPEG Layer III frames from the
/// first frame to the end (an ID3v2 header and an ID3v1 trailer are allowed), at most 30 s.
pub fn validate_mp3(bytes: &[u8]) -> Result<Mp3Info, ClipError> {
    if bytes.is_empty() {
        return Err(ClipError::Empty);
    }
    if bytes.len() > MAX_CLIP_BYTES {
        return Err(ClipError::TooLarge);
    }
    let mut at = 0_usize;
    if bytes.len() >= 10 && &bytes[..3] == b"ID3" {
        let size = bytes[6..10]
            .iter()
            .fold(0_usize, |acc, byte| (acc << 7) | usize::from(byte & 0x7F));
        at = 10 + size;
    }
    let (mut frames, mut micros) = (0_usize, 0_u64);
    while at + 4 <= bytes.len() {
        let header = [bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]];
        let Some(frame) = parse_frame(header) else {
            break;
        };
        if at + frame.length > bytes.len() {
            break;
        }
        frames += 1;
        micros += frame.samples * 1_000_000 / frame.sample_rate;
        at += frame.length;
    }
    if frames < 3 {
        return Err(ClipError::NotMp3);
    }
    let trailer = bytes.len() - at;
    let id3v1 = trailer == 128 && &bytes[at..at + 3] == b"TAG";
    if trailer != 0 && !id3v1 {
        return Err(ClipError::TrailingData);
    }
    let duration_ms = micros / 1_000;
    if duration_ms > MAX_CLIP_MS {
        return Err(ClipError::TooLong);
    }
    Ok(Mp3Info {
        frames,
        duration_ms,
    })
}

/// A validated custom voice pack: MP3 clips by cue key. Cues without a clip fall back to gTTS.
#[derive(Clone, Debug, Default)]
pub struct VoicePack {
    clips: BTreeMap<String, Vec<u8>>,
}

impl VoicePack {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a clip for a known cue key after validating it.
    pub fn insert(&mut self, key: &str, bytes: Vec<u8>) -> Result<Mp3Info, PackError> {
        if !ALL_KEYS.contains(&key) {
            return Err(PackError::UnknownCue(key.to_owned()));
        }
        let info = validate_mp3(&bytes).map_err(|error| PackError::Invalid {
            key: key.to_owned(),
            error,
        })?;
        self.clips.insert(key.to_owned(), bytes);
        Ok(info)
    }

    /// Loads `<key>.mp3` files from a directory. Any invalid or unknown file rejects the whole
    /// pack, so a half-broken pack is never selected.
    pub fn load_dir(dir: &Path) -> Result<Self, PackError> {
        let mut pack = Self::new();
        let entries = std::fs::read_dir(dir).map_err(|_| PackError::Unreadable)?;
        for entry in entries {
            let path = entry.map_err(|_| PackError::Unreadable)?.path();
            let (Some(stem), Some("mp3")) = (
                path.file_stem().and_then(|stem| stem.to_str()),
                path.extension().and_then(|extension| extension.to_str()),
            ) else {
                continue;
            };
            let bytes = std::fs::read(&path).map_err(|_| PackError::Unreadable)?;
            pack.insert(stem, bytes)?;
        }
        if pack.clips.is_empty() {
            return Err(PackError::Empty);
        }
        Ok(pack)
    }

    #[must_use]
    pub fn clip(&self, cue: Cue) -> Option<&[u8]> {
        self.clips.get(cue.key()).map(Vec::as_slice)
    }

    /// Cue keys that fall back to gTTS.
    #[must_use]
    pub fn missing(&self) -> Vec<&'static str> {
        ALL_KEYS
            .iter()
            .copied()
            .filter(|key| !self.clips.contains_key(*key))
            .collect()
    }
}

#[derive(Debug, Eq, Error, PartialEq)]
pub enum PackError {
    #[error("the voice pack folder could not be read")]
    Unreadable,
    #[error("the voice pack has no clips")]
    Empty,
    #[error("`{0}` is not a narration cue")]
    UnknownCue(String),
    #[error("clip `{key}` is not valid: {error}")]
    Invalid { key: String, error: ClipError },
}

/// Where fetched clips are cached. A clip is keyed by language and exact text, so a changed text
/// never reuses a stale recording.
pub trait ClipStore {
    fn read(&self, key: &str) -> Option<Vec<u8>>;
    fn write(&self, key: &str, bytes: &[u8]) -> Result<(), ClipError>;
}

/// The cache key of a clip: BLAKE3 of the language and text.
#[must_use]
pub fn cache_key(lang: &str, text: &str) -> String {
    blake3::hash(format!("graphite.werewolf.clip.v1\n{lang}\n{text}").as_bytes())
        .to_hex()
        .to_string()
}

/// A directory store; writes go through a temporary file and a rename, so a crash never leaves a
/// half-written clip under its final name.
pub struct DirStore {
    dir: PathBuf,
}

impl DirStore {
    #[must_use]
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }
}

impl ClipStore for DirStore {
    fn read(&self, key: &str) -> Option<Vec<u8>> {
        std::fs::read(self.dir.join(format!("{key}.mp3"))).ok()
    }

    fn write(&self, key: &str, bytes: &[u8]) -> Result<(), ClipError> {
        std::fs::create_dir_all(&self.dir).map_err(|_| ClipError::Store)?;
        let temporary = self.dir.join(format!("{key}.tmp"));
        std::fs::write(&temporary, bytes).map_err(|_| ClipError::Store)?;
        std::fs::rename(&temporary, self.dir.join(format!("{key}.mp3")))
            .map_err(|_| ClipError::Store)
    }
}

/// The gTTS request URL for a fixed cue text.
#[must_use]
pub fn gtts_url(lang: &str, text: &str) -> String {
    let mut encoded = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    format!(
        "https://translate.google.com/translate_tts?ie=UTF-8&client=tw-ob&tl={lang}&q={encoded}"
    )
}

/// Where a resolved clip came from.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ClipSource {
    VoicePack,
    CacheHit,
    Fetched,
}

/// Resolves a cue to validated MP3 bytes: the pack clip, else the cached gTTS clip, else a fresh
/// gTTS clip (validated, then cached). A failure means the cue cannot be spoken, which the caller
/// must surface as SYSTEM_PAUSED instead of silently skipping it.
pub async fn resolve_clip<S, F>(
    cue: Cue,
    lang: &str,
    pack: Option<&VoicePack>,
    store: &S,
    fetch: F,
) -> Result<(Vec<u8>, ClipSource), ClipError>
where
    S: ClipStore,
    F: AsyncFnOnce(String) -> Result<Vec<u8>, ClipError>,
{
    if let Some(bytes) = pack.and_then(|pack| pack.clip(cue)) {
        return Ok((bytes.to_vec(), ClipSource::VoicePack));
    }
    let text = cue.text(lang);
    let key = cache_key(lang, &text);
    if let Some(bytes) = store.read(&key)
        && validate_mp3(&bytes).is_ok()
    {
        return Ok((bytes, ClipSource::CacheHit));
    }
    let bytes = fetch(gtts_url(lang, &text)).await?;
    validate_mp3(&bytes)?;
    store.write(&key, &bytes)?;
    Ok((bytes, ClipSource::Fetched))
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::HashMap;

    use super::*;

    /// A valid clip: `frames` MPEG-1 Layer III frames at 128 kbit/s and 44.1 kHz (417 bytes each).
    fn clip(frames: usize) -> Vec<u8> {
        let mut bytes = Vec::new();
        for _ in 0..frames {
            bytes.extend_from_slice(&[0xFF, 0xFB, 0x90, 0x00]);
            bytes.resize(bytes.len() + 413, 0);
        }
        bytes
    }

    #[test]
    fn a_clean_run_of_frames_validates_with_its_duration() {
        let info = validate_mp3(&clip(10)).unwrap();
        assert_eq!(info.frames, 10);
        // 10 x 1152 samples at 44.1 kHz is about 261 ms.
        assert!((260..=262).contains(&info.duration_ms));
    }

    #[test]
    fn id3_tags_are_allowed_and_garbage_is_not() {
        let mut tagged = b"ID3\x03\x00\x00\x00\x00\x00\x04abcd".to_vec();
        tagged.extend(clip(5));
        assert!(validate_mp3(&tagged).is_ok());
        let mut with_v1 = clip(5);
        with_v1.extend_from_slice(b"TAG");
        with_v1.resize(with_v1.len() + 125, 0);
        assert!(validate_mp3(&with_v1).is_ok());
        let mut trailing = clip(5);
        trailing.extend_from_slice(b"not audio at all");
        assert_eq!(validate_mp3(&trailing), Err(ClipError::TrailingData));
    }

    #[test]
    fn non_audio_and_oversized_or_overlong_clips_are_rejected() {
        assert_eq!(validate_mp3(&[]), Err(ClipError::Empty));
        assert_eq!(validate_mp3(b"RIFF....WAVEfmt "), Err(ClipError::NotMp3));
        assert_eq!(
            validate_mp3(&clip(2)),
            Err(ClipError::NotMp3),
            "needs 3 frames"
        );
        assert_eq!(
            validate_mp3(&vec![0; MAX_CLIP_BYTES + 1]),
            Err(ClipError::TooLarge)
        );
        // 1,200 frames is about 31 s, over the 30 s limit but under the size limit.
        assert_eq!(validate_mp3(&clip(1_200)), Err(ClipError::TooLong));
        // A reserved version, a free-format bitrate and a bad sample rate are not accepted.
        for header in [
            [0xFF, 0xEB, 0x90, 0x00],
            [0xFF, 0xFB, 0x00, 0x00],
            [0xFF, 0xFB, 0x9C, 0x00],
        ] {
            assert!(parse_frame(header).is_none());
        }
    }

    #[test]
    fn every_event_cue_has_a_vietnamese_text_a_key_and_secrets_are_never_named() {
        for role in [
            Role::Werewolf,
            Role::Seer,
            Role::Guard,
            Role::Witch,
            Role::Hunter,
            Role::Cupid,
            Role::Villager,
        ] {
            let cue = Cue::Call(role);
            assert!(ALL_KEYS.contains(&cue.key()));
            assert!(!cue.text("vi").is_empty() && !cue.text("en").is_empty());
        }
        assert!(
            Cue::Call(Role::Cupid)
                .text("vi")
                .starts_with("Cupid dậy đi")
        );
        assert_eq!(
            Cue::DawnDeaths(3).text("vi"),
            "Trời sáng rồi, đêm qua có 3 người chết."
        );
        assert_eq!(Cue::DawnDeaths(3).key(), "dawn_deaths_many");
        let dawn = cue_for(&WerewolfEvent::Dawn {
            dead: vec![1, 2],
            alive: 4,
        });
        assert_eq!(dawn, Some(Cue::DawnDeaths(2)));
        assert_eq!(cue_for(&WerewolfEvent::Created), None);
        // Spoken text is fixed: it carries no player names or ids.
        assert!(!Cue::Executed.text("vi").contains("<@"));
    }

    #[test]
    fn a_pack_rejects_unknown_cues_and_bad_audio_and_lists_what_falls_back() {
        let mut pack = VoicePack::new();
        assert_eq!(
            pack.insert("dance", clip(5)),
            Err(PackError::UnknownCue("dance".to_owned()))
        );
        assert!(matches!(
            pack.insert("call_seer", b"nope".to_vec()),
            Err(PackError::Invalid { .. })
        ));
        pack.insert("call_seer", clip(5)).unwrap();
        assert!(pack.clip(Cue::Call(Role::Seer)).is_some());
        assert!(pack.missing().contains(&"night_falls"));
        assert!(!pack.missing().contains(&"call_seer"));
    }

    struct Memory(RefCell<HashMap<String, Vec<u8>>>);

    impl ClipStore for Memory {
        fn read(&self, key: &str) -> Option<Vec<u8>> {
            self.0.borrow().get(key).cloned()
        }

        fn write(&self, key: &str, bytes: &[u8]) -> Result<(), ClipError> {
            self.0.borrow_mut().insert(key.to_owned(), bytes.to_vec());
            Ok(())
        }
    }

    #[tokio::test]
    async fn clips_come_from_the_pack_then_the_cache_then_one_validated_fetch() {
        let store = Memory(RefCell::new(HashMap::new()));
        let fetches = RefCell::new(Vec::new());
        let fetch = async |url: String| {
            fetches.borrow_mut().push(url);
            Ok(clip(6))
        };
        let (_, source) = resolve_clip(Cue::NightFalls, "vi", None, &store, fetch)
            .await
            .unwrap();
        assert_eq!(source, ClipSource::Fetched);
        let (_, source) = resolve_clip(Cue::NightFalls, "vi", None, &store, fetch)
            .await
            .unwrap();
        assert_eq!(source, ClipSource::CacheHit);
        assert_eq!(fetches.borrow().len(), 1, "the second call never fetches");
        assert!(fetches.borrow()[0].contains("tl=vi&q=Tr%E1%BB%9Di"));

        let mut pack = VoicePack::new();
        pack.insert("night_falls", clip(5)).unwrap();
        let (_, source) = resolve_clip(Cue::NightFalls, "vi", Some(&pack), &store, fetch)
            .await
            .unwrap();
        assert_eq!(source, ClipSource::VoicePack);
    }

    #[tokio::test]
    async fn a_failed_or_invalid_fetch_is_an_error_and_nothing_bad_is_cached() {
        let store = Memory(RefCell::new(HashMap::new()));
        let failing = async |_: String| Err(ClipError::Fetch);
        assert_eq!(
            resolve_clip(Cue::DayOpens, "vi", None, &store, failing)
                .await
                .unwrap_err(),
            ClipError::Fetch
        );
        let junk = async |_: String| Ok(b"<html>captcha</html>".to_vec());
        assert_eq!(
            resolve_clip(Cue::DayOpens, "vi", None, &store, junk)
                .await
                .unwrap_err(),
            ClipError::NotMp3
        );
        assert!(store.0.borrow().is_empty());
        // A corrupt cached file is ignored and replaced by a fresh validated fetch.
        let key = cache_key("vi", &Cue::DayOpens.text("vi"));
        store.write(&key, b"corrupt").unwrap();
        let good = async |_: String| Ok(clip(4));
        let (_, source) = resolve_clip(Cue::DayOpens, "vi", None, &store, good)
            .await
            .unwrap();
        assert_eq!(source, ClipSource::Fetched);
    }

    #[test]
    fn the_cache_key_changes_with_language_and_text() {
        assert_ne!(cache_key("vi", "a"), cache_key("en", "a"));
        assert_ne!(cache_key("vi", "a"), cache_key("vi", "b"));
        assert_eq!(cache_key("vi", "a"), cache_key("vi", "a"));
    }
}
