/**
 * Текст песни из Яндекс Музыки.
 *
 * Основной источник (нужен токен виджета): подписанная ручка
 * /tracks/{id}/lyrics. Она возвращает ссылку на файл LRC/TEXT, а не сам
 * текст. Подпись — HMAC-SHA256(trackId + timestamp) ключом Android-клиента;
 * к этому ключу привязан заголовок X-Yandex-Music-Client.
 *
 * Без входа: публичная /tracks/{id}/supplement — текст лежит сразу в ответе,
 * но он есть не у всех треков (решает правообладатель). Если id трека нет,
 * ищем его анонимным поиском по названию и артистам.
 */
const crypto = require('crypto');
const https = require('https');

const API = 'https://api.music.yandex.ru';
const CLIENT = 'YandexMusicAndroid/24023621';
const USER_AGENT = 'Yandex-Music-API';
const SIGN_KEY = 'p93jhgh689SBReK6ghtw62';

const TIMEOUT_MS = 7000;
const CACHE_TTL = 60 * 60 * 1000; // текст песни не меняется — держим час
const FAIL_TTL = 5 * 60 * 1000;   // «не нашли» запоминаем ненадолго
const CACHE_MAX = 200;

// запасной источник, когда в Яндекс Музыке нет синхронного текста
const LRCLIB = 'https://lrclib.net/api';
const ONLINE_CACHE_TTL = 6 * 60 * 60 * 1000;
const ONLINE_FAIL_TTL = 30 * 60 * 1000;
const ONLINE_UA = 'YandexMusicWidget/1.0.0';

function apiHeaders(token) {
  return {
    ...(token ? { Authorization: `OAuth ${token}` } : {}),
    'X-Yandex-Music-Client': CLIENT,
    'User-Agent': USER_AGENT,
  };
}

async function fetchJson(url, headers) {
  const r = await fetch(url, {
    headers,
    signal: AbortSignal.timeout(TIMEOUT_MS),
  });
  if (!r.ok) {
    const e = new Error(`GET ${url.replace(API, '')} -> ${r.status}`);
    e.status = r.status;
    throw e;
  }
  return r.json();
}

// LRCLIB отдаёт ответ chunked, но иногда не присылает завершающий нулевой
// чанк: fetch().json() ждёт EOF и висит до таймаута, хотя JSON уже получен
// целиком. Поэтому читаем поток сами, закрываем сокет сразу после разбора
// и не переиспользуем соединение: так Cloudflare не придерживает следующие
// запросы.
function fetchLrclibJson(url) {
  return new Promise((resolve, reject) => {
    const req = https.get(
      url,
      {
        agent: false,
        timeout: TIMEOUT_MS,
        headers: {
          'User-Agent': ONLINE_UA,
          'Lrclib-Client': ONLINE_UA,
          Accept: 'application/json',
        },
      },
      (res) => {
        const status = res.statusCode || 0;
        if (status !== 200) {
          res.destroy();
          const e = new Error(`GET lrclib -> ${status}`);
          e.status = status;
          reject(e);
          return;
        }
        let text = '';
        res.setEncoding('utf8');
        res.on('data', (chunk) => {
          text += chunk;
          const trimmed = text.trim();
          if (trimmed.endsWith('}') || trimmed.endsWith(']')) {
            try {
              const parsed = JSON.parse(trimmed);
              res.destroy(); // тело уже целиком, ждать закрытия сокета не нужно
              resolve(parsed);
            } catch (_) {
              // JSON ещё не дочитан — продолжаем
            }
          }
        });
        res.on('end', () => {
          try {
            resolve(JSON.parse(text));
          } catch (e) {
            reject(e);
          }
        });
        res.on('error', reject);
      }
    );
    req.on('timeout', () => req.destroy(new Error('lrclib timeout')));
    req.on('error', reject);
  });
}

async function getJson(url, token) {
  return fetchJson(url, apiHeaders(token));
}

async function getText(url) {
  const r = await fetch(url, { signal: AbortSignal.timeout(TIMEOUT_MS) });
  if (!r.ok) throw new Error(`lyrics download -> ${r.status}`);
  return r.text();
}

