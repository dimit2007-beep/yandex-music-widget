//! Shared data types and persisted settings.

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn user_dir() -> PathBuf {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("yandex-music-widget")
}

pub fn log_line(file: &str, msg: &str) {
    let dir = user_dir();
    let _ = fs::create_dir_all(&dir);
    let path = dir.join(file);
    let stamp = chrono::Local::now().format("%H:%M:%S").to_string();
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(&path) {
        use std::io::Write;
        let _ = writeln!(f, "{} {}", stamp, msg);
    }
}

pub fn load_json<T: for<'de> Deserialize<'de> + Default>(name: &str) -> T {
    let path = user_dir().join(name);
    fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str::<T>(&s).ok())
        .unwrap_or_default()
}

pub fn save_json<T: Serialize>(name: &str, value: &T) {
    let dir = user_dir();
    let _ = fs::create_dir_all(&dir);
    if let Ok(text) = serde_json::to_string_pretty(value) {
        let _ = fs::write(dir.join(name), text);
    }
}

// ---------------------------------------------------------------------------
// UI settings
// ---------------------------------------------------------------------------

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct UiConfig {
    pub buttons: bool,
    pub opacity: u8,
    pub locked: bool,
    pub display: String,
}

impl Default for UiConfig {
    fn default() -> Self {
        Self {
            buttons: true,
            opacity: 25,
            locked: false,
            display: "top".into(),
        }
    }
}

impl UiConfig {
    pub fn is_desktop(&self) -> bool {
        self.display == "desktop"
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct LyricsUiConfig {
    pub opacity: u8,
    pub locked: bool,
    #[serde(rename = "noText")]
    pub no_text: String,
}

impl Default for LyricsUiConfig {
    fn default() -> Self {
        Self {
            opacity: 25,
            locked: false,
            no_text: "search".into(),
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ClockUiConfig {
    pub opacity: u8,
    pub locked: bool,
    pub display: String,
}

impl Default for ClockUiConfig {
    fn default() -> Self {
        Self {
            opacity: 25,
            locked: false,
            display: "top".into(),
        }
    }
}

#[derive(Clone, Copy, Serialize, Deserialize, Debug, Default)]
pub struct Bounds {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Bounds {
    pub fn new(x: f64, y: f64, width: f64, height: f64) -> Self {
        Self { x, y, width, height }
    }
    pub fn x_i(&self) -> i32 {
        self.x.round() as i32
    }
    pub fn y_i(&self) -> i32 {
        self.y.round() as i32
    }
    pub fn w_i(&self) -> i32 {
        self.width.round() as i32
    }
    pub fn h_i(&self) -> i32 {
        self.height.round() as i32
    }
}

pub const OPACITIES: [u8; 8] = [0, 5, 10, 25, 40, 60, 80, 100];

pub fn opacity_label(v: u8) -> String {
    if v >= 100 {
        "Непрозрачный (100%)".into()
    } else if v == 0 {
        "Полностью прозрачный (0%)".into()
    } else {
        format!("Дымка {}%", v)
    }
}

// ---------------------------------------------------------------------------
// Playback state
// ---------------------------------------------------------------------------

/// Raw sample from a source (CDP, SMTC or empty), before REST enrichment.
#[derive(Clone, Default, Debug)]
pub struct RawSample {
    pub track_id: Option<String>,
    pub title: Option<String>,
    pub artists: Option<String>,
    pub album: Option<String>,
    pub cover: Option<String>,
    pub album_href: Option<String>,
    pub duration_ms: i64,
    pub progress_ms: i64,
    pub timestamp_ms: i64,
    pub received_at: i64,
    pub paused: bool,
    pub liked: Option<bool>,
    pub playback_speed: Option<f64>,
    pub source: String,
}

/// Enriched state delivered to the UI.
#[derive(Clone, Default, Debug)]
pub struct TrackState {
    pub track_id: Option<String>,
    pub title: Option<String>,
    pub artists: Option<String>,
    pub album: Option<String>,
    pub cover: Option<String>,
    pub duration_ms: i64,
    pub progress_ms: i64,
    pub playback_speed: f64,
    pub timestamp_ms: i64,
    pub received_at: i64,
    pub paused: bool,
    pub liked: bool,
    pub source: String,
}

#[derive(Clone, Debug)]
pub struct TrackMeta {
    pub title: Option<String>,
    pub artists: String,
    pub album: Option<String>,
    pub cover: Option<String>,
    pub duration_ms: i64,
}

// ---------------------------------------------------------------------------
// Lyrics
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LyricLine {
    #[serde(rename = "timeMs", default)]
    pub time_ms: Option<i64>,
    pub text: String,
}

#[derive(Clone, Debug, Default)]
pub struct LyricsResult {
    pub ok: bool,
    pub text: String,
    pub lines: Vec<LyricLine>,
    pub synced: bool,
    pub source: Option<String>,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct LyricsTrack {
    pub track_id: Option<String>,
    pub title: Option<String>,
    pub artists: Option<String>,
    pub duration_ms: i64,
}

impl LyricsTrack {
    pub fn from_state(ts: &TrackState) -> Option<Self> {
        let title = ts.title.clone().filter(|t| !t.is_empty())?;
        Some(Self {
            track_id: ts.track_id.clone(),
            title: Some(title),
            artists: ts.artists.clone(),
            duration_ms: ts.duration_ms,
        })
    }

    pub fn key(&self) -> Option<String> {
        let title = self.title.as_deref().filter(|t| !t.is_empty())?;
        if let Some(id) = self.track_id.as_deref().filter(|s| !s.is_empty()) {
            return Some(format!("id:{}", id));
        }
        Some(format!(
            "q:{}|{}",
            title.to_lowercase(),
            self.artists.clone().unwrap_or_default().to_lowercase()
        ))
    }
}

/// State of the lyrics window / service as seen by the UI.
#[derive(Clone, Debug, Default)]
pub struct LyricsUiState {
    pub track: Option<LyricsTrack>,
    pub status: String, // empty | loading | searching | ready | none | error
    pub text: Option<String>,
    pub lines: Option<Vec<LyricLine>>,
    pub synced: bool,
    pub reason: Option<String>,
    pub source: Option<String>,
    pub searched_online: bool,
}

impl LyricsUiState {
    pub fn empty() -> Self {
        Self {
            status: "empty".into(),
            ..Default::default()
        }
    }
}
