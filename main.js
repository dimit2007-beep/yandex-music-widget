/**
 * Главный процесс Electron:
 * - компактное окно поверх всех окон
 * - локальное состояние: CDP (интерфейс ЯМ) + Windows SMTC; REST API (лайки, поиск)
 * - OAuth-вход с перехватом токена
 * - трей
 */
// отдельное приложение «Часы» живёт в своём процессе (electron . --clock)
if (process.argv.includes('--clock')) {
  require('./clock-main');
  return; // дальше — только музыкальный виджет
}
const {
  app,
  BrowserWindow,
  Tray,
  Menu,
  ipcMain,
  nativeImage,
  nativeTheme,
  screen,
  safeStorage,
} = require('electron');
app.disableHardwareAcceleration(); // иначе новые окна иногда не получают кадры (GPU-фриз)
const path = require('path');
const fs = require('fs');
const zlib = require('zlib');
const { YMApi } = require('./ym-api');
const { LyricsService } = require('./lyrics');
const { SmtcWatcher, sendMediaKey } = require('./smtc');
const { CdpWatcher, restartYmWithPort, isYmRunning } = require('./cdp');
const { ForegroundWatcher } = require('./foreground');
const { openMenuPopup } = require('./menu-popup');
const { acquireSingleInstance, notifyFirstInstance } = require('./single-instance');

// диагностика падений дочерних процессов Chromium (renderer/gpu)
app.on('child-process-gone', (_e, details) => {
  console.log('!!! child-process-gone: type=' + details.type + ' reason=' + details.reason + ' exit=' + details.exitCode);
});

// Логи в файл + безопасная консоль (EPIPE, если консоль.attach отвалилась)
const logPath = () => path.join(app.getPath('userData'), 'widget.log');

// ротация: лог растёт без ограничений — при старте разросшийся уводим в .old
try {
  if (fs.existsSync(logPath()) && fs.statSync(logPath()).size > 1e6) {
    fs.renameSync(logPath(), logPath() + '.old');
  }
} catch (_) {}

['log', 'error', 'warn'].forEach((k) => {
  const orig = console[k].bind(console);
  console[k] = (...args) => {
    const stamp = new Date().toLocaleTimeString('ru-RU');
    const text = args.map((a) => (typeof a === 'string' ? a : JSON.stringify(a))).join(' ');
    try {
      fs.appendFile(logPath(), stamp + ' ' + text + '\n', () => {});
    } catch (_) {}
    try {
      orig(stamp, ...args);
    } catch (_) {}
  };
});
process.on('uncaughtException', (e) => {
  if (e && (e.code === 'EPIPE' || /EPIPE/i.test(String(e.message || '')))) return;
  console.error('uncaught:', e && (e.stack || e.message) || e);
});

const OAUTH_URL =
  'https://oauth.yandex.ru/authorize?response_type=token&client_id=23cabbbdc6cd418abb4b39c32c41195d';

let win = null;
let oauthWin = null;
let tray = null;
let api = null;
let cdpWatcher = null;
let ymRestartTimer = null;
let quitting = false;
let lyricsWin = null;

const userDir = app.getPath('userData');
const tokenFile = path.join(userDir, 'token.json');
const boundsFile = path.join(userDir, 'window.json');
const lyricsBoundsFile = path.join(userDir, 'lyrics-window.json');
const uiFile = path.join(userDir, 'ui.json');
const lyricsUiFile = path.join(userDir, 'lyrics-ui.json');

// настройки вида: buttons — показывать кнопки плеера, opacity — прозрачность фона плашки (%)
const DEFAULT_UI = { buttons: true, opacity: 25, locked: false, display: 'top' };

function loadUi() {
  try {
    return { ...DEFAULT_UI, ...JSON.parse(fs.readFileSync(uiFile, 'utf8')) };
  } catch (_) {
    return { ...DEFAULT_UI };
  }
}

function saveUi(ui) {
  fs.mkdirSync(userDir, { recursive: true });
  fs.writeFileSync(uiFile, JSON.stringify(ui, null, 2));
}

// у окна текста свои прозрачность, фиксация и поведение без синхронного
// текста — не зависят от плашки
const DEFAULT_LYRICS_UI = { opacity: 25, locked: false, noText: 'search' };

function loadLyricsUi() {
  try {
    return { ...DEFAULT_LYRICS_UI, ...JSON.parse(fs.readFileSync(lyricsUiFile, 'utf8')) };
  } catch (_) {
    return { ...DEFAULT_LYRICS_UI };
  }
}

function saveLyricsUi(ui) {
  fs.mkdirSync(userDir, { recursive: true });
  fs.writeFileSync(lyricsUiFile, JSON.stringify(ui, null, 2));
}

// первый запуск после разделения настроек: берём текущий вид плашки, чтобы
// окно текста не изменилось само; дальше файлы независимы
function ensureLyricsUiFile() {
  try {
    JSON.parse(fs.readFileSync(lyricsUiFile, 'utf8'));
    return;
  } catch (_) {}
  const base = loadUi();
  saveLyricsUi({
    opacity: base.opacity,
    locked: !!base.locked,
    noText: DEFAULT_LYRICS_UI.noText,
  });
}
ensureLyricsUiFile();

// кэш режима показа: loadUi() читает файл с диска, поэтому на каждый
// mousemove/move его дёргать нельзя
let displayMode = loadUi().display || 'top';

// ------- текст песни (отдельное окно) -------
// currentTrack — что играет сейчас (без прогресса), currentPlayback — прогресс
// для подсветки строк; обновляются в deliverState, даже когда окно закрыто,
// чтобы открытие показывало актуальный трек.
let currentTrack = null;
let currentPlayback = {
  progressMs: 0,
  paused: true,
  receivedAt: 0,
  timestampMs: 0,
  durationMs: 0,
  playbackSpeed: 1,
};
let lyricsState = {
  track: null,
  status: 'empty',
  text: null,
  lines: null,
  synced: false,
  reason: null,
  source: null,
  searchedOnline: false,
};
let lyricsKey = null; // для какого трека актуально состояние/загрузка
let lyricsSeq = 0;    // защита от устаревших ответов при быстрой смене треков
let lyricsRev = 0;    // версия состояния: renderer игнорирует устаревшие ответы
let lyricsBoundsTimer = null;
// пользователь открыл окно и не закрывал его вручную. Остаётся true, когда
// окно спрятано автоматически из-за отсутствия синхронного текста.
let lyricsWanted = false;
let lyricsAutoHidden = false;
// трек, который пользователь открыл вручную: в режиме «скрывать» не прячем
// его окно сразу же, иначе пункт меню выглядит как мигание
let lyricsManualKey = null;

// токен нужен для полного текста (подписанная ручка); без него работает
// публичный supplement, но он есть не у всех треков
const lyricsService = new LyricsService(() => (api && !api.dead ? api.token : null));

let oauthResolve = null; // promise токена для окна-инпута

function loadToken() {
  try {
    const data = JSON.parse(fs.readFileSync(tokenFile, 'utf8'));
    if (data.enc) {
      // зашифрованный вид (safeStorage -> DPAPI Windows). Расшифровать не вышло
      // (перенесли профиль и т.п.) — считаем, что токена нет
      if (!safeStorage.isEncryptionAvailable()) return null;
      return safeStorage.decryptString(Buffer.from(data.enc, 'base64')) || null;
    }
    return data.token || null; // старый открытый вид — читаем для совместимости
  } catch (_) {
    return null;
  }
}

