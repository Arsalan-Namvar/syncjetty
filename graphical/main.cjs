'use strict';
const { app, BrowserWindow, ipcMain } = require('electron');
const { spawn } = require('node:child_process');
const path = require('node:path');
const { pathToFileURL } = require('node:url');
const readline = require('node:readline');

// Host configuration, never renderer input. Installed assets accompany engine.
const index = process.argv.indexOf('--engine');
const engine = index < 0 ? path.join(process.resourcesPath, 'syncjetty') : process.argv[index + 1];
if (!engine || !path.isAbsolute(engine)) throw new Error('An absolute engine path is required');
const entry = path.join(__dirname, 'dist', 'browser', 'index.html');
const entryURL = pathToFileURL(entry).href;
let helper;
let pending;
let window;
let stopped = false;
let queue = Promise.resolve();
function bridgeFailure(child, error) {
  if (helper !== child) return;
  helper = undefined;
  child.stdin.destroy();
  if (pending) { pending.reject(error); pending = undefined; }
}
function startHelper() {
  if (helper) return;
  const child = spawn(engine, ['workspace-bridge'], { stdio: ['pipe', 'pipe', 'inherit'] });
  helper = child;
  child.on('error', error => bridgeFailure(child, error));
  child.on('exit', () => bridgeFailure(child, new Error('Engine bridge disconnected. Retry the connection.')));
  child.stdin.on('error', error => bridgeFailure(child, error));
  const lines = readline.createInterface({ input: child.stdout });
  lines.on('line', line => {
    if (helper !== child || !pending) return;
    const request = pending;
    pending = undefined;
    try {
      const response = JSON.parse(line);
      if (Object.hasOwn(response, 'error')) request.reject(new Error(response.error));
      else if (Object.hasOwn(response, 'ok')) request.resolve(response.ok);
      else request.reject(new Error('Invalid engine bridge response'));
    } catch (error) { request.reject(error); }
  });
}
function request(value) {
  const result = queue.then(() => {
    if (stopped) throw new Error('Workspace is closing');
    startHelper();
    return new Promise((resolve, reject) => {
      pending = { resolve, reject };
      helper.stdin.write(JSON.stringify(value) + '\n');
    });
  });
  queue = result.catch(() => {});
  return result;
}
function localWorkspace(url) {
  const parsed = new URL(url);
  parsed.hash = '';
  return parsed.href === entryURL;
}
function trusted(event) {
  if (!window || event.sender !== window.webContents || event.senderFrame !== window.webContents.mainFrame
      || !localWorkspace(event.senderFrame.url)) throw new Error('Untrusted workspace request');
}
app.whenReady().then(async () => {
  ipcMain.handle('workspace:status', event => { trusted(event); return request({ action: 'status' }); });
  const accountActions = {
    'set-paused': ['set_paused', 'paused'], 'set-offline': ['set_offline', 'offline'],
    'sync-now': ['sync_now'], reconnect: ['reconnect'],
    mount: ['mount'], unmount: ['unmount'], 'open-storage': ['open_storage'],
  };
  for (const [channel, [action, flag]] of Object.entries(accountActions)) {
    ipcMain.handle('workspace:' + channel, (event, account_id, value) => {
      trusted(event);
      if (typeof account_id !== 'string' || !account_id || account_id.length > 4096) throw new Error('Invalid account identity');
      if (flag && typeof value !== 'boolean') throw new Error('Invalid account policy');
      return request(flag ? { action, account_id, [flag]: value } : { action, account_id });
    });
  }
  ipcMain.handle('workspace:cancel-reconnect', (event, account_id, operation_id) => {
    trusted(event);
    if (typeof account_id !== 'string' || !account_id || account_id.length > 4096) throw new Error('Invalid account identity');
    if (typeof operation_id !== 'string' || !operation_id || operation_id.length > 4096) throw new Error('Invalid authorization operation');
    return request({ action: 'cancel_reconnect', account_id, operation_id });
  });
  ipcMain.handle('workspace:legacy', (event, account_id, problem) => {
    trusted(event);
    if (account_id !== null && (typeof account_id !== 'string' || account_id.length > 4096)) throw new Error('Invalid account identity');
    if (typeof problem !== 'string' || problem.length > 64) throw new Error('Invalid destination');
    return request({ action: 'legacy', account_id, problem });
  });
  ipcMain.handle('workspace:quit', async event => {
    trusted(event);
    await request({ action: 'quit' });
    app.quit();
  });
  window = new BrowserWindow({
    title: 'Syncjetty', width: 1180, height: 800, minWidth: 360, minHeight: 480,
    autoHideMenuBar: true, backgroundColor: '#f8f8fa',
    webPreferences: { preload: path.join(__dirname, 'preload.cjs'), nodeIntegration: false,
      contextIsolation: true, sandbox: true, webSecurity: true, spellcheck: false },
  });
  window.webContents.setWindowOpenHandler(() => ({ action: 'deny' }));
  window.webContents.on('will-navigate', (event, url) => { if (!localWorkspace(url)) event.preventDefault(); });
  window.webContents.session.setPermissionRequestHandler((_contents, _permission, callback) => callback(false));
  await window.loadFile(entry);
});
app.on('window-all-closed', () => app.quit());
app.on('before-quit', () => {
  stopped = true;
  // Closing controls ends only the helper. The daemon owns its own lifetime.
  if (helper) helper.stdin.end();
});
