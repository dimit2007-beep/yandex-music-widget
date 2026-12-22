//! Native main widget window: playback pill with cover, title/artist, progress
//! bar, controls, hover/drag/click-through and context menus. Mirrors
//! `renderer.js` + `styles.css` + window/menu parts of `main.js`.

use crate::auth;
use crate::cdp::CdpAction;
use crate::engine::{Ev, UiEv};
use crate::lyrics::LyricsService;
use crate::paint::{self, Canvas};
use crate::state::{
    self, log_line, now_ms, Bounds, LyricsResult, LyricsTrack, LyricsUiConfig, LyricsUiState,
    TrackState, UiConfig, OPACITIES,
};
use crate::ui_lyrics;
use crate::win::{self, Hwnd, MenuEntry};
use image::RgbaImage;
use std::cell::RefCell;
use std::io::Read;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

const WM_DESTROY: u32 = 0x0002;
const WM_CLOSE: u32 = 0x0010;
const WM_COMMAND: u32 = 0x0111;
const WM_SETCURSOR: u32 = 0x0020;
const WM_MOUSEACTIVATE: u32 = 0x0021;
const WM_TIMER: u32 = 0x0113;
const WM_MOUSEMOVE: u32 = 0x0200;
const WM_LBUTTONDOWN: u32 = 0x0201;
const WM_LBUTTONUP: u32 = 0x0202;
const WM_RBUTTONUP: u32 = 0x0205;
const WM_CAPTURECHANGED: u32 = 0x0215;
const WM_APP_WAKE: u32 = 0x8000 + 1;
const MA_NOACTIVATE: isize = 3;
const TIMER_TICK: usize = 1;
const TIMER_HOVER: usize = 2;
const VK_LBUTTON: i32 = 0x01;

const BG: [f32; 3] = [14.0 / 255.0, 14.0 / 255.0, 18.0 / 255.0];
const TEXT: [f32; 3] = [242.0 / 255.0, 242.0 / 255.0, 245.0 / 255.0];
const ACCENT: [f32; 3] = [1.0, 0.8, 0.0];
const ACCENT2: [f32; 3] = [1.0, 0.847, 0.302];
const LIKE: [f32; 3] = [1.0, 0.302, 0.302];
const SOFT: [f32; 3] = [0x1d as f32 / 255.0, 0x1d as f32 / 255.0, 0x22 as f32 / 255.0];
const SOFT_HOVER: [f32; 3] = [0x2c as f32 / 255.0, 0x2c as f32 / 255.0, 0x34 as f32 / 255.0];
const MAIN_FG: [f32; 3] = [0x14 as f32 / 255.0, 0x14 as f32 / 255.0, 0x14 as f32 / 255.0];
const COVER_BG: [f32; 3] = [0x26 as f32 / 255.0, 0x26 as f32 / 255.0, 0x2c as f32 / 255.0];
const BAR_BG: [f32; 3] = [0x2b as f32 / 255.0, 0x2b as f32 / 255.0, 0x33 as f32 / 255.0];

const GLYPH_HEART: &str = "\u{EB51}";
const GLYPH_HEART_FILL: &str = "\u{EB52}";
const GLYPH_PLAY: &str = "\u{E768}";
const GLYPH_PAUSE: &str = "\u{E769}";
const GLYPH_PREV: &str = "\u{E892}";
const GLYPH_NEXT: &str = "\u{E893}";

struct Fonts {
    title: isize,
    artist: isize,
    time: isize,
    icon: isize,
    icon_main: isize,
}

impl Fonts {
    fn new(scale: f64) -> Self {
        let px = |v: f64| (v * scale).round().max(1.0) as f32;
        Self {
            // CSS `font-weight: 600` on the target setup renders the title in
            // the bold face; keep the native weight at 700 so it matches.
            title: paint::create_font(px(15.0), 700, "Segoe UI"),
            artist: paint::create_font(px(13.0), 400, "Segoe UI"),
            time: paint::create_font(px(13.0), 400, "Segoe UI"),
            icon: paint::create_font(px(15.0), 400, "Segoe MDL2 Assets"),
            icon_main: paint::create_font(px(20.0), 400, "Segoe MDL2 Assets"),
        }
    }
}