function saveToken(token) {
  fs.mkdirSync(userDir, { recursive: true });
  let data;
  try {
    // шифруем средствами Windows (DPAPI): токен привязан к пользователю этого
    // компьютера. Шифрование недоступно — пишем открытый текст, как раньше
    if (safeStorage.isEncryptionAvailable()) {
      data = { v: 1, enc: safeStorage.encryptString(token).toString('base64') };
    } else {
      data = { token };
    }
  } catch (_) {
    data = { token };
  }
  fs.writeFileSync(tokenFile, JSON.stringify(data, null, 2));
}

function loadBounds() {
  try {
    return JSON.parse(fs.readFileSync(boundsFile, 'utf8'));
  } catch (_) {
    return null;
  }
}

// восстановленные границы проверяем по текущим мониторам: после отключения
// монитора окно может остаться за экраном. Центр не на экране — прижимаем
// к ближайшему workArea. Если ничего не разобрали — null (дефолтные размеры)
function fitBounds(b) {
  if (!b || !Number.isFinite(b.x) || !Number.isFinite(b.y) || !b.width || !b.height) return null;
  let displays;
  try {
    displays = screen.getAllDisplays();
  } catch (_) {
    return b;
  }
  if (!displays || !displays.length) return b;
  const areas = displays.map((d) => d.workArea);
  const cx = b.x + b.width / 2;
  const cy = b.y + b.height / 2;
  const inside = areas.find(
    (wa) => cx >= wa.x && cx <= wa.x + wa.width && cy >= wa.y && cy <= wa.y + wa.height
  );
  if (inside) return b;
  const nearest = areas.reduce((best, wa) => {
    const dx = Math.max(wa.x - cx, 0, cx - (wa.x + wa.width));
    const dy = Math.max(wa.y - cy, 0, cy - (wa.y + wa.height));
    const dist = dx * dx + dy * dy;
    return !best || dist < best.dist ? { wa, dist } : best;
  }, null).wa;
  const x = Math.max(nearest.x, Math.min(b.x, nearest.x + nearest.width - b.width));
  const y = Math.max(nearest.y, Math.min(b.y, nearest.y + nearest.height - b.height));
  return { ...b, x, y };
}

function saveBounds() {
  if (!win || win.isDestroyed()) return;
  try {
    fs.writeFileSync(boundsFile, JSON.stringify(win.getBounds()));
  } catch (_) {}
}

// границы окна текста: отдельный файл, восстановление тем же fitBounds
function loadLyricsBounds() {
  try {
    return JSON.parse(fs.readFileSync(lyricsBoundsFile, 'utf8'));
  } catch (_) {
    return null;
  }
}

function saveLyricsBounds() {
  if (!lyricsWin || lyricsWin.isDestroyed()) return;
  try {
    fs.writeFileSync(lyricsBoundsFile, JSON.stringify(lyricsWin.getBounds()));
  } catch (_) {}
}

function pushToRenderer(channel, payload) {
  if (win && !win.isDestroyed()) win.webContents.send(channel, payload);
}

// ---------------- сервисы ----------------

let lastCdpAt = 0;
let lastPushedSampleAt = 0; // receivedAt последнего доставленного в рендерер сэмпла
let lastAlbumHash = null;
let ymAttemptAt = 0;   // последнее вмешательство в ЯМ (kill или запуск)
let ymFailStreak = 0;  // вмешательств подряд без открывшегося порта
let ymFastTries = 0;   // быстрых попыток поднять закрытую ЯМ (старт Windows)

function startServices() {
  if (process.env.YM_NO_SVCS) return; // отладка: без служб (проверка рендера меню)
  stopServices();
  const token = loadToken();
  // REST-обогащение (каноничные имена, артисты, обложка резерва, REST-лайк) —
  // только с токеном. Показ и управление работают и без входа: CDP/SMTC
  // читают состояние, а команды жмут настоящие кнопки в приложении ЯМ.
  api = token ? new YMApi(token) : null;
  // доступность текстов зависит от входа: старые «не найдено» больше не верны
  lyricsService.clear();
  if (lyricsWanted) {
    lyricsKey = null;
    ensureLyrics(true);
  }
  pushToRenderer('yp:auth', { ok: !!token });
  // Ynison (серверный пуш «что играет на устройствах») убран: виджет берёт
  // музыку только с этого ПК — CDP из самого приложения ЯМ + SMTC как резерв
  if (!cdpWatcher) {
    cdpWatcher = new CdpWatcher(onCdpState);
    cdpWatcher.start();
  }
  // гарантируем, что ЯМ запущен с дебажным портом. Первая проверка — сразу
  // (через 3 с, дав отработать первому тику CDP): на старте Windows виджет и
  // ЯМ стартуют одновременно, и ждать первой проверки 30 секунд — долго.
  // Дальше раз в 10 с — вызов дешёвый: при живом CDP он сразу выходит.
  setTimeout(ensureYmDebugPort, 3000);
  ymRestartTimer = setInterval(ensureYmDebugPort, 10000);
}

function stopServices() {
  if (cdpWatcher) {
    cdpWatcher.stop();
    cdpWatcher = null;
  }
  if (ymRestartTimer) {
    clearInterval(ymRestartTimer);
    ymRestartTimer = null;
  }
  api = null;
  lastCdpAt = 0;
  lastPushedSampleAt = 0;
  ymAttemptAt = 0;
  ymFailStreak = 0;
  ymFastTries = 0;
}

// сбор состояния: CDP / SMTC + обогащение через REST
async function deliverState(st, source) {
  let track = null;
  // Лайк из DOM (CDP, aria-pressed) свежее кэша REST (5 минут): если бар дал
  // boolean — верим ему, иначе свежепоставленный сердечко откатывалось бы
  // старым кэшем. REST-кэш — только когда источник лайк не сообщает (SMTC).
  const domLiked = typeof st.liked === 'boolean' ? st.liked : null;
  let liked = domLiked === null ? false : domLiked;
  let trackId = st.trackId || null;
  if (api && trackId) {
    try {
      track = await api.getTrack(trackId);
      if (domLiked === null) {
        const likedIds = await api.getLikedIds().catch(() => null);
        liked = !!(likedIds && likedIds.has(String(trackId)));
      }
    } catch (e) {
      console.error('[api] ' + e.message);
    }
  }
  let artists = (track && track.artists) || st.artists || null;
  // CDP даёт albumId: добираем артистов через REST альбома
  if (!artists && st.albumHref && api) {
    const m = /albumId=(\d+)/.exec(st.albumHref);
    if (m) {
      try {
        const alb = await api.getAlbum(m[1]);
        artists = alb ? alb.artists : null;
      } catch (_) {}
    }
  }
  // CDP не даёт trackId — ищем трек по названию (каноничный title + для лайка)
  if (!trackId && st.title && api) {
    trackId = await api
      .findTrack(st.title, typeof artists === 'string' ? artists : null)
      .catch(() => null);
    if (trackId && !track) {
      track = await api.getTrack(trackId).catch(() => null); // каноничное имя трека
    }
    if (trackId && domLiked === null) {
      const likedIds = await api.getLikedIds().catch(() => null);
      liked = !!(likedIds && likedIds.has(String(trackId)));
    }
  }
  // Засада: бар приложения иногда даёт «Артисты — Трек» одним полем.
  // Если REST-трека нет, но строка начинается с артистов — отрежем префикс.
  let title = (track && track.title) || st.title || null;
  if (!track && title && artists && typeof artists === 'string' && title.startsWith(artists)) {
    title = title.slice(artists.length).replace(/^[\s—–-]+/, '');
  }
  // Обогащение REST-звонками занимает время, тики CDP/SMTC идут внахлёст —
  // параллельные deliverState завершаются не по порядку. Не даём устаревшему
  // сэмплу перезаписать уже доставленный более свежий (иначе часы дёргает назад).
  if (st.receivedAt && st.receivedAt < lastPushedSampleAt) {
    console.log('[state] пропущен устаревший сэмпл (' + source + ')');
    return;
  }
  if (st.receivedAt) lastPushedSampleAt = st.receivedAt;
  const payload = {
    trackId,
    title,
    artists,
    album: (track && track.album) || st.album || null,
    cover: (track && track.cover) || st.cover || null,
    durationMs: (track && track.durationMs) || st.durationMs || 0,
    progressMs: st.progressMs || 0,
    playbackSpeed: st.playbackSpeed || 1,
    timestampMs: st.timestampMs || st.receivedAt,
    receivedAt: st.receivedAt,
    paused: !!st.paused,
    liked,
    source,
  };
  pushToRenderer('yp:state', payload);

  // Запоминаем трек для окна текста (даже если оно закрыто): при открытии
  // покажем актуальную песню, а прогресс поможем подсветке строк.
  currentTrack = {
    trackId: payload.trackId,
    title: payload.title,
    artists: payload.artists,
    album: payload.album,
    cover: payload.cover,
    durationMs: payload.durationMs,
  };
  currentPlayback = {
    progressMs: payload.progressMs,
    paused: payload.paused,
    receivedAt: payload.receivedAt || Date.now(),
    timestampMs: payload.timestampMs || Date.now(),
    durationMs: payload.durationMs,
    playbackSpeed: payload.playbackSpeed,
  };
  if (lyricsWanted) {
    // сначала состояние (новый трек), затем прогресс: иначе синхронизация
    // приходит раньше текста и сбрасывается вместе со сменой трека.
    // lyricsWanted остаётся true, когда окно спрятано автоматически:
    // так мы вовремя покажем его на следующем треке с LRC.
    ensureLyrics();
    pushLyricsSync();
  }
}

