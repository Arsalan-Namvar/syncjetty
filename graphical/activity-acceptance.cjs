'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');

// Actual accessible Electron controls -> allowlisted helper -> real daemon,
// persistence and FUSE. Only the external adapters/filesystem consumers vary.
module.exports = async ({ page, external, until, button, visible, root, backend, resize, zoom, captureEvidence }) => {
  await page.clock.install();
  const snapshot = () => external('snapshot');
  const evidence = () => external('activity-evidence', { id: 'alice' });
  const account = async id => (await snapshot()).accounts.find(a => a.identity.id === id);
  const settled = predicate => until('selected account public outcome', async () => predicate(await account('alice')));
  const marker = (name, value) => external('activity-marker', { name, value });
  const control = name => page.getByRole('button', { name, exact: true });
  const click = name => button(page, name);
  const reconnect = async identity => {
    await external('authorization-input', { identity });
    await click('Reconnect');
    const dialog = page.getByRole('dialog', { name: 'Review same-account reconnect' });
    await dialog.getByText('alice@example.test', { exact: false }).waitFor();
    assert.equal(await dialog.getByText('ID: alice', { exact: true }).isVisible(), false, 'Reconnect exposes technical identity without a request');
    await dialog.getByText('Account details', { exact: true }).click();
    await dialog.getByText('ID: alice', { exact: true }).waitFor();
    await dialog.getByRole('button', { name: 'Continue reconnect', exact: true }).click();
  };
  for (const id of ['alice', 'bob']) {
    await external('connect', { id });
    await external('activate', { id });
    await external('offline', { id, value: true });
    await external('paused', { id, value: true });
  }
  await click('Refresh health');
  await page.getByRole('button', { name: /Open Overview.*alice@example.test/ }).click();
  const activity = page.locator('sj-account-activity');
  await activity.getByRole('heading', { name: 'Account activity', exact: true }).waitFor();
  await activity.getByText('alice@example.test', { exact: false }).waitFor();
  assert.equal(await activity.getByText('Account ID: alice', { exact: true }).isVisible(), false, 'Routine activity exposes technical identity');
  await activity.getByText('Activity details', { exact: true }).click();
  await activity.getByText('Account ID: alice', { exact: true }).waitFor();
  await activity.getByText(/Pause stops background work.*on-demand/).waitFor();
  await activity.getByText(/Work offline blocks.*network/).waitFor();
  await activity.getByText(/Resume leaves Work offline unchanged/).waitFor();
  await activity.getByText('Activity details', { exact: true }).click();
  assert.equal(await page.getByRole('button', { name: 'Help', exact: true }).count(), 0);
  const bob = await account('bob');
  const bobEvidence = await external('activity-evidence', { id: 'bob' });
  async function isolated() {
    assert.deepEqual(await account('bob'), bob, 'Selected action changed unrelated account');
    const now = await external('activity-evidence', { id: 'bob' });
    assert.deepEqual(now.remote, bobEvidence.remote, 'Unrelated provider bytes changed');
    assert.equal(now.credential_saves.filter(id => id === 'bob').length, bobEvidence.credential_saves.filter(id => id === 'bob').length, 'Unrelated credentials replaced');
  }
  const offlineBefore = await evidence();
  await click('Resume');
  await settled(a => !a.paused && a.work_offline);
  await click('Sync now');
  await visible(page, 'no network check was performed');
  assert.doesNotMatch(await activity.getByRole('status').innerText(), /Metadata check requested/i, 'Offline refusal also claimed a successful check request');
  await reconnect('alice');
  await visible(page, 'Turn off Work offline before reconnecting');
  const uncached = await external('read-uncached', { id: 'alice' });
  assert('errno' in uncached, 'Offline uncached read returned contents instead of refusal');
  const offlineAfter = await evidence();
  assert.deepEqual(offlineAfter.network, offlineBefore.network, 'Offline action reached provider');
  assert.deepEqual(offlineAfter.authorizations, offlineBefore.authorizations, 'Offline reconnect reached consent');
  await isolated();

  await click('Pause');
  await settled(a => a.paused);
  await click('Work offline');
  await settled(a => a.paused && !a.work_offline);
  assert.deepEqual(await external('read-uncached', { id: 'alice' }), [...Buffer.from('paused on-demand bytes\x00\xff', 'latin1')], 'Pause blocked explicit on-demand bytes');
  await external('save', { id: 'alice' });
  const saved = [...Buffer.from('durable workspace local save\x00\xff', 'latin1')];
  await marker('fail-list-alice', true);
  await click('Sync now');
  await settled(a => !a.checking && a.check_error !== null);
  await visible(page, 'Metadata check');
  assert((await account('alice')).paused, 'Sync now resumed activity');
  assert.deepEqual(await external('read-mounted', { id: 'alice' }), saved);
  assert.deepEqual((await evidence()).remote.file.bytes, [...Buffer.from('baseline')], 'Sync now uploaded paused work');
  await marker('fail-list-alice', false);
  await click('Sync now');
  await settled(a => !a.checking && a.check_error === null);
  await activity.getByRole('status').filter({ hasText: /Metadata check requested/ }).waitFor();
  assert.doesNotMatch(await activity.getByRole('status').innerText(), /fully synced|sync complete|upload complete/i);
  assert((await account('alice')).uploads.length > 0, 'Metadata request falsely completed paused upload');
  await isolated();

  // Busy presentation must not disable/remove the focused element.
  await external('suspend', { value: true });
  try {
    await control('Work offline').focus();
    await page.keyboard.press('Enter');
    await page.getByRole('progressbar', { name: 'Account action in progress' }).waitFor();
    assert(await control('Work offline').evaluate(node => document.activeElement === node), 'Busy action lost focus');
    await external('desktop', { appearance: 1, accent: null });
    assert(await control('Work offline').evaluate(node => document.activeElement === node), 'Background appearance update stole action focus');
  } finally { await external('suspend', { value: false }); }
  await settled(a => a.work_offline);
  await page.getByRole('progressbar', { name: 'Account action in progress' }).waitFor({ state: 'hidden' });
  await click('Work offline');
  await settled(a => !a.work_offline);

  const credentialsBefore = (await evidence()).credential_saves;
  await click('Reconnect');
  await page.getByRole('dialog').getByRole('button', { name: 'Cancel review', exact: true }).click();
  await until('Review cancellation restores trigger focus', () => control('Reconnect').evaluate(node => document.activeElement === node));
  assert.deepEqual((await evidence()).credential_saves, credentialsBefore);
  await reconnect('cancel');
  await control('Cancel sign-in for alice@example.test').waitFor();
  const pendingAlice = (await snapshot()).authorization_operation;
  assert.equal(pendingAlice.reconnect, 'alice');
  for (const destination of ['All accounts', 'App preferences']) {
    await click(destination);
    await page.getByRole('heading', { name: destination, exact: true }).waitFor();
    await click('Overview');
    await control('Cancel sign-in for alice@example.test').waitFor();
    assert.deepEqual((await snapshot()).authorization_operation, pendingAlice, 'Navigation replaced pending authorization');
  }
  await click('Cancel sign-in for alice@example.test');
  await until('authorization cancelled', async () => !(await snapshot()).authorizing);
  assert.deepEqual((await evidence()).credential_saves, credentialsBefore);
  await isolated();

  // An operation started outside this helper is equally cancellable after navigation.
  const externalAlice = await external('authorization-start', { id: 'alice' });
  assert.notEqual(externalAlice.authorization_operation.id, pendingAlice.id, 'Connect reused an operation ID');
  await click('Refresh health');
  await control('Cancel sign-in for alice@example.test').waitFor();
  await click('All accounts');
  await click('App preferences');
  await click('Overview');
  await control('Cancel sign-in for alice@example.test').waitFor();

  // Freeze only browser polling timers: the genuine Alice control now carries
  // a stale public operation while another surface replaces it with Bob's.
  await page.clock.pauseAt(new Date(Date.now() + 1000));
  let replacement;
  try {
    await external('offline', { id: 'bob', value: false });
    replacement = await external('authorization-replace', { id: 'bob', operation: externalAlice.authorization_operation });
    assert.equal(replacement.authorization_operation.reconnect, 'bob');
    await control('Cancel sign-in for alice@example.test').focus();
    await page.keyboard.press('Enter');
  } finally { await page.clock.resume(); }
  await visible(page, 'Cancel sign-in refused or failed');
  assert.deepEqual((await snapshot()).authorization_operation, replacement.authorization_operation, 'Stale Alice control cancelled Bob authorization');
  await click('Refresh health');
  await control('Cancel sign-in for alice@example.test').waitFor({ state: 'hidden' });
  await click('All accounts');
  await page.getByRole('button', { name: /Open Overview.*bob@example.test/ }).click();
  await control('Cancel sign-in for bob@example.test').waitFor();
  await click('Cancel sign-in for bob@example.test');
  await until('other-surface authorization cancelled', async () => !(await snapshot()).authorizing);
  await external('offline', { id: 'bob', value: true });
  await click('All accounts');
  await page.getByRole('button', { name: /Open Overview.*alice@example.test/ }).click();
  await isolated();
  await reconnect('bob');
  await until('wrong identity rejected', async () => (await snapshot()).notice?.includes('different Google account'));
  await visible(page, 'different Google account');
  assert.deepEqual((await evidence()).credential_saves, credentialsBefore, 'Wrong identity saved credentials');
  await isolated();
  await reconnect('unavailable');
  await until('provider authorization failed', async () => !(await snapshot()).authorizing);
  await visible(page, 'unavailable');
  assert.deepEqual((await evidence()).credential_saves, credentialsBefore);
  await external('revoke', { id: 'alice' });
  await click('Sync now');
  await visible(page, 'Reconnect this account');
  await reconnect('alice');
  await settled(a => !a.needs_reconnect);
  assert.deepEqual((await evidence()).credential_saves, [...credentialsBefore, 'alice']);
  assert.deepEqual(await external('read-mounted', { id: 'alice' }), saved);
  await isolated();

  const openedBefore = (await evidence()).opened_paths.length;
  await click('Open streamed storage');
  await until('mounted root passed to external opener', async () => (await evidence()).opened_paths.length === openedBefore + 1);
  assert.equal((await evidence()).opened_paths.at(-1), path.join(root, 'alice-drive'));
  await visible(page, 'Open storage requested for account alice');
  await marker('fail-opener', true);
  await click('Open streamed storage');
  await visible(page, 'default application rejected the storage folder');
  await marker('fail-opener', false);
  await marker('hold-opener', true);
  await click('Open streamed storage');
  await until('held storage opener started', async () => (await evidence()).opened_paths.length === openedBefore + 3);
  await click('Safe unmount');
  await visible(page, 'storage opener is running');
  assert.equal((await account('alice')).mount, 'Mounted');
  await marker('hold-opener', false);
  await visible(page, 'Open storage requested for account alice');

  await click('Safe unmount');
  await settled(a => a.mount === 'Unmounted');
  await click('Mount streamed storage');
  await settled(a => a.mount === 'Mounted');
  for (const directory of [false, true]) {
    await external('busy-handle', { id: 'alice', value: true, directory });
    try {
      await click('Safe unmount');
      await until('kernel busy refusal', async () => (await snapshot()).drive_unmount_errors.alice?.includes('fusermount3 exited'));
      await visible(page, 'Close files and working directories');
      assert.equal((await account('alice')).mount, 'Mounted');
      assert.deepEqual(await external('read-mounted', { id: 'alice' }), saved);
    } finally { await external('busy-handle', { id: 'alice', value: false }); }
    await click('Safe unmount');
    await settled(a => a.mount === 'Unmounted');
    await click('Mount streamed storage');
    await settled(a => a.mount === 'Mounted');
  }
  await marker('fail-unmount', true);
  await click('Safe unmount');
  await visible(page, 'controlled disk unmount refusal');
  assert.equal((await account('alice')).mount, 'Mounted');
  await marker('fail-unmount', false);
  await click('Safe unmount');
  await settled(a => a.mount === 'Unmounted');
  const openedUnmounted = (await evidence()).opened_paths;
  await click('Open streamed storage');
  await visible(page, 'Mount this account before opening storage');
  assert.deepEqual((await evidence()).opened_paths, openedUnmounted, 'Unmounted backing directory reached opener');
  await external('mount-obstruction', { id: 'alice', value: true });
  await click('Mount streamed storage');
  await settled(a => typeof a.mount === 'object' && a.mount.Failed);
  await control('Retry mount').waitFor();
  await external('mount-obstruction', { id: 'alice', value: false });
  await click('Retry mount');
  await settled(a => a.mount === 'Mounted');
  assert.deepEqual(await external('read-mounted', { id: 'alice' }), saved, 'Unmount/remount lost retained bytes');
  assert((await account('alice')).uploads.length > 0, 'Lifecycle discarded pending work');
  await click('Resume');
  await settled(a => !a.paused && !a.work_offline && !a.checking && a.uploads.every(upload => upload.state === 'Uploaded'));
  await until('resumed local work uploaded to controlled provider', async () => {
    try { assert.deepEqual((await evidence()).remote.file.bytes, saved); return true; } catch { return false; }
  });
  await click('Pause');
  await settled(a => a.paused);
  const lifecycleEvidence = await evidence();
  assert(lifecycleEvidence.unmount_arguments.length > 0);
  for (const args of lifecycleEvidence.unmount_arguments) assert.equal(args, "['-u', '--', '" + path.join(root, 'alice-drive') + "']", 'Unmount did not use only safe selected-account flags');
  await isolated();
  const nativeActions = ['Resume', 'Work offline', 'Sync now', 'Reconnect', 'Safe unmount', 'Open streamed storage'];
  const native = await external('a11y', { id: 'alice', required: nativeActions });
  for (const name of nativeActions) assert(native.includes(name), 'Native accessible action missing: ' + name);
  fs.writeFileSync(path.join(root, backend + '-activity-state.json'), JSON.stringify(await snapshot(), null, 2));
  await page.emulateMedia({ reducedMotion: 'reduce' });
  for (const [mode, appearance] of [['light', 2], ['dark', 1]]) {
    await external('desktop', { appearance, accent: null });
    await until('activity adopts ' + mode, () => page.evaluate(expected => document.documentElement.dataset.appearance === expected, mode));
    for (const size of [[1280, 800], [360, 640], [640, 480]]) {
      await resize(size);
      await until('activity native size ' + size, () => page.evaluate(expected => innerWidth === expected[0] && innerHeight === expected[1], size));
      assert(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), 'Activity overflow at ' + mode + size);
      await control('Resume').focus(); await page.keyboard.press('Tab');
      assert(await control('Work offline').evaluate(node => document.activeElement === node), 'Activity keyboard order lost');
      assert(await control('Work offline').evaluate(node => [getComputedStyle(node), getComputedStyle(node, '::after')].some(style => style.outlineStyle !== 'none' && parseFloat(style.outlineWidth) >= 3)), 'Activity focus ring missing');
      for (const name of nativeActions) {
        const target = await control(name).boundingBox();
        assert(target && target.width >= 40 && target.height >= 40, 'Activity target too small: ' + name);
      }
      const readability = await activity.getByRole('heading', { name: 'Account activity', exact: true }).evaluate(node => {
        const canvas = document.createElement('canvas'); canvas.width = canvas.height = 1;
        const context = canvas.getContext('2d');
        const rgba = color => { context.clearRect(0, 0, 1, 1); context.fillStyle = color; context.fillRect(0, 0, 1, 1); return [...context.getImageData(0, 0, 1, 1).data].map((value, index) => index === 3 ? value / 255 : value); };
        const layers = [];
        for (let ancestor = node; ancestor; ancestor = ancestor.parentElement) layers.unshift(rgba(getComputedStyle(ancestor).backgroundColor));
        const background = layers.reduce((base, color) => color.slice(0, 3).map((value, index) => value * color[3] + base[index] * (1 - color[3])), [255, 255, 255]);
        const text = rgba(getComputedStyle(node).color);
        const luminance = color => color.slice(0, 3).map(value => { value /= 255; return value <= .04045 ? value / 12.92 : ((value + .055) / 1.055) ** 2.4; }).reduce((total, value, index) => total + value * [.2126, .7152, .0722][index], 0);
        const a = luminance(text), b = luminance(background);
        return { text, background, contrast: (Math.max(a, b) + .05) / (Math.min(a, b) + .05) };
      });
      assert(readability.contrast >= 4.5, 'Activity text is unreadable over its composited glass surface');
      fs.writeFileSync(path.join(root, `${backend}-activity-${mode}-${size.join('x')}-readability.json`), JSON.stringify(readability, null, 2));
      await captureEvidence(page, `${backend}-activity-${mode}-${size.join('x')}`, size);
      await click('Reconnect');
      const review = page.getByRole('dialog', { name: 'Review same-account reconnect' });
      await review.waitFor();
      const cancel = review.getByRole('button', { name: 'Cancel review', exact: true });
      await until('reconnect initially focuses Cancel', () => cancel.evaluate(node => document.activeElement === node));
      await cancel.press('Shift+Tab');
      assert(await review.evaluate(node => node.contains(document.activeElement)), 'Reconnect focus escaped modal');
      await captureEvidence(page, `${backend}-reconnect-${mode}-${size.join('x')}`, size);
      await page.keyboard.press('Escape');
      await until('reconnect returns focus', () => control('Reconnect').evaluate(node => document.activeElement === node));
      assert(await page.evaluate(() => matchMedia('(prefers-reduced-motion: reduce)').matches));
    }
    await resize([1280, 800]); await zoom(2);
    await until('activity native200 geometry', () => page.evaluate(() => innerWidth === 640 && innerHeight === 400));
    assert(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), 'Activity overflow at native200');
    await control('Work offline').focus();
    await captureEvidence(page, `${backend}-activity-${mode}-native200`, [640, 400]);
    await click('Reconnect');
    await page.getByRole('dialog', { name: 'Review same-account reconnect' }).waitFor();
    await captureEvidence(page, `${backend}-reconnect-${mode}-native200`, [640, 400]);
    await page.keyboard.press('Escape');
    await until('native200 reconnect restores focus', () => control('Reconnect').evaluate(node => document.activeElement === node));
    await zoom(1);
  }
  await resize([1280, 800]);
  console.log('PASS ' + backend + ': account activity controls, offline no-network/Resume, paused on-demand and metadata-only check, reconnect review/cancel/wrong identity/auth failure, mounted opener/unmounted refusal, busy file/directory/opener, provider/mount/unmount/opener failures, retained pending bytes and unrelated-account isolation.');
};
