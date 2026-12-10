'use strict';
// Actual Electron Material controls -> Rust workspace bridge -> owned daemon.
// Only the external Google/credential/filesystem adapters are controlled.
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
// Separate real-control refusal coverage for hosts where native FUSE mounting is
// denied. This mode never substitutes for the default mounted-filesystem run.
const failureContextOnly = process.argv.includes('--mount-failure-context');
const root = fs.mkdtempSync(path.join(os.tmpdir(), 'syncjetty-89-'));
console.log('Private activation acceptance evidence:', root);
const fixture = spawn('python3', [path.join(__dirname, '../tests/support/workspace.py'), executable, root], { stdio: ['pipe', 'pipe', 'inherit'] });
let waiting;
readline.createInterface({ input: fixture.stdout }).on('line', line => {
  assert(waiting, 'Unexpected external adapter response');
  const { resolve, reject, timer } = waiting; waiting = undefined; clearTimeout(timer);
  try { const result = JSON.parse(line); if ('error' in result) reject(new Error(result.error)); else resolve(result.ok); }
  catch (error) { reject(error); }
});
fixture.on('exit', code => { if (waiting) { clearTimeout(waiting.timer); waiting.reject(new Error('Fixture exited: ' + code)); waiting = undefined; } });
function external(action, values = {}) {
  assert(!waiting, 'External fixture requests must be serialized');
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => { waiting = undefined; reject(new Error('External fixture timeout: ' + action)); }, 15000);
    waiting = { resolve, reject, timer }; fixture.stdin.write(JSON.stringify({ action, ...values }) + '\n');
  });
}
async function until(description, predicate) {
  const deadline = Date.now() + 12000;
  while (Date.now() < deadline) { if (await predicate()) return; await new Promise(resolve => setTimeout(resolve, 50)); }
  throw new Error('Timed out: ' + description);
}
async function click(page, name) { await page.getByRole('button', { name, exact: true }).click(); }
async function text(page, value) { await page.getByText(value, { exact: false }).first().waitFor(); }
let app;
(async () => {
  try {
    const env = await external('start', { engine });
    const backend = process.env.SYNCJETTY_WORKSPACE_BACKEND || 'wayland';
    assert(env[backend === 'wayland' ? 'WAYLAND_DISPLAY' : 'DISPLAY'], 'Required desktop backend unavailable');
    const paths = await external('setup-paths');
    await external('connect', { id: 'alice' });
    if (!failureContextOnly) {
      await external('activate', { id: 'alice' });
      await external('paused', { id: 'alice', value: true });
    }
    const alice = (await external('snapshot')).accounts.find(a => a.identity.id === 'alice');
    async function launch() {
      app = await electron.launch({ args: [__dirname, '--engine', env.SYNCJETTY_WORKSPACE_ENGINE, '--ozone-platform=' + backend, '--force-renderer-accessibility'], env, executablePath: require('electron'), timeout: 15000 });
      const page = await app.firstWindow(); page.setDefaultTimeout(12000);
      await text(page, 'alice@example.test'); return page;
    }
    let page = await launch();
    let dialog;
    async function begin(id) {
      await external('prepare-connection', { id });
      await click(page, 'Refresh health');
      await page.getByRole('progressbar', { name: 'Loading account health' }).waitFor({ state: 'hidden' });
      await click(page, 'Connect Google');
      const dialog = page.getByRole('dialog'); await dialog.waitFor();
      await click(dialog, 'Connect Google'); return dialog;
    }
    async function cancel(dialog) {
      await click(dialog, 'Cancel setup'); await dialog.waitFor({ state: 'hidden' });
      const snapshot = await external('snapshot');
      assert.equal(snapshot.authorizing, false, 'Cancellation returned before daemon settlement');
      assert.deepEqual(snapshot.accounts.find(a => a.identity.id === 'alice'), alice, 'Cancellation changed existing Alice');
      return snapshot;
    }
    // A real helper pipe loses an accepted Connect response. Explicit Cancel
    // still fences publication; native Close leaves daemon-owned sign-in alive.
    await external('credential-hold', { value: true });
    await external('helper-response-hold', { value: true });
    dialog = await begin('alice');
    await external('helper-response-entered'); await external('credential-entered');
    await external('helper-drop');
    await text(dialog, 'Google connection unavailable:');
    const lostOperation = (await external('snapshot')).authorization_operation.id;
    const priorAuthorizations = (await external('setup-evidence')).authorizations;
    await click(dialog, 'Connect Google'); await text(dialog, 'This Google sign-in is already pending');
    assert.equal((await external('snapshot')).authorization_operation.id, lostOperation, 'Retry after a lost response replaced the owned sign-in');
    assert.deepEqual((await external('setup-evidence')).authorizations, priorAuthorizations, 'Retry after a lost response started duplicate browser work');
    await click(dialog, 'Cancel setup'); await text(dialog, 'Waiting for cancellation');
    await external('cancel-request-entered');
    assert(await dialog.isVisible(), 'Lost Connect response let Cancel acknowledge before publication settlement');
    await external('credential-hold', { value: false });
    await dialog.waitFor({ state: 'hidden' });
    await external('helper-response-hold', { value: false });
    assert.equal((await external('snapshot')).authorizing, false);
    assert.deepEqual((await external('snapshot')).accounts.find(a => a.identity.id === 'alice'), alice);
    await external('credential-hold', { value: true });
    await external('helper-response-hold', { value: true });
    dialog = await begin('alice');
    await external('helper-response-entered'); await external('credential-entered');
    await external('helper-drop'); await text(dialog, 'Google connection unavailable:');
    const closingOperation = (await external('snapshot')).authorization_operation;
    const closingProcess = app.process();
    await app.evaluate(({ BrowserWindow }) => BrowserWindow.getAllWindows()[0].close());
    await until('lost-response window closed independently', () => closingProcess.exitCode !== null);
    app = undefined;
    assert.equal((await external('snapshot')).authorization_operation.id, closingOperation.id, 'Native close cancelled sign-in after lost response');
    await external('helper-response-hold', { value: false });
    page = await launch();
    await click(page, 'Cancel pending Google sign-in');
    await text(page, 'Waiting for Google sign-in cancellation');
    await external('cancel-request-entered');
    assert.equal((await external('snapshot')).authorization_operation.id, closingOperation.id, 'Reopened cancellation acknowledged before credential publication settled');
    assert.equal(await page.getByText('Google sign-in cancellation acknowledged.', { exact: false }).count(), 0);
    await external('credential-hold', { value: false });
    await text(page, 'Google sign-in cancellation acknowledged.');
    assert.equal((await external('snapshot')).authorizing, false);
    assert.deepEqual((await external('snapshot')).accounts.find(a => a.identity.id === 'alice'), alice);
    // A completed setup receipt cannot cancel sign-in subsequently started by
    // a separate public IPC client, including when a duplicate setup Connect is refused.
    dialog = await begin('unavailable'); await text(dialog, 'Google is unavailable');
    await external('prepare-connection', { id: 'cancel' });
    let otherOperation = await external('external-connect');
    await click(dialog, 'Connect Google');
    await text(dialog, 'Google connection unavailable:');
    assert.equal((await external('snapshot')).authorization_operation.id, otherOperation.id, 'Duplicate Connect replaced another surface sign-in');
    await click(dialog, 'Cancel setup'); await dialog.waitFor({ state: 'hidden' });
    assert.equal((await external('snapshot')).authorization_operation.id, otherOperation.id, 'Completed setup cancelled another surface sign-in');
    await external('external-cancel');
    assert.deepEqual((await external('snapshot')).accounts.find(a => a.identity.id === 'alice'), alice);
    if (failureContextOnly) {
      let dialog = await begin('bob');
      await text(dialog, 'Google account ID: bob');
      await external('prepare-connection', { id: 'cancel' });
      otherOperation = await external('external-connect');
      await click(dialog, 'Cancel setup'); await dialog.waitFor({ state: 'hidden' });
      assert.equal((await external('snapshot')).authorization_operation.id, otherOperation.id, 'Completed identity review cancelled another surface sign-in');
      await external('external-cancel');
      dialog = await begin('bob'); await text(dialog, 'Google account ID: bob');
      await external('prepare-connection', { id: 'cancel' });
      otherOperation = await external('external-connect');
      await app.evaluate(({ BrowserWindow }) => BrowserWindow.getAllWindows()[0].close());
      await app.close(); app = undefined;
      assert.equal((await external('snapshot')).authorization_operation.id, otherOperation.id, 'Closing a completed identity review cancelled another surface sign-in');
      await external('external-cancel');
      assert.equal((await external('snapshot')).accounts.find(account => account.identity.id === 'bob').activated, false);
      page = await launch();
      await click(page, 'Review activation for bob@example.test'); dialog = page.getByRole('dialog');
      await text(dialog, 'Google account ID: bob');
      await click(dialog, 'Use this identity');
      await dialog.getByLabel('Mount location', { exact: true }).fill(paths.valid);
      await dialog.getByLabel('Cache budget', { exact: true }).fill('2');
      await dialog.getByRole('combobox', { name: 'Cache unit', exact: true }).click();
      await page.getByRole('option', { name: 'MiB', exact: true }).click();
      await click(dialog, 'Review activation');
      await dialog.getByRole('checkbox').check();
      await click(dialog, 'Activate streamed drive');
      await text(dialog, 'Mount failed for bob@example.test:');
      assert(await dialog.isVisible(), 'Asynchronous mount failure dismissed activation review');
      await text(dialog, 'Google account ID: bob');
      await text(dialog, paths.valid); await text(dialog, '2 MiB');
      let snapshot = await external('snapshot');
      let bob = snapshot.accounts.find(account => account.identity.id === 'bob');
      assert.equal(bob.activated, true, 'Expected saved approval before asynchronous mount failure');
      assert.equal(typeof bob.mount.Failed, 'string', 'Failure-context mode requires an actual daemon mount failure; use the default run on a mount-capable host');
      await text(dialog, bob.mount.Failed);
      assert.equal(bob.mount_path, paths.valid); assert.equal(bob.cache_bytes, 2097152);
      assert.deepEqual(snapshot.accounts.find(account => account.identity.id === 'alice'), alice);
      await click(dialog, 'Back');
      assert.equal(await dialog.getByLabel('Mount location', { exact: true }).inputValue(), paths.valid);
      assert.equal(await dialog.getByLabel('Cache budget', { exact: true }).inputValue(), '2');
      await dialog.getByRole('combobox', { name: 'Cache unit', exact: true }).click();
      assert(await page.getByRole('option', { name: 'MiB', exact: true }).getAttribute('aria-selected') === 'true');
      await page.keyboard.press('Escape');
      const corrected = path.join(root, 'bob-corrected-drive');
      await dialog.getByLabel('Mount location', { exact: true }).fill(corrected);
      await dialog.getByLabel('Cache budget', { exact: true }).fill('3');
      await click(dialog, 'Review activation');
      assert.equal(await dialog.getByRole('checkbox').isChecked(), false, 'Correction requires fresh acknowledgement');
      await dialog.getByRole('checkbox').check();
      await click(dialog, 'Retry streamed drive');
      await text(dialog, 'Mount failed for bob@example.test:');
      snapshot = await external('snapshot');
      bob = snapshot.accounts.find(account => account.identity.id === 'bob');
      assert.equal(typeof bob.mount.Failed, 'string');
      assert.equal(bob.mount_path, corrected, 'Explicit retry did not apply corrected mount input');
      assert.equal(bob.cache_bytes, 3145728, 'Explicit retry did not apply corrected cache input');
      await text(dialog, 'Activation approval is saved for this account');
      await page.screenshot({ path: path.join(root, backend + '-activation-mount-failure.png'), fullPage: true });
      await cancel(dialog);
      snapshot = await external('snapshot');
      const afterCancel = snapshot.accounts.find(account => account.identity.id === 'bob');
      assert(afterCancel, 'Cancel disconnected Bob');
      assert.equal(afterCancel.activated, true, 'Cancel revoked saved approval');
      assert.deepEqual(afterCancel.mount, bob.mount, 'Cancel changed the failed mount outcome');
      assert.equal(afterCancel.mount_path, corrected); assert.equal(afterCancel.cache_bytes, 3145728);
      fs.writeFileSync(path.join(root, backend + '-activation-mount-failure-public-state.json'), JSON.stringify(snapshot, null, 2));
      console.log('PASS ' + backend + ': mount-failure context only — real controls/IPC/daemon refusal, retained identity/settings, explicit correction/retry, truthful Cancel and account isolation, lost accepted Connect response fenced for Cancel and preserved on native Close, other-surface sign-in isolation and duplicate-connect refusal. Full mounted activation/read acceptance remains unverified; run without --mount-failure-context on a FUSE-capable host.');
      return;
    }
    for (const [id, message] of [['unavailable', 'Google is unavailable'], ['configuration', 'Install a release with Google sign-in enabled'], ['invalid', 'incomplete or invalid']]) {
      const dialog = await begin(id);
      await text(dialog, message);
      assert.equal((await external('snapshot')).accounts.length, 1);
      await cancel(dialog);
    }
    dialog = await begin('cancel');
    await text(dialog, 'Waiting for Google authorization');
    await cancel(dialog);
    assert.equal((await external('snapshot')).accounts.length, 1, 'Pending cancellation connected a new account');
    // Same identity, held keyring publication: cancellation may not disconnect it
    // and may not claim completion while publication owns the engine fence.
    await external('credential-hold', { value: true });
    dialog = await begin('alice'); await external('credential-entered');
    await click(dialog, 'Cancel setup');
    await text(dialog, 'Waiting for cancellation');
    assert(await dialog.isVisible(), 'Cancellation hid controls before publication settled');
    await external('credential-hold', { value: false });
    await dialog.waitFor({ state: 'hidden' });
    assert.deepEqual((await external('snapshot')).accounts.find(a => a.identity.id === 'alice'), alice);
    // Native window close preserves pending browser sign-in and the daemon.
    dialog = await begin('cancel'); await text(dialog, 'Waiting for Google authorization');
    const pendingClose = (await external('snapshot')).authorization_operation;
    const pendingProcess = app.process();
    await app.evaluate(({ BrowserWindow }) => BrowserWindow.getAllWindows()[0].close());
    await until('pending controls closed', () => pendingProcess.exitCode !== null);
    app = undefined;
    assert.equal((await external('snapshot')).authorization_operation.id, pendingClose.id);
    page = await launch();
    await click(page, 'Cancel pending Google sign-in');
    await text(page, 'Google sign-in cancellation acknowledged.');
    assert.equal((await external('snapshot')).authorizing, false);
    assert.equal((await external('snapshot')).accounts.length, 1);
    // Close also preserves a new identity's in-flight credential publication.
    await external('credential-hold', { value: true });
    dialog = await begin('bob'); await external('credential-entered');
    const publishing = (await external('snapshot')).authorization_operation;
    const publishingProcess = app.process();
    await app.evaluate(({ BrowserWindow }) => BrowserWindow.getAllWindows()[0].close());
    await until('publication controls closed', () => publishingProcess.exitCode !== null);
    app = undefined;
    assert.equal((await external('snapshot')).authorization_operation.id, publishing.id);
    await external('credential-hold', { value: false });
    await until('new-identity publication settled', async () => !(await external('snapshot')).authorizing);
    let snapshot = await external('snapshot');
    assert.equal(snapshot.accounts.find(a => a.identity.id === 'bob').activated, false, 'Close activated Bob');
    assert.deepEqual(snapshot.accounts.find(a => a.identity.id === 'alice'), alice);
    page = await launch();
    await click(page, 'Review activation for bob@example.test'); dialog = page.getByRole('dialog');
    await text(dialog, 'Google account ID: bob'); await text(dialog, 'bob@example.test');
    const native = await external('a11y', { id: 'bob', required: ['Use this identity'] });
    assert(native.some(name => name === 'Use this identity'), 'Native accessibility lost guided identity controls');
    fs.writeFileSync(path.join(root, backend + '-setup-atspi.json'), JSON.stringify(native, null, 2));
    await click(dialog, 'Use this identity');
    await dialog.getByLabel('Mount location', { exact: true }).fill(paths.valid);
    await dialog.getByLabel('Cache budget', { exact: true }).fill('2');
    await dialog.getByRole('combobox', { name: 'Cache unit', exact: true }).click();
    await page.getByRole('option', { name: 'MiB', exact: true }).click();
    await click(dialog, 'Review activation');
    const acknowledgement = dialog.getByRole('checkbox'); assert.equal(await acknowledgement.isChecked(), false);
    await click(dialog, 'Activate streamed drive'); await text(dialog, 'acknowledgment is required');
    assert.equal((await external('snapshot')).accounts.find(a => a.identity.id === 'bob').activated, false);
    await click(dialog, 'Back');
    assert.equal(await dialog.getByLabel('Mount location', { exact: true }).inputValue(), paths.valid);
    assert.equal(await dialog.getByLabel('Cache budget', { exact: true }).inputValue(), '2');
    await click(dialog, 'Back'); await text(dialog, 'Google account ID: bob');
    await click(dialog, 'Use this identity');
    async function reviewAndSubmit() {
      await click(dialog, 'Review activation');
      assert.equal(await dialog.getByRole('checkbox').isChecked(), false, 'Acknowledgment survived a fresh review');
      await dialog.getByRole('checkbox').check(); await click(dialog, 'Activate streamed drive');
    }
    for (const [location, reason] of [[paths.populated, 'populated'], [paths.symlink, 'symbolic links'], [paths.alias, 'symbolic links'], [paths.traversal, 'parent-directory traversal'], [paths.file, 'directory'], ['', 'absolute directory path'], ['relative-drive', 'absolute directory path'], ['/', 'separate dedicated directories'], [paths.overlap, 'separate dedicated directories']]) {
      await dialog.getByLabel('Mount location', { exact: true }).fill(location);
      await reviewAndSubmit(); await text(dialog, 'Activation refused'); await text(dialog, reason);
      snapshot = await external('snapshot');
      assert.equal(snapshot.accounts.find(a => a.identity.id === 'bob').activated, false);
      assert.deepEqual(snapshot.accounts.find(a => a.identity.id === 'alice'), alice, 'Refused mount changed Alice');
      await external('setup-evidence');
      await click(dialog, 'Back');
      assert.equal(await dialog.getByLabel('Mount location', { exact: true }).inputValue(), location, 'Refusal lost mount input');
    }
    await dialog.getByLabel('Mount location', { exact: true }).fill(paths.valid);
    for (const value of ['', '0', '-1', '1.5', 'abc', '99999999999999999999999999999']) {
      await dialog.getByLabel('Cache budget', { exact: true }).fill(value);
      await reviewAndSubmit(); await text(dialog, 'positive whole number');
      assert.equal((await external('snapshot')).accounts.find(a => a.identity.id === 'bob').activated, false);
      await click(dialog, 'Back'); assert.equal(await dialog.getByLabel('Cache budget', { exact: true }).inputValue(), value);
    }
    // Every supported unit reaches authoritative location validation, proving
    // valid unit input is not mistaken for an invalid budget.
    for (const unit of ['B', 'KiB', 'MiB', 'GiB', 'TiB']) {
      await dialog.getByLabel('Mount location', { exact: true }).fill(paths.populated);
      await dialog.getByLabel('Cache budget', { exact: true }).fill('1');
      await dialog.getByRole('combobox', { name: 'Cache unit', exact: true }).click();
      await page.getByRole('option', { name: unit, exact: true }).click();
      await reviewAndSubmit(); await text(dialog, 'Mount location is populated'); await click(dialog, 'Back');
    }
    await dialog.getByLabel('Mount location', { exact: true }).fill(paths.valid);
    await dialog.getByLabel('Cache budget', { exact: true }).fill('2');
    await dialog.getByRole('combobox', { name: 'Cache unit', exact: true }).click();
    await page.getByRole('option', { name: 'MiB', exact: true }).click();
    await reviewAndSubmit(); await dialog.waitFor({ state: 'hidden' });
    assert.equal((await external('snapshot')).accounts.find(a => a.identity.id === 'bob').mount, 'Mounted', 'Review closed before Bob was actually mounted');
    const bob = await external('setup-mounted', { id: 'bob' });
    assert.equal(bob.cache_bytes, 2097152); assert.equal(bob.mount_path, paths.valid);
    let evidence = await external('setup-evidence');
    assert(!evidence.network.split('\n').some(line => /^bob (download|upload|delete|create) /.test(line)), 'Discovery transferred or mutated ordinary contents');
    await external('setup-read', { id: 'bob' });
    assert.deepEqual((await external('snapshot')).accounts.find(a => a.identity.id === 'alice'), alice);
    // Successful browser identity -> review cancel and window close never activate.
    dialog = await begin('carol'); await text(dialog, 'Google account ID: carol');
    await external('prepare-connection', { id: 'cancel' });
    otherOperation = await external('external-connect');
    await click(dialog, 'Cancel setup'); await dialog.waitFor({ state: 'hidden' });
    assert.equal((await external('snapshot')).authorization_operation.id, otherOperation.id, 'Completed identity review cancelled another surface sign-in');
    await external('external-cancel');
    assert.equal((await external('snapshot')).accounts.find(a => a.identity.id === 'carol').activated, false);
    await click(page, 'Review activation for carol@example.test'); dialog = page.getByRole('dialog');
    await click(dialog, 'Use this identity');
    await dialog.getByLabel('Mount location', { exact: true }).fill(path.join(root, 'carol-drive'));
    await click(dialog, 'Review activation');
    await page.keyboard.press('Escape'); await dialog.waitFor({ state: 'hidden' });
    assert.equal((await external('snapshot')).accounts.find(a => a.identity.id === 'carol').activated, false);
    // A fresh completion receipt for the same unactivated identity must remain
    // scoped on native close just as it was on Cancel above.
    dialog = await begin('carol'); await text(dialog, 'Google account ID: carol');
    await click(dialog, 'Use this identity');
    await dialog.getByLabel('Mount location', { exact: true }).fill(path.join(root, 'carol-drive'));
    await click(dialog, 'Review activation');
    await page.screenshot({ path: path.join(root, backend + '-activation-review.png'), fullPage: true });
    await external('prepare-connection', { id: 'cancel' });
    otherOperation = await external('external-connect');
    await app.evaluate(({ BrowserWindow }) => BrowserWindow.getAllWindows()[0].close());
    await app.close(); app = undefined;
    assert.equal((await external('snapshot')).authorization_operation.id, otherOperation.id, 'Closing a completed review cancelled another surface sign-in');
    await external('external-cancel');
    snapshot = await external('snapshot'); assert.equal(snapshot.accounts.find(a => a.identity.id === 'carol').activated, false);
    page = await launch();
    dialog = await begin('dave'); await text(dialog, 'Google account ID: dave');
    await click(dialog, 'Use this identity');
    await dialog.getByLabel('Mount location', { exact: true }).fill(path.join(root, 'dave-drive'));
    await click(dialog, 'Review activation');
    assert.equal(await dialog.getByRole('checkbox').isChecked(), false);
    await dialog.getByRole('checkbox').check();
    await click(dialog, 'Activate streamed drive'); await dialog.waitFor({ state: 'hidden' });
    assert.equal((await external('snapshot')).accounts.find(a => a.identity.id === 'dave').mount, 'Mounted', 'Review closed before Dave was actually mounted');
    const dave = await external('setup-mounted', { id: 'dave' });
    assert.equal(dave.activated, true); assert.equal(dave.cache_bytes, 10737418240);
    await click(page, 'Refresh health');
    await text(page, 'Four-account limit reached');
    assert(await page.getByRole('button', { name: 'Connect Google', exact: true }).isDisabled());
    evidence = await external('setup-evidence');
    assert.equal(evidence.authorizations.filter(id => id === 'dave').length, 1);
    assert.deepEqual((await external('snapshot')).accounts.find(a => a.identity.id === 'alice'), alice);
    await external('busy', { id: 'dave', value: true });
    await click(page, 'Quit Syncjetty');
    await page.getByRole('alert').filter({ hasText: /busy|in use|open file/i }).waitFor();
    assert.equal(app.process().exitCode, null, 'Busy refusal closed the graphical workspace');
    assert.equal((await external('snapshot')).accounts.find(a => a.identity.id === 'dave').mount, 'Mounted');
    const quittingProcess = app.process();
    await external('busy', { id: 'dave', value: false });
    await click(page, 'Quit Syncjetty');
    await until('successful post-setup Quit closes the workspace', () => quittingProcess.exitCode !== null);
    assert.equal(quittingProcess.exitCode, 0, 'Safe Quit exited unsuccessfully');
    app = undefined;
    await external('wait-stopped'); await external('start');
    snapshot = await external('snapshot');
    assert.equal(snapshot.accounts.find(a => a.identity.id === 'bob').cache_bytes, 2097152, 'Activation budget not durable');
    assert.equal(snapshot.accounts.find(a => a.identity.id === 'carol').activated, false, 'Cancelled review activated on restart');
    fs.writeFileSync(path.join(root, backend + '-activation-public-state.json'), JSON.stringify(snapshot, null, 2));
    console.log('PASS ' + backend + ': guided identity/storage/deletion review, acknowledgment, real FUSE activation/read, all invalid paths/units, preserved context and account isolation, explicit pending/publication cancellation, native close retains sign-in/publication, lost accepted Connect response fenced for Cancel and retained on Close, other-surface sign-in isolation and duplicate-connect refusal, four-account limit, durable settings. Controlled adapters only; no live Google consent.');
  } finally {
    await external('credential-hold', { value: false });
    await external('helper-response-hold', { value: false });
    if (app) await app.close();
    fixture.stdin.end();
    await new Promise((resolve, reject) => { if (fixture.exitCode !== null) return fixture.exitCode === 0 ? resolve() : reject(new Error('Fixture cleanup failed')); fixture.once('exit', code => code === 0 ? resolve() : reject(new Error('Fixture safe cleanup failed: ' + code))); });
  }
})().catch(error => { console.error(error); process.exitCode = 1; });
