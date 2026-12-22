//! CDP-интеграция с десктоп-приложением Яндекс Музыки (порт `cdp.js`):
//! чтение DOM плеербара через remote debugging port 9222, клики по кнопкам,
//! перезапуск ЯМ с портом отладки.

use crate::engine::Ev;
use crate::state::{log_line, now_ms, RawSample};
use serde_json::{json, Value};
use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::process::Command;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};
use tungstenite::client::client;
use tungstenite::Message;

pub const PORT: u16 = 9222;

const STATE_EXPR: &str = r#"(() => {
  const bar = document.querySelector('[data-test-id=VIBE_PLAYERBAR]')
    || document.querySelector('[data-test-id=PLAYERBAR_DESKTOP]');
  if (!bar) return null;
  let title = null;
  const vibeNames = [...bar.querySelectorAll('[data-test-id=VIBE_PLAYERBAR_TRACK_NAME] div')]
    .filter((e) => !e.hasAttribute('aria-hidden'));
  if (vibeNames.length) title = vibeNames[vibeNames.length - 1].textContent.trim();
  if (!title) {
    const t = bar.querySelector('[data-test-id=TRACK_TITLE]');
    if (t) title = t.textContent.trim();
  }
  let artists = null;
  const sepEls = [...bar.querySelectorAll('[data-test-id=SEPARATED_ARTIST_TITLE]')];
  if (sepEls.length) {
    const names = [...new Set(sepEls.map((e) => (e.textContent || '').trim()).filter(Boolean))];
    if (names.length) artists = names.join(', ');
  }
  const cover = bar.querySelector('[data-test-id=ENTITY_COVER_IMAGE]') || bar.querySelector('img');
  const links = [...bar.querySelectorAll('a')];
  const albumEl = links.filter((a) => (a.getAttribute('href') || '').indexOf('albumId') !== -1)[0];
  const trackEl = links.filter((a) => /(?:^|[?&])trackId=\d+/.test(a.getAttribute('href') || ''))[0];
  const trackId = trackEl ? (/trackId=(\d+)/.exec(trackEl.getAttribute('href')) || [])[1] || null : null;
  const slider = bar.querySelector('[data-test-id=TIMECODE_SLIDER]')
    || [...bar.querySelectorAll('input[type=range]')].filter((i) => i.getAttribute('aria-valuetext'))[0];
  const t0 = bar.querySelector('[data-test-id=TIMECODE_TIME_START]');
  const t1 = bar.querySelector('[data-test-id=TIMECODE_TIME_END]');
  const pause = bar.querySelector('[data-test-id=PAUSE_BUTTON]');
  const like = bar.querySelector('[data-test-id=LIKE_BUTTON]');
  return JSON.stringify({
    title,
    artists,
    trackId,
    cover: cover ? cover.getAttribute('src') : null,
    albumHref: albumEl ? albumEl.getAttribute('href') : null,
    cur: t0 ? t0.textContent.trim() : null,
    end: t1 ? t1.textContent.trim() : null,
    sv: slider ? slider.value : null,
    smax: slider ? slider.max : null,
    paused: !pause,
    liked: like ? like.getAttribute('aria-pressed') : null,
  });
})()"#;

const CLICK_IN_BARS_PREFIX: &str = r#"(() => {
  const bar = document.querySelector('[data-test-id=VIBE_PLAYERBAR]')
    || document.querySelector('[data-test-id=PLAYERBAR_DESKTOP]');
  if (!bar) return false;
  const b = bar.querySelector('"#;
const CLICK_IN_BARS_SUFFIX: &str = r#"');
  if (b) { b.click(); return true; }
  return false;
})()"#;

const PLAY_BY_LABEL: &str = r#"(() => {
  const bar = document.querySelector('[data-test-id=VIBE_PLAYERBAR]')
    || document.querySelector('[data-test-id=PLAYERBAR_DESKTOP]');
  if (!bar) return false;
  const btn = [...bar.querySelectorAll('button')]
    .find((b) => /^(Воспроизведение|Воспроизвести|Play)$/i.test(b.getAttribute('aria-label') || ''));
  if (btn) { btn.click(); return true; }
  return false;
})()"#;

