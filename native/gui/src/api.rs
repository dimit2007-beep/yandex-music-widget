//! REST API клиента Яндекс Музыки (неофициальное): метаданные трека,
//! альбом, лайки. Порт `ym-api.js`.

use crate::state::{log_line, now_ms, TrackMeta};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::time::Duration;
use ureq::Agent;

const API: &str = "https://api.music.yandex.ru";
const CACHE_TTL: i64 = 5 * 60 * 1000;
const CACHE_MAX: usize = 200;

#[derive(Clone, Debug)]
pub struct AlbumMeta {
    pub title: Option<String>,
    pub artists: String,
    pub cover: Option<String>,
}

pub struct YMApi {
    pub token: String,
    pub dead: bool,
    agent: Agent,
    uid: Option<String>,
    liked_set: Option<HashSet<String>>,
    liked_cache_at: i64,
    track_cache: HashMap<String, (TrackMeta, i64)>,
    album_cache: HashMap<String, (AlbumMeta, i64)>,
    search_cache: HashMap<String, (Option<String>, i64)>,
}

fn sval(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn non_empty(s: Option<String>) -> Option<String> {
    s.filter(|x| !x.is_empty())
}

/// URL-кодирование как encodeURIComponent (достаточно для поисковых запросов).
pub fn url_encode(s: &str) -> String {
    percent_encoding::utf8_percent_encode(s, percent_encoding::NON_ALPHANUMERIC).to_string()
}

impl YMApi {
    pub fn new(token: String) -> Self {
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(5))
            .timeout(Duration::from_secs(5))
            .build();
        Self {
            token,
            dead: false,
            agent,
            uid: None,
            liked_set: None,
            liked_cache_at: 0,
            track_cache: HashMap::new(),
            album_cache: HashMap::new(),
            search_cache: HashMap::new(),
        }
    }

    fn get_json(&mut self, ep: &str) -> Result<Value, String> {
        let url = format!("{}{}", API, ep);
        let auth = format!("OAuth {}", self.token);
        let res = self
            .agent
            .get(&url)
            .set("Authorization", &auth)
            .set("X-Yandex-Music-Client", "YandexMusicDesktop/5.64.0")
            .set("User-Agent", "YMMusicWidget/1.0")
            .set("Content-Type", "application/x-www-form-urlencoded")
            .call();
        match res {
            Ok(resp) => resp
                .into_json::<Value>()
                .map_err(|e| format!("GET {} -> {}", ep, e)),
            Err(ureq::Error::Status(code, _)) => {
                if code == 401 {
                    self.mark_dead();
                }
                Err(format!("GET {} -> {}", ep, code))
            }
            Err(e) => Err(format!("GET {} -> {}", ep, e)),
        }
    }

    fn post_json(&mut self, ep: &str) -> Result<Value, String> {
        let url = format!("{}{}", API, ep);
        let auth = format!("OAuth {}", self.token);
        let res = self
            .agent
            .post(&url)
            .set("Authorization", &auth)
            .set("X-Yandex-Music-Client", "YandexMusicDesktop/5.64.0")
            .set("User-Agent", "YMMusicWidget/1.0")
            .set("Content-Type", "application/x-www-form-urlencoded")
            .send_string("");
        match res {
            Ok(resp) => {
                let text = resp.into_string().unwrap_or_default();
                if text.trim().is_empty() {
                    Ok(Value::Null)
                } else {
                    serde_json::from_str(&text).map_err(|e| format!("POST {} -> {}", ep, e))
                }
            }
            Err(ureq::Error::Status(code, _)) => {
                if code == 401 {
                    self.mark_dead();
                }
                Err(format!("POST {} -> {}", ep, code))
            }
            Err(e) => Err(format!("POST {} -> {}", ep, e)),
        }
    }

    fn mark_dead(&mut self) {
        if self.dead {
            return;
        }
        self.dead = true;
        log_line(
            "widget.log",
            "[api] 401: токен недействителен — REST-обогащение отключено",
        );
    }

    pub fn get_uid(&mut self) -> Result<String, String> {
        if self.dead {
            return Err("api отключён (401)".into());
        }
        if let Some(uid) = &self.uid {
            return Ok(uid.clone());
        }
        let st = self.get_json("/account/status")?;
        let root = st.get("result").unwrap_or(&st);
        let acc = root.get("account");
        let uid = acc
            .and_then(|a| a.get("uid"))
            .and_then(sval)
            .filter(|u| !u.is_empty() && u != "null")
            .ok_or_else(|| "account/status: нет uid".to_string())?;
        self.uid = Some(uid.clone());
        Ok(uid)
    }

    /// Метаданные трека (кэш 5 минут, как в оригинале).
    pub fn get_track(&mut self, id: &str) -> Option<TrackMeta> {
        if self.dead {
            return None;
        }
        let key = id.to_string();
        let now = now_ms();
        if let Some((data, at)) = self.track_cache.get(&key) {
            if now - *at < CACHE_TTL {
                return Some(data.clone());
            }
        }
        let wrap = match self.get_json(&format!("/tracks/{}", url_encode(&key))) {
            Ok(v) => v,
            Err(e) => {
                log_line("widget.log", &format!("[api] {}", e));
                return None;
            }
        };
        let list = match wrap.get("result") {
            Some(Value::Array(a)) => a.clone(),
            _ => match wrap {
                Value::Array(a) => a,
                _ => Vec::new(),
            },
        };
        let t = list.first()?;
        let artists = t
            .get("artists")
            .and_then(|a| a.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|a| a.get("name").and_then(|n| n.as_str()))
                    .filter(|n| !n.is_empty())
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default();
        let cover = t.get("coverUri").and_then(|c| c.as_str()).map(|uri| {
            let with_scheme = if uri.starts_with("//") {
                format!("https:{}", uri)
            } else if uri.starts_with("http://") || uri.starts_with("https://") {
                uri.to_string()
            } else {
                format!("https://{}", uri)
            };
            with_scheme.replacen("%%", "400x400", 1)
        });
        let data = TrackMeta {
            title: non_empty(t.get("title").and_then(sval)),
            artists,
            album: t
                .get("albums")
                .and_then(|a| a.as_array())
                .and_then(|a| a.first())
                .and_then(|a| a.get("title"))
                .and_then(sval),
            cover,
            duration_ms: t.get("durationMs").and_then(|d| d.as_i64()).unwrap_or(0),
        };
        if self.track_cache.len() > CACHE_MAX {
            self.track_cache.clear();
        }
        self.track_cache.insert(key, (data.clone(), now));
        Some(data)
    }

    /// Список лайкнутых треков (кэш 5 минут).
    pub fn get_liked_ids(&mut self) -> Result<HashSet<String>, String> {
        if self.dead {
            return Err("api отключён (401)".into());
        }
        if let Some(set) = &self.liked_set {
            if now_ms() - self.liked_cache_at < 5 * 60 * 1000 {
                return Ok(set.clone());
            }
        }
        let uid = self.get_uid()?;
        let j = self.get_json(&format!("/users/{}/likes/tracks", uid))?;
        let list = j
            .get("result")
            .and_then(|r| r.get("library"))
            .and_then(|l| l.get("tracks"))
            .and_then(|t| t.as_array())
            .cloned()
            .unwrap_or_default();
        let mut ids = HashSet::new();
        for x in list {
            if let Some(id) = x.get("id").and_then(sval) {
                if !id.is_empty() {
                    ids.insert(id);
                }
            }
        }
        self.liked_set = Some(ids.clone());
        self.liked_cache_at = now_ms();
        Ok(ids)
    }

    /// Поиск трека по названию (для SMTC-источника).
    pub fn find_track(&mut self, title: &str, artists: Option<&str>) -> Option<String> {
        if self.dead || title.is_empty() {
            return None;
        }
        let key = format!("{}|{}", artists.unwrap_or(""), title);
        if let Some((hit, at)) = self.search_cache.get(&key) {
            // положительные результаты кэшируем надолго, отрицательные — на минуту
            if hit.is_some() || now_ms() - *at < 60_000 {
                return hit.clone();
            }
        }
        let query = if let Some(a) = artists.filter(|a| !a.is_empty()) {
            format!("{} {}", a, title)
        } else {
            title.to_string()
        };
        let ep = format!(
            "/search?text={}&type=track&page=0&pageSize=3",
            url_encode(&query)
        );
        let res = match self.get_json(&ep) {
            Ok(j) => {
                let root = j.get("result").unwrap_or(&j);
                root.get("tracks")
                    .and_then(|t| t.get("results"))
                    .and_then(|r| r.as_array())
                    .and_then(|a| a.first())
                    .and_then(|t| t.get("id"))
                    .and_then(sval)
                    .filter(|s| !s.is_empty())
            }
            Err(e) => {
                log_line("widget.log", &format!("[api] поиск: {}", e));
                None
            }
        };
        self.search_cache.insert(key, (res.clone(), now_ms()));
        res
    }

    /// Информация об альбоме (нужны артисты для CDP-источника).
    pub fn get_album(&mut self, id: &str) -> Option<AlbumMeta> {
        if self.dead {
            return None;
        }
        let key = id.to_string();
        let now = now_ms();
        if let Some((data, at)) = self.album_cache.get(&key) {
            if now - *at < CACHE_TTL {
                return Some(data.clone());
            }
        }
        let j = self.get_json(&format!("/albums/{}", url_encode(&key))).ok()?;
        let a = j.get("result").unwrap_or(&j);
        let artists_arr = a.get("artists")?.as_array()?;
        let artists = artists_arr
            .iter()
            .filter_map(|x| x.get("name").and_then(|n| n.as_str()))
            .filter(|n| !n.is_empty())
            .collect::<Vec<_>>()
            .join(", ");
        let data = AlbumMeta {
            title: non_empty(a.get("title").and_then(sval)),
            artists,
            cover: a
                .get("coverUri")
                .and_then(|c| c.as_str())
                .map(|uri| format!("https:{}", uri).replacen("%%", "400x400", 1)),
        };
        if self.album_cache.len() > CACHE_MAX {
            self.album_cache.clear();
        }
        self.album_cache.insert(key, (data.clone(), now));
        Some(data)
    }

    pub fn set_like(&mut self, track_id: &str, liked: bool) -> Result<(), String> {
        if self.dead {
            return Err("api отключён (401)".into());
        }
        let uid = self.get_uid()?;
        let op = if liked { "add-multiple" } else { "remove-multiple" };
        self.post_json(&format!(
            "/users/{}/likes/tracks/{}?track-ids={}",
            uid,
            op,
            url_encode(track_id)
        ))?;
        if let Some(set) = &mut self.liked_set {
            // как в ym-api.js: String(trackId).replace(/\D+$/, '')
            let trimmed = track_id.trim_end_matches(|c: char| !c.is_ascii_digit());
            if liked {
                set.insert(trimmed.to_string());
            } else {
                set.remove(trimmed);
            }
            self.liked_cache_at = now_ms();
        }
        Ok(())
    }
}
