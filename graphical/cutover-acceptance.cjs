'use strict';
// Canonical installed CLI and desktop entry -> actual accessibility controls ->
// public IPC, durable daemon state and real mounted bytes. Feature-depth safety
// remains in the independently runnable setup/cache/conflict/lifecycle scenarios.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');

module.exports = async ({ external, until, root, backend, engine }) => {
  const installed = await external('install-graphical', { engine });
  for (const id of ['alice', 'bob', 'carol']) await external('connect', { id });
  for (const id of ['alice', 'bob']) {
    await external('activate', { id });
    await external('hydrate', { id });
    await external('offline', { id, value: true });
    await external('save', { id });
    await external('conflict', { id });
    await external('paused', { id, value: true });
  }
  const before = await external('snapshot');
  const selected = id => before.accounts.find(account => account.identity.id === id);
  // Inspecting a conflict persists refreshed review metadata and explanatory
  // text. Neither is resolution: every other retained conflict field must stay.
  const retainedConflicts = account => account.conflicts.map(({ reason, review, ...retained }) => retained);
  const removed = await external('removed-command');
  const invalidBackend = await external('invalid-backend');
  const launch = await external('launch-target', { id: 'alice', problem: 'account' });
  await until('installed canonical launch acknowledged', async () => (await external('launch-result', { launch })).code !== null);
  assert.equal((await external('launch-result', { launch })).code, 0);
  await external('cutover-native', { launch, id: 'alice' });
  // Use the installed desktop file through GIO's desktop application launcher,
  // not a hand-parsed replacement command or a synthetic renderer route.
  await external('desktop-launch');
  await external('cutover-native', { launch, id: 'bob', desktop: true });
  const after = await external('snapshot');
  for (const id of ['alice', 'bob']) {
    const account = after.accounts.find(account => account.identity.id === id);
    assert.deepEqual(account.identity, selected(id).identity);
    assert.deepEqual(retainedConflicts(account), retainedConflicts(selected(id)), 'Inspection resolved or changed retained conflict state');
    assert.deepEqual(account.uploads, selected(id).uploads, 'Inspection changed retained work');
    assert.equal(account.mount, 'Mounted', 'Closing controls stopped a mount');
    assert.equal(account.cache_bytes, selected(id).cache_bytes, 'Cancelled cleanup changed budget');
    assert.equal(account.paused, true);
    assert.deepEqual([...fs.readFileSync(path.join(root, `${id}-drive/file.bin`))],
      [...Buffer.from('durable workspace local save\0\xff', 'latin1')]);
  }
  assert.equal(after.accounts.find(account => account.identity.id === 'carol').activated, false, 'Cancelled setup activated an account');
  fs.writeFileSync(path.join(root, `${backend}-cutover.json`), JSON.stringify({ installed, removed, invalidBackend,
    accounts: after.accounts.map(account => account.identity),
    coverage: ['canonical installed settings CLI', 'actual installed desktop entry', 'same-account Files/Pending work/conflict review/cache review/Overview', 'cancelled disconnect and setup', 'no legacy controls', 'close preserves daemon and real conflict bytes'],
    companion: 'Run --lifecycle for actual tray and notification route reuse; feature-specific scenarios retain deep safety coverage.' }, null, 2));
  console.log(`PASS ${backend}: installed canonical settings and desktop entry; same-account cross-feature navigation, reviewed conflict/cache, cancelled disconnect/setup, removed command and invalid backend fail explicitly; close preserves mounted durable work. Tray/notification depth: --lifecycle.`);
};