// подпись запроса текста: к ней привязан CLIENT (Android-клиент)
function signedLyricsUrl(trackId, format) {
  const timeStamp = Math.floor(Date.now() / 1000);
  const sign = crypto
    .createHmac('sha256', SIGN_KEY)
    .update(String(trackId) + timeStamp)
    .digest('base64');
  return (
    API +
    '/tracks/' + encodeURIComponent(trackId) +
    '/lyrics?format=' + format +
    '&timeStamp=' + timeStamp +
    '&sign=' + encodeURIComponent(sign)
  );
}

function cleanText(raw) {
  return String(raw || '')
    .replace(/^\uFEFF/, '')
    .replace(/\r\n?/g, '\n')
    .split('\n')
    .map((line) => line.replace(/[ \t]+$/g, ''))
    .join('\n')
    .replace(/\n{3,}/g, '\n\n')
    .trim();
}

// строки без времени: пустые строки сохраняем как визуальные отступы
function textToLines(text) {
  return text.split('\n').map((line) => ({ timeMs: null, text: line }));
}

/**
 * Разбор LRC: «[00:19.93] текст», в том числе несколько меток у одной строки.
 * Служебные теги [ar:], [ti:] и т.п. пропускаем.
 */
function parseLrc(raw) {
  const out = [];
  const timeRe = /\[(\d{1,3}):(\d{2})(?:[.:](\d{1,3}))?\]/g;
  for (const src of String(raw || '').split(/\r?\n/)) {
    timeRe.lastIndex = 0;
    const marks = [];
    let m;
    while ((m = timeRe.exec(src))) {
      const frac = m[3] ? Number(('0.' + m[3]).padEnd(4, '0')) : 0;
      marks.push(
        ((parseInt(m[1], 10) * 60 + parseInt(m[2], 10)) * 1000) +
          Math.round(frac * 1000)
      );
    }
    if (!marks.length) continue;
    const text = src.replace(timeRe, '').trim();
    if (!text) continue;
    for (const timeMs of marks) out.push({ timeMs, text });
  }
  out.sort((a, b) => a.timeMs - b.timeMs);
  if (!out.length) return null;
  return { lines: out, text: out.map((line) => line.text).join('\n') };
}

// сравнение названий/артистов для анонимного поиска
function norm(value) {
  return String(value || '')
    .toLowerCase()
    .replace(/ё/g, 'е')
    .replace(/\([^)]*\)|\[[^\]]*\]/g, ' ')
    .replace(/[^\p{L}\p{N}]+/gu, ' ')
    .trim();
}

function candidateScore(candidate, want) {
  const wantTitle = norm(want.title);
  const title = norm(candidate.title);
  let score = 0;
  if (title && wantTitle) {
    if (title === wantTitle) score += 6;
    else if (title.startsWith(wantTitle) || wantTitle.startsWith(title)) score += 3;
    else if (title.includes(wantTitle) || wantTitle.includes(title)) score += 1;
    else score -= 4;
  }
  const artistNames = (candidate.artists || []).map((a) => norm(a && a.name));
  const wantNames = String(want.artists || '')
    .split(',')
    .map(norm)
    .filter(Boolean);
  if (wantNames.length && artistNames.length) {
    const hit = wantNames.some((w) =>
      artistNames.some((n) => n && (n === w || n.includes(w) || w.includes(n)))
    );
    if (hit) score += 4;
    else score -= 1;
  }
  if (want.durationMs && candidate.durationMs) {
    if (Math.abs(want.durationMs - candidate.durationMs) < 4000) score += 2;
  }
  return score;
}

class LyricsService {
  constructor(getToken) {
    this.getToken = typeof getToken === 'function' ? getToken : () => null;
    this.cache = new Map(); // key -> { at, ttl, result }
    this.inflight = new Map(); // key -> Promise
    this.gen = 0; // растёт при clear(): старые ответы не пишем в новый кэш
  }

  _key(track) {
    if (!track) return null;
    if (track.trackId) return 'id:' + track.trackId;
    if (track.title) return 'q:' + norm(track.title) + '|' + norm(track.artists);
    return null;
  }

  // вход/выход меняет доступность полных текстов — кэш больше не актуален
  clear() {
    this.cache.clear();
    this.gen++;
  }

