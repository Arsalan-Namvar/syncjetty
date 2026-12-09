'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const crypto = require('node:crypto');

// Only real accessible controls perform review/export/removal. Setup uses public
// IPC and mounted writes; failures are external disk/credential adapters.
module.exports = async function disconnectAcceptance({ external, launch, close, until, root, backend }) {
  const saved = Buffer.from('durable workspace local save\0\xff', 'latin1');
  const changed = Buffer.from('new retained edit after review\0\xfe', 'latin1');
  let page = await launch();
  const button = name => page.getByRole('button', { name, exact: true });
  const text = value => page.getByText(value, { exact: false }).first().waitFor();
  const snapshot = () => external('snapshot');
  const account = (state, id) => state.accounts.find(a => a.identity.id === id);
  async function select(id) {
    await button('All accounts').click();
    await button('Refresh health').click();
    await page.getByRole('button', { name: new RegExp('Open Overview.*' + id + '@example.test') }).click();
    await button('Review disconnect').click();
    await text('ID: ' + id);
    await button('Refresh disconnect review').waitFor({ state: 'visible' });
    await page.getByRole('heading', { name: id + '@example.test', exact: true }).waitFor();
  }
  async function refresh() {
    await button('Refresh disconnect review').click();
    await page.getByRole('progressbar', { name: 'Reviewing disconnect operation' }).waitFor({ state: 'hidden' });
  }
  async function final() {
    await button('Review final disconnect confirmation').click();
    await page.getByRole('dialog').waitFor();
    await until('Final confirmation must focus Cancel', () => button('Cancel final confirmation').evaluate(node => document.activeElement === node));
  }
  async function confirm() {
    await button('Confirm disconnect this account').click();
    await page.getByRole('dialog').waitFor({ state: 'hidden' });
    await page.getByRole('progressbar', { name: 'Reviewing disconnect operation' }).waitFor({ state: 'hidden' });
  }
  async function returnedToAccount(id) {
    await page.waitForFunction(expectedId => {
      const selected = document.querySelector('[data-selected-account-id]');
      const active = document.activeElement;
      return selected?.getAttribute('data-selected-account-id') === expectedId
        && active instanceof HTMLButtonElement && active.textContent.trim() === 'Review disconnect';
    }, id);
    assert.equal(await page.locator('[data-selected-account-id]').getAttribute('data-selected-account-id'), id);
    assert(await button('Review disconnect').evaluate(node => document.activeElement === node), 'Cancellation must restore the actual Review disconnect control');
    assert(account(await snapshot(), id), 'Cancellation removed the selected account');
  }
  async function retained(id, expected) {
    assert(account(await snapshot(), id), 'Refusal removed selected account');
    assert.deepEqual(fs.readFileSync(path.join(root, id + '-drive/file.bin')), expected);
    assert((await external('credentials', { ids: [id] }))[id], 'Refusal removed credential');
  }
  async function exportTo(destination) {
    await page.getByLabel('New absolute recovery export destination', { exact: true }).fill(destination);
    await button('Export retained work').click();
    await page.getByRole('progressbar', { name: 'Reviewing disconnect operation' }).waitFor({ state: 'hidden' });
  }
  function manifest(destination, expected) {
    const result = JSON.parse(fs.readFileSync(path.join(destination, 'manifest.json')));
    assert.equal(result.identity.id, 'alice'); assert.equal(result.identity.email, 'alice@example.test');
    assert(result.uploads.some(u => u.entry_id === 'file'), 'Manifest lost upload identity/intent');
    assert(result.conflicts.some(c => c.entry_id === 'file'), 'Manifest lost conflict');
    assert(result.namespace_changes.length > 0, 'Manifest lost namespace intent');
    assert(result.namespace_changes.some(change => change.entry_id === 'intent' && change.original.name === 'intent.bin' && change.desired.name === 'renamed-intent.bin'), 'Namespace recovery lost original or desired identity');
    assert(result.contents.some(content => content.entry.id === 'intent' && fs.readFileSync(path.join(destination, content.file)).equals(Buffer.from('namespace retained bytes'))), 'Namespace cached bytes not exported');
    assert(result.contents.some(c => c.entry.id === 'file' && fs.readFileSync(path.join(destination, c.file)).equals(expected)), 'No recoverable real local version');
    for (const content of result.contents) {
      const bytes = fs.readFileSync(path.join(destination, content.file));
      assert.equal(bytes.length, content.bytes);
      assert.equal(crypto.createHash('sha256').update(bytes).digest('hex'), content.sha256);
    }
    return result;
  }

  for (const id of ['alice', 'bob', 'carol']) await external('connect', { id, namespace: id === 'alice' });
  // Clean account: opening, Back and modal cancellation never imply consent.
  await select('carol');
  assert.equal(await button('Confirm disconnect this account').count(), 0, 'Removal control exposed before separate confirmation');
  await button('Back to account').focus();
  await page.keyboard.press('Enter');
  await returnedToAccount('carol');
  await page.keyboard.press('Enter');
  await page.getByRole('heading', { name: 'carol@example.test', exact: true }).waitFor();
  await final(); await page.keyboard.press('Escape');
  await until('confirmation Escape focus restoration', () => button('Review final disconnect confirmation').evaluate(node => document.activeElement === node));
  assert(account(await snapshot(), 'carol'));
  await final(); await button('Cancel final confirmation').click();
  await until('confirmation Cancel focus restoration', () => button('Review final disconnect confirmation').evaluate(node => document.activeElement === node));
  await button('Cancel disconnect').focus();
  await page.keyboard.press('Space');
  await returnedToAccount('carol');
  await page.keyboard.press('Enter');
  await page.getByRole('heading', { name: 'carol@example.test', exact: true }).waitFor();
  await final(); await close();
  assert(account(await snapshot(), 'carol'), 'Closing final confirmation removed account or daemon');
  page = await launch();
  await select('carol'); await final(); await confirm();
  await text('Selected account disconnected safely');
  assert(!account(await snapshot(), 'carol'));
  assert.equal((await external('credentials', { ids: ['carol'] })).carol, null);

  // Real FUSE retained work and a second account with independent pending bytes.
  for (const id of ['alice', 'bob']) {
    await external('activate', { id }); await external('hydrate', { id, namespace: id === 'alice' });
    await external('offline', { id, value: true });
    await external('save', { id });
  }
  await external('conflict', { id: 'alice' });
  await external('offline', { id: 'alice', value: true });
  await external('namespace', { id: 'alice' });
  const bob = account(await snapshot(), 'bob');
  const credentials = await external('credentials', { ids: ['alice', 'bob'] });
  const remoteAlice = fs.readFileSync(path.join(root, 'remote-alice.json'));
  await select('alice');
  await text('Pending uploads: 1'); await text('Conflicts: 1'); await text('Namespace work:');
  assert(await button('Review final disconnect confirmation').isDisabled(), 'Unresolved work was offered removal');
  assert.equal(await button('Confirm disconnect this account').count(), 0);
  await retained('alice', saved);
  // Native accessibility exposes the actual flow and its account identity.
  const native = await external('a11y', { id: 'alice' });
  assert(native.includes('Export retained work'));
  await button('Cancel disconnect').focus();
  await page.keyboard.press('Enter');
  await returnedToAccount('alice');
  await retained('alice', saved);
  await page.keyboard.press('Enter');
  await page.getByRole('heading', { name: 'alice@example.test', exact: true }).waitFor();
  await close();
  await retained('alice', saved);
  page = await launch();
  await select('alice');
  fs.writeFileSync(path.join(root, backend + '-disconnect-atspi.json'), JSON.stringify(native, null, 2));

  const existing = path.join(root, 'existing-export'); fs.mkdirSync(existing);
  const link = path.join(root, 'linked-parent'); fs.symlinkSync(existing, link);
  const leaf = path.join(root, 'linked-export'); fs.symlinkSync(existing, leaf);
  const badParent = path.join(root, 'not-directory'); fs.writeFileSync(badParent, 'not a directory');
  const state = await snapshot();
  const aliceMount = account(state, 'alice').mount_path;
  const bobMount = account(state, 'bob').mount_path;
  await external('connect', { id: 'dave' });
  await external('activate', { id: 'dave' }); await external('unmount', { id: 'dave' });
  const daveMount = account(await snapshot(), 'dave').mount_path;
  const invalid = [
    'relative-export', '/', path.join(root, '..', path.basename(root), 'traversal-export'),
    existing, leaf, path.join(link, 'export'), path.join(badParent, 'export'),
    path.join(root, 'missing-parent/export'), path.join(aliceMount, 'export'), path.join(bobMount, 'export'),
    path.join(daveMount, 'export'), path.join(root, 'state/syncjetty/metadata.cache/export'),
  ];
  // Keep the lexical '..': path.join would normalize away this unsafe input.
  invalid[2] = root + '/../' + path.basename(root) + '/traversal-export';
  for (const destination of invalid) {
    await refresh(); await exportTo(destination);
    await page.getByRole('alert').filter({ hasText: 'No removal completed' }).waitFor();
    assert(await button('Review final disconnect confirmation').isDisabled());
    await retained('alice', saved);
    assert(!fs.existsSync(path.join(destination, 'manifest.json')), 'Unsafe export published a manifest');
  }
  for (const failure of ['low-space', 'disk-space-unavailable']) {
    await external('disk', { value: failure }); await refresh();
    await exportTo(path.join(root, failure + '-export'));
    await page.getByRole('alert').filter({ hasText: 'No removal completed' }).waitFor();
    await retained('alice', saved); await external('disk', { value: null });
  }

  const firstExport = path.join(root, 'recovery-first');
  await refresh(); await exportTo(firstExport); await text('Recovery export validated at');
  manifest(firstExport, saved);
  assert(account(await snapshot(), 'alice'), 'Export itself disconnected account');
  await final(); await button('Cancel final confirmation').click();
  await retained('alice', saved);
  // Tampering with a completed export must never authorize removal.
  const originalManifest = fs.readFileSync(path.join(firstExport, 'manifest.json'));
  fs.appendFileSync(path.join(firstExport, 'manifest.json'), '\n');
  await final(); await confirm(); await text('Export manifest changed');
  await retained('alice', saved);
  fs.writeFileSync(path.join(firstExport, 'manifest.json'), originalManifest);
  const originalRecovery = JSON.parse(originalManifest);
  const retainedFile = originalRecovery.contents.find(content => content.entry.id === 'file');
  fs.appendFileSync(path.join(firstExport, retainedFile.file), 'changed recovery bytes');
  await refresh(); await final(); await confirm(); await text('Exported recovery bytes missing or changed');
  await retained('alice', saved);

  const secondExport = path.join(root, 'recovery-second');
  await refresh(); await exportTo(secondExport); await text('Recovery export validated at');
  await final();
  await external('new-work', { id: 'alice' });
  await confirm(); await text('Review expired');
  await until('expired review refresh focus', () => button('Refresh disconnect review').evaluate(node => document.activeElement === node));
  await retained('alice', saved);
  assert(await button('Review final disconnect confirmation').isDisabled());

  // A different mount lifecycle state also expires the separately approved review.
  await refresh();
  const thirdExport = path.join(root, 'recovery-third');
  await exportTo(thirdExport); await text('Recovery export validated at');
  await final(); await external('unmount', { id: 'alice' }); await confirm();
  await text('Review expired');
  await until('changed mount refresh focus', () => button('Refresh disconnect review').evaluate(node => document.activeElement === node));
  assert(account(await snapshot(), 'alice'));
  await external('mount', { id: 'alice' });
  await refresh();
  const finalExport = path.join(root, 'recovery-final');
  await exportTo(finalExport); await text('Recovery export validated at');
  const recovery = manifest(finalExport, saved);
  assert(recovery.contents.some(content => content.entry.name === 'new-retained.bin' && fs.readFileSync(path.join(finalExport, content.file)).equals(changed)), 'New work was not recoverable in the renewed export');
  await external('busy', { id: 'alice', value: true });
  await final(); await confirm(); await text('busy');
  await retained('alice', saved);
  assert.equal(account(await snapshot(), 'alice').mount, 'Mounted');
  await external('busy', { id: 'alice', value: false });
  await external('credential-failure', { value: true });
  await refresh(); await final(); await confirm(); await text('controlled locked keyring');
  const interrupted = account(await snapshot(), 'alice');
  assert(interrupted && interrupted.mount === 'Unmounted' && interrupted.uploads.length > 0, 'Failed keyring removal lost account or pending intent');
  assert.equal((await external('credentials', { ids: ['alice'] })).alice, credentials.alice);
  manifest(finalExport, saved);
  await external('credential-failure', { value: false });
  await refresh(); await text('removal was interrupted'); await final(); await confirm(); await text('Selected account disconnected safely');
  const after = await snapshot();
  assert(!account(after, 'alice'));
  assert.deepEqual(account(after, 'bob'), bob, 'Disconnect changed unrelated pending account');
  assert.deepEqual(fs.readFileSync(path.join(root, 'bob-drive/file.bin')), saved);
  const remaining = await external('credentials', { ids: ['alice', 'bob'] });
  assert.equal(remaining.alice, null); assert.equal(remaining.bob, credentials.bob);
  assert.deepEqual(fs.readFileSync(path.join(root, 'remote-alice.json')), remoteAlice, 'Recovery export was treated as upload');
  manifest(finalExport, saved);
  assert(recovery.revision);
  await page.screenshot({ path: path.join(root, backend + '-disconnect-complete.png'), fullPage: true });
  console.log('PASS ' + backend + ': reviewed clean/dirty disconnect; cancellation/close; real recovery bytes and intent manifest; unsafe/existing/symlink/cache/all-account mount/low-space/disk refusal; stale work and mount; busy safe unmount; credentials/pending-account isolation.');
};
