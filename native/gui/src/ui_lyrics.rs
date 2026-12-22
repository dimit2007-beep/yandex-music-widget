//! Native lyrics window: a layered Win32 window rendering the synced lyrics
//! with active-line highlight, auto-scroll, messages/spinner states and its
//! own context menu. Mirrors `lyrics-renderer.js` / `lyrics.css`.

use crate::engine::UiEv;
use crate::paint::{self, Canvas};
use crate::state::{
    self, log_line, now_ms, Bounds, LyricLine, LyricsTrack, LyricsUiConfig, LyricsUiState, TrackState,
};
use crate::win::{self, Hwnd};
use std::cell::RefCell;
use std::sync::mpsc::Sender;
use std::sync::Arc;

const WS_VISIBLE: u32 = 0x1000_0000;
const WM_DESTROY: u32 = 0x0002;
const WM_CLOSE: u32 = 0x0010;
const WM_SETCURSOR: u32 = 0x0020;
const WM_MOUSEACTIVATE: u32 = 0x0021;
const WM_KEYDOWN: u32 = 0x0100;
const WM_TIMER: u32 = 0x0113;
const WM_MOUSEMOVE: u32 = 0x0200;
const WM_LBUTTONDOWN: u32 = 0x0201;
const WM_LBUTTONUP: u32 = 0x0202;
const WM_RBUTTONUP: u32 = 0x0205;
const WM_MOUSEWHEEL: u32 = 0x020A;
const WM_CAPTURECHANGED: u32 = 0x0215;
const MA_NOACTIVATE: isize = 3;
const TIMER_TICK: usize = 1;
const VK_LBUTTON: i32 = 0x01;
const VK_ESCAPE: usize = 0x1B;

const BG: [f32; 3] = [14.0 / 255.0, 14.0 / 255.0, 18.0 / 255.0];
const TEXT: [f32; 3] = [242.0 / 255.0, 242.0 / 255.0, 245.0 / 255.0];
const MUTED: [f32; 3] = [0x97 as f32 / 255.0, 0x97 as f32 / 255.0, 0xa2 as f32 / 255.0];
const ACCENT: [f32; 3] = [1.0, 0.8, 0.0];

const LINE_H_DIP: f32 = 26.4; // 16px * 1.65
const LINE_PAD_TOP_DIP: f32 = 1.0;
const SCROLL_PAD_TOP_DIP: f32 = 22.0;
const LINES_PAD_TOP_DIP: f32 = 8.0;
const CONTENT_TOP_DIP: f32 = SCROLL_PAD_TOP_DIP + LINES_PAD_TOP_DIP; // 30
const SCROLL_PAD_BOTTOM_DIP: f32 = 30.0;

#[derive(Clone)]
struct LyricsCtx {
    owner: Hwnd,
    tx: Sender<UiEv>,
    wake: Arc<dyn Fn() + Send + Sync>,
    scale: f64,
}

struct LyricsFonts {
    line: isize,
    line_bold: isize,
    msg_title: isize,
    msg_sub: isize,
    retry: isize,
}

impl LyricsFonts {
    fn new(scale: f64) -> Self {
        let px = |v: f64| (v * scale).round().max(1.0) as f32;
        Self {
            line: paint::create_font(px(16.0), 400, "Segoe UI"),
            // CSS 600 renders in the bold face on the target setup (same as
            // the widget title).
            line_bold: paint::create_font(px(16.0), 700, "Segoe UI"),
            msg_title: paint::create_font(px(15.0), 700, "Segoe UI"),
            msg_sub: paint::create_font(px(12.5), 400, "Segoe UI"),
            retry: paint::create_font(px(12.0), 400, "Segoe UI"),
        }
    }
}

impl Drop for LyricsFonts {
    fn drop(&mut self) {
        for f in [self.line, self.line_bold, self.msg_title, self.msg_sub, self.retry] {
            paint::delete_font(f);
        }
    }
}

#[derive(Clone, Default)]
struct ItemLayout {
    idx: usize,
    gap: bool,
    top: f32,
    height: f32,
    rows: Vec<String>,
}

struct LyricsState {
    hwnd: Hwnd,
    scale: f64,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    topmost: bool,
    fg_mode: &'static str,
    transparent: bool,
    ui: LyricsUiConfig,
    view: LyricsUiState,
    authorized: bool,
    no_text: String,
    sync_pos_ms: i64,
    sync_at: i64,
    sync_paused: bool,
    sync_duration_ms: i64,
    sync_speed: f64,
    scroll_top: f32,
    scroll_target: Option<f32>,
    scroll_grab: Option<f32>,
    content_h: f32,
    active: i32,
    follow: bool,
    follow_until: i64,
    last_track_key: Option<String>,
    layout: Vec<ItemLayout>,
    retry_rect: Option<(f32, f32, f32, f32)>,
    retry_hover: bool,
    retry_pressed: bool,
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
    canvas: Option<Canvas>,
    fonts: LyricsFonts,
}

impl LyricsState {
    fn reset_sync(&mut self) {
        self.sync_pos_ms = 0;
        self.sync_at = 0;
        self.sync_paused = true;
        self.sync_duration_ms = 0;
        self.sync_speed = 1.0;
    }
}

thread_local! {
    static LYR: RefCell<Option<Box<LyricsState>>> = RefCell::new(None);
    static CTX: RefCell<Option<LyricsCtx>> = RefCell::new(None);
}

fn with_lyr<R>(f: impl FnOnce(&mut LyricsState) -> R) -> Option<R> {
    LYR.with(|cell| cell.borrow_mut().as_mut().map(|st| f(st)))
}