fn click_global(selector: &str) -> String {
    format!(
        r#"(() => {{
        const b = document.querySelector('{}');
        if (b) {{ b.click(); return true; }}
        return false;
      }})()"#,
        selector
    )
}

fn click_in_bars(selector: &str) -> String {
    format!("{}{}{}", CLICK_IN_BARS_PREFIX, selector, CLICK_IN_BARS_SUFFIX)
}

pub struct CdpStatus {
    pub last_ok_at: AtomicI64,
    pub port_up_at: AtomicI64,
}

impl CdpStatus {
    pub fn new() -> Self {
        Self {
            last_ok_at: AtomicI64::new(0),
            port_up_at: AtomicI64::new(0),
        }
    }
    pub fn fresh(&self) -> bool {
        now_ms() - self.last_ok_at.load(Ordering::Relaxed) < 15_000
    }
    pub fn port_up(&self) -> bool {
        now_ms() - self.port_up_at.load(Ordering::Relaxed) < 8_000
    }
    pub fn last_ok_at(&self) -> i64 {
        self.last_ok_at.load(Ordering::Relaxed)
    }
}

pub enum CdpAction {
    PlayPause,
    Next,
    Prev,
    ToggleLike,
}

pub struct CdpCmd {
    pub action: CdpAction,
    pub reply: Sender<bool>,
}

fn big_cover(url: &str) -> Option<String> {
    let s = url.trim();
    if s.is_empty() {
        return None;
    }
    // replace /(\d{2,4})x(\d{2,4})(?=[./?]|$)/ -> /400x400
    let bytes = s.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'/' && i + 1 < bytes.len() {
            let mut j = i + 1;
            let d1_start = j;
            while j < bytes.len() && bytes[j].is_ascii_digit() && j - d1_start < 4 {
                j += 1;
            }
            let d1_len = j - d1_start;
            if d1_len >= 2 && j < bytes.len() && bytes[j] == b'x' {
                let mut k = j + 1;
                let d2_start = k;
                while k < bytes.len() && bytes[k].is_ascii_digit() && k - d2_start < 4 {
                    k += 1;
                }
                let d2_len = k - d2_start;
                let tail_ok = k >= bytes.len() || matches!(bytes[k], b'.' | b'/' | b'?' | b'$');
                if d2_len >= 2 && tail_ok {
                    let mut out = String::with_capacity(s.len() + 4);
                    out.push_str(&s[..i]);
                    out.push_str("/400x400");
                    out.push_str(&s[k..]);
                    return Some(out);
                }
            }
        }
        i += 1;
    }
    Some(s.to_string())
}

fn parse_time_to_ms(t: &str) -> Option<i64> {
    let parts: Vec<&str> = t.trim().split(':').collect();
    if parts.len() != 2 || parts[1].len() != 2 {
        return None;
    }
    let m: i64 = parts[0].parse().ok()?;
    let s: i64 = parts[1].parse().ok()?;
    if m < 0 || s < 0 {
        return None;
    }
    Some((m * 60 + s) * 1000)
}

fn json_opt_str(v: &Value, key: &str) -> Option<String> {
    match v.get(key) {
        Some(Value::String(s)) => {
            let t = s.trim().to_string();
            if t.is_empty() {
                None
            } else {
                Some(t)
            }
        }
        Some(Value::Number(n)) => Some(n.to_string()),
        _ => None,
    }
}

fn parse_state(raw: &Value) -> Option<RawSample> {
    let title = json_opt_str(raw, "title")?;
    let artists = json_opt_str(raw, "artists");
    let track_id = json_opt_str(raw, "trackId");
    let cover = json_opt_str(raw, "cover").and_then(|c| big_cover(&c));
    let album_href = json_opt_str(raw, "albumHref");
    let parse_num = |key: &str| -> Option<i64> {
        match raw.get(key) {
            Some(Value::Number(n)) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
            Some(Value::String(s)) => s.trim().parse::<i64>().ok(),
            _ => None,
        }
    };
    let progress_ms = match parse_num("sv") {
        Some(v) => v * 1000,
        None => match raw.get("cur").and_then(|v| v.as_str()).and_then(parse_time_to_ms) {
            Some(v) => v,
            None => 0,
        },
    };
    let duration_ms = match parse_num("smax") {
        Some(v) => v * 1000,
        None => raw
            .get("end")
            .and_then(|v| v.as_str())
            .and_then(parse_time_to_ms)
            .unwrap_or(0),
    };
    let paused = raw.get("paused").and_then(|v| v.as_bool()).unwrap_or(false);
    let liked = match raw.get("liked").and_then(|v| v.as_str()) {
        Some("true") => Some(true),
        Some("false") => Some(false),
        _ => None,
    };
    let now = now_ms();
    Some(RawSample {
        track_id,
        title: Some(title),
        artists,
        album: None,
        cover,
        album_href,
        duration_ms,
        progress_ms,
        timestamp_ms: now,
        received_at: now,
        paused,
        liked,
        playback_speed: None,
        source: "cdp".into(),
    })
}

