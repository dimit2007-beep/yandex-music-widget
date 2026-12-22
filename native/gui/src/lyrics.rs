//! Текст песни: Яндекс (подписанная ручка LRC/TEXT), публичный supplement,
//! анонимный поиск трека и запасной источник lrclib.net. Порт `lyrics.js`.

use crate::api::url_encode;
use crate::state::{log_line, now_ms, LyricLine, LyricsResult, LyricsTrack};
use base64::Engine as _;
use hmac::{Hmac, Mac};
use serde_json::Value;
use sha2::Sha256;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;
use ureq::Agent;

const API: &str = "https://api.music.yandex.ru";
const CLIENT: &str = "YandexMusicAndroid/24023621";
const USER_AGENT: &str = "Yandex-Music-API";
const SIGN_KEY: &str = "p93jhgh689SBReK6ghtw62";

const CACHE_TTL: i64 = 60 * 60 * 1000;
const FAIL_TTL: i64 = 5 * 60 * 1000;
const CACHE_MAX: usize = 200;

const LRCLIB: &str = "https://lrclib.net/api";
const ONLINE_CACHE_TTL: i64 = 6 * 60 * 60 * 1000;
const ONLINE_FAIL_TTL: i64 = 30 * 60 * 1000;
const ONLINE_UA: &str = "YandexMusicWidget/1.0.0";

#[derive(Debug)]
struct LyricErr {
    status: Option<u16>,
    msg: String,
}

impl LyricErr {
    fn is_404(&self) -> bool {
        self.status == Some(404)
    }
}

fn clean_text(raw: &str) -> String {
    let raw = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
    let trimmed_lines: Vec<&str> = normalized
        .split('\n')
        .map(|l| l.trim_end_matches(|c| c == ' ' || c == '\t'))
        .collect();
    let joined = trimmed_lines.join("\n");
    // схлопнуть 3+ переводов строки в два
    let mut out = String::with_capacity(joined.len());
    let mut nl = 0usize;
    for ch in joined.chars() {
        if ch == '\n' {
            nl += 1;
            if nl <= 2 {
                out.push('\n');
            }
        } else {
            nl = 0;
            out.push(ch);
        }
    }
    out.trim().to_string()
}

fn text_to_lines(text: &str) -> Vec<LyricLine> {
    text.split('\n')
        .map(|line| LyricLine {
            time_ms: None,
            text: line.to_string(),
        })
        .collect()
}

/// Разбор одной метки времени вида `[mm:ss.xx]` в начале среза.
/// Возвращает (миллисекунды, длина тега в байтах).
fn parse_time_tag(s: &str) -> Option<(i64, usize)> {
    let b = s.as_bytes();
    if b.first() != Some(&b'[') {
        return None;
    }
    let mut i = 1usize;
    let m_start = i;
    while i < b.len() && b[i].is_ascii_digit() && i - m_start < 3 {
        i += 1;
    }
    if i == m_start || i >= b.len() || b[i] != b':' {
        return None;
    }
    let minutes: i64 = s[m_start..i].parse().ok()?;
    i += 1;
    if i + 2 > b.len() || !b[i].is_ascii_digit() || !b[i + 1].is_ascii_digit() {
        return None;
    }
    let seconds: i64 = s[i..i + 2].parse().ok()?;
    i += 2;
    let mut frac_ms: i64 = 0;
    if i < b.len() && (b[i] == b'.' || b[i] == b':') {
        let dot_pos = i;
        let mut j = i + 1;
        let frac_start = j;
        while j < b.len() && b[j].is_ascii_digit() && j - frac_start < 3 {
            j += 1;
        }
        if j > frac_start {
            let digits = &s[frac_start..j];
            let mut padded = digits.to_string();
            while padded.len() < 3 {
                padded.push('0');
            }
            frac_ms = padded[..3].parse().unwrap_or(0);
            i = j;
        } else {
            i = dot_pos;
        }
    }
    if i >= b.len() || b[i] != b']' {
        return None;
    }
    Some(((minutes * 60 + seconds) * 1000 + frac_ms, i + 1))
}

