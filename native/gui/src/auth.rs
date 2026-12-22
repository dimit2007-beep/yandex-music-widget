//! Token persistence (DPAPI via win.rs) and the native OAuth login helper.

use crate::engine::UiEv;
use crate::state::{log_line, user_dir};
use crate::win;
use base64::Engine as _;
use std::cell::RefCell;
use std::ffi::c_void;
use std::fs;
use std::ptr;
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::thread;

const OAUTH_URL: &str =
    "https://oauth.yandex.ru/authorize?response_type=token&client_id=23cabbbdc6cd418abb4b39c32c41195d";

const WS_CAPTION: u32 = 0x00C0_0000;
const WS_SYSMENU: u32 = 0x0008_0000;
const WS_VISIBLE: u32 = 0x1000_0000;
const WS_CHILD: u32 = 0x4000_0000;
const WS_TABSTOP: u32 = 0x0001_0000;
const WS_EX_CLIENTEDGE: u32 = 0x0000_0200;
const ES_AUTOHSCROLL: u32 = 0x0080;
const BS_DEFPUSHBUTTON: u32 = 0x0000_0001;
const WM_SETFONT: u32 = 0x0030;
const WM_COMMAND: u32 = 0x0111;
const WM_CLOSE: u32 = 0x0010;
const WM_DESTROY: u32 = 0x0002;
const DEFAULT_GUI_FONT: i32 = 17;