fn decode_chunked(body: &str) -> String {
    let mut out = String::new();
    let mut rest = body;
    loop {
        let Some(pos) = rest.find("\r\n") else { break };
        let size_str = rest[..pos].split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_str, 16).unwrap_or(0);
        if size == 0 {
            break;
        }
        rest = &rest[pos + 2..];
        if rest.len() < size {
            out.push_str(rest);
            break;
        }
        out.push_str(&rest[..size]);
        rest = &rest[size..];
        if rest.starts_with("\r\n") {
            rest = &rest[2..];
        }
    }
    out
}

fn try_decode_chunked(body: &str) -> Option<String> {
    let mut out = String::new();
    let mut rest = body;
    loop {
        let pos = rest.find("\r\n")?;
        let size_str = rest[..pos].split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_str, 16).ok()?;
        rest = &rest[pos + 2..];
        if size == 0 {
            return Some(out);
        }
        if rest.len() < size + 2 {
            return None;
        }
        out.push_str(&rest[..size]);
        rest = &rest[size + 2..];
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// Локальный HTTP GET (для CDP-порта). Без внешних зависимостей.
/// Chromium не закрывает соединение сразу, поэтому читаем ровно столько,
/// сколько указано в Content-Length / chunked-терминаторе.
pub fn local_http_get(port: u16, path: &str, timeout: Duration) -> Result<String, String> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = TcpStream::connect_timeout(&addr, timeout).map_err(|e| e.to_string())?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    let req = format!(
        "GET {} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n\r\n",
        path, port
    );
    stream.write_all(req.as_bytes()).map_err(|e| e.to_string())?;
    let deadline = Instant::now() + timeout;
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        if let Some(pos) = find_subslice(&buf, b"\r\n\r\n") {
            break pos;
        }
        if Instant::now() >= deadline {
            return Err("timeout".into());
        }
        match stream.read(&mut chunk) {
            Ok(0) => return Err("eof".into()),
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.to_string()),
        }
    };
    let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let mut body = buf[header_end + 4..].to_vec();
    let status = head
        .lines()
        .next()
        .unwrap_or("")
        .split_whitespace()
        .nth(1)
        .unwrap_or("");
    if status != "200" {
        return Err(format!("http status {}", status));
    }
    let lower = head.to_lowercase();
    let content_length = lower
        .lines()
        .find_map(|l| l.strip_prefix("content-length:"))
        .and_then(|v| v.trim().parse::<usize>().ok());
    let chunked = lower.contains("transfer-encoding: chunked");
    let mut read_more = |stream: &mut TcpStream, body: &mut Vec<u8>| -> Result<bool, String> {
        if Instant::now() >= deadline {
            return Ok(false);
        }
        match stream.read(&mut chunk) {
            Ok(0) => Ok(false),
            Ok(n) => {
                body.extend_from_slice(&chunk[..n]);
                Ok(true)
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => Ok(true),
            Err(e) if e.kind() == ErrorKind::WouldBlock || e.kind() == ErrorKind::TimedOut => {
                Ok(false)
            }
            Err(e) => Err(e.to_string()),
        }
    };
    if let Some(cl) = content_length {
        while body.len() < cl {
            if !read_more(&mut stream, &mut body)? {
                break;
            }
        }
        body.truncate(cl);
        return Ok(String::from_utf8_lossy(&body).to_string());
    }
    if chunked {
        loop {
            if let Some(decoded) = try_decode_chunked(&String::from_utf8_lossy(&body)) {
                return Ok(decoded);
            }
            if !read_more(&mut stream, &mut body)? {
                break;
            }
        }
        return Ok(decode_chunked(&String::from_utf8_lossy(&body)));
    }
    while read_more(&mut stream, &mut body)? {}
    Ok(String::from_utf8_lossy(&body).to_string())
}