fn send_cmd(id: u32) {
    CTX.with(|c| {
        if let Some(ctx) = c.borrow().as_ref() {
            let _ = ctx.tx.send(UiEv::TrayCmd(id));
            (ctx.wake)();
        }
    });
}

// ---------------------------------------------------------------------------
// Public API (called from the widget UI thread)
// ---------------------------------------------------------------------------

pub fn init(owner: Hwnd, tx: Sender<UiEv>, wake: Arc<dyn Fn() + Send + Sync>) {
    let scale = paint::dpi_scale();
    CTX.with(|c| {
        *c.borrow_mut() = Some(LyricsCtx { owner, tx, wake, scale });
    });
}

pub fn is_open() -> bool {
    with_lyr(|st| win::is_window_visible(st.hwnd)).unwrap_or(false)
}

/// Creates the window if needed and shows it without activating.
pub fn open(widget_bounds: (i32, i32, i32, i32), topmost: bool, fg: &'static str) {
    if with_lyr(|st| st.hwnd).is_none() && create_window(widget_bounds).is_none() {
        return;
    }
    let Some(hwnd) = with_lyr(|st| st.hwnd) else {
        return;
    };
    win::show_window(hwnd, true);
    apply_display(topmost);
    with_lyr(|st| {
        st.fg_mode = fg;
        apply_transparency(st);
        st.dirty = true;
    });
}

pub fn close() {
    let Some(hwnd) = with_lyr(|st| st.hwnd) else {
        return;
    };
    win::destroy_window(hwnd);
    LYR.with(|cell| {
        *cell.borrow_mut() = None;
    });
}

pub fn apply_ui(ui: &LyricsUiConfig) {
    with_lyr(|st| {
        st.ui = ui.clone();
        st.dirty = true;
    });
}

pub fn apply_display(topmost: bool) {
    let info = with_lyr(|st| {
        st.topmost = topmost;
        (st.hwnd, st.x, st.y)
    });
    if let Some((hwnd, _, _)) = info {
        win::set_topmost(hwnd, topmost);
        with_lyr(|st| apply_transparency(st));
    }
}

pub fn apply_fg(mode: &'static str) {
    with_lyr(|st| {
        if st.fg_mode != mode {
            st.fg_mode = mode;
            apply_transparency(st);
            st.dirty = true;
        }
    });
}

pub fn set_view(view: &LyricsUiState, authorized: bool, no_text: &str) {
    with_lyr(|st| {
        let new_key = track_key(view.track.as_ref());
        if new_key != st.last_track_key {
            st.last_track_key = new_key;
            st.active = -1;
            st.follow = true;
            st.follow_until = 0;
            st.reset_sync();
            st.scroll_top = 0.0;
            st.scroll_target = None;
            st.scroll_grab = None;
        }
        st.authorized = authorized;
        st.no_text = no_text.to_string();
        let ready = view.status == "ready" && view.lines.as_ref().map_or(false, |l| !l.is_empty());
        st.view = view.clone();
        if ready {
            rebuild_layout(st);
            update_active(st, true);
        } else {
            st.layout.clear();
            st.active = -1;
            st.content_h = 0.0;
            st.scroll_top = 0.0;
            st.scroll_target = None;
        }
        st.dirty = true;
    });
}

pub fn apply_sync(track: &TrackState) {
    with_lyr(|st| {
        apply_sync_inner(st, track);
    });
}

// ---------------------------------------------------------------------------
// Window lifecycle
// ---------------------------------------------------------------------------

fn track_key(tr: Option<&LyricsTrack>) -> Option<String> {
    tr.map(|t| {
        t.track_id
            .clone()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                format!(
                    "{}|{}",
                    t.title.clone().unwrap_or_default(),
                    t.artists.clone().unwrap_or_default()
                )
            })
    })
}

fn load_or_default_bounds(widget: (i32, i32, i32, i32), scale: f64) -> Bounds {
    let saved: Bounds = state::load_json("lyrics-window.json");
    let min_w = 280.0 * scale;
    let min_h = 220.0 * scale;
    if saved.width > 0.0 && saved.height > 0.0 {
        let phys = Bounds::new(
            saved.x * scale,
            saved.y * scale,
            saved.width * scale,
            saved.height * scale,
        );
        if let Some(b) = win::fit_bounds(&phys) {
            return Bounds::new(b.x, b.y, b.width.max(min_w), b.height.max(min_h));
        }
    }
    let (wx, wy, ww, _wh) = (
        widget.0 as f64 / scale,
        widget.1 as f64 / scale,
        widget.2 as f64 / scale,
        widget.3 as f64 / scale,
    );
    let cx = widget.0 + widget.2 / 2;
    let cy = widget.1 + widget.3 / 2;
    let areas = win::work_areas();
    let area = areas
        .iter()
        .find(|&&(x, y, w, h)| cx >= x && cx <= x + w && cy >= y && cy <= y + h)
        .copied()
        .unwrap_or_else(|| win::primary_work_area());
    let (ax, ay, aw, ah) = (
        area.0 as f64 / scale,
        area.1 as f64 / scale,
        area.2 as f64 / scale,
        area.3 as f64 / scale,
    );
    let width = 360.0f64.min(aw - 24.0).max(260.0);
    let height = 480.0f64.min(ah - 24.0).max(220.0);
    let mut x = wx + ww + 12.0;
    if x + width > ax + aw {
        x = wx - width - 12.0;
    }
    x = x.max(ax + 10.0).min(ax + aw - width - 10.0);
    let y = wy.max(ay + 10.0).min(ay + ah - height - 10.0);
    Bounds::new(
        (x * scale).round(),
        (y * scale).round(),
        (width * scale).round(),
        (height * scale).round(),
    )
}

