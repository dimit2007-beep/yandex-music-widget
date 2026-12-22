//! Raw Win32 helpers: tray icon, native popup menus, window styles,
//! DPAPI token encryption, media keys, foreground watcher, single instance.

use crate::state::Bounds;
use std::ffi::c_void;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

pub type Hwnd = isize;
pub type Hmenu = isize;
pub type Hicon = isize;
pub type Handle = isize;

pub const GWL_EXSTYLE: i32 = -20;
pub const GWLP_USERDATA: i32 = -21;
pub const WS_EX_TRANSPARENT: isize = 0x20;
pub const WS_EX_TOOLWINDOW: isize = 0x80;
pub const WS_EX_NOACTIVATE: isize = 0x0800_0000;

pub const SWP_NOSIZE: u32 = 0x0001;
pub const SWP_NOMOVE: u32 = 0x0002;
pub const SWP_NOZORDER: u32 = 0x0004;
pub const SWP_NOACTIVATE: u32 = 0x0010;
pub const SWP_FRAMECHANGED: u32 = 0x0020;
pub const SWP_SHOWWINDOW: u32 = 0x0040;

pub const HWND_TOPMOST: isize = -1;
pub const HWND_NOTOPMOST: isize = -2;

pub const SW_HIDE: i32 = 0;
pub const SW_SHOWNOACTIVATE: i32 = 4;

// Menu commands
pub const CMD_TOGGLE: u32 = 1001;
pub const CMD_BUTTONS: u32 = 1002;
pub const CMD_LYRICS: u32 = 1003;
pub const CMD_OPACITY_BASE: u32 = 1100;
pub const CMD_DISPLAY_DESKTOP: u32 = 1010;
pub const CMD_LOCK: u32 = 1011;
pub const CMD_RESTART: u32 = 1012;
pub const CMD_LOGIN: u32 = 1013;
pub const CMD_LOGOUT: u32 = 1014;
pub const CMD_QUIT: u32 = 1015;
pub const CMD_RESTART_YM: u32 = 1016;
pub const CMD_BUTTONS_ON: u32 = 1020;
pub const CMD_BUTTONS_OFF: u32 = 1021;

pub const CMD_CLOCK_TOGGLE: u32 = 2001;
pub const CMD_CLOCK_OPACITY_BASE: u32 = 2100;
pub const CMD_CLOCK_DISPLAY_DESKTOP: u32 = 2003;
pub const CMD_CLOCK_LOCK: u32 = 2004;
pub const CMD_CLOCK_RESTART: u32 = 2005;
pub const CMD_CLOCK_CLOSE: u32 = 2006;

pub const CMD_LYRICS_LOCK: u32 = 3001;
pub const CMD_LYRICS_OPACITY_BASE: u32 = 3100;
pub const CMD_LYRICS_NOTEXT_SEARCH: u32 = 3003;
pub const CMD_LYRICS_NOTEXT_HIDE: u32 = 3004;
pub const CMD_LYRICS_CLOSE: u32 = 3005;
pub const CMD_LYRICS_RETRY: u32 = 3006;

