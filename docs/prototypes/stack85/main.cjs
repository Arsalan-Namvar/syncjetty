// DISPOSABLE #85 tracer. No production imports, provider access, or credentials.
const {app, BrowserWindow, ipcMain} = require('electron');
const net = require('node:net');
const path = require('node:path');
const {spawn} = require('node:child_process');
const {createInterface} = require('node:readline');
const socketPath = process.env.STACK85_SOCKET;
if (!socketPath || !process.env.STACK85_ROOT || !socketPath.startsWith(process.env.STACK85_ROOT + '/')) throw Error('Explicit private fixture socket required');
app.setPath('userData', path.join(process.env.STACK85_ROOT, 'electron-' + process.env.STACK85_BACKEND));
function request(command) {
  return new Promise((resolve, reject) => {
    const socket = net.createConnection(socketPath);
    let buffer = Buffer.alloc(0), chunks = [], settled = false;
    function fail(error) { if (!settled) { settled = true; socket.destroy(); reject(error); } }
    socket.setTimeout(5000, () => fail(Error('Daemon timeout')));
    socket.on('error', fail);
    socket.on('connect', () => socket.write(JSON.stringify(command) + '\n'));
    socket.on('end', () => { if (!settled) fail(Error('Truncated daemon response')); });
    socket.on('data', data => {
      buffer = Buffer.concat([buffer, data]);
      while (buffer.length >= 4) {
        const length = buffer.readUInt32BE();
        if (length > 65536) return fail(Error('Invalid daemon chunk'));
        if (buffer.length < length + 4) return;
        if (!length) {
          settled = true; socket.destroy();
          try { const response = JSON.parse(Buffer.concat(chunks).toString()); response.Ok ? resolve(response.Ok) : reject(Error(response.Error)); }
          catch (error) { reject(error); }
          return;
        }
        chunks.push(buffer.subarray(4, length + 4)); buffer = buffer.subarray(length + 4);
      }
    });
  });
}
let window, observer, desktop = {};
app.whenReady().then(() => {
  window = new BrowserWindow({width: 1100, height: 760, title: 'Syncjetty · disposable stack tracer', webPreferences: {preload: path.join(__dirname, 'preload.cjs'), nodeIntegration: false, contextIsolation: true, sandbox: true}});
app.setAccessibilitySupportEnabled(true);
  window.webContents.setWindowOpenHandler(() => ({action: 'deny'}));
  window.webContents.on('will-navigate', event => event.preventDefault());
  ipcMain.handle('status', () => request('Snapshot'));
  ipcMain.handle('pause', (_, id, paused) => {
    if (typeof id !== 'string' || typeof paused !== 'boolean') throw Error('Invalid pause request');
    return request({SetPaused: {account_id: id, paused}});
  });
  ipcMain.handle('desktop', () => desktop);
  observer = spawn('python3', [path.join(__dirname, 'portal.py'), 'observe'], {stdio: ['ignore', 'pipe', 'inherit']});
  createInterface({input: observer.stdout}).on('line', line => {
    desktop = JSON.parse(line); window.webContents.send('desktop', desktop);
  });
  window.loadFile(path.join(__dirname, 'index.html'));
});
app.on('window-all-closed', () => app.quit());
app.on('before-quit', () => observer?.kill());