fn create_window(widget_bounds: (i32, i32, i32, i32)) -> Option<()> {
    let ctx = CTX.with(|c| c.borrow().clone())?;
    let scale = ctx.scale;
    let b = load_or_default_bounds(widget_bounds, scale);
    let (x, y, w, h) = (b.x_i(), b.y_i(), b.w_i().max(1), b.h_i().max(1));
    let _ = ctx.owner;
    win::register_class("YMLyricsWindow", wnd_proc);
    let hwnd = win::create_layered_window("YMLyricsWindow", "Текст песни", x, y, w, h);
    if hwnd == 0 {
        log_line("widget.log", "[lyrics] CreateWindowExW failed");
        return None;
    }
    let canvas = Canvas::new(w, h);
    if canvas.is_none() {
        log_line("widget.log", "[lyrics] Canvas::new failed");
        win::destroy_window(hwnd);
        return None;
    }
    let ui: LyricsUiConfig = state::load_json("lyrics-ui.json");
    let fg = win::foreground_mode(win::own_pid());
    let st = LyricsState {
        hwnd,
        scale,
        x,
        y,
        w,
        h,
        topmost: true,
        fg_mode: fg,
        transparent: false,
        ui,
        view: LyricsUiState::empty(),
        authorized: false,
        no_text: "search".into(),
        sync_pos_ms: 0,
        sync_at: 0,
        sync_paused: true,
        sync_duration_ms: 0,
        sync_speed: 1.0,
        scroll_top: 0.0,
        scroll_target: None,
        scroll_grab: None,
        content_h: 0.0,
        active: -1,
        follow: true,
        follow_until: 0,
        last_track_key: None,
        layout: Vec::new(),
        retry_rect: None,
        retry_hover: false,
        retry_pressed: false,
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
        canvas,
        fonts: LyricsFonts::new(scale),
    };
    LYR.with(|cell| {
        *cell.borrow_mut() = Some(Box::new(st));
    });
    win::set_timer(hwnd, TIMER_TICK, 60);
    Some(())
}

fn save_bounds(st: &LyricsState) {
    let s = st.scale;
    let b = Bounds::new(
        (st.x as f64 / s).round(),
        (st.y as f64 / s).round(),
        (st.w as f64 / s).round(),
        (st.h as f64 / s).round(),
    );
    state::save_json("lyrics-window.json", &b);
}

fn apply_transparency(st: &mut LyricsState) {
    let transparent =
        st.fg_mode != "desktop" && !st.dragging && st.resizing == 0 && st.scroll_grab.is_none();
    if st.transparent != transparent {
        st.transparent = transparent;
        win::set_transparent(st.hwnd, transparent, st.topmost);
    }
}

const EDGE_L: u8 = 1;
const EDGE_R: u8 = 2;
const EDGE_T: u8 = 4;
const EDGE_B: u8 = 8;
const RESIZE_MARGIN_DIP: f32 = 4.0;
const RESIZE_CORNER_DIP: f32 = 12.0;
const SCROLLBAR_W_DIP: f32 = 8.0;
const SCROLLBAR_HIT_W_DIP: f32 = 9.0;

/// Border zone for resizing (physical pixels). 0 when the edge is not hit.
/// The rounded corners are fully transparent in the layered window (alpha 0
/// passes hit-testing through), so the diagonal corner zone is wider than the
/// straight edges: only the part of the arc inside the rounded rect is hittable.
fn edge_at(st: &LyricsState, lx: f32, ly: f32) -> u8 {
    if st.ui.locked || st.dragging || st.scroll_grab.is_some() {
        return 0;
    }
    let w = st.w as f32;
    let h = st.h as f32;
    if lx < 0.0 || ly < 0.0 || lx >= w || ly >= h {
        return 0;
    }
    let s = st.scale as f32;
    let m = (RESIZE_MARGIN_DIP * s).min(w * 0.25).min(h * 0.25);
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
        let c = (RESIZE_CORNER_DIP * s).min(w * 0.3).min(h * 0.3);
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

fn apply_resize(st: &mut LyricsState, px: i32, py: i32) {
    let edge = st.resizing;
    if edge == 0 {
        return;
    }
    let dx = px - st.rz_px;
    let dy = py - st.rz_py;
    let s = st.scale as f32;
    let min_w = (280.0 * s).round() as i32;
    let min_h = (220.0 * s).round() as i32;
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
        if st.view.status == "ready" && st.view.lines.is_some() {
            rebuild_layout(st);
            let h_dip = st.h as f32 / s;
            let max_scroll = (st.content_h - h_dip).max(0.0);
            st.scroll_top = st.scroll_top.clamp(0.0, max_scroll);
            st.scroll_target = None;
            update_active(st, true);
        }
        render(st);
    }
}

// ---------------------------------------------------------------------------
// Scrolling / sync
// ---------------------------------------------------------------------------

fn position_now(st: &LyricsState, now: i64) -> i64 {
    if st.sync_paused {
        return st.sync_pos_ms;
    }
    let p = st.sync_pos_ms as f64 + (now - st.sync_at) as f64 * st.sync_speed;
    if st.sync_duration_ms > 0 {
        p.min(st.sync_duration_ms as f64) as i64
    } else {
        p as i64
    }
}

