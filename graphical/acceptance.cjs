'use strict';
// Black-box workspace acceptance. Only external Google/credential adapters are
// controlled. No renderer state injection, component mocks, or SQLite edits.
const { _electron: electron } = require('playwright-core');
const { spawn } = require('node:child_process');
const readline = require('node:readline');
const path = require('node:path');
const fs = require('node:fs');
const net = require('node:net');
const os = require('node:os');
const assert = require('node:assert/strict');
const engine = process.env.SYNCJETTY_ENGINE;
const executable = process.env.SYNCJETTY_SETTINGS_FIXTURE;
assert(engine && path.isAbsolute(engine), 'SYNCJETTY_ENGINE must be an absolute compiled engine path');
assert(executable && path.isAbsolute(executable), 'SYNCJETTY_SETTINGS_FIXTURE must be an absolute Settings acceptance test executable');
const root = fs.mkdtempSync(path.join(os.tmpdir(), 'syncjetty-86-'));
console.log('Private acceptance evidence:', root);
const fixture = spawn('python3', [path.join(__dirname, '../tests/support/workspace.py'), executable, root], { stdio: ['pipe', 'pipe', 'inherit'] });
let waiting;
const lines = readline.createInterface({ input: fixture.stdout });
lines.on('line', line => {
  if (!waiting) throw new Error('Unsolicited fixture response: ' + line);
  const { resolve, reject, timer } = waiting; waiting = undefined; clearTimeout(timer);
  try { const response = JSON.parse(line); if ('error' in response) reject(new Error(response.error)); else resolve(response.ok); }
  catch (error) { reject(error); }
});
fixture.on('exit', code => { if (waiting) { clearTimeout(waiting.timer); waiting.reject(new Error('Fixture exited: ' + code)); waiting = undefined; } });
function external(action, values = {}) {
  assert(!waiting, 'External fixture requests must be serialized');
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => { waiting = undefined; reject(new Error('External fixture timeout: ' + action)); }, ['install-graphical', 'cutover-native'].includes(action) ? 60000 : action === 'invalid-backend' ? 25000 : 15000);
    waiting = { resolve, reject, timer };
    fixture.stdin.write(JSON.stringify({ action, ...values }) + '\n');
  });
}
async function until(description, predicate) {
  const deadline = Date.now() + 12000;
  while (Date.now() < deadline) { if (await predicate()) return; await new Promise(resolve => setTimeout(resolve, 80)); }
  throw new Error('Timed out: ' + description);
}
async function visible(page, text) { await page.getByText(text, { exact: false }).first().waitFor(); }
async function button(page, name) { await page.getByRole('button', { name, exact: true }).click(); }
async function openAccount(page, email) {
  await page.getByRole('navigation', { name: 'Main navigation', exact: true })
    .getByRole('button', { name: 'Select account ' + email, exact: true }).click();
}
async function selectedAccount(page, id, heading) {
  await page.getByRole('heading', { name: heading, exact: true }).waitFor();
  assert.equal(await page.locator('[data-selected-account-id]').getAttribute('data-selected-account-id'), id);
  await visible(page, id + '@example.test');
  const chooser = page.getByRole('navigation', { name: 'Main navigation', exact: true })
    .getByRole('button', { name: 'Select account ' + id + '@example.test', exact: true });
  assert.equal(await chooser.getAttribute('aria-current'), 'true', 'Account chooser lost selected identity');
}
async function pendingTotal(page, total) {
  const hero = page.getByRole('region', { name: 'Pending items across accounts', exact: true });
  await hero.getByText(new RegExp('^' + total + '\\s+pending items?$', 'i')).waitFor();
  await hero.getByText(/Uploads.*conflicts.*held operations/i).waitFor();
  assert.equal(await page.getByText(/^(fully synced|cloud complete|100% complete)$/i).count(), 0, 'Routine status falsely promises cloud completion');
}
// These fixture records use safe names. Assert each known pending category
// independently before checking that the consumer includes their complete sum.
async function pendingCategories(page, snapshot, expected) {
  const categories = { uploads: 0, conflicts: 0, namespace: 0, discovery: 0 };
  for (const account of snapshot.accounts) {
    categories.uploads += account.uploads.filter(upload => upload.state !== 'Uploaded').length;
    categories.conflicts += account.conflicts.length;
    categories.namespace += account.namespace_changes.length;
    categories.discovery += Object.keys(account.discovery_holds).length;
  }
  assert.deepEqual(categories, expected, 'Fixture pending categories changed');
  await pendingTotal(page, Object.values(categories).reduce((total, count) => total + count, 0));
}
// Pending-work inspection can refresh conflict review metadata and explanatory
// text, but must preserve every other account and retained-work field.
function safetyState(snapshot) {
  return snapshot.accounts.map(account => ({ ...account,
    conflicts: account.conflicts.map(({ reason, review, ...retained }) => retained) }));
}
async function selectedPending(page, accountId, kind, entryId = kind === 'namespace' ? 'intent' : 'file') {
  const detail = page.getByRole('region', { name: 'Selected pending work detail', exact: true });
  await detail.getByText(accountId + '@example.test', { exact: false }).waitFor();
  await page.locator('[data-pending-key="' + kind + ':' + entryId + '"][aria-pressed="true"]').waitFor();
  await detail.getByRole('heading', { level: 2 }).waitFor();
  assert.equal(await page.locator('[data-pending-row][aria-pressed="true"]').getAttribute('data-pending-key'), kind + ':' + entryId, 'Category did not select its corresponding queue record');
  assert((await detail.locator('[data-pending-explanation]').innerText()).trim(), 'Selected category has no explanation');
}
// Capture the real native viewport, then overlapping, unstitched navigation and
// workspace slices. At native zoom, use the whole visible native surface instead
// of Playwright's CDP clip, keeping CSS/native/pixel geometry alongside the image
// so coordinate-space or compositor failures cannot masquerade as visual proof.
async function captureEvidence(page, stem, expectedViewport) {
  await app.evaluate(({ BrowserWindow }) => BrowserWindow.getAllWindows()[0].show());
  const original = await page.evaluate(() => ({ x: scrollX, y: scrollY }));
  const captures = [];
  async function capture(suffix, section) {
    // Let the actual scrolled/zoomed surface paint before requesting pixels.
    // This observes animation frames only; it changes no renderer state.
    await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(() => resolve()))));
    const geometry = await page.evaluate(() => ({ width: innerWidth, height: innerHeight,
      x: scrollX, y: scrollY, documentWidth: document.documentElement.scrollWidth,
      documentHeight: document.documentElement.scrollHeight, devicePixelRatio,
      visualViewport: window.visualViewport && { width: visualViewport.width, height: visualViewport.height,
        scale: visualViewport.scale, pageLeft: visualViewport.pageLeft, pageTop: visualViewport.pageTop },
      headings: [...document.querySelectorAll('h1,h2,h3')].filter(node => {
        const box = node.getBoundingClientRect(); return box.bottom > 0 && box.top < innerHeight;
      }).map(node => node.textContent.trim()) }));
    const filename = stem + suffix + '.png';
    if (expectedViewport) assert.deepEqual([geometry.width, geometry.height], expectedViewport, 'Compositor changed the constrained viewport before ' + filename);
    const surface = await app.evaluate(({ BrowserWindow }) => {
      const window = BrowserWindow.getAllWindows()[0];
      const [width, height] = window.getContentSize();
      return { nativeWidth: width, nativeHeight: height, zoomFactor: window.webContents.getZoomFactor() };
    });
    const native = await app.evaluate(async ({ BrowserWindow }) => {
      const image = await BrowserWindow.getAllWindows()[0].webContents.capturePage();
      if (image.isEmpty()) throw new Error('Native viewport capture returned no pixels');
      const bitmap = image.toBitmap();
      const first = bitmap.readUInt32LE(0);
      let uniform = true;
      for (let offset = 4; offset < bitmap.length; offset += 4) {
        if (bitmap.readUInt32LE(offset) !== first) { uniform = false; break; }
      }
      return { png: image.toPNG().toString('base64'), uniform };
    });
    const pixels = Buffer.from(native.png, 'base64');
    const uniform = native.uniform;
    fs.writeFileSync(path.join(root, filename), pixels);
    captures.push({ filename, section, ...geometry, ...surface,
      source: 'webContents.capturePage',
      pixelWidth: pixels.readUInt32BE(16), pixelHeight: pixels.readUInt32BE(20), uniform });
    assert.deepEqual([surface.nativeWidth, surface.nativeHeight], [geometry.width * surface.zoomFactor, geometry.height * surface.zoomFactor], 'Native and CSS viewport geometry disagree for ' + filename);
    if (surface.zoomFactor !== 1) assert.deepEqual([pixels.readUInt32BE(16), pixels.readUInt32BE(20)], [Math.round(geometry.width * geometry.devicePixelRatio), Math.round(geometry.height * geometry.devicePixelRatio)], 'Native capture pixel geometry disagrees with the zoomed viewport for ' + filename);
    assert.notEqual(uniform, true, 'Native viewport capture is blank: ' + filename);
  }
  try {
    await capture('', 'Current viewport');
    await page.evaluate(() => window.scrollTo(0, 0));
    await capture('-top', 'Header and initial viewport');
    for (const [name, region] of [['navigation', page.getByRole('navigation', { name: 'Main navigation', exact: true, includeHidden: true })], ['workspace', page.getByRole('main', { includeHidden: true })]]) {
      const bounds = await region.evaluate(node => {
        const box = node.getBoundingClientRect(); return { top: box.top + scrollY, bottom: box.bottom + scrollY, viewport: innerHeight };
      });
      const step = Math.max(1, Math.floor(bounds.viewport * 0.75));
      let previousY = -1;
      for (let y = Math.max(0, bounds.top), index = 1; y < bounds.bottom; y += step, index++) {
        await page.evaluate(value => window.scrollTo(0, value), y);
        const actual = await page.evaluate(() => ({ y: scrollY, height: innerHeight }));
        if (actual.y === previousY) break;
        await capture('-' + name + '-' + String(index).padStart(2, '0'), name);
        previousY = actual.y;
        if (actual.y + actual.height >= bounds.bottom) break;
      }
    }
  } finally {
    await page.evaluate(position => window.scrollTo(position.x, position.y), original);
    fs.writeFileSync(path.join(root, stem + '-viewports.json'), JSON.stringify(captures, null, 2));
  }
}
let app;
let appProcess;
(async () => {
  try {
    const env = await external('start', process.argv.includes('--lifecycle') ? { lifecycle_engine: engine, graphical: __dirname, electron: require('electron') } : {});
    const backend = process.env.SYNCJETTY_WORKSPACE_BACKEND || 'wayland';
    const unmounted = process.argv.includes('--unmounted-diagnostics');
    assert(env[backend === 'wayland' ? 'WAYLAND_DISPLAY' : 'DISPLAY'], 'Required desktop backend unavailable');
    const surface = {
      resize: async size => {
        await app.evaluate(({ BrowserWindow }, dimensions) => {
          const window = BrowserWindow.getAllWindows()[0];
          window.setMinimumSize(0, 0); window.setMaximumSize(...dimensions);
          window.setContentSize(...dimensions); window.setResizable(false); window.hide();
        }, size);
        await app.evaluate(({ BrowserWindow }, dimensions) => {
          const window = BrowserWindow.getAllWindows()[0]; window.setContentSize(...dimensions); window.show();
        }, size);
        await until('native content size', () => app.evaluate(({ BrowserWindow }, dimensions) => {
          const size = BrowserWindow.getAllWindows()[0].getContentSize();
          return size[0] === dimensions[0] && size[1] === dimensions[1];
        }, size));
      },
      zoom: factor => app.evaluate(({ BrowserWindow }, value) => BrowserWindow.getAllWindows()[0].webContents.setZoomFactor(value), factor),
      captureEvidence,
    };
    if (process.argv.includes('--my-drive')) {
      await external('connect', { id: 'alice' });
      const page = await launch();
      await visible(page, 'alice@example.test');
      await openAccount(page, 'alice@example.test');
      await selectedAccount(page, 'alice', 'Overview');
      for (const destination of ['Account settings', 'Overview']) {
        await button(page, destination);
        await selectedAccount(page, 'alice', destination);
        for (const name of ['Shared Drives', 'Shared with you', 'Files']) {
          assert.equal(await page.getByRole('button', { name, exact: true }).count(), 0, 'Unsupported storage control: ' + name);
          assert.equal(await page.getByRole('link', { name, exact: true }).count(), 0, 'Unsupported storage link: ' + name);
        }
        assert.doesNotMatch(await page.getByRole('main').innerText(), /Shared Drives|Shared with you|membership/i);
        await captureEvidence(page, backend + '-my-drive-' + destination.toLowerCase().replaceAll(' ', '-'));
      }
      console.log('PASS actual desktop: account Overview and Account settings navigation; no removed storage controls or membership warnings. Settings has no metadata browser in the current product. No mounted-file or live Google claim. Evidence: ' + root);
      return;
    }
    if (process.argv.includes('--cutover')) {
      assert(!unmounted, 'Graphical cutover acceptance requires real mounted FUSE');
      await require('./cutover-acceptance.cjs')({ external, until, root, backend, engine });
      return;
    }
    if (process.argv.includes('--pin-recovery')) {
      await require('./pin-recovery-acceptance.cjs')({ external, until, button, launch, root, engine });
      return;
    }
    if (process.argv.includes('--cache')) {
      await require('./cache-acceptance.cjs')({ external, until, visible, button, launch, backend, root, ...surface });
      return;
    }
    async function launch(dark = false) {
      await external('desktop', { appearance: dark ? 1 : 2, accent: null });
      app = await electron.launch({ args: [__dirname, '--engine', engine, '--ozone-platform=' + backend,
        '--force-renderer-accessibility'], env,
        executablePath: require('electron'), timeout: 15000 });
      appProcess = app.process();
      const page = await app.firstWindow(); page.setDefaultTimeout(12000);
      page.on('pageerror', error => { throw error; });
      return page;
    }
    if (process.argv.includes('--credential-recovery')) {
      assert(!unmounted, 'Credential recovery requires real FUSE');
      await external('connect', { id: 'alice' });
      await external('activate', { id: 'alice' });
      const page = await launch();
      await openAccount(page, 'alice@example.test');
      await selectedAccount(page, 'alice', 'Overview');
      const guidance = page.locator('[data-credential-health]');
      for (const [mode, text] of [
        ['locked', 'Unlock it in your desktop keyring'],
        ['unavailable', 'Start the service'],
        ['cancelled', 'was cancelled'],
        ['other', 'unknown reason'],
        ['missing', 'Reconnect this same account'],
      ]) {
        await external('credential-health', { id: 'alice', value: mode });
        await external('sync', { id: 'alice' });
        await until('credential check settled ' + mode, async () => !(await external('snapshot')).accounts[0].checking);
        await until('credential health ' + mode, async () => (await guidance.innerText()).includes(text));
        const snapshot = await external('snapshot');
        assert.equal(snapshot.accounts[0].needs_reconnect, false, 'Store failures are not Google revocation');
        assert.equal(snapshot.accounts[0].identity.id, 'alice');
      }
      await captureEvidence(page, backend + '-credential-missing');
      await external('credential-health', { id: 'alice', value: null });
      await external('sync', { id: 'alice' });
      await until('recovered check settled', async () => !(await external('snapshot')).accounts[0].checking);
      await until('credential recovery', async () => (await guidance.innerText()).includes('Last credential-store access succeeded'));
      await external('hydrate', { id: 'alice' });
      await captureEvidence(page, backend + '-credential-recovered');
      console.log('PASS isolated credential health recovery: rendered Settings guidance, retained account, real mounted read. No installed keyring or Google validity claim. Evidence: ' + root);
      return;
    }
    if (process.argv.includes('--lifecycle')) {
      assert(!unmounted, 'Lifecycle acceptance requires real mounted FUSE; diagnostics is not a pass');
      await require('./lifecycle-acceptance.cjs')({ external, launch, until, root, backend, ...surface,
        nativeAction: label => external('native-workspace-action', { pid: app.process().pid, label }),
        close: async () => { if (app && appProcess.exitCode === null) await app.close(); app = undefined; },
        nativeClose: async () => { const process = app.process(); await app.evaluate(({ BrowserWindow }) => BrowserWindow.getAllWindows()[0].close()); await until('native controls process closed', () => process.exitCode !== null); app = undefined; } });
      return;
    }
    if (process.argv.includes('--disconnect')) {
      await require('./disconnect-acceptance.cjs')({ external, launch, until, ...surface,
        close: async () => { await app.close(); app = undefined; }, root, backend });
      return;
    }
    if (process.argv.includes('--activity')) {
      const page = await launch();
      await require('./activity-acceptance.cjs')({ page, external, until, button, visible, root, backend, ...surface });
      return;
    }
    await external('suspend', { value: true });
    let page = await launch();
    await visible(page, 'Loading account health');
    await visible(page, 'Pending items unavailable');
    assert.equal(await page.getByText(/^0\s+pending items?$/i).count(), 0, 'Unavailable health became a zero aggregate');
    await external('suspend', { value: false });
    await visible(page, 'No accounts connected');
    const connect = page.getByRole('button', { name: 'Connect Google', exact: true });
    await connect.waitFor();
    assert.equal(await connect.count(), 1, 'Connect Google is duplicated in the initial workspace');
    await page.getByRole('heading', { name: 'All accounts', exact: true }).waitFor();
    await pendingTotal(page, 0);
    assert.equal(await page.getByRole('button', { name: 'Help', exact: true }).count(), 0);
    const skip = page.getByRole('link', { name: 'Skip to workspace', exact: true });
    await skip.focus();
    await page.keyboard.press('Enter');
    await until('skip link focuses workspace', () => page.locator('#workspace-heading').evaluate(node => node === document.activeElement));
    if (process.argv.includes('--pending-work') || process.argv.includes('--status-timeout')) {
      let routeSerial = 0;
      await require('./pending-acceptance.cjs')({ page, external, until, root, backend, ...surface,
        navigate: async (accountId, problem, entryId) => {
          const receipt = path.join(env.XDG_RUNTIME_DIR, 'syncjetty-route-' + process.pid + '-' + ++routeSerial + '.sock');
          const connections = new Set();
          const server = net.createServer();
          let child;
          let timer;
          try {
            await new Promise((resolve, reject) => {
              server.once('error', reject);
              server.listen(receipt, resolve);
            });
            await new Promise((resolve, reject) => {
              timer = setTimeout(() => reject(new Error('Targeted Settings route acknowledgment timed out')), 15000);
              server.on('error', reject);
              server.on('connection', connection => {
                connections.add(connection);
                let response = '';
                connection.setEncoding('utf8');
                connection.on('error', reject);
                connection.on('data', chunk => {
                  response += chunk;
                  if (response.length > 12000) reject(new Error('Targeted Settings route acknowledgment too large'));
                });
                connection.on('end', () => {
                  if (response === 'ok') resolve();
                  else reject(new Error('Targeted Settings route failed: ' + response));
                });
              });
              const args = [__dirname, '--engine', engine, '--account', accountId, '--problem', problem,
                '--route-receipt', receipt, '--ozone-platform=' + backend];
              if (entryId) args.push('--entry', entryId);
              child = spawn(require('electron'), args, { env, stdio: 'ignore' });
              child.once('error', reject);
              child.once('exit', code => {
                if (code !== 0) reject(new Error('Targeted Settings launch failed: ' + code));
              });
            });
          } finally {
            clearTimeout(timer);
            if (child && child.exitCode === null) child.kill();
            for (const connection of connections) connection.destroy();
            await new Promise(resolve => server.close(resolve));
            fs.rmSync(receipt, { force: true });
          }
        },
        statusTimeout: process.argv.includes('--status-timeout') });
      return;
    }
    await external('connect', { id: 'alice', namespace: true });
    await button(page, 'Refresh health');
    await visible(page, 'alice@example.test');
    await visible(page, /同じ名前.*Shared account name/);
    await pendingTotal(page, 0);
    await openAccount(page, 'alice@example.test');
    await selectedAccount(page, 'alice', 'Overview');
    assert.equal(await page.getByRole('button', { name: 'Files', exact: true }).count(), 0, 'Settings still exposes a file browser');
    assert.equal(await page.evaluate(() => ['files', 'search', 'fileAction'].some(key => key in window.syncjetty)), false, 'Settings still exposes per-file operations');
    const statusDisclosure = page.locator('sj-account-health details').filter({ hasText: 'Account status details' });
    const statusSummary = statusDisclosure.locator('summary');
    assert.equal(await statusDisclosure.getAttribute('open'), null, 'Support disclosure starts expanded');
    await statusSummary.focus(); await page.keyboard.press('Enter');
    await until('support disclosure expanded with keyboard', () => statusDisclosure.getAttribute('open').then(value => value !== null));
    const retainedDisclosure = await statusDisclosure.elementHandle();
    await button(page, 'Refresh health');
    await until('health refresh complete with disclosure open', () => page.getByRole('button', { name: 'Refresh health', exact: true }).getAttribute('aria-busy').then(value => value === 'false'));
    assert(await retainedDisclosure.evaluate(node => node.isConnected && node.open), 'Health refresh resets disclosure state');
    await statusSummary.focus(); await page.keyboard.press('Space');
    await until('support disclosure collapsed with keyboard', () => statusDisclosure.getAttribute('open').then(value => value === null));
    assert.equal(await statusDisclosure.locator('p').first().isVisible(), false, 'Collapsed support content remains visible');
    const refreshHealth = page.getByRole('button', { name: 'Refresh health', exact: true });
    await until('initial Overview refresh settled', () => refreshHealth.getAttribute('aria-busy').then(value => value === 'false'));
    const accountTop = await page.locator('sj-account-health').evaluate(node => node.getBoundingClientRect().top + scrollY);
    await external('suspend', { value: true });
    try {
      await until('periodic Overview refresh started', () => refreshHealth.getAttribute('aria-busy').then(value => value === 'true'));
      await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
      assert.equal(await page.locator('sj-account-health').evaluate(node => node.getBoundingClientRect().top + scrollY), accountTop,
        'Background health refresh shifts the account content');
    } finally { await external('suspend', { value: false }); }
    await until('periodic Overview refresh settled', () => refreshHealth.getAttribute('aria-busy').then(value => value === 'false'));
    await button(page, 'All accounts');
    await captureEvidence(page, backend + '-single-light');
    if (!unmounted) {
      // Complete a real mounted save before creating a distinct waiting upload.
      // Reconnect afterward so the later named upload:file scenario stays fresh.
      await external('activate', { id: 'alice' });
      await external('hydrate', { id: 'alice' });
      await openAccount(page, 'alice@example.test');
      await button(page, 'Open in file manager');
      await until('file manager receives approved mounted path', async () => (await external('activity-evidence', { id: 'alice' })).opened_paths.includes(path.join(root, 'alice-drive')));
      await button(page, 'All accounts');
      await external('offline', { id: 'alice', value: true });
      const beforeCompleted = await external('upload-attempts', { id: 'alice' });
      await external('save', { id: 'alice' });
      await external('offline', { id: 'alice', value: false });
      await external('sync', { id: 'alice' });
      const completed = await external('wait-pending', { id: 'alice', kind: 'uploaded', after_attempt: beforeCompleted });
      assert.equal(completed.uploads.find(upload => upload.entry_id === 'file').state, 'Uploaded');
      await button(page, 'Refresh health');
      await pendingCategories(page, await external('snapshot'), { uploads: 0, conflicts: 0, namespace: 0, discovery: 0 });
      await page.locator('mat-card[data-account-id="alice"]').getByRole('button', { name: '0 uploads waiting', exact: true }).click();
      await selectedAccount(page, 'alice', 'Pending work');
      const uploadDetail = page.getByRole('region', { name: 'Selected pending work detail', exact: true });
      const noWaiting = page.getByRole('status').filter({ hasText: /^No uploads waiting.*queue page/ });
      await page.locator('[data-pending-key="upload:file"]').waitFor();
      await noWaiting.waitFor();
      await uploadDetail.getByRole('heading', { name: 'Inspect pending work', exact: true }).waitFor();
      assert.equal(await page.locator('[data-pending-row][aria-pressed="true"]').count(), 0, 'Zero waiting uploads selected a completed record');
      assert.equal(await uploadDetail.getByRole('status').filter({ hasText: /· Completed$/ }).count(), 0, 'Zero waiting uploads opened Completed detail');
      // The completed record remains inspectable explicitly. Re-entering the
      // zero category must clear that unrelated, already-selected detail too.
      await button(page, 'Refresh pending work');
      await page.locator('[data-pending-key="upload:file"]').getByText('Upload · Completed', { exact: true }).waitFor();
      await page.locator('[data-pending-key="upload:file"]').click();
      await selectedPending(page, 'alice', 'upload');
      await uploadDetail.getByRole('status').filter({ hasText: /^Upload selected · Completed$/ }).waitFor();
      await page.locator('.task-status-details > summary').click();
      await page.getByRole('region', { name: 'Account status for alice@example.test', exact: true })
        .getByRole('button', { name: '0 uploads waiting', exact: true }).click();
      await noWaiting.waitFor();
      await uploadDetail.getByRole('heading', { name: 'Inspect pending work', exact: true }).waitFor();
      assert.equal(await page.locator('[data-pending-row][aria-pressed="true"]').count(), 0, 'Zero waiting uploads retained Completed selection');
      assert.equal(await uploadDetail.getByRole('status').filter({ hasText: /· Completed$/ }).count(), 0, 'Zero waiting uploads retained Completed detail');
      await external('offline', { id: 'alice', value: true });
      const mixed = await external('new-work', { id: 'alice' });
      const waitingUploads = mixed.uploads.filter(upload => upload.state !== 'Uploaded');
      assert.equal(waitingUploads.length, 1, 'Expected one new waiting upload beside the older completed upload');
      assert.equal(mixed.uploads.find(upload => upload.entry_id === 'file').state, 'Uploaded');
      const waitingId = waitingUploads[0].entry_id;
      assert.notEqual(waitingId, 'file', 'New mounted work reused the completed identity');
      const beforeRefresh = await external('snapshot');
      const providerBeforeRefresh = await external('remote');
      await button(page, 'Refresh pending work');
      await selectedPending(page, 'alice', 'upload', waitingId);
      assert.deepEqual(safetyState(await external('snapshot')), safetyState(beforeRefresh), 'Stale zero-category refresh mutated retained work');
      assert.deepEqual(await external('remote'), providerBeforeRefresh, 'Stale zero-category refresh mutated Drive');
      await button(page, 'Refresh health');
      await pendingCategories(page, await external('snapshot'), { uploads: 1, conflicts: 0, namespace: 0, discovery: 0 });
      await page.getByRole('region', { name: 'Account status for alice@example.test', exact: true })
        .getByRole('button', { name: '1 uploads waiting', exact: true }).click();
      await selectedPending(page, 'alice', 'upload', waitingId);
      assert.equal(await page.locator('[data-pending-key="upload:file"]').getAttribute('aria-pressed'), 'false', 'Waiting category selected the older completed upload');
      assert.equal(await uploadDetail.getByRole('status').filter({ hasText: /· Completed$/ }).count(), 0, 'Waiting category opened Completed instead of waiting work');
      await captureEvidence(page, backend + '-completed-before-waiting-upload');
      await external('offline', { id: 'alice', value: false });
      await external('sync', { id: 'alice' });
      await until('new mounted upload completes', async () => {
        const state = await external('snapshot');
        const uploads = state.accounts.find(account => account.identity.id === 'alice').uploads;
        return uploads.some(upload => upload.entry_id === waitingId && upload.state === 'Uploaded')
          && uploads.every(upload => upload.state === 'Uploaded');
      });
      await button(page, 'All accounts');
      await external('remove', { id: 'alice' });
      await external('connect', { id: 'alice', namespace: true });
      await button(page, 'Refresh health');
      await pendingCategories(page, await external('snapshot'), { uploads: 0, conflicts: 0, namespace: 0, discovery: 0 });
    }
    for (const id of ['bob', 'carol', 'dave']) await external('connect', { id });
    await button(page, 'Refresh health');
    for (const id of ['alice', 'bob', 'carol', 'dave']) await visible(page, id + '@example.test');
    await pendingTotal(page, 0);
    await external(unmounted ? 'activate-refused' : 'activate', { id: 'carol' });
    await external('unmount', { id: 'carol' });
    await button(page, 'Refresh health');
    await page.locator('[data-account-id="carol"]').getByRole('button', { name: /Open Overview/ }).waitFor();
    const changingCard = page.locator('mat-card[data-account-id="carol"]');
    await changingCard.getByRole('button', { name: /Open Overview/ }).focus();
    await external('revoke', { id: 'carol' });
    // Refresh without moving keyboard focus away from the account.
    await page.getByRole('button', { name: 'Refresh health', exact: true }).evaluate(node => node.click());
    await changingCard.getByRole('button', { name: 'Reconnect on Overview' }).waitFor();
    assert(await changingCard.getByRole('button', { name: /Open Overview/ }).evaluate(node => node === document.activeElement), 'Health regrouping lost keyboard focus');
    const revoked = await external('snapshot');
    const revokedCarol = revoked.accounts.find(account => account.identity.id === 'carol');
    const revokedCategories = { uploads: 0, conflicts: 0, namespace: 0, discovery: 1 };
    assert.equal(revokedCarol.needs_reconnect, true, 'Revoked account did not request reconnect');
    assert.equal(Object.keys(revokedCarol.discovery_holds).length, revokedCategories.discovery, 'Revoked discovery hold was lost');
    await pendingCategories(page, revoked, revokedCategories);
    await changingCard.getByRole('button', { name: '0 uploads waiting', exact: true }).waitFor();
    await changingCard.getByRole('button', { name: '0 conflicts', exact: true }).waitFor();
    await changingCard.getByRole('button', { name: revokedCategories.discovery + ' held operations', exact: true }).waitFor();
    await openAccount(page, 'carol@example.test');
    await selectedAccount(page, 'carol', 'Overview');
    await page.getByRole('button', { name: /Reconnect/ }).first().waitFor();
    assert.equal(await page.getByText(/fully synced|healthy/i, { exact: true }).count(), 0, 'Reconnect-required account was labelled healthy');
    await button(page, 'All accounts');
    await external(unmounted ? 'activate-refused' : 'activate', { id: 'alice' });
    await external(unmounted ? 'activate-refused' : 'activate', { id: 'bob' });
    if (!unmounted) await external('hydrate', { id: 'bob' });
    await external('offline', { id: 'bob', value: true });
    await button(page, 'Refresh health');
    await pendingCategories(page, await external('snapshot'), revokedCategories);
    const offlineCard = page.locator('mat-card[data-account-id="bob"]');
    for (const label of ['0 uploads waiting', '0 conflicts', '0 held operations']) {
      await offlineCard.getByRole('button', { name: label, exact: true }).waitFor();
    }
    await offlineCard.getByText('Work offline is on', { exact: true }).waitFor();
    await openAccount(page, 'bob@example.test');
    await selectedAccount(page, 'bob', 'Overview');
    await visible(page, 'Work offline');
    assert.equal(await page.getByText(/fully synced|healthy/i, { exact: true }).count(), 0, 'Offline with no work was labelled healthy');
    await button(page, 'All accounts');
    await external('offline', { id: 'bob', value: true });
    await external('paused', { id: 'bob', value: true });
    if (!unmounted) await external('save', { id: 'bob' });
    await button(page, 'Refresh health');
    await visible(page, 'Needs attention');
    await page.locator('[data-account-id="bob"]').getByRole('button', { name: /Open Overview/ }).focus();
    await page.keyboard.press('Enter');
    await until('route focuses workspace heading', () => page.locator('#workspace-heading').evaluate(node => document.activeElement === node));
    await visible(page, 'bob@example.test');
    if (!unmounted) await page.getByRole('button', { name: '1 uploads waiting', exact: true }).waitFor();
    else await visible(page, 'Mount failed');
    await visible(page, 'Work offline');
    await visible(page, 'Paused');
    await visible(page, 'Last successful');
    await external('offline', { id: 'alice', value: true });
    const before = await external('snapshot');
    for (const [label, heading] of [['Pending work', 'Pending work'], ['Account settings', 'Account settings']]) {
      await button(page, label);
      await selectedAccount(page, 'bob', heading);
      const status = page.getByRole('region', { name: 'Account status for bob@example.test', exact: true });
      const disclosure = status.locator('.task-status-details');
      if (!await disclosure.evaluate(node => node.open)) await disclosure.locator('summary').click();
      await status.getByRole('button', { name: unmounted ? '0 uploads waiting' : '1 uploads waiting', exact: true }).waitFor();
      await status.getByRole('button', { name: '0 conflicts', exact: true }).waitFor();
      await status.getByRole('button', { name: '0 held operations', exact: true }).waitFor();
      await status.getByText('Paused', { exact: true }).waitFor();
      await status.getByText('Work offline is on', { exact: true }).waitFor();
      await status.getByText('No reconnect requested', { exact: true }).waitFor();
      await status.getByText('Last successful check', { exact: true }).waitFor();
    }
    const after = await external('snapshot');
    assert.deepEqual(safetyState(after), safetyState(before), 'Opening targeted controls changed engine safety state');
    await external('offline', { id: 'alice', value: false });
    await page.getByRole('button', { name: 'All accounts', exact: true }).click();
    await openAccount(page, 'carol@example.test');
    await external('remove', { id: 'carol' });
    await button(page, 'Refresh health');
    await visible(page, 'no longer connected');
    await page.getByRole('button', { name: 'All accounts', exact: true }).click();
    await external('connect', { id: 'carol' });
    // Real mounted save + concurrent external cloud edit produces a daemon conflict.
    if (!unmounted) {
      await external('conflict', { id: 'bob' });
      await button(page, 'Refresh health');
      await page.getByRole('button', { name: '1 conflicts', exact: true }).waitFor();
    }
    if (!unmounted) {
      await external('paused', { id: 'alice', value: true });
      await external('hydrate', { id: 'alice', namespace: true });
      await external('offline', { id: 'alice', value: true });
      await external('save', { id: 'alice' });
      await external('namespace', { id: 'alice' });
      await button(page, 'Refresh health');
      // Carol's revoked account was removed and freshly connected above: its
      // discovery hold must not survive. Count both real uploads (not unique
      // files), the conflict and namespace hold, excluding completed uploads.
      const state = await external('snapshot');
      await pendingCategories(page, state, { uploads: 2, conflicts: 1, namespace: 1, discovery: 0 });
      for (const [label, expectedId, kind] of [['1 uploads waiting', 'alice', 'upload'], ['1 conflicts', 'bob', 'conflict'], ['1 held operations', 'alice', 'namespace']]) {
        const category = page.locator('[data-account-id="' + expectedId + '"]').getByRole('button', { name: label, exact: true });
        await category.click();
        await page.getByRole('heading', { name: 'Pending work', exact: true }).waitFor();
        const id = await page.locator('[data-selected-account-id]').getAttribute('data-selected-account-id');
        assert.equal(id, expectedId, 'Category inspected an unrelated account');
        assert.equal(await page.getByRole('button', { name: 'Pending work', exact: true }).getAttribute('aria-current'), 'page', 'Selected destination is not exposed accessibly');
        await visible(page, id + '@example.test');
        await selectedPending(page, expectedId, kind);
        if (expectedId === 'alice') {
          // Re-enter the category from the same queue with an unrelated detail
          // already selected: routing alone must not leave the old detail open.
          const otherKind = kind === 'upload' ? 'namespace' : 'upload';
          const otherId = otherKind === 'namespace' ? 'intent' : 'file';
          await page.locator('[data-pending-key="' + otherKind + ':' + otherId + '"]').click();
          await selectedPending(page, expectedId, otherKind);
          const status = page.getByRole('region', { name: 'Account status for alice@example.test', exact: true });
          const disclosure = status.locator('.task-status-details');
          if (!await disclosure.evaluate(node => node.open)) await disclosure.locator('summary').click();
          await status.getByRole('button', { name: label, exact: true }).click();
          await selectedPending(page, expectedId, kind);
        }
        await button(page, 'All accounts');
      }
      assert.deepEqual(safetyState(await external('snapshot')), safetyState(state), 'Status inspection mutated retained work or account policy');
      await external('offline', { id: 'alice', value: false });
    }
    await external('hold', { id: 'alice', value: true });
    await external('sync', { id: 'alice' });
    await button(page, 'Refresh health');
    // Explicit metadata checks remain available while uploads are paused;
    // the summary can correctly continue to report pause or retained problems.
    const checkingAccount = page.locator('mat-card[data-account-id="alice"]');
    await checkingAccount.getByText(/^Checking metadata…$/).waitFor();
    if (!unmounted) await checkingAccount.getByText('Paused', { exact: true }).waitFor();
    await external('hold', { id: 'alice', value: false });
    await external('revoke', { id: 'alice' });
    await button(page, 'Refresh health');
    await visible(page, 'Reconnect');
    await captureEvidence(page, backend + '-four-light');
    const light = await page.locator('body').evaluate(node => getComputedStyle(node).backgroundColor);
    await openAccount(page, 'bob@example.test');
    const native = await external('a11y', { id: 'bob' });
    assert(native.some(name => name === 'All accounts'), 'Native AT-SPI did not expose All accounts');
    assert(native.some(name => name.includes('bob@example.test')), 'Native AT-SPI lost selected identity');
    fs.writeFileSync(path.join(root, backend + '-atspi.json'), JSON.stringify(native, null, 2));
    await external('native-back');
    await page.getByRole('heading', { name: 'All accounts', exact: true }).waitFor();
    await page.getByRole('button', { name: 'App preferences', exact: true }).focus();
    await page.keyboard.press('Enter');
    await page.getByRole('heading', { name: 'App preferences', exact: true }).waitFor();
    await visible(page, 'Login startup');
    await page.getByRole('button', { name: 'Refresh login startup', exact: true }).waitFor();
    await page.getByRole('button', { name: 'All accounts', exact: true }).click();
    await openAccount(page, 'bob@example.test');
    // Responsive reflow through the actual native BrowserWindow, not a browser mock.
    for (const [width, height] of [[360, 640], [640, 480], [1280, 800]]) {
      await app.evaluate(({ BrowserWindow }, dimensions) => {
        const window = BrowserWindow.getAllWindows()[0];
        window.setMinimumSize(0, 0); window.setMaximumSize(...dimensions); window.setContentSize(...dimensions); window.setResizable(false); window.hide();
      }, [width, height]);
      await app.evaluate(({ BrowserWindow }, dimensions) => {
        const window = BrowserWindow.getAllWindows()[0]; window.show(); window.setContentSize(...dimensions);
      }, [width, height]);
      await until('native window resized', () => page.evaluate(size => innerWidth === size[0] && innerHeight === size[1], [width, height]));
      assert(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), 'Horizontal overflow at ' + width);
      const layout = await page.evaluate(() => {
        const nav = document.querySelector('.navigation').getBoundingClientRect();
        const hero = document.querySelector('.workspace-hero').getBoundingClientRect();
        const heading = document.querySelector('.workspace-topline').getBoundingClientRect();
        const card = document.querySelector('.workspace mat-card').getBoundingClientRect();
        return { navigationTop: nav.top + scrollY, heroTop: hero.top + scrollY, heroLeft: hero.left, headingLeft: heading.left, cardLeft: card.left };
      });
      assert.equal(layout.heroLeft, layout.headingLeft, 'Workspace heading and summary are misaligned');
      assert.equal(layout.heroLeft, layout.cardLeft, 'Workspace cards have inconsistent outer margins');
      if (width >= 850) assert.equal(layout.navigationTop, layout.heroTop, 'Sidebar and workspace top margins differ');
      if (width < 850) {
        const { navigation, content } = await page.evaluate(() => {
          const nav = document.querySelector('nav[aria-label="Main navigation"]')?.getBoundingClientRect();
          const main = document.querySelector('main')?.getBoundingClientRect();
          return { navigation: nav && { y: nav.y, height: nav.height }, content: main && { y: main.y } };
        });
        assert(navigation && content && navigation.y + navigation.height <= content.y, 'Narrow navigation did not reflow above the workspace');
      }
      for (const label of ['All accounts', 'Pending work', 'Account settings', 'App preferences']) {
        const control = page.getByRole('button', { name: label, exact: true });
        await control.scrollIntoViewIfNeeded();
        const box = await control.boundingBox();
        assert(box && box.width >= 40 && box.height >= 40, label + ' has an undersized target');
      }
      await captureEvidence(page, `${backend}-${width}x${height}`, [width, height]);
    }
    await app.evaluate(({ BrowserWindow }) => BrowserWindow.getAllWindows()[0].webContents.setZoomFactor(2));
    await until('native 200% zoom applied', () => page.evaluate(() => innerWidth === 640 && innerHeight === 400));
    assert(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), 'Horizontal overflow at 200% zoom');
    await page.getByRole('button', { name: 'All accounts', exact: true }).focus();
    await page.keyboard.press('Enter');
    await page.getByRole('heading', { name: 'All accounts', exact: true }).waitFor();
    assert(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), 'All accounts overflows horizontally at 200% zoom');
    await captureEvidence(page, backend + '-200-percent', [640, 400]);
    await app.evaluate(({ BrowserWindow }) => BrowserWindow.getAllWindows()[0].webContents.setZoomFactor(1));
    await until('native 100% zoom restored', () => page.evaluate(() => innerWidth === 1280 && innerHeight === 800));
    await page.emulateMedia({ reducedMotion: 'reduce' });
    assert(await page.evaluate(() => matchMedia('(prefers-reduced-motion: reduce)').matches));
    await page.keyboard.press('Tab');
    assert.equal(await page.evaluate(() => document.getAnimations().filter(animation => animation.playState === 'running' && animation.effect?.getTiming().iterations === Infinity).length), 0, 'Reduced motion left an unbounded animation running');
    assert(await page.getByRole('navigation', { name: 'Main navigation', exact: true }).evaluate(node =>
      [node, ...node.querySelectorAll('button')].every(element =>
        [getComputedStyle(element), getComputedStyle(element, '::before'), getComputedStyle(element, '::after')].every(style =>
          style.transitionDuration.split(',').every(duration => parseFloat(duration) === 0) && style.animationName === 'none'))), 'Reduced-motion shell retains animated controls');
    const preferences = page.getByRole('button', { name: 'App preferences', exact: true });
    await preferences.focus();
    await page.keyboard.press('Tab');
    await page.keyboard.press('Shift+Tab');
    assert(await preferences.evaluate(node => node === document.activeElement), 'Keyboard navigation lost its place');
    const focus = await preferences.evaluate(node => {
      const style = getComputedStyle(node);
      const after = getComputedStyle(node, '::after');
      return [style, after].some(value => value.outlineStyle !== 'none' && parseFloat(value.outlineWidth) >= 3);
    });
    assert(focus, 'Keyboard focus has no visible 3px outline');
    await captureEvidence(page, backend + '-keyboard-reduced-motion', [1280, 800]);
    await app.close(); app = undefined;
    assert((await external('snapshot')).accounts.length === 4, 'Window close stopped daemon');
    page = await launch(true);
    await visible(page, 'bob@example.test');
    await until('dark appearance applied', () => page.evaluate(() => getComputedStyle(document.documentElement).colorScheme === 'dark'));
    const dark = await page.locator('body').evaluate(node => getComputedStyle(node).backgroundColor);
    const lastKnownPending = await page.getByRole('region', { name: 'Pending items across accounts', exact: true }).locator('strong').innerText();
    assert.notEqual(dark, light, 'Actual light/dark surfaces did not differ');
    await captureEvidence(page, backend + '-four-dark');
    fs.writeFileSync(path.join(root, backend + '-surfaces.json'), JSON.stringify({ light, dark }));
    await openAccount(page, 'bob@example.test');
    await selectedAccount(page, 'bob', 'Overview');
    await page.getByRole('button', { name: 'Resume', exact: true }).waitFor();
    await external('stop');
    await button(page, 'Refresh health');
    await visible(page, 'Saved health is stale');
    const staleHero = page.getByRole('region', { name: 'Pending items across accounts', exact: true });
    await staleHero.getByText(new RegExp('^Last known · ' + lastKnownPending + '\\s+pending items?$', 'i')).waitFor();
    await staleHero.getByText(/^As of .+ · Current counts unknown$/).waitFor();
    await visible(page, 'bob@example.test');
    assert.equal(await page.getByText(/^0\s+pending items?$/i).count(), 0, 'Stale health became a fresh zero');
    assert.equal(await page.getByText('No accounts connected', { exact: true }).count(), 0, 'Lost transport discarded saved identities');
    await captureEvidence(page, backend + '-stale-health');
    const savedReceipt = await page.getByRole('alert', { name: 'Connection problem', exact: true }).getByText(/^Last known health:/).innerText();
    const nextReceiptSecond = Math.floor(Date.now() / 1000) * 1000 + 1000;
    await until('distinct activity receipt time', () => Date.now() >= nextReceiptSecond);
    // Resume is available only on Overview, which polls every second. This
    // exercises real recovery but cannot isolate activity adoption from a
    // coincident health poll without controlling an internal transport seam.
    // Keep host scheduling out of the consumer verdict; record that coverage
    // limitation rather than imposing a sub-second performance requirement.
    await page.getByRole('button', { name: 'Resume', exact: true }).focus();
    const recoveryStarted = Date.now();
    await page.getByRole('button', { name: 'Retry connection', exact: true }).evaluate(node => node.click());
    await until('failed health refresh completed', async () => await page.getByRole('button', { name: 'Retry connection', exact: true }).getAttribute('aria-busy') === 'false');
    await external('start');
    const staleBeforeResume = await page.getByText('Saved health is stale', { exact: true }).count() === 1;
    await page.keyboard.press('Enter');
    await visible(page, /bob@example\.test: Background work resumed/);
    fs.writeFileSync(path.join(root, backend + '-activity-freshness.json'), JSON.stringify({
      staleBeforeResume, elapsedMilliseconds: Date.now() - recoveryStarted,
      isolation: 'Real daemon restart and Resume; Overview health polling may also adopt fresh health.'
    }, null, 2));
    assert.equal(await page.getByText('Saved health is stale', { exact: true }).count(), 0, 'Successful activity left health stale');
    assert.equal(await staleHero.getByText(/^Last known · /).count(), 0, 'Successful activity left aggregate marked last-known');
    assert.equal(await staleHero.getByText(/Current counts unknown/).count(), 0, 'Successful activity left counts unknown');
    await page.getByRole('button', { name: 'Refresh health', exact: true }).waitFor();
    await page.getByRole('button', { name: 'Pause', exact: true }).waitFor();
    await external('stop');
    await button(page, 'Refresh health');
    await visible(page, 'Saved health is stale');
    const activityReceipt = await page.getByRole('alert', { name: 'Connection problem', exact: true }).getByText(/^Last known health:/).innerText();
    assert.notEqual(activityReceipt, savedReceipt, 'Successful activity retained the old health receipt timestamp');
    await external('start');
    await page.getByRole('button', { name: 'Retry connection', exact: true }).click();
    await until('fresh state restored', async () => !(await page.getByText('Saved health is stale', { exact: true }).count()));
    await captureEvidence(page, backend + '-activity-restored-health');
    const restored = await external('snapshot');
    if (!unmounted) assert(restored.accounts.find(a => a.identity.id === 'bob').conflicts.length > 0, 'Restart lost durable conflict');
    else assert.equal(restored.accounts.find(a => a.identity.id === 'bob').paused, false, 'Successful Resume was not retained');
    await app.close(); app = undefined;
    console.log(`${unmounted ? 'DIAGNOSTIC ONLY — mounted acceptance NOT PASSED' : 'PASS'} ${backend}: zero/single/four accounts; duplicate-name identity; keyboard navigation; same-account settings navigation; changing accounts; checking/auth/offline/paused; native AT-SPI; light/dark; constrained native windows and zoom; stale/reconnect/restart; close preserves daemon.${unmounted ? ' Mount prerequisite refused; no pending-upload/conflict/mounted-byte coverage.' : ' Real pending upload/conflict and mounted durable save verified.'}`);
  } catch (error) {
    if (app && appProcess?.exitCode === null) {
      try {
        const page = await app.firstWindow();
        fs.writeFileSync(path.join(root, 'graphical-failure.html'), await page.content());
        fs.writeFileSync(path.join(root, 'graphical-failure-visible.txt'), await page.locator('body').innerText());
        fs.writeFileSync(path.join(root, 'graphical-failure-alerts.json'), JSON.stringify(await page.getByRole('alert').allTextContents(), null, 2));
        await captureEvidence(page, 'graphical-failure');
      } catch (captureError) { console.error('Failure evidence capture unavailable:', captureError); }
    }
    throw error;
  } finally {
    if (app && appProcess?.exitCode === null) await app.close();
    fixture.stdin.end();
    await new Promise((resolve, reject) => { if (fixture.exitCode !== null) return fixture.exitCode === 0 ? resolve() : reject(new Error('Fixture cleanup failed')); fixture.once('exit', code => code === 0 ? resolve() : reject(new Error('Fixture safe cleanup failed: ' + code))); });
  }
})().catch(error => { console.error(error); process.exitCode = 1; });
