//! State aggregation engine: receives raw samples from CDP / SMTC, enriches
//! them through the REST API and delivers the final `TrackState` to the UI.
//! Port of `deliverState` / `onCdpState` / `onSmtcState` / `ctl:*` from `main.js`.

use crate::api::YMApi;
use crate::cdp::{CdpAction, CdpCmd, CdpStatus};
use crate::state::*;
use std::sync::mpsc::{Receiver, Sender};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

/// Events consumed by the engine worker thread.
pub enum Ev {
    Cdp(RawSample),
    Smtc(Option<RawSample>),
    /// Like button clicked. `track_id` is `None` when the click came from a CDP
    /// state (the renderer passes `null` there and expects a DOM click).
    SetLike {
        track_id: Option<String>,
        target: bool,
    },
    Login {
        token: String,
    },
    Logout,
    /// Transport control (play/pause, prev, next, like): CDP when the desktop
    /// app is fresh, media keys otherwise.
    Ctl(CdpAction),
}

/// Events delivered to the UI thread; `UiSink::send` also wakes egui.
#[derive(Debug)]
pub enum UiEv {
    State(TrackState),
    Auth {
        ok: bool,
    },
    ApiDead,
    LikeDone {
        target: bool,
        ok: bool,
    },
    LyricsLoaded {
        seq: u64,
        online: bool,
        result: LyricsResult,
    },
    CoverLoaded {
        url: String,
        bytes: Option<Vec<u8>>,
    },
    FgMode(&'static str),
    TrayCmd(u32),
    ShowRequested,
    Token(String),
    Log(String),
}

#[derive(Clone)]
pub struct UiSink {
    tx: Sender<UiEv>,
    wake: Arc<dyn Fn() + Send + Sync>,
}

impl UiSink {
    pub fn new(tx: Sender<UiEv>, wake: impl Fn() + Send + Sync + 'static) -> Self {
        Self {
            tx,
            wake: Arc::new(wake),
        }
    }

    pub fn send(&self, ev: UiEv) {
        let _ = self.tx.send(ev);
        (self.wake)();
    }

    pub fn sender(&self) -> Sender<UiEv> {
        self.tx.clone()
    }

    pub fn wake_fn(&self) -> Arc<dyn Fn() + Send + Sync> {
        self.wake.clone()
    }
}

fn album_id_from_href(href: &str) -> Option<String> {
    let pos = href.find("albumId=")? + "albumId=".len();
    let digits: String = href[pos..]
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    if digits.is_empty() {
        None
    } else {
        Some(digits)
    }
}

/// «Артисты — Трек» одним полем: отрезать префикс артиста и разделители.
fn strip_artist_prefix(title: &str, artists: &str) -> Option<String> {
    if artists.is_empty() {
        return None;
    }
    let rest = title.strip_prefix(artists)?;
    Some(
        rest.trim_start_matches(|c: char| c.is_whitespace() || c == '—' || c == '–' || c == '-')
            .to_string(),
    )
}

pub struct Engine {
    ui: UiSink,
    cdp_tx: Sender<CdpCmd>,
    cdp_status: Arc<CdpStatus>,
    api: Option<YMApi>,
    last_cdp_at: i64,
    last_pushed_at: i64,
    notified_dead: bool,
}

impl Engine {
    fn choose_cdp(&self) -> bool {
        self.cdp_status.fresh() && now_ms() - self.last_cdp_at < 30_000
    }

