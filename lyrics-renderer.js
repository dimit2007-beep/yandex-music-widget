/* Окно текста песни: приём состояния, подсветка текущей строки, автоскролл. */

const $ = (id) => document.getElementById(id);
const els = {
  app: $('app'),
  scroll: $('scroll'),
  lines: $('lines'),
  msg: $('msg'),
  msgTitle: $('msg-title'),
  msgSub: $('msg-sub'),
  msgIcon: $('msg-icon'),
  retry: $('btn-retry'),
};

let view = { status: 'empty', track: null, lines: null, synced: false, authorized: false, searchedOnline: false, noText: 'search' };
let lineEls = [];
let active = -1;
let lastTrackKey = null;
let lastRev = -1; // ответ ready() может прийти позже свежего пуша — отсекаем

// локальные часы для подсветки: между сэмплами (~2 c) тикаем сами
let sync = { posMs: 0, at: 0, paused: true, durationMs: 0, speed: 1 };

// автоскролл отключается, пока пользователь сам листает текст
let follow = true;
let followTimer = null;
let ignoreScroll = false;
let ignoreTimer = null;

// вид — общий с плашкой: прозрачность фона и фиксация положения
let uiLocked = false;

function applyUi(u) {
  if (!u) return;
  const o = u.opacity == null ? 25 : u.opacity;
  if (els.app) {
    // 1/255 вместо полного нуля: Windows иначе не доставляет клики по
    // прозрачным пикселям и ПКМ работает только по тексту/кнопкам
    const alpha = o === 0 ? 0.004 : o / 100;
    els.app.style.background = `rgba(14, 14, 18, ${alpha})`;
    els.app.style.borderColor = o === 0 ? 'transparent' : '';
    const blur = o === 0 ? 0 : o < 15 ? 2 : o < 35 ? 4 : 6;
    els.app.style.backdropFilter = blur ? `blur(${blur}px) saturate(1.15)` : 'none';
  }
  uiLocked = !!u.locked;
  document.body.classList.toggle('locked', uiLocked);
}

// клик-сквозь: рабочий стол — интерактивно, чужое приложение — сквозь всё
let fgMode = 'window';
let ignoreMouse = null;

function applyFgMode(mode) {
  fgMode = mode === 'desktop' ? 'desktop' : 'window';
  document.body.dataset.fgmode = fgMode;
  const should = fgMode !== 'desktop';
  if (should !== ignoreMouse) {
    ignoreMouse = should;
    window.lyr.ignoreMouse(should);
  }
}

// ручное перетаскивание: за любое место, кроме кнопки и полосы прокрутки
let drag = null;

window.addEventListener('mousedown', (e) => {
  if (e.button !== 0 || uiLocked) return;
  // кнопки (повторить) — не драг; текст больше не выделяется, поэтому
  // тащить окно можно и за строки песни
  if (e.target.closest('button')) return;
  // полоса прокрутки справа — тоже не драг
  if (e.target === els.scroll && e.offsetX >= els.scroll.clientWidth) return;
  // как у обычного окна: взялись — подняться над соседними в общем слое
  window.lyr.raise();
  window.lyr.getPosition().then((pos) => {
    if (!pos || pos.length < 2) return;
    const [px, py] = pos;
    if (!Number.isFinite(px) || !Number.isFinite(py)) return;
    drag = { startMouseX: e.screenX, startMouseY: e.screenY, winX: px, winY: py };
  }).catch(() => {});
});

window.addEventListener('mousemove', (e) => {
  if (!drag) return;
  if (e.buttons !== 1 || uiLocked) {
    drag = null;
    return;
  }
  if (!Number.isFinite(e.screenX) || !Number.isFinite(e.screenY)) return;
  window.lyr.moveTo(
    drag.winX + (e.screenX - drag.startMouseX),
    drag.winY + (e.screenY - drag.startMouseY)
  );
});

window.addEventListener('mouseup', (e) => {
  if (e.button === 0) drag = null;
});

// своё компактное ПКМ-меню вместо системного
window.addEventListener('contextmenu', (e) => {
  e.preventDefault();
  window.lyr.openMenu(e.screenX, e.screenY);
});

function positionNow() {
  if (sync.paused) return sync.posMs;
  return Math.min(
    sync.posMs + (Date.now() - sync.at) * sync.speed,
    sync.durationMs || Infinity
  );
}

function resetSync() {
  sync = { posMs: 0, at: 0, paused: true, durationMs: 0, speed: 1 };
}

function applySync(s) {
  if (!s) return;
  const now = Date.now();
  const at = s.receivedAt || now;
  const sample = Math.max(
    0,
    (s.progressMs || 0) + (s.paused ? 0 : (now - at) * (s.playbackSpeed || 1))
  );
  const cur = positionNow();
  // позиция в сэмплах квантована до секунд: мелкие откаты игнорируем,
  // чтобы подсветка не мигала на границе строк. Реальную перемотку (или
  // смену паузы) принимаем как новый якорь.
  const seek =
    !sync.durationMs ||
    sync.paused !== !!s.paused ||
    Math.abs(sample - cur) > 1500;
  sync = {
    posMs: seek ? sample : cur,
    at: now,
    paused: !!s.paused,
    durationMs: s.durationMs || sync.durationMs || 0,
    speed: s.playbackSpeed || 1,
  };
  updateActive(false);
}

function trackKey(tr) {
  if (!tr) return null;
  return tr.trackId || (tr.title || '') + '|' + (tr.artists || '');
}

