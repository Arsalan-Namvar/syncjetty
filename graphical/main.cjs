'use strict';
const { app, BrowserWindow, ipcMain, dialog } = require('electron');
const { spawn } = require('node:child_process');
const path = require('node:path');
const { pathToFileURL } = require('node:url');
const readline = require('node:readline');

// Keep Linux's native accessibility tree available to assistive technology.
app.commandLine.appendSwitch('force-renderer-accessibility');
// Electron defaults to automatic Ozone selection. An explicit deployment
// override also permits independent native Wayland and XWayland acceptance.
const backend = process.env.SYNCJETTY_WORKSPACE_BACKEND;
if (backend !== undefined) {
  if (!['wayland', 'x11'].includes(backend)) {
    console.error('Unsupported SYNCJETTY_WORKSPACE_BACKEND. Choose wayland or x11, or unset it for automatic desktop selection.');
    app.exit(1);
    return;
  }
  app.commandLine.appendSwitch('ozone-platform', backend);
}

// Host configuration, never renderer input. Installed assets accompany engine.
const index = process.argv.indexOf('--engine');
const engine = index < 0 ? path.join(process.resourcesPath, 'syncjetty') : process.argv[index + 1];
if (!engine || !path.isAbsolute(engine)) throw new Error('An absolute engine path is required');
const entry = path.join(__dirname, 'dist', 'browser', 'index.html');
const entryURL = pathToFileURL(entry).href;
// Source and installed launchers share one per-user workspace instance.
app.setPath('userData', path.join(app.getPath('appData'), 'syncjetty-workspace'));
// Electron may reorder second-instance argv; forward the parsed launch payload
// through its structured additionalData instead of pairing reordered switches.
const initialNavigation = readNavigation(process.argv);
const ownsPreferences = app.requestSingleInstanceLock(initialNavigation);
if (!ownsPreferences) app.quit();
app.on('second-instance', (_event, _argv, _workingDirectory, navigation) => {
  enqueueNavigation(navigation);
  if (window) { window.show(); window.focus(); }
});
let helper;
let pending;
let window;
let stopped = false;
let queue = Promise.resolve();
let setupAttempt;
let closing = false;
let connectionPending;
let cancellationPending;
const net = require('node:net');
const navigations = [];
let navigationSerial = 0;
let navigationReady = false;
let navigationInFlight = false;
function readNavigation(argv) {
  const flag = name => { const index = argv.indexOf(name); return index < 0 ? null : argv[index + 1]; };
  return { accountId: flag('--account'), problem: flag('--problem') || 'account', entryId: flag('--entry'), receipt: flag('--route-receipt') };
}
function enqueueNavigation(navigation) {
  if (!navigation || typeof navigation !== 'object' || Array.isArray(navigation) ||
      !['accountId', 'entryId', 'receipt'].every(key => navigation[key] === null || typeof navigation[key] === 'string') ||
      typeof navigation.problem !== 'string') throw new Error('Invalid navigation target');
  const { receipt, accountId, problem, entryId } = navigation;
  const target = { id: ++navigationSerial, accountId, problem, entryId };
  if (receipt && (!path.isAbsolute(receipt) || path.dirname(receipt) !== process.env.XDG_RUNTIME_DIR || !path.basename(receipt).startsWith('syncjetty-route-'))) throw new Error('Invalid navigation receipt');
  navigations.push({ target, receipt });
  publishNavigation();
}
function publishNavigation() {
  if (!navigationReady || !window || navigationInFlight || !navigations.length) return;
  navigationInFlight = true;
  window.webContents.send('workspace:navigation', navigations[0].target);
}
enqueueNavigation(initialNavigation);

