'use strict';
// Black-box workspace acceptance. Only external Google/credential adapters are
// controlled. No renderer state injection, component mocks, or SQLite edits.
const { _electron: electron } = require('playwright-core');
const { spawn } = require('node:child_process');
const readline = require('node:readline');
const path = require('node:path');
const fs = require('node:fs');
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
let app;
let appProcess;
(async () => {
  try {
    const env = await external('start', process.argv.includes('--lifecycle') ? { lifecycle_engine: engine, graphical: __dirname, electron: require('electron') } : {});
    const backend = process.env.SYNCJETTY_WORKSPACE_BACKEND || 'wayland';
    const unmounted = process.argv.includes('--unmounted-diagnostics');
    assert(env[backend === 'wayland' ? 'WAYLAND_DISPLAY' : 'DISPLAY'], 'Required desktop backend unavailable');
    if (process.argv.includes('--cutover')) {
      assert(!unmounted, 'Graphical cutover acceptance requires real mounted FUSE');
      await require('./cutover-acceptance.cjs')({ external, until, root, backend, engine });
      return;
    }
    if (process.argv.includes('--cache')) {
      await require('./cache-acceptance.cjs')({ external, until, visible, button, launch, backend, root, resize: async size => { await app.evaluate(({ BrowserWindow }, dimensions) => BrowserWindow.getAllWindows()[0].setContentSize(...dimensions), size); } });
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
    if (process.argv.includes('--lifecycle')) {
      assert(!unmounted, 'Lifecycle acceptance requires real mounted FUSE; diagnostics is not a pass');
      await require('./lifecycle-acceptance.cjs')({ external, launch, until, root, backend,
        resize: async size => {
          await app.evaluate(({ BrowserWindow }, dimensions) => {
            const window = BrowserWindow.getAllWindows()[0]; window.setMinimumSize(0, 0); window.setMaximumSize(...dimensions); window.setContentSize(...dimensions); window.setResizable(false); window.hide();
          }, size);
          await app.evaluate(({ BrowserWindow }, dimensions) => { const window = BrowserWindow.getAllWindows()[0]; window.setContentSize(...dimensions); window.show(); }, size);
        },
        zoom: factor => app.evaluate(({ BrowserWindow }, value) => BrowserWindow.getAllWindows()[0].webContents.setZoomFactor(value), factor),
        nativeAction: label => external('native-workspace-action', { pid: app.process().pid, label }),
        close: async () => { if (app && appProcess.exitCode === null) await app.close(); app = undefined; },
        nativeClose: async () => { const process = app.process(); await app.evaluate(({ BrowserWindow }) => BrowserWindow.getAllWindows()[0].close()); await until('native controls process closed', () => process.exitCode !== null); app = undefined; } });
      return;
    }
    if (process.argv.includes('--disconnect')) {
      await require('./disconnect-acceptance.cjs')({ external, launch, until,
        close: async () => { await app.close(); app = undefined; }, root, backend });
      return;
    }
    if (process.argv.includes('--activity')) {
      const page = await launch();
      await require('./activity-acceptance.cjs')({ page, external, until, button, visible, root, backend });
      return;
    }
    await external('suspend', { value: true });
    let page = await launch();
    await visible(page, 'Loading account health');
    await external('suspend', { value: false });
    await visible(page, 'No accounts connected');
    await page.getByRole('button', { name: /Connect Google/ }).waitFor();
    if (process.argv.includes('--typed-conflicts')) {
      if (unmounted) throw new Error('Typed conflicts require real FUSE; diagnostics are not acceptance');
      await require('./typed-conflicts-acceptance.cjs')({ page, app, external, until, root, backend });
      return;
    }
    if (process.argv.includes('--conflicts')) {
      assert(!unmounted, 'Surviving-version acceptance requires real FUSE; diagnostics are not a pass');
      await require('./conflicts-acceptance.cjs')({ page, app, external, until, root, backend });
      return;
    }
    if (process.argv.includes('--pending-work')) {
      await require('./pending-acceptance.cjs')({ page, app, external, until, root, backend });
      return;
    }
    await external('connect', { id: 'alice' });
    await button(page, 'Refresh health');
    await visible(page, 'alice@example.test');
    await page.screenshot({ path: path.join(root, backend + '-single-light.png'), fullPage: true });
    for (const id of ['bob', 'carol', 'dave']) await external('connect', { id });
    await button(page, 'Refresh health');
    for (const id of ['alice', 'bob', 'carol', 'dave']) await visible(page, id + '@example.test');
    await external(unmounted ? 'activate-refused' : 'activate', { id: 'carol' });
    await external('unmount', { id: 'carol' });
    await button(page, 'Refresh health');
    await page.getByRole('button', { name: /Open Overview.*carol@example.test/ }).waitFor();
    const changingCard = page.locator('mat-card[data-account-id="carol"]');
    await changingCard.getByRole('button', { name: /Open Overview/ }).focus();
    await external('revoke', { id: 'carol' });
    // Refresh without moving keyboard focus away from the account.
    await page.getByRole('button', { name: 'Refresh health', exact: true }).evaluate(node => node.click());
    await changingCard.getByRole('button', { name: 'Reconnect on Overview' }).waitFor();
    assert(await changingCard.getByRole('button', { name: /Open Overview/ }).evaluate(node => node === document.activeElement), 'Health regrouping lost keyboard focus');
    await external(unmounted ? 'activate-refused' : 'activate', { id: 'alice' });
    await external(unmounted ? 'activate-refused' : 'activate', { id: 'bob' });
    if (!unmounted) await external('hydrate', { id: 'bob' });
    await external('offline', { id: 'bob', value: true });
    await external('paused', { id: 'bob', value: true });
    if (!unmounted) await external('save', { id: 'bob' });
    await button(page, 'Refresh health');
    await visible(page, 'Needs attention');
    await page.getByRole('button', { name: /Open Overview.*bob@example.test/ }).focus();
    await page.keyboard.press('Enter');
    await until('route focuses workspace heading', () => page.locator('#workspace-heading').evaluate(node => document.activeElement === node));
    await visible(page, 'bob@example.test');
    if (!unmounted) await visible(page, 'Saved locally');
    else await visible(page, 'Mount failed');
    await visible(page, 'Work offline');
    await visible(page, 'Paused');
    await visible(page, 'Last successful');
    await external('offline', { id: 'alice', value: true });
    const before = await external('snapshot');
    await button(page, 'Account settings');
    await page.getByRole('heading', { name: 'Account settings', exact: true }).waitFor();
    assert.equal(await page.locator('[data-selected-account-id]').getAttribute('data-selected-account-id'), 'bob');
    await button(page, 'Overview');
    const after = await external('snapshot');
    assert.deepEqual(after.accounts, before.accounts, 'Opening targeted controls changed engine state');
    await external('offline', { id: 'alice', value: false });
    await page.getByRole('button', { name: 'All accounts', exact: true }).click();
    await page.getByRole('button', { name: /Open Overview.*carol@example.test/ }).click();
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
    await external('hold', { id: 'alice', value: true });
    await external('sync', { id: 'alice' });
    await button(page, 'Refresh health');
    await visible(page, 'Checking metadata');
    await external('hold', { id: 'alice', value: false });
    await external('revoke', { id: 'alice' });
    await button(page, 'Refresh health');
    await visible(page, 'Reconnect');
    await page.screenshot({ path: path.join(root, backend + '-four-light.png'), fullPage: true });
    const light = await page.locator('body').evaluate(node => getComputedStyle(node).backgroundColor);
    await page.getByRole('button', { name: /Open Overview.*bob@example.test/ }).click();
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
    await page.getByRole('button', { name: /Open Overview.*bob@example.test/ }).click();
    // Responsive reflow through the actual native BrowserWindow, not a browser mock.
    for (const [width, height] of [[360, 640], [640, 480], [1280, 800]]) {
      await app.evaluate(({ BrowserWindow }, size) => BrowserWindow.getAllWindows()[0].setContentSize(...size), [width, height]);
      await until('native window resized', async () => (await page.evaluate(() => innerWidth)) === width);
      assert(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), 'Horizontal overflow at ' + width);
      await page.screenshot({ path: path.join(root, `${backend}-${width}x${height}.png`), fullPage: true });
    }
    await app.evaluate(({ BrowserWindow }) => BrowserWindow.getAllWindows()[0].webContents.setZoomFactor(2));
    assert(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), 'Horizontal overflow at 200% zoom');
    await app.evaluate(({ BrowserWindow }) => BrowserWindow.getAllWindows()[0].webContents.setZoomFactor(1));
    await app.close(); app = undefined;
    assert((await external('snapshot')).accounts.length === 4, 'Window close stopped daemon');
    page = await launch(true);
    await visible(page, 'bob@example.test');
    await until('dark appearance applied', () => page.evaluate(() => getComputedStyle(document.documentElement).colorScheme === 'dark'));
    const dark = await page.locator('body').evaluate(node => getComputedStyle(node).backgroundColor);
    assert.notEqual(dark, light, 'Actual light/dark surfaces did not differ');
    await page.screenshot({ path: path.join(root, backend + '-four-dark.png'), fullPage: true });
    fs.writeFileSync(path.join(root, backend + '-surfaces.json'), JSON.stringify({ light, dark }));
    await external('stop');
    await button(page, 'Refresh health');
    await visible(page, 'Saved health is stale');
    await visible(page, 'bob@example.test');
    await external('start');
    await page.getByRole('button', { name: /Retry/ }).click();
    await until('fresh state restored', async () => !(await page.getByText('Saved health is stale', { exact: true }).count()));
    const restored = await external('snapshot');
    if (!unmounted) assert(restored.accounts.find(a => a.identity.id === 'bob').conflicts.length > 0, 'Restart lost durable conflict');
    else assert(restored.accounts.find(a => a.identity.id === 'bob').paused, 'Restart lost account preference');
    await app.close(); app = undefined;
    console.log(`${unmounted ? 'DIAGNOSTIC ONLY — mounted acceptance NOT PASSED' : 'PASS'} ${backend}: zero/single/four accounts; duplicate-name identity; keyboard navigation; same-account settings navigation; changing accounts; checking/auth/offline/paused; native AT-SPI; light/dark; constrained native windows and zoom; stale/reconnect/restart; close preserves daemon.${unmounted ? ' Mount prerequisite refused; no pending-upload/conflict/mounted-byte coverage.' : ' Real pending upload/conflict and mounted durable save verified.'}`);
  } catch (error) {
    if (app && appProcess?.exitCode === null) {
      try {
        const page = await app.firstWindow();
        fs.writeFileSync(path.join(root, 'graphical-failure.html'), await page.content());
        fs.writeFileSync(path.join(root, 'graphical-failure-visible.txt'), await page.locator('body').innerText());
        fs.writeFileSync(path.join(root, 'graphical-failure-alerts.json'), JSON.stringify(await page.getByRole('alert').allTextContents(), null, 2));
        await page.screenshot({ path: path.join(root, 'graphical-failure.png'), fullPage: true });
      } catch (captureError) { console.error('Failure evidence capture unavailable:', captureError); }
    }
    throw error;
  } finally {
    if (app && appProcess?.exitCode === null) await app.close();
    fixture.stdin.end();
    await new Promise((resolve, reject) => { if (fixture.exitCode !== null) return fixture.exitCode === 0 ? resolve() : reject(new Error('Fixture cleanup failed')); fixture.once('exit', code => code === 0 ? resolve() : reject(new Error('Fixture safe cleanup failed: ' + code))); });
  }
})().catch(error => { console.error(error); process.exitCode = 1; });
