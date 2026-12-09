'use strict';
const { contextBridge, ipcRenderer } = require('electron');
contextBridge.exposeInMainWorld('syncjetty', Object.freeze({
  status: () => ipcRenderer.invoke('workspace:status'),
  legacy: (accountId, problem) => ipcRenderer.invoke('workspace:legacy', accountId, problem),
  reviewDisconnect: accountId => ipcRenderer.invoke('workspace:reviewDisconnect', accountId),
  exportDisconnect: (accountId, review, destination) => ipcRenderer.invoke('workspace:exportDisconnect', accountId, review, destination),
  disconnect: (accountId, review) => ipcRenderer.invoke('workspace:disconnect', accountId, review),
  quit: () => ipcRenderer.invoke('workspace:quit'),
}));