/// Разбор LRC: «[00:19.93] текст», несколько меток у строки, служебные теги
/// пропускаются. Возвращает строки и склеенный текст.
pub fn parse_lrc(raw: &str) -> Option<(Vec<LyricLine>, String)> {
    let mut out: Vec<LyricLine> = Vec::new();
    for src in raw.lines() {
        let mut marks: Vec<i64> = Vec::new();
        let mut cleaned = String::new();
        let mut i = 0usize;
        while i < src.len() {
            if src.as_bytes()[i] == b'[' {
                if let Some((ms, len)) = parse_time_tag(&src[i..]) {
                    marks.push(ms);
                    i += len;
                    continue;
                }
            }
            let ch = src[i..].chars().next().unwrap();
            cleaned.push(ch);
            i += ch.len_utf8();
        }
        if marks.is_empty() {
            continue;
        }
        let text = cleaned.trim();
        if text.is_empty() {
            continue;
        }
        for ms in marks {
            out.push(LyricLine {
                time_ms: Some(ms),
                text: text.to_string(),
            });
        }
    }
    out.sort_by_key(|l| l.time_ms.unwrap_or(0));
    if out.is_empty() {
        return None;
    }
    let text = out
        .iter()
        .map(|l| l.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    Some((out, text))
}

fn strip_brackets(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::new();
    let mut i = 0usize;
    while i < chars.len() {
        let ch = chars[i];
        if ch == '(' || ch == '[' {
            let close = if ch == '(' { ')' } else { ']' };
            let mut j = i + 1;
            let mut found = None;
            while j < chars.len() {
                if chars[j] == close {
                    found = Some(j);
                    break;
                }
                j += 1;
            }
            if let Some(end) = found {
                out.push(' ');
                i = end + 1;
                continue;
            }
        }
        out.push(ch);
        i += 1;
    }
    out
}

/// Нормализация названий/артистов для сравнения (аналог norm() в lyrics.js).
pub fn norm(value: &str) -> String {
    let lower = value.to_lowercase().replace('ё', "е");
    let without = strip_brackets(&lower);
    let mut out = String::new();
    let mut last_space = true;
    for ch in without.chars() {
        if ch.is_alphanumeric() {
            out.push(ch);
            last_space = false;
        } else if !last_space {
            out.push(' ');
            last_space = true;
        }
    }
    out.trim().to_string()
}

fn candidate_score(
    want_title: &str,
    want_artists: Option<&str>,
    want_duration_ms: i64,
    cand_title: &str,
    cand_artists: &[String],
    cand_duration_ms: i64,
) -> i64 {
    let want_title_n = norm(want_title);
    let title = norm(cand_title);
    let mut score = 0i64;
    if !title.is_empty() && !want_title_n.is_empty() {
        if title == want_title_n {
            score += 6;
        } else if title.starts_with(&want_title_n) || want_title_n.starts_with(&title) {
            score += 3;
        } else if title.contains(&want_title_n) || want_title_n.contains(&title) {
            score += 1;
        } else {
            score -= 4;
        }
    }
    let artist_names: Vec<String> = cand_artists.iter().map(|a| norm(a)).collect();
    let want_names: Vec<String> = want_artists
        .unwrap_or("")
        .split(',')
        .map(norm)
        .filter(|s| !s.is_empty())
        .collect();
    if !want_names.is_empty() && !artist_names.is_empty() {
        let hit = want_names.iter().any(|w| {
            artist_names
                .iter()
                .any(|n| !n.is_empty() && (n == w || n.contains(w.as_str()) || w.contains(n.as_str())))
        });
        if hit {
            score += 4;
        } else {
            score -= 1;
        }
    }
    if want_duration_ms != 0 && cand_duration_ms != 0 {
        if (want_duration_ms - cand_duration_ms).abs() < 4000 {
            score += 2;
        }
    }
    score
}

fn sval(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

struct CacheEntry {
    at: i64,
    ttl: i64,
    result: LyricsResult,
}

pub struct LyricsService {
    agent: Agent,
    cache: Mutex<HashMap<String, CacheEntry>>,
}

fn api_headers(req: ureq::Request, token: Option<&str>) -> ureq::Request {
    let req = req
        .set("X-Yandex-Music-Client", CLIENT)
        .set("User-Agent", USER_AGENT);
    if let Some(t) = token {
        req.set("Authorization", &format!("OAuth {}", t))
    } else {
        req
    }
}

impl LyricsService {
    pub fn new() -> Self {
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(7))
            .timeout(Duration::from_secs(7))
            .build();
        Self {
            agent,
            cache: Mutex::new(HashMap::new()),
        }
    }

    pub fn clear(&self) {
        if let Ok(mut c) = self.cache.lock() {
            c.clear();
        }
    }

    pub fn service_key(track: &LyricsTrack) -> Option<String> {
        if let Some(id) = track.track_id.as_deref().filter(|s| !s.is_empty()) {
            return Some(format!("id:{}", id));
        }
        if let Some(title) = track.title.as_deref().filter(|s| !s.is_empty()) {
            return Some(format!(
                "q:{}|{}",
                norm(title),
                norm(track.artists.as_deref().unwrap_or(""))
            ));
        }
        None
    }

    fn get_json(&self, url: &str, token: Option<&str>) -> Result<Value, LyricErr> {
        let req = api_headers(self.agent.get(url), token);
        match req.call() {
            Ok(resp) => resp
                .into_json::<Value>()
                .map_err(|e| LyricErr {
                    status: None,
                    msg: format!("{}: {}", url, e),
                }),
            Err(ureq::Error::Status(code, _)) => Err(LyricErr {
                status: Some(code),
                msg: format!("GET {} -> {}", url.replace(API, ""), code),
            }),
            Err(e) => Err(LyricErr {
                status: None,
                msg: format!("GET {} -> {}", url.replace(API, ""), e),
            }),
        }
    }

    fn get_text(&self, url: &str) -> Result<String, LyricErr> {
        match self.agent.get(url).call() {
            Ok(resp) => resp.into_string().map_err(|e| LyricErr {
                status: None,
                msg: format!("lyrics download: {}", e),
            }),
            Err(ureq::Error::Status(code, _)) => Err(LyricErr {
                status: Some(code),
                msg: format!("lyrics download -> {}", code),
            }),
            Err(e) => Err(LyricErr {
                status: None,
                msg: format!("lyrics download: {}", e),
            }),
        }
    }

    fn signed_url(&self, track_id: &str, format: &str) -> String {
        let ts = now_ms() / 1000;
        let mut mac = Hmac::<Sha256>::new_from_slice(SIGN_KEY.as_bytes())
            .expect("HMAC accepts any key length");
        mac.update(format!("{}{}", track_id, ts).as_bytes());
        let sign = base64::engine::general_purpose::STANDARD.encode(mac.finalize().into_bytes());
        format!(
            "{}/tracks/{}/lyrics?format={}&timeStamp={}&sign={}",
            API,
            url_encode(track_id),
            format,
            ts,
            url_encode(&sign)
        )
    }

    fn signed_lyrics(
        &self,
        id: &str,
        token: &str,
        format: &str,
    ) -> Result<Option<LyricsResult>, LyricErr> {
        let url = self.signed_url(id, format);
        let j = self.get_json(&url, Some(token))?;
        let download_url = j
            .get("result")
            .and_then(|r| r.get("downloadUrl"))
            .and_then(|u| u.as_str())
            .unwrap_or("");
        if download_url.is_empty() {
            return Ok(None);
        }
        let raw = self.get_text(download_url)?;
        if raw.trim().is_empty() {
            return Ok(None);
        }
        if format == "LRC" {
            if let Some((lines, text)) = parse_lrc(&raw) {
                return Ok(Some(LyricsResult {
                    ok: true,
                    text,
                    lines,
                    synced: true,
                    source: Some("yandex".into()),
                    reason: None,
                }));
            }
        }
        let text = clean_text(&raw);
        if text.is_empty() {
            return Ok(None);
        }
        let lines = text_to_lines(&text);
        Ok(Some(LyricsResult {
            ok: true,
            text,
            lines,
            synced: false,
            source: Some("yandex".into()),
            reason: None,
        }))
    }

    fn supplement_lyrics(&self, id: &str, token: Option<&str>) -> Result<Option<LyricsResult>, LyricErr> {
        let url = format!("{}/tracks/{}/supplement", API, url_encode(id));
        let mut j = match self.get_json(&url, token) {
            Ok(v) => v,
            Err(e) if e.status == Some(401) || e.status == Some(403) => self.get_json(&url, None)?,
            Err(e) => return Err(e),
        };
        let lyrics = j
            .get("result")
            .and_then(|r| r.get("lyrics"))
            .cloned()
            .unwrap_or(Value::Null);
        let raw = lyrics
            .get("fullLyrics")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .or_else(|| lyrics.get("lyrics").and_then(|v| v.as_str()))
            .unwrap_or("");
        let text = clean_text(raw);
        j = Value::Null;
        drop(j);
        if text.is_empty() {
            return Ok(None);
        }
        let lines = text_to_lines(&text);
        Ok(Some(LyricsResult {
            ok: true,
            text,
            lines,
            synced: false,
            source: Some("yandex-public".into()),
            reason: None,
        }))
    }

    fn find_track(&self, track: &LyricsTrack) -> Result<Option<String>, LyricErr> {
        let title = match track.title.as_deref().filter(|s| !s.is_empty()) {
            Some(t) => t,
            None => return Ok(None),
        };
        let query = [track.artists.as_deref().unwrap_or(""), title]
            .iter()
            .filter(|s| !s.is_empty())
            .cloned()
            .collect::<Vec<_>>()
            .join(" ");
        let url = format!(
            "{}/search?text={}&type=track&page=0&pageSize=5",
            API,
            url_encode(&query)
        );
        let j = self.get_json(&url, None)?;
        let list = j
            .get("result")
            .and_then(|r| r.get("tracks"))
            .and_then(|t| t.get("results"))
            .and_then(|r| r.as_array())
            .cloned()
            .unwrap_or_default();
        let mut best: Option<(i64, String)> = None;
        for cand in &list {
            let cand_title = cand.get("title").and_then(|v| v.as_str()).unwrap_or("");
            let artists: Vec<String> = cand
                .get("artists")
                .and_then(|a| a.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|a| a.get("name").and_then(|n| n.as_str()).map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default();
            let dur = cand.get("durationMs").and_then(|d| d.as_i64()).unwrap_or(0);
            let score = candidate_score(
                title,
                track.artists.as_deref(),
                track.duration_ms,
                cand_title,
                &artists,
                dur,
            );
            if let Some(id) = cand.get("id").and_then(sval).filter(|s| !s.is_empty()) {
                if best.as_ref().map_or(true, |(b, _)| score > *b) {
                    best = Some((score, id));
                }
            }
        }
        match best {
            Some((score, id)) if score >= 4 => Ok(Some(id)),
            _ => Ok(None),
        }
    }

    fn load(&self, track: &LyricsTrack, token: Option<&str>) -> LyricsResult {
        let id = match track.track_id.as_deref().filter(|s| !s.is_empty()) {
            Some(id) => id.to_string(),
            None => match self.find_track(track) {
                Ok(Some(id)) => id,
                Ok(None) => {
                    return LyricsResult {
                        ok: false,
                        reason: Some("not-found".into()),
                        ..Default::default()
                    }
                }
                Err(e) => {
                    log_line("widget.log", &format!("[lyrics] поиск: {}", e.msg));
                    return LyricsResult {
                        ok: false,
                        reason: Some("error".into()),
                        ..Default::default()
                    };
                }
            },
        };
        let mut had_error = false;
        if let Some(token) = token {
            match self.signed_lyrics(&id, token, "LRC") {
                Ok(Some(res)) => return res,
                Ok(None) => {}
                Err(e) => {
                    if !e.is_404() {
                        had_error = true;
                        log_line("widget.log", &format!("[lyrics] LRC: {}", e.msg));
                    }
                }
            }
            match self.signed_lyrics(&id, token, "TEXT") {
                Ok(Some(res)) => return res,
                Ok(None) => {}
                Err(e) => {
                    if !e.is_404() {
                        log_line("widget.log", &format!("[lyrics] TEXT: {}", e.msg));
                    }
                }
            }
        }
        match self.supplement_lyrics(&id, token) {
            Ok(Some(res)) => return res,
            Ok(None) => {}
            Err(e) => {
                had_error = true;
                log_line("widget.log", &format!("[lyrics] supplement: {}", e.msg));
            }
        }
        LyricsResult {
            ok: false,
            reason: Some(if had_error { "error".into() } else { "not-found".into() }),
            ..Default::default()
        }
    }

    /// Основной источник (Яндекс). Блокирующий вызов — запускать в отдельном потоке.
    pub fn get(&self, track: &LyricsTrack, token: Option<&str>, force: bool) -> LyricsResult {
        let key = match Self::service_key(track) {
            Some(k) => k,
            None => {
                return LyricsResult {
                    ok: false,
                    reason: Some("empty".into()),
                    ..Default::default()
                }
            }
        };
        let now = now_ms();
        if !force {
            if let Ok(c) = self.cache.lock() {
                if let Some(hit) = c.get(&key) {
                    if now - hit.at < hit.ttl {
                        return hit.result.clone();
                    }
                }
            }
        }
        let result = self.load(track, token);
        let ttl = if result.ok { CACHE_TTL } else { FAIL_TTL };
        if let Ok(mut c) = self.cache.lock() {
            if c.len() > CACHE_MAX {
                c.clear();
            }
            c.insert(
                key,
                CacheEntry {
                    at: now_ms(),
                    ttl,
                    result: result.clone(),
                },
            );
        }
        result
    }

    // ------- запасной поиск текста в интернете (lrclib.net) -------

    fn online_get(&self, track_name: &str, artist_name: &str) -> Result<Option<Value>, LyricErr> {
        let qs = format!(
            "track_name={}&artist_name={}",
            url_encode(track_name).replace("%20", "+"),
            url_encode(artist_name).replace("%20", "+")
        );
        let url = format!("{}/get?{}", LRCLIB, qs);
        let req = self
            .agent
            .get(&url)
            .set("User-Agent", ONLINE_UA)
            .set("Lrclib-Client", ONLINE_UA)
            .set("Accept", "application/json");
        match req.call() {
            Ok(resp) => {
                let row = resp.into_json::<Value>().map_err(|e| LyricErr {
                    status: None,
                    msg: format!("lrclib: {}", e),
                })?;
                let has_error = row
                    .get("error")
                    .map(|v| !v.is_null() && *v != Value::Bool(false))
                    .unwrap_or(false);
                if row.is_object() && !has_error {
                    Ok(Some(row))
                } else {
                    Ok(None)
                }
            }
            Err(ureq::Error::Status(404, _)) => Ok(None),
            Err(ureq::Error::Status(code, _)) => Err(LyricErr {
                status: Some(code),
                msg: format!("GET lrclib -> {}", code),
            }),
            Err(e) => Err(LyricErr {
                status: None,
                msg: format!("GET lrclib -> {}", e),
            }),
        }
    }

    fn clean_online_title(title: &str) -> String {
        let stripped = strip_brackets(title);
        // отрезать «feat.» / «ft.» вместе с хвостом
        let lower = stripped.to_lowercase();
        let chars_lower: Vec<char> = lower.chars().collect();
        let chars_orig: Vec<char> = stripped.chars().collect();
        let mut cut_at: Option<usize> = None;
        let mut i = 0usize;
        while i < chars_lower.len() {
            let at_word_boundary = i == 0 || chars_lower[i - 1].is_whitespace();
            if at_word_boundary {
                for word in ["feat", "ft"] {
                    let wlen = word.len();
                    if i + wlen <= chars_lower.len() {
                        let slice: String = chars_lower[i..i + wlen].iter().collect();
                        if slice == word {
                            let mut j = i + wlen;
                            if j < chars_lower.len() && chars_lower[j] == '.' {
                                j += 1;
                            }
                            if j < chars_lower.len() && chars_lower[j].is_whitespace() {
                                // начало слова: отступаем к пробелу перед ним
                                let mut start = i;
                                while start > 0 && chars_lower[start - 1].is_whitespace() {
                                    start -= 1;
                                }
                                cut_at = Some(start);
                                break;
                            }
                        }
                    }
                }
            }
            if cut_at.is_some() {
                break;
            }
            i += 1;
        }
        let cut = cut_at.unwrap_or(chars_orig.len());
        let joined: String = chars_orig[..cut].iter().collect();
        let collapsed = joined.split_whitespace().collect::<Vec<_>>().join(" ");
        if collapsed.is_empty() {
            title.split_whitespace().collect::<Vec<_>>().join(" ")
        } else {
            collapsed
        }
    }

    fn pick_online(&self, row: &Value, track: &LyricsTrack) -> Option<LyricsResult> {
        if !row.is_object() {
            return None;
        }
        if row.get("instrumental").and_then(|v| v.as_bool()).unwrap_or(false) {
            return None;
        }
        let synced_lyrics = row
            .get("syncedLyrics")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty());
        let plain_lyrics = row
            .get("plainLyrics")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty());
        if synced_lyrics.is_none() && plain_lyrics.is_none() {
            return None;
        }
        let cand_title = row.get("trackName").and_then(|v| v.as_str()).unwrap_or("");
        let cand_artist = row.get("artistName").and_then(|v| v.as_str()).unwrap_or("");
        let dur_ms = (row.get("duration").and_then(|v| v.as_f64()).unwrap_or(0.0) * 1000.0).round() as i64;
        let artists = vec![cand_artist.to_string()];
        let mut score = candidate_score(
            track.title.as_deref().unwrap_or(""),
            track.artists.as_deref(),
            track.duration_ms,
            cand_title,
            &artists,
            dur_ms,
        );
        if synced_lyrics.is_some() {
            score += 1;
        }
        if score < 4 {
            return None;
        }
        if let Some(lrc) = synced_lyrics {
            if let Some((lines, text)) = parse_lrc(lrc) {
                return Some(LyricsResult {
                    ok: true,
                    text,
                    lines,
                    synced: true,
                    source: Some("lrclib".into()),
                    reason: None,
                });
            }
        }
        if let Some(plain) = plain_lyrics {
            let text = clean_text(plain);
            if !text.is_empty() {
                let lines = text_to_lines(&text);
                return Some(LyricsResult {
                    ok: true,
                    text,
                    lines,
                    synced: false,
                    source: Some("lrclib".into()),
                    reason: None,
                });
            }
        }
        if let Some(lrc) = synced_lyrics {
            if let Some((lines, text)) = parse_lrc(lrc) {
                return Some(LyricsResult {
                    ok: true,
                    text,
                    lines,
                    synced: true,
                    source: Some("lrclib".into()),
                    reason: None,
                });
            }
        }
        None
    }

    fn search_online(&self, track: &LyricsTrack) -> Result<Option<LyricsResult>, LyricErr> {
        let title = track.title.as_deref().unwrap_or("").trim();
        let raw_artists = track.artists.as_deref().unwrap_or("").trim();
        if title.is_empty() || raw_artists.is_empty() {
            return Ok(None);
        }
        let first_artist = raw_artists.split(',').next().unwrap_or(raw_artists).trim();
        let first_artist = if first_artist.is_empty() { raw_artists } else { first_artist };
        let clean_title = {
            let c = Self::clean_online_title(title);
            if c.is_empty() { title.to_string() } else { c }
        };
        let candidates = [
            (title.to_string(), first_artist.to_string()),
            (clean_title, first_artist.to_string()),
            (title.to_string(), raw_artists.to_string()),
        ];
        let mut seen: Vec<(String, String)> = Vec::new();
        for (t, a) in candidates {
            let ck = (t.clone(), a.clone());
            if seen.contains(&ck) {
                continue;
            }
            seen.push(ck);
            let row = self.online_get(&t, &a)?;
            if let Some(row) = row {
                if let Some(found) = self.pick_online(&row, track) {
                    return Ok(Some(found));
                }
            }
        }
        Ok(None)
    }

    fn load_online(&self, track: &LyricsTrack) -> LyricsResult {
        match self.search_online(track) {
            Ok(Some(found)) => found,
            Ok(None) => LyricsResult {
                ok: false,
                reason: Some("not-found".into()),
                ..Default::default()
            },
            Err(e) => {
                log_line("widget.log", &format!("[lyrics online] {}", e.msg));
                LyricsResult {
                    ok: false,
                    reason: Some("error".into()),
                    ..Default::default()
                }
            }
        }
    }

    pub fn get_online(&self, track: &LyricsTrack, force: bool) -> LyricsResult {
        let key = match Self::service_key(track) {
            Some(k) => format!("online:{}", k),
            None => {
                return LyricsResult {
                    ok: false,
                    reason: Some("empty".into()),
                    ..Default::default()
                }
            }
        };
        let now = now_ms();
        if !force {
            if let Ok(c) = self.cache.lock() {
                if let Some(hit) = c.get(&key) {
                    if now - hit.at < hit.ttl {
                        return hit.result.clone();
                    }
                }
            }
        }
        let result = self.load_online(track);
        let ttl = if result.ok { ONLINE_CACHE_TTL } else { ONLINE_FAIL_TTL };
        if let Ok(mut c) = self.cache.lock() {
            if c.len() > CACHE_MAX {
                c.clear();
            }
            c.insert(
                key,
                CacheEntry {
                    at: now_ms(),
                    ttl,
                    result: result.clone(),
                },
            );
        }
        result
    }
}
