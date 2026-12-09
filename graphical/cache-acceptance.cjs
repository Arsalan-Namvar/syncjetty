'use strict';
// Actual Material controls -> workspace bridge -> real daemon, persistence and
// mounted files. Only external Google/credential/disk adapters are controlled.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');

module.exports = async ({ external, until, visible, button, launch, backend, root, resize }) => {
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
    await appPage.getByRole('heading', { name: 'Cache and protected storage', exact: true }).waitFor();
  };
  await chooseAccount();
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
  await button(appPage, 'Apply cache budget');
  await visible(appPage, 'Cache budget saved: 2,097,152 bytes');
  let snapshot = await external('snapshot');
  let alice = snapshot.accounts.find(a => a.identity.id === 'alice');
  assert.equal(alice.cache_bytes, 2097152);
  assert.equal(alice.mount, 'Mounted', 'Budget editing unmounted the selected account');
  assert.equal(alice.activated, true);
  assert.deepEqual(snapshot.accounts.find(a => a.identity.id === 'bob'), bob, 'Selected budget changed another account');
  await until('saved budget visible', async () => (await appPage.locator('[data-cache-budget]').innerText()) === '2,097,152 bytes');
  await button(appPage, 'Refresh health');
  await visible(appPage, 'Pinned contents, pending uploads, and conflicts are protected outside');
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
    await until('cleanup reports actual engine outcome', async () => (await appPage.locator('sj-account-cache [role="status"]').allTextContents()).some(t => t.includes('Account alice: reclaimed')));
    await focused(cleanupTrigger(), 'completed cleanup restores surviving trigger focus');
    return (await appPage.locator('sj-account-cache [role="status"]').allTextContents()).find(t => t.includes('Account alice: reclaimed'));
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
  const native = await external('a11y', { id: 'alice' });
  assert(native.includes('Evictable cache budget'), 'Native accessibility lost budget editor');
  assert(native.includes('Clean cache…'), 'Native accessibility lost cleanup action');
  fs.writeFileSync(path.join(root, backend + '-cache-atspi.json'), JSON.stringify(native, null, 2));
  for (const [width, height] of [[360, 640], [640, 480]]) {
    await resize([width, height]);
    await until('native cache window resized', async () => (await appPage.evaluate(() => innerWidth)) === width);
    assert(await appPage.evaluate(() => document.documentElement.scrollWidth <= innerWidth), 'Cache usage overflows constrained window');
    await openReview();
    await cancelReview();
    await appPage.keyboard.press('Shift+Tab');
    await focused(appPage.getByRole('button', { name: 'Apply cache budget', exact: true }), 'constrained keyboard can return to budget controls');
    await appPage.screenshot({ path: path.join(root, `${backend}-cache-${width}x${height}.png`), fullPage: true });
  }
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
  console.log(`PASS ${backend}: actual Material budget controls; invalid inputs; MiB units; mounted account isolation; eligible cleanup; pinned/pending/conflict byte protection; open-copy retention and retry; low-space refusal/retry; persistent restart; native accessibility; constrained usage.`);
};