pub const WS_POPUP: u32 = 0x8000_0000;
pub const IDC_ARROW: usize = 32512;
pub const IDC_SIZEALL: usize = 32646;
pub const IDC_SIZEWE: usize = 32644;
pub const IDC_SIZENS: usize = 32645;
pub const IDC_SIZENWSE: usize = 32642;
pub const IDC_SIZENESW: usize = 32643;
pub const IDC_HAND: usize = 32649;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Point {
    pub x: i32,
    pub y: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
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

#[repr(C)]
struct NotifyIconDataW {
    cb_size: u32,
    hwnd: isize,
    uid: u32,
    uflags: u32,
    ucallback_message: u32,
    hicon: isize,
    sz_tip: [u16; 128],
    dw_state: u32,
    dw_state_mask: u32,
    sz_info: [u16; 256],
    u_version: u32,
    sz_info_title: [u16; 64],
    dw_info_flags: u32,
    guid_item: [u8; 16],
    h_balloon_icon: isize,
}

#[repr(C)]
struct MonitorInfoExW {
    cb_size: u32,
    rc_monitor: Rect,
    rc_work: Rect,
    dw_flags: u32,
    sz_device: [u16; 32],
}

#[repr(C)]
struct DataBlob {
    cb_data: u32,
    pb_data: *mut u8,
}

#[link(name = "user32")]
extern "system" {
    fn GetForegroundWindow() -> isize;
    fn GetClassNameW(hwnd: isize, class_name: *mut u16, max_count: i32) -> i32;
    fn GetWindowThreadProcessId(hwnd: isize, process_id: *mut u32) -> u32;
    fn keybd_event(bvk: u8, bscan: u8, dwflags: u32, dwextrainfo: usize);
    fn FindWindowW(class_name: *const u16, window_name: *const u16) -> isize;
    fn GetWindowLongPtrW(hwnd: isize, index: i32) -> isize;
    fn SetWindowLongPtrW(hwnd: isize, index: i32, value: isize) -> isize;
    fn SetWindowPos(
        hwnd: isize,
        insert_after: isize,
        x: i32,
        y: i32,
        cx: i32,
        cy: i32,
        flags: u32,
    ) -> i32;
    fn ShowWindow(hwnd: isize, cmd: i32) -> i32;
    fn IsWindowVisible(hwnd: isize) -> i32;
    fn GetCursorPos(pt: *mut Point) -> i32;
    fn GetWindowRect(hwnd: isize, rect: *mut Rect) -> i32;
    fn CreatePopupMenu() -> isize;
    fn AppendMenuW(menu: isize, flags: u32, id: usize, item: *const u16) -> i32;
    fn DestroyMenu(menu: isize) -> i32;
    fn TrackPopupMenuEx(
        menu: isize,
        flags: u32,
        x: i32,
        y: i32,
        hwnd: isize,
        params: *const c_void,
    ) -> i32;
    fn SetForegroundWindow(hwnd: isize) -> i32;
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
    fn DefWindowProcW(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> isize;
    fn DestroyWindow(hwnd: isize) -> i32;
    fn GetMessageW(msg: *mut Msg, hwnd: isize, min: u32, max: u32) -> i32;
    fn TranslateMessage(msg: *const Msg) -> i32;
    fn DispatchMessageW(msg: *const Msg) -> isize;
    fn PostMessageW(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> i32;
    fn LoadImageW(
        instance: isize,
        name: *const u16,
        ty: u32,
        cx: i32,
        cy: i32,
        flags: u32,
    ) -> isize;
    fn DestroyIcon(icon: isize) -> i32;
    fn EnumDisplayMonitors(
        hdc: isize,
        clip: *const Rect,
        callback: extern "system" fn(isize, isize, *mut Rect, isize) -> i32,
        lparam: isize,
    ) -> i32;
    fn GetMonitorInfoW(monitor: isize, info: *mut MonitorInfoExW) -> i32;
    fn GetSystemMetrics(index: i32) -> i32;
    fn SetTimer(hwnd: isize, id: usize, elapse: u32, func: *const c_void) -> usize;
    fn KillTimer(hwnd: isize, id: usize) -> i32;
    fn SetCapture(hwnd: isize) -> isize;
    fn ReleaseCapture() -> i32;
    fn SetCursor(cursor: isize) -> isize;
    fn LoadCursorW(instance: isize, name: *const u16) -> isize;
    fn PostQuitMessage(code: i32);
}

#[link(name = "shell32")]
extern "system" {
    fn Shell_NotifyIconW(message: u32, data: *const NotifyIconDataW) -> i32;
    fn ShellExecuteW(
        hwnd: isize,
        operation: *const u16,
        file: *const u16,
        parameters: *const u16,
        directory: *const u16,
        show_cmd: i32,
    ) -> isize;
}

#[link(name = "crypt32")]
extern "system" {
    fn CryptProtectData(
        data_in: *const DataBlob,
        description: *const u16,
        entropy: *const DataBlob,
        reserved: *mut c_void,
        prompt: *mut c_void,
        flags: u32,
        data_out: *mut DataBlob,
    ) -> i32;
    fn CryptUnprotectData(
        data_in: *const DataBlob,
        description: *mut *mut u16,
        entropy: *const DataBlob,
        reserved: *mut c_void,
        prompt: *mut c_void,
        flags: u32,
        data_out: *mut DataBlob,
    ) -> i32;
}

#[link(name = "kernel32")]
extern "system" {
    fn GetModuleHandleW(name: *const u16) -> isize;
    fn GetCurrentProcessId() -> u32;
    fn LocalFree(mem: isize) -> isize;
    fn CreateMutexW(attrs: *mut c_void, owner: i32, name: *const u16) -> isize;
    fn CreateEventW(attrs: *mut c_void, manual_reset: i32, initial: i32, name: *const u16) -> isize;
    fn OpenEventW(access: u32, inherit: i32, name: *const u16) -> isize;
    fn SetEvent(handle: isize) -> i32;
    fn WaitForSingleObject(handle: isize, ms: u32) -> u32;
    fn CloseHandle(handle: isize) -> i32;
    fn GetLastError() -> u32;
    fn LoadLibraryW(name: *const u16) -> isize;
    fn GetProcAddress(module: isize, name: *const u8) -> isize;
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

// ---------------------------------------------------------------------------
// Media keys / foreground watcher
// ---------------------------------------------------------------------------

pub fn send_media_key(action: &str) {
    let vk: u8 = match action {
        "playPause" => 0xB3,
        "next" => 0xB0,
        "prev" => 0xB1,
        _ => return,
    };
    unsafe {
        keybd_event(vk, 0, 0, 0);
        keybd_event(vk, 0, 2, 0);
    }
}

pub fn own_pid() -> u32 {
    unsafe { GetCurrentProcessId() }
}

/// 'desktop' if the foreground window is the desktop/taskbar/our own process.
pub fn foreground_mode(own_pid: u32) -> &'static str {
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd == 0 {
            return "desktop";
        }
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, &mut pid);
        let mut buf = [0u16; 256];
        let len = GetClassNameW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
        let cls = if len > 0 {
            String::from_utf16_lossy(&buf[..len as usize])
        } else {
            String::new()
        };
        let is_desktop = matches!(
            cls.as_str(),
            "Progman"
                | "WorkerW"
                | "SHELLDLL_DefView"
                | "Shell_TrayWnd"
                | "Shell_SecondaryTrayWnd"
        ) || cls.starts_with("XamlExplorerHostIslandWindow");
        if is_desktop || (own_pid > 0 && pid == own_pid) {
            "desktop"
        } else {
            "window"
        }
    }
}

/// Spawns a thread that polls foreground mode every 200 ms and reports changes.
pub fn spawn_foreground_watcher(own_pid: u32, tx: Sender<&'static str>) {
    thread::spawn(move || {
        let mut last = "";
        loop {
            let mode = foreground_mode(own_pid);
            if mode != last {
                last = mode;
                if tx.send(mode).is_err() {
                    break;
                }
            }
            thread::sleep(Duration::from_millis(200));
        }
    });
}

// ---------------------------------------------------------------------------
// Window helpers
// ---------------------------------------------------------------------------

pub fn find_window(title: &str) -> Hwnd {
    let w = wide(title);
    unsafe { FindWindowW(std::ptr::null(), w.as_ptr()) }
}

pub fn set_click_through(hwnd: Hwnd, enable: bool, interactive: bool) {
    if hwnd == 0 {
        return;
    }
    unsafe {
        let mut ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        if interactive {
            ex &= !WS_EX_TRANSPARENT;
        } else if enable {
            ex |= WS_EX_TRANSPARENT;
        } else {
            ex &= !WS_EX_TRANSPARENT;
        }
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex);
    }
}