// гарантируем, что ЯМ запущена с портом отладки (защищённо от сбоев).
// Различаем два случая по факту: запущена ли ЯМ (tasklist).
//  1) ЯМ запущена БЕЗ порта — её открыли вручную, поднял автозапуск или
//     автообновлятор. Чиним быстро (kill + запуск с портом), пауза между
//     попытками растёт при серии неудач: 0 / 45 / 90 / 180 с, потом 10 мин,
//     чтобы не устроить карусель, если запуск с портом не приживается.
//  2) ЯМ закрыта — запускаем сами, но не навязчиво: пока CDP ни разу не ожил
//     (старт Windows) раз в 60 с, максимум 3 быстрые попытки; дальше раз в
//     10 минут — пользователь мог закрыть ЯМ намеренно, не дёргаем.
async function ensureYmDebugPort() {
  try {
    if (quitting || !cdpWatcher) return;
    if (cdpWatcher.fresh) { ymFailStreak = 0; return; }  // состояние читается — всё живо
    if (cdpWatcher.portUp) { ymFailStreak = 0; return; } // порт есть, ЯМ грузится — не трогать
    const ymRunning = await isYmRunning();
    if (ymRunning) {
      const waits = [0, 45000, 90000, 180000, 600000];
      if (Date.now() - ymAttemptAt < waits[Math.min(ymFailStreak, waits.length - 1)]) return;
    } else {
      const neverOk = !cdpWatcher.lastOkAt;
      if (Date.now() - ymAttemptAt < (neverOk && ymFastTries < 3 ? 60000 : 10 * 60000)) return;
      ymFastTries += 1;
    }
    ymAttemptAt = Date.now();
    ymFailStreak += 1; // сбросится, как только порт откроется и состояние пойдёт
    restartYmWithPort()
      .then((res) => {
        if (res === 'restarted') console.log('[cdp] перезапустил Яндекс Музыку с портом отладки');
        else if (res === 'started') console.log('[cdp] запустил Яндекс Музыку с портом отладки (сама была закрыта)');
        else if (res === 'not-found') console.error('[cdp] Яндекс Музыка не найдена для автозапуска');
      })
      .catch((e) => console.error('[cdp] restart: ' + (e.message || e)));
  } catch (e) {
    console.error('[cdp] restart guard: ' + e.message);
  }
}

async function onCdpState(st) {
  lastCdpAt = Date.now();
  await deliverState(
    {
      trackId: st.trackId || null,
      title: st.title,
      artists: st.artists || null,
      cover: st.cover,
      albumHref: st.albumHref,
      progressMs: st.progressMs,
      durationMs: st.durationMs,
      timestampMs: st.ts,
      receivedAt: st.receivedAt,
      paused: st.paused,
      liked: st.liked,
    },
    'cdp'
  );
}

async function onSmtcState(st) {
  // Пока CDP даёт свежее состояние, SMTC не нужен: в нём нет лайка, а
  // прогресс запаздывает — два источника только дерутся за плашку.
  // CDP ослеп (страница без плеербара, зависший рендер) — SMTC подхватывает.
  if (cdpWatcher && cdpWatcher.fresh) return;
  if (!st) {
    // «ничего не играет»: если CDP давно молчит (ЯМ закрыт) — гасим плашку
    // до «Пока тишина…», а не держим застывший трек
    if (Date.now() - lastCdpAt > 15000) {
      await deliverState({ trackId: null, title: null, paused: true }, 'empty');
    }
    return;
  }
  await deliverState(
    {
      trackId: null,
      title: st.title,
      artists: st.artists,
      album: st.album,
      progressMs: st.progressMs,
      durationMs: st.durationMs,
      timestampMs: st.ts,
      receivedAt: st.receivedAt,
      paused: st.paused,
    },
    'smtc'
  );
}

// ---------------- окно OAuth ----------------

function openLogin() {
  if (oauthWin) {
    oauthWin.focus();
    return;
  }
  oauthWin = new BrowserWindow({
    width: 500,
    height: 720,
    title: 'Вход в Яндекс Музыку',
    autoHideMenuBar: true,
    webPreferences: { nodeIntegration: false, contextIsolation: true },
  });
  oauthWin.removeMenu();
  let done = false;
  const grab = async () => {
    if (done) return;
    try {
      const wc = oauthWin.webContents;
      const url = wc.getURL() || '';
      if (!/^https:\/\/music\.yandex\./.test(url)) return;
      const hash = (await wc.executeJavaScript('location.hash', false)) || '';
      const m = /access_token=([^&\s]+)/.exec(url + hash);
      if (m && m[1]) {
        done = true;
        saveToken(m[1]);
        startServices();
        pushToRenderer('yp:auth', { ok: true });
        if (oauthWin) oauthWin.close();
      }
    } catch (_) {}
  };
  oauthWin.webContents.on('did-navigate', grab);
  oauthWin.webContents.on('did-navigate-in-page', grab);
  oauthWin.on('closed', () => {
    oauthWin = null;
  });
  oauthWin.loadURL(OAUTH_URL);
}

function logout() {
  try { fs.unlinkSync(tokenFile); } catch (_) {}
  stopServices();
  lyricsService.clear();
  if (lyricsWanted) {
    lyricsKey = null;
    ensureLyrics(true);
  }
  pushToRenderer('yp:auth', { ok: false });
}

// ---------------- иконка трей (PNG на лету, без файлов) ----------------

