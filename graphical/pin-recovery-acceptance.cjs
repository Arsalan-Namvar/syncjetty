'use strict';
// Actual Settings controls, public daemon commands and real offline FUSE reads.
// Only the external Drive adapter's records/access are controlled.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { execFileSync } = require('node:child_process');

module.exports = async ({ external, until, button, launch, root, engine }) => {
  const capability = execFileSync(engine, ['publisher-capability'], { encoding: 'utf8' }).trim();
  assert(['true', 'false'].includes(capability), 'Capability must expose only a native boolean');
  await external('connect', { id: 'alice' });
  await external('pins-seed');
  const remotePath = path.join(root, 'remote-alice.json');
  const writeRemote = records => {
    const partial = remotePath + '.partial';
    fs.writeFileSync(partial, JSON.stringify(records)); fs.renameSync(partial, remotePath);
  };
  const records = JSON.parse(fs.readFileSync(remotePath));
  // Keep the scenario small: a recursive folder, two ordinary descendants and
  // two genuine duplicate siblings. Other pin scenarios have separate coverage.
  for (const id of Object.keys(records)) if (!['root', 'pin-folder', 'pin-child', 'pin-slow'].includes(id)) delete records[id];
  for (const id of ['duplicate-a', 'duplicate-b']) {
    records[id] = structuredClone(records['pin-child']);
    records[id].file.entry.id = id; records[id].file.entry.name = 'collision.bin';
  }
  writeRemote(records);
  await external('activate');
  await external('offline', { value: true });
  await external('pin-retained', { entry: 'pin-folder' });
  // Deny ancestor inspection, not folder scope verification: changed child
  // metadata retains a leaf hold, while the untouched sibling's download retains
  // the provider's failure text. A scope denial would prune the whole pin before
  // that report could reach progress. Recovery changes access only; the feed is idle.
  records['pin-child'].file.entry.version = '2';
  records['pin-child'].file.revision = 'etag-2';
  writeRemote(records);
  const access = path.join(root, 'denied-ancestry-pin-folder');
  fs.writeFileSync(access, 'controlled external access loss');
  await external('offline', { value: false });
  await external('sync');
  await until('ordinary ancestry hold retained', async () => {
    const account = (await external('snapshot')).accounts[0];
    return !account.checking && !!account.discovery_holds['pin-child'];
  });
  await until('failed ancestry download report reaches retained pin progress', async () => {
    const account = (await external('snapshot')).accounts[0];
    return account.downloads.some(download => download.entry_id === 'pin-slow' &&
      /Google sign-in is unavailable/.test(download.state.Failed ?? '')) &&
      account.pins[0].progress.exceptions.some(exception => exception.entry_id === 'pin-slow' &&
        /Google sign-in is unavailable/.test(exception.reason));
  });
  await external('offline', { value: true });
  const before = (await external('snapshot')).accounts[0];
  assert.deepEqual(before.pins.map(pin => pin.entry_id), ['pin-folder']);
  assert.equal(before.discovery_holds['pin-folder'], undefined, 'Ancestor inspection loss must not become a whole-folder scope denial');
  const retainedReport = before.pins[0].progress.exceptions.find(exception => exception.entry_id === 'pin-slow');
  assert.match(retainedReport.reason, /Google sign-in is unavailable/);
  await external('restart-retained');
  await external('mount');
  const restarted = (await external('snapshot')).accounts[0];
  assert.deepEqual(restarted.pins.map(pin => pin.entry_id), ['pin-folder']);
  assert(restarted.discovery_holds['pin-child'], 'Restart discarded unresolved scope hold');
  assert.deepEqual(restarted.pins[0].progress.exceptions.find(exception => exception.entry_id === 'pin-slow'), retainedReport, 'Restart discarded retained provider report');
  assert(typeof restarted.pins[0].state === 'object' && !('Available' in restarted.pins[0].state), 'Unresolved pin was marked available');
  const remoteBefore = JSON.parse(fs.readFileSync(remotePath));
  const networkBefore = await external('network');
  const page = await launch();
  await page.getByRole('button', { name: /Open Overview.*alice@example.test/ }).click();
  await page.locator('[data-publisher-capability]').getByText('Google sign-in configured', { exact: false }).waitFor();
  assert.match(await page.locator('[data-publisher-capability]').innerText(), new RegExp(': ' + (capability === 'true' ? 'Yes' : 'No') + '\\.'));
  await button(page, 'Pending work');
  await page.locator('[data-pending-key="pin:pin-folder"]').click();
  const retainedDetail = page.getByRole('region', { name: 'Selected pending work detail', exact: true });
  await retainedDetail.locator('summary').filter({ hasText: 'Offline exceptions' }).click();
  const historical = retainedDetail.getByRole('region', { name: 'Authentication / keyring exceptions', exact: true });
  await historical.getByText('Retained failure — not a current credential or build diagnosis', { exact: true }).waitFor();
  await historical.getByText(/Google sign-in is unavailable/).waitFor();
  await historical.getByText(/Old missing-build text does not establish/).waitFor();
  fs.unlinkSync(access);
  const idleFeed = path.join(root, 'pin-recovery-idle');
  fs.writeFileSync(idleFeed, 'controlled idle metadata feed after access recovery');
  await button(page, 'Overview');
  await button(page, 'Work offline');
  await until('Settings returns online', async () => !(await external('snapshot')).accounts[0].work_offline);
  await page.getByRole('progressbar', { name: 'Account action in progress' }).waitFor({ state: 'hidden' });
  await button(page, 'Sync now');
  const expected = records['pin-child'].bytes.length + records['pin-slow'].bytes.length;
  await until('retained recursive intent recovers exact bytes', async () => {
    const account = (await external('snapshot')).accounts[0];
    const progress = account.pins[0].progress;
    return !account.discovery_holds['pin-child'] && progress && ['pin-child', 'pin-slow'].every(id =>
      progress.entries.some(entry => entry.entry_id === id && entry.state.Available?.bytes === records[id].bytes.length));
  });
  await button(page, 'Pending work');
  await page.locator('[data-pending-key="pin:pin-folder"]').click();
  const detail = page.getByRole('region', { name: 'Selected pending work detail', exact: true });
  await detail.locator('[data-offline-available-bytes]').getByText('Verified ordinary-file bytes available offline: ' + expected, { exact: true }).waitFor();
  await detail.getByText('Offline exceptions (2 records · 2 distinct items)', { exact: true }).click();
  const names = detail.getByRole('region', { name: 'Naming repair exceptions', exact: true });
  await names.getByText('Naming repair · 2 distinct affected items', { exact: true }).waitFor();
  assert.equal(await names.getByText('Name held: duplicate sibling name; explicit remote rename required', { exact: true }).count(), 2);
  assert.equal(await names.getByText('Current revalidated blocker', { exact: true }).count(), 2);
  assert.equal(await names.getByText('Retained namespace constraint — refresh to revalidate', { exact: true }).count(), 0);
  await names.getByText(/explicit remote rename/).first().waitFor();
  await detail.getByRole('button', { name: 'Retry or reconnect on Overview', exact: true }).waitFor();
  assert.equal(await detail.getByRole('region', { name: 'Discovery / access exceptions', exact: true }).count(), 0);
  assert.equal(await names.getByRole('button', { name: /^Inspect collision.bin/ }).count(), 2);
  await names.getByRole('button', { name: 'Inspect collision.bin (duplicate-a)', exact: true }).click();
  await detail.getByText('Naming recovery selected', { exact: false }).waitFor();
  assert.equal(await detail.getByRole('textbox').count(), 0, 'Inspecting must not mutate remote naming');
  await external('offline', { value: true });
  for (const [id, name] of [['pin-child', 'child.bin'], ['pin-slow', 'slow.bin']]) {
    assert.deepEqual((await external('read-file', { path: 'Pinned folder/' + name })).bytes, records[id].bytes);
  }
  const recovered = (await external('snapshot')).accounts[0];
  assert.deepEqual(recovered.pins[0].progress.exceptions.map(e => e.entry_id).sort(), ['duplicate-a', 'duplicate-b']);
  assert.equal(recovered.pins[0].progress.discovery_complete, true, 'Recovered ordinary scope must not remain an incomplete discovery');
  assert.deepEqual(recovered.discovery_holds, {}, 'Only positive revalidation may clear scope holds');
  assert('Error' in recovered.pins[0].state, 'Duplicate names must keep aggregate incomplete');
  // Retained folder intent also covers descendants first observed after recovery.
  fs.unlinkSync(idleFeed);
  await external('pins-future');
  await external('offline', { value: false });
  await external('sync');
  await until('future descendant downloads under original intent', async () => {
    const pin = (await external('snapshot')).accounts[0].pins[0];
    return pin.progress.entries.some(entry => entry.entry_id === 'pin-future' && entry.state.Available);
  });
  await external('offline', { value: true });
  assert.deepEqual((await external('read-file', { path: 'Pinned folder/future.bin' })).bytes, [...Buffer.from('future descendant durable bytes\0')]);
  const remoteAfter = JSON.parse(fs.readFileSync(remotePath));
  delete remoteAfter['pin-future'];
  assert.deepEqual(remoteAfter, remoteBefore, 'Recovery mutated existing remote records');
  const after = await external('network');
  assert.equal(after.slice(networkBefore.length).filter(line => / list /.test(line)).length, 0, 'Recovery must replay retained cursors, not relist complete inventories');
  assert.equal(after.filter(line => / upload-| mutate | delete | rename /.test(line)).length, 0, 'Recovery mutated remote contents');
  console.log('PASS isolated rendered Settings: restart-retained recursive intent, idle-feed ancestry recovery, exact offline bytes, current grouped duplicate exceptions, explicit naming guidance and future descendants. No installed account or live Google claim. Evidence: ' + root);
};