#[repr(C)]
struct Msg {
    hwnd: isize,
    message: u32,
    wparam: usize,
    lparam: isize,
    time: u32,
    pt: win::Point,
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
    fn DefWindowProcW(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> isize;
    fn GetMessageW(msg: *mut Msg, hwnd: isize, min: u32, max: u32) -> i32;
    fn TranslateMessage(msg: *const Msg) -> i32;
    fn DispatchMessageW(msg: *const Msg) -> isize;
    fn PostQuitMessage(code: i32);
    fn GetWindowTextW(hwnd: isize, buf: *mut u16, max: i32) -> i32;
    fn SetWindowTextW(hwnd: isize, text: *const u16) -> i32;
    fn SetFocus(hwnd: isize) -> isize;
    fn SendMessageW(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> isize;
}

#[link(name = "gdi32")]
extern "system" {
    fn GetStockObject(index: i32) -> isize;
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn load_token() -> Option<String> {
    let path = user_dir().join("token.json");
    let text = fs::read_to_string(path).ok()?;
    let v: serde_json::Value = serde_json::from_str(&text).ok()?;
    if let Some(enc) = v.get("enc").and_then(|x| x.as_str()) {
        let bytes = base64::engine::general_purpose::STANDARD.decode(enc).ok()?;
        let plain = win::dpapi_unprotect(&bytes)?;
        let s = String::from_utf8(plain).ok()?;
        if s.is_empty() {
            None
        } else {
            Some(s)
        }
    } else {
        v.get("token")
            .and_then(|x| x.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
    }
}

pub fn save_token(token: &str) {
    let dir = user_dir();
    let _ = fs::create_dir_all(&dir);
    let data = if let Some(enc) = win::dpapi_protect(token.as_bytes()) {
        let b64 = base64::engine::general_purpose::STANDARD.encode(enc);
        serde_json::json!({ "v": 1, "enc": b64 })
    } else {
        serde_json::json!({ "token": token })
    };
    if let Ok(text) = serde_json::to_string_pretty(&data) {
        let _ = fs::write(dir.join("token.json"), text);
    }
}

pub fn clear_token() {
    let _ = fs::remove_file(user_dir().join("token.json"));
}

pub fn extract_token(input: &str) -> Option<String> {
    let s = input.trim();
    if s.is_empty() {
        return None;
    }
    if s.starts_with('{') {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(s) {
            if let Some(t) = v.get("token").and_then(|x| x.as_str()).filter(|t| !t.is_empty()) {
                return Some(t.to_string());
            }
        }
    }
    if let Some(pos) = s.find("access_token=") {
        let rest = &s[pos + "access_token=".len()..];
        let end = rest
            .find(|c: char| matches!(c, '&' | '#' | ' ' | '\r' | '\n' | '\t' | '"' | '\''))
            .unwrap_or(rest.len());
        let raw = &rest[..end];
        if !raw.is_empty() {
            let decoded = percent_encoding::percent_decode_str(raw)
                .decode_utf8_lossy()
                .to_string();
            if !decoded.is_empty() {
                return Some(decoded);
            }
        }
    }
    if !s.contains("://") && !s.chars().any(|c| c.is_whitespace()) && s.len() > 12 {
        return Some(s.to_string());
    }
    None
}

struct LoginCtx {
    edit: isize,
    err: isize,
    tx: Sender<UiEv>,
    wake: Arc<dyn Fn() + Send + Sync>,
}

thread_local! {
    static LOGIN: RefCell<Option<LoginCtx>> = RefCell::new(None);
}

unsafe extern "system" fn login_proc(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> isize {
    match msg {
        WM_COMMAND => {
            let id = wparam & 0xFFFF;
            if id == 1 {
                let (text, tx, wake, edit, err) = LOGIN.with(|c| {
                    let b = c.borrow();
                    let Some(ctx) = b.as_ref() else {
                        return (String::new(), None, None, 0, 0);
                    };
                    let mut buf = [0u16; 4096];
                    let n = GetWindowTextW(ctx.edit, buf.as_mut_ptr(), buf.len() as i32);
                    let s = if n > 0 {
                        String::from_utf16_lossy(&buf[..n as usize])
                    } else {
                        String::new()
                    };
                    (s, Some(ctx.tx.clone()), Some(ctx.wake.clone()), ctx.edit, ctx.err)
                });
                if let Some(tok) = extract_token(&text) {
                    if let Some(tx) = tx {
                        let _ = tx.send(UiEv::Token(tok));
                    }
                    if let Some(w) = wake {
                        w();
                    }
                    DestroyWindow(hwnd);
                } else if err != 0 {
                    let msg = wide("Токен не найден. Вставьте полный адрес страницы после входа.");
                    SetWindowTextW(err, msg.as_ptr());
                    SetFocus(edit);
                }
            } else if id == 2 {
                DestroyWindow(hwnd);
            }
            0
        }
        WM_CLOSE => {
            DestroyWindow(hwnd);
            0
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// Opens the OAuth page in the default browser and a small native window where
/// the user can paste the resulting address (or just the access token).
pub fn open_login(tx: Sender<UiEv>, wake: Arc<dyn Fn() + Send + Sync>) {
    thread::spawn(move || unsafe {
        win::open_url(OAUTH_URL);
        let hinst = win::hinstance();
        let cls = wide("YMLoginDialog");
        let wc = WndClassExW {
            cb_size: std::mem::size_of::<WndClassExW>() as u32,
            style: 0,
            lpfn_wnd_proc: login_proc as *const () as isize,
            cb_cls_extra: 0,
            cb_wnd_extra: 0,
            h_instance: hinst,
            h_icon: 0,
            h_cursor: 0,
            hbr_background: 0,
            lpsz_menu_name: ptr::null(),
            lpsz_class_name: cls.as_ptr(),
            h_icon_sm: 0,
        };
        RegisterClassExW(&wc);
        let title = wide("Вход в Яндекс Музыку");
        let w = 540i32;
        let h = 250i32;
        let (ax, ay, aw, ah) = win::primary_work_area();
        let x = ax + (aw - w) / 2;
        let y = ay + (ah - h) / 2;
        let hwnd = CreateWindowExW(
            0,
            cls.as_ptr(),
            title.as_ptr(),
            WS_CAPTION | WS_SYSMENU | WS_VISIBLE,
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
            log_line("widget.log", "[login] CreateWindowExW failed");
            return;
        }
        let font = GetStockObject(DEFAULT_GUI_FONT);
        let mk = |class: &str, text: &str, style: u32, ex: u32, cx: i32, cy: i32, cw: i32, ch: i32, id: usize| -> isize {
            let c = wide(class);
            let t = wide(text);
            let child = CreateWindowExW(
                ex,
                c.as_ptr(),
                t.as_ptr(),
                style,
                cx,
                cy,
                cw,
                ch,
                hwnd,
                id as isize,
                hinst,
                ptr::null_mut(),
            );
            if child != 0 && font != 0 {
                SendMessageW(child, WM_SETFONT, font as usize, 1);
            }
            child
        };
        let label = mk(
            "STATIC",
            "1. Откройте страницу входа в браузере.\r\n2. После входа скопируйте адрес страницы из адресной строки и вставьте его сюда:",
            WS_CHILD | WS_VISIBLE,
            0,
            20,
            14,
            490,
            44,
            100,
        );
        let edit = mk(
            "EDIT",
            "",
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | ES_AUTOHSCROLL,
            WS_EX_CLIENTEDGE,
            20,
            68,
            490,
            26,
            101,
        );
        let err = mk("STATIC", "", WS_CHILD | WS_VISIBLE, 0, 20, 100, 490, 22, 102);
        let _ = mk(
            "BUTTON",
            "Сохранить",
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_DEFPUSHBUTTON,
            0,
            404,
            140,
            106,
            32,
            1,
        );
        let _ = mk(
            "BUTTON",
            "Отмена",
            WS_CHILD | WS_VISIBLE | WS_TABSTOP,
            0,
            286,
            140,
            106,
            32,
            2,
        );
        let _ = label;
        LOGIN.with(|c| {
            *c.borrow_mut() = Some(LoginCtx { edit, err, tx, wake });
        });
        SetFocus(edit);

        let mut msg: Msg = std::mem::zeroed();
        while GetMessageW(&mut msg, 0, 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        LOGIN.with(|c| {
            *c.borrow_mut() = None;
        });
    });
}