// минимальный PNG-энкодер (RGBA, bit depth 8)
function crc32(buf) {
  let c, crc = 0xffffffff;
  for (let i = 0; i < buf.length; i++) {
    c = (crc ^ buf[i]) & 0xff;
    for (let k = 0; k < 8; k++) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
    crc = (crc >>> 8) ^ c;
  }
  return (crc ^ 0xffffffff) >>> 0;
}
function chunk(type, data) {
  const len = Buffer.alloc(4);
  len.writeUInt32BE(data.length);
  const td = Buffer.concat([Buffer.from(type, 'ascii'), data]);
  const crc = Buffer.alloc(4);
  crc.writeUInt32BE(crc32(td));
  return Buffer.concat([len, td, crc]);
}
function makeTrayIcon() {
  const size = 32;
  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(size, 0);
  ihdr.writeUInt32BE(size, 4);
  ihdr[8] = 8; ihdr[9] = 6; // 8bit, RGBA
  // жёлтая скруглённая плашка с чёрной нотой
  const raw = Buffer.alloc(size * (size * 4 + 1));
  for (let y = 0; y < size; y++) {
    const rowStart = y * (size * 4 + 1);
    raw[rowStart] = 0; // фильтр none
    for (let x = 0; x < size; x++) {
      const p = rowStart + 1 + x * 4;
      const dx = Math.min(x, size - 1 - x);
      const dy = Math.min(y, size - 1 - y);
      const inside = dx + dy >= 5;
      const note = (() => {
        // простая нота: вертикаль у x∈[13,17], головка — круг ниже
        if (y >= 6 && y <= 20 && x >= 13 && x <= 16 && (x !== 13 || y > 8)) return true;
        const cx = 13, cy = 21, r = (x - cx) ** 2 + (y - cy) ** 2;
        return y >= 16 && y <= 24 && r <= 26 && r >= 1;
      })();
      raw[p + 0] = inside ? (note ? 20 : 255) : 0;
      raw[p + 1] = inside ? (note ? 20 : 199) : 0;
      raw[p + 2] = inside ? (note ? 20 : 0) : 0;
      raw[p + 3] = inside ? 255 : 0;
    }
  }
  const png = Buffer.concat([
    Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
    chunk('IHDR', ihdr),
    chunk('IDAT', zlib.deflateSync(raw)),
    chunk('IEND', Buffer.alloc(0)),
  ]);
  return nativeImage.createFromBuffer(png);
}

// ---------------- окно виджета ----------------

function createWindow() {
  const bounds = loadBounds();
  win = new BrowserWindow({
    width: 430,
    height: 118,
    useContentSize: true,
    ...(fitBounds(bounds) || {}),
    minWidth: 300,
    minHeight: 96,
    frame: false,
    resizable: true,
    alwaysOnTop: true,
    skipTaskbar: true,
    transparent: true,
    hasShadow: false,
    focusable: false, // клик по виджету не крадёт фокус у активного приложения
    title: 'Яндекс Музыка',
    webPreferences: {
      preload: path.join(__dirname, 'preload.js'),
      contextIsolation: true,
      nodeIntegration: false,
      sandbox: false,
    },
  });
  win.setAlwaysOnTop(true, 'screen-saver');
  win.loadFile('index.html');
  // размер и позиция сохраняются debounce'ом (важно при жёстком рестарте виджета)
  let boundsTimer = null;
  const saveBoundsSoon = () => {
    clearTimeout(boundsTimer);
    boundsTimer = setTimeout(saveBounds, 500);
  };
  win.on('resize', saveBoundsSoon);
  win.on('move', saveBoundsSoon);
  win.on('close', saveBounds);
  win.applyUi = (ui) => {
    if (win.isDestroyed()) return;
    win.setMovable(!ui.locked);      // фиксируем перетаскивание окна
    win.setResizable(!ui.locked);    // и изменение размера тоже, раз «зафиксировано»
  };
  win.applyUi(loadUi()); // применить сохранённую фиксацию сразу
  win.webContents.on('did-finish-load', () => {
    pushToRenderer('yp:ui', loadUi()); // применить сохранённый вид
    // и актуальный режим стол/окна: событие от FG-смотрителя могло прийти
    // раньше, чем страница загрузилась и подписалась — тогда оно терялось
    pushToRenderer('yp:fgmode', fgNow);
  });
  // ПКМ по виджету — popup-меню у курсора (renderer шлёт координаты)
  // (сам renderer вызывает 'ym:openMenu'; см. IPC-секцию)
}

// ---------------- окно текста песни ----------------

function currentToken() {
  return api && !api.dead && api.token ? api.token : null;
}

function lyricsIsOpen() {
  return !!(lyricsWin && !lyricsWin.isDestroyed() && lyricsWin.isVisible());
}

function lyricsKeyOf(track) {
  if (!track || !track.title) return null;
  return track.trackId
    ? 'id:' + track.trackId
    : 'q:' + String(track.title).toLowerCase() + '|' + String(track.artists || '').toLowerCase();
}

function lyricsTrackOf(track) {
  if (!track || !track.title) return null;
  return {
    trackId: track.trackId || null,
    title: track.title,
    artists: track.artists || null,
    album: track.album || null,
    cover: track.cover || null,
    durationMs: track.durationMs || 0,
  };
}

function pushLyricsState() {
  if (!lyricsWin || lyricsWin.isDestroyed()) return;
  lyricsWin.webContents.send('lyrics:data', {
    ...lyricsState,
    rev: ++lyricsRev,
    authorized: !!currentToken(),
    noText: loadLyricsUi().noText,
  });
}

function pushLyricsSync() {
  if (!lyricsWin || lyricsWin.isDestroyed()) return;
  lyricsWin.webContents.send('lyrics:sync', {
    progressMs: currentPlayback.progressMs,
    paused: currentPlayback.paused,
    receivedAt: currentPlayback.receivedAt,
    timestampMs: currentPlayback.timestampMs,
    durationMs: currentPlayback.durationMs,
    playbackSpeed: currentPlayback.playbackSpeed,
  });
}

// вид и клик-сквозь — те же правила, что у плашки: на рабочем столе окно
// интерактивно, при активном чужом приложении клики проходят сквозь него
function pushLyricsUi() {
  if (!lyricsWin || lyricsWin.isDestroyed()) return;
  lyricsWin.webContents.send('lyrics:ui', loadLyricsUi());
}

// прозрачность/фиксация/поведение без текста только окна текста (у плашки свои)
function applyLyricsUi(patch) {
  const before = loadLyricsUi();
  const ui = { ...before, ...patch };
  saveLyricsUi(ui);
  if (!lyricsWin || lyricsWin.isDestroyed()) return;
  if (lyricsWin.applyUi) lyricsWin.applyUi(ui);
  pushLyricsUi();

  // настройка «если нет синхронного текста» должна сработать сразу,
  // не дожидаясь смены трека
  if (patch && patch.noText && patch.noText !== before.noText && lyricsWanted) {
    const synced = lyricsState.status === 'ready' && lyricsState.synced;
    if (!synced) {
      if (ui.noText === 'hide') {
        if (
          lyricsState.status === 'none' ||
          (lyricsState.status === 'ready' && !lyricsState.synced)
        ) {
          lyricsState = {
            ...lyricsState,
            status: 'none',
            text: null,
            lines: null,
            synced: false,
            reason: 'not-synced',
            source: null,
            searchedOnline: false,
          };
          pushLyricsState();
          if (lyricsIsOpen()) hideLyricsWindow(true);
        } else {
          lyricsKey = null;
          ensureLyrics(true);
        }
      } else {
        if (lyricsAutoHidden) {
          lyricsAutoHidden = false;
          showLyricsInactive();
        }
        lyricsKey = null;
        ensureLyrics(true);
      }
    }
  }
}

function pushLyricsFg() {
  if (!lyricsWin || lyricsWin.isDestroyed()) return;
  lyricsWin.webContents.send('lyrics:fgmode', fgNow);
}

