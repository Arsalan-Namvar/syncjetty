'use strict';
const { contextBridge, ipcRenderer } = require('electron');
contextBridge.exposeInMainWorld('syncjetty', Object.freeze({
  status: () => ipcRenderer.invoke('workspace:status'),
  connect: () => ipcRenderer.invoke('workspace:connect'),
  cancelSetup: () => ipcRenderer.invoke('workspace:cancel-setup'),
  activate: (accountId, mountPath, cacheValue, cacheUnit, acceptDeletion) => ipcRenderer.invoke('workspace:activate', accountId, mountPath, cacheValue, cacheUnit, acceptDeletion),
  legacy: (accountId, problem) => ipcRenderer.invoke('workspace:legacy', accountId, problem),
  quit: () => ipcRenderer.invoke('workspace:quit'),
}));
