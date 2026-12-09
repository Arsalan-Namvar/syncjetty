'use strict';
const { contextBridge, ipcRenderer } = require('electron');
contextBridge.exposeInMainWorld('syncjetty', Object.freeze({
  status: () => ipcRenderer.invoke('workspace:status'),
  preferences: () => ipcRenderer.invoke('workspace:preferences'),
  savePreferences: choices => ipcRenderer.invoke('workspace:save-preferences', choices),
  onPreferences: callback => {
    const changed = (_event, value) => callback(value);
    ipcRenderer.on('workspace:preferences-changed', changed);
    return () => ipcRenderer.removeListener('workspace:preferences-changed', changed);
  },
  onPreferenceError: callback => {
    const failed = (_event, message) => callback(message);
    ipcRenderer.on('workspace:preferences-error', failed);
    return () => ipcRenderer.removeListener('workspace:preferences-error', failed);
  },
  legacy: (accountId, problem) => ipcRenderer.invoke('workspace:legacy', accountId, problem),
  quit: () => ipcRenderer.invoke('workspace:quit'),
}));
