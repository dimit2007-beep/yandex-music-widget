//! Native clock widget: replaces the Electron `--clock` instance.
//! One process, one layered Win32 window, a few MB of RAM instead of ~300 MB.
//! Keeps the same settings files: clock.json (bounds, DIP) and clock-ui.json.

#![windows_subsystem = "windows"]
#![allow(dead_code)]

#[path = "../state.rs"]
mod state;
#[path = "../win.rs"]
mod win;

use state::{log_line, opacity_label, user_dir, Bounds, ClockUiConfig, OPACITIES};
use std::cell::RefCell;
use std::ffi::c_void;
use std::fs;
use std::ptr;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;
use win::*;

type Hdc = isize;

const WS_POPUP: u32 = 0x8000_0000;
const WS_EX_LAYERED: u32 = 0x0008_0000;

const WM_DESTROY: u32 = 0x0002;
const WM_CLOSE: u32 = 0x0010;
const WM_TIMECHANGE: u32 = 0x001E;
const WM_SETCURSOR: u32 = 0x0020;
const WM_MOUSEACTIVATE: u32 = 0x0021;
const WM_TIMER: u32 = 0x0113;
const WM_MOUSEMOVE: u32 = 0x0200;
const WM_LBUTTONDOWN: u32 = 0x0201;
const WM_LBUTTONUP: u32 = 0x0202;
const WM_RBUTTONUP: u32 = 0x0205;
const WM_CAPTURECHANGED: u32 = 0x0215;

const WM_APP_FG: u32 = 0x8000 + 10;
const WM_APP_CMD: u32 = 0x8000 + 11;

const EV_SHOW: u32 = 0xFFFF_0001;
const TIMER_TICK: usize = 1;

