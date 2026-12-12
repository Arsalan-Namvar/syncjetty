'use strict';
// Actual Material controls -> allowlisted helper -> real daemon/persistence/FUSE.
// Only the external desktop notification/service manager and provider/credential/
// disk/opener adapters are controlled. Missing display/FUSE is a hard failure.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');

module.exports = async function lifecycleAcceptance({ external, launch, nativeClose, close, until, root, backend, resize, zoom, nativeAction, captureEvidence }) {
  let page = await launch();
  const button = name => page.getByRole('button', { name, exact: true });
  const text = value => page.getByText(value, { exact: false }).first().waitFor();
  const snapshot = () => external('snapshot');
  const account = (state, id) => state.accounts.find(account => account.identity.id === id);
  // Background metadata checks may refresh timestamps and reorder remote rows.
  // Compare lifecycle safety, not discovery scheduling or cache-access recency.
  function preservedAccount(state) {
    const { identity, mount_path, cache_bytes, activated, needs_reconnect,
      work_offline, paused, mount, mount_identity, uploads, conflicts,
      pending_deletions, namespace_changes, pins, pinned_shortcuts } = state;
    return { identity, mount_path, cache_bytes, activated, needs_reconnect,
      work_offline, paused, mount, mount_identity, uploads, conflicts,
      pending_deletions, namespace_changes, pins, pinned_shortcuts,
      remote_files: [...state.remote_files].sort((a, b) => a.entry.id.localeCompare(b.entry.id)) };
  }
  function preservedAccounts(state) {
    return state.accounts.map(preservedAccount).sort((a, b) => a.identity.id.localeCompare(b.identity.id));
  }
  function retainedBytes(state) {
    return state.accounts.map(account => ({ id: account.identity.id,
      bytes: fs.readFileSync(path.join(account.mount_path, 'file.bin')) }))
      .sort((a, b) => a.id.localeCompare(b.id));
  }
  async function selected(id, destination = 'Overview') {
    await button('All accounts').click(); await button('Refresh health').click();
    await page.getByRole('button', { name: new RegExp('Open Overview.*' + id + '@example.test') }).click();
    if (destination !== 'Overview') await button(destination).click();
  }
  async function layout() { return external('tray-layout'); }
  function nodes(node) { return [node, ...(node[2] || []).flatMap(nodes)]; }
  async function tray(id, label) {
    let item;
    await until('public tray account action ' + id + ' ' + label, async () => {
      const tree = await layout();
      const scope = id ? nodes(tree).find(node => String(node[1].label).startsWith(id + '@example.test')) : tree;
      item = scope && nodes(scope).find(node => node[1].label === label && node[1].enabled);
      return !!item;
    });
    await external('tray-action', { item: item[0], id, label });
  }
  let capturedRefusal = false;
  async function refusesQuit() {
    await page.emulateMedia({ reducedMotion: 'reduce' });
    assert(await page.evaluate(() => matchMedia('(prefers-reduced-motion: reduce)').matches));
    await button('Quit Syncjetty').focus();
    await page.keyboard.press('Enter');
    const refusal = page.getByRole('alert').filter({ hasText: 'Quit refused or failed' });
    await refusal.waitFor();
    assert(await button('Quit Syncjetty').evaluate(node => document.activeElement === node), 'Quit refusal stole keyboard focus');
    assert.match(await refusal.innerText(), /close.*files.*directories.*retry/i, 'Quit refusal offers no safe retry');
    await until('current safe Quit request settled', async () => await button('Quit Syncjetty').getAttribute('aria-busy') === 'false' && (await snapshot()).notice.startsWith('Quit refused:'));
    const state = await snapshot();
    const alice = account(state, 'alice');
    if (!capturedRefusal) {
      capturedRefusal = true;
      for (const [mode, appearance] of [['light', 2], ['dark', 1]]) {
        await external('desktop', { appearance, accent: null });
        await until('refusal adopts ' + mode, () => page.evaluate(expected => document.documentElement.dataset.appearance === expected, mode));
        for (const size of [[360, 640], [640, 480], [1280, 800]]) {
          await resize(size);
          await until('refusal native viewport', () => page.evaluate(expected => innerWidth === expected[0] && innerHeight === expected[1], size));
          assert(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), 'Quit refusal overflows ' + size);
          await refusal.scrollIntoViewIfNeeded();
          assert(await refusal.isVisible(), 'Quit refusal hidden at constrained size');
          await captureEvidence(page, `${backend}-quit-refusal-${mode}-${size.join('x')}`, size);
        }
        await zoom(2);
        await until('refusal native200 viewport', () => page.evaluate(() => innerWidth === 640 && innerHeight === 400));
        assert(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), 'Quit refusal overflows native200');
        await refusal.scrollIntoViewIfNeeded();
        await captureEvidence(page, `${backend}-quit-refusal-${mode}-native200`, [640, 400]);
        await zoom(1);
      }
    }
    assert(alice && alice.uploads.length && alice.conflicts.length, 'Refusal lost durable local work or conflict');
    assert.equal(alice.mount, 'Mounted');
    assert.deepEqual(fs.readFileSync(path.join(root, 'alice-drive/file.bin')), Buffer.from('durable workspace local save\0\xff', 'latin1'));
    assert(await button('Quit Syncjetty').isVisible(), 'Refusal closed controls');
  }

  await external('connect', { id: 'alice' }); await external('connect', { id: 'bob' });
  await external('activate', { id: 'alice' }); await external('hydrate', { id: 'alice' });
  await external('activate', { id: 'bob' }); await external('hydrate', { id: 'bob' });
  await external('offline', { id: 'alice', value: true }); await external('save', { id: 'alice' });
  await external('conflict', { id: 'alice' }); await external('offline', { id: 'alice', value: true });
  const before = await snapshot();
  const beforeAccounts = preservedAccounts(before);
  const beforeBytes = retainedBytes(before);
  // Preferences are app-wide and startup changes only persistent enablement.
  await nativeAction('App preferences'); await text('Login startup: Disabled');
  await nativeAction('Enable login startup'); await text('Login startup: Enabled');
  assert.equal((await external('service-evidence')).enabled, true);
  assert.deepEqual(preservedAccounts(await snapshot()), beforeAccounts, 'Startup opt-in started/stopped/changed account work');
  assert.deepEqual(retainedBytes(before), beforeBytes, 'Startup opt-in changed retained mounted bytes');
  await button('Disable login startup').click(); await text('Login startup: Disabled');
  assert.equal((await external('service-evidence')).enabled, false, 'Startup disable left persistent enablement installed');
  assert.deepEqual(preservedAccounts(await snapshot()), beforeAccounts, 'Startup disable started/stopped/changed account work');
  assert.deepEqual(retainedBytes(before), beforeBytes, 'Startup disable changed retained mounted bytes');
  await external('service-mode', { value: 'permission' });
  await button('Enable login startup').click(); await text('Failed to enable unit: Access denied');
  assert.equal((await external('service-evidence')).enabled, false);
  assert.equal(await button('Disable login startup').count(), 0, 'Failed enable presented success');
  await external('service-mode', { value: 'missing' });
  await button('Refresh login startup').click(); await text('Login startup unavailable');
  assert.equal(await button('Enable login startup').count(), 0, 'Absent unit presented operable success');
  await external('service-mode', { value: 'disabled' });
  await button('Refresh login startup').click(); await text('Login startup: Disabled');
  await button('Enable login startup').click(); await text('Login startup: Enabled');
  await selected('bob', 'Account settings');
  assert.equal(await button('Disable login startup').count(), 0, 'App preferences leaked into account settings');
  await selected('alice');
  await external('a11y', { id: 'alice', required: ['App preferences', 'Quit Syncjetty'] });
  await button('App preferences').focus(); await page.keyboard.press('Enter');
  await page.getByRole('heading', { name: 'App preferences', exact: true }).waitFor();
  await external('a11y', { id: 'alice', required: ['Login startup', 'Disable login startup', 'Refresh login startup', 'Quit Syncjetty'] });
  await page.emulateMedia({ reducedMotion: 'reduce' });
  for (const [mode, appearance] of [['light', 2], ['dark', 1]]) {
    await external('desktop', { appearance, accent: null });
    await until('lifecycle adopts ' + mode, () => page.evaluate(expected => document.documentElement.dataset.appearance === expected, mode));
    for (const size of [[360, 640], [640, 480], [1280, 800]]) {
      await resize(size);
      await until('lifecycle native controls resized', () => page.evaluate(expected => innerWidth === expected[0] && innerHeight === expected[1], size));
      assert(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), 'Lifecycle overflow at ' + mode + size);
      await button('Close window').focus(); await page.keyboard.press('Tab');
      assert(await button('Quit Syncjetty').evaluate(node => document.activeElement === node), 'Lifecycle keyboard order lost');
      assert(await button('Quit Syncjetty').evaluate(node => [getComputedStyle(node), getComputedStyle(node, '::after')].some(style => style.outlineStyle !== 'none' && parseFloat(style.outlineWidth) >= 3)), 'Quit focus ring missing');
      for (const name of ['Close window', 'Quit Syncjetty']) {
        const target = await button(name).boundingBox();
        assert(target && target.width >= 40 && target.height >= 40, 'Lifecycle target too small: ' + name);
      }
      await captureEvidence(page, `${backend}-lifecycle-${mode}-${size.join('x')}`, size);
    }
    await zoom(2);
    await until('lifecycle native200 geometry', () => page.evaluate(() => innerWidth === 640 && innerHeight === 400));
    assert(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), 'Lifecycle overflow at native200');
    await button('Quit Syncjetty').focus();
    await captureEvidence(page, `${backend}-lifecycle-${mode}-native200`, [640, 400]);
    await zoom(1);
  }

  await external('lifecycle-tray');
  // Closing a native window, unlike Quit, must preserve daemon, mounts, pending
  // work, tray and a pending browser authorization operation.
  const pending = await external('authorization-start', { id: null, identity: 'cancel' });
  assert(pending.authorization_operation);
  await nativeClose();
  const closed = await snapshot();
  assert.equal(closed.authorization_operation.id, pending.authorization_operation.id);
  assert.deepEqual(preservedAccounts(closed), beforeAccounts, 'Close changed account work, mounts or policy');
  assert.deepEqual(retainedBytes(closed), beforeBytes, 'Close changed retained mounted bytes');
  assert((await layout())[2].length > 0, 'Close removed tray');
  page = await launch();
  const actionClosed = page.waitForEvent('close');
  await button('Close window').focus();
  await page.keyboard.press('Enter').catch(error => {
    if (!page.isClosed() || !/Target page, context or browser has been closed/.test(error.message)) throw error;
  });
  await actionClosed;
  await until('Close window action preserves independently running engine', async () => {
    const state = await snapshot();
    return state.authorization_operation?.id === pending.authorization_operation.id;
  });
  assert.deepEqual(preservedAccounts(await snapshot()), beforeAccounts, 'Close action changed account work');
  assert.deepEqual(retainedBytes(await snapshot()), beforeBytes, 'Close action changed saved bytes');
  await close();
  page = await launch();
  await button('App preferences').click(); await text('Login startup: Enabled');
  await button('Disable login startup').click(); await text('Login startup: Disabled');
  assert.equal((await external('service-evidence')).enabled, false, 'Startup disable after relaunch left persistent enablement installed');
  // Account-targeted tray actions, including same-name account identities.
  const alice = preservedAccount(account(await snapshot(), 'alice'));
  await external('paused', { id: 'bob', value: false });
  await tray('bob', 'Pause background work');
  await until('Bob paused', async () => account(await snapshot(), 'bob').paused);
  await tray('bob', 'Work offline');
  await until('Bob Work offline', async () => account(await snapshot(), 'bob').work_offline);
  assert.deepEqual(preservedAccount(account(await snapshot(), 'alice')), alice, 'Bob tray actions changed Alice work, mount or policy');
  await tray('bob', 'Resume background work');
  assert.equal(account(await snapshot(), 'bob').work_offline, true, 'Resume disabled Work offline');
  await tray('bob', 'Go online');
  await until('Bob online explicitly', async () => !account(await snapshot(), 'bob').work_offline);
  await until('Bob resumed', async () => !account(await snapshot(), 'bob').paused);
  await tray('alice', 'Open streamed storage');
  await until('real opener selected mounted account', async () => (await external('activity-evidence', { id: 'alice' })).opened_paths.includes(path.join(root, 'alice-drive')));
  await tray('alice', 'Pending work — review');
  await page.getByRole('heading', { name: 'Pending work', exact: true }).waitFor();
  assert.equal(await page.locator('[data-selected-account-id]').getAttribute('data-selected-account-id'), 'alice');
  await tray('bob', 'Account settings');
  await page.getByRole('heading', { name: 'Account settings', exact: true }).waitFor();
  assert.equal(await page.locator('[data-selected-account-id]').getAttribute('data-selected-account-id'), 'bob');
  // Shared Drive failures are account health, not an empty pending-work queue.
  await external('marker', { name: 'fail-drives', value: true });
  await button('Files').click(); await button('Shared Drives').click();
  let sharedNotification;
  await until('real shared drive notification', async () => {
    sharedNotification = (await external('notifications')).find(item => item.summary.includes('bob@example.test') && item.body.includes('Shared Drive discovery is blocked'));
    return !!sharedNotification;
  });
  const sharedBefore = account(await snapshot(), 'bob');
  await external('notification-action', { notification: sharedNotification.id });
  await page.getByRole('heading', { name: 'Overview', exact: true }).waitFor();
  assert.equal(await page.locator('[data-selected-account-id]').getAttribute('data-selected-account-id'), 'bob');
  await text('Shared Drives:');
  assert.deepEqual(account(await snapshot(), 'bob').conflicts, sharedBefore.conflicts);
  assert.deepEqual(account(await snapshot(), 'bob').uploads, sharedBefore.uploads);
  await external('marker', { name: 'fail-drives', value: false });
  await button('Files').click(); await button('Shared Drives').click();
  await until('explicit shared drive discovery recovery', async () => account(await snapshot(), 'bob').shared_drive_error === null);
  await button('Overview').click();
  await external('revoke', { id: 'bob' });
  await tray('bob', 'Reconnect Google — review account');
  await page.getByRole('heading', { name: 'Overview', exact: true }).waitFor();
  assert.equal(await page.locator('[data-selected-account-id]').getAttribute('data-selected-account-id'), 'bob');
  assert((await snapshot()).authorizing, 'Tray navigation cancelled unrelated pending authorization');
  await button('Cancel pending Google sign-in').click();
  await text('Google sign-in cancellation acknowledged.');
  assert.equal((await snapshot()).authorizing, false, 'Reopened controls could not cancel retained sign-in');
  // Distinct public launch processes must each receive their own acknowledgement.
  const firstLaunch = await external('launch-target', { id: 'alice', problem: 'account' });
  const secondLaunch = await external('launch-target', { id: 'bob', problem: 'settings' });
  for (const launchId of [firstLaunch, secondLaunch]) {
    await until('queued launch independently acknowledged ' + launchId, async () => (await external('launch-result', { launch: launchId })).code !== null);
    assert.equal((await external('launch-result', { launch: launchId })).code, 0);
  }
  // An active actual setup dialog refuses navigation without changing its work.
  await button('All accounts').click();
  await external('authorization-input', { identity: 'cancel' });
  await button('Connect Google').click();
  const setupDialog = page.getByRole('dialog');
  await setupDialog.getByRole('button', { name: 'Connect Google', exact: true }).click();
  await text('Waiting for Google authorization');
  const modalOperation = (await snapshot()).authorization_operation.id;
  const blockedLaunch = await external('launch-target', { id: 'alice', problem: 'pending' });
  await until('modal launch refused with public receipt', async () => (await external('launch-result', { launch: blockedLaunch })).code !== null);
  const blockedResult = await external('launch-result', { launch: blockedLaunch });
  assert.notEqual(blockedResult.code, 0);
  assert.match(blockedResult.output, /dialog|review|close|cancel/i);
  assert(await setupDialog.isVisible(), 'Navigation discarded active setup');
  assert.equal((await snapshot()).authorization_operation.id, modalOperation);
  await setupDialog.getByRole('button', { name: 'Cancel setup', exact: true }).click();
  await setupDialog.waitFor({ state: 'hidden' });
  assert.equal((await snapshot()).authorizing, false);
  const retryLaunch = await external('launch-target', { id: 'bob', problem: 'settings' });
  await until('route retry after explicit dialog cancellation', async () => (await external('launch-result', { launch: retryLaunch })).code !== null);
  assert.equal((await external('launch-result', { launch: retryLaunch })).code, 0);

  // Actual notification action must select the account AND conflict detail;
  // merely presenting the review must not mutate any retained choice/version.
  let notification;
  await until('real notification service receives conflict', async () => {
    notification = (await external('notifications')).find(item => item.summary.includes('alice@example.test') && item.body.includes('Incompatible'));
    return !!notification;
  });
  const conflicts = account(await snapshot(), 'alice').conflicts;
  await external('notification-action', { notification: notification.id });
  await page.getByRole('heading', { name: 'Pending work', exact: true }).waitFor();
  await page.locator('#pending-detail-heading').waitFor();
  assert.equal(await page.locator('[data-selected-account-id]').getAttribute('data-selected-account-id'), 'alice');
  assert.deepEqual(account(await snapshot(), 'alice').conflicts, conflicts);
  await until('notification focuses inspection heading', () => page.getByRole('heading', { name: 'Pending work', exact: true }).evaluate(node => document.activeElement === node));
  assert.equal(await page.getByRole('dialog').count(), 0, 'Notification opened an actionable confirmation');
  await page.getByRole('region', { name: 'Selected pending work detail', exact: true }).getByText('file', { exact: false }).first().waitFor();
  // Launcher absence is an actionable failure, not a successful fire-and-forget.
  await external('launcher-available', { value: false });
  await tray('alice', 'Pending work — review');
  await until('missing tray launcher failure visible', async () => JSON.stringify(await layout()).includes('Workspace review could not open'));
  await external('notification-action', { notification: notification.id });
  await until('notification launcher failure retained publicly', async () => (await snapshot()).notifications.status.includes('could not open'));
  await external('launcher-available', { value: true });
  await tray('alice', 'Pending work — review');
  await page.getByRole('heading', { name: 'Pending work', exact: true }).waitFor();
  await external('launch-target', { id: 'disconnected', problem: 'pending' });
  await text('Requested account disconnected is disconnected');
  assert.deepEqual(account(await snapshot(), 'alice').conflicts, conflicts);
  await page.getByRole('heading', { name: 'All accounts', exact: true }).waitFor();
  assert.equal(await page.locator('[data-selected-account-id]').count(), 0, 'Missing-account navigation selected another identity');

  // Every blocker uses real mounted handles/openers or the external unmounter;
  // all refusals leave the safe-shutdown control retryable and bytes retained.
  for (const directory of [false, true]) {
    await external('busy-handle', { id: 'alice', directory, value: true });
    await refusesQuit();
    await external('busy-handle', { id: 'alice', directory, value: false });
  }
  await external('activity-marker', { name: 'hold-opener', value: true });
  const openedBefore = (await external('activity-evidence', { id: 'alice' })).opened_paths.length;
  await tray('alice', 'Open streamed storage');
  await until('held external opener actually started', async () => (await external('activity-evidence', { id: 'alice' })).opened_paths.length > openedBefore);
  await refusesQuit();
  await external('activity-marker', { name: 'hold-opener', value: false });
  await until('released storage opener completion acknowledged', async () => (await snapshot()).notice === 'Open storage requested for account alice');
  await external('activity-marker', { name: 'fail-unmount', value: true });
  await refusesQuit();
  await external('activity-marker', { name: 'fail-unmount', value: false });
  const evidence = await external('activity-evidence', { id: 'alice' });
  assert(!evidence.unmount_arguments.some(line => /(?:'-z'|'--lazy'|'--force'|'-f')/.test(line)), 'Unsafe force/lazy unmount requested');
  const services = await external('service-evidence');
  assert.equal(services.enabled, false);
  assert(!/StartUnit|StopUnit|RestartUnit/.test(services.calls), 'Startup preference changed engine lifecycle');
  await captureEvidence(page, backend + '-lifecycle-refusal', [1280, 800]);
  await button('Quit Syncjetty').click();
  await external('wait-stopped');
  assert(fs.existsSync(path.join(root, 'state/syncjetty/metadata.sqlite3')), 'Safe Quit removed persistence');
  // Restart the same owned daemon and prove acknowledged local bytes/conflict
  // survive shutdown; no cloud-completion claim or implicit resolution.
  await close();
  await external('start');
  const restarted = await snapshot();
  assert(account(restarted, 'alice').conflicts.length);
  assert(account(restarted, 'alice').uploads.length);
  const bytes = await external('read-mounted', { id: 'alice' });
  assert.deepEqual(Buffer.from(bytes), Buffer.from('durable workspace local save\0\xff', 'latin1'));
  console.log('PASS ' + backend + ': close preserves daemon/mounts/auth/work/tray; safe Quit file/directory/opener/unmount refusal and retry; startup real systemctl/private controlled service manager success/missing/permission/persistence/isolation; public tray account actions; notification selected conflict navigation/no resolution; missing launcher and disconnected target errors.');
};