// состояние галочки в трее (меню пересобирается при открытии/закрытии)
function notifyLyricsOpen() {
  if (tray) tray.setContextMenu(buildTrayMenu());
}

function defaultLyricsBounds() {
  const fallback = { x: 100, y: 100, width: 470, height: 118 };
  const wb = win && !win.isDestroyed() ? win.getBounds() : fallback;
  let area;
  try {
    area = screen.getDisplayMatching(wb).workArea;
  } catch (_) {
    area = screen.getPrimaryDisplay().workArea;
  }
  const width = Math.max(260, Math.min(360, area.width - 24));
  const height = Math.max(220, Math.min(480, area.height - 24));
  // справа от плашки; нет места — слева
  let x = wb.x + wb.width + 12;
  if (x + width > area.x + area.width) x = wb.x - width - 12;
  x = Math.max(area.x + 10, Math.min(x, area.x + area.width - width - 10));
  const y = Math.max(area.y + 10, Math.min(wb.y, area.y + area.height - height - 10));
  return { x: Math.round(x), y: Math.round(y), width: Math.round(width), height: Math.round(height) };
}

function createLyricsWindow() {
  const bounds = fitBounds(loadLyricsBounds()) || defaultLyricsBounds();
  const lyricsUi = loadLyricsUi();
  lyricsWin = new BrowserWindow({
    ...bounds,
    useContentSize: true,
    minWidth: 280,
    minHeight: 220,
    frame: false,
    transparent: true,
    hasShadow: false,
    resizable: !lyricsUi.locked,
    alwaysOnTop: displayMode !== 'desktop',
    skipTaskbar: true,
    focusable: false, // клик по тексту не крадёт фокус у активного приложения
    show: false,
    backgroundColor: '#00000000',
    title: 'Текст песни',
    // owned-окно: Windows не показывает его отдельной кнопкой на панели
    // задач. skipTaskbar/focusable в Electron 33 этого не гарантируют —
    // после setFocusable(true) кнопка «Текст песни» возвращается.
    parent: win || undefined,
    webPreferences: {
      preload: path.join(__dirname, 'preload-lyrics.js'),
      contextIsolation: true,
      nodeIntegration: false,
      sandbox: false,
      backgroundThrottling: false,
    },
  });
  lyricsWin.setAlwaysOnTop(displayMode !== 'desktop', 'screen-saver');
  // «Зафиксировать положение» окна текста выключает и перетаскивание,
  // и изменение размера (своя настройка, не общая с плашкой)
  lyricsWin.applyUi = (ui) => {
    if (!lyricsWin || lyricsWin.isDestroyed()) return;
    lyricsWin.setMovable(!ui.locked);
    lyricsWin.setResizable(!ui.locked);
  };
  lyricsWin.applyUi(lyricsUi);
  // страховка: даже если Windows/Chromium всё же начнёт resize, при
  // зафиксированном положении не даём изменить размер
  lyricsWin.on('will-resize', (e) => {
    if (loadLyricsUi().locked) e.preventDefault();
  });
  lyricsWin.loadFile('lyrics.html');

  const saveSoon = () => {
    clearTimeout(lyricsBoundsTimer);
    lyricsBoundsTimer = setTimeout(saveLyricsBounds, 500);
  };
  lyricsWin.on('resize', saveSoon);
  lyricsWin.on('move', saveSoon);
  lyricsWin.on('close', saveLyricsBounds);
  lyricsWin.on('show', () => {
    notifyLyricsOpen();
    ensureLyrics();
    pushLyricsUi();
    pushLyricsFg();
    pushLyricsSync();
    pushLyricsState();
  });
  lyricsWin.on('hide', notifyLyricsOpen);
  lyricsWin.on('closed', () => {
    lyricsWin = null;
    lyricsWanted = false;
    lyricsAutoHidden = false;
    lyricsManualKey = null;
    notifyLyricsOpen();
  });
  lyricsWin.webContents.on('did-finish-load', () => {
    pushLyricsUi(); // сохранённая прозрачность/фиксация
    pushLyricsFg(); // режим мог смениться, пока страница загружалась
  });
  lyricsWin.once('ready-to-show', () => {
    if (!lyricsWin || lyricsWin.isDestroyed()) return;
    // не забираем фокус у приложения, в котором работает пользователь
    showLyricsInactive();
  });
}

// auto=true — окно спрятано само из-за отсутствия синхронного текста:
// пользователь его не закрывал, поэтому на следующем треке с LRC покажем снова
function hideLyricsWindow(auto = false) {
  if (!lyricsWin || lyricsWin.isDestroyed()) return;
  if (auto) {
    lyricsAutoHidden = true;
  } else {
    lyricsWanted = false;
    lyricsAutoHidden = false;
    lyricsManualKey = null;
  }
  // пока окно скрыто, оно не должно участвовать в передаче фокуса после
  // закрытия меню (иначе повторное открытие активирует его)
  lyricsWin.setFocusable(false);
  lyricsWin.blur();
  lyricsWin.hide();
}

// показать, не забирая фокус у активного приложения: окно всё время
// нефокусируемое (как плашка), поэтому клик по тексту его не активирует
function showLyricsInactive() {
  if (!lyricsWin || lyricsWin.isDestroyed()) return;
  lyricsWin.setFocusable(false);
  lyricsWin.showInactive();
}

function toggleLyricsWindow() {
  if (lyricsIsOpen()) {
    hideLyricsWindow();
    return;
  }
  // ручное открытие: даже если трек без LRC, показываем окно с состоянием,
  // пока пользователь сам его не закроет или не сменится трек
  lyricsWanted = true;
  lyricsAutoHidden = false;
  lyricsManualKey = lyricsKeyOf(currentTrack);
  if (!lyricsWin || lyricsWin.isDestroyed()) {
    createLyricsWindow();
    return;
  }
  showLyricsInactive();
}