/// Toggle WS_EX_TRANSPARENT while preserving the requested z-order band.
/// Changing GWL_EXSTYLE can drop the topmost state on Windows 11.
pub fn set_transparent(hwnd: Hwnd, transparent: bool, topmost: bool) {
    if hwnd == 0 {
        return;
    }
    unsafe {
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let new_ex = if transparent {
            ex | WS_EX_TRANSPARENT
        } else {
            ex & !WS_EX_TRANSPARENT
        };
        if new_ex != ex {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, new_ex);
            set_topmost(hwnd, topmost);
            SetWindowPos(
                hwnd,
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

pub fn post_message(hwnd: Hwnd, msg: u32, wparam: usize, lparam: isize) {
    if hwnd != 0 {
        unsafe {
            PostMessageW(hwnd, msg, wparam, lparam);
        }
    }
}

/// Make the window never activate on click (focusable: false in Electron).
pub fn make_no_activate(hwnd: Hwnd) {
    if hwnd == 0 {
        return;
    }
    unsafe {
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW);
    }
}

pub fn set_topmost(hwnd: Hwnd, topmost: bool) {
    if hwnd == 0 {
        return;
    }
    unsafe {
        // On Windows 11 SetWindowPos(HWND_TOPMOST) is silently ignored for a
        // window that has never been explicitly moved out of the non-topmost
        // band (a freshly created hidden popup, for example). A NOTOPMOST pass
        // first makes the TOPMOST transition stick.
        if topmost {
            SetWindowPos(
                hwnd,
                HWND_NOTOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
        SetWindowPos(
            hwnd,
            if topmost { HWND_TOPMOST } else { HWND_NOTOPMOST },
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
    }
}

/// Topmost -> not topmost trick: raises the window within its band.
pub fn raise_window(hwnd: Hwnd, desktop_mode: bool) {
    if hwnd == 0 {
        return;
    }
    set_topmost(hwnd, true);
    if desktop_mode {
        set_topmost(hwnd, false);
    }
}

pub fn show_window(hwnd: Hwnd, show: bool) {
    if hwnd == 0 {
        return;
    }
    unsafe {
        ShowWindow(hwnd, if show { SW_SHOWNOACTIVATE } else { SW_HIDE });
    }
}

pub fn is_window_visible(hwnd: Hwnd) -> bool {
    hwnd != 0 && unsafe { IsWindowVisible(hwnd) != 0 }
}

pub fn move_window(hwnd: Hwnd, x: i32, y: i32) {
    if hwnd == 0 {
        return;
    }
    unsafe {
        SetWindowPos(hwnd, 0, x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

pub fn set_window_rect(hwnd: Hwnd, x: i32, y: i32, w: i32, h: i32) {
    if hwnd == 0 {
        return;
    }
    unsafe {
        SetWindowPos(hwnd, 0, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

pub fn cursor_pos() -> Point {
    let mut pt = Point::default();
    unsafe {
        GetCursorPos(&mut pt);
    }
    pt
}

pub fn window_rect(hwnd: Hwnd) -> Option<Rect> {
    if hwnd == 0 {
        return None;
    }
    let mut r = Rect::default();
    if unsafe { GetWindowRect(hwnd, &mut r) } != 0 {
        Some(r)
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// Monitor work areas + fitBounds
// ---------------------------------------------------------------------------

extern "system" fn monitor_enum_proc(
    monitor: isize,
    _hdc: isize,
    _rect: *mut Rect,
    lparam: isize,
) -> i32 {
    let areas = unsafe { &mut *(lparam as *mut Vec<(i32, i32, i32, i32)>) };
    let mut info = MonitorInfoExW {
        cb_size: std::mem::size_of::<MonitorInfoExW>() as u32,
        rc_monitor: Rect::default(),
        rc_work: Rect::default(),
        dw_flags: 0,
        sz_device: [0; 32],
    };
    if unsafe { GetMonitorInfoW(monitor, &mut info) } != 0 {
        areas.push((
            info.rc_work.left,
            info.rc_work.top,
            info.rc_work.right - info.rc_work.left,
            info.rc_work.bottom - info.rc_work.top,
        ));
    }
    1
}

pub fn work_areas() -> Vec<(i32, i32, i32, i32)> {
    let mut areas: Vec<(i32, i32, i32, i32)> = Vec::new();
    unsafe {
        EnumDisplayMonitors(
            0,
            std::ptr::null(),
            monitor_enum_proc,
            &mut areas as *mut _ as isize,
        );
    }
    areas
}

pub fn primary_work_area() -> (i32, i32, i32, i32) {
    work_areas()
        .into_iter()
        .next()
        .unwrap_or((0, 0, 1920, 1080))
}

/// Clamp restored bounds onto a visible monitor; None if invalid.
pub fn fit_bounds(b: &Bounds) -> Option<Bounds> {
    if !(b.x.is_finite() && b.y.is_finite() && b.width.is_finite() && b.height.is_finite()) {
        return None;
    }
    if b.width <= 0.0 || b.height <= 0.0 {
        return None;
    }
    let areas = work_areas();
    if areas.is_empty() {
        return Some(*b);
    }
    let cx = b.x + b.width / 2.0;
    let cy = b.y + b.height / 2.0;
    let inside = areas.iter().any(|&(x, y, w, h)| {
        let (x, y, w, h) = (x as f64, y as f64, w as f64, h as f64);
        cx >= x && cx <= x + w && cy >= y && cy <= y + h
    });
    if inside {
        return Some(*b);
    }
    let mut best = areas[0];
    let mut best_dist = f64::MAX;
    for &(x, y, w, h) in &areas {
        let (x, y, w, h) = (x as f64, y as f64, w as f64, h as f64);
        let dx = (x - cx).max(0.0).max(cx - (x + w));
        let dy = (y - cy).max(0.0).max(cy - (y + h));
        let dist = dx * dx + dy * dy;
        if dist < best_dist {
            best_dist = dist;
            best = (x as i32, y as i32, w as i32, h as i32);
        }
    }
    let (ax, ay, aw, ah) = best;
    let x = b.x.max(ax as f64).min((ax + aw) as f64 - b.width);
    let y = b.y.max(ay as f64).min((ay + ah) as f64 - b.height);
    Some(Bounds { x, y, ..*b })
}

/// Default position for a fresh widget: top-right corner of the primary work area.
pub fn default_bounds(width: f64, height: f64, margin: f64) -> Bounds {
    let (ax, ay, aw, _ah) = primary_work_area();
    Bounds::new(
        (ax + aw) as f64 - width - margin,
        (ay + 60) as f64,
        width,
        height,
    )
}

// ---------------------------------------------------------------------------
// Native popup menus
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub enum MenuEntry {
    Action {
        id: u32,
        label: String,
        checked: bool,
        enabled: bool,
    },
    Sep,
    Sub {
        label: String,
        items: Vec<MenuEntry>,
    },
}

pub fn action(id: u32, label: &str, checked: bool) -> MenuEntry {
    MenuEntry::Action {
        id,
        label: label.into(),
        checked,
        enabled: true,
    }
}

fn build_menu(items: &[MenuEntry]) -> Hmenu {
    unsafe {
        let menu = CreatePopupMenu();
        for item in items {
            match item {
                MenuEntry::Sep => {
                    AppendMenuW(menu, 0x800, 0, std::ptr::null());
                }
                MenuEntry::Action {
                    id,
                    label,
                    checked,
                    enabled,
                } => {
                    let mut flags = 0x0u32; // MF_STRING
                    if *checked {
                        flags |= 0x8; // MF_CHECKED
                    }
                    if !*enabled {
                        flags |= 0x3; // MF_GRAYED | MF_DISABLED
                    }
                    let w = wide(label);
                    AppendMenuW(menu, flags, *id as usize, w.as_ptr());
                }
                MenuEntry::Sub { label, items } => {
                    let sub = build_menu(items);
                    let w = wide(label);
                    AppendMenuW(menu, 0x10, sub as usize, w.as_ptr()); // MF_POPUP
                }
            }
        }
        menu
    }
}

/// Opt the process into the dark Win32 popup-menu theme. Classic menus are
/// drawn white by default even when Windows itself uses the dark theme; the
/// undocumented uxtheme entry points (ordinal 135 = SetPreferredAppMode,
/// 136 = FlushMenuThemes) switch them to the dark visual style. Idempotent.
pub fn enable_dark_menus() {
    use std::sync::Once;
    static ONCE: Once = Once::new();
    ONCE.call_once(|| unsafe {
        let name = wide("uxtheme.dll");
        let uxtheme = LoadLibraryW(name.as_ptr());
        if uxtheme == 0 {
            return;
        }
        let set_mode = GetProcAddress(uxtheme, 135 as *const u8);
        if set_mode != 0 {
            let f: extern "system" fn(i32) -> i32 = std::mem::transmute(set_mode);
            f(2); // PreferredAppMode::ForceDark (matches the app's dark UI)
        }
        let flush = GetProcAddress(uxtheme, 136 as *const u8);
        if flush != 0 {
            let f: extern "system" fn() = std::mem::transmute(flush);
            f();
        }
    });
}

/// Show a native popup menu at screen coordinates. Blocks while open.
pub fn show_menu(owner: Hwnd, x: i32, y: i32, items: &[MenuEntry]) -> Option<u32> {
    enable_dark_menus();
    unsafe {
        let menu = build_menu(items);
        if menu == 0 {
            return None;
        }
        SetForegroundWindow(owner);
        let cmd = TrackPopupMenuEx(menu, 0x100 | 0x2, x, y, owner, std::ptr::null()); // TPM_RETURNCMD|TPM_RIGHTBUTTON
        PostMessageW(owner, 0, 0, 0);
        DestroyMenu(menu);
        if cmd > 0 {
            Some(cmd as u32)
        } else {
            None
        }
    }
}

/// Hidden helper window on the current thread that can own popup menus.
pub struct MenuOwner {
    pub hwnd: Hwnd,
}

impl MenuOwner {
    pub fn create() -> Self {
        unsafe {
            let hinst = GetModuleHandleW(std::ptr::null());
            let class = wide("YMMenuOwner");
            let wc = WndClassExW {
                cb_size: std::mem::size_of::<WndClassExW>() as u32,
                style: 0,
                lpfn_wnd_proc: def_wnd_proc as *const () as isize,
                cb_cls_extra: 0,
                cb_wnd_extra: 0,
                h_instance: hinst,
                h_icon: 0,
                h_cursor: 0,
                hbr_background: 0,
                lpsz_menu_name: std::ptr::null(),
                lpsz_class_name: class.as_ptr(),
                h_icon_sm: 0,
            };
            RegisterClassExW(&wc);
            let hwnd = CreateWindowExW(
                0,
                class.as_ptr(),
                class.as_ptr(),
                0,
                0,
                0,
                0,
                0,
                -3, // HWND_MESSAGE
                0,
                hinst,
                std::ptr::null_mut(),
            );
            Self { hwnd }
        }
    }

    pub fn show(&self, x: i32, y: i32, items: &[MenuEntry]) -> Option<u32> {
        show_menu(self.hwnd, x, y, items)
    }
}

unsafe extern "system" fn def_wnd_proc(
    hwnd: isize,
    msg: u32,
    wparam: usize,
    lparam: isize,
) -> isize {
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

// ---------------------------------------------------------------------------
// Tray icon (own thread with message loop)
// ---------------------------------------------------------------------------

struct TrayCtx {
    state: Arc<Mutex<Vec<MenuEntry>>>,
    tx: Sender<u32>,
    toggle_id: u32,
    tooltip: String,
}

const WM_TRAY: u32 = 0x8000 + 1;

unsafe extern "system" fn tray_wnd_proc(
    hwnd: isize,
    msg: u32,
    wparam: usize,
    lparam: isize,
) -> isize {
    match msg {
        0x0001 => {
            // WM_CREATE
            let cs = &*(lparam as *const windows_create_struct::CreateStructW);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lp_create_params as isize);
            0
        }
        0x0002 => {
            // WM_DESTROY
            PostMessageW(hwnd, 0x0012, 0, 0); // WM_QUIT
            0
        }
        WM_TRAY => {
            let ctx_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const TrayCtx;
            if !ctx_ptr.is_null() {
                let ctx = &*ctx_ptr;
                let event = (lparam as usize) & 0xFFFF;
                match event {
                    // WM_RBUTTONUP / WM_CONTEXTMENU
                    0x0205 | 0x007B => {
                        let items = ctx.state.lock().map(|g| g.clone()).unwrap_or_default();
                        let pt = cursor_pos();
                        if let Some(id) = show_menu(hwnd, pt.x, pt.y, &items) {
                            let _ = ctx.tx.send(id);
                        }
                    }
                    // WM_LBUTTONUP
                    0x0202 => {
                        let _ = ctx.tx.send(ctx.toggle_id);
                    }
                    _ => {}
                }
            }
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

// Minimal CREATESTRUCTW layout (only fields we need for lpCreateParams).
mod windows_create_struct {
    #[repr(C)]
    pub struct CreateStructW {
        pub lp_create_params: *mut core::ffi::c_void,
        pub h_instance: isize,
        pub h_menu: isize,
        pub hwnd_parent: isize,
        pub cy: i32,
        pub cx: i32,
        pub y: i32,
        pub x: i32,
        pub style: i32,
        pub lpsz_name: *const u16,
        pub lpsz_class: *const u16,
        pub dw_ex_style: u32,
    }
}

fn fill_wide<const N: usize>(dst: &mut [u16; N], s: &str) {
    let v = wide(s);
    let n = v.len().min(N);
    dst[..n].copy_from_slice(&v[..n]);
    if n < N {
        dst[n] = 0;
    } else {
        dst[N - 1] = 0;
    }
}

/// Starts the tray icon on a dedicated thread. Menu state can be updated via
/// the shared Arc<Mutex<Vec<MenuEntry>>>. Click/command ids arrive on `tx`.
pub fn spawn_tray(
    icon_path: String,
    tooltip: String,
    toggle_id: u32,
    state: Arc<Mutex<Vec<MenuEntry>>>,
    tx: Sender<u32>,
) {
    thread::spawn(move || unsafe {
        let hinst = GetModuleHandleW(std::ptr::null());
        let class = wide("YMTrayWindowClass");
        let wc = WndClassExW {
            cb_size: std::mem::size_of::<WndClassExW>() as u32,
            style: 0,
            lpfn_wnd_proc: tray_wnd_proc as *const () as isize,
            cb_cls_extra: 0,
            cb_wnd_extra: 0,
            h_instance: hinst,
            h_icon: 0,
            h_cursor: 0,
            hbr_background: 0,
            lpsz_menu_name: std::ptr::null(),
            lpsz_class_name: class.as_ptr(),
            h_icon_sm: 0,
        };
        RegisterClassExW(&wc);
        let ctx = Box::new(TrayCtx {
            state,
            tx,
            toggle_id,
            tooltip: tooltip.clone(),
        });
        let ctx_ptr = Box::into_raw(ctx);
        let hwnd = CreateWindowExW(
            0,
            class.as_ptr(),
            class.as_ptr(),
            0,
            0,
            0,
            0,
            0,
            -3,
            0,
            hinst,
            ctx_ptr as *mut c_void,
        );
        if hwnd == 0 {
            return;
        }
        let icon_w = wide(&icon_path);
        // trays use small icons (16 px at 96 DPI, more with scaling)
        let (sx, sy) = (GetSystemMetrics(49), GetSystemMetrics(50)); // SM_CXSMICON, SM_CYSMICON
        let hicon = LoadImageW(
            0,
            icon_w.as_ptr(),
            1, // IMAGE_ICON
            if sx > 0 { sx } else { 16 },
            if sy > 0 { sy } else { 16 },
            0x10, // LR_LOADFROMFILE
        );
        let mut data = NotifyIconDataW {
            cb_size: std::mem::size_of::<NotifyIconDataW>() as u32,
            hwnd,
            uid: 1,
            uflags: 0x1 | 0x2 | 0x4, // NIF_MESSAGE | NIF_ICON | NIF_TIP
            ucallback_message: WM_TRAY,
            hicon,
            sz_tip: [0; 128],
            dw_state: 0,
            dw_state_mask: 0,
            sz_info: [0; 256],
            u_version: 0,
            sz_info_title: [0; 64],
            dw_info_flags: 0,
            guid_item: [0; 16],
            h_balloon_icon: 0,
        };
        fill_wide(&mut data.sz_tip, &tooltip);
        Shell_NotifyIconW(0, &data); // NIM_ADD

        let mut msg = std::mem::zeroed::<Msg>();
        while GetMessageW(&mut msg, 0, 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        Shell_NotifyIconW(2, &data); // NIM_DELETE
        if hicon != 0 {
            DestroyIcon(hicon);
        }
    });
}

// ---------------------------------------------------------------------------
// DPAPI token encryption
// ---------------------------------------------------------------------------

pub fn dpapi_protect(plain: &[u8]) -> Option<Vec<u8>> {
    unsafe {
        let mut input = DataBlob {
            cb_data: plain.len() as u32,
            pb_data: plain.as_ptr() as *mut u8,
        };
        let mut out = DataBlob {
            cb_data: 0,
            pb_data: std::ptr::null_mut(),
        };
        let ok = CryptProtectData(
            &input,
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            0x1, // CRYPTPROTECT_UI_FORBIDDEN
            &mut out,
        );
        input.pb_data = std::ptr::null_mut();
        if ok == 0 || out.pb_data.is_null() {
            return None;
        }
        let data = std::slice::from_raw_parts(out.pb_data, out.cb_data as usize).to_vec();
        LocalFree(out.pb_data as isize);
        Some(data)
    }
}

pub fn dpapi_unprotect(enc: &[u8]) -> Option<Vec<u8>> {
    unsafe {
        let mut input = DataBlob {
            cb_data: enc.len() as u32,
            pb_data: enc.as_ptr() as *mut u8,
        };
        let mut out = DataBlob {
            cb_data: 0,
            pb_data: std::ptr::null_mut(),
        };
        let ok = CryptUnprotectData(
            &input,
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            0x1,
            &mut out,
        );
        input.pb_data = std::ptr::null_mut();
        if ok == 0 || out.pb_data.is_null() {
            return None;
        }
        let data = std::slice::from_raw_parts(out.pb_data, out.cb_data as usize).to_vec();
        LocalFree(out.pb_data as isize);
        Some(data)
    }
}

// ---------------------------------------------------------------------------
// Single instance: named mutex + named event notification
// ---------------------------------------------------------------------------

pub struct SingleInstance {
    _mutex: Handle,
    event: Handle,
}

pub enum InstanceResult {
    First(SingleInstance),
    AlreadyRunning,
}

fn wide_name(prefix: &str, name: &str) -> Vec<u16> {
    wide(&format!("Local\\{}{}", prefix, name))
}

/// Tries to become the single instance. `on_notify` is called from a background
/// thread each time another process asks this instance to show itself.
pub fn acquire_single_instance(
    name: &str,
    on_notify: impl Fn() + Send + 'static,
) -> InstanceResult {
    unsafe {
        let mname = wide_name("YMMusicWidget-", name);
        let mutex = CreateMutexW(std::ptr::null_mut(), 1, mname.as_ptr());
        let already = GetLastError() == 183; // ERROR_ALREADY_EXISTS
        if already {
            if mutex != 0 {
                CloseHandle(mutex);
            }
            return InstanceResult::AlreadyRunning;
        }
        let ename = wide_name("YMMusicWidget-Show-", name);
        let event = CreateEventW(std::ptr::null_mut(), 0, 0, ename.as_ptr());
        if event != 0 {
            thread::spawn(move || loop {
                let r = WaitForSingleObject(event, 0xFFFF_FFFF);
                if r == 0 {
                    on_notify();
                } else {
                    break;
                }
            });
        }
        InstanceResult::First(SingleInstance {
            _mutex: mutex,
            event,
        })
    }
}

pub fn notify_first_instance(name: &str) -> bool {
    unsafe {
        let ename = wide_name("YMMusicWidget-Show-", name);
        let ev = OpenEventW(0x0002, 0, ename.as_ptr());
        if ev == 0 {
            return false;
        }
        let ok = SetEvent(ev) != 0;
        CloseHandle(ev);
        ok
    }
}

// ---------------------------------------------------------------------------
// Misc: open URL in default browser, restart self
// ---------------------------------------------------------------------------

pub fn open_url(url: &str) {
    unsafe {
        let op = wide("open");
        let file = wide(url);
        ShellExecuteW(
            0,
            op.as_ptr(),
            file.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            5, // SW_SHOW
        );
    }
}

pub fn spawn_detached(exe: &str, args: &[&str]) {
    use std::os::windows::process::CommandExt;
    let mut cmd = std::process::Command::new(exe);
    for a in args {
        cmd.arg(a);
    }
    cmd.creation_flags(0x0000_0008 | 0x0800_0000); // DETACHED_PROCESS | CREATE_NO_WINDOW
    let _ = cmd.spawn();
}

pub fn restart_self() {
    let exe = std::env::current_exe().unwrap_or_default();
    let exe_s = exe.to_string_lossy().to_string();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let arg_refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
    spawn_detached(&exe_s, &arg_refs);
}

pub fn hinstance() -> isize {
    unsafe { GetModuleHandleW(std::ptr::null()) }
}

// ---------------------------------------------------------------------------
// Shared window plumbing for native UI modules
// ---------------------------------------------------------------------------

pub fn register_class(
    name: &str,
    proc_: unsafe extern "system" fn(Hwnd, u32, usize, isize) -> isize,
) -> bool {
    unsafe {
        let class = wide(name);
        let wc = WndClassExW {
            cb_size: std::mem::size_of::<WndClassExW>() as u32,
            style: 0,
            lpfn_wnd_proc: proc_ as *const () as isize,
            cb_cls_extra: 0,
            cb_wnd_extra: 0,
            h_instance: hinstance(),
            h_icon: 0,
            h_cursor: 0,
            hbr_background: 0,
            lpsz_menu_name: std::ptr::null(),
            lpsz_class_name: class.as_ptr(),
            h_icon_sm: 0,
        };
        RegisterClassExW(&wc);
        true
    }
}

/// Create a hidden layered popup window (no activation, no taskbar button).
pub fn create_layered_window(class: &str, title: &str, x: i32, y: i32, w: i32, h: i32) -> Hwnd {
    unsafe {
        let c = wide(class);
        let t = wide(title);
        let ex = (0x0008_0000u32) // WS_EX_LAYERED
            | (WS_EX_NOACTIVATE as u32)
            | (WS_EX_TOOLWINDOW as u32);
        CreateWindowExW(
            ex,
            c.as_ptr(),
            t.as_ptr(),
            WS_POPUP,
            x,
            y,
            w,
            h,
            0,
            0,
            hinstance(),
            std::ptr::null_mut(),
        )
    }
}

pub fn message_loop() {
    unsafe {
        let mut msg: Msg = std::mem::zeroed();
        while GetMessageW(&mut msg, 0, 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

pub fn set_timer(hwnd: Hwnd, id: usize, ms: u32) {
    unsafe {
        SetTimer(hwnd, id, ms, std::ptr::null());
    }
}

pub fn kill_timer(hwnd: Hwnd, id: usize) {
    unsafe {
        KillTimer(hwnd, id);
    }
}

pub fn set_capture(hwnd: Hwnd) {
    unsafe {
        SetCapture(hwnd);
    }
}

pub fn release_capture() {
    unsafe {
        ReleaseCapture();
    }
}

pub fn set_cursor(id: usize) {
    unsafe {
        let cur = LoadCursorW(0, id as *const u16);
        SetCursor(cur);
    }
}

pub fn post_quit() {
    unsafe {
        PostQuitMessage(0);
    }
}

/// `GetAsyncKeyState` high bit: is the virtual key currently held?
pub fn key_down(vk: i32) -> bool {
    #[link(name = "user32")]
    extern "system" {
        fn GetAsyncKeyState(vk: i32) -> i16;
    }
    unsafe { (GetAsyncKeyState(vk) as u16 & 0x8000) != 0 }
}

pub fn destroy_window(hwnd: Hwnd) {
    if hwnd != 0 {
        unsafe {
            DestroyWindow(hwnd);
        }
    }
}

pub fn def_window_proc(hwnd: Hwnd, msg: u32, wparam: usize, lparam: isize) -> isize {
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}
