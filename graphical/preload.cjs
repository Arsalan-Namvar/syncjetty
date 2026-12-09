'use strict';
const { contextBridge, ipcRenderer } = require('electron');
contextBridge.exposeInMainWorld('syncjetty', Object.freeze({
  status: () => ipcRenderer.invoke('workspace:status'),
  setCacheBudget: (accountId, cacheBytes) => ipcRenderer.invoke('workspace:cache-budget', accountId, cacheBytes),
  cleanCache: accountId => ipcRenderer.invoke('workspace:clean-cache', accountId),
  legacy: (accountId, problem) => ipcRenderer.invoke('workspace:legacy', accountId, problem),
  quit: () => ipcRenderer.invoke('workspace:quit'),
}));