// обновить/загрузить текст для текущего трека. force — перезапросить (кнопка
// «Попробовать снова»), иначе состояние переиспользуется до смены трека.
function ensureLyrics(force = false) {
  if (!lyricsWin || lyricsWin.isDestroyed()) return;
  const track = currentTrack;
  const key = lyricsKeyOf(track);
  const mode = loadLyricsUi().noText === 'hide' ? 'hide' : 'search';
  // ручной показ действует только для того трека, на котором открыли окно
  if (lyricsManualKey && key !== lyricsManualKey) lyricsManualKey = null;

  if (!key) {
    if (lyricsKey !== null || lyricsState.status !== 'empty') {
      lyricsKey = null;
      lyricsSeq++;
      lyricsState = {
        track: null,
        status: 'empty',
        text: null,
        lines: null,
        synced: false,
        reason: null,
        source: null,
        searchedOnline: false,
      };
      pushLyricsState();
    }
    return;
  }
  if (!force && key === lyricsKey) return;

  lyricsKey = key;
  const seq = ++lyricsSeq;
  const tr = lyricsTrackOf(track);
  lyricsState = {
    track: tr,
    status: 'loading',
    text: null,
    lines: null,
    synced: false,
    reason: null,
    source: null,
    searchedOnline: false,
  };
  pushLyricsState();

  // окно было спрятано автоматически — показываем снова, как только
  // появился синхронный текст (или результат интернет-поиска)
  const showIfAutoHidden = () => {
    if (!lyricsAutoHidden) return;
    lyricsAutoHidden = false;
    showLyricsInactive();
    pushLyricsSync();
  };

  const setError = () => {
    lyricsState = {
      track: tr,
      status: 'error',
      text: null,
      lines: null,
      synced: false,
      reason: 'error',
      source: null,
      searchedOnline: false,
    };
    pushLyricsState();
  };

  // в Яндексе только обычный текст без меток времени — для настройки это
  // «текста нет»: либо прячем окно, либо ищем на стороннем сервисе
  const handleNoSync = () => {
    if (mode === 'hide') {
      lyricsState = {
        track: tr,
        status: 'none',
        text: null,
        lines: null,
        synced: false,
        reason: 'not-synced',
        source: null,
        searchedOnline: false,
      };
      pushLyricsState();
      if (lyricsWanted && lyricsManualKey !== key) hideLyricsWindow(true);
      return;
    }

    lyricsState = {
      track: tr,
      status: 'searching',
      text: null,
      lines: null,
      synced: false,
      reason: null,
      source: null,
      searchedOnline: true,
    };
    pushLyricsState();
    showIfAutoHidden();

    lyricsService
      .getOnline(track, force)
      .then((on) => {
        if (seq !== lyricsSeq) return;
        const ok = !!(on && on.ok && on.text);
        if (ok) {
          lyricsState = {
            track: tr,
            status: 'ready',
            text: on.text,
            lines: Array.isArray(on.lines) ? on.lines : null,
            synced: !!on.synced,
            reason: null,
            source: on.source || 'lrclib',
            searchedOnline: true,
          };
        } else {
          lyricsState = {
            track: tr,
            status: on && on.reason === 'error' ? 'error' : 'none',
            text: null,
            lines: null,
            synced: false,
            reason: (on && on.reason) || 'not-found',
            source: null,
            searchedOnline: true,
          };
        }
        pushLyricsState();
        showIfAutoHidden();
      })
      .catch((e) => {
        if (seq !== lyricsSeq) return;
        console.error('[lyrics online] ' + (e.message || e));
        setError();
        showIfAutoHidden();
      });
  };

  lyricsService
    .get(track, force)
    .then((res) => {
      if (seq !== lyricsSeq) return; // трек уже сменился
      const ok = !!(res && res.ok && res.text);
      const synced = !!(ok && res.synced && Array.isArray(res.lines) && res.lines.length);
      if (!ok) {
        if (res && res.reason === 'error') {
          setError();
        } else {
          handleNoSync();
        }
        return;
      }
      if (synced) {
        lyricsState = {
          track: tr,
          status: 'ready',
          text: res.text,
          lines: res.lines,
          synced: true,
          reason: null,
          source: res.source || null,
          searchedOnline: false,
        };
        pushLyricsState();
        showIfAutoHidden();
        return;
      }
      handleNoSync();
    })
    .catch((e) => {
      if (seq !== lyricsSeq) return;
      console.error('[lyrics] ' + (e.message || e));
      setError();
    });
}

// пункты ПКМ-меню виджета для popup-окна
function buildMusicMenuItems(ui, authorized) {
  const OPACITIES = [0, 5, 10, 25, 40, 60, 80, 100];
  const items = [
    { id: 'toggle', label: 'Показать/скрыть' },
    { type: 'sep' },
    { id: 'buttons', label: 'Показывать кнопки', checked: !!ui.buttons },
    { id: 'lyrics', label: 'Текст песни', checked: lyricsIsOpen() },
    {
      id: 'opacity',
      label: 'Прозрачность фона',
      items: OPACITIES.map((v) => ({
        id: 'opacity-' + v,
        label: v >= 100 ? 'Непрозрачный (100%)' : v === 0 ? 'Полностью прозрачный (0%)' : `Дымка ${v}%`,
        checked: ui.opacity === v,
      })),
    },
    {
      id: 'display-desktop',
      label: 'Только рабочий стол',
      checked: ui.display === 'desktop',
    },
    { id: 'lock', label: 'Зафиксировать положение', checked: !!ui.locked },
    { type: 'sep' },
    { id: 'restart', label: 'Перезапустить виджет' },
    ...(authorized
      ? [{ id: 'logout', label: 'Сбросить токен (выйти)' }]
      : [{ id: 'login', label: 'Вход через Яндекс…' }]),
    { type: 'sep' },
    { id: 'quit', label: 'Закрыть виджет' },
  ];
  return items;
}

function onMusicMenuPick(id) {
  if (id === 'toggle') return toggleWin();
  if (id === 'buttons') return applyUi({ buttons: !loadUi().buttons });
  if (id === 'lyrics') return toggleLyricsWindow();
  if (id === 'lock') return applyUi({ locked: !loadUi().locked });
  if (id === 'restart') return restartWidgetNow();
  if (id === 'login') return openLogin();
  if (id === 'logout') return logout();
  if (id === 'quit') {
    quitting = true;
    app.quit();
    return;
  }
  const m = /^opacity-(\d+)$/.exec(id);
  if (m) return applyUi({ opacity: Number(m[1]) });
  // «Только рабочий стол» — переключатель: галочка стоит = показываем и поверх окон
  if (id === 'display-desktop') {
    return applyUi({ display: loadUi().display === 'desktop' ? 'top' : 'desktop' });
  }
}

// компактное ПКМ-меню самого окна текста
function buildLyricsMenuItems() {
  const ui = loadLyricsUi();
  const OPACITIES = [0, 5, 10, 25, 40, 60, 80, 100];
  return [
    { id: 'lock', label: 'Зафиксировать положение', checked: !!ui.locked },
    {
      id: 'opacity',
      label: 'Прозрачность фона',
      items: OPACITIES.map((v) => ({
        id: 'opacity-' + v,
        label: v >= 100 ? 'Непрозрачный (100%)' : v === 0 ? 'Полностью прозрачный (0%)' : `Дымка ${v}%`,
        checked: ui.opacity === v,
      })),
    },
    {
      id: 'notext',
      label: 'Если нет синхронного текста',
      items: [
        {
          id: 'notext-search',
          label: 'Искать текст в интернете',
          checked: ui.noText !== 'hide',
        },
        {
          id: 'notext-hide',
          label: 'Скрывать окно',
          checked: ui.noText === 'hide',
        },
      ],
    },
    { type: 'sep' },
    { id: 'close', label: 'Закрыть' },
  ];
}

function onLyricsMenuPick(id) {
  if (id === 'close') return hideLyricsWindow();
  if (id === 'lock') return applyLyricsUi({ locked: !loadLyricsUi().locked });
  if (id === 'notext-hide') return applyLyricsUi({ noText: 'hide' });
  if (id === 'notext-search') return applyLyricsUi({ noText: 'search' });
  const m = /^opacity-(\d+)$/.exec(id);
  if (m) return applyLyricsUi({ opacity: Number(m[1]) });
}

// меню поверх нефокусируемого окна: на время открытия делаем окно фокусируемым,
// иначе меню не захватывает клики и не закрывается кликом в сторону
function popupOn(wnd, menu) {
  try { wnd.setFocusable(true); } catch (_) {}
  menu.popup({ window: wnd });
  menu.once('menu-will-close', () => {
    try { wnd.setFocusable(false); } catch (_) {}
  });
}

// «Режим показа»: 'top' — всегда поверх приложений; 'desktop' — плашка живёт
// в общем слое окон, как виджет рабочего стола: видна над обоями, а любое
// наехавшее окно — активное или нет — накрывает её штатно, силами самой
// Windows. Поэтому перекрытие всегда плавное и точное: без «дырок», опроса
// и пересчётов — ровно как окна перекрывают друг друга
let fgNow = 'window';   // что сейчас активно (от ForegroundWatcher) — для клик-сквози
let userHidden = false; // пользователь сам скрыл виджет («Показать/скрыть»)