fn apply_sync_inner(st: &mut LyricsState, track: &TrackState) {
    let now = now_ms();
    let at = if track.received_at != 0 { track.received_at } else { now };
    let speed = if track.playback_speed != 0.0 { track.playback_speed } else { 1.0 };
    let sample = (track.progress_ms as f64
        + if track.paused { 0.0 } else { (now - at) as f64 * speed })
    .max(0.0);
    let cur = position_now(st, now) as f64;
    let seek = st.sync_duration_ms == 0
        || st.sync_paused != track.paused
        || (sample - cur).abs() > 1500.0;
    st.sync_pos_ms = if seek { sample as i64 } else { cur as i64 };
    st.sync_at = now;
    st.sync_paused = track.paused;
    if track.duration_ms != 0 {
        st.sync_duration_ms = track.duration_ms;
    }
    st.sync_speed = speed;
    update_active(st, false);
}

fn update_active(st: &mut LyricsState, force: bool) {
    if !st.view.synced || st.view.status != "ready" || st.view.lines.is_none() {
        if st.active != -1 {
            st.active = -1;
            st.dirty = true;
        }
        return;
    }
    let pos = position_now(st, now_ms());
    let mut idx: i32 = -1;
    if let Some(lines) = &st.view.lines {
        for (i, l) in lines.iter().enumerate() {
            if let Some(t) = l.time_ms {
                if t <= pos {
                    idx = i as i32;
                } else {
                    break;
                }
            }
        }
        if idx < 0 {
            idx = lines
                .iter()
                .position(|l| l.time_ms.is_some())
                .map(|i| i as i32)
                .unwrap_or(-1);
        }
    }
    if idx != st.active || force {
        set_active(st, idx);
    }
}

fn set_active(st: &mut LyricsState, idx: i32) {
    st.active = idx;
    st.dirty = true;
    if idx >= 0 && st.follow {
        scroll_to_active(st);
    }
}

fn scroll_to_active(st: &mut LyricsState) {
    if st.active < 0 {
        return;
    }
    let Some(item) = st
        .layout
        .iter()
        .find(|it| !it.gap && it.idx == st.active as usize)
    else {
        return;
    };
    let h_dip = st.h as f32 / st.scale as f32;
    let max_scroll = (st.content_h - h_dip).max(0.0);
    let center = CONTENT_TOP_DIP + item.top + item.height * 0.5;
    let target = (center - h_dip * 0.5).clamp(0.0, max_scroll);
    st.scroll_target = Some(target);
}

fn stop_follow(st: &mut LyricsState, now: i64) {
    st.follow = false;
    st.follow_until = now + 6000;
}

fn scrollbar_thumb_dip(scroll_top: f32, content_h: f32, h_dip: f32) -> (f32, f32) {
    let content = content_h.max(h_dip);
    let thumb_h = (h_dip * h_dip / content).clamp(24.0, h_dip);
    let max_scroll = (content - h_dip).max(0.001);
    let ty = (scroll_top / max_scroll).clamp(0.0, 1.0) * (h_dip - thumb_h);
    (ty, thumb_h)
}

fn scrollbar_thumb(st: &LyricsState) -> (f32, f32) {
    let s = st.scale as f32;
    let (ty, th) = scrollbar_thumb_dip(st.scroll_top, st.content_h, st.h as f32 / s);
    (ty * s, th * s)
}

fn apply_scrollbar_drag(st: &mut LyricsState, ly_dev: f32) {
    let s = st.scale as f32;
    let h_dev = st.h as f32;
    let h_dip = h_dev / s;
    let grab = st.scroll_grab.unwrap_or(0.0);
    let (_, thumb_h_dev) = scrollbar_thumb(st);
    let track = h_dev - thumb_h_dev;
    let max_scroll = (st.content_h - h_dip).max(0.0);
    if track > 0.0 && max_scroll > 0.0 {
        let ty = (ly_dev - grab).clamp(0.0, track);
        st.scroll_top = (ty / track) * max_scroll;
    }
}

// ---------------------------------------------------------------------------
// Layout
// ---------------------------------------------------------------------------

fn wrap_text(c: &mut Canvas, font: isize, text: &str, max_w: f32) -> Vec<String> {
    let mut rows: Vec<String> = Vec::new();
    let mut cur = String::new();
    for word in text.split_whitespace() {
        let cand = if cur.is_empty() {
            word.to_string()
        } else {
            format!("{} {}", cur, word)
        };
        if c.text_width(font, &cand) <= max_w {
            cur = cand;
            continue;
        }
        if !cur.is_empty() {
            rows.push(std::mem::take(&mut cur));
        }
        if c.text_width(font, word) <= max_w {
            cur = word.to_string();
            continue;
        }
        let mut chunk = String::new();
        for ch in word.chars() {
            let test = format!("{}{}", chunk, ch);
            if c.text_width(font, &test) > max_w && !chunk.is_empty() {
                rows.push(std::mem::take(&mut chunk));
            }
            chunk.push(ch);
        }
        cur = chunk;
    }
    if !cur.is_empty() || rows.is_empty() {
        rows.push(cur);
    }
    rows
}