  async get(track, force = false) {
    const key = this._key(track);
    if (!key) return { ok: false, reason: 'empty' };
    if (!force) {
      const hit = this.cache.get(key);
      if (hit && Date.now() - hit.at < hit.ttl) return hit.result;
      const pending = this.inflight.get(key);
      if (pending) return pending;
    }
    const gen = this.gen;
    const p = this._load(track)
      .then((result) => {
        if (gen === this.gen) {
          const ttl = result.ok ? CACHE_TTL : FAIL_TTL;
          if (this.cache.size > CACHE_MAX) this.cache.clear();
          this.cache.set(key, { at: Date.now(), ttl, result });
        }
        return result;
      })
      .finally(() => {
        if (this.inflight.get(key) === p) this.inflight.delete(key);
      });
    this.inflight.set(key, p);
    return p;
  }

  async _load(track) {
    let id = track.trackId ? String(track.trackId) : null;
    if (!id) {
      try {
        id = await this._findTrack(track);
      } catch (e) {
        console.error('[lyrics] поиск: ' + e.message);
        return { ok: false, reason: 'error' };
      }
    }
    if (!id) return { ok: false, reason: 'not-found' };

    const token = this.getToken();
    let hadError = false;

    // полный текст (и LRC с временными метками) — только со входом
    if (token) {
      try {
        const lrc = await this._signedLyrics(id, token, 'LRC');
        if (lrc) return lrc;
      } catch (e) {
        if (e.status !== 404) {
          hadError = true;
          console.error('[lyrics] LRC: ' + e.message);
        }
      }
      // LRC не дал текста (нет меток, пустой файл или 404) — пробуем TEXT:
      // сервер иногда отдаёт обычный текст, даже когда просили LRC
      try {
        const text = await this._signedLyrics(id, token, 'TEXT');
        if (text) return text;
      } catch (e) {
        if (e.status !== 404) console.error('[lyrics] TEXT: ' + e.message);
      }
    }

    // публичный резерв: работает без входа и без подписи
    try {
      const pub = await this._supplementLyrics(id, token);
      if (pub) return pub;
    } catch (e) {
      hadError = true;
      console.error('[lyrics] supplement: ' + e.message);
    }
    return { ok: false, reason: hadError ? 'error' : 'not-found' };
  }

  async _signedLyrics(id, token, format) {
    const j = await getJson(signedLyricsUrl(id, format), token);
    const downloadUrl = j && j.result && j.result.downloadUrl;
    if (!downloadUrl) return null;
    const raw = await getText(downloadUrl);
    if (!raw.trim()) return null;
    if (format === 'LRC') {
      const parsed = parseLrc(raw);
      if (parsed) {
        return {
          ok: true,
          text: parsed.text,
          lines: parsed.lines,
          synced: true,
          source: 'yandex',
        };
      }
      // сервер иногда отдаёт обычный текст даже в LRC-режиме
    }
    const text = cleanText(raw);
    if (!text) return null;
    return {
      ok: true,
      text,
      lines: textToLines(text),
      synced: false,
      source: 'yandex',
    };
  }

  async _supplementLyrics(id, token) {
    const ep = '/tracks/' + encodeURIComponent(id) + '/supplement';
    let j;
    try {
      j = await getJson(API + ep, token);
    } catch (e) {
      // протухший токен не должен мешать публичному тексту
      if (e.status !== 401 && e.status !== 403) throw e;
      j = await getJson(API + ep, null);
    }
    const lyrics = j && j.result && j.result.lyrics;
    const text = cleanText(lyrics && (lyrics.fullLyrics || lyrics.lyrics));
    if (!text) return null;
    return {
      ok: true,
      text,
      lines: textToLines(text),
      synced: false,
      source: 'yandex-public',
      language: (lyrics && lyrics.textLanguage) || null,
    };
  }

  async _findTrack(track) {
    if (!track || !track.title) return null;
    const query = [track.artists, track.title].filter(Boolean).join(' ');
    const url =
      API + '/search?text=' + encodeURIComponent(query) +
      '&type=track&page=0&pageSize=5';
    const j = await getJson(url, null);
    const list =
      (j && j.result && j.result.tracks && j.result.tracks.results) || [];
    let best = null;
    for (const candidate of list) {
      const score = candidateScore(candidate, track);
      if (!best || score > best.score) best = { candidate, score };
    }
    // слишком слабое совпадение — лучше «не найдено», чем чужой текст
    if (!best || best.score < 4 || !best.candidate.id) return null;
    return String(best.candidate.id);
  }