async function cancelSetup(recoveredOperation) {
  if (cancellationPending) return cancellationPending;
  cancellationPending = (async () => {
    if (connectionPending) await connectionPending.catch(() => {});
    let operation_id = setupAttempt;
    if (recoveredOperation !== undefined) {
      const current = (await request({ action: 'status' })).authorization_operation;
      if (!current || current.id !== recoveredOperation || current.reconnect !== null) throw new Error('Pending Google sign-in changed. Refresh health before cancelling; no other authorization was cancelled.');
      operation_id = current.id;
    }
    if (!operation_id) return request({ action: 'status' });
    // Keep the receipt on transport loss: only the engine can settle an attempt
    // whose Connect response was lost, including credential publication.
    const health = await request({ action: 'cancel_setup', operation_id });
    if (setupAttempt === operation_id) setupAttempt = undefined;
    return health;
  })();
  try { return await cancellationPending; }
  finally { cancellationPending = undefined; }
}
let preferenceTimer;
let preferenceSnapshot;
let preferencePolling = false;
let preferenceReadFailed = false;
function publishPreferences(value) {
  const serialized = JSON.stringify(value);
  if (serialized !== preferenceSnapshot || preferenceReadFailed) {
    preferenceSnapshot = serialized;
    preferenceReadFailed = false;
    for (const target of BrowserWindow.getAllWindows()) target.webContents.send('workspace:preferences-changed', value);
  }
  return value;
}
async function pollPreferences() {
  if (stopped || preferencePolling) return;
  preferencePolling = true;
  try { publishPreferences(await request({ action: 'preferences' })); }
  catch (error) {
    preferenceReadFailed = true;
    for (const target of BrowserWindow.getAllWindows()) target.webContents.send('workspace:preferences-error', error.message);
  } finally { preferencePolling = false; }
}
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
  if (!ownsPreferences) return;
  ipcMain.handle('workspace:status', event => { trusted(event); return request({ action: 'status' }); });
  ipcMain.handle('workspace:navigation-ready', event => { trusted(event); navigationReady = true; publishNavigation(); });
  ipcMain.handle('workspace:navigation-done', (event, id, error) => {
    trusted(event);
    if (!navigations.length || navigations[0].target.id !== id || (error !== null && typeof error !== 'string')) throw new Error('Invalid navigation acknowledgement');
    const navigation = navigations.shift();
    navigationInFlight = false;
    if (navigation.receipt) {
      const connection = net.createConnection(navigation.receipt, () => connection.end(error === null ? 'ok' : error.slice(0, 12000)));
      connection.on('error', error => console.error('Navigation acknowledgement unavailable:', error.message));
    }
    publishNavigation();
  });
  ipcMain.handle('workspace:startup', event => { trusted(event); return request({ action: 'startup' }); });
  ipcMain.handle('workspace:set-startup', (event, enabled) => {
    trusted(event);
    if (typeof enabled !== 'boolean') throw new Error('Invalid login-startup choice');
    return request({ action: 'set_startup', enabled });
  });
  ipcMain.handle('workspace:cache-budget', (event, account_id, cache_bytes) => {
    trusted(event);
    if (typeof account_id !== 'string' || account_id.length > 4096) throw new Error('Invalid account identity');
    if (typeof cache_bytes !== 'string' || cache_bytes.length > 19) throw new Error('Invalid cache budget; maximum is 9223372036854775807 bytes');
    return request({ action: 'set_cache_budget', account_id, cache_bytes });
  });
  ipcMain.handle('workspace:clean-cache', (event, account_id) => {
    trusted(event);
    if (typeof account_id !== 'string' || account_id.length > 4096) throw new Error('Invalid account identity');
    return request({ action: 'clean_cache', account_id });
  });
  ipcMain.handle('workspace:pending', (event, account_id, offset, selected, exception_offset) => {
    trusted(event);
    if (typeof account_id !== 'string' || !Number.isSafeInteger(offset) || offset < 0 || !Number.isSafeInteger(exception_offset) || exception_offset < 0) throw new Error('Invalid pending-work request');
    return request({ action: 'pending', account_id, offset, selected, exception_offset });
  });
  ipcMain.handle('workspace:recover', (event, account_id, target, operation, reviewed, value) => {
    trusted(event);
    if (typeof account_id !== 'string' || typeof operation !== 'string' || (value !== null && typeof value !== 'string')) throw new Error('Invalid recovery request');
    return request({ action: 'recover', account_id, target, operation, reviewed, value });
  });
  const identity = value => {
    if (typeof value !== 'string' || value.length === 0 || value.length > 4096) throw new Error('Invalid item/account identity');
    return value;
  };
  ipcMain.handle('workspace:review-typed-conflict', (event, account_id, entry_id) => {
    trusted(event); identity(account_id); identity(entry_id);
    return request({ action: 'review_typed_conflict', account_id, entry_id });
  });
  ipcMain.handle('workspace:resolve-typed-conflict', (event, account_id, entry_id, review, choice) => {
    trusted(event); identity(account_id); identity(entry_id);
    if (!['KeepEdited', 'DeleteBoth', 'KeepLocal', 'KeepDrive'].includes(choice)) throw new Error('Unsupported conflict choice');
    return request({ action: 'resolve_typed_conflict', account_id, entry_id, review, choice });
  });
  ipcMain.handle('workspace:review-conflict', (event, account_id, entry_id) => {
    trusted(event); identity(account_id); identity(entry_id);
    return request({ action: 'review_conflict', account_id, entry_id });
  });
  ipcMain.handle('workspace:resolve-conflict', (event, account_id, entry_id, review, choice) => {
    trusted(event); identity(account_id); identity(entry_id);
    if (!review || typeof review !== 'object' || !['KeepLocal', 'KeepDrive', 'KeepBoth'].includes(choice)) throw new Error('Invalid reviewed conflict choice');
    return request({ action: 'resolve_conflict', account_id, entry_id, review, choice });
  });
  ipcMain.handle('workspace:files', (event, account_id, folder_id, offset, browse, more) => {
    trusted(event); identity(account_id); identity(folder_id);
    if (!Number.isSafeInteger(offset) || offset < 0 || typeof browse !== 'boolean' || typeof more !== 'boolean') throw new Error('Invalid inventory request');
    return request({ action: 'files', account_id, folder_id, offset, browse, more });
  });
  ipcMain.handle('workspace:search', (event, account_id, query, offset) => {
    trusted(event);
    if (account_id !== null) identity(account_id);
    if (typeof query !== 'string' || Buffer.byteLength(query, 'utf8') > 4096 || !Number.isSafeInteger(offset) || offset < 0) throw new Error('Invalid filename search request');
    return request({ action: 'search', account_id, query, offset });
  });
  ipcMain.handle('workspace:file-action', (event, account_id, entry_id, operation) => {
    trusted(event); identity(account_id); identity(entry_id);
    if (!['open', 'reveal', 'resolve_shortcut', 'pin', 'unpin'].includes(operation)) throw new Error('Unsupported file action');
    return request({ action: 'file_action', account_id, entry_id, operation });
  });
  ipcMain.handle('workspace:connect', async event => {
    trusted(event);
    if (connectionPending) throw new Error('Google connection is already starting');
    if (cancellationPending || closing) throw new Error('Setup cancellation is still being acknowledged');
    connectionPending = (async () => {
      if (setupAttempt) {
        const health = await request({ action: 'status' });
        if (health.authorization_operation?.id === setupAttempt) throw new Error('This Google sign-in is already pending. Complete it or cancel setup before starting another connection');
        // Retire a settled or unknown prior receipt before another reservation.
        // This also fences a delayed Connect after a lost helper response.
        await request({ action: 'cancel_setup', operation_id: setupAttempt });
        setupAttempt = undefined;
      }
      const reservation = await request({ action: 'reserve_setup' });
      setupAttempt = reservation.operation_id;
      if (cancellationPending || closing) throw new Error('Setup closed before Google sign-in started; cancellation will retire its reservation');
      const health = await request({ action: 'connect', operation_id: setupAttempt });
      return { operation_id: setupAttempt, health };
    })();
    try { return await connectionPending; }
    finally { connectionPending = undefined; }
  });
  ipcMain.handle('workspace:cancel-setup', (event, operationId) => {
    trusted(event);
    if (operationId !== undefined && (typeof operationId !== 'string' || !operationId || operationId.length > 4096)) throw new Error('Invalid authorization operation');
    return cancelSetup(operationId);
  });
  ipcMain.handle('workspace:activate', async (event, account_id, mount_path, cache_value, cache_unit, accept_deletion) => {
    trusted(event);
    if ([account_id, mount_path, cache_value].some(value => typeof value !== 'string' || value.length > 4096)
      || !['B', 'KiB', 'MiB', 'GiB', 'TiB'].includes(cache_unit) || typeof accept_deletion !== 'boolean') throw new Error('Invalid activation fields');
    return request({ action: 'activate', account_id, mount_path, cache_value, cache_unit, accept_deletion });
  });
  ipcMain.handle('workspace:preferences', event => {
    trusted(event);
    return request({ action: 'preferences' }).then(publishPreferences).catch(error => {
      preferenceReadFailed = true;
      throw error;
    });
  });
  ipcMain.handle('workspace:save-preferences', (event, choices) => {
    trusted(event);
    if (!choices || Object.keys(choices).sort().join(',') !== 'accent,appearance,last_manual_accent' ||
      !['system', 'light', 'dark'].includes(choices.appearance) || !['system', 'manual'].includes(choices.accent) ||
      !['indigo', 'blue', 'teal', 'green', 'rose', 'amber'].includes(choices.last_manual_accent)) throw new Error('Invalid appearance preferences');
    return request({ action: 'save_preferences', choices }).then(publishPreferences);
  });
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
  for (const [channel, action] of [['reviewDisconnect', 'review_disconnect'], ['exportDisconnect', 'export_disconnect'], ['disconnect', 'disconnect']]) {
    ipcMain.handle('workspace:' + channel, (event, account_id, review, destination) => {
      trusted(event);
      if (typeof account_id !== 'string' || !account_id || account_id.length > 4096) throw new Error('Invalid account identity');
      if (action !== 'review_disconnect' && (typeof review !== 'string' || !review || review.length > 4096)) throw new Error('A current disconnect review is required');
      if (action === 'export_disconnect' && (typeof destination !== 'string' || destination.length > 4096)) throw new Error('Invalid export destination');
      return request({ action, account_id, ...(action !== 'review_disconnect' ? { review } : {}), ...(action === 'export_disconnect' ? { destination } : {}) });
    });
  }
  ipcMain.handle('workspace:close-window', event => { trusted(event); window.close(); });
  ipcMain.handle('workspace:quit', async event => {
    trusted(event);
    await request({ action: 'quit' });
    // Safe shutdown has settled authorization/publication too. Do not send
    // setup cancellation to the stopped daemon from the native close hooks.
    closing = true;
    app.quit();
  });
  window = new BrowserWindow({
    title: 'Syncjetty', width: 1180, height: 800, minWidth: 360, minHeight: 480,
    autoHideMenuBar: true, backgroundColor: '#f8f8fa',
    webPreferences: { preload: path.join(__dirname, 'preload.cjs'), nodeIntegration: false,
      contextIsolation: true, sandbox: true, webSecurity: true, spellcheck: false, devTools: false },
  });
  // Closing controls never cancels daemon-owned authorization or work. The
  // explicit setup Cancel button still waits for credential publication.
  window.webContents.setWindowOpenHandler(() => ({ action: 'deny' }));
  window.webContents.on('will-navigate', (event, url) => { if (!localWorkspace(url)) event.preventDefault(); });
  window.webContents.session.setPermissionRequestHandler((_contents, _permission, callback) => callback(false));
  await window.loadFile(entry);
  // ReadAll samples the external portal, never Chromium's inferred theme. A
  // bounded poll also handles missing/invalid data and owner disappearance or
  // replacement without relying on a particular backend's signal behavior.
  void pollPreferences();
  preferenceTimer = setInterval(pollPreferences, 1000);
});
app.on('window-all-closed', () => app.quit());
app.on('before-quit', () => {
  stopped = true;
  clearInterval(preferenceTimer);
  // Closing controls ends only the helper. The daemon owns its own lifetime.
  if (helper) helper.stdin.end();
});