    fn deliver_state(&mut self, st: RawSample, source: &str) {
        let dom_liked = st.liked;
        let mut liked = dom_liked.unwrap_or(false);
        let mut track_id = st.track_id.clone().filter(|s| !s.is_empty());
        let mut track: Option<TrackMeta> = None;

        if let (Some(api), Some(tid)) = (self.api.as_mut(), track_id.clone()) {
            track = api.get_track(&tid);
            if dom_liked.is_none() {
                liked = api
                    .get_liked_ids()
                    .map(|ids| ids.contains(&tid))
                    .unwrap_or(false);
            }
        }

        let mut artists = track
            .as_ref()
            .and_then(|t| {
                if t.artists.is_empty() {
                    None
                } else {
                    Some(t.artists.clone())
                }
            })
            .or_else(|| st.artists.clone().filter(|s| !s.is_empty()));

        // CDP даёт albumId: добираем артистов через REST альбома
        if artists.is_none() {
            if let (Some(href), Some(api)) = (st.album_href.as_deref(), self.api.as_mut()) {
                if let Some(id) = album_id_from_href(href) {
                    if let Some(alb) = api.get_album(&id) {
                        if !alb.artists.is_empty() {
                            artists = Some(alb.artists);
                        }
                    }
                }
            }
        }

        // CDP не даёт trackId — ищем трек по названию (каноничный title + для лайка)
        if track_id.is_none() {
            if let (Some(title), Some(api)) = (st.title.clone().filter(|s| !s.is_empty()), self.api.as_mut()) {
                track_id = api.find_track(&title, artists.as_deref());
                if track_id.is_some() && track.is_none() {
                    track = track_id.as_deref().and_then(|id| api.get_track(id));
                }
                if let Some(tid) = track_id.clone() {
                    if dom_liked.is_none() {
                        liked = api
                            .get_liked_ids()
                            .map(|ids| ids.contains(&tid))
                            .unwrap_or(false);
                    }
                }
            }
        }

        // Засада: бар приложения иногда даёт «Артисты — Трек» одним полем.
        let mut title = track
            .as_ref()
            .and_then(|t| t.title.clone().filter(|s| !s.is_empty()))
            .or_else(|| st.title.clone().filter(|s| !s.is_empty()));
        if track.is_none() {
            if let (Some(t), Some(a)) = (title.as_mut(), artists.as_deref()) {
                if let Some(stripped) = strip_artist_prefix(t, a) {
                    *t = stripped;
                }
            }
        }

        // Устаревший сэмпл не должен перезаписывать более свежий
        if st.received_at != 0 && st.received_at < self.last_pushed_at {
            log_line(
                "widget.log",
                &format!("[state] пропущен устаревший сэмпл ({})", source),
            );
            return;
        }
        if st.received_at != 0 {
            self.last_pushed_at = st.received_at;
        }

        let track_duration = track.as_ref().map(|t| t.duration_ms).unwrap_or(0);
        let payload = TrackState {
            track_id,
            title,
            artists,
            album: track
                .as_ref()
                .and_then(|t| t.album.clone().filter(|s| !s.is_empty()))
                .or_else(|| st.album.clone().filter(|s| !s.is_empty())),
            cover: track
                .as_ref()
                .and_then(|t| t.cover.clone().filter(|s| !s.is_empty()))
                .or_else(|| st.cover.clone().filter(|s| !s.is_empty())),
            duration_ms: if track_duration != 0 {
                track_duration
            } else {
                st.duration_ms
            },
            progress_ms: st.progress_ms,
            playback_speed: st.playback_speed.unwrap_or(1.0),
            timestamp_ms: if st.timestamp_ms != 0 {
                st.timestamp_ms
            } else {
                st.received_at
            },
            received_at: st.received_at,
            paused: st.paused,
            liked,
            source: source.to_string(),
        };
        self.ui.send(UiEv::State(payload));

        if self.api.as_ref().map_or(false, |a| a.dead) && !self.notified_dead {
            self.notified_dead = true;
            self.ui.send(UiEv::ApiDead);
        }
    }

    fn handle_set_like(&mut self, track_id: Option<String>, target: bool) {
        let mut ok = false;
        if self.choose_cdp() {
            let (reply_tx, reply_rx) = std::sync::mpsc::channel();
            let sent = self
                .cdp_tx
                .send(CdpCmd {
                    action: CdpAction::ToggleLike,
                    reply: reply_tx,
                })
                .is_ok();
            if sent {
                if let Ok(true) = reply_rx.recv_timeout(Duration::from_secs(5)) {
                    ok = true;
                }
            }
        }
        if !ok {
            let tid = track_id.filter(|s| !s.is_empty());
            if let (Some(api), Some(tid)) = (self.api.as_mut(), tid) {
                match api.set_like(&tid, target) {
                    Ok(()) => ok = true,
                    Err(e) => log_line("widget.log", &format!("[api] лайк: {}", e)),
                }
            }
        }
        self.ui.send(UiEv::LikeDone { target, ok });
    }