const MA_NOACTIVATE: isize = 3;
const IDC_ARROW: usize = 32512;
const IDC_SIZEALL: usize = 32644;
const MK_LBUTTON: usize = 0x0001;
const IMAGE_ICON: u32 = 1;
const LR_LOADFROMFILE: u32 = 0x10;
const ULW_ALPHA: u32 = 0x02;
const AC_SRC_OVER: u8 = 0;
const AC_SRC_ALPHA: u8 = 1;
const DIB_RGB_COLORS: u32 = 0;
const BI_RGB: u32 = 0;
const TRANSPARENT: i32 = 1;
const LOGPIXELSX: i32 = 88;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Size {
    cx: i32,
    cy: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct SystemTime {
    year: u16,
    month: u16,
    dow: u16,
    day: u16,
    hour: u16,
    minute: u16,
    second: u16,
    ms: u16,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct BlendFunction {
    blend_op: u8,
    blend_flags: u8,
    source_constant_alpha: u8,
    alpha_format: u8,
}

#[repr(C)]
struct BitmapInfoHeader {
    size: u32,
    width: i32,
    height: i32,
    planes: u16,
    bit_count: u16,
    compression: u32,
    size_image: u32,
    x_pels: i32,
    y_pels: i32,
    clr_used: u32,
    clr_important: u32,
}

#[repr(C)]
struct BitmapInfo {
    header: BitmapInfoHeader,
    colors: [u32; 1],
}

#[repr(C)]
struct Msg {
    hwnd: isize,
    message: u32,
    wparam: usize,
    lparam: isize,
    time: u32,
    pt: Point,
    lprivate: u32,
}

#[repr(C)]
struct WndClassExW {
    cb_size: u32,
    style: u32,
    lpfn_wnd_proc: isize,
    cb_cls_extra: i32,
    cb_wnd_extra: i32,
    h_instance: isize,
    h_icon: isize,
    h_cursor: isize,
    hbr_background: isize,
    lpsz_menu_name: *const u16,
    lpsz_class_name: *const u16,
    h_icon_sm: isize,
}

#[link(name = "user32")]
extern "system" {
    fn SetProcessDPIAware() -> i32;
    fn GetDC(hwnd: isize) -> isize;
    fn ReleaseDC(hwnd: isize, hdc: isize) -> i32;
    fn DrawTextW(hdc: isize, text: *const u16, count: i32, rect: *mut Rect, format: u32) -> i32;
    fn UpdateLayeredWindow(
        hwnd: isize,
        hdc_dst: isize,
        ppt_dst: *const Point,
        psize: *const Size,
        hdc_src: isize,
        ppt_src: *const Point,
        cr_key: u32,
        pblend: *const BlendFunction,
        flags: u32,
    ) -> i32;
    fn SetTimer(hwnd: isize, id: usize, elapse: u32, timer_func: *const c_void) -> usize;
    fn KillTimer(hwnd: isize, id: usize) -> i32;
    fn SetCapture(hwnd: isize) -> isize;
    fn ReleaseCapture() -> i32;
    fn LoadCursorW(instance: isize, name: *const u16) -> isize;
    fn SetCursor(cursor: isize) -> isize;
    fn PostQuitMessage(code: i32);
    fn PostMessageW(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> i32;
    fn GetMessageW(msg: *mut Msg, hwnd: isize, min: u32, max: u32) -> i32;
    fn TranslateMessage(msg: *const Msg) -> i32;
    fn DispatchMessageW(msg: *const Msg) -> isize;
    fn DefWindowProcW(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> isize;
    fn RegisterClassExW(class: *const WndClassExW) -> u16;
    fn CreateWindowExW(
        ex_style: u32,
        class_name: *const u16,
        window_name: *const u16,
        style: u32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        parent: isize,
        menu: isize,
        instance: isize,
        param: *mut c_void,
    ) -> isize;
    fn DestroyWindow(hwnd: isize) -> i32;
    fn SetWindowPos(
        hwnd: isize,
        insert_after: isize,
        x: i32,
        y: i32,
        cx: i32,
        cy: i32,
        flags: u32,
    ) -> i32;
    fn GetWindowLongPtrW(hwnd: isize, index: i32) -> isize;
    fn SetWindowLongPtrW(hwnd: isize, index: i32, value: isize) -> isize;
}

#[link(name = "gdi32")]
extern "system" {
    fn CreateCompatibleDC(hdc: isize) -> isize;
    fn DeleteDC(hdc: isize) -> i32;
    fn CreateDIBSection(
        hdc: isize,
        pbmi: *const BitmapInfo,
        usage: u32,
        bits: *mut *mut c_void,
        section: isize,
        offset: u32,
    ) -> isize;
    fn SelectObject(hdc: isize, obj: isize) -> isize;
    fn DeleteObject(obj: isize) -> i32;
    fn CreateFontW(
        height: i32,
        width: i32,
        escapement: i32,
        orientation: i32,
        weight: i32,
        italic: u32,
        underline: u32,
        strike_out: u32,
        char_set: u32,
        out_precision: u32,
        clip_precision: u32,
        quality: u32,
        pitch_and_family: u32,
        face: *const u16,
    ) -> isize;
    fn SetTextColor(hdc: isize, color: u32) -> u32;
    fn SetBkMode(hdc: isize, mode: i32) -> i32;
    fn SetTextCharacterExtra(hdc: isize, extra: i32) -> i32;
    fn GetDeviceCaps(hdc: isize, index: i32) -> i32;
}

#[link(name = "kernel32")]
extern "system" {
    fn GetLocalTime(st: *mut SystemTime);
    fn GetModuleHandleW(name: *const u16) -> isize;
    fn GetLastError() -> u32;
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

struct ClockState {
    hwnd: Hwnd,
    ui: ClockUiConfig,
    scale: f64,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    user_hidden: bool,
    fg_mode: &'static str,
    dragging: bool,
    drag_dx: i32,
    drag_dy: i32,
    tray_menu: Arc<Mutex<Vec<MenuEntry>>>,
    mem_dc: Hdc,
    dib: isize,
    old_bmp: isize,
    bits: *mut u8,
    font: isize,
    last_hour: u16,
    last_minute: u16,
    push: bool,
}

thread_local! {
    static STATE: RefCell<Option<Box<ClockState>>> = RefCell::new(None);
}

fn with_state<R>(f: impl FnOnce(&mut ClockState) -> R) -> Option<R> {
    STATE.with(|cell| cell.borrow_mut().as_mut().map(|st| f(st)))
}

// ---------------------------------------------------------------------------
// Persistence
// ---------------------------------------------------------------------------

fn load_saved_bounds() -> Option<Bounds> {
    let text = fs::read_to_string(user_dir().join("clock.json")).ok()?;
    let v: serde_json::Value = serde_json::from_str(&text).ok()?;
    let x = v.get("x")?.as_f64()?;
    let y = v.get("y")?.as_f64()?;
    let width = v.get("width")?.as_f64()?;
    let height = v.get("height")?.as_f64()?;
    if !(x.is_finite() && y.is_finite() && width.is_finite() && height.is_finite()) {
        return None;
    }
    Some(Bounds {
        x,
        y,
        width,
        height,
    })
}

fn save_bounds(st: &ClockState) {
    let s = if st.scale > 0.01 { st.scale } else { 1.0 };
    let x = (st.x as f64 / s).round() as i32;
    let y = (st.y as f64 / s).round() as i32;
    let w = (st.w as f64 / s).round() as i32;
    let h = (st.h as f64 / s).round() as i32;
    let dir = user_dir();
    let _ = fs::create_dir_all(&dir);
    let text = format!(
        "{{\"x\":{},\"y\":{},\"width\":{},\"height\":{}}}",
        x, y, w, h
    );
    let _ = fs::write(dir.join("clock.json"), text);
}

fn save_ui(st: &ClockState) {
    state::save_json("clock-ui.json", &st.ui);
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

// ---------------------------------------------------------------------------
// Menu
// ---------------------------------------------------------------------------

fn build_clock_menu(ui: &ClockUiConfig) -> Vec<MenuEntry> {
    vec![
        action(CMD_CLOCK_TOGGLE, "Показать/скрыть часы", false),
        MenuEntry::Sep,
        MenuEntry::Sub {
            label: "Прозрачность фона".into(),
            items: OPACITIES
                .iter()
                .enumerate()
                .map(|(i, &v)| {
                    action(
                        CMD_CLOCK_OPACITY_BASE + i as u32,
                        &opacity_label(v),
                        ui.opacity == v,
                    )
                })
                .collect(),
        },
        action(
            CMD_CLOCK_DISPLAY_DESKTOP,
            "Только рабочий стол",
            ui.display == "desktop",
        ),
        action(CMD_CLOCK_LOCK, "Зафиксировать положение", ui.locked),
        MenuEntry::Sep,
        action(CMD_CLOCK_RESTART, "Перезапустить часы", false),
        action(CMD_CLOCK_CLOSE, "Закрыть часы", false),
    ]
}

fn refresh_tray_menu(st: &ClockState) {
    if let Ok(mut g) = st.tray_menu.lock() {
        *g = build_clock_menu(&st.ui);
    }
}

// ---------------------------------------------------------------------------
// Rendering (layered window, premultiplied BGRA)
// ---------------------------------------------------------------------------

fn box_blur(buf: &mut [f32], w: usize, h: usize, r: usize) {
    if r == 0 || w == 0 || h == 0 {
        return;
    }
    let div = (2 * r + 1) as f32;
    let mut tmp = vec![0f32; w * h];
    for y in 0..h {
        for x in 0..w {
            let mut s = 0.0f32;
            for dx in -(r as isize)..=(r as isize) {
                let xx = (x as isize + dx).clamp(0, w as isize - 1) as usize;
                s += buf[y * w + xx];
            }
            tmp[y * w + x] = s / div;
        }
    }
    for y in 0..h {
        for x in 0..w {
            let mut s = 0.0f32;
            for dy in -(r as isize)..=(r as isize) {
                let yy = (y as isize + dy).clamp(0, h as isize - 1) as usize;
                s += tmp[yy * w + x];
            }
            buf[y * w + x] = s / div;
        }
    }
}

unsafe fn render(st: &mut ClockState) {
    if st.w <= 0 || st.h <= 0 || st.bits.is_null() || st.mem_dc == 0 {
        return;
    }
    let w = st.w as usize;
    let h = st.h as usize;
    let n = w * h;
    let bits = std::slice::from_raw_parts_mut(st.bits, n * 4);
    bits.fill(0);

    let mut lt = SystemTime::default();
    GetLocalTime(&mut lt);
    st.last_hour = lt.hour;
    st.last_minute = lt.minute;
    let text = format!("{:02}:{:02}", lt.hour, lt.minute);
    let wtext: Vec<u16> = text.encode_utf16().collect();

    // 1) Text coverage mask drawn with GDI into the DIB (white on black).
    //    Center the glyphs using measured size instead of DrawText layout
    //    quirks: CSS centers the line box both ways.
    let hdc = st.mem_dc;
    let prev_font = SelectObject(hdc, st.font);
    SetBkMode(hdc, TRANSPARENT);
    SetTextColor(hdc, 0x00FF_FFFF);
    // DrawText with DT_CENTER|DT_VCENTER uses the font's line metrics; fine
    // enough for a centered "HH:MM". Rect is the whole window.
    let extra = (1.0 * st.scale).round() as i32; // letter-spacing: 1px
    SetTextCharacterExtra(hdc, extra);
    let mut rc = Rect {
        left: 0,
        top: 0,
        right: st.w,
        bottom: st.h,
    };
    DrawTextW(
        hdc,
        wtext.as_ptr(),
        wtext.len() as i32,
        &mut rc,
        0x1 | 0x4 | 0x20, // DT_CENTER | DT_VCENTER | DT_SINGLELINE
    );
    SetTextCharacterExtra(hdc, 0);
    SelectObject(hdc, prev_font);

    let mut mask: Vec<f32> = vec![0.0; n];
    let mut any = false;
    for i in 0..n {
        let c = bits[i * 4 + 2];
        if c != 0 {
            any = true;
        }
        mask[i] = c as f32 / 255.0;
    }
    let _ = any;

    // 2) Soft drop shadow: CSS `0 1px 3px rgba(0,0,0,0.65)`.
    let shift = (1.0 * st.scale).round().max(1.0) as usize;
    let blur_r = (1.6 * st.scale).round().max(1.0) as usize;
    let mut shadow = vec![0.0f32; n];
    for y in 0..h {
        let dy = y + shift;
        if dy >= h {
            continue;
        }
        for x in 0..w {
            shadow[dy * w + x] = mask[y * w + x];
        }
    }
    box_blur(&mut shadow, w, h, blur_r);
    box_blur(&mut shadow, w, h, blur_r);

    // 3) Compose plate (rounded rect, rgba(14,14,18,opacity)) + shadow + text.
    let radius = 14.0 * st.scale as f32;
    let wf = w as f32;
    let hf = h as f32;
    let cx = wf / 2.0;
    let cy = hf / 2.0;
    let o = st.ui.opacity;
    // 1/255 instead of a hard zero: Windows does not deliver clicks through
    // fully transparent pixels (same trick as the Electron renderer).
    let a_bg: f32 = if o == 0 {
        1.0 / 255.0
    } else {
        (o as f32 / 100.0).clamp(0.0, 1.0)
    };
    let bg_r = 14.0 / 255.0;
    let bg_g = 14.0 / 255.0;
    let bg_b = 18.0 / 255.0;
    let fg_r = 242.0 / 255.0;
    let fg_g = 242.0 / 255.0;
    let fg_b = 245.0 / 255.0;

    for y in 0..h {
        let py = y as f32 + 0.5;
        for x in 0..w {
            let px = x as f32 + 0.5;
            let qx = (px - cx).abs() - (wf / 2.0 - radius);
            let qy = (py - cy).abs() - (hf / 2.0 - radius);
            let outside = (qx.max(0.0) * qx.max(0.0) + qy.max(0.0) * qy.max(0.0)).sqrt();
            let sd = outside + qx.max(qy).min(0.0) - radius;
            let edge = (0.5 - sd).clamp(0.0, 1.0);

            let idx = y * w + x;
            let mut a = a_bg * edge;
            let mut r = bg_r * a;
            let mut g = bg_g * a;
            let mut b = bg_b * a;

            let s = shadow[idx].clamp(0.0, 1.0) * 0.65;
            if s > 0.0 {
                let k = 1.0 - s;
                r *= k;
                g *= k;
                b *= k;
                a = s + a * k;
            }
            let t = mask[idx];
            if t > 0.0 {
                let k = 1.0 - t;
                r = fg_r * t + r * k;
                g = fg_g * t + g * k;
                b = fg_b * t + b * k;
                a = t + a * k;
            }
            let i = idx * 4;
            bits[i] = (b * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
            bits[i + 1] = (g * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
            bits[i + 2] = (r * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
            bits[i + 3] = (a * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
        }
    }

    let size = Size {
        cx: st.w,
        cy: st.h,
    };
    let src = Point { x: 0, y: 0 };
    let blend = BlendFunction {
        blend_op: AC_SRC_OVER,
        blend_flags: 0,
        source_constant_alpha: 255,
        alpha_format: AC_SRC_ALPHA,
    };
    let res = UpdateLayeredWindow(
        st.hwnd,
        0,
        ptr::null(),
        &size,
        st.mem_dc,
        &src,
        0,
        &blend,
        ULW_ALPHA,
    );
    if res == 0 && !st.push {
        st.push = true;
        let err = GetLastError();
        let mid = (h / 2 * w + w / 2) * 4;
        log_line(
            "clock.log",
            &format!(
                "[clock] UpdateLayeredWindow failed err={} size={}x{} center_bgra={},{},{},{}",
                err, w, h, bits[mid], bits[mid + 1], bits[mid + 2], bits[mid + 3]
            ),
        );
    }
}

// ---------------------------------------------------------------------------
// Window behavior
// ---------------------------------------------------------------------------

fn apply_click_through(st: &ClockState) {
    let transparent = st.fg_mode != "desktop" && !st.dragging;
    unsafe {
        let ex = GetWindowLongPtrW(st.hwnd, GWL_EXSTYLE);
        let new_ex = if transparent {
            ex | WS_EX_TRANSPARENT
        } else {
            ex & !WS_EX_TRANSPARENT
        };
        if new_ex != ex {
            SetWindowLongPtrW(st.hwnd, GWL_EXSTYLE, new_ex);
            // SetWindowLongPtr(GWL_EXSTYLE) can drop the topmost state;
            // re-apply the desired z-order right after changing the style.
            let desktop = st.ui.display == "desktop" && !st.user_hidden;
            win::set_topmost(st.hwnd, !desktop);
            SetWindowPos(
                st.hwnd,
                0,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
        }
    }
}

fn apply_display_mode(st: &mut ClockState) {
    let desktop = st.ui.display == "desktop" && !st.user_hidden;
    if st.user_hidden {
        if win::is_window_visible(st.hwnd) {
            win::show_window(st.hwnd, false);
        }
        return;
    }
    if !win::is_window_visible(st.hwnd) {
        win::show_window(st.hwnd, true);
        unsafe { render(st) };
    }
    // Show the window before setting topmost: SetWindowPos(HWND_TOPMOST) on a
    // hidden window may not stick on Windows 11 and a freshly started clock
    // was left behind normal windows until the display mode was toggled.
    win::set_topmost(st.hwnd, !desktop);
}

fn raise_clock(st: &mut ClockState) {
    let desktop = st.ui.display == "desktop" && !st.user_hidden;
    win::raise_window(st.hwnd, desktop);
}

fn toggle_clock(st: &mut ClockState) {
    if win::is_window_visible(st.hwnd) {
        st.user_hidden = true;
        win::show_window(st.hwnd, false);
    } else {
        st.user_hidden = false;
        win::show_window(st.hwnd, true);
        apply_display_mode(st);
        raise_clock(st);
        unsafe { render(st) };
    }
}

fn show_clock(st: &mut ClockState) {
    st.user_hidden = false;
    if !win::is_window_visible(st.hwnd) {
        win::show_window(st.hwnd, true);
        unsafe { render(st) };
    }
    apply_display_mode(st);
    raise_clock(st);
}

unsafe fn arm_minute_timer(hwnd: Hwnd) {
    let mut lt = SystemTime::default();
    GetLocalTime(&mut lt);
    let elapsed = lt.second as u32 * 1000 + lt.ms as u32;
    let wait = 60_000u32.saturating_sub(elapsed) + 30;
    SetTimer(hwnd, TIMER_TICK, wait.clamp(100, 60_000), ptr::null());
}

fn restart_self_clock() {
    let exe = std::env::current_exe()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default();
    if !exe.is_empty() {
        win::spawn_detached(&exe, &["--replace"]);
    }
}

fn handle_cmd(id: u32) {
    match id {
        EV_SHOW => {
            let _ = with_state(|st| show_clock(st));
        }
        CMD_CLOCK_TOGGLE => {
            let _ = with_state(|st| toggle_clock(st));
        }
        CMD_CLOCK_DISPLAY_DESKTOP => {
            let _ = with_state(|st| {
                st.ui.display = if st.ui.display == "desktop" {
                    "top".into()
                } else {
                    "desktop".into()
                };
                st.user_hidden = false;
                save_ui(st);
                refresh_tray_menu(st);
                apply_display_mode(st);
            });
        }
        CMD_CLOCK_LOCK => {
            let _ = with_state(|st| {
                st.ui.locked = !st.ui.locked;
                save_ui(st);
                refresh_tray_menu(st);
            });
        }
        CMD_CLOCK_RESTART => {
            let _ = with_state(|st| save_bounds(st));
            restart_self_clock();
            let hwnd = with_state(|st| st.hwnd);
            if let Some(h) = hwnd {
                unsafe {
                    DestroyWindow(h);
                }
            }
        }
        CMD_CLOCK_CLOSE => {
            let hwnd = with_state(|st| st.hwnd);
            if let Some(h) = hwnd {
                unsafe {
                    DestroyWindow(h);
                }
            }
        }
        other
            if other >= CMD_CLOCK_OPACITY_BASE
                && (other - CMD_CLOCK_OPACITY_BASE) < OPACITIES.len() as u32 =>
        {
            let v = OPACITIES[(other - CMD_CLOCK_OPACITY_BASE) as usize];
            let _ = with_state(|st| {
                st.ui.opacity = v;
                save_ui(st);
                refresh_tray_menu(st);
                unsafe { render(st) };
            });
        }
        _ => {}
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: Hwnd,
    msg: u32,
    wparam: usize,
    lparam: isize,
) -> isize {
    match msg {
        WM_MOUSEACTIVATE => MA_NOACTIVATE,
        WM_SETCURSOR => {
            let locked = with_state(|st| st.ui.locked).unwrap_or(true);
            let cur = if locked {
                LoadCursorW(0, IDC_ARROW as *const u16)
            } else {
                LoadCursorW(0, IDC_SIZEALL as *const u16)
            };
            SetCursor(cur);
            1
        }
        WM_LBUTTONDOWN => {
            // start drag only when unlocked; grab raises the clock (same as
            // the Electron renderer calling ymc.raise on mousedown)
            let start = with_state(|st| {
                if st.ui.locked {
                    return None;
                }
                let pt = win::cursor_pos();
                if let Some(rc) = win::window_rect(st.hwnd) {
                    st.drag_dx = pt.x - rc.left;
                    st.drag_dy = pt.y - rc.top;
                }
                st.dragging = true;
                let desktop = st.ui.display == "desktop" && !st.user_hidden;
                Some((st.hwnd, desktop))
            })
            .flatten();
            if let Some((h, desktop)) = start {
                SetCapture(h);
                win::raise_window(h, desktop);
            }
            0
        }
        WM_MOUSEMOVE => {
            let moved = with_state(|st| {
                if !st.dragging {
                    return None;
                }
                let pt = win::cursor_pos();
                let nx = pt.x - st.drag_dx;
                let ny = pt.y - st.drag_dy;
                if nx == st.x && ny == st.y {
                    return None;
                }
                st.x = nx;
                st.y = ny;
                Some((st.hwnd, nx, ny))
            })
            .flatten();
            if let Some((h, nx, ny)) = moved {
                SetWindowPos(
                    h,
                    0,
                    nx,
                    ny,
                    0,
                    0,
                    SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            0
        }
        WM_LBUTTONUP => {
            let was = with_state(|st| {
                let d = st.dragging;
                st.dragging = false;
                d
            })
            .unwrap_or(false);
            if was {
                // ReleaseCapture synchronously sends WM_CAPTURECHANGED to this
                // window: call it outside the state borrow.
                ReleaseCapture();
                with_state(|st| {
                    apply_click_through(st);
                    save_bounds(st);
                });
            }
            0
        }
        WM_CAPTURECHANGED => {
            with_state(|st| {
                if st.dragging {
                    st.dragging = false;
                    apply_click_through(st);
                    save_bounds(st);
                }
            });
            0
        }
        WM_RBUTTONUP => {
            let info = with_state(|st| (st.hwnd, build_clock_menu(&st.ui)));
            if let Some((h, items)) = info {
                let pt = win::cursor_pos();
                if let Some(cmd) = win::show_menu(h, pt.x, pt.y, &items) {
                    handle_cmd(cmd);
                }
            }
            0
        }
        WM_TIMER => {
            if wparam == TIMER_TICK {
                with_state(|st| {
                    render(st);
                    arm_minute_timer(st.hwnd);
                });
            }
            0
        }
        WM_TIMECHANGE => {
            with_state(|st| unsafe { render(st) });
            0
        }
        WM_APP_FG => {
            with_state(|st| {
                st.fg_mode = if wparam == 1 { "desktop" } else { "window" };
                apply_click_through(st);
            });
            0
        }
        WM_APP_CMD => {
            handle_cmd(wparam as u32);
            0
        }
        WM_CLOSE => {
            DestroyWindow(hwnd);
            0
        }
        WM_DESTROY => {
            with_state(|st| save_bounds(st));
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

unsafe fn create_backbuffer(w: i32, h: i32) -> (Hdc, isize, isize, *mut u8) {
    let dc = CreateCompatibleDC(0);
    let bmi = BitmapInfo {
        header: BitmapInfoHeader {
            size: std::mem::size_of::<BitmapInfoHeader>() as u32,
            width: w,
            height: -h, // top-down
            planes: 1,
            bit_count: 32,
            compression: BI_RGB,
            size_image: 0,
            x_pels: 0,
            y_pels: 0,
            clr_used: 0,
            clr_important: 0,
        },
        colors: [0],
    };
    let mut bits: *mut c_void = ptr::null_mut();
    let dib = CreateDIBSection(dc, &bmi, DIB_RGB_COLORS, &mut bits, 0, 0);
    let old_bmp = if dib != 0 {
        SelectObject(dc, dib)
    } else {
        0
    };
    (dc, dib, old_bmp, bits as *mut u8)
}

fn main() {
    unsafe {
        SetProcessDPIAware();
    }
    // classic popup menus follow the dark system visual style
    win::enable_dark_menus();
    let is_replace = std::env::args().any(|a| a == "--replace");
    let (cmd_tx, cmd_rx) = mpsc::channel::<u32>();
    let mut inst_guard: Option<SingleInstance> = None;
    let mut tries = 0;
    loop {
        let tx_cb = cmd_tx.clone();
        let res = acquire_single_instance("clock", move || {
            let _ = tx_cb.send(EV_SHOW);
        });
        match res {
            InstanceResult::First(g) => {
                inst_guard = Some(g);
                break;
            }
            InstanceResult::AlreadyRunning => {
                if is_replace && tries < 40 {
                    tries += 1;
                    thread::sleep(Duration::from_millis(50));
                    continue;
                }
                if notify_first_instance("clock") {
                    log_line(
                        "clock.log",
                        "[single] часы уже запущены — попросил показать окно, выходим",
                    );
                    return;
                }
                log_line(
                    "clock.log",
                    "[single] лок не взят, но живого экземпляра не нашли — работаем без единственности",
                );
                break;
            }
        }
    }
    let _inst_guard = inst_guard;

    let ui: ClockUiConfig = state::load_json("clock-ui.json");
    let scale = unsafe {
        let dc = GetDC(0);
        let dpi = GetDeviceCaps(dc, LOGPIXELSX);
        ReleaseDC(0, dc);
        if dpi > 0 {
            dpi as f64 / 96.0
        } else {
            1.0
        }
    };

    let min_w = (120.0 * scale).round().max(1.0) as i32;
    let min_h = (56.0 * scale).round().max(1.0) as i32;
    let bounds = load_saved_bounds()
        .map(|b| Bounds {
            x: b.x * scale,
            y: b.y * scale,
            width: b.width * scale,
            height: b.height * scale,
        })
        .and_then(|b| win::fit_bounds(&b))
        .unwrap_or_else(|| {
            let (ax, ay, aw, ah) = win::primary_work_area();
            let w = (180.0 * scale).round() as i32;
            let h = (70.0 * scale).round() as i32;
            Bounds::new(
                (ax + (aw - w) / 2) as f64,
                (ay + (ah - h) / 2) as f64,
                w as f64,
                h as f64,
            )
        });
    let x = bounds.x_i();
    let y = bounds.y_i();
    let w = bounds.w_i().max(min_w);
    let h = bounds.h_i().max(min_h);

    let icon_path = resource_path("clock.ico");

    unsafe {
        let hinst = GetModuleHandleW(ptr::null());
        let cls_w = wide("YMClockWindow");
        let title_w = wide("Часы");
        let wc = WndClassExW {
            cb_size: std::mem::size_of::<WndClassExW>() as u32,
            style: 0,
            lpfn_wnd_proc: wnd_proc as *const () as isize,
            cb_cls_extra: 0,
            cb_wnd_extra: 0,
            h_instance: hinst,
            h_icon: 0,
            h_cursor: 0,
            hbr_background: 0,
            lpsz_menu_name: ptr::null(),
            lpsz_class_name: cls_w.as_ptr(),
            h_icon_sm: 0,
        };
        RegisterClassExW(&wc);
        let ex_style = (WS_EX_LAYERED
            | (win::WS_EX_NOACTIVATE as u32)
            | (win::WS_EX_TOOLWINDOW as u32)) as u32;
        let hwnd = CreateWindowExW(
            ex_style,
            cls_w.as_ptr(),
            title_w.as_ptr(),
            WS_POPUP,
            x,
            y,
            w,
            h,
            0,
            0,
            hinst,
            ptr::null_mut(),
        );
        if hwnd == 0 {
            log_line("clock.log", "[clock] CreateWindowExW failed");
            return;
        }

        let (mem_dc, dib, old_bmp, bits) = create_backbuffer(w, h);
        let face = wide("Segoe UI");
        let font_px = (44.0 * scale).round().max(8.0) as i32;
        let font = CreateFontW(
            -font_px,
            0,
            0,
            0,
            600, // semibold, like CSS font-weight: 600
            0,
            0,
            0,
            1, // DEFAULT_CHARSET
            0,
            0,
            4, // ANTIALIASED_QUALITY (grayscale AA)
            0,
            face.as_ptr(),
        );
        if mem_dc == 0 || dib == 0 || font == 0 {
            log_line("clock.log", "[clock] GDI resource creation failed");
            return;
        }

        let tray_menu = Arc::new(Mutex::new(build_clock_menu(&ui)));
        STATE.with(|cell| {
            *cell.borrow_mut() = Some(Box::new(ClockState {
                hwnd,
                ui,
                scale,
                x,
                y,
                w,
                h,
                user_hidden: false,
                fg_mode: "window",
                dragging: false,
                drag_dx: 0,
                drag_dy: 0,
                tray_menu: tray_menu.clone(),
                mem_dc,
                dib,
                old_bmp,
                bits,
                font,
                last_hour: 0,
                last_minute: 0,
                push: false,
            }));
        });

        let _ = with_state(|st| {
            render(st);
            apply_display_mode(st);
            arm_minute_timer(st.hwnd);
        });

        // tray + channel bridges (tray runs its own thread and message loop)
        let hwnd_val = hwnd;
        thread::spawn(move || {
            while let Ok(cmd) = cmd_rx.recv() {
                PostMessageW(hwnd_val, WM_APP_CMD, cmd as usize, 0);
            }
        });
        let (fg_tx, fg_rx) = mpsc::channel::<&'static str>();
        win::spawn_foreground_watcher(win::own_pid(), fg_tx);
        thread::spawn(move || {
            while let Ok(mode) = fg_rx.recv() {
                let wparam = if mode == "desktop" { 1usize } else { 2usize };
                PostMessageW(hwnd_val, WM_APP_FG, wparam, 0);
            }
        });
        win::spawn_tray(
            icon_path,
            "Часы · виджет".into(),
            CMD_CLOCK_TOGGLE,
            tray_menu,
            cmd_tx,
        );

        let mut msg: Msg = std::mem::zeroed();
        while GetMessageW(&mut msg, 0, 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}