struct CdpConn {
    ws: Option<tungstenite::WebSocket<TcpStream>>,
    target_id: Option<String>,
    req_id: i64,
}

impl CdpConn {
    fn new() -> Self {
        Self {
            ws: None,
            target_id: None,
            req_id: 0,
        }
    }

    fn close(&mut self) {
        if let Some(mut ws) = self.ws.take() {
            let _ = ws.close(None);
        }
        self.target_id = None;
    }

    fn open_ws(&mut self, url: &str) -> Result<(), String> {
        // ws://127.0.0.1:9222/devtools/page/...
        let rest = url.strip_prefix("ws://").ok_or("bad ws url")?;
        let (host_port, path) = rest.split_once('/').unwrap_or((rest, ""));
        let addr: SocketAddr = host_port
            .parse()
            .or_else(|_| {
                use std::net::ToSocketAddrs;
                host_port
                    .to_socket_addrs()
                    .ok()
                    .and_then(|mut it| it.next())
                    .ok_or(())
            })
            .map_err(|_| "bad ws addr".to_string())?;
        let stream = TcpStream::connect_timeout(&addr, Duration::from_millis(1500))
            .map_err(|e| e.to_string())?;
        let _ = stream.set_read_timeout(Some(Duration::from_millis(2500)));
        let _ = stream.set_write_timeout(Some(Duration::from_millis(2500)));
        let ws_url = format!("ws://{}/{}", host_port, path);
        let (ws, _resp) = client(ws_url.as_str(), stream).map_err(|e| e.to_string())?;
        self.ws = Some(ws);
        self.req_id = 0;
        Ok(())
    }

    fn eval(&mut self, expr: &str) -> Result<Value, String> {
        if self.ws.is_none() {
            return Err("cdp: нет ws".into());
        }
        self.req_id += 1;
        let id = self.req_id;
        let payload = json!({
            "id": id,
            "method": "Runtime.evaluate",
            "params": { "expression": expr, "returnByValue": true, "userGesture": true }
        })
        .to_string();
        let deadline = Instant::now() + Duration::from_millis(3000);
        let result = (|| -> Result<Value, String> {
            let ws = self.ws.as_mut().ok_or("cdp: нет ws")?;
            ws.send(Message::Text(payload)).map_err(|e| e.to_string())?;
            loop {
                if Instant::now() > deadline {
                    return Err("cdp: eval timeout".into());
                }
                match ws.read() {
                    Ok(Message::Text(txt)) => {
                        let Ok(msg) = serde_json::from_str::<Value>(&txt) else { continue };
                        if msg.get("id").and_then(|v| v.as_i64()) != Some(id) {
                            continue;
                        }
                        if msg.get("error").is_some() {
                            return Err(format!("cdp: {:?}", msg.get("error")));
                        }
                        let value = msg
                            .pointer("/result/result/value")
                            .cloned()
                            .unwrap_or(Value::Null);
                        return Ok(value);
                    }
                    Ok(Message::Ping(data)) => {
                        let _ = ws.send(Message::Pong(data));
                    }
                    Ok(Message::Close(_)) => return Err("cdp: closed".into()),
                    Ok(_) => continue,
                    Err(e) => return Err(format!("cdp read: {}", e)),
                }
            }
        })();
        if result.is_err() {
            self.close();
        }
        result
    }

    fn eval_bool(&mut self, expr: &str) -> bool {
        matches!(self.eval(expr), Ok(Value::Bool(true)))
    }