    fn login(&mut self, token: String) {
        self.api = Some(YMApi::new(token));
        self.last_cdp_at = 0;
        self.last_pushed_at = 0;
        self.notified_dead = false;
        self.ui.send(UiEv::Auth { ok: true });
    }

    fn logout(&mut self) {
        self.api = None;
        self.last_cdp_at = 0;
        self.last_pushed_at = 0;
        self.notified_dead = false;
        self.ui.send(UiEv::Auth { ok: false });
    }
}

pub fn spawn_engine(
    ui: UiSink,
    ev_tx: Sender<Ev>,
    ev_rx: Receiver<Ev>,
    cdp_tx: Sender<CdpCmd>,
    cdp_status: Arc<CdpStatus>,
    token: Option<String>,
) {
    thread::spawn(move || {
        let mut eng = Engine {
            ui: ui.clone(),
            cdp_tx,
            cdp_status,
            api: token.map(YMApi::new),
            last_cdp_at: 0,
            last_pushed_at: 0,
            notified_dead: false,
        };
        if eng.api.is_some() {
            ui.send(UiEv::Auth { ok: true });
        }
        while let Ok(ev) = ev_rx.recv() {
            match ev {
                Ev::Cdp(sample) => {
                    eng.last_cdp_at = now_ms();
                    eng.deliver_state(sample, "cdp");
                }
                Ev::Smtc(opt) => {
                    if eng.cdp_status.fresh() {
                        continue;
                    }
                    match opt {
                        None => {
                            if now_ms() - eng.last_cdp_at > 15_000 {
                                eng.deliver_state(
                                    RawSample {
                                        paused: true,
                                        ..Default::default()
                                    },
                                    "empty",
                                );
                            }
                        }
                        Some(mut st) => {
                            st.track_id = None;
                            st.cover = None;
                            st.album_href = None;
                            st.liked = None;
                            st.playback_speed = None;
                            st.source = "smtc".into();
                            eng.deliver_state(st, "smtc");
                        }
                    }
                }
                Ev::SetLike { track_id, target } => eng.handle_set_like(track_id, target),
                Ev::Login { token } => eng.login(token),
                Ev::Logout => eng.logout(),
                Ev::Ctl(action) => {
                    if eng.choose_cdp() {
                        let (rtx, rrx) = std::sync::mpsc::channel();
                        let act = match action {
                            CdpAction::PlayPause => CdpAction::PlayPause,
                            CdpAction::Next => CdpAction::Next,
                            CdpAction::Prev => CdpAction::Prev,
                            CdpAction::ToggleLike => CdpAction::ToggleLike,
                        };
                        if eng.cdp_tx.send(CdpCmd { action: act, reply: rtx }).is_ok() {
                            let _ = rrx.recv_timeout(Duration::from_secs(3));
                        }
                    } else {
                        let key = match action {
                            CdpAction::Next => "next",
                            CdpAction::Prev => "prev",
                            _ => "playPause",
                        };
                        crate::win::send_media_key(key);
                    }
                }
            }
        }
        drop(ev_tx);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_prefix_works() {
        assert_eq!(
            strip_artist_prefix("Кино — Группа крови", "Кино").as_deref(),
            Some("Группа крови")
        );
        assert_eq!(strip_artist_prefix("Группа крови", "Кино"), None);
        assert_eq!(strip_artist_prefix("Кино - Песня", "Кино").as_deref(), Some("Песня"));
    }

    #[test]
    fn album_id_parsing() {
        assert_eq!(
            album_id_from_href("/album?albumId=12345&from=x").as_deref(),
            Some("12345")
        );
        assert_eq!(album_id_from_href("/album?foo=1"), None);
    }
}
