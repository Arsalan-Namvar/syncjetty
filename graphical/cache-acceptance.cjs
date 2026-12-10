'use strict';
// Actual Material controls -> workspace bridge -> real daemon, persistence and
// mounted files. Only external Google/credential/disk adapters are controlled.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');

module.exports = async ({ external, until, visible, button, launch, backend, root, resize, zoom, captureEvidence }) => {
  assert(['wayland', 'x11'].includes(backend), 'Use an explicit supported desktop backend');
  assert(!process.env.SYNCJETTY_SKIP_FUSE, 'Cache acceptance requires real FUSE, not an opt-out');
  for (const id of ['alice', 'bob']) await external('connect', { id });
  await external('cache-seed');
  for (const id of ['alice', 'bob']) {
    await external('activate', { id });
    await external('paused', { id, value: true });
  }
  await external('cache-hydrate');
  await external('hydrate', { id: 'bob' });
  await external('offline', { id: 'bob', value: true });
  await external('offline', { value: true });
  await external('save');
  await external('cache-save-pending');
  await external('conflict');
  await external('offline', { value: true });
  const retained = await external('cache-in-use', { value: true });
  assert(retained.conflicts.some(c => c.entry_id === 'file'), 'Real concurrent cloud edit did not leave a conflict');
  assert(retained.uploads.some(u => u.entry_id === 'pending' && u.state !== 'Uploaded'), 'Independent local save must remain pending');
  const original = await external('snapshot');
  const bob = original.accounts.find(a => a.identity.id === 'bob');
  const cloudBefore = JSON.parse(fs.readFileSync(path.join(root, 'remote-alice.json')));
  let appPage = await launch();
  const chooseAccount = async () => {
    await button(appPage, 'All accounts');
    await appPage.getByRole('button', { name: /Open Overview.*alice@example.test/ }).click();
    await button(appPage, 'Account settings');
    await appPage.getByRole('heading', { name: 'Offline storage', exact: true }).waitFor();
  };
  await chooseAccount();
  assert.equal(await appPage.getByRole('navigation', { name: 'Main navigation' }).getByRole('button', { name: 'Offline storage', exact: true }).count(), 0, 'Storage must not become an extra destination');
  const storageDetails = () => appPage.getByText('How offline storage works', { exact: true });
  assert.equal(await storageDetails().evaluate(node => node.parentElement.open), false, 'Storage explanation should be requested');
  await appPage.getByText('Lowering the budget may remove clean local copies.', { exact: false }).waitFor();
  assert.equal(await appPage.getByText('Account ID: alice', { exact: true }).evaluateAll(nodes => nodes.some(node => node.checkVisibility())), false, 'Internal account IDs leaked into routine settings');
  await storageDetails().focus();
  await storageDetails().press('Enter');
  await visible(appPage, 'Pinned contents, pending uploads, and conflicts');
  await storageDetails().press('Enter');
  for (const action of ['Reconnect', 'Safe unmount', 'Open streamed storage', 'Review disconnect']) await appPage.getByRole('button', { name: action, exact: true }).waitFor();
  const mountPath = original.accounts.find(account => account.identity.id === 'alice').mount_path;
  await appPage.getByText('Activity details', { exact: true }).click();
  await appPage.getByText(mountPath, { exact: false }).first().waitFor();
  assert.match(mountPath, /alice-drive$/, 'Settings lost the selected mount location');
  const editor = () => appPage.getByRole('textbox', { name: 'Evictable cache budget', exact: true });
  for (const invalid of ['', '0', '-1', '1.5', '12 MiB', '9223372036854775808', '999999999999999999999999999999999']) {
    await editor().fill(invalid);
    await button(appPage, 'Apply cache budget');
    await visible(appPage, invalid === '0' || invalid === '9223372036854775808' ? 'Budget must be between' : 'Enter a whole positive number');
    const unchanged = await external('snapshot');
    assert.equal(unchanged.accounts.find(a => a.identity.id === 'alice').cache_bytes, 1073741824, 'Invalid budget changed persisted settings');
    assert.deepEqual(unchanged.accounts.find(a => a.identity.id === 'bob'), bob, 'Invalid input affected another account');
  }
  await editor().fill('9223372036854775807');
  await appPage.getByRole('combobox', { name: 'Cache budget unit', exact: true }).click();
  await appPage.getByRole('option', { name: 'GiB', exact: true }).click();
  await button(appPage, 'Apply cache budget');
  await visible(appPage, 'Reduce the amount or choose a smaller unit');
  assert.equal((await external('snapshot')).accounts.find(a => a.identity.id === 'alice').cache_bytes, 1073741824, 'Unit multiplication overflow changed budget');
  await editor().fill('2');
  await appPage.getByRole('combobox', { name: 'Cache budget unit', exact: true }).click();
  await appPage.getByRole('option', { name: 'MiB', exact: true }).click();
  await editor().focus();
  await editor().press('Enter');
  await visible(appPage, 'Cache budget saved: 2,097,152 bytes');
  assert(await editor().evaluate(element => element === element.ownerDocument.activeElement), 'Saving budget from the editor lost keyboard focus');
  let snapshot = await external('snapshot');
  let alice = snapshot.accounts.find(a => a.identity.id === 'alice');
  assert.equal(alice.cache_bytes, 2097152);
  assert.equal(alice.mount, 'Mounted', 'Budget editing unmounted the selected account');
  assert.equal(alice.activated, true);
  assert.deepEqual(snapshot.accounts.find(a => a.identity.id === 'bob'), bob, 'Selected budget changed another account');
  await until('saved budget visible', async () => (await appPage.locator('[data-cache-budget]').innerText()) === '2,097,152 bytes');
  await button(appPage, 'Refresh health');
  await appPage.getByRole('heading', { name: 'Offline storage', exact: true }).waitFor();
  assert.equal(await appPage.locator('[data-cache-in-use]').innerText(), '15 bytes');
  assert.equal(await appPage.locator('[data-cache-reclaimable]').innerText(), '35 bytes');
  assert(alice.cache_usage.protected_bytes > 0);
  const pinnedBefore = alice.pins.map(pin => pin.entry_id);
  const pendingBefore = alice.uploads;
  const conflictBefore = alice.conflicts;
  const cleanupTrigger = () => appPage.getByRole('button', { name: 'Clean cache…', exact: true });
  const reviewTitle = () => appPage.getByRole('heading', { name: 'Remove eligible local copies for alice@example.test?', exact: true });
  const focused = async (control, description) => until(description, () => control.evaluate(element => element === element.ownerDocument.activeElement));
  const openReview = async () => {
    await cleanupTrigger().focus();
    await cleanupTrigger().press('Enter');
    await focused(reviewTitle(), 'cleanup review title receives keyboard focus');
  };
  const cancelReview = async () => {
    await appPage.keyboard.press('Tab');
    const cancel = appPage.getByRole('button', { name: 'Cancel cleanup', exact: true });
    await focused(cancel, 'Tab reaches safe cancellation control');
    await cancel.press('Enter');
    await focused(cleanupTrigger(), 'cancelling restores cleanup trigger focus');
  };
  const clean = async () => {
    await openReview();
    await appPage.keyboard.press('Tab');
    await appPage.keyboard.press('Tab');
    const confirm = appPage.getByRole('button', { name: 'Remove eligible local copies', exact: true });
    await focused(confirm, 'keyboard reaches cleanup confirmation');
    await confirm.press('Enter');
    await until('cleanup reports actual engine outcome', async () => (await appPage.locator('sj-account-cache [role="status"]').allTextContents()).some(t => t.includes('alice@example.test: reclaimed')));
    await focused(cleanupTrigger(), 'completed cleanup restores surviving trigger focus');
    return (await appPage.locator('sj-account-cache [role="status"]').allTextContents()).find(t => t.includes('alice@example.test: reclaimed'));
  };
  // Reviewing and cancelling must not remove any bytes.
  await openReview();
  await cancelReview();
  assert.deepEqual((await external('snapshot')).accounts.find(a => a.identity.id === 'alice').cache_usage, alice.cache_usage);
  const result = await clean();
  assert.match(result, /reclaimed 35 bytes/);
  assert.match(result, /retained 15 bytes in use/);
  snapshot = await external('snapshot'); alice = snapshot.accounts.find(a => a.identity.id === 'alice');
  assert.equal(alice.cache_usage.evictable_bytes, 15, 'Only the open clean copy should remain');
  assert.equal(alice.cache_usage.reclaimable_bytes, 0);
  assert.equal(alice.cache_usage.protected_bytes, retained.cache_usage.protected_bytes);
  assert.deepEqual(alice.pins.map(pin => pin.entry_id), pinnedBefore, 'Cleanup changed pin intent');
  assert.deepEqual(alice.uploads, pendingBefore, 'Cleanup changed pending uploads');
  assert.deepEqual(alice.conflicts, conflictBefore, 'Cleanup changed conflict state');
  assert.equal(alice.namespace_changes.length, 0, 'Eviction queued a namespace deletion');
  assert.deepEqual(snapshot.accounts.find(a => a.identity.id === 'bob'), bob, 'Cleanup affected another account');
  assert.deepEqual(await external('cache-evidence', { unavailable: ['eligible'] }), cloudBefore, 'Cleanup changed cloud entries or contents');
  assert.match(await clean(), /reclaimed 0 bytes.*retained 15 bytes in use/);
  await external('cache-in-use', { value: false });
  assert.match(await clean(), /reclaimed 15 bytes.*retained 0 bytes in use/);
  assert.deepEqual(await external('cache-evidence', { unavailable: ['eligible', 'inuse'] }), cloudBefore);
  // Low disk admission really refuses a new mounted download; no fake status.
  await external('offline', { value: false });
  await external('low-space', { value: true });
  await external('cache-space-read', { fails: true });
  await button(appPage, 'Refresh health');
  await visible(appPage, 'Low disk space');
  await visible(appPage, 'free space outside protected contents');
  await external('offline', { value: true });
  assert.deepEqual(await external('cache-evidence', { unavailable: ['space'] }), cloudBefore, 'Low-space handling discarded protected bytes or mutated cloud');
  await external('low-space', { value: false });
  await external('offline', { value: false });
  await external('cache-space-read', { fails: false });
  await external('offline', { value: true });
  await button(appPage, 'Refresh health');
  // A real daemon refusal must retain review and local work, not announce reclamation.
  await openReview();
  await appPage.clock.install();
  await appPage.clock.pauseAt(new Date(Date.now() + 1000));
  await external('stop');
  try {
    await button(appPage, 'Remove eligible local copies');
    await appPage.clock.runFor(100);
    await visible(appPage, 'Cache cleanup did not finish');
    assert(await reviewTitle().isVisible(), 'Refused cleanup dismissed review');
    assert.equal((await appPage.locator('sj-account-cache [role="status"]').allTextContents()).some(text => /reclaimed/.test(text)), false, 'Refusal claimed recovered space');
  } finally {
    await external('start');
    await until('retained account remounted after refusal', async () => (await external('snapshot')).accounts.find(account => account.identity.id === 'alice').mount === 'Mounted');
    await appPage.clock.resume();
  }
  await appPage.getByRole('button', { name: /^(Refresh health|Retry connection)$/ }).click();
  await until('storage controls reenabled after reconnect', () => appPage.getByRole('button', { name: 'Remove eligible local copies', exact: true }).isEnabled());
  await button(appPage, 'Cancel cleanup');
  assert.deepEqual(await external('cache-evidence'), cloudBefore, 'Refused cleanup lost protected bytes or cloud entries');
  const native = await external('a11y', { id: 'alice' });
  assert(native.includes('Evictable cache budget'), 'Native accessibility lost budget editor');
  assert(native.includes('Clean cache…'), 'Native accessibility lost cleanup action');
  fs.writeFileSync(path.join(root, backend + '-cache-atspi.json'), JSON.stringify(native, null, 2));
  for (const dark of [false, true]) {
    await external('desktop', { appearance: dark ? 1 : 2, accent: null });
    await until('settings follows external appearance', () => appPage.locator('html').evaluate((node, expected) => node.dataset.appearance === expected, dark ? 'dark' : 'light'));
    const readability = await appPage.getByRole('definition').evaluateAll(nodes => nodes.map(node => {
      const color = value => {
        const parts = value.match(/[\d.]+/g).map(Number);
        const unit = value.startsWith('color(srgb');
        return [parts[0] * (unit ? 255 : 1), parts[1] * (unit ? 255 : 1), parts[2] * (unit ? 255 : 1), parts[3] ?? 1];
      };
      const ancestors = [];
      for (let parent = node; parent; parent = parent.parentElement) ancestors.push(parent);
      let background = [255, 255, 255];
      for (const parent of ancestors.reverse()) {
        const layer = color(getComputedStyle(parent).backgroundColor);
        background = background.map((channel, index) => layer[index] * layer[3] + channel * (1 - layer[3]));
      }
      const foreground = color(getComputedStyle(node).color);
      const text = background.map((channel, index) => foreground[index] * foreground[3] + channel * (1 - foreground[3]));
      const luminance = channels => channels.map(channel => {
        channel /= 255; return channel <= 0.04045 ? channel / 12.92 : ((channel + 0.055) / 1.055) ** 2.4;
      }).reduce((sum, channel, index) => sum + channel * [0.2126, 0.7152, 0.0722][index], 0);
      const a = luminance(text), b = luminance(background);
      return { text: node.textContent, background, foreground: text, contrast: (Math.max(a, b) + 0.05) / (Math.min(a, b) + 0.05) };
    }));
    assert(readability.length >= 5, 'Storage usage classes are not exposed as definitions');
    for (const sample of readability) assert(sample.contrast >= 4.5, 'Unreadable storage amount: ' + sample.text);
    fs.writeFileSync(path.join(root, `${backend}-cache-${dark ? 'dark' : 'light'}-contrast.json`), JSON.stringify(readability, null, 2));
    for (const [width, height] of [[1280, 800], [360, 640], [640, 480]]) {
      await resize([width, height]);
      await until('native cache window resized', () => appPage.evaluate(size => innerWidth === size[0] && innerHeight === size[1], [width, height]));
      assert(await appPage.evaluate(() => document.documentElement.scrollWidth <= innerWidth), 'Cache usage overflows constrained window');
      await appPage.getByText(mountPath, { exact: false }).first().scrollIntoViewIfNeeded();
      assert(await appPage.getByText(mountPath, { exact: false }).first().evaluate(node => node.scrollWidth <= node.clientWidth), 'Mount path is clipped instead of wrapping');
      await openReview();
      for (const label of ['Cancel cleanup', 'Remove eligible local copies']) {
        const action = appPage.getByRole('button', { name: label, exact: true });
        await action.scrollIntoViewIfNeeded();
        const box = await action.boundingBox();
        assert(box && box.width >= 40 && box.height >= 40, 'Undersized review action: ' + label);
      }
      await reviewTitle().focus();
      const outline = await reviewTitle().evaluate(node => ({ width: getComputedStyle(node).outlineWidth, style: getComputedStyle(node).outlineStyle }));
      assert(parseFloat(outline.width) >= 3 && outline.style !== 'none', 'Cleanup title lacks visible focus');
      await captureEvidence(appPage, `${backend}-cache-${dark ? 'dark' : 'light'}-${width}x${height}`, [width, height]);
      await cancelReview();
      await appPage.keyboard.press('Shift+Tab');
      await focused(appPage.getByRole('button', { name: 'Apply cache budget', exact: true }), 'constrained keyboard can return to budget controls');
    }
    await resize([1280, 800]);
    await zoom(2);
    await until('native settings 200% zoom', () => appPage.evaluate(() => innerWidth === 640 && innerHeight === 400));
    assert(await appPage.evaluate(() => document.documentElement.scrollWidth <= innerWidth), 'Settings overflow at actual 200% zoom');
    await openReview();
    await captureEvidence(appPage, `${backend}-cache-${dark ? 'dark' : 'light'}-native200`, [640, 400]);
    await cancelReview();
    await appPage.getByText(mountPath, { exact: false }).first().scrollIntoViewIfNeeded();
    assert(await appPage.getByText(mountPath, { exact: false }).first().evaluate(node => node.scrollWidth <= node.clientWidth), 'Mount path is clipped at actual 200% zoom');
    await zoom(1);
  }
  await external('desktop', { appearance: 2, accent: null });
  // Settings owns the real mount/reconnect controls, not just links to Overview.
  const selectedAccount = async () => (await external('snapshot')).accounts.find(account => account.identity.id === 'alice');
  const activityBefore = await external('activity-evidence', { id: 'alice' });
  await external('busy-handle', { id: 'alice', value: true, directory: true });
  try {
    await button(appPage, 'Safe unmount');
    await until('settings reports busy mount refusal', async () => (await external('snapshot')).drive_unmount_errors.alice?.includes('fusermount3 exited'));
    await until('busy unmount action settles before next request', async () => await appPage.getByRole('button', { name: 'Safe unmount', exact: true }).getAttribute('aria-disabled') === 'false');
    assert.equal((await selectedAccount()).mount, 'Mounted', 'Busy storage was forced unmounted');
  } finally { await external('busy-handle', { id: 'alice', value: false }); }
  await external('activity-marker', { name: 'fail-unmount', value: true });
  try {
    await button(appPage, 'Safe unmount');
    await until('controlled settings unmount refusal settles', async () => (await external('snapshot')).drive_unmount_errors.alice?.includes('controlled disk unmount refusal'));
    await button(appPage, 'Refresh health');
    await visible(appPage, 'controlled disk unmount refusal');
    assert.equal((await selectedAccount()).mount, 'Mounted');
  } finally { await external('activity-marker', { name: 'fail-unmount', value: false }); }
  await button(appPage, 'Safe unmount');
  await until('settings unmount completes', async () => (await selectedAccount()).mount === 'Unmounted');
  await button(appPage, 'Open streamed storage');
  await visible(appPage, 'Mount this account before opening storage');
  assert.deepEqual((await external('activity-evidence', { id: 'alice' })).opened_paths, activityBefore.opened_paths, 'Unmounted backing storage reached opener');
  await external('mount-obstruction', { id: 'alice', value: true });
  try {
    await button(appPage, 'Mount streamed storage');
    await until('settings mount refusal', async () => typeof (await selectedAccount()).mount === 'object');
    await button(appPage, 'Refresh health');
    await appPage.getByRole('button', { name: 'Retry mount', exact: true }).waitFor();
  } finally { await external('mount-obstruction', { id: 'alice', value: false }); }
  await button(appPage, 'Retry mount');
  await until('settings remount completes', async () => (await selectedAccount()).mount === 'Mounted');
  await external('offline', { value: false });
  await button(appPage, 'Refresh health');
  for (const identity of ['bob', 'unavailable', 'alice']) {
    await external('authorization-input', { identity });
    await button(appPage, 'Reconnect');
    const dialog = appPage.getByRole('dialog');
    await dialog.getByText('alice@example.test', { exact: false }).waitFor();
    await dialog.getByRole('button', { name: 'Continue reconnect', exact: true }).click();
    await until('same account sign-in settles', async () => !(await external('snapshot')).authorizing);
    await button(appPage, 'Refresh health');
    if (identity === 'bob') await visible(appPage, 'different Google account');
    if (identity === 'unavailable') await visible(appPage, 'unavailable');
    assert.deepEqual((await external('activity-evidence', { id: 'alice' })).credential_saves, identity === 'alice' ? [...activityBefore.credential_saves, 'alice'] : activityBefore.credential_saves, 'Reconnect published credentials for the wrong identity');
  }
  await external('offline', { value: true });
  await button(appPage, 'Refresh health');
  assert.deepEqual(await external('cache-evidence'), cloudBefore, 'Settings mount/reconnect lost retained work or changed cloud contents');
  const storageAfterActions = (await external('snapshot')).accounts.find(account => account.identity.id === 'alice');
  assert.deepEqual(storageAfterActions.pins.map(pin => pin.entry_id), pinnedBefore, 'Mount/reconnect discarded pin intent');
  assert.deepEqual(storageAfterActions.uploads, pendingBefore, 'Mount/reconnect discarded pending uploads');
  assert.deepEqual(storageAfterActions.conflicts, conflictBefore, 'Mount/reconnect discarded conflicts');
  snapshot = await external('snapshot');
  assert.deepEqual(snapshot.accounts.find(account => account.identity.id === 'bob'), bob, 'Settings actions changed another account');
  await appPage.getByRole('button', { name: 'Review disconnect', exact: true }).focus();
  await appPage.keyboard.press('Enter');
  await appPage.getByRole('heading', { name: 'Disconnect account', exact: true }).waitFor();
  await appPage.getByText('alice@example.test', { exact: false }).first().waitFor();
  await button(appPage, 'Account settings');
  await appPage.getByRole('heading', { name: 'Offline storage', exact: true }).waitFor();
  fs.writeFileSync(path.join(root, backend + '-cache-before-restart.json'), JSON.stringify(await external('snapshot'), null, 2));
  await external('stop');
  await external('start');
  await button(appPage, 'Refresh health');
  await until('budget persists across daemon restart', async () => (await external('snapshot')).accounts.find(a => a.identity.id === 'alice').cache_bytes === 2097152);
  await until('persisted budget is visible in actual settings', async () => (await appPage.locator('[data-cache-budget]').innerText()) === '2,097,152 bytes');
  snapshot = await external('snapshot');
  assert.equal(snapshot.accounts.find(a => a.identity.id === 'bob').cache_bytes, bob.cache_bytes);
  assert.deepEqual(await external('cache-evidence'), cloudBefore, 'Restart lost retained local contents');
  fs.writeFileSync(path.join(root, backend + '-cache-after-restart.json'), JSON.stringify(snapshot, null, 2));
  console.log(`PASS ${backend}: actual settings budget/usage classes; protected pinned/pending/conflict bytes; cleanup cancel/refusal/in-use retry; low-space refusal; identity-bound mount/reconnect; disconnect navigation; persistent restart; native accessibility; light/dark native windows and actual 200% zoom.`);
};
