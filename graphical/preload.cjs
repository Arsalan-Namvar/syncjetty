'use strict';
const { contextBridge, ipcRenderer } = require('electron');
contextBridge.exposeInMainWorld('syncjetty', Object.freeze({
  status: () => ipcRenderer.invoke('workspace:status'),
  startup: () => ipcRenderer.invoke('workspace:startup'),
  setStartup: enabled => ipcRenderer.invoke('workspace:set-startup', enabled),
  onNavigation: callback => {
    const changed = (_event, target) => callback(target);
    ipcRenderer.on('workspace:navigation', changed);
    void ipcRenderer.invoke('workspace:navigation-ready');
    return () => ipcRenderer.removeListener('workspace:navigation', changed);
  },
  navigationDone: (id, error) => ipcRenderer.invoke('workspace:navigation-done', id, error),
  setCacheBudget: (accountId, cacheBytes) => ipcRenderer.invoke('workspace:cache-budget', accountId, cacheBytes),
  cleanCache: accountId => ipcRenderer.invoke('workspace:clean-cache', accountId),
  pending: (accountId, offset, selected, exceptionOffset) => ipcRenderer.invoke('workspace:pending', accountId, offset, selected, exceptionOffset),
  recover: (accountId, target, operation, reviewed, value) => ipcRenderer.invoke('workspace:recover', accountId, target, operation, reviewed, value),
  reviewTypedConflict: (accountId, entryId) => ipcRenderer.invoke('workspace:review-typed-conflict', accountId, entryId),
  resolveTypedConflict: (accountId, entryId, review, choice) => ipcRenderer.invoke('workspace:resolve-typed-conflict', accountId, entryId, review, choice),
  reviewConflict: (accountId, entryId) => ipcRenderer.invoke('workspace:review-conflict', accountId, entryId),
  resolveConflict: (accountId, entryId, review, choice) => ipcRenderer.invoke('workspace:resolve-conflict', accountId, entryId, review, choice),
  files: (accountId, folderId, offset, browse, more) => ipcRenderer.invoke('workspace:files', accountId, folderId, offset, browse, more),
  search: (accountId, query, offset) => ipcRenderer.invoke('workspace:search', accountId, query, offset),
  fileAction: (accountId, entryId, operation) => ipcRenderer.invoke('workspace:file-action', accountId, entryId, operation),
  connect: () => ipcRenderer.invoke('workspace:connect'),
  cancelSetup: operationId => ipcRenderer.invoke('workspace:cancel-setup', operationId),
  activate: (accountId, mountPath, cacheValue, cacheUnit, acceptDeletion) => ipcRenderer.invoke('workspace:activate', accountId, mountPath, cacheValue, cacheUnit, acceptDeletion),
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
  setPaused: (accountId, paused) => ipcRenderer.invoke('workspace:set-paused', accountId, paused),
  setOffline: (accountId, offline) => ipcRenderer.invoke('workspace:set-offline', accountId, offline),
  syncNow: accountId => ipcRenderer.invoke('workspace:sync-now', accountId),
  reconnect: accountId => ipcRenderer.invoke('workspace:reconnect', accountId),
  cancelReconnect: (accountId, operationId) => ipcRenderer.invoke('workspace:cancel-reconnect', accountId, operationId),
  mount: accountId => ipcRenderer.invoke('workspace:mount', accountId),
  unmount: accountId => ipcRenderer.invoke('workspace:unmount', accountId),
  openStorage: accountId => ipcRenderer.invoke('workspace:open-storage', accountId),
  legacy: (accountId, problem) => ipcRenderer.invoke('workspace:legacy', accountId, problem),
  reviewDisconnect: accountId => ipcRenderer.invoke('workspace:reviewDisconnect', accountId),
  exportDisconnect: (accountId, review, destination) => ipcRenderer.invoke('workspace:exportDisconnect', accountId, review, destination),
  disconnect: (accountId, review) => ipcRenderer.invoke('workspace:disconnect', accountId, review),
  quit: () => ipcRenderer.invoke('workspace:quit'),
}));
