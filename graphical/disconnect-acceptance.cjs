'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const crypto = require('node:crypto');

// Only real accessible controls perform review/export/removal. Setup uses public
// IPC and mounted writes; failures are external disk/credential adapters.
module.exports = async function disconnectAcceptance({ external, launch, close, until, root, backend, resize, zoom, captureEvidence }) {
  const saved = Buffer.from('durable workspace local save\0\xff', 'latin1');
  const changed = Buffer.from('new retained edit after review\0\xfe', 'latin1');
  let page = await launch();
  const button = name => page.getByRole('button', { name, exact: true });
  const text = value => page.getByText(value, { exact: false }).first().waitFor();
  const snapshot = () => external('snapshot');
  const account = (state, id) => state.accounts.find(a => a.identity.id === id);
  // Mounted byte assertions update cache-read recency without changing retained work.
  const preservedAccount = ({ cache_access, ...state }) => state;
  async function select(id) {
    await button('All accounts').click();
    await button('Refresh health').click();
    await page.getByRole('button', { name: new RegExp('Open Overview.*' + id + '@example.test') }).click();
    await button('Review disconnect').click();
    await page.getByText('Streamed drive:', { exact: false }).first().waitFor();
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
    assert.equal((await external('credentials', { ids: [id] }))[id], credentials[id], 'Refusal changed credential');
    const state = account(await snapshot(), id);
    assert(state.uploads.length > 0 && state.conflicts.length > 0 && state.namespace_changes.length > 0, 'Refusal discarded retained pending work');
    assert.deepEqual(fs.readFileSync(path.join(root, id + '-drive/renamed-intent.bin')), Buffer.from('namespace retained bytes'), 'Refusal lost retained namespace contents');
    assert.deepEqual(fs.readFileSync(path.join(root, 'remote-alice.json')), remoteAlice, 'Refusal or recovery export changed Drive contents');
    assert.deepEqual(preservedAccount(account(await snapshot(), 'bob')), preservedAccount(bob), 'Refusal changed the unrelated account');
    assert.deepEqual(fs.readFileSync(path.join(root, 'bob-drive/file.bin')), saved, 'Refusal changed unrelated local bytes');
    assert.equal((await external('credentials', { ids: ['bob'] })).bob, credentials.bob, 'Refusal changed unrelated credential');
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
  async function reviewFacts(id) {
    const identity = account(await snapshot(), id).identity;
    const review = page.getByRole('region', { name: 'Review disconnect', exact: true });
    await review.getByText(identity.name, { exact: true }).waitFor();
    await review.getByText(identity.email, { exact: true }).waitFor();
    await review.getByText(/permanently removes.*local credentials and cache/).waitFor();
    await review.getByText(/Drive contents and other accounts stay unchanged/).waitFor();
    const support = review.getByText('Disconnect details', { exact: true });
    assert.equal(await review.getByText('ID: ' + id, { exact: true }).isVisible(), false, 'Technical ID belongs in requested support, not routine review');
    await support.click();
    await review.getByText('ID: ' + id, { exact: true }).waitFor();
    await support.click();
  }
  async function constrainedConfirmation(destination) {
    const geometry = [];
    for (const dark of [false, true]) {
      await external('desktop', { appearance: dark ? 1 : 2, accent: null });
      await page.waitForFunction(mode => document.documentElement.dataset.appearance === mode, dark ? 'dark' : 'light');
      for (const [label, size, factor] of [['desktop', [1280, 800], 1], ['narrow', [360, 640], 1], ['short', [640, 480], 1], ['native200', [1280, 800], 2]]) {
        await zoom(1); await resize(size); await zoom(factor);
        const viewport = size.map(value => value / factor);
        await page.waitForFunction(expected => innerWidth === expected[0] && innerHeight === expected[1], viewport);
        await reviewFacts('alice');
        const review = page.getByRole('region', { name: 'Review disconnect', exact: true });
        await review.getByText(/Recovery export validated at/).waitFor();
        assert((await review.innerText()).includes(destination), 'Full Unicode recovery path missing from review');
        await button('Cancel disconnect').focus();
        const cancelBounds = await button('Cancel disconnect').evaluate(node => {
          const box = node.getBoundingClientRect(); return { top: box.top, bottom: box.bottom, left: box.left, right: box.right, height: innerHeight, width: innerWidth };
        });
        assert(cancelBounds.top >= 0 && cancelBounds.bottom <= cancelBounds.height && cancelBounds.left >= 0 && cancelBounds.right <= cancelBounds.width, 'Non-destructive review Cancel is unreachable');
        await captureEvidence(page, backend + '-disconnect-review-' + (dark ? 'dark-' : 'light-') + label, viewport);
        await button('Review final disconnect confirmation').focus();
        await page.keyboard.press('Enter');
        await page.getByRole('dialog').waitFor();
        const cancel = button('Cancel final confirmation');
        await until('Constrained confirmation starts on Cancel', () => cancel.evaluate(node => document.activeElement === node));
        const dialog = page.getByRole('dialog');
        assert((await dialog.innerText()).includes(destination), 'Confirmation truncated Unicode recovery destination');
        assert((await dialog.innerText()).includes(account(await snapshot(), 'alice').identity.name.trim()), 'Confirmation lost full Unicode account identity');
        await dialog.getByText(/permanently removes.*local credentials and cache/).waitFor();
        await page.keyboard.press('Shift+Tab');
        assert(await dialog.evaluate(node => node.contains(document.activeElement)), 'Modal focus escaped on reverse Tab');
        await page.keyboard.press('Tab');
        assert(await dialog.evaluate(node => node.contains(document.activeElement)), 'Modal focus escaped on Tab');
        await cancel.focus();
        const metrics = await dialog.evaluate(node => {
          const box = node.getBoundingClientRect();
          const buttons = [...node.querySelectorAll('button')].map(button => {
            const rect = button.getBoundingClientRect(), style = getComputedStyle(button);
            return { text: button.textContent.trim(), width: rect.width, height: rect.height, left: rect.left, right: rect.right, top: rect.top, bottom: rect.bottom, outline: style.outlineStyle, outlineWidth: parseFloat(style.outlineWidth) };
          });
          return { width: innerWidth, height: innerHeight, left: box.left, right: box.right, top: box.top, bottom: box.bottom, scrollWidth: node.scrollWidth, clientWidth: node.clientWidth, documentWidth: document.documentElement.scrollWidth, buttons };
        });
        assert(metrics.left >= 0 && metrics.right <= metrics.width + 1 && metrics.top >= 0 && metrics.bottom <= metrics.height + 1, 'Confirmation exceeds actual viewport');
        assert(metrics.scrollWidth <= metrics.clientWidth + 1 && metrics.documentWidth <= metrics.width + 1, 'Review has horizontal overflow');
        for (const control of metrics.buttons) {
          assert(control.width >= 40 && control.height >= 40, 'Confirmation control smaller than 40px');
          assert(control.top >= 0 && control.bottom <= metrics.height && control.left >= 0 && control.right <= metrics.width, 'Confirmation action unreachable');
        }
        const focused = metrics.buttons.find(control => control.text === 'Cancel final confirmation');
        assert(focused.outline !== 'none' && focused.outlineWidth >= 3, 'Cancel lacks visible 3px keyboard focus');
        const content = dialog.locator('mat-dialog-content');
        await content.evaluate(node => { node.scrollTop = 0; });
        await captureEvidence(page, backend + '-disconnect-' + (dark ? 'dark-' : 'light-') + label + '-identity', viewport);
        await content.evaluate(node => { node.scrollTop = node.scrollHeight; });
        await captureEvidence(page, backend + '-disconnect-' + (dark ? 'dark-' : 'light-') + label, viewport);
        geometry.push({ dark, label, factor, ...metrics });
        await page.keyboard.press('Escape');
        await until('Constrained Escape restores initiating action', () => button('Review final disconnect confirmation').evaluate(node => document.activeElement === node));
        await retained('alice', saved);
      }
    }
    fs.writeFileSync(path.join(root, backend + '-disconnect-viewports.json'), JSON.stringify(geometry, null, 2));
    await zoom(1); await resize([1280, 800]);
  }

  for (const id of ['alice', 'bob', 'carol']) await external('connect', { id, namespace: id === 'alice' });
  await external('activate', { id: 'carol' });
  await external('hydrate', { id: 'carol' });
  // Clean account: opening, Back and modal cancellation never imply consent.
  await select('carol');
  await reviewFacts('carol');
  assert.equal(await button('Confirm disconnect this account').count(), 0, 'Removal control exposed before separate confirmation');
  await button('Back to account').focus();
  await page.keyboard.press('Enter');
  await returnedToAccount('carol');
  await button('Account settings').click();
  await button('Review disconnect').click();
  await page.getByRole('heading', { name: 'carol@example.test', exact: true }).waitFor();
  await button('Cancel disconnect').focus();
  await page.keyboard.press('Enter');
  await returnedToAccount('carol');
  await page.getByRole('heading', { name: 'Account settings', exact: true }).waitFor();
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
  assert.equal(fs.existsSync(path.join(root, 'carol-drive/file.bin')), false, 'Clean disconnect left mounted cached contents exposed');
  assert(account(await snapshot(), 'alice') && account(await snapshot(), 'bob'), 'Clean disconnect removed another account');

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
    assert(await button('Review final disconnect confirmation').isDisabled(), 'Disk/export failure still permits removal');
    await retained('alice', saved); await external('disk', { value: null });
  }

  const firstExport = path.join(root, '復元-é-📁-' + 'long-recovery-path-'.repeat(7));
  await refresh(); await exportTo(firstExport); await text('Recovery export validated at');
  manifest(firstExport, saved);
  assert(account(await snapshot(), 'alice'), 'Export itself disconnected account');
  await constrainedConfirmation(firstExport);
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
  assert.deepEqual(preservedAccount(account(after, 'bob')), preservedAccount(bob), 'Disconnect changed unrelated pending account');
  assert.deepEqual(fs.readFileSync(path.join(root, 'bob-drive/file.bin')), saved);
  const remaining = await external('credentials', { ids: ['alice', 'bob'] });
  assert.equal(remaining.alice, null); assert.equal(remaining.bob, credentials.bob);
  assert.deepEqual(fs.readFileSync(path.join(root, 'remote-alice.json')), remoteAlice, 'Recovery export was treated as upload');
  manifest(finalExport, saved);
  assert(recovery.revision);
  await captureEvidence(page, backend + '-disconnect-complete');
  console.log('PASS ' + backend + ': reviewed clean/dirty disconnect; cancellation/close; real recovery bytes and intent manifest; unsafe/existing/symlink/cache/all-account mount/low-space/disk refusal; stale work and mount; busy safe unmount; credentials/pending-account isolation.');
};