function applyDisplayMode() {
  if (!win || win.isDestroyed()) return;
  const mode = displayMode;
  const desktop = mode === 'desktop' && !userHidden;
  // 'desktop': окно не topmost — перекрытие делает сама Windows;
  // 'top': снова поверх всех окон
  if (desktop && win.isAlwaysOnTop()) win.setAlwaysOnTop(false);
  if (!desktop && !win.isAlwaysOnTop()) win.setAlwaysOnTop(true, 'screen-saver');
  // окно текста живёт по тому же режиму показа
  if (lyricsWin && !lyricsWin.isDestroyed()) {
    if (mode === 'desktop') {
      if (lyricsWin.isAlwaysOnTop()) lyricsWin.setAlwaysOnTop(false);
    } else if (!lyricsWin.isAlwaysOnTop()) {
      lyricsWin.setAlwaysOnTop(true, 'screen-saver');
    }
  }
  if (userHidden) {
    if (win.isVisible()) win.hide();
    return;
  }
  if (!win.isVisible()) { console.log('[disp] show (mode=' + mode + ')'); win.showInactive(); }
}

// поднять окно наверх его зоны. moveTop/HWND_TOP для нашего окна (no-activate,
// toolwindow) не срабатывает — проверено тестом; надёжно работает трюк
// «мгновение topmost, затем не-topmost»: окно оказывается на самом верху
// normal-банды, над соседними окнами, как при клике на обычное окно
function raiseWindow() {
  if (!win || win.isDestroyed()) return;
  win.setAlwaysOnTop(true, 'screen-saver');
  if (displayMode === 'desktop' && !userHidden) win.setAlwaysOnTop(false);
}

// то же для окна текста: взялись за него в режиме «рабочий стол» — поднять
// над соседними normal-окнами
function raiseLyricsWindow() {
  if (!lyricsWin || lyricsWin.isDestroyed()) return;
  lyricsWin.setAlwaysOnTop(true, 'screen-saver');
  if (displayMode === 'desktop') lyricsWin.setAlwaysOnTop(false);
}

function applyUi(patch) {
  console.log('[applyUi] patch=' + JSON.stringify(patch));
  const ui = { ...loadUi(), ...patch };
  saveUi(ui);
  displayMode = ui.display || 'top';
  if (patch && patch.display) userHidden = false; // сменили режим — показываем по нему
  if (tray) tray.setContextMenu(buildTrayMenu());
  if (win && win.applyUi) win.applyUi(ui);
  pushToRenderer('yp:ui', ui);
  applyDisplayMode();
}

// перезапуск виджета: прямой detached-спавн нового экземпляра electron.
// (app.relaunch передаёт аргументы с чужим cwd и падает; запуск через
// detached powershell не выживает, когда родитель сразу выходит из app.quit —
// проверено тестом: прямой спавн переживает, powershell-прослойка умирает)
function restartWidgetNow() {
  quitting = true;
  const { spawn } = require('child_process');
  const child = spawn(process.execPath, [__dirname], {
    detached: true,
    stdio: 'ignore',
    windowsHide: true,
  });
  child.on('error', (e) => console.error('[restart] spawn error: ' + (e.stack || e.message)));
  child.unref();
  app.quit();
}

// принудительный перезапуск ЯМ из меню (с портом отладки; поднимает, если закрыта)
function restartYmNow() {
  lastCdpAt = 0; // источник временно недоступен — переходим на резерв
  restartYmWithPort(true)
    .then((res) => {
      if (res === 'restarted') console.log('[cdp] перезапустил Яндекс Музыку (manual)');
      else if (res === 'started') console.log('[cdp] запустил Яндекс Музыку (manual, сама была закрыта)');
      else if (res === 'not-found') console.error('[cdp] restart ЯМ (manual): exe не найден');
    })
    .catch((e) => console.error('[cdp] restart ЯМ (manual): ' + (e.message || e)));
}

function buildTrayMenu() {
  const ui = loadUi();
  const authorized = !!loadToken();
  const OPACITIES = [0, 5, 10, 25, 40, 60, 80, 100];
  return Menu.buildFromTemplate([
    { label: 'Показать/скрыть', click: toggleWin },
    { type: 'separator' },
    {
      label: 'Кнопки управления',
      submenu: [
        { label: 'Показывать кнопки', type: 'radio', checked: !!ui.buttons, click: () => applyUi({ buttons: true }) },
        { label: 'Без кнопок (только трек)', type: 'radio', checked: !ui.buttons, click: () => applyUi({ buttons: false }) },
      ],
    },
    {
      label: 'Текст песни',
      type: 'checkbox',
      checked: lyricsIsOpen(),
      click: toggleLyricsWindow,
    },
    {
      label: 'Прозрачность фона',
      submenu: OPACITIES.map((v) => ({
        label: v >= 100 ? 'Непрозрачный (100%)' : v === 0 ? 'Полностью прозрачный (0%)' : `Дымка ${v}%`,
        type: 'checkbox',
        checked: ui.opacity === v,
        click: () => applyUi({ opacity: v }),
      })),
    },
    {
      label: 'Только рабочий стол',
      type: 'checkbox',
      checked: ui.display === 'desktop',
      click: () => applyUi({ display: ui.display === 'desktop' ? 'top' : 'desktop' }),
    },
    {
      label: 'Зафиксировать положение',
      type: 'checkbox',
      checked: !!ui.locked,
      click: () => applyUi({ locked: !loadUi().locked }),
    },
    { type: 'separator' },
    { label: 'Перезапустить виджет', click: restartWidgetNow },
    ...(authorized
      ? [{ label: 'Сбросить токен (выйти)', click: logout }]
      : [{ label: 'Вход через Яндекс…', click: openLogin }]),
    { type: 'separator' },
    { label: 'Закрыть виджет', click: () => { quitting = true; app.quit(); } },
  ]);
}

function createTray() {
  if (tray) return;
  tray = new Tray(makeTrayIcon());
  tray.setToolTip('Яндекс Музыка · виджет');
  tray.setContextMenu(buildTrayMenu());
  tray.on('click', toggleWin);
}

function toggleWin() {
  if (!win) return;
  console.log('[toggle] isVisible=' + win.isVisible() + ' userHidden=' + userHidden + ' fg=' + fgNow);
  if (win.isVisible()) {
    userHidden = true; // сам скрыл — автопоказ режима не перебивает
    win.hide();
  } else {
    userHidden = false;
    win.show();
    applyDisplayMode();
    raiseWindow(); // подняться над соседними в общем слое (режим «desktop»)
  }
}

// ---------------- IPC ----------------

// текущие настройки вида (кнопки/прозрачность)
ipcMain.handle('ui:getUi', () => loadUi());

// клик-сквозь окна виджета: true = пропускать клики (кроме наведения на кнопки)
ipcMain.handle('ui:ignoreMouse', (_e, v) => {
  if (win && !win.isDestroyed()) win.setIgnoreMouseEvents(!!v, { forward: true });
});

// пункты ПКМ-меню (меню теперь рисует сам renderer, а тут исполнение)
ipcMain.handle('ym:applyUi', (_e, patch) => applyUi(patch));
ipcMain.handle('ym:toggleWin', () => toggleWin());
ipcMain.handle('ym:restartYm', () => restartYmNow());
ipcMain.handle('ym:logout', () => logout());
ipcMain.handle('ym:quit', () => { quitting = true; app.quit(); });

// ПКМ: popup-меню у курсора (закрывается любым кликом снаружи)
ipcMain.handle('ym:openMenu', async (_e, x, y) => {
  if (!win || win.isDestroyed()) return;
  openMenuPopup({
    x: Number(x),
    y: Number(y),
    payload: { items: buildMusicMenuItems(loadUi(), !!loadToken()) },
    onPick: onMusicMenuPick,
    onClose: () => {},
  });
});

