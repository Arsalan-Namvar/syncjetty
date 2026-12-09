'use strict';
const { contextBridge, ipcRenderer } = require('electron');
contextBridge.exposeInMainWorld('syncjetty', Object.freeze({
  status: () => ipcRenderer.invoke('workspace:status'),
  files: (accountId, folderId, offset, browse, more) => ipcRenderer.invoke('workspace:files', accountId, folderId, offset, browse, more),
  fileAction: (accountId, entryId, operation) => ipcRenderer.invoke('workspace:file-action', accountId, entryId, operation),
  legacy: (accountId, problem) => ipcRenderer.invoke('workspace:legacy', accountId, problem),
  quit: () => ipcRenderer.invoke('workspace:quit'),
}));
