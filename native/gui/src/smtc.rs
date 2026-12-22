//! Windows SMTC watcher (port of `native/src/main.rs::run_smtc` +
//! `SmtcWatcher` from `smtc.js`): polls the media sessions every 3 seconds,
//! prefers Yandex Music, and sends `Ev::Smtc(Some(sample))` as a heartbeat.
//! One `Ev::Smtc(None)` is emitted when a previously seen track disappears.

use crate::engine::Ev;
use crate::state::{now_ms, RawSample};
use std::sync::mpsc::Sender;
use std::thread;
use std::time::Duration;
use windows::Media::Control::GlobalSystemMediaTransportControlsSessionManager;
use windows::Media::Control::GlobalSystemMediaTransportControlsSessionPlaybackStatus;

fn smtc_tick(tx: &Sender<Ev>, had_title: &mut bool) {
    let manager = match GlobalSystemMediaTransportControlsSessionManager::RequestAsync()
        .and_then(|op| op.get())
    {
        Ok(m) => m,
        Err(_) => return,
    };
    let sessions = match manager.GetSessions() {
        Ok(s) => s,
        Err(_) => return,
    };
    let count = sessions.Size().unwrap_or(0);
    let mut chosen = None;
    for i in 0..count {
        if let Ok(s) = sessions.GetAt(i) {
            let app = s
                .SourceAppUserModelId()
                .map(|h| h.to_string_lossy())
                .unwrap_or_default();
            if app.to_lowercase().contains("yandex") {
                chosen = Some(s);
                break;
            }
        }
    }
    if chosen.is_none() && count > 0 {
        chosen = sessions.GetAt(0).ok();
    }

    let mut printed = false;
    if let Some(session) = chosen {
        if let Ok(op) = session.TryGetMediaPropertiesAsync() {
            if let Ok(mp) = op.get() {
                let title = mp.Title().map(|h| h.to_string_lossy()).unwrap_or_default();
                if !title.is_empty() {
                    let artist = mp.Artist().map(|h| h.to_string_lossy()).unwrap_or_default();
                    let album = mp.AlbumTitle().map(|h| h.to_string_lossy()).unwrap_or_default();
                    let paused = match session.GetPlaybackInfo() {
                        Ok(info) => info
                            .PlaybackStatus()
                            .map(|st| {
                                st != GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing
                            })
                            .unwrap_or(true),
                        Err(_) => true,
                    };
                    let (progress_ms, duration_ms) = match session.GetTimelineProperties() {
                        Ok(tl) => {
                            let pos = tl.Position().map(|t| t.Duration / 10_000).unwrap_or(0);
                            let end = tl.EndTime().map(|t| t.Duration / 10_000).unwrap_or(0);
                            (pos, end)
                        }
                        Err(_) => (0, 0),
                    };
                    let now = now_ms();
                    let sample = RawSample {
                        track_id: None,
                        title: Some(title),
                        artists: if artist.is_empty() { None } else { Some(artist) },
                        album: if album.is_empty() { None } else { Some(album) },
                        cover: None,
                        album_href: None,
                        duration_ms,
                        progress_ms,
                        timestamp_ms: now,
                        received_at: now,
                        paused,
                        liked: None,
                        playback_speed: None,
                        source: "smtc".into(),
                    };
                    let _ = tx.send(Ev::Smtc(Some(sample)));
                    *had_title = true;
                    printed = true;
                }
            }
        }
    }
    if !printed && *had_title {
        *had_title = false;
        let _ = tx.send(Ev::Smtc(None));
    }
}

pub fn spawn_smtc(tx: Sender<Ev>) {
    thread::spawn(move || {
        let mut had_title = false;
        loop {
            smtc_tick(&tx, &mut had_title);
            thread::sleep(Duration::from_millis(3000));
        }
    });
}
