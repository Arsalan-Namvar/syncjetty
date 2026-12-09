'use strict';
const { contextBridge, ipcRenderer } = require('electron');
contextBridge.exposeInMainWorld('syncjetty', Object.freeze({
  status: () => ipcRenderer.invoke('workspace:status'),
  pending: (accountId, offset, selected, exceptionOffset) => ipcRenderer.invoke('workspace:pending', accountId, offset, selected, exceptionOffset),
  recover: (accountId, target, operation, reviewed, value) => ipcRenderer.invoke('workspace:recover', accountId, target, operation, reviewed, value),
  legacy: (accountId, problem) => ipcRenderer.invoke('workspace:legacy', accountId, problem),
  quit: () => ipcRenderer.invoke('workspace:quit'),
}));