function showMessage(status) {
  const tr = view.track;
  let title = '';
  let sub = '';
  let retry = false;
  if (status === 'loading') {
    title = 'Ищу текст…';
    sub = tr && tr.title ? tr.artists || '' : 'Одну секунду';
  } else if (status === 'searching') {
    title = 'Ищу текст в интернете…';
    sub = 'В Яндексе нет синхронного текста — проверяю другие источники.';
  } else if (status === 'empty') {
    title = 'Пока тишина…';
    sub = 'Включите музыку в Яндекс Музыке — текст появится здесь.';
  } else if (status === 'none') {
    title = 'Текст не найден';
    if (view.searchedOnline) {
      sub = 'Ни в Яндекс Музыке, ни в интернете текста для этого трека нет.';
    } else if (view.noText === 'hide') {
      sub = 'Для этого трека нет синхронного текста (LRC).';
    } else {
      sub = view.authorized
        ? 'Для этого трека текста нет в Яндекс Музыке.'
        : 'Войдите через Яндекс (ПКМ по плашке), чтобы открывать полные тексты песен.';
    }
  } else if (status === 'error') {
    title = 'Не удалось загрузить текст';
    sub = 'Проверьте подключение к интернету и попробуйте ещё раз.';
    retry = true;
  } else {
    title = 'Текст песни';
    sub = '';
  }
  els.msgTitle.textContent = title;
  els.msgSub.textContent = sub;
  els.retry.hidden = !retry;
}

function buildLines(lines, synced) {
  lineEls = [];
  const frag = document.createDocumentFragment();
  for (const item of lines) {
    const text = typeof item === 'string' ? item : (item && item.text) || '';
    if (!text.trim()) {
      const gap = document.createElement('div');
      gap.className = 'line gap';
      frag.appendChild(gap);
      lineEls.push(null);
      continue;
    }
    const div = document.createElement('div');
    div.className = 'line';
    div.textContent = text;
    if (synced && item && Number.isFinite(item.timeMs)) {
      div.dataset.time = String(item.timeMs);
    }
    frag.appendChild(div);
    lineEls.push(div);
  }
  els.lines.replaceChildren(frag);
}

function render(data) {
  if (!data) return;
  const rev = Number.isFinite(data.rev) ? data.rev : lastRev + 1;
  if (rev < lastRev) return; // уже показали более новое состояние
  lastRev = rev;
  view = data;
  const tr = view.track || null;

  const key = trackKey(tr);
  if (key !== lastTrackKey) {
    lastTrackKey = key;
    active = -1;
    follow = true;
    resetSync();
    els.scroll.scrollTop = 0;
  }

  const status = view.status || 'empty';
  document.body.dataset.status = status;

  if (status === 'ready' && Array.isArray(view.lines) && view.lines.length) {
    buildLines(view.lines, !!view.synced);
    els.lines.hidden = false;
    els.msg.hidden = true;
    updateActive(true);
  } else {
    els.lines.hidden = true;
    els.lines.replaceChildren();
    lineEls = [];
    active = -1;
    els.msg.hidden = false;
    showMessage(status);
  }
}

function firstTimedIndex() {
  if (!Array.isArray(view.lines)) return -1;
  for (let i = 0; i < view.lines.length; i++) {
    if (view.lines[i] && Number.isFinite(view.lines[i].timeMs)) return i;
  }
  return -1;
}

function updateActive(force) {
  if (!view.synced || view.status !== 'ready' || !Array.isArray(view.lines)) {
    clearActive();
    return;
  }
  const pos = positionNow();
  let idx = -1;
  for (let i = 0; i < view.lines.length; i++) {
    const line = view.lines[i];
    if (!line || !Number.isFinite(line.timeMs)) continue;
    if (line.timeMs <= pos) idx = i;
    else break;
  }
  // до первой метки показываем первую строку, а не пустоту
  if (idx < 0) idx = firstTimedIndex();
  if (idx !== active || force) setActive(idx);
}

function clearActive() {
  if (active >= 0 && lineEls[active]) lineEls[active].classList.remove('on');
  active = -1;
}

function setActive(idx) {
  if (active >= 0 && lineEls[active]) lineEls[active].classList.remove('on');
  active = idx;
  if (active < 0 || !lineEls[active]) return;
  lineEls[active].classList.add('on');
  if (follow) scrollToActive();
}

function scrollToActive() {
  const el = lineEls[active];
  if (!el) return;
  ignoreScroll = true;
  clearTimeout(ignoreTimer);
  el.scrollIntoView({ block: 'center', behavior: 'smooth' });
  ignoreTimer = setTimeout(() => {
    ignoreScroll = false;
  }, 500);
}

// пользователь листает — не дёргаем его несколько секунд
function stopFollow() {
  follow = false;
  clearTimeout(followTimer);
  followTimer = setTimeout(() => {
    follow = true;
    scrollToActive();
  }, 6000);
}

els.scroll.addEventListener('wheel', stopFollow, { passive: true });
els.scroll.addEventListener('scroll', () => {
  if (ignoreScroll) return;
  stopFollow();
});

els.retry.addEventListener('click', () => window.lyr.retry());
window.addEventListener('keydown', (e) => {
  if (e.key === 'Escape') window.lyr.close();
});

window.lyr.onData(render);
window.lyr.onSync(applySync);
window.lyr.onUi(applyUi);
window.lyr.onFgMode(applyFgMode);
window.lyr.ready().then((data) => {
  if (!data) return;
  if (data.ui) applyUi(data.ui);
  if (data.fg) applyFgMode(data.fg);
  render(data);
}).catch(() => {});

// до первого события считаем, что активно чужое окно: лучше пропустить
// случайный клик в браузер, чем на мгновение перехватить его
applyFgMode('window');

// подсветка движется сама между сэмплами состояния
setInterval(() => {
  if (view.synced && !sync.paused) updateActive(false);
}, 250);
