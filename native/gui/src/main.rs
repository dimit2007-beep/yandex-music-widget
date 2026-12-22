//! Native Yandex Music widget entry point (`ym-widget.exe`).
//! Replaces the Electron runtime: one process with layered Win32 windows.

#![windows_subsystem = "windows"]
#![allow(dead_code)]

mod api;
mod auth;
mod cdp;
mod engine;
mod lyrics;
mod paint;
mod smtc;
mod state;
mod ui_lyrics;
mod ui_widget;
mod win;

use crate::cdp::CdpStatus;
use crate::engine::{Ev, UiEv, UiSink};
use crate::lyrics::LyricsService;
use crate::state::{log_line, Bounds, UiConfig};
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

const WM_APP_WAKE: u32 = 0x8000 + 1;

#[link(name = "user32")]
extern "system" {
    fn SetProcessDPIAware() -> i32;
}

fn resource_path(name: &str) -> String {
    let exe = std::env::current_exe().unwrap_or_default();
    let dir = exe.parent().map(|p| p.to_path_buf()).unwrap_or_default();
    let candidates = [
        dir.join(name),
        dir.join("resources").join("app").join(name),
        dir.join("..").join(name),
        dir.join("..").join("resources").join("app").join(name),
        // dev build: native/gui/target/release -> repo root
        dir.join("..").join("..").join("..").join("..").join(name),
    ];
    for c in candidates {
        if c.is_file() {
            return c.to_string_lossy().to_string();
        }
    }
    dir.join(name).to_string_lossy().to_string()
}

/// `YMMusicWidget.exe --clock`: forward to the native clock binary next to us.
fn launch_clock() -> bool {
    let exe = std::env::current_exe().unwrap_or_default();
    let dir = exe.parent().map(|p| p.to_path_buf()).unwrap_or_default();
    for rel in ["YMClock.exe", "ym-clock.exe", "app\\YMClock.exe"] {
        let p = dir.join(rel);
        if p.is_file() {
            win::spawn_detached(&p.to_string_lossy(), &[]);
            return true;
        }
    }
    false
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--clock") {
        if !launch_clock() {
            log_line("widget.log", "[clock] YMClock.exe не найден рядом");
        }
        return;
    }
    unsafe {
        SetProcessDPIAware();
    }
    win::enable_dark_menus();
    let is_replace = args.iter().any(|a| a == "--replace");

    let (tx, rx) = mpsc::channel::<UiEv>();
    let hwnd_holder = Arc::new(AtomicIsize::new(0));
    let wake: Arc<dyn Fn() + Send + Sync> = {
        let holder = hwnd_holder.clone();
        Arc::new(move || {
            let h = holder.load(Ordering::Relaxed);
            if h != 0 {
                win::post_message(h, WM_APP_WAKE, 0, 0);
            }
        })
    };

    let mut inst_guard: Option<win::SingleInstance> = None;
    let mut tries = 0;
    loop {
        let tx_cb = tx.clone();
        let wake_cb = wake.clone();
        let res = win::acquire_single_instance("widget", move || {
            let _ = tx_cb.send(UiEv::ShowRequested);
            (wake_cb)();
        });
        match res {
            win::InstanceResult::First(g) => {
                inst_guard = Some(g);
                break;
            }
            win::InstanceResult::AlreadyRunning => {
                if is_replace && tries < 40 {
                    tries += 1;
                    thread::sleep(Duration::from_millis(50));
                    continue;
                }
                if win::notify_first_instance("widget") {
                    log_line(
                        "widget.log",
                        "[single] виджет уже запущен — попросил показать окно, выходим",
                    );
                    return;
                }
                log_line(
                    "widget.log",
                    "[single] лок не взят, но живого экземпляра не нашли — работаем без единственности",
                );
                break;
            }
        }
    }
    let _inst_guard = inst_guard;

    let ui: UiConfig = state::load_json("ui.json");
    let scale = paint::dpi_scale();
    let min_w = (300.0 * scale).round().max(1.0);
    let min_h = (96.0 * scale).round().max(1.0);
    let saved: Bounds = state::load_json("window.json");
    let bounds = if saved.width > 0.0 && saved.height > 0.0 {
        let phys = Bounds::new(
            saved.x * scale,
            saved.y * scale,
            saved.width * scale,
            saved.height * scale,
        );
        win::fit_bounds(&phys)
            .map(|b| Bounds::new(b.x, b.y, b.width.max(min_w), b.height.max(min_h)))
    } else {
        None
    }
    .unwrap_or_else(|| {
        win::default_bounds(430.0 * scale, 118.0 * scale, 24.0 * scale)
    });

    let token = auth::load_token();
    let icon_path = resource_path("icon.ico");
    let service = Arc::new(LyricsService::new());
    let (ev_tx, ev_rx) = mpsc::channel::<Ev>();
    let Some(hwnd) = ui_widget::start(ui_widget::StartArgs {
        ui,
        bounds,
        rx,
        tx: tx.clone(),
        engine_tx: ev_tx.clone(),
        wake: wake.clone(),
        token: token.clone(),
        icon_path,
        service,
    }) else {
        log_line("widget.log", "[main] ui_widget::start failed");
        return;
    };
    hwnd_holder.store(hwnd, Ordering::Relaxed);

    let no_svcs = std::env::var_os("YM_NO_SVCS").map_or(false, |v| !v.is_empty());
    if !no_svcs {
        let (cdp_tx, cdp_rx) = mpsc::channel::<cdp::CdpCmd>();
        let cdp_status = Arc::new(CdpStatus::new());
        let wake_engine = wake.clone();
        let ui_sink = UiSink::new(tx.clone(), move || (wake_engine)());
        engine::spawn_engine(
            ui_sink,
            ev_tx.clone(),
            ev_rx,
            cdp_tx,
            cdp_status.clone(),
            token,
        );
        cdp::spawn_cdp(ev_tx.clone(), cdp_rx, cdp_status.clone());
        cdp::spawn_ym_guard(cdp_status);
        smtc::spawn_smtc(ev_tx);
        let (fg_tx, fg_rx) = mpsc::channel::<&'static str>();
        win::spawn_foreground_watcher(win::own_pid(), fg_tx);
        let tx_fg = tx.clone();
        let wake_fg = wake.clone();
        thread::spawn(move || {
            while let Ok(mode) = fg_rx.recv() {
                let _ = tx_fg.send(UiEv::FgMode(mode));
                (wake_fg)();
            }
        });
    } else {
        log_line("widget.log", "[main] YM_NO_SVCS set — services disabled");
    }

    // Make sure the initial foreground mode reaches the widget.
    let mode = win::foreground_mode(win::own_pid());
    let _ = tx.send(UiEv::FgMode(mode));
    wake();

    win::message_loop();
}