fn rebuild_layout(st: &mut LyricsState) {
    let lines: Vec<LyricLine> = st.view.lines.clone().unwrap_or_default();
    let s = st.scale as f32;
    let w_dip = st.w as f32 / s;
    let max_w = (w_dip - 56.0).max(40.0) * s;
    let mut layout = Vec::with_capacity(lines.len());
    let mut y = 0.0f32;
    {
        let Some(c) = st.canvas.as_mut() else {
            return;
        };
        let fonts = &st.fonts;
        for (idx, line) in lines.iter().enumerate() {
            if line.text.trim().is_empty() {
                layout.push(ItemLayout {
                    idx,
                    gap: true,
                    top: y,
                    height: 10.0,
                    rows: Vec::new(),
                });
                y += 10.0;
                continue;
            }
            let rows = wrap_text(c, fonts.line_bold, &line.text, max_w);
            let h = rows.len() as f32 * LINE_H_DIP + 2.0;
            layout.push(ItemLayout {
                idx,
                gap: false,
                top: y,
                height: h,
                rows,
            });
            y += h;
        }
    }
    let h_dip = st.h as f32 / s;
    st.content_h = CONTENT_TOP_DIP + y + 0.4 * h_dip + SCROLL_PAD_BOTTOM_DIP;
    st.layout = layout;
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

fn draw_lines(
    c: &mut Canvas,
    fonts: &LyricsFonts,
    layout: &[ItemLayout],
    scroll_top: f32,
    active: i32,
    content_h: f32,
    w: i32,
    h: i32,
    s: f32,
) {
    let h_dip = h as f32 / s;
    let line_lh = c.font_height(fonts.line) as f32;
    let clip = Some((0.0, 0.0, w as f32, h as f32));
    let fade = Some((14.0 * s, 20.0 * s));
    for item in layout {
        if item.gap {
            continue;
        }
        let top_dip = item.top - scroll_top + CONTENT_TOP_DIP;
        if top_dip + item.height < -4.0 || top_dip > h_dip + 4.0 {
            continue;
        }
        let is_active = active >= 0 && item.idx == active as usize;
        let font = if is_active { fonts.line_bold } else { fonts.line };
        let color = if is_active {
            [1.0, 1.0, 1.0, 1.0]
        } else {
            [TEXT[0], TEXT[1], TEXT[2], 0.55]
        };
        for (r, row) in item.rows.iter().enumerate() {
            let row_top_dip = top_dip + LINE_PAD_TOP_DIP + r as f32 * LINE_H_DIP;
            let ty_dip = row_top_dip + (LINE_H_DIP - line_lh / s) * 0.5;
            let tx = 24.0 * s;
            let ty = ty_dip * s;
            let mask = c.text_mask(font, row, 0.0);
            if mask.w <= 0 {
                continue;
            }
            if is_active {
                c.blend_mask_shadow(
                    &mask,
                    tx,
                    ty,
                    0.0,
                    0.0,
                    20.0 * s,
                    ACCENT,
                    0.22,
                    clip,
                    fade,
                );
            }
            c.blend_mask(&mask, tx, ty, color, clip, fade);
        }
    }
    if content_h > h_dip + 0.5 {
        let (ty, th) = scrollbar_thumb_dip(scroll_top, content_h, h_dip);
        c.fill_round_rect(
            w as f32 - SCROLLBAR_W_DIP * s,
            ty * s,
            4.0 * s,
            th * s,
            2.0 * s,
            [1.0, 1.0, 1.0, 0.16],
        );
    }
}

fn draw_message(
    c: &mut Canvas,
    fonts: &LyricsFonts,
    view: &LyricsUiState,
    authorized: bool,
    no_text: &str,
    w: i32,
    h: i32,
    s: f32,
    now: i64,
    retry_hover: bool,
) -> Option<(f32, f32, f32, f32)> {
    let status = view.status.as_str();
    let (title, sub, retry): (String, String, bool) = match status {
        "loading" => {
            let sub = match &view.track {
                Some(tr) if tr.title.as_deref().map_or(false, |t| !t.is_empty()) => {
                    tr.artists.clone().unwrap_or_default()
                }
                _ => "Одну секунду".to_string(),
            };
            ("Ищу текст…".to_string(), sub, false)
        }
        "searching" => (
            "Ищу текст в интернете…".into(),
            "В Яндексе нет синхронного текста — проверяю другие источники.".into(),
            false,
        ),
        "empty" => (
            "Пока тишина…".into(),
            "Включите музыку в Яндекс Музыке — текст появится здесь.".into(),
            false,
        ),
        "none" => {
            let sub = if view.searched_online {
                "Ни в Яндекс Музыке, ни в интернете текста для этого трека нет.".to_string()
            } else if no_text == "hide" {
                "Для этого трека нет синхронного текста (LRC).".to_string()
            } else if authorized {
                "Для этого трека текста нет в Яндекс Музыке.".to_string()
            } else {
                "Войдите через Яндекс (ПКМ по плашке), чтобы открывать полные тексты песен."
                    .to_string()
            };
            ("Текст не найден".into(), sub, false)
        }
        "error" => (
            "Не удалось загрузить текст".into(),
            "Проверьте подключение к интернету и попробуйте ещё раз.".into(),
            true,
        ),
        _ => ("Текст песни".into(), String::new(), false),
    };
    let spinning = status == "loading" || status == "searching";
    let title_lh = c.font_height(fonts.msg_title) as f32;
    let sub_lh = c.font_height(fonts.msg_sub) as f32;
    let sub_lh_dip = 18.75f32;
    let sub_rows = if sub.is_empty() {
        Vec::new()
    } else {
        wrap_text(c, fonts.msg_sub, &sub, 270.0 * s)
    };
    let sub_h = sub_rows.len() as f32 * sub_lh_dip * s;
    let btn_label = "Попробовать снова";
    let btn_lh = c.font_height(fonts.retry) as f32;
    let btn_h = btn_lh + 14.0 * s + 2.0 * s;
    let btn_w = if retry {
        c.text_width(fonts.retry, btn_label) + 28.0 * s + 2.0 * s
    } else {
        0.0
    };
    let gap = 8.0 * s;
    let mut total = 0.0f32;
    if spinning {
        total += 34.0 * s + gap;
    }
    total += title_lh + gap + sub_h;
    if retry {
        total += gap + 10.0 * s + btn_h;
    }
    let top = 28.0 * s + ((h as f32 - 40.0 * s - 28.0 * s - total) * 0.5).max(0.0);
    let mut y = top;
    if spinning {
        let cx = w as f32 * 0.5;
        let cy = y + 15.0 * s;
        let r = 14.0 * s;
        let thick = 2.0 * s;
        c.stroke_arc(cx, cy, r, thick, 0.0, std::f32::consts::TAU, [1.0, 1.0, 1.0, 0.14]);
        let ang = (now.rem_euclid(800) as f32 / 800.0) * std::f32::consts::TAU;
        let start = -std::f32::consts::FRAC_PI_2 - std::f32::consts::FRAC_PI_4 + ang;
        c.stroke_arc(
            cx,
            cy,
            r,
            thick,
            start,
            std::f32::consts::FRAC_PI_2,
            [ACCENT[0], ACCENT[1], ACCENT[2], 1.0],
        );
        y += 34.0 * s + gap;
    }
    {
        let tw = c.text_width(fonts.msg_title, &title);
        let mask = c.text_mask(fonts.msg_title, &title, 0.0);
        c.blend_mask(
            &mask,
            (w as f32 - tw) * 0.5,
            y,
            [TEXT[0], TEXT[1], TEXT[2], 1.0],
            None,
            None,
        );
        y += title_lh + gap;
    }
    for row in &sub_rows {
        let tw = c.text_width(fonts.msg_sub, row);
        let mask = c.text_mask(fonts.msg_sub, row, 0.0);
        let ty = y + (sub_lh_dip * s - sub_lh) * 0.5;
        c.blend_mask(
            &mask,
            (w as f32 - tw) * 0.5,
            ty,
            [MUTED[0], MUTED[1], MUTED[2], 1.0],
            None,
            None,
        );
        y += sub_lh_dip * s;
    }
    let mut rect = None;
    if retry {
        y += gap + 10.0 * s;
        let bx = (w as f32 - btn_w) * 0.5;
        let radius = btn_h * 0.5;
        if retry_hover {
            c.fill_round_rect(bx, y, btn_w, btn_h, radius, [ACCENT[0], ACCENT[1], ACCENT[2], 0.12]);
        }
        c.stroke_round_rect(
            bx,
            y,
            btn_w,
            btn_h,
            radius,
            1.0 * s,
            [
                ACCENT[0],
                ACCENT[1],
                ACCENT[2],
                if retry_hover { 1.0 } else { 0.45 },
            ],
        );
        let tw = c.text_width(fonts.retry, btn_label);
        let mask = c.text_mask(fonts.retry, btn_label, 0.0);
        c.blend_mask(
            &mask,
            (w as f32 - tw) * 0.5,
            y + (btn_h - btn_lh) * 0.5,
            [ACCENT[0], ACCENT[1], ACCENT[2], 1.0],
            None,
            None,
        );
        rect = Some((bx, y, bx + btn_w, y + btn_h));
    }
    rect
}

fn render(st: &mut LyricsState) {
    let s = st.scale as f32;
    let w = st.w;
    let h = st.h;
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
    let hwnd = st.hwnd;
    let alpha = if st.ui.opacity == 0 {
        1.0 / 255.0
    } else {
        st.ui.opacity as f32 / 100.0
    };
    let is_lines = st.view.status == "ready" && !st.layout.is_empty();
    let new_retry_rect;
    {
        let LyricsState {
            canvas,
            fonts,
            layout,
            view,
            authorized,
            no_text,
            scroll_top,
            active,
            content_h,
            retry_hover,
            ..
        } = st;
        let Some(c) = canvas.as_mut() else {
            return;
        };
        c.clear();
        c.fill_round_rect(0.0, 0.0, w as f32, h as f32, 16.0 * s, [BG[0], BG[1], BG[2], alpha]);
        if st_alpha_visible(alpha) {
            c.stroke_round_rect(
                0.5 * s,
                0.5 * s,
                w as f32 - s,
                h as f32 - s,
                16.0 * s - 0.5 * s,
                s,
                [1.0, 1.0, 1.0, 0.08],
            );
        }
        if is_lines {
            draw_lines(c, fonts, layout, *scroll_top, *active, *content_h, w, h, s);
            new_retry_rect = None;
        } else {
            new_retry_rect = draw_message(
                c,
                fonts,
                view,
                *authorized,
                no_text,
                w,
                h,
                s,
                now,
                *retry_hover,
            );
        }
        let _ = c.present(hwnd);
    }
    st.retry_rect = new_retry_rect;
}

fn st_alpha_visible(alpha: f32) -> bool {
    alpha > 0.5
}

// ---------------------------------------------------------------------------
// Tick
// ---------------------------------------------------------------------------

fn cursor_on_retry(st: &LyricsState) -> bool {
    let Some((x0, y0, x1, y1)) = st.retry_rect else {
        return false;
    };
    if !win::is_window_visible(st.hwnd) {
        return false;
    }
    let pt = win::cursor_pos();
    let lx = (pt.x - st.x) as f32;
    let ly = (pt.y - st.y) as f32;
    lx >= x0 && lx <= x1 && ly >= y0 && ly <= y1
}

fn on_tick(st: &mut LyricsState) {
    let now = now_ms();
    let mut need = st.dirty;
    let status = st.view.status.as_str();
    if status == "loading" || status == "searching" {
        need = true;
    }
    if !st.follow && st.follow_until != 0 && now >= st.follow_until {
        st.follow = true;
        st.follow_until = 0;
        if st.active >= 0 {
            scroll_to_active(st);
        }
    }
    if let Some(target) = st.scroll_target {
        let diff = target - st.scroll_top;
        if diff.abs() < 0.4 {
            st.scroll_top = target;
            st.scroll_target = None;
        } else {
            st.scroll_top += diff * 0.22;
        }
        need = true;
    }
    if st.view.synced && st.view.status == "ready" && !st.sync_paused {
        let before = st.active;
        update_active(st, false);
        if st.active != before {
            need = true;
        }
    }
    let hover = cursor_on_retry(st);
    if hover != st.retry_hover {
        st.retry_hover = hover;
        need = true;
    }
    if need {
        st.dirty = false;
        render(st);
    }
}

// ---------------------------------------------------------------------------
// Menu
// ---------------------------------------------------------------------------

fn build_menu(ui: &LyricsUiConfig) -> Vec<win::MenuEntry> {
    let mut items = Vec::new();
    items.push(win::action(win::CMD_LYRICS_LOCK, "Зафиксировать положение", ui.locked));
    let opacity: Vec<win::MenuEntry> = state::OPACITIES
        .iter()
        .enumerate()
        .map(|(i, &v)| {
            win::action(
                win::CMD_LYRICS_OPACITY_BASE + i as u32,
                &state::opacity_label(v),
                ui.opacity == v,
            )
        })
        .collect();
    items.push(win::MenuEntry::Sub {
        label: "Прозрачность фона".into(),
        items: opacity,
    });
    items.push(win::MenuEntry::Sub {
        label: "Если нет синхронного текста".into(),
        items: vec![
            win::action(
                win::CMD_LYRICS_NOTEXT_SEARCH,
                "Искать текст в интернете",
                ui.no_text != "hide",
            ),
            win::action(
                win::CMD_LYRICS_NOTEXT_HIDE,
                "Скрывать окно",
                ui.no_text == "hide",
            ),
        ],
    });
    items.push(win::MenuEntry::Sep);
    items.push(win::action(win::CMD_LYRICS_CLOSE, "Закрыть", false));
    items
}

// ---------------------------------------------------------------------------
// Window procedure
// ---------------------------------------------------------------------------

unsafe extern "system" fn wnd_proc(hwnd: Hwnd, msg: u32, wparam: usize, lparam: isize) -> isize {
    match msg {
        WM_MOUSEACTIVATE => MA_NOACTIVATE,
        WM_SETCURSOR => {
            let id = with_lyr(|st| {
                if st.resizing != 0 {
                    return edge_cursor(st.resizing);
                }
                if st.dragging || st.scroll_grab.is_some() {
                    return win::IDC_SIZEALL;
                }
                if st.retry_hover {
                    return win::IDC_HAND;
                }
                if st.ui.locked {
                    return win::IDC_ARROW;
                }
                let pt = win::cursor_pos();
                let lx = (pt.x - st.x) as f32;
                let ly = (pt.y - st.y) as f32;
                let edge = edge_at(st, lx, ly);
                if edge != 0 {
                    return edge_cursor(edge);
                }
                let s = st.scale as f32;
                let h_dip = st.h as f32 / s;
                let over_sb = st.content_h > h_dip + 0.5
                    && lx >= st.w as f32 - SCROLLBAR_HIT_W_DIP * s
                    && lx < st.w as f32 - RESIZE_MARGIN_DIP * s;
                let over_retry = st.retry_rect.map_or(false, |(x0, y0, x1, y1)| {
                    lx >= x0 && lx <= x1 && ly >= y0 && ly <= y1
                });
                if over_sb || over_retry {
                    win::IDC_ARROW
                } else {
                    win::IDC_SIZEALL
                }
            })
            .unwrap_or(win::IDC_ARROW);
            win::set_cursor(id);
            1
        }
        WM_LBUTTONDOWN => {
            let pt = win::cursor_pos();
            let start = with_lyr(|st| {
                let lx = (pt.x - st.x) as f32;
                let ly = (pt.y - st.y) as f32;
                let s = st.scale as f32;
                if let Some((x0, y0, x1, y1)) = st.retry_rect {
                    if lx >= x0 && lx <= x1 && ly >= y0 && ly <= y1 {
                        st.retry_pressed = true;
                        return Some(0u8);
                    }
                }
                if st.ui.locked {
                    return None;
                }
                let edge = edge_at(st, lx, ly);
                if edge != 0 {
                    st.resizing = edge;
                    st.rz_x = st.x;
                    st.rz_y = st.y;
                    st.rz_w = st.w;
                    st.rz_h = st.h;
                    st.rz_px = pt.x;
                    st.rz_py = pt.y;
                    return Some(3u8);
                }
                let h_dip = st.h as f32 / s;
                if lx >= st.w as f32 - SCROLLBAR_HIT_W_DIP * s
                    && lx < st.w as f32 - RESIZE_MARGIN_DIP * s
                    && st.content_h > h_dip + 0.5
                {
                    let (thumb_y, thumb_h) = scrollbar_thumb(st);
                    if ly >= thumb_y && ly <= thumb_y + thumb_h {
                        st.scroll_grab = Some(ly - thumb_y);
                    } else {
                        st.scroll_grab = Some(thumb_h * 0.5);
                        apply_scrollbar_drag(st, ly);
                    }
                    st.scroll_target = None;
                    stop_follow(st, now_ms());
                    st.dirty = true;
                    return Some(1u8);
                }
                st.drag_dx = pt.x - st.x;
                st.drag_dy = pt.y - st.y;
                st.dragging = true;
                Some(2u8)
            })
            .flatten();
            match start {
                Some(0) => {
                    with_lyr(|st| st.dirty = true);
                }
                Some(1) => {
                    win::set_capture(hwnd);
                }
                Some(2) => {
                    win::set_capture(hwnd);
                    let desktop = with_lyr(|st| !st.topmost).unwrap_or(false);
                    win::raise_window(hwnd, desktop);
                }
                Some(3) => {
                    win::set_capture(hwnd);
                    let desktop = with_lyr(|st| !st.topmost).unwrap_or(false);
                    win::raise_window(hwnd, desktop);
                    with_lyr(|st| apply_transparency(st));
                }
                _ => {}
            }
            0
        }
        WM_MOUSEMOVE => {
            let pt = win::cursor_pos();
            let moved = with_lyr(|st| {
                if st.resizing != 0 {
                    if !win::key_down(VK_LBUTTON) {
                        st.resizing = 0;
                        return Some((st.hwnd, st.x, st.y, true));
                    }
                    apply_resize(st, pt.x, pt.y);
                    return None;
                }
                if st.scroll_grab.is_some() {
                    apply_scrollbar_drag(st, (pt.y - st.y) as f32);
                    st.dirty = true;
                    return None;
                }
                if st.dragging {
                    if !win::key_down(VK_LBUTTON) {
                        st.dragging = false;
                        return Some((st.hwnd, st.x, st.y, true));
                    }
                    let nx = pt.x - st.drag_dx;
                    let ny = pt.y - st.drag_dy;
                    if nx == st.x && ny == st.y {
                        return None;
                    }
                    st.x = nx;
                    st.y = ny;
                    return Some((st.hwnd, nx, ny, false));
                }
                None
            })
            .flatten();
            if let Some((h, nx, ny, ended)) = moved {
                if ended {
                    win::release_capture();
                    with_lyr(|st| {
                        save_bounds(st);
                        apply_transparency(st);
                        st.dirty = true;
                    });
                } else {
                    win::move_window(h, nx, ny);
                }
            }
            0
        }
        WM_LBUTTONUP => {
            let pt = win::cursor_pos();
            let (end_drag, end_sb, end_rs, click_retry) = with_lyr(|st| {
                let retry = st.retry_pressed;
                st.retry_pressed = false;
                let sb = st.scroll_grab.take().is_some();
                let drag = st.dragging;
                st.dragging = false;
                let rs = st.resizing != 0;
                if rs {
                    apply_resize(st, pt.x, pt.y);
                    st.resizing = 0;
                }
                (drag, sb, rs, retry)
            })
            .unwrap_or((false, false, false, false));
            if end_drag || end_sb || end_rs {
                win::release_capture();
                with_lyr(|st| {
                    save_bounds(st);
                    apply_transparency(st);
                    st.dirty = true;
                });
            }
            if click_retry {
                let hover = with_lyr(|st| cursor_on_retry(st)).unwrap_or(false);
                if hover {
                    send_cmd(win::CMD_LYRICS_RETRY);
                }
            }
            0
        }
        WM_CAPTURECHANGED => {
            let changed = with_lyr(|st| {
                let c = st.dragging || st.scroll_grab.is_some() || st.resizing != 0;
                st.dragging = false;
                st.scroll_grab = None;
                st.resizing = 0;
                c
            })
            .unwrap_or(false);
            if changed {
                with_lyr(|st| {
                    save_bounds(st);
                    apply_transparency(st);
                    st.dirty = true;
                });
            }
            0
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam >> 16) as i16) as f32;
            with_lyr(|st| {
                let s = st.scale as f32;
                let max = (st.content_h - st.h as f32 / s).max(0.0);
                if max <= 0.0 {
                    return;
                }
                st.scroll_top = (st.scroll_top - (delta / 120.0) * 3.0 * LINE_H_DIP).clamp(0.0, max);
                st.scroll_target = None;
                stop_follow(st, now_ms());
                st.dirty = true;
            });
            0
        }
        WM_RBUTTONUP => {
            let pt = win::cursor_pos();
            let items = with_lyr(|st| build_menu(&st.ui)).unwrap_or_default();
            if let Some(cmd) = win::show_menu(hwnd, pt.x, pt.y, &items) {
                send_cmd(cmd);
            }
            0
        }
        WM_KEYDOWN => {
            if wparam == VK_ESCAPE {
                send_cmd(win::CMD_LYRICS_CLOSE);
            }
            0
        }
        WM_TIMER => {
            if wparam == TIMER_TICK {
                with_lyr(|st| on_tick(st));
            }
            0
        }
        WM_CLOSE => {
            win::destroy_window(hwnd);
            0
        }
        WM_DESTROY => {
            with_lyr(|st| save_bounds(st));
            0
        }
        _ => win::def_window_proc(hwnd, msg, wparam, lparam),
    }
}

#[allow(dead_code)]
fn _use_visible() -> u32 {
    WS_VISIBLE
}
