/* Мост окна текста песни. */
const { contextBridge, ipcRenderer } = require('electron');

contextBridge.exposeInMainWorld('lyr', {
  // события от главного процесса
  onData: (cb) => ipcRenderer.on('lyrics:data', (_e, data) => cb(data)),
  onSync: (cb) => ipcRenderer.on('lyrics:sync', (_e, s) => cb(s)),
  onUi: (cb) => ipcRenderer.on('lyrics:ui', (_e, u) => cb(u)),
  onFgMode: (cb) => ipcRenderer.on('lyrics:fgmode', (_e, m) => cb(m)),
  ready: () => ipcRenderer.invoke('lyrics:ready'),
  retry: () => ipcRenderer.invoke('lyrics:retry'),
  close: () => ipcRenderer.invoke('lyrics:close'),

  // клик-сквозь и своё ПКМ-меню (как у плашки)
  ignoreMouse: (v) => ipcRenderer.invoke('lyrics:ignoreMouse', v),
  openMenu: (x, y) => ipcRenderer.invoke('lyrics:openMenu', x, y),

  // ручное перетаскивание
  getPosition: () => ipcRenderer.invoke('lyrics:getPosition'),
  moveTo: (x, y) => ipcRenderer.send('lyrics:moveTo', x, y),
  raise: () => ipcRenderer.invoke('lyrics:raise'),
});