impl Drop for Fonts {
    fn drop(&mut self) {
        for f in [self.title, self.artist, self.time, self.icon, self.icon_main] {
            paint::delete_font(f);
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Layout {
    cover: (f32, f32, f32),
    info_x: f32,
    info_w: f32,
    title_y: f32,
    title_lh: f32,
    artist_y: f32,
    artist_lh: f32,
    row_y: f32,
    row_h: f32,
    bar_x: f32,
    bar_y: f32,
    bar_w: f32,
    bar_h: f32,
    time_x: f32,
    time_w: f32,
    btns: [(f32, f32, f32); 4],
    has_btns: bool,
}

/// Layout in physical pixels; the CSS values are DIP and scaled by `s`.
fn layout(w: i32, h: i32, s: f32, buttons: bool) -> Layout {
    let wd = w as f32 / s;
    let hd = h as f32 / s;
    let cover_size = 72.0;
    let cover = (12.0 * s, ((hd - cover_size) * 0.5) * s, cover_size * s);
    let info_x_d = 96.0;
    let info_w_d = (wd - 108.0 - if buttons { 174.0 } else { 0.0 }).max(20.0);
    let total = 20.0 + 5.0 + 17.4 + 5.0 + 3.0 + 17.4;
    let top = (hd - total) * 0.5;
    let title_y_d = top;
    let artist_y_d = top + 20.0 + 5.0;
    let row_y_d = artist_y_d + 17.4 + 5.0 + 3.0;
    let row_h_d = 17.4;
    let bar_w_d = (info_w_d - 74.0 - 8.0).max(0.0);
    let bar_y_d = row_y_d + (row_h_d - 4.0) * 0.5;
    let time_x_d = info_x_d + info_w_d - 74.0;
    let start = wd - 12.0 - 162.0;
    let cy = hd * 0.5;
    let btns = [
        ((start + 17.0) * s, cy * s, 34.0 * s),
        ((start + 57.0) * s, cy * s, 34.0 * s),
        ((start + 101.0) * s, cy * s, 42.0 * s),
        ((start + 145.0) * s, cy * s, 34.0 * s),
    ];
    Layout {
        cover,
        info_x: info_x_d * s,
        info_w: info_w_d * s,
        title_y: title_y_d * s,
        title_lh: 20.0 * s,
        artist_y: artist_y_d * s,
        artist_lh: 17.4 * s,
        row_y: row_y_d * s,
        row_h: row_h_d * s,
        bar_x: info_x_d * s,
        bar_y: bar_y_d * s,
        bar_w: bar_w_d * s,
        bar_h: 4.0 * s,
        time_x: time_x_d * s,
        time_w: 74.0 * s,
        btns,
        has_btns: buttons,
    }
}

fn hit_button(l: &Layout, lx: f32, ly: f32) -> i8 {
    if !l.has_btns {
        return -1;
    }
    for (i, &(cx, cy, sz)) in l.btns.iter().enumerate() {
        let dx = lx - cx;
        let dy = ly - cy;
        let r = sz * 0.5;
        if dx * dx + dy * dy <= r * r {
            return i as i8;
        }
    }
    -1
}

const EDGE_L: u8 = 1;
const EDGE_R: u8 = 2;
const EDGE_T: u8 = 4;
const EDGE_B: u8 = 8;

/// Border zone for resizing (physical pixels). 0 when the edge is not hit.
fn edge_at(st: &WidgetState, lx: f32, ly: f32) -> u8 {
    if st.ui.locked || st.dragging {
        return 0;
    }
    let w = st.w as f32;
    let h = st.h as f32;
    if lx < 0.0 || ly < 0.0 || lx >= w || ly >= h {
        return 0;
    }
    let s = st.scale as f32;
    let m = (6.0 * s).min(w * 0.25).min(h * 0.25);
    let mut e = 0u8;
    if lx < m {
        e |= EDGE_L;
    } else if lx > w - m {
        e |= EDGE_R;
    }
    if ly < m {
        e |= EDGE_T;
    } else if ly > h - m {
        e |= EDGE_B;
    }
    if e == 0 {
        // Rounded corners are transparent (alpha 0 passes hit-testing through),
        // so the diagonal corner zone is wider than the straight edges.
        let c = (12.0 * s).min(w * 0.3).min(h * 0.3);
        let l = lx < c;
        let r = lx > w - c;
        let t = ly < c;
        let b = ly > h - c;
        if (l || r) && (t || b) {
            e = if l { EDGE_L } else { EDGE_R } | if t { EDGE_T } else { EDGE_B };
        }
    }
    e
}

fn edge_cursor(e: u8) -> usize {
    match e {
        x if x == (EDGE_L | EDGE_T) || x == (EDGE_R | EDGE_B) => win::IDC_SIZENWSE,
        x if x == (EDGE_R | EDGE_T) || x == (EDGE_L | EDGE_B) => win::IDC_SIZENESW,
        x if x == (EDGE_L | EDGE_R) => win::IDC_SIZEWE,
        x if x == (EDGE_T | EDGE_B) => win::IDC_SIZENS,
        _ => win::IDC_ARROW,
    }
}

fn apply_resize(st: &mut WidgetState, px: i32, py: i32) {
    let edge = st.resizing;
    if edge == 0 {
        return;
    }
    let dx = px - st.rz_px;
    let dy = py - st.rz_py;
    let s = st.scale as f32;
    let min_w = (300.0 * s).round() as i32;
    let min_h = (96.0 * s).round() as i32;
    let (ox, oy, ow, oh) = (st.rz_x, st.rz_y, st.rz_w, st.rz_h);
    let mut nx = ox;
    let mut ny = oy;
    let mut nw = ow;
    let mut nh = oh;
    if edge & EDGE_L != 0 {
        nw = (ow - dx).max(min_w);
        nx = ox + (ow - nw);
    } else if edge & EDGE_R != 0 {
        nw = (ow + dx).max(min_w);
    }
    if edge & EDGE_T != 0 {
        nh = (oh - dy).max(min_h);
        ny = oy + (oh - nh);
    } else if edge & EDGE_B != 0 {
        nh = (oh + dy).max(min_h);
    }
    if nx != st.x || ny != st.y || nw != st.w || nh != st.h {
        st.x = nx;
        st.y = ny;
        st.w = nw;
        st.h = nh;
        win::set_window_rect(st.hwnd, nx, ny, nw, nh);
        render(st);
    }
}

fn finish_resize(st: &mut WidgetState) {
    if st.resizing == 0 {
        return;
    }
    st.resizing = 0;
    save_bounds(st);
    win::release_capture();
    apply_click_through(st);
    st.dirty = true;
}

struct LyricsCtl {
    wanted: bool,
    auto_hidden: bool,
    manual_key: Option<String>,
    key: Option<String>,
    seq: u64,
    force: bool,
    state: LyricsUiState,
}

struct WidgetState {
    hwnd: Hwnd,
    scale: f64,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    ui: UiConfig,
    user_hidden: bool,
    fg_mode: &'static str,
    transparent: bool,
    topmost: bool,
    track: TrackState,
    pos_ms: i64,
    pos_at: i64,
    anchored: bool,
    last_title: Option<String>,
    roll_sig: String,
    roll_start: i64,
    rolling: bool,
    hover_btn: i8,
    pressed_btn: i8,
    dragging: bool,
    drag_dx: i32,
    drag_dy: i32,
    resizing: u8,
    rz_x: i32,
    rz_y: i32,
    rz_w: i32,
    rz_h: i32,
    rz_px: i32,
    rz_py: i32,
    dirty: bool,
    cover_url: Option<String>,
    cover_img: Option<RgbaImage>,
    lyrics: LyricsCtl,
    lyrics_ui: LyricsUiConfig,
    token: Option<String>,
    api_dead: bool,
    authenticated: bool,
    service: Arc<LyricsService>,
    ev_tx: Sender<UiEv>,
    engine_tx: Sender<Ev>,
    wake: Arc<dyn Fn() + Send + Sync>,
    tray: Arc<Mutex<Vec<MenuEntry>>>,
    canvas: Option<Canvas>,
    fonts: Fonts,
}

thread_local! {
    static STATE: RefCell<Option<Box<WidgetState>>> = RefCell::new(None);
    static EV_RX: RefCell<Option<Receiver<UiEv>>> = RefCell::new(None);
}

fn with_state<R>(f: impl FnOnce(&mut WidgetState) -> R) -> Option<R> {
    STATE.with(|cell| cell.borrow_mut().as_mut().map(|st| f(st)))
}

pub struct StartArgs {
    pub ui: UiConfig,
    pub bounds: Bounds,
    pub rx: Receiver<UiEv>,
    pub tx: Sender<UiEv>,
    pub engine_tx: Sender<Ev>,
    pub wake: Arc<dyn Fn() + Send + Sync>,
    pub token: Option<String>,
    pub icon_path: String,
    pub service: Arc<LyricsService>,
}

pub fn start(args: StartArgs) -> Option<Hwnd> {
    let scale = paint::dpi_scale();
    let (x, y, w, h) = (
        args.bounds.x_i(),
        args.bounds.y_i(),
        args.bounds.w_i().max(1),
        args.bounds.h_i().max(1),
    );
    win::register_class("YMWidgetWindow", wnd_proc);
    let hwnd = win::create_layered_window("YMWidgetWindow", "Яндекс Музыка", x, y, w, h);
    if hwnd == 0 {
        log_line("widget.log", "[widget] CreateWindowExW failed");
        return None;
    }
    let Some(canvas) = Canvas::new(w, h) else {
        log_line("widget.log", "[widget] Canvas::new failed");
        win::destroy_window(hwnd);
        return None;
    };
    let lyrics_ui: LyricsUiConfig = state::load_json("lyrics-ui.json");
    let fg_mode = win::foreground_mode(win::own_pid());
    let tray = Arc::new(Mutex::new(Vec::new()));
    EV_RX.with(|cell| {
        *cell.borrow_mut() = Some(args.rx);
    });
    let st = WidgetState {
        hwnd,
        scale,
        x,
        y,
        w,
        h,
        ui: args.ui,
        user_hidden: false,
        fg_mode,
        transparent: false,
        topmost: true,
        track: TrackState::default(),
        pos_ms: 0,
        pos_at: 0,
        anchored: false,
        last_title: None,
        roll_sig: String::new(),
        roll_start: 0,
        rolling: false,
        hover_btn: -1,
        pressed_btn: -1,
        dragging: false,
        drag_dx: 0,
        drag_dy: 0,
        resizing: 0,
        rz_x: 0,
        rz_y: 0,
        rz_w: 0,
        rz_h: 0,
        rz_px: 0,
        rz_py: 0,
        dirty: true,
        cover_url: None,
        cover_img: None,
        lyrics: LyricsCtl {
            wanted: false,
            auto_hidden: false,
            manual_key: None,
            key: None,
            seq: 0,
            force: false,
            state: LyricsUiState::empty(),
        },
        lyrics_ui,
        token: args.token,
        api_dead: false,
        authenticated: false,
        service: args.service,
        ev_tx: args.tx.clone(),
        engine_tx: args.engine_tx,
        wake: args.wake.clone(),
        tray: tray.clone(),
        canvas: Some(canvas),
        fonts: Fonts::new(scale),
    };
    STATE.with(|cell| {
        *cell.borrow_mut() = Some(Box::new(st));
    });
    ui_lyrics::init(hwnd, args.tx.clone(), args.wake.clone());
    let _ = with_state(|st| {
        refresh_tray(st);
        render(st);
        apply_display_mode(st);
        win::set_timer(st.hwnd, TIMER_TICK, 250);
        win::set_timer(st.hwnd, TIMER_HOVER, 60);
    });
    let (tray_tx, tray_rx) = mpsc::channel::<u32>();
    win::spawn_tray(
        args.icon_path,
        "Яндекс Музыка · виджет".into(),
        win::CMD_TOGGLE,
        tray,
        tray_tx,
    );
    let tx2 = args.tx.clone();
    let wake2 = args.wake.clone();
    thread::spawn(move || {
        while let Ok(cmd) = tray_rx.recv() {
            let _ = tx2.send(UiEv::TrayCmd(cmd));
            (wake2)();
        }
    });
    Some(hwnd)
}

// ---------------------------------------------------------------------------
// Menus / commands
// ---------------------------------------------------------------------------

fn opacity_items(selected: u8, base: u32) -> Vec<MenuEntry> {
    OPACITIES
        .iter()
        .enumerate()
        .map(|(i, &v)| win::action(base + i as u32, &state::opacity_label(v), selected == v))
        .collect()
}

fn build_widget_menu(st: &WidgetState) -> Vec<MenuEntry> {
    let ui = &st.ui;
    let authorized = st.token.is_some();
    let mut items = vec![
        win::action(win::CMD_TOGGLE, "Показать/скрыть", false),
        MenuEntry::Sep,
        win::action(win::CMD_BUTTONS, "Показывать кнопки", ui.buttons),
        win::action(win::CMD_LYRICS, "Текст песни", ui_lyrics::is_open()),
        MenuEntry::Sub {
            label: "Прозрачность фона".into(),
            items: opacity_items(ui.opacity, win::CMD_OPACITY_BASE),
        },
        win::action(win::CMD_DISPLAY_DESKTOP, "Только рабочий стол", ui.is_desktop()),
        win::action(win::CMD_LOCK, "Зафиксировать положение", ui.locked),
        MenuEntry::Sep,
        win::action(win::CMD_RESTART, "Перезапустить виджет", false),
    ];
    if authorized {
        items.push(win::action(win::CMD_LOGOUT, "Сбросить токен (выйти)", false));
    } else {
        items.push(win::action(win::CMD_LOGIN, "Вход через Яндекс…", false));
    }
    items.push(MenuEntry::Sep);
    items.push(win::action(win::CMD_QUIT, "Закрыть виджет", false));
    items
}

fn build_tray_menu(st: &WidgetState) -> Vec<MenuEntry> {
    let ui = &st.ui;
    let authorized = st.token.is_some();
    let mut items = vec![
        win::action(win::CMD_TOGGLE, "Показать/скрыть", false),
        MenuEntry::Sep,
        MenuEntry::Sub {
            label: "Кнопки управления".into(),
            items: vec![
                win::action(win::CMD_BUTTONS_ON, "Показывать кнопки", ui.buttons),
                win::action(win::CMD_BUTTONS_OFF, "Без кнопок (только трек)", !ui.buttons),
            ],
        },
        win::action(win::CMD_LYRICS, "Текст песни", ui_lyrics::is_open()),
        MenuEntry::Sub {
            label: "Прозрачность фона".into(),
            items: opacity_items(ui.opacity, win::CMD_OPACITY_BASE),
        },
        win::action(win::CMD_DISPLAY_DESKTOP, "Только рабочий стол", ui.is_desktop()),
        win::action(win::CMD_LOCK, "Зафиксировать положение", ui.locked),
        MenuEntry::Sep,
        win::action(win::CMD_RESTART, "Перезапустить виджет", false),
    ];
    if authorized {
        items.push(win::action(win::CMD_LOGOUT, "Сбросить токен (выйти)", false));
    } else {
        items.push(win::action(win::CMD_LOGIN, "Вход через Яндекс…", false));
    }
    items.push(MenuEntry::Sep);
    items.push(win::action(win::CMD_QUIT, "Закрыть виджет", false));
    items
}

fn refresh_tray(st: &WidgetState) {
    let menu = build_tray_menu(st);
    if let Ok(mut guard) = st.tray.lock() {
        *guard = menu;
    }
}

#[derive(Default)]
struct UiPatch {
    buttons: Option<bool>,
    opacity: Option<u8>,
    locked: Option<bool>,
    display: Option<String>,
}

fn apply_ui_patch(st: &mut WidgetState, patch: UiPatch) {
    if let Some(v) = patch.buttons {
        st.ui.buttons = v;
    }
    if let Some(v) = patch.opacity {
        st.ui.opacity = v;
    }
    if let Some(v) = patch.locked {
        st.ui.locked = v;
    }
    let display_changed = patch.display.is_some();
    if let Some(v) = patch.display {
        st.ui.display = v;
    }
    state::save_json("ui.json", &st.ui);
    if display_changed {
        st.user_hidden = false;
    }
    refresh_tray(st);
    st.dirty = true;
    apply_display_mode(st);
}

fn apply_display_mode(st: &mut WidgetState) {
    let desktop = st.ui.is_desktop() && !st.user_hidden;
    st.topmost = !desktop;
    ui_lyrics::apply_display(!st.ui.is_desktop());
    if st.user_hidden {
        win::show_window(st.hwnd, false);
        return;
    }
    win::show_window(st.hwnd, true);
    win::set_topmost(st.hwnd, st.topmost);
    st.dirty = false;
    render(st);
    apply_click_through(st);
}

fn apply_click_through(st: &mut WidgetState) {
    if st.dragging || st.resizing != 0 {
        return;
    }
    let desktop = st.fg_mode == "desktop";
    let hover = st.hover_btn >= 0;
    let transparent = !desktop && !hover;
    if st.transparent != transparent {
        st.transparent = transparent;
        win::set_transparent(st.hwnd, transparent, st.topmost);
    }
}

fn toggle_window(st: &mut WidgetState) {
    if win::is_window_visible(st.hwnd) {
        st.user_hidden = true;
        win::show_window(st.hwnd, false);
    } else {
        st.user_hidden = false;
        apply_display_mode(st);
        win::raise_window(st.hwnd, st.ui.is_desktop() && !st.user_hidden);
    }
}

fn save_bounds(st: &WidgetState) {
    let s = st.scale;
    let b = Bounds::new(
        (st.x as f64 / s).round(),
        (st.y as f64 / s).round(),
        (st.w as f64 / s).round(),
        (st.h as f64 / s).round(),
    );
    state::save_json("window.json", &b);
}

fn save_lyrics_ui(st: &WidgetState) {
    state::save_json("lyrics-ui.json", &st.lyrics_ui);
    ui_lyrics::apply_ui(&st.lyrics_ui);
}

fn handle_cmd(st: &mut WidgetState, cmd: u32) {
    match cmd {
        win::CMD_TOGGLE => toggle_window(st),
        win::CMD_BUTTONS => {
            let v = !st.ui.buttons;
            apply_ui_patch(st, UiPatch { buttons: Some(v), ..Default::default() });
        }
        win::CMD_BUTTONS_ON => apply_ui_patch(st, UiPatch { buttons: Some(true), ..Default::default() }),
        win::CMD_BUTTONS_OFF => apply_ui_patch(st, UiPatch { buttons: Some(false), ..Default::default() }),
        win::CMD_LYRICS => toggle_lyrics(st),
        win::CMD_DISPLAY_DESKTOP => {
            let v = if st.ui.is_desktop() { "top" } else { "desktop" };
            apply_ui_patch(st, UiPatch { display: Some(v.into()), ..Default::default() });
        }
        win::CMD_LOCK => {
            let v = !st.ui.locked;
            apply_ui_patch(st, UiPatch { locked: Some(v), ..Default::default() });
        }
        win::CMD_RESTART => {
            log_line("widget.log", "[restart] перезапуск виджета");
            save_bounds(st);
            win::restart_self();
            win::post_quit();
        }
        win::CMD_LOGIN => {
            let tx = st.ev_tx.clone();
            let wake = st.wake.clone();
            auth::open_login(tx, wake);
        }
        win::CMD_LOGOUT => logout(st),
        win::CMD_QUIT => {
            save_bounds(st);
            win::post_quit();
        }
        win::CMD_LYRICS_LOCK => {
            st.lyrics_ui.locked = !st.lyrics_ui.locked;
            save_lyrics_ui(st);
        }
        win::CMD_LYRICS_NOTEXT_SEARCH => set_lyrics_no_text(st, "search"),
        win::CMD_LYRICS_NOTEXT_HIDE => set_lyrics_no_text(st, "hide"),
        win::CMD_LYRICS_CLOSE => hide_lyrics(st, false),
        win::CMD_LYRICS_RETRY => {
            st.lyrics.key = None;
            ensure_lyrics(st, true);
            push_lyrics_sync(st);
        }
        c if c >= win::CMD_OPACITY_BASE
            && (c - win::CMD_OPACITY_BASE) < OPACITIES.len() as u32 =>
        {
            let v = OPACITIES[(c - win::CMD_OPACITY_BASE) as usize];
            apply_ui_patch(st, UiPatch { opacity: Some(v), ..Default::default() });
        }
        c if c >= win::CMD_LYRICS_OPACITY_BASE
            && (c - win::CMD_LYRICS_OPACITY_BASE) < OPACITIES.len() as u32 =>
        {
            st.lyrics_ui.opacity = OPACITIES[(c - win::CMD_LYRICS_OPACITY_BASE) as usize];
            save_lyrics_ui(st);
        }
        _ => {}
    }
}

fn logout(st: &mut WidgetState) {
    auth::clear_token();
    st.token = None;
    st.api_dead = false;
    st.authenticated = false;
    let _ = st.engine_tx.send(Ev::Logout);
    (st.wake)();
    st.service.clear();
    refresh_tray(st);
    if st.lyrics.wanted {
        st.lyrics.key = None;
        ensure_lyrics(st, true);
    }
    push_lyrics_state(st);
}

fn on_token(st: &mut WidgetState, tok: String) {
    auth::save_token(&tok);
    st.token = Some(tok.clone());
    st.api_dead = false;
    let _ = st.engine_tx.send(Ev::Login { token: tok });
    (st.wake)();
    st.service.clear();
    refresh_tray(st);
    if st.lyrics.wanted {
        st.lyrics.key = None;
        ensure_lyrics(st, true);
    }
    push_lyrics_state(st);
}

// ---------------------------------------------------------------------------
// Lyrics controller
// ---------------------------------------------------------------------------

fn lyrics_key_of(track: &TrackState) -> Option<String> {
    LyricsTrack::from_state(track).and_then(|t| t.key())
}

fn current_token(st: &WidgetState) -> Option<String> {
    if st.api_dead {
        None
    } else {
        st.token.clone()
    }
}

fn push_lyrics_state(st: &mut WidgetState) {
    let authorized = current_token(st).is_some();
    ui_lyrics::set_view(&st.lyrics.state, authorized, &st.lyrics_ui.no_text);
}

fn push_lyrics_sync(st: &mut WidgetState) {
    ui_lyrics::apply_sync(&st.track);
}

fn show_lyrics_window(st: &mut WidgetState) {
    let bounds = (st.x, st.y, st.w, st.h);
    let topmost = !st.ui.is_desktop();
    let fg = st.fg_mode;
    ui_lyrics::open(bounds, topmost, fg);
    ui_lyrics::apply_ui(&st.lyrics_ui);
    refresh_tray(st);
    ensure_lyrics(st, false);
    push_lyrics_state(st);
    ui_lyrics::apply_fg(fg);
    push_lyrics_sync(st);
    st.dirty = true;
}

fn hide_lyrics(st: &mut WidgetState, auto: bool) {
    if auto {
        st.lyrics.auto_hidden = true;
    } else {
        st.lyrics.wanted = false;
        st.lyrics.auto_hidden = false;
        st.lyrics.manual_key = None;
    }
    ui_lyrics::close();
    refresh_tray(st);
}

fn toggle_lyrics(st: &mut WidgetState) {
    if ui_lyrics::is_open() {
        hide_lyrics(st, false);
        return;
    }
    st.lyrics.wanted = true;
    st.lyrics.auto_hidden = false;
    st.lyrics.manual_key = lyrics_key_of(&st.track);
    show_lyrics_window(st);
}

fn show_if_auto_hidden(st: &mut WidgetState) {
    if !st.lyrics.auto_hidden {
        return;
    }
    st.lyrics.auto_hidden = false;
    show_lyrics_window(st);
    push_lyrics_sync(st);
}

fn ensure_lyrics(st: &mut WidgetState, force: bool) {
    let key = lyrics_key_of(&st.track);
    if st.lyrics.manual_key.is_some() && st.lyrics.manual_key != key {
        st.lyrics.manual_key = None;
    }
    let Some(key) = key else {
        if st.lyrics.key.is_some() || st.lyrics.state.status != "empty" {
            st.lyrics.key = None;
            st.lyrics.seq += 1;
            st.lyrics.state = LyricsUiState::empty();
            push_lyrics_state(st);
        }
        return;
    };
    if !force && st.lyrics.key.as_deref() == Some(key.as_str()) {
        return;
    }
    st.lyrics.key = Some(key);
    st.lyrics.seq += 1;
    st.lyrics.force = force;
    let seq = st.lyrics.seq;
    let Some(tr) = LyricsTrack::from_state(&st.track) else {
        return;
    };
    st.lyrics.state = LyricsUiState {
        track: Some(tr.clone()),
        status: "loading".into(),
        ..Default::default()
    };
    push_lyrics_state(st);

    let svc = st.service.clone();
    let tx = st.ev_tx.clone();
    let wake = st.wake.clone();
    let tok = current_token(st);
    thread::spawn(move || {
        let result = svc.get(&tr, tok.as_deref(), force);
        let _ = tx.send(UiEv::LyricsLoaded { seq, online: false, result });
        wake();
    });
}

fn handle_no_sync(st: &mut WidgetState) {
    let tr = st.lyrics.state.track.clone();
    let key = st.lyrics.key.clone();
    let mode = if st.lyrics_ui.no_text == "hide" { "hide" } else { "search" };
    if mode == "hide" {
        st.lyrics.state = LyricsUiState {
            track: tr,
            status: "none".into(),
            reason: Some("not-synced".into()),
            ..Default::default()
        };
        push_lyrics_state(st);
        if st.lyrics.wanted && st.lyrics.manual_key != key {
            hide_lyrics(st, true);
        }
        return;
    }
    st.lyrics.state = LyricsUiState {
        track: tr.clone(),
        status: "searching".into(),
        searched_online: true,
        ..Default::default()
    };
    push_lyrics_state(st);
    show_if_auto_hidden(st);

    let Some(tr) = tr else {
        return;
    };
    let seq = st.lyrics.seq;
    let force = st.lyrics.force;
    let svc = st.service.clone();
    let tx = st.ev_tx.clone();
    let wake = st.wake.clone();
    thread::spawn(move || {
        let result = svc.get_online(&tr, force);
        let _ = tx.send(UiEv::LyricsLoaded { seq, online: true, result });
        wake();
    });
}

fn on_lyrics_loaded(st: &mut WidgetState, seq: u64, online: bool, result: LyricsResult) {
    if seq != st.lyrics.seq {
        return;
    }
    let tr = st.lyrics.state.track.clone();
    if online {
        let ok = result.ok && !result.text.is_empty();
        if ok {
            let lines = if result.lines.is_empty() {
                None
            } else {
                Some(result.lines.clone())
            };
            st.lyrics.state = LyricsUiState {
                track: tr,
                status: "ready".into(),
                text: Some(result.text.clone()),
                lines,
                synced: result.synced,
                reason: None,
                source: Some(result.source.clone().unwrap_or_else(|| "lrclib".into())),
                searched_online: true,
            };
        } else {
            let reason = result.reason.clone().unwrap_or_else(|| "not-found".into());
            st.lyrics.state = LyricsUiState {
                track: tr,
                status: if reason == "error" { "error".into() } else { "none".into() },
                reason: Some(reason),
                searched_online: true,
                ..Default::default()
            };
        }
        push_lyrics_state(st);
        show_if_auto_hidden(st);
        return;
    }
    let ok = result.ok && !result.text.is_empty();
    let synced = ok && result.synced && !result.lines.is_empty();
    if !ok {
        if result.reason.as_deref() == Some("error") {
            st.lyrics.state = LyricsUiState {
                track: tr,
                status: "error".into(),
                reason: Some("error".into()),
                ..Default::default()
            };
            push_lyrics_state(st);
        } else {
            handle_no_sync(st);
        }
        return;
    }
    if synced {
        st.lyrics.state = LyricsUiState {
            track: tr,
            status: "ready".into(),
            text: Some(result.text.clone()),
            lines: Some(result.lines.clone()),
            synced: true,
            reason: None,
            source: result.source.clone(),
            searched_online: false,
        };
        push_lyrics_state(st);
        show_if_auto_hidden(st);
        return;
    }
    handle_no_sync(st);
}

fn set_lyrics_no_text(st: &mut WidgetState, value: &str) {
    let before = st.lyrics_ui.no_text.clone();
    st.lyrics_ui.no_text = value.to_string();
    save_lyrics_ui(st);
    push_lyrics_state(st);
    if value == before || !st.lyrics.wanted {
        return;
    }
    let synced = st.lyrics.state.status == "ready" && st.lyrics.state.synced;
    if synced {
        return;
    }
    if value == "hide" {
        if st.lyrics.state.status == "none"
            || (st.lyrics.state.status == "ready" && !st.lyrics.state.synced)
        {
            let tr = st.lyrics.state.track.clone();
            st.lyrics.state = LyricsUiState {
                track: tr,
                status: "none".into(),
                reason: Some("not-synced".into()),
                ..Default::default()
            };
            push_lyrics_state(st);
            if ui_lyrics::is_open() {
                hide_lyrics(st, true);
            }
        } else {
            st.lyrics.key = None;
            ensure_lyrics(st, true);
        }
    } else {
        if st.lyrics.auto_hidden {
            st.lyrics.auto_hidden = false;
            show_lyrics_window(st);
        }
        st.lyrics.key = None;
        ensure_lyrics(st, true);
    }
}

// ---------------------------------------------------------------------------
// Events
// ---------------------------------------------------------------------------

fn drain_events() {
    let events: Vec<UiEv> = EV_RX.with(|cell| {
        cell.borrow()
            .as_ref()
            .map(|rx| rx.try_iter().collect())
            .unwrap_or_default()
    });
    for ev in events {
        let _ = with_state(|st| handle_event(st, ev));
    }
}

fn handle_event(st: &mut WidgetState, ev: UiEv) {
    match ev {
        UiEv::State(track) => {
            apply_anchor(st, &track);
            st.track = track;
            handle_cover(st);
            st.dirty = true;
            if st.lyrics.wanted {
                ensure_lyrics(st, false);
                push_lyrics_sync(st);
            }
        }
        UiEv::Auth { ok } => {
            st.authenticated = ok;
            push_lyrics_state(st);
        }
        UiEv::ApiDead => {
            st.api_dead = true;
            log_line("widget.log", "[api] API недоступен — токен не принимается");
            refresh_tray(st);
            push_lyrics_state(st);
        }
        UiEv::LikeDone { target, ok } => {
            if !ok {
                st.track.liked = !target;
            } else if st.track.source != "cdp" {
                st.track.liked = target;
            }
            st.dirty = true;
        }
        UiEv::LyricsLoaded { seq, online, result } => on_lyrics_loaded(st, seq, online, result),
        UiEv::CoverLoaded { url, bytes } => on_cover_loaded(st, url, bytes),
        UiEv::FgMode(mode) => {
            if st.fg_mode != mode {
                st.fg_mode = mode;
                apply_click_through(st);
                ui_lyrics::apply_fg(mode);
            }
        }
        UiEv::TrayCmd(cmd) => handle_cmd(st, cmd),
        UiEv::ShowRequested => {
            st.user_hidden = false;
            apply_display_mode(st);
            win::raise_window(st.hwnd, st.ui.is_desktop() && !st.user_hidden);
        }
        UiEv::Token(tok) => on_token(st, tok),
        UiEv::Log(msg) => log_line("widget.log", &msg),
    }
}

fn handle_cover(st: &mut WidgetState) {
    let url = st.track.cover.clone().filter(|u| !u.is_empty());
    if url == st.cover_url {
        return;
    }
    st.cover_url = url.clone();
    st.cover_img = None;
    let Some(url) = url else {
        return;
    };
    let tx = st.ev_tx.clone();
    let wake = st.wake.clone();
    thread::spawn(move || {
        let bytes = fetch_cover(&url);
        let _ = tx.send(UiEv::CoverLoaded { url, bytes });
        wake();
    });
}

fn fetch_cover(url: &str) -> Option<Vec<u8>> {
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(6))
        .timeout(Duration::from_secs(8))
        .build();
    let resp = agent
        .get(url)
        .set("User-Agent", "YMMusicWidget/1.0")
        .call()
        .ok()?;
    let mut buf = Vec::new();
    resp.into_reader()
        .take(8 * 1024 * 1024)
        .read_to_end(&mut buf)
        .ok()?;
    Some(buf)
}

fn on_cover_loaded(st: &mut WidgetState, url: String, bytes: Option<Vec<u8>>) {
    if st.cover_url.as_deref() != Some(url.as_str()) || st.cover_img.is_some() {
        return;
    }
    let Some(bytes) = bytes else {
        return;
    };
    let px = (72.0 * st.scale).round().max(1.0) as u32;
    if let Some(img) = paint::decode_cover(&bytes, px, px) {
        st.cover_img = Some(img);
        st.dirty = true;
    }
}

fn interpolated_pos(st: &WidgetState, now: i64) -> i64 {
    if st.pos_at != 0 {
        st.pos_ms + (now - st.pos_at)
    } else {
        st.pos_ms
    }
}

fn apply_anchor(st: &mut WidgetState, s: &TrackState) {
    let now = now_ms();
    let has_title = s.title.as_deref().map_or(false, |t| !t.is_empty());
    if !has_title {
        st.pos_ms = 0;
        st.pos_at = 0;
        st.anchored = false;
        st.last_title = None;
        return;
    }
    let speed = if s.playback_speed != 0.0 { s.playback_speed } else { 1.0 };
    let at = if s.received_at != 0 { s.received_at } else { now };
    let a = ((s.progress_ms.max(0) as f64)
        + if s.paused { 0.0 } else { (now - at) as f64 * speed })
        .max(0.0);
    if s.paused {
        st.pos_ms = a as i64;
        st.pos_at = 0;
        st.anchored = true;
        st.last_title = s.title.clone();
        return;
    }
    let cur = interpolated_pos(st, now) as f64;
    let seek = !st.anchored || s.title != st.last_title || (a - cur).abs() > 1200.0;
    if seek {
        st.pos_ms = a as i64;
        st.pos_at = now;
        st.anchored = true;
    } else if st.pos_at == 0 {
        st.pos_at = now;
    }
    st.last_title = s.title.clone();
}

fn on_button(st: &mut WidgetState, idx: usize) {
    match idx {
        0 => {
            let target = !st.track.liked;
            let is_cdp = st.track.source == "cdp";
            if !is_cdp && st.track.track_id.as_deref().map_or(true, |s| s.is_empty()) {
                return;
            }
            st.track.liked = target;
            st.dirty = true;
            let _ = st.engine_tx.send(Ev::SetLike {
                track_id: if is_cdp { None } else { st.track.track_id.clone() },
                target,
            });
            (st.wake)();
        }
        1 => {
            let _ = st.engine_tx.send(Ev::Ctl(CdpAction::Prev));
            (st.wake)();
        }
        2 => {
            let _ = st.engine_tx.send(Ev::Ctl(CdpAction::PlayPause));
            (st.wake)();
        }
        3 => {
            let _ = st.engine_tx.send(Ev::Ctl(CdpAction::Next));
            (st.wake)();
        }
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

fn fmt_time(ms: i64) -> String {
    let total = (ms.max(0)) / 1000;
    format!("{}:{:02}", total / 60, total % 60)
}

fn ellipsize(c: &mut Canvas, font: isize, text: &str, max_w: f32) -> String {
    if c.text_width(font, text) <= max_w {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    let mut lo = 0usize;
    let mut hi = chars.len();
    while lo < hi {
        let mid = (lo + hi + 1) / 2;
        let mut s: String = chars[..mid].iter().collect();
        s.push('…');
        if c.text_width(font, &s) <= max_w {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    let mut s: String = chars[..lo].iter().collect();
    s.push('…');
    s
}

fn roll_offset(now: i64, start: i64, dist: f32) -> f32 {
    let t = (now - start).rem_euclid(24000) as f32;
    if t < 2000.0 {
        0.0
    } else if t < 12000.0 {
        -dist * (t - 2000.0) / 10000.0
    } else if t < 14000.0 {
        -dist
    } else {
        -dist * (1.0 - (t - 14000.0) / 10000.0)
    }
}

fn render(st: &mut WidgetState) {
    let s = st.scale as f32;
    let (w, h) = (st.w, st.h);
    if w <= 0 || h <= 0 {
        return;
    }
    if st.canvas.as_ref().map_or(true, |c| c.w != w || c.h != h) {
        st.canvas = Canvas::new(w, h);
        if st.canvas.is_none() {
            return;
        }
    }
    let now = now_ms();
    let l = layout(w, h, s, st.ui.buttons);
    let alpha = if st.ui.opacity == 0 {
        1.0 / 255.0
    } else {
        st.ui.opacity as f32 / 100.0
    };
    let pos = if st.track.paused {
        st.pos_ms
    } else {
        interpolated_pos(st, now)
    };
    let dur = st.track.duration_ms;
    let p = if dur > 0 { pos.min(dur) } else { pos };
    let pct = if dur > 0 {
        (p.max(0) as f32 / dur as f32).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let time_text = format!("{} / {}", fmt_time(p), fmt_time(dur));
    let has_title = st.track.title.as_deref().map_or(false, |t| !t.is_empty());
    let title_full = if has_title {
        st.track.title.clone().unwrap_or_default()
    } else {
        "—".to_string()
    };
    let artist_full = st
        .track
        .artists
        .clone()
        .filter(|a| !a.is_empty())
        .unwrap_or_else(|| "Пока тишина…".to_string());
    let liked = st.track.liked;
    let paused = st.track.paused;
    let hover_btn = st.hover_btn;
    let has_cover = st.cover_url.is_some();
    let cover_px = l.cover.2.round().max(1.0) as u32;
    let cover_img = st
        .cover_img
        .as_ref()
        .filter(|img| img.width() == cover_px && img.height() == cover_px);
    let fonts = &st.fonts;
    let hwnd = st.hwnd;
    let Some(c) = st.canvas.as_mut() else {
        return;
    };
    c.clear();
    c.fill_round_rect(0.0, 0.0, w as f32, h as f32, 14.0 * s, [BG[0], BG[1], BG[2], alpha]);

    // cover
    let (cx, cy, csz) = l.cover;
    if has_cover {
        c.round_rect_shadow(cx, cy, csz, csz, 10.0 * s, 0.0, 4.0 * s, 14.0 * s, [0.0, 0.0, 0.0], 0.4);
        match cover_img {
            Some(img) => c.draw_rgba_image(img, cx, cy, 10.0 * s),
            None => c.fill_round_rect(cx, cy, csz, csz, 10.0 * s, [COVER_BG[0], COVER_BG[1], COVER_BG[2], 1.0]),
        }
    }

    // title (ellipsis or rolling)
    let full_w = c.text_width(fonts.title, &title_full);
    let overflow = full_w - l.info_w;
    let rolling = overflow > 4.0 * s;
    let sig = format!("{}|{}", title_full, (l.info_w * 10.0) as i32);
    if sig != st.roll_sig {
        st.roll_sig = sig;
        st.roll_start = now;
    }
    st.rolling = rolling;
    let roll_off = if rolling {
        roll_offset(now, st.roll_start, overflow)
    } else {
        0.0
    };
    let title_lh = c.font_height(fonts.title) as f32;
    let title_ty = l.title_y + (l.title_lh - title_lh) * 0.5;
    let title_clip = Some((
        l.info_x,
        l.title_y - 2.0,
        l.info_x + l.info_w,
        l.title_y + l.title_lh + 2.0,
    ));
    if rolling {
        let mask = c.text_mask(fonts.title, &title_full, 0.0);
        let tx = l.info_x + roll_off;
        c.blend_mask_shadow(&mask, tx, title_ty, 0.0, 1.0 * s, 2.0 * s, [0.0, 0.0, 0.0], 0.6, title_clip, None);
        c.blend_mask(&mask, tx, title_ty, [TEXT[0], TEXT[1], TEXT[2], 1.0], title_clip, None);
    } else {
        let shown = ellipsize(c, fonts.title, &title_full, l.info_w);
        let mask = c.text_mask(fonts.title, &shown, 0.0);
        c.blend_mask_shadow(&mask, l.info_x, title_ty, 0.0, 1.0 * s, 2.0 * s, [0.0, 0.0, 0.0], 0.6, title_clip, None);
        c.blend_mask(&mask, l.info_x, title_ty, [TEXT[0], TEXT[1], TEXT[2], 1.0], title_clip, None);
    }

    // artist
    let artist_lh = c.font_height(fonts.artist) as f32;
    let artist_ty = l.artist_y + (l.artist_lh - artist_lh) * 0.5;
    let artist_clip = Some((
        l.info_x,
        l.artist_y - 2.0,
        l.info_x + l.info_w,
        l.artist_y + l.artist_lh + 2.0,
    ));
    let artist_shown = ellipsize(c, fonts.artist, &artist_full, l.info_w);
    let mask = c.text_mask(fonts.artist, &artist_shown, 0.0);
    c.blend_mask_shadow(&mask, l.info_x, artist_ty, 0.0, 1.0 * s, 2.0 * s, [0.0, 0.0, 0.0], 0.6, artist_clip, None);
    c.blend_mask(&mask, l.info_x, artist_ty, [TEXT[0], TEXT[1], TEXT[2], 1.0], artist_clip, None);

    // progress bar
    if l.bar_w > 0.0 {
        c.fill_round_rect(l.bar_x, l.bar_y, l.bar_w, l.bar_h, l.bar_h * 0.5, [BAR_BG[0], BAR_BG[1], BAR_BG[2], 1.0]);
        let fw = l.bar_w * pct;
        if fw > 0.0 {
            c.fill_round_rect_gradient_h(l.bar_x, l.bar_y, fw, l.bar_h, l.bar_h * 0.5, ACCENT, ACCENT2, 1.0);
        }
    }
    // time
    let time_w = c.text_width(fonts.time, &time_text);
    let time_lh = c.font_height(fonts.time) as f32;
    let time_x = l.time_x + l.time_w - time_w;
    let time_y = l.row_y + (l.row_h - time_lh) * 0.5;
    let time_clip = Some((
        l.time_x - 2.0,
        l.row_y - 2.0,
        l.time_x + l.time_w + 2.0,
        l.row_y + l.row_h + 2.0,
    ));
    let tm = c.text_mask(fonts.time, &time_text, 0.0);
    c.blend_mask_shadow(&tm, time_x, time_y, 0.0, 1.0 * s, 2.0 * s, [0.0, 0.0, 0.0], 0.6, time_clip, None);
    c.blend_mask(&tm, time_x, time_y, [TEXT[0], TEXT[1], TEXT[2], 1.0], time_clip, None);

    // controls
    if l.has_btns {
        for i in 0..4usize {
            let (bx, by, bsz) = l.btns[i];
            let r = bsz * 0.5;
            let is_hover = hover_btn == i as i8;
            let bg = if i == 2 {
                if is_hover { ACCENT2 } else { ACCENT }
            } else if is_hover {
                SOFT_HOVER
            } else {
                SOFT
            };
            c.fill_circle(bx, by, r, [bg[0], bg[1], bg[2], 1.0]);
            let (glyph, fg, font) = match i {
                0 => (
                    if liked { GLYPH_HEART_FILL } else { GLYPH_HEART },
                    if liked { LIKE } else { TEXT },
                    fonts.icon,
                ),
                1 => (GLYPH_PREV, TEXT, fonts.icon),
                2 => (if paused { GLYPH_PLAY } else { GLYPH_PAUSE }, MAIN_FG, fonts.icon_main),
                _ => (GLYPH_NEXT, TEXT, fonts.icon),
            };
            let box_px = bsz.round().max(1.0) as i32;
            let m = c.text_mask_centered(font, glyph, box_px, box_px);
            c.blend_mask(&m, bx - r, by - r, [fg[0], fg[1], fg[2], 1.0], None, None);
        }
    }
    let _ = c.present(hwnd);
    st.dirty = false;
}

// ---------------------------------------------------------------------------
// Hover / timers
// ---------------------------------------------------------------------------

fn update_hover(st: &mut WidgetState) {
    let pt = win::cursor_pos();
    let lx = (pt.x - st.x) as f32;
    let ly = (pt.y - st.y) as f32;
    let visible = win::is_window_visible(st.hwnd);
    let over = visible && lx >= 0.0 && ly >= 0.0 && lx < st.w as f32 && ly < st.h as f32;
    let mut hb: i8 = -1;
    if over && st.ui.buttons && st.resizing == 0 {
        let l = layout(st.w, st.h, st.scale as f32, true);
        hb = hit_button(&l, lx, ly);
    }
    if hb != st.hover_btn {
        st.hover_btn = hb;
        st.dirty = true;
    }
    apply_click_through(st);
}

fn on_tick(st: &mut WidgetState) {
    let has_title = st.track.title.as_deref().map_or(false, |t| !t.is_empty());
    let playing = has_title && !st.track.paused;
    if st.dirty || playing {
        st.dirty = false;
        render(st);
    }
}

// ---------------------------------------------------------------------------
// Window procedure
// ---------------------------------------------------------------------------

unsafe extern "system" fn wnd_proc(hwnd: Hwnd, msg: u32, wparam: usize, lparam: isize) -> isize {
    match msg {
        WM_MOUSEACTIVATE => MA_NOACTIVATE,
        WM_COMMAND => {
            let cmd = (wparam & 0xFFFF) as u32;
            let _ = with_state(|st| handle_cmd(st, cmd));
            0
        }
        WM_SETCURSOR => {
            let pt = win::cursor_pos();
            let id = with_state(|st| {
                if st.resizing != 0 {
                    return edge_cursor(st.resizing);
                }
                if st.dragging {
                    return win::IDC_SIZEALL;
                }
                let lx = (pt.x - st.x) as f32;
                let ly = (pt.y - st.y) as f32;
                let l = layout(st.w, st.h, st.scale as f32, st.ui.buttons);
                if hit_button(&l, lx, ly) >= 0 {
                    return win::IDC_HAND;
                }
                let edge = edge_at(st, lx, ly);
                if edge != 0 {
                    return edge_cursor(edge);
                }
                if st.ui.locked {
                    return win::IDC_ARROW;
                }
                win::IDC_SIZEALL
            })
            .unwrap_or(win::IDC_ARROW);
            win::set_cursor(id);
            1
        }
        WM_LBUTTONDOWN => {
            let pt = win::cursor_pos();
            let _ = with_state(|st| {
                let lx = (pt.x - st.x) as f32;
                let ly = (pt.y - st.y) as f32;
                let l = layout(st.w, st.h, st.scale as f32, st.ui.buttons);
                let hit = hit_button(&l, lx, ly);
                if hit >= 0 {
                    st.pressed_btn = hit;
                    st.hover_btn = hit;
                    st.dirty = true;
                    return;
                }
                st.pressed_btn = -1;
                if st.ui.locked {
                    return;
                }
                let desktop = st.ui.is_desktop() && !st.user_hidden;
                win::raise_window(st.hwnd, desktop);
                let edge = edge_at(st, lx, ly);
                if edge != 0 {
                    st.dragging = false;
                    st.resizing = edge;
                    st.rz_x = st.x;
                    st.rz_y = st.y;
                    st.rz_w = st.w;
                    st.rz_h = st.h;
                    st.rz_px = pt.x;
                    st.rz_py = pt.y;
                    win::set_capture(st.hwnd);
                    return;
                }
                st.dragging = true;
                st.drag_dx = pt.x - st.x;
                st.drag_dy = pt.y - st.y;
                win::set_capture(st.hwnd);
            });
            0
        }
        WM_MOUSEMOVE => {
            let pt = win::cursor_pos();
            let _ = with_state(|st| {
                if st.resizing != 0 {
                    if !win::key_down(VK_LBUTTON) {
                        finish_resize(st);
                    } else {
                        apply_resize(st, pt.x, pt.y);
                    }
                    return;
                }
                if !st.dragging {
                    return;
                }
                if !win::key_down(VK_LBUTTON) {
                    st.dragging = false;
                    save_bounds(st);
                    win::release_capture();
                    apply_click_through(st);
                    st.dirty = true;
                    return;
                }
                let nx = pt.x - st.drag_dx;
                let ny = pt.y - st.drag_dy;
                if nx != st.x || ny != st.y {
                    st.x = nx;
                    st.y = ny;
                    win::move_window(st.hwnd, nx, ny);
                }
            });
            0
        }
        WM_LBUTTONUP => {
            let pt = win::cursor_pos();
            let (action, dropped) = with_state(|st| {
                let mut action: i8 = -1;
                let pressed = st.pressed_btn;
                st.pressed_btn = -1;
                if pressed >= 0 {
                    let lx = (pt.x - st.x) as f32;
                    let ly = (pt.y - st.y) as f32;
                    let l = layout(st.w, st.h, st.scale as f32, st.ui.buttons);
                    if hit_button(&l, lx, ly) == pressed {
                        action = pressed;
                    }
                    st.dirty = true;
                }
                if st.resizing != 0 {
                    apply_resize(st, pt.x, pt.y);
                    st.resizing = 0;
                    save_bounds(st);
                    st.dirty = true;
                    return (action, true);
                }
                let was_drag = st.dragging;
                if was_drag {
                    st.dragging = false;
                    st.x = pt.x - st.drag_dx;
                    st.y = pt.y - st.drag_dy;
                    save_bounds(st);
                    apply_click_through(st);
                    st.dirty = true;
                }
                (action, was_drag)
            })
            .unwrap_or((-1, false));
            if dropped {
                win::release_capture();
            }
            if action >= 0 {
                let _ = with_state(|st| on_button(st, action as usize));
            }
            0
        }
        WM_CAPTURECHANGED => {
            let _ = with_state(|st| {
                if st.dragging {
                    st.dragging = false;
                    save_bounds(st);
                    apply_click_through(st);
                    st.dirty = true;
                }
                if st.resizing != 0 {
                    st.resizing = 0;
                    save_bounds(st);
                    apply_click_through(st);
                    st.dirty = true;
                }
                st.pressed_btn = -1;
            });
            0
        }
        WM_RBUTTONUP => {
            let pt = win::cursor_pos();
            let items = with_state(|st| build_widget_menu(st)).unwrap_or_default();
            if let Some(cmd) = win::show_menu(hwnd, pt.x, pt.y, &items) {
                let _ = with_state(|st| handle_cmd(st, cmd));
            }
            0
        }
        WM_TIMER => {
            match wparam {
                TIMER_TICK => {
                    let _ = with_state(|st| on_tick(st));
                }
                TIMER_HOVER => {
                    let _ = with_state(|st| {
                        update_hover(st);
                        if st.rolling {
                            st.dirty = true;
                        }
                        if st.dirty {
                            st.dirty = false;
                            render(st);
                        }
                    });
                }
                _ => {}
            }
            0
        }
        WM_APP_WAKE => {
            drain_events();
            let _ = with_state(|st| {
                if st.dirty {
                    st.dirty = false;
                    render(st);
                }
            });
            0
        }
        WM_CLOSE => {
            let _ = with_state(|st| save_bounds(st));
            win::destroy_window(hwnd);
            0
        }
        WM_DESTROY => {
            let _ = with_state(|st| save_bounds(st));
            win::post_quit();
            0
        }
        _ => win::def_window_proc(hwnd, msg, wparam, lparam),
    }
}