// ------- окно текста песни -------

function fromLyricsWindow(e) {
  return !!(lyricsWin && !lyricsWin.isDestroyed() && e.sender === lyricsWin.webContents);
}

// renderer окна текста загрузился: отдаём актуальное состояние. Загрузку
// запускает событие 'show' окна, поэтому здесь её не дублируем — иначе
// ответ мог бы прийти позже уже готового текста и перерисовать «Ищу текст…».
ipcMain.handle('lyrics:ready', (e) => {
  if (!fromLyricsWindow(e)) return null;
  const snapshot = {
    ...lyricsState,
    rev: lyricsRev,
    authorized: !!currentToken(),
    ui: loadLyricsUi(), // свои прозрачность/фиксация окна текста
    fg: fgNow,
  };
  pushLyricsSync(); // кадр от 'show' мог прийти до подписки renderer'а
  return snapshot;
});

// «Попробовать снова»: сбросить кэш и перезапросить текст
ipcMain.handle('lyrics:retry', (e) => {
  if (!fromLyricsWindow(e)) return false;
  lyricsKey = null;
  ensureLyrics(true);
  pushLyricsSync();
  return true;
});

ipcMain.handle('lyrics:close', (e) => {
  if (fromLyricsWindow(e)) hideLyricsWindow();
});

// клик-сквозь: на рабочем столе окно интерактивно, над чужим приложением —
// полностью прозрачно для мыши (как плашка, но без кнопок)
ipcMain.handle('lyrics:ignoreMouse', (e, v) => {
  if (fromLyricsWindow(e)) lyricsWin.setIgnoreMouseEvents(!!v, { forward: true });
});

// ПКМ по окну текста — своё компактное popup-меню
ipcMain.handle('lyrics:openMenu', (e, x, y) => {
  if (!fromLyricsWindow(e) || !lyricsWin.isVisible()) return false;
  const px = Number(x);
  const py = Number(y);
  if (!Number.isFinite(px) || !Number.isFinite(py)) return false;
  openMenuPopup({
    x: px,
    y: py,
    payload: { items: buildLyricsMenuItems() },
    onPick: onLyricsMenuPick,
    onClose: () => {},
  });
  return true;
});

// ручное перетаскивание окна текста (drag-области глотали ПКМ)
ipcMain.handle('lyrics:getPosition', (e) => {
  if (!fromLyricsWindow(e)) return null;
  return lyricsWin.getPosition();
});
ipcMain.handle('lyrics:raise', (e) => {
  if (fromLyricsWindow(e)) raiseLyricsWindow();
});
ipcMain.on('lyrics:moveTo', (e, x, y) => {
  if (!fromLyricsWindow(e)) return;
  if (loadLyricsUi().locked) return; // зафиксировано — не двигаем
  const nx = Math.round(Number(x));
  const ny = Math.round(Number(y));
  if (!Number.isFinite(nx) || !Number.isFinite(ny)) return;
  lyricsWin.setPosition(nx, ny, false);
});

// ручное перетаскивание
ipcMain.handle('ym:getPosition', () => {
  if (!win || win.isDestroyed()) return null;
  return win.getPosition();
});
// взятись за плашку — подняться над соседними в общем слое окон (режим «desktop»),
// как у обычного окна: клик выводит его наверх
ipcMain.handle('ym:raise', () => {
  if (win && !win.isDestroyed()) raiseWindow();
});
ipcMain.on('ym:moveTo', (_e, x, y) => {
  if (!win || win.isDestroyed()) return;
  if (loadUi().locked) return; // зафиксировано — не двигаем
  const nx = Math.round(Number(x));
  const ny = Math.round(Number(y));
  if (!Number.isFinite(nx) || !Number.isFinite(ny)) return;
  win.setPosition(nx, ny, false);
});

// управление: CDP (клики в приложении), затем системные media-клавиши
let ctlCtl;
function chooseCtl() {
  if (cdpWatcher && cdpWatcher.fresh && Date.now() - lastCdpAt < 30000) return 'cdp';
  return 'keys';
}

ipcMain.handle('ctl:pause', async () => {
  const c = chooseCtl();
  if (c === 'cdp') return cdpWatcher.playPause();
  sendMediaKey('playPause');
});
ipcMain.handle('ctl:play', async () => {
  const c = chooseCtl();
  if (c === 'cdp') return cdpWatcher.playPause();
  sendMediaKey('playPause');
});
ipcMain.handle('ctl:next', async () => {
  const c = chooseCtl();
  if (c === 'cdp') return cdpWatcher.next();
  sendMediaKey('next');
});
ipcMain.handle('ctl:prev', async () => {
  const c = chooseCtl();
  if (c === 'cdp') return cdpWatcher.prev();
  sendMediaKey('prev');
});
ipcMain.handle('ctl:setLike', async (_e, trackId, liked) => {
  if (chooseCtl() === 'cdp') {
    const ok = await cdpWatcher.toggleLike().catch(() => false);
    if (ok) return true;
  }
  return api && trackId
    ? api.setLike(trackId, liked).then(() => true).catch((err) => {
        console.error('[api] лайк: ' + err.message);
        return false;
      })
    : Promise.resolve(false);
});
ipcMain.handle('ui:login', () => openLogin());
ipcMain.handle('ui:getAuthState', () => Promise.resolve({ ok: !!loadToken() }));

// ---------------- рантайм ----------------

nativeTheme.themeSource = 'dark';

app.whenReady().then(async () => {
  // один экземпляр на систему: повторный запуск (npm start поверх портативной
  // сборки и т.п.) просит первый показаться и закрывается. Свой лок через
  // именованный pipe, а не requestSingleInstanceLock: тот держит лок на папке
  // userData, которую делят виджет и часы — часы бы не запустились.
  const first = await acquireSingleInstance('widget', () => {
    if (!win || win.isDestroyed()) return;
    userHidden = false;
    win.show();
    applyDisplayMode();
    raiseWindow();
  });
  if (!first) {
    const told = await notifyFirstInstance('widget');
    if (told) {
      console.log('[single] виджет уже запущен — попросил показать окно, выходим');
      app.quit();
      return;
    }
    console.log('[single] лок не взят, но живого экземпляра не нашли — работаем без единственности');
  }
  // автозапуск — ярлыком в каталоге «Автозагрузка» (создаётся отдельно),
  // а через setLoginItemSettings не прописываем: он создавал безымянный
  // реестровый ключ Run без иконки.
  createWindow();
  applyDisplayMode(); // применить сохранённый режим показа (top/desktop)
  createTray();
  startServices();
  // резервный источник «что играет» — Windows SMTC (работает без токена)
  if (!process.env.YM_NO_SVCS) {
    const smtc = new SmtcWatcher(onSmtcState);
    smtc.start();
    // рабочий стол vs другие окна — управление клик-сквозью
    // (окна самого виджета — меню, окно входа — считаем рабочим столом)
    const fg = new ForegroundWatcher((info) => {
      fgNow = info.mode === 'desktop' ? 'desktop' : 'window';
      if (win && !win.isDestroyed()) win.webContents.send('yp:fgmode', fgNow);
      pushLyricsFg();
    }, process.pid);
    fg.start();
  }
});

app.on('before-quit', () => {
  saveBounds();
  saveLyricsBounds();
  quitting = true;
});

app.on('window-all-closed', (e) => {
  // виджет живёт в трее
});

if (process.send) process.on('SIGTERM', () => app.quit()); // для разработки
