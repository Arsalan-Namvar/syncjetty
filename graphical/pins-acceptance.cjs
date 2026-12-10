'use strict';
// Actual Material controls -> production helper/IPC/daemon/persistence/FUSE.
// Only credentials, provider, disk-space and desktop adapters are controlled.
const { _electron: electron } = require('playwright-core');
const { spawn } = require('node:child_process');
const readline = require('node:readline');
const path = require('node:path');
const fs = require('node:fs');
const os = require('node:os');
const assert = require('node:assert/strict');
const engine = process.env.SYNCJETTY_ENGINE;
const executable = process.env.SYNCJETTY_SETTINGS_FIXTURE;
assert(engine && path.isAbsolute(engine), 'Set absolute SYNCJETTY_ENGINE');
assert(executable && path.isAbsolute(executable), 'Set absolute SYNCJETTY_SETTINGS_FIXTURE');
const backend = process.env.SYNCJETTY_WORKSPACE_BACKEND || 'wayland';
assert(['wayland', 'x11'].includes(backend), 'Use wayland or x11');
assert(process.env[backend === 'wayland' ? 'WAYLAND_DISPLAY' : 'DISPLAY'], 'Required real display missing; not a pass');
assert(fs.existsSync('/dev/fuse'), 'Real FUSE required; not a pass');
const root = fs.mkdtempSync(path.join(os.tmpdir(), 'syncjetty-92-'));
console.log('Private pin evidence:', root);
const fixture = spawn('python3', [path.join(__dirname, '../tests/support/workspace.py'), executable, root], { stdio: ['pipe', 'pipe', 'inherit'] });
let waiting;
readline.createInterface({ input: fixture.stdout }).on('line', line => {
  assert(waiting, 'Unexpected fixture output');
  const pending = waiting; waiting = undefined; clearTimeout(pending.timer);
  try { const result = JSON.parse(line); if ('error' in result) pending.reject(new Error(result.error)); else pending.resolve(result.ok); }
  catch (error) { pending.reject(error); }
});
fixture.on('exit', code => { if (waiting) { clearTimeout(waiting.timer); waiting.reject(new Error('Fixture exited: ' + code)); waiting = undefined; } });
function external(action, values = {}) {
  assert(!waiting);
  return new Promise((resolve, reject) => {
    waiting = { resolve, reject, timer: setTimeout(() => { waiting = undefined; reject(new Error('Fixture timeout: ' + action)); }, 15000) };
    fixture.stdin.write(JSON.stringify({ action, ...values }) + '\n');
  });
}
async function until(description, predicate) {
  const deadline = Date.now() + 12000;
  while (Date.now() < deadline) { if (await predicate()) return; await new Promise(resolve => setTimeout(resolve, 60)); }
  throw new Error('Timed out: ' + description);
}
let app;
(async () => {
  try {
    const env = await external('start');
    for (const id of ['alice', 'bob']) {
      await external('connect', { id }); await external('pins-seed', { id });
      await external('activate-files', { id }); // Fails hard if real mounting is unavailable.
    }
    app = await electron.launch({ args: [__dirname, '--engine', engine, '--ozone-platform=' + backend, '--force-renderer-accessibility'], env, executablePath: require('electron'), timeout: 15000 });
    const page = await app.firstWindow(); page.setDefaultTimeout(12000);
    const click = name => page.getByRole('button', { name, exact: true }).click();
    const text = value => page.getByText(value, { exact: false }).first().waitFor();
    const account = async id => (await external('snapshot')).accounts.find(a => a.identity.id === id);
    const pin = async id => (await account('alice')).pins.find(p => p.entry_id === id);
    const available = id => until('durable available pin ' + id, async () => { const p = await pin(id); return p && typeof p.state === 'object' && 'Available' in p.state; });
    const absent = id => until('removed pin intent ' + id, async () => !await pin(id));
    const select = async id => { const row = page.locator('sj-files [data-item-id="' + id + '"]'); await row.focus(); await page.keyboard.press('Enter'); await until('rendered selection ' + id, async () => await row.getAttribute('aria-pressed') === 'true'); };
    const make = async id => { await select(id); await click('Make available offline'); };
    const unpin = async id => { await select(id); await click('Remove offline pin'); await absent(id); };
    const files = async () => { await click('Files'); await click('Refresh folder'); await text('ordinary.bin'); };
    const policy = async name => { await click('Overview'); await click(name); await click('Files'); await text('ordinary.bin'); };
    const mark = (name, value) => external('pins-marker', { name, value });
    const bytes = id => [...Buffer.from('alice:' + id + ':durable pin bytes\0')];
    const read = async (location, expected) => assert.deepEqual((await external('read-file', { path: location })).bytes, expected, 'Mounted exact bytes: ' + location);
    const constrainedDetails = async () => {
      const detail = page.locator('sj-files mat-card[aria-label="Selected item detail"]');
      const inspect = async name => {
        assert(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), 'Pin detail overflow at ' + name);
        await click('Read selected details');
        await until('pin detail focus ' + name, () => detail.locator('h3').evaluate(node => document.activeElement === node));
        const content = await detail.innerText();
        assert.match(content, /alice@example\.test/);
        assert.match(content, /Offline pin · failed/); assert.match(content, /0\/2 ordinary files available/);
        assert.match(content, /Not fully available offline/);
        assert(await exceptions.locator('p strong').count() <= 40, 'Unbounded constrained exceptions');
        for (const action of ['Make available offline', 'Remove offline pin', 'Next offline exceptions']) {
          const button = detail.getByRole('button', { name: action, exact: true });
          await button.scrollIntoViewIfNeeded();
          assert(await button.isVisible(), 'Pin action hidden at ' + name + ': ' + action);
          assert(await button.evaluate(node => {
            const rect = node.getBoundingClientRect();
            return rect.width >= 40 && rect.height >= 40 && rect.left >= 0 && rect.right <= innerWidth && rect.top >= 0 && rect.bottom <= innerHeight;
          }), 'Pin action clipped at ' + name + ': ' + action);
        }
        await detail.locator('h3').scrollIntoViewIfNeeded();
        const evidence = await app.evaluate(async ({ BrowserWindow }) => {
          const image = await BrowserWindow.getAllWindows()[0].webContents.capturePage();
          if (image.isEmpty()) throw new Error('Empty native pin capture');
          const bitmap = image.toBitmap(); const first = bitmap.readUInt32LE(0); let varied = false;
          for (let offset = 4; offset < bitmap.length; offset += 4) if (bitmap.readUInt32LE(offset) !== first) { varied = true; break; }
          return { png: image.toPNG().toString('base64'), varied };
        });
        assert(evidence.varied, 'Native pin capture was blank');
        const appearance = await page.evaluate(() => document.documentElement.dataset.appearance);
        fs.writeFileSync(path.join(root, `${backend}-pins-${appearance}-${name}.png`), Buffer.from(evidence.png, 'base64'));
      };
      for (const [width, height] of [[360, 640], [640, 480], [1280, 800]]) {
        await app.evaluate(({ BrowserWindow }, size) => {
          const window = BrowserWindow.getAllWindows()[0];
          window.setMinimumSize(0, 0); window.setMaximumSize(...size); window.setContentSize(...size); window.setResizable(false); window.hide();
        }, [width, height]);
        await new Promise(resolve => setTimeout(resolve, 100));
        await app.evaluate(({ BrowserWindow }, size) => { const window = BrowserWindow.getAllWindows()[0]; window.setContentSize(...size); window.show(); }, [width, height]);
        await until('native pin window resize', () => page.evaluate(([w, h]) => innerWidth === w && innerHeight === h, [width, height]));
        await until('pin responsive layout', () => page.evaluate(expected => matchMedia('(max-width: 849px)').matches === (expected < 850), width));
        await inspect(`${width}x${height}`);
      }
      await app.evaluate(({ BrowserWindow }) => BrowserWindow.getAllWindows()[0].webContents.setZoomFactor(2));
      await until('pin detail 200 percent zoom', () => page.evaluate(() => innerWidth === 640 && innerHeight === 400));
      await inspect('200-percent');
      await app.evaluate(({ BrowserWindow }) => BrowserWindow.getAllWindows()[0].webContents.setZoomFactor(1));
      await until('pin detail zoom restored', () => page.evaluate(() => innerWidth === 1280 && innerHeight === 800));
    };
    const cloudBefore = await external('pins-remote');
    const bobBefore = await account('bob');
    await page.getByRole('button', { name: /Open Overview.*alice@example.test/ }).click();
    await files();
    assert(await page.locator('sj-files [data-item-id]').count() <= 50);

    // Durable intent is accepted while paused, but no background fetch starts.
    const pausedNetwork = await external('network');
    await make('a-file'); await text('Offline pin · queued');
    await make('pin-readonly'); await text('Offline pin · queued');
    assert.deepEqual(await external('network'), pausedNetwork, 'Pause allowed pin downloads');
    await policy('Resume'); await available('a-file'); await available('pin-readonly');
    await select('a-file'); await text('1/1 ordinary files available');
    await text(bytes('a-file').length + ' downloaded bytes');
    await read('ordinary.bin', bytes('a-file')); await read('read-only.bin', bytes('pin-readonly'));
    await make('pin-link'); await available('pin-link');
    await policy('Work offline');
    await read('Target shortcut', bytes('pin-target'));
    const offlineNetwork = await external('network');
    await make('pin-cold'); await text('Offline pin · queued');
    assert((await external('read-file', { path: 'cold.bin' })).errno, 'Uncached offline file returned fake bytes');
    await policy('Pause'); await policy('Resume');
    assert((await account('alice')).work_offline, 'Resume switched account online');
    assert.deepEqual(await external('network'), offlineNetwork, 'Work offline contacted provider');
    await unpin('pin-cold');
    await unpin('pin-link'); await read('Target shortcut', bytes('pin-target'));
    // Pending content remains the only durable version after removing intent.
    await external('edit-pinned-offline');
    await unpin('a-file');
    await read('ordinary.bin', [...Buffer.from('pinned offline edit awaiting upload\0\xff', 'latin1')]);
    assert((await account('alice')).uploads.some(u => u.entry_id === 'a-file' && u.state !== 'Uploaded'));
    assert.deepEqual(await external('pins-remote'), cloudBefore, 'Unpin mutated remote entries/content');
    await click('Account settings'); await click('Clean cache…');
    await page.getByRole('heading', { name: 'Remove eligible local copies for alice@example.test?', exact: true }).waitFor();
    await click('Remove eligible local copies');
    await until('cleanup preserves pending upload and remaining pin', async () => {
      const current = await account('alice');
      return current.cache_usage.reclaimable_bytes === 0 && current.uploads.some(u => u.entry_id === 'a-file' && u.state !== 'Uploaded');
    });
    await read('ordinary.bin', [...Buffer.from('pinned offline edit awaiting upload\0\xff', 'latin1')]);
    await read('read-only.bin', bytes('pin-readonly'));
    assert((await external('read-file', { path: 'Target shortcut' })).errno, 'Unpinned eligible shortcut copy survived explicit cleanup');
    assert.deepEqual(await external('pins-remote'), cloudBefore, 'Cache eviction deleted remote content');
    await click('Files'); await text('ordinary.bin');
    await policy('Pause'); // Keep pending upload retained while later checks run online.
    await policy('Work offline');

    // Tree progress is genuine partial provider data, never simulated UI state.
    await mark('pins-hold-download', true);
    await make('pin-folder');
    await policy('Resume');
    await until('partially written download is visible', async () => {
      const p = await pin('pin-folder');
      return p?.progress?.entries.some(e => e.entry_id === 'pin-slow' && typeof e.state === 'object' && e.state.Downloading?.bytes === 5);
    });
    await select('pin-folder'); await text('Offline pin · downloading'); await text('Not fully available offline');
    await mark('pins-interrupt-download', true);
    await until('interrupted transfer retained as failed', async () => { const p = await pin('pin-folder'); return p && typeof p.state === 'object' && 'Error' in p.state; });
    await text('Offline pin · failed');
    await policy('Pause');
    fs.writeFileSync(path.join(root, backend + '-interrupted.json'), JSON.stringify(await external('snapshot'), null, 2));
    await external('stop'); await external('start');
    await external('mount', { id: 'alice' }); await external('mount', { id: 'bob' });
    assert(await pin('pin-folder'), 'Interrupted intent lost on daemon restart');
    await click('Refresh folder'); await select('pin-folder'); await text('Not fully available offline');
    await mark('pins-interrupt-download', false); await mark('pins-hold-download', false);
    await policy('Resume'); await make('pin-folder'); await available('pin-folder');
    await read('Pinned folder/child.bin', bytes('pin-child')); await read('Pinned folder/slow.bin', bytes('pin-slow'));
    await select('pin-folder'); await text('2/2 ordinary files available');
    await external('pins-future');
    await select('pin-folder'); await click('Browse selected folder'); await click('Refresh folder'); await text('future.bin');
    await until('future descendant joins durable folder intent', async () => (await pin('pin-folder'))?.progress?.entries.some(e => e.entry_id === 'pin-future' && typeof e.state === 'object' && 'Available' in e.state));
    await read('Pinned folder/future.bin', [...Buffer.from('future descendant durable bytes\0')]);
    await click('Back to parent folder'); await select('pin-folder'); await text('3/3 ordinary files available');
    await mark('partial-scope-pin-nested', true);
    await click('Browse selected folder'); await select('pin-nested'); await click('Browse selected folder');
    await click('Refresh folder'); await text('Partial discovery');
    await click('Back to parent folder'); await click('Back to parent folder'); await select('pin-folder');
    await text('discovery pending'); await text('Not fully available offline');
    const partialTree = await pin('pin-folder');
    assert.equal(partialTree.progress.discovery_complete, false, 'Nested partial discovery was falsely complete');
    assert(!partialTree.state.Available, 'Partial discovery advertised complete offline tree');
    await mark('partial-scope-pin-nested', false);
    await click('Browse selected folder'); await select('pin-nested'); await click('Browse selected folder');
    await click('Refresh folder'); await text('Empty folder — complete discovered listing.');
    await click('Back to parent folder'); await click('Back to parent folder'); await make('pin-folder'); await available('pin-folder');
    await unpin('pin-folder');

    // Same-account inaccessible target must not borrow Bob's credentials.
    await make('pin-broken');
    await until('inaccessible shortcut exception', async () => (await pin('pin-broken'))?.progress?.exceptions.length > 0);
    await text('Offline pin · failed'); await text('Offline exceptions');
    assert(!(await external('network')).includes('bob download bob-only'));
    await unpin('pin-broken');
    await make('pin-exceptions');
    await until('all exceptional descendants inspected', async () => (await pin('pin-exceptions'))?.progress?.exceptions.length >= 48);
    const exceptionalProgress = (await pin('pin-exceptions')).progress;
    assert.equal(exceptionalProgress.entries.length, 2, 'Held ordinary files missing from totals, or browser documents counted as ordinary');
    assert(exceptionalProgress.entries.every(entry => typeof entry.state === 'object' && 'Error' in entry.state));
    assert.equal(exceptionalProgress.discovery_complete, true, 'Fully inspected browser/name/download exceptions falsely left discovery pending');
    await select('pin-exceptions'); await click('Refresh offline exceptions');
    await text('0/2 ordinary files available');
    const exceptions = page.getByRole('region', { name: 'Offline pin exceptions', exact: true });
    await until('first exception page', async () => (await exceptions.innerText()).includes('1–40 of'));
    assert(await exceptions.locator('p strong').count() <= 40, 'Unbounded exception rendering');
    let exceptionText = await exceptions.innerText();
    await click('Next offline exceptions');
    await until('second exception page', async () => (await exceptions.innerText()).includes('41–'));
    exceptionText += await exceptions.innerText();
    assert.match(exceptionText, /browser only/i); assert.match(exceptionText, /cycle/i);
    assert.match(exceptionText, /name|Linux|slash/i); assert.match(exceptionText, /Download denied/i);
    await click('Previous offline exceptions');
    assert(!((await pin('pin-exceptions')).state.Available), 'Exceptional tree advertised offline readiness');
    await until('first exception page restored', async () => (await exceptions.innerText()).includes('1–40 of'));
    for (const appearance of ['Light', 'Dark']) {
      await click('App preferences');
      await page.getByRole('radiogroup', { name: 'Appearance', exact: true }).getByRole('radio', { name: appearance, exact: true }).check();
      await until('saved pin appearance', () => page.getByText('Preferences saved.', { exact: true }).isVisible());
      await click('Files'); await select('pin-exceptions'); await click('Refresh offline exceptions');
      await constrainedDetails();
    }
    await unpin('pin-exceptions');

    await external('low-space', { value: true }); await make('pin-space');
    await until('low-space pin failed', async () => { const p = await pin('pin-space'); return p && typeof p.state === 'object' && 'Error' in p.state; });
    await text('Offline pin · failed');
    await page.locator('sj-files mat-card[aria-label="Selected item detail"] .failure-banner').filter({ hasText: /Low disk space/i }).waitFor();
    await policy('Work offline'); await read('read-only.bin', bytes('pin-readonly'));
    await external('low-space', { value: false }); await policy('Work offline');
    await make('pin-space'); await available('pin-space'); await read('space.bin', bytes('pin-space'));
    await unpin('pin-space'); await unpin('pin-readonly');
    await policy('Pause'); await policy('Work offline');
    const cloudAfter = await external('pins-remote');
    assert(Object.values(cloudAfter).every(record => !record.trashed), 'Pin management deleted remote entries');
    assert.deepEqual(await account('bob'), bobBefore, 'Alice pin actions changed Bob');
    // Policy navigation remounts Files and intentionally clears row selection.
    await select('pin-readonly'); await click('Read selected details');
    const native = await external('a11y', { id: 'alice', required: ['Make available offline', 'Remove offline pin'] });
    fs.writeFileSync(path.join(root, backend + '-pins-atspi.json'), JSON.stringify(native, null, 2));
    fs.writeFileSync(path.join(root, backend + '-pins-final.json'), JSON.stringify(await external('snapshot'), null, 2));
    await page.screenshot({ path: path.join(root, backend + '-pins.png'), fullPage: true });
    console.log(`PASS ${backend}: actual accessible Material file/folder/shortcut pin+unpin; readonly; account isolation; exact mounted bytes; Pause/offline; pending retention; partial download/interruption/restart; future descendants; partial discovery; bounded browser/cycle/name/permission exceptions; low-space failure/retry; native AT-SPI pin actions; constrained details at 360x640, 640x480 and 200% zoom.`);
  } finally {
    if (app) await app.close();
    fixture.stdin.end();
    await new Promise((resolve, reject) => { if (fixture.exitCode !== null) return fixture.exitCode === 0 ? resolve() : reject(new Error('Fixture cleanup failed')); fixture.once('exit', code => code === 0 ? resolve() : reject(new Error('Safe fixture cleanup failed: ' + code))); });
  }
})().catch(error => { console.error(error); process.exitCode = 1; });