  // ------- запасной поиск текста в интернете (LRCLIB) -------

  // без LRC в Яндексе: ищем тот же трек на lrclib.net. Возвращает и
  // синхронный LRC (если он там есть), и обычный текст.
  async getOnline(track, force = false) {
    const key = this._key(track);
    if (!key) return { ok: false, reason: 'empty' };
    const ck = 'online:' + key;
    if (!force) {
      const hit = this.cache.get(ck);
      if (hit && Date.now() - hit.at < hit.ttl) return hit.result;
      const pending = this.inflight.get(ck);
      if (pending) return pending;
    }
    const gen = this.gen;
    const p = this._loadOnline(track)
      .then((result) => {
        if (gen === this.gen) {
          const ttl = result.ok ? ONLINE_CACHE_TTL : ONLINE_FAIL_TTL;
          if (this.cache.size > CACHE_MAX) this.cache.clear();
          this.cache.set(ck, { at: Date.now(), ttl, result });
        }
        return result;
      })
      .finally(() => {
        if (this.inflight.get(ck) === p) this.inflight.delete(ck);
      });
    this.inflight.set(ck, p);
    return p;
  }

  async _loadOnline(track) {
    try {
      const found = await this._searchOnline(track);
      return found || { ok: false, reason: 'not-found' };
    } catch (e) {
      console.error('[lyrics online] ' + e.message);
      return { ok: false, reason: 'error' };
    }
  }

  async _searchOnline(track) {
    if (!track || !track.title) return null;

    // /search у LRCLIB отдаёт очень большой поток и на практике часто
    // обрывается, не дослав конец JSON. /get ищет точное совпадение и
    // отвечает быстро, поэтому перебираем варианты названия/артиста сами.
    // Не больше трёх запросов на трек: у сервиса есть лимит частоты.
    const title = String(track.title).trim();
    const rawArtists = String(track.artists || '').trim();
    if (!title || !rawArtists) return null;
    const firstArtist = rawArtists.split(',')[0].trim() || rawArtists;
    const cleanTitle =
      title
        .replace(/\s*[(\[][^)\]]*[)\]]/g, ' ') // (Remastered), [Live]
        .replace(/\s+(?:feat\.?|ft\.?)\s+.*$/i, ' ')
        .replace(/\s+/g, ' ')
        .trim() || title;

    const candidates = [
      [title, firstArtist],
      [cleanTitle, firstArtist],
      [title, rawArtists],
    ];
    const seen = new Set();
    for (const [t, a] of candidates) {
      const ck = t + '\n' + a;
      if (seen.has(ck)) continue;
      seen.add(ck);
      const row = await this._onlineGet({
        track_name: t,
        artist_name: a,
      });
      const found = row && this._pickOnline(row, track);
      if (found) return found;
    }
    return null;
  }

  async _onlineGet(params) {
    const qs = new URLSearchParams(params).toString();
    try {
      const row = await fetchLrclibJson(LRCLIB + '/get?' + qs);
      return row && !row.error ? row : null;
    } catch (e) {
      if (e.status === 404) return null;
      throw e;
    }
  }

  _pickOnline(row, track) {
    if (!row || row.instrumental) return null;
    if (!row.syncedLyrics && !row.plainLyrics) return null;
    const candidate = {
      title: row.trackName,
      artists: [{ name: row.artistName }],
      durationMs: Math.round((Number(row.duration) || 0) * 1000),
    };
    let score = candidateScore(candidate, track);
    if (row.syncedLyrics) score += 1; // при прочих равных — синхронный
    if (score < 4) return null;
    if (row.syncedLyrics) {
      const parsed = parseLrc(row.syncedLyrics);
      if (parsed) {
        return {
          ok: true,
          text: parsed.text,
          lines: parsed.lines,
          synced: true,
          source: 'lrclib',
        };
      }
    }
    const text = cleanText(row.plainLyrics || '');
    if (text) {
      return {
        ok: true,
        text,
        lines: textToLines(text),
        synced: false,
        source: 'lrclib',
      };
    }
    const parsed = parseLrc(row.syncedLyrics || '');
    if (parsed) {
      return {
        ok: true,
        text: parsed.text,
        lines: parsed.lines,
        synced: true,
        source: 'lrclib',
      };
    }
    return null;
  }
}

module.exports = { LyricsService, parseLrc };
