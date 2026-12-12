'use strict';
// Actual Material controls -> production host/helper -> public daemon -> durable
// state and real FUSE. Only provider/credentials/default opener are external.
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
assert(fs.existsSync('/dev/fuse'), 'Real FUSE required; missing prerequisite is not a pass');
const root = fs.mkdtempSync(path.join(os.tmpdir(), 'syncjetty-91-'));
console.log('Private Search evidence:', root);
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
    const backend = process.env.SYNCJETTY_WORKSPACE_BACKEND || 'wayland';
    assert(['wayland', 'x11'].includes(backend), 'Use wayland or x11');
    assert(env[backend === 'wayland' ? 'WAYLAND_DISPLAY' : 'DISPLAY'], 'Required display missing; not a pass');
    for (const id of ['alice', 'bob']) {
      await external('connect', { id }); await external('search-seed', { id });
      const account = await external('activate-files', { id });
      assert.equal(account.mount, 'Mounted', 'Required real mount not established');
    }
    // Connected but never activated: no discovered inventory is not an empty Drive.
    await external('connect', { id: 'charlie' });
    app = await electron.launch({ args: [__dirname, '--engine', engine, '--ozone-platform=' + backend, '--force-renderer-accessibility'], env, executablePath: require('electron'), timeout: 15000 });
    const page = await app.firstWindow(); page.setDefaultTimeout(12000);
    const rendererErrors = [];
    page.on('pageerror', error => rendererErrors.push(error.stack || error.message));
    page.on('console', message => { if (message.type() === 'error') rendererErrors.push(message.text()); });
    const click = name => page.getByRole('button', { name, exact: true }).click();
    const text = value => page.getByText(value, { exact: false }).first().waitFor();
    const files = page.getByRole('region', { name: 'Account Files', exact: true });
    const results = page.getByRole('region', { name: 'Filename search results', exact: true });
    const coverage = page.getByRole('region', { name: 'Search discovery coverage', exact: true });
    const rows = files.locator('[data-search-item-id]');
    const row = (account, item) => files.locator(`[data-search-account-id="${account}"][data-search-item-id="${item}"]`);
    const detail = page.getByLabel('Selected search result detail', { exact: true });
    const selectedAccount = () => page.locator('[data-selected-account-id]').getAttribute('data-selected-account-id');
    const snapshot = () => external('snapshot');
    const account = async id => (await snapshot()).accounts.find(item => item.identity.id === id);
    const network = () => external('network');
    const opened = () => external('opened');
    const search = async query => {
      const before = await network();
      await page.getByRole('searchbox', { name: 'Search filenames', exact: true }).fill(query);
      await click('Search discovered filenames');
      try {
        await until('search response rendered', async () => await results.getAttribute('aria-busy') === 'false' && await coverage.count() === 1);
      } catch (error) {
        const diagnostics = await Promise.allSettled([
          page.screenshot({ path: path.join(root, backend + '-search-response-failure.png'), fullPage: true }),
          page.content().then(html => fs.writeFileSync(path.join(root, backend + '-search-response-failure.html'), html)),
          page.evaluate(() => ({
            regions: [...document.querySelectorAll('section[aria-label]')].map(node => ({ label: node.getAttribute('aria-label'), busy: node.getAttribute('aria-busy') })),
            alerts: [...document.querySelectorAll('[role="alert"]')].map(node => node.textContent),
          })).then(state => fs.writeFileSync(path.join(root, backend + '-search-response-failure.json'), JSON.stringify({ query, rendererErrors, ...state }, null, 2))),
        ]);
        for (const diagnostic of diagnostics) if (diagnostic.status === 'rejected') console.error('Search failure evidence capture failed:', diagnostic.reason);
        throw error;
      }
      assert.deepEqual(await network(), before, 'Query itself contacted provider or fetched contents');
      assert(await rows.count() <= 50, 'Unbounded search rendering');
    };
    const scope = async name => {
      const before = await network();
      const control = page.getByRole('combobox', { name: 'Search scope', exact: true });
      await control.focus(); await control.press('Enter');
      await page.keyboard.press(name === 'Current account' ? 'Home' : 'End');
      await page.keyboard.press('Enter');
      await until('scope choice rendered', async () => (await control.innerText()).includes(name));
      await until('scope search completes', async () => await results.getAttribute('aria-busy') === 'false');
      assert.deepEqual(await network(), before, 'Scope change contacted provider');
    };
    const enterAccount = async id => {
      await click('All accounts');
      await page.getByRole('button', { name: new RegExp('Open Overview.*' + id + '@example.test') }).click();
      await click('Files');
      await until('account Files visible', () => files.getAttribute('data-files-account-id').then(value => value === id));
    };
    // Discover through actual Files controls, not injected listing state.
    for (const id of ['alice', 'bob']) {
      await enterAccount(id); await text('Inventory unknown');
      await click('Refresh folder'); await text('Partial discovery');
      // Initial provider pagination is partial; refreshing a completed listing
      // later replays its change token instead of restarting files.list.
      await search('budget'); assert.match(await coverage.innerText(), /[1-9][0-9]* incomplete\/failed/);
      await click('Back to folder inventory');
      await click('Load more from Drive'); await text('Discovered listing complete');
      await files.locator('[data-item-id="aa-search-home"]').click();
      await click('Browse selected folder'); await text('budget.xlsx');
      await click('Back to parent folder');
    }
    await enterAccount('alice');
    assert.match(await page.getByRole('combobox', { name: 'Search scope', exact: true }).innerText(), /Current account/);
    await files.locator('[data-item-id="ab-search-empty"]').click();
    await click('Browse selected folder'); await text('Empty folder — complete discovered listing');
    await search('nothing-in-empty-folder'); assert.equal(await rows.count(), 0);
    assert.match(await coverage.innerText(), /not a complete cloud inventory/);
    await click('Back to folder inventory'); await click('Back to parent folder');
    const beforeQueries = await snapshot();
    await search('  BUDGET.XLSX  ');
    assert.equal(await rows.count(), 1, 'Default scope crossed accounts or searched undiscovered descendants');
    assert.match(await row('alice', 'search-duplicate').innerText(), /alice@example.test/s);
    assert.match(await row('alice', 'search-duplicate').innerText(), /My Drive\/Campaign.*budget.xlsx/s);
    assert.match(await row('alice', 'search-duplicate').innerText(), /application\/octet-stream.*Cloud-only/s);
    assert.match(await coverage.innerText(), /Paused; metadata may be stale/);
    assert.match(await coverage.innerText(), /not a complete cloud inventory/);
    assert(!(await coverage.innerText()).includes('bob@example.test'));
    await scope('All accounts');
    await until('duplicate filename per account', async () => await rows.count() === 2);
    assert.equal(await selectedAccount(), 'alice', 'All-account search changed enclosing workspace');
    assert.match(await row('bob', 'search-duplicate').innerText(), /bob@example.test.*My Drive\/Household/s);
    assert.match(await coverage.innerText(), /charlie@example.test.*Activation required; inventory not started/s);
    assert.deepEqual((await snapshot()).accounts, beforeQueries.accounts, 'Search or scope changed engine account state');
    await scope('Current account'); await until('explicit current scope restored', async () => await rows.count() === 1);
    assert.equal(await selectedAccount(), 'alice');
    await scope('All accounts'); await until('explicit all scope restored', async () => await rows.count() === 2);
    await external('suspend', { value: true });
    try {
      await click('Search discovered filenames');
      await page.getByRole('progressbar', { name: 'Searching discovered filenames', exact: true }).waitFor();
      await text('Loading discovered filename metadata');
      assert.equal(await results.getAttribute('aria-busy'), 'true');
      assert.equal(await results.getByText('No matching discovered filenames', { exact: false }).count(), 0, 'Loading flashed empty-success state');
    } finally { await external('suspend', { value: false }); }
    await until('suspended daemon search returns', async () => await results.getAttribute('aria-busy') === 'false' && await rows.count() === 2);
    // Native accessibility and keyboard selection, with non-stealing refresh focus.
    const native = await external('a11y', { id: 'alice', required: ['Search filenames', 'Search scope', 'Search discovered filenames'] });
    fs.writeFileSync(path.join(root, backend + '-search-atspi.json'), JSON.stringify(native, null, 2));
    await row('bob', 'search-duplicate').focus(); await page.keyboard.press('Enter');
    await until('keyboard-selected search identity rendered', async () => await row('bob', 'search-duplicate').getAttribute('aria-pressed') === 'true');
    assert(await row('bob', 'search-duplicate').evaluate(node => document.activeElement === node), 'Selection stole keyboard focus');
    assert.match(await detail.innerText(), /bob@example.test.*Household/s);
    assert(!/Item ID|Account ID:/.test(await results.innerText()), 'Search exposed technical identifiers without request');
    await detail.getByText('Result support details', { exact: true }).click();
    assert.match(await detail.innerText(), /Item ID\s+search-duplicate/);
    await detail.getByText('Result support details', { exact: true }).click();
    assert.equal((await opened()).length, 0, 'Selection launched opener');
    await page.getByRole('button', { name: 'Read selected result details', exact: true }).focus();
    await page.keyboard.press('Enter');
    assert(await detail.getByRole('heading', { name: 'budget.xlsx', exact: true }).evaluate(node => document.activeElement === node), 'Detail jump did not focus identity context');
    // Cross-account reveal uses actual containing mounted directory and no content fetch.
    const aliceBeforeActions = await account('alice');
    const downloadsBeforeReveal = (await network()).filter(line => line.includes(' download '));
    await click('Show in folder');
    await until('Bob reveal dispatched', async () => (await opened()).length === 1);
    assert.equal((await opened())[0].path, path.join(root, 'bob-drive/Household'));
    assert.equal((await opened())[0].directory, true);
    assert.deepEqual((await network()).filter(line => line.includes(' download ')), downloadsBeforeReveal);
    await click('Open in default application');
    await until('Bob mounted bytes opened', async () => (await opened()).length === 2);
    assert.equal((await opened())[1].path, path.join(root, 'bob-drive/Household/budget.xlsx'));
    assert.deepEqual((await opened())[1].bytes, [...Buffer.from('bob:budget:real mounted contents\0')]);
    assert((await network()).includes('bob download search-duplicate'));
    assert(!(await network()).includes('alice download search-duplicate'));
    assert.deepEqual(await account('alice'), aliceBeforeActions, 'Cross-account action mutated enclosing account');
    assert.equal(await selectedAccount(), 'alice');
    // Cached offline and uncached offline retain separate semantics.
    await external('offline', { id: 'bob', value: true });
    await search('budget.xlsx'); await row('bob', 'search-duplicate').click();
    await text('Work offline; last-known metadata');
    await until('downloaded result detail rendered', async () => /Downloaded/.test(await detail.innerText()));
    const offlineNetwork = await network();
    await click('Open in default application');
    await until('offline cached open', async () => (await opened()).length === 3);
    assert.deepEqual((await opened())[2].bytes, [...Buffer.from('bob:budget:real mounted contents\0')]);
    assert.deepEqual(await network(), offlineNetwork);
    await external('offline', { id: 'alice', value: true });
    await search('uncached.bin'); await row('alice', 'b-cold').click(); await click('Open in default application');
    await until('offline uncached refusal', async () => (await snapshot()).notice?.includes('Open failed for b-cold in account alice'));
    await text('Open failed for b-cold in account alice');
    assert.equal((await opened()).length, 3, 'Uncached offline result dispatched fake contents');
    assert.deepEqual(await network(), offlineNetwork);
    await search('no-such-discovered-filename'); await text('No matching discovered filenames');
    assert.equal(await rows.count(), 0);
    assert.match(await results.innerText(), /does not prove the account is empty/);
    await search('undiscovered-budget.xlsx'); assert.equal(await rows.count(), 0, 'Search fetched undiscovered descendants');
    await search('real mounted contents'); assert.equal(await rows.count(), 0, 'Filename search indexed file contents');
    await search(''); await text('Enter a filename to search discovered metadata'); assert.equal(await rows.count(), 0);
    // Zero discovery in an unactivated account is explicitly unknown, not complete empty.
    await enterAccount('charlie');
    assert.match(await page.getByRole('combobox', { name: 'Search scope', exact: true }).innerText(), /Current account/);
    await search('budget'); assert.equal(await rows.count(), 0);
    assert.match(await coverage.innerText(), /Activation required; inventory not started.*0 discovered directories/s);
    // Bounded search paging, no implicit provider continuation and no selection carryover.
    await enterAccount('alice'); await search('paged-');
    assert.equal(await rows.count(), 50);
    await rows.first().focus(); await page.keyboard.press('Enter');
    const pageNetwork = await network();
    await click('Next results'); await text('51–65 of 65 matching discovered filenames'); assert.equal(await rows.count(), 15);
    assert.equal(await detail.getByRole('heading', { name: 'Result detail', exact: true }).count(), 1, 'Pagination retained stale selection');
    await click('Previous results'); await text('1–50 of 65 matching discovered filenames');
    assert.deepEqual(await network(), pageNetwork, 'Search pagination fetched provider pages');
    await rows.first().focus();
    await until('metadata refresh preserves focus', async () => {
      await new Promise(resolve => setTimeout(resolve, 2100));
      return rows.first().evaluate(node => document.activeElement === node);
    });
    // Failed shared discovery and unavailable Shared Drives are established
    // via explicit refreshes, separately from local search.
    await external('offline', { id: 'alice', value: false });
    await click('Back to folder inventory');
    await external('marker', { name: 'partial-shared', value: true });
    await click('Shared with you'); await text('Partial discovery');
    await until('partial shared discovery settled', async () => await files.getByRole('heading', { level: 2 }).getAttribute('aria-busy') === 'false');
    await search('Shared project'); assert.equal(await rows.count(), 1); assert.match(await coverage.innerText(), /incomplete\/failed/);
    await click('Back to folder inventory');
    await external('marker', { name: 'partial-shared', value: false });
    await external('marker', { name: 'fail-shared', value: true });
    await click('Refresh folder'); await text('Discovery failed');
    await until('failed shared discovery settled', async () => await files.getByRole('heading', { level: 2 }).getAttribute('aria-busy') === 'false');
    await search('Shared project'); assert.equal(await rows.count(), 1, 'Failed discovery discarded last-known result');
    assert.match(await coverage.innerText(), /Metadata unavailable/);
    await row('alice', 'shared-folder').click();
    await until('shared result detail rendered', async () => /Shared project/.test(await detail.innerText()));
    assert(await page.getByRole('button', { name: 'Open in default application', exact: true }).isDisabled(), 'Failed scope left stale result actionable');
    await click('Back to folder inventory');
    await external('marker', { name: 'fail-drives', value: true });
    await click('Shared Drives'); await text('Discovery failed');
    await until('Shared Drives discovery settled', async () => await files.getByRole('heading', { level: 2 }).getAttribute('aria-busy') === 'false');
    await search('budget'); assert.match(await coverage.innerText(), /Shared Drives unavailable/);
    // Unmounted identity stays visible with explicitly unavailable actions.
    await external('unmount', { id: 'bob' });
    await scope('All accounts'); await until('unmounted result metadata', async () => (await row('bob', 'search-duplicate').innerText()).includes('Mount account for open/reveal'));
    await row('bob', 'search-duplicate').click();
    assert(await page.getByRole('button', { name: 'Open in default application', exact: true }).isDisabled());
    assert(await page.getByRole('button', { name: 'Show in folder', exact: true }).isDisabled());
    assert.equal(await selectedAccount(), 'alice');
    await search('d-doc'); await row('alice', 'd-doc').click();
    await until('browser-only result detail rendered', async () => /Browser-only; no Syncjetty offline editing/.test(await detail.innerText()));
    assert.equal(await page.getByRole('button', { name: 'Open in browser', exact: true }).count(), 1);
    // Restore external adapters; keep no fake success/diagnostic opt-out path.
    await external('marker', { name: 'fail-shared', value: false });
    await external('marker', { name: 'fail-drives', value: false });
    for (const appearance of ['Light', 'Dark']) {
      await click('App preferences');
      await page.getByRole('radiogroup', { name: 'Appearance', exact: true }).getByRole('radio', { name: appearance, exact: true }).check();
      await until('saved search appearance', () => page.getByText('Preferences saved.', { exact: true }).isVisible());
      await click('Files'); await search('budget'); await scope('All accounts');
      for (const [width, height, zoom] of [[1280, 800, 1], [360, 640, 1], [640, 480, 1], [1280, 800, 2]]) {
        await app.evaluate(({ BrowserWindow }, [width, height, zoom]) => {
          const window = BrowserWindow.getAllWindows()[0];
          window.webContents.setZoomFactor(1); window.setMinimumSize(0, 0); window.setMaximumSize(width, height); window.setContentSize(width, height); window.setResizable(false); window.hide();
          window.webContents.setZoomFactor(zoom);
        }, [width, height, zoom]);
        await app.evaluate(({ BrowserWindow }, [width, height]) => { const window = BrowserWindow.getAllWindows()[0]; window.setContentSize(width, height); window.show(); }, [width, height]);
        await until('native search viewport', () => page.evaluate(([w, h, z]) => innerWidth === w / z && innerHeight === h / z, [width, height, zoom]));
        await row('bob', 'search-duplicate').focus(); await page.keyboard.press('Enter');
        assert(await row('bob', 'search-duplicate').evaluate(node => document.activeElement === node), 'Constrained selection stole focus');
        await click('Read selected result details');
        assert(await detail.getByRole('heading', { name: 'budget.xlsx', exact: true }).evaluate(node => document.activeElement === node), 'Constrained result detail was not reachable');
        assert.match(await detail.innerText(), /bob@example.test.*Household/s);
        assert(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), 'Search overflowed native viewport');
        const evidence = await app.evaluate(async ({ BrowserWindow }) => {
          const image = await BrowserWindow.getAllWindows()[0].webContents.capturePage();
          if (image.isEmpty()) throw new Error('Empty native search capture');
          const bitmap = image.toBitmap(); const first = bitmap.readUInt32LE(0); let varied = false;
          for (let offset = 4; offset < bitmap.length; offset += 4) if (bitmap.readUInt32LE(offset) !== first) { varied = true; break; }
          return { png: image.toPNG().toString('base64'), varied };
        });
        assert(evidence.varied, 'Native search capture was blank');
        fs.writeFileSync(path.join(root, `${backend}-search-${appearance}-${width}-${height}-zoom${zoom}.png`), Buffer.from(evidence.png, 'base64'));
      }
      await app.evaluate(({ BrowserWindow }) => BrowserWindow.getAllWindows()[0].webContents.setZoomFactor(1));
    }
    fs.writeFileSync(path.join(root, backend + '-final-snapshot.json'), JSON.stringify(await snapshot(), null, 2));
    console.log('PASS: strict mounted graphical search (' + backend + '), public metadata-only queries and identity-bound actions');
  } finally {
    if (app) await app.close();
    fixture.stdin.end();
    await new Promise((resolve, reject) => { if (fixture.exitCode !== null) return fixture.exitCode === 0 ? resolve() : reject(new Error('Fixture cleanup failed')); fixture.once('exit', code => code === 0 ? resolve() : reject(new Error('Safe fixture cleanup failed: ' + code))); });
  }
})().catch(error => { console.error(error); process.exitCode = 1; });