    fn tick(&mut self, tx: &Sender<Ev>, status: &CdpStatus) {
        let list = match local_http_get(PORT, "/json/list", Duration::from_millis(1500)) {
            Ok(body) => body,
            Err(_) => return,
        };
        let list: Value = match serde_json::from_str(&list) {
            Ok(v) => v,
            Err(_) => return,
        };
        status.port_up_at.store(now_ms(), Ordering::Relaxed);
        let Some(targets) = list.as_array() else { return };
        let is_page = |t: &Value| t.get("type").and_then(|v| v.as_str()) == Some("page");
        let page = targets
            .iter()
            .find(|t| {
                is_page(t)
                    && t.get("id").and_then(|v| v.as_str())
                        == self.target_id.as_deref()
            })
            .or_else(|| {
                targets.iter().find(|t| {
                    is_page(t)
                        && t.get("url")
                            .and_then(|v| v.as_str())
                            .map(|u| u.starts_with("music-application://"))
                            .unwrap_or(false)
                })
            });
        let Some(page) = page else { return };
        let Some(page_id) = page.get("id").and_then(|v| v.as_str()) else { return };
        let Some(ws_url) = page.get("webSocketDebuggerUrl").and_then(|v| v.as_str()) else {
            return;
        };
        if self.ws.is_none() || self.target_id.as_deref() != Some(page_id) {
            self.close();
            self.target_id = Some(page_id.to_string());
            if let Err(e) = self.open_ws(ws_url) {
                log_line("widget.log", &format!("[cdp] ws: {}", e));
                self.target_id = None;
                return;
            }
        }
        match self.eval(STATE_EXPR) {
            Ok(Value::String(s)) => {
                if let Ok(raw) = serde_json::from_str::<Value>(&s) {
                    if let Some(sample) = parse_state(&raw) {
                        status.last_ok_at.store(now_ms(), Ordering::Relaxed);
                        let _ = tx.send(Ev::Cdp(sample));
                    }
                }
            }
            Ok(_) => {}
            Err(e) => {
                log_line("widget.log", &format!("[cdp] eval: {}", e));
                self.target_id = None;
            }
        }
    }

    fn handle_cmd(&mut self, cmd: CdpCmd, status: &CdpStatus) {
        let ok = if !status.fresh() {
            false
        } else {
            match cmd.action {
                CdpAction::Next => self.eval_bool(&click_global("[data-test-id=NEXT_TRACK_BUTTON]")),
                CdpAction::Prev => self.eval_bool(&click_global("[data-test-id=PREVIOUS_TRACK_BUTTON]")),
                CdpAction::ToggleLike => self.eval_bool(&click_in_bars("[data-test-id=LIKE_BUTTON]")),
                CdpAction::PlayPause => {
                    if self.eval_bool(&click_in_bars("[data-test-id=PAUSE_BUTTON]")) {
                        true
                    } else if self.eval_bool(&click_in_bars("[data-test-id=PLAY_BUTTON]")) {
                        true
                    } else {
                        self.eval_bool(PLAY_BY_LABEL)
                    }
                }
            }
        };
        if !status.fresh() && self.ws.is_none() {
            self.target_id = None;
        }
        let _ = cmd.reply.send(ok);
    }
}

pub fn spawn_cdp(tx: Sender<Ev>, cmd_rx: Receiver<CdpCmd>, status: Arc<CdpStatus>) {
    thread::spawn(move || {
        let mut conn = CdpConn::new();
        let mut next_tick = Instant::now();
        loop {
            let now = Instant::now();
            if now >= next_tick {
                conn.tick(&tx, &status);
                next_tick = Instant::now() + Duration::from_millis(2000);
                continue;
            }
            let wait = next_tick - now;
            match cmd_rx.recv_timeout(wait) {
                Ok(cmd) => conn.handle_cmd(cmd, &status),
                Err(RecvTimeoutError::Timeout) => {
                    conn.tick(&tx, &status);
                    next_tick = Instant::now() + Duration::from_millis(2000);
                }
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
    });
}

// ---------------------------------------------------------------------------
// Перезапуск Яндекс Музыки с портом отладки
// ---------------------------------------------------------------------------

pub fn is_port_up() -> bool {
    local_http_get(PORT, "/json/version", Duration::from_millis(1500)).is_ok()
}

pub fn find_ym_exe() -> Option<String> {
    let local = std::env::var("LOCALAPPDATA").ok()?;
    let dir = std::path::Path::new(&local)
        .join("Programs")
        .join("YandexMusic");
    let entries = std::fs::read_dir(&dir).ok()?;
    let mut best: Option<(u64, String)> = None;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if !name.to_lowercase().ends_with(".exe") {
            continue;
        }
        let lower = name.to_lowercase();
        if lower.contains("updater")
            || lower.contains("setup")
            || lower.contains("crash")
            || lower.contains("uninstall")
        {
            continue;
        }
        let full = dir.join(&name);
        let size = std::fs::metadata(&full).map(|m| m.len()).unwrap_or(0);
        if best.as_ref().map_or(true, |(s, _)| size > *s) {
            best = Some((size, full.to_string_lossy().to_string()));
        }
    }
    best.map(|(_, p)| p)
}

pub fn is_ym_running(exe: &str) -> bool {
    use std::os::windows::process::CommandExt;
    let image = std::path::Path::new(exe)
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "Яндекс Музыка.exe".to_string());
    let out = Command::new("tasklist")
        .args(["/FI", &format!("IMAGENAME eq {}", image), "/FO", "CSV", "/NH"])
        .creation_flags(0x0800_0000)
        .output();
    match out {
        Ok(o) => o
            .stdout
            .split(|&b| b == b'\n')
            .any(|line| line.first() == Some(&b'"')),
        Err(_) => false,
    }
}

/// Исход: "restarted" | "started" | "port-up" | "not-found" | "error".
pub fn restart_ym_with_port(force: bool) -> String {
    if !force && is_port_up() {
        return "port-up".into();
    }
    let Some(exe) = find_ym_exe() else {
        log_line(
            "widget.log",
            "[cdp] restart: не нашёл Яндекс Музыку в %LOCALAPPDATA%\\Programs\\YandexMusic",
        );
        return "not-found".into();
    };
    let image = std::path::Path::new(&exe)
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    let was_running = {
        use std::os::windows::process::CommandExt;
        Command::new("taskkill")
            .args(["/F", "/T", "/IM", &image])
            .creation_flags(0x0800_0000)
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    };
    thread::sleep(Duration::from_millis(2500));
    {
        use std::os::windows::process::CommandExt;
        match Command::new(&exe)
            .arg(format!("--remote-debugging-port={}", PORT))
            .creation_flags(0x0000_0008 | 0x0800_0000) // DETACHED_PROCESS | CREATE_NO_WINDOW
            .spawn()
        {
            Ok(_) => {}
            Err(e) => {
                log_line("widget.log", &format!("[cdp] restart: запуск: {}", e));
                return "error".into();
            }
        }
    }
    if was_running {
        "restarted".into()
    } else {
        "started".into()
    }
}

/// Периодическая проверка, что ЯМ запущена с портом (порт `ensureYmDebugPort`).
pub fn spawn_ym_guard(status: Arc<CdpStatus>) {
    thread::spawn(move || {
        let mut ym_attempt_at: i64 = 0;
        let mut ym_fail_streak: i64 = 0;
        let mut ym_fast_tries: i64 = 0;
        thread::sleep(Duration::from_millis(3000));
        loop {
            if status.fresh() || status.port_up() {
                ym_fail_streak = 0;
            } else {
                let now = now_ms();
                let exe = find_ym_exe();
                let ym_running = exe.as_deref().map(is_ym_running).unwrap_or(false);
                let should = if ym_running {
                    let waits = [0i64, 45_000, 90_000, 180_000, 600_000];
                    let idx = ym_fail_streak.clamp(0, waits.len() as i64 - 1) as usize;
                    now - ym_attempt_at >= waits[idx]
                } else {
                    let never_ok = status.last_ok_at() == 0;
                    let gap = if never_ok && ym_fast_tries < 3 { 60_000 } else { 600_000 };
                    if now - ym_attempt_at < gap {
                        false
                    } else {
                        ym_fast_tries += 1;
                        true
                    }
                };
                if should {
                    ym_attempt_at = now;
                    ym_fail_streak += 1;
                    let res = restart_ym_with_port(false);
                    match res.as_str() {
                        "restarted" => log_line(
                            "widget.log",
                            "[cdp] перезапустил Яндекс Музыку с портом отладки",
                        ),
                        "started" => log_line(
                            "widget.log",
                            "[cdp] запустил Яндекс Музыку с портом отладки (сама была закрыта)",
                        ),
                        "not-found" => log_line(
                            "widget.log",
                            "[cdp] Яндекс Музыка не найдена для автозапуска",
                        ),
                        _ => {}
                    }
                }
            }
            thread::sleep(Duration::from_secs(10));
        }
    });
}
