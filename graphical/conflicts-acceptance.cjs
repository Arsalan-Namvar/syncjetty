'use strict';
// Actual Material controls -> preload/helper -> daemon -> persistence/FUSE.
// Only the external provider/credential adapters and public second client are controlled.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
module.exports = async ({ page, app, external, until, root, backend, resize, zoom, captureEvidence }) => {
  const button = name => page.getByRole('button', { name, exact: true });
  const click = async name => { await button(name).click(); };
  const detail = page.getByRole('region', { name: 'Selected pending work detail', exact: true });
  const row = entry => page.locator(`[data-pending-key="conflict:${entry}"]`);
  const dialog = page.getByRole('dialog', { name: 'Confirm reviewed conflict resolution', exact: true });
  const focused = locator => locator.evaluate(element => element === document.activeElement);
  const account = async id => (await external('snapshot')).accounts.find(account => account.identity.id === id);
  const pending = async entry => (await account('alice')).conflicts.find(conflict => conflict.entry_id === entry);
  const bytes = text => [...Buffer.from(text)];
  async function refresh() {
    await click('Refresh pending work');
    await until('pending refresh settles', async () => await button('Refresh pending work').getAttribute('aria-busy') === 'false');
  }
  async function review(entry) {
    await refresh(); await row(entry).click();
    await until('selection retains account/entry identity', async () => await row(entry).getAttribute('aria-pressed') === 'true');
    await until('selected detail loaded', async () => !(await button('Refresh conflict versions').isDisabled()));
    await click('Refresh conflict versions');
    await detail.getByRole('region', { name: 'Local version metadata', exact: true }).waitFor();
    await until('review settles', async () => !(await button('Refresh conflict versions').isDisabled()));
    assert.equal(await detail.getByRole('radio', { checked: true }).count(), 0, 'Review preselected a resolution');
    assert(await button('Review conflict confirmation').isDisabled(), 'Unchosen review allowed confirmation');
    const token = (await pending(entry)).review;
    for (const summary of await detail.getByText('Version support details', { exact: true }).all()) {
      if (!await summary.evaluate(element => element.parentElement.open)) await summary.click();
    }
    await detail.getByText(token.local_digest, { exact: true }).waitFor();
    await detail.getByText(token.remote.revision, { exact: true }).waitFor();
    return token;
  }
  async function propose(choice) {
    await detail.getByRole('radio', { name: choice, exact: true }).check();
    const consequences = {
      'Keep local': /Replace the reviewed Drive contents/,
      'Keep Drive': /replacing the local file contents/,
      'Keep both': /separate file on Drive and locally[\s\S]*No existing sibling is overwritten/,
    };
    await until('selected choice consequences rendered', async () => consequences[choice].test(await detail.innerText()));
    assert.match(await detail.innerText(), consequences[choice], 'Choice did not explain replacement/preservation before confirmation');
    await click('Review conflict confirmation'); await dialog.waitFor();
    await until('modal initially focuses Cancel', () => focused(dialog.getByRole('button', { name: 'Cancel conflict confirmation', exact: true })));
    assert.match(await dialog.innerText(), consequences[choice], 'Confirmation lost selected consequence');
    for (const summary of await dialog.getByText('Version support details', { exact: true }).all()) await summary.click();
    const contrast = await dialog.getByRole('heading', { name: choice, exact: true }).evaluate(element => {
      const rgb = color => color.match(/[\d.]+/g).map(Number);
      let background = [0, 0, 0], remaining = 1;
      for (let node = element; node && remaining > 0; node = node.parentElement) {
        const channels = rgb(getComputedStyle(node).backgroundColor), alpha = channels[3] ?? 1;
        background = background.map((value, i) => value + channels[i] * alpha * remaining); remaining *= 1 - alpha;
      }
      const luminance = color => color.map(value => { value /= 255; return value <= 0.04045 ? value / 12.92 : ((value + 0.055) / 1.055) ** 2.4; }).reduce((sum, value, i) => sum + value * [0.2126, 0.7152, 0.0722][i], 0);
      const foreground = luminance(rgb(getComputedStyle(element).color).slice(0, 3)), surface = luminance(background);
      return (Math.max(foreground, surface) + 0.05) / (Math.min(foreground, surface) + 0.05);
    });
    assert(contrast >= 4.5, 'Conflict consequence heading unreadable against actual composed surface');
    await dialog.getByRole('button', { name: 'Cancel conflict confirmation', exact: true }).focus();
    await page.keyboard.press('Tab'); await page.keyboard.press('Shift+Tab');
    assert.equal(await dialog.getByRole('button', { name: 'Cancel conflict confirmation', exact: true }).evaluate(element => getComputedStyle(element).outlineWidth), '3px', 'Keyboard confirmation lost visible focus');
  }
  async function cancel(escape = false) {
    if (escape) await page.keyboard.press('Escape'); else await dialog.getByRole('button', { name: 'Cancel conflict confirmation', exact: true }).click();
    await until('cancel restores initiator focus', () => focused(button('Review conflict confirmation')));
    assert.equal(await dialog.count(), 0);
  }
  async function confirm(choice, entry, expected) {
    const previous = await page.locator('[data-pending-row]').evaluateAll(rows => ({
      keys: rows.map(row => row.getAttribute('data-pending-key')),
      selected: rows.find(row => row.getAttribute('aria-pressed') === 'true')?.getAttribute('data-pending-key'),
    }));
    await propose(choice);
    await dialog.getByRole('button', { name: 'Confirm ' + choice, exact: true }).click();
    await until('engine resolves ' + entry, async () => !(await pending(entry)));
    await until('resolution leaves confirmation', async () => await dialog.count() === 0 && !(await button('Refresh pending work').isDisabled()));
    assert.deepEqual((await external('remote'))[entry].bytes, bytes(expected));
    assert.deepEqual(await external('versions-bytes', { name: entry + '.bin' }), bytes(expected));
    await until('successful completion focuses next surviving row', () => page.locator('sj-pending-work').evaluate((host, previous) => {
      const rows = [...host.querySelectorAll('[data-pending-row]')];
      const index = Math.max(0, previous.keys.indexOf(previous.selected));
      const survives = rows.some(row => row.getAttribute('data-pending-key') === previous.selected);
      return document.activeElement === (rows[Math.min(index + (survives ? 1 : 0), rows.length - 1)] ?? host.querySelector('#pending-empty-heading'));
    }, previous));
  }
  await external('connect', { id: 'alice' }); await external('connect', { id: 'bob' });
  const { collision_name: collisionName } = await external('versions-seed');
  await external('activate'); // Requires a real mounted FUSE account; no diagnostic opt-out.
  const entries = ['local', 'drive', 'both', 'remote-local', 'remote-drive', 'remote-both', 'blocked-local', 'local-only', 'replaced', 'transition-deleted', 'transition-outside'];
  await external('versions-conflict', { entries });
  const bob = await account('bob'), bobProvider = await external('remote', { id: 'bob' });
  await click('Refresh health');
  await page.getByRole('button', { name: /Open Overview.*alice@example.test/ }).click();
  await click('Pending work'); await row('local').waitFor();
  assert(await page.locator('[data-pending-row]').count() <= 40, 'Pending rendering exceeded its bound');

  const reviewed = await review('local');
  const localComparison = await detail.getByRole('region', { name: 'Local version metadata', exact: true }).innerText();
  const driveComparison = await detail.getByRole('region', { name: 'Drive version metadata', exact: true }).innerText();
  const reason = await detail.locator('[data-pending-explanation]').innerText();
  const before = await external('remote');
  assert(await pending('local'), 'Inspection resolved conflict');
  assert.deepEqual(before.local.bytes, bytes('DRIVE local'));
  assert.deepEqual(await external('versions-bytes', { name: 'local.bin' }), bytes('LOCAL local'));
  await propose('Keep local');
  assert.equal(await dialog.getByRole('region', { name: 'Local version metadata', exact: true }).innerText(), localComparison, 'Confirmation lost local reviewed metadata');
  assert.equal(await dialog.getByRole('region', { name: 'Drive version metadata', exact: true }).innerText(), driveComparison, 'Confirmation lost Drive reviewed metadata');
  await dialog.getByText('Reason reviewed: ' + reason, { exact: true }).waitFor();
  await dialog.getByText(/Path: My Drive \/ local.bin · Item ID: local/).waitFor();
  await dialog.getByText(/alice@example.test · alice/).waitFor();
  await dialog.getByText(/Replace the reviewed Drive contents/).waitFor();
  const cancelButton = dialog.getByRole('button', { name: 'Cancel conflict confirmation', exact: true });
  await page.keyboard.press('Shift+Tab');
  assert(await dialog.evaluate(element => element.contains(document.activeElement)), 'Backward Tab escaped modal');
  await page.keyboard.press('Tab'); await page.keyboard.press('Tab');
  assert(await dialog.evaluate(element => element.contains(document.activeElement)), 'Forward Tab escaped modal');
  await cancel(true);
  assert.deepEqual(await external('remote'), before, 'Escape mutated provider');
  assert.deepEqual((await pending('local')).review, reviewed, 'Cancel renewed or changed engine-reviewed versions');
  await propose('Keep Drive'); await cancel();
  assert.deepEqual(await external('remote'), before, 'Cancel mutated provider');
  await propose('Keep both'); await cancel();
  assert.deepEqual(await external('remote'), before, 'Keep-both cancellation changed provider state');
  await confirm('Keep local', 'local', 'LOCAL local');
  await review('drive'); await confirm('Keep Drive', 'drive', 'DRIVE drive');

  // Keep both uses existing dated collision naming and durable interrupted intent.
  await review('both');
  await external('marker', { name: 'fail-original-upload', value: true });
  await propose('Keep both');
  await dialog.getByRole('button', { name: 'Confirm Keep both', exact: true }).click();
  await page.getByRole('alert').filter({ hasText: /Resolution failed; pending work/ }).waitFor();
  const failed = await pending('both');
  assert.equal(failed.journal.choice, 'KeepBoth', 'Failure discarded durable resolution journal');
  assert.deepEqual(await external('versions-bytes', { name: 'both.bin' }), bytes('LOCAL both'));
  await until('failed resolution focuses actionable error', () => focused(page.locator('#pending-error')));
  assert.match(await page.locator('#pending-error').innerText(), /alice@example\.test[\s\S]*both\.bin[\s\S]*Refresh versions/);
  let records = await external('remote');
  assert.deepEqual(records.both.bytes, bytes('DRIVE both'), 'Failed original upload overwrote provider');
  let copies = Object.values(records).filter(record => Buffer.from(record.bytes).toString() === 'DRIVE both' && record.file.entry.id !== 'both');
  assert.equal(copies.length, 1, 'Interrupted keep-both did not retain precisely one Drive copy');
  const copyName = copies[0].file.entry.name;
  assert.notEqual(copyName, 'both.bin', 'Keep both reused the original local name');
  assert.notEqual(copyName, collisionName, 'Keep both reused an occupied sibling name');
  assert.match(copyName, /^both\.bin \(Drive conflict \d{4}-\d{2}-\d{2} 2\)$/, 'Existing sibling collision was not given the engine numeric suffix');
  assert.deepEqual(records.collision.bytes, bytes('existing sibling must survive'));
  await external('versions-unrelated');
  assert(await pending('both'), 'Unrelated synchronization discarded failure');
  await external('stop'); await external('start');
  if ((await account('alice')).mount !== 'Mounted') await external('mount');
  assert.equal((await pending('both')).journal.choice, 'KeepBoth', 'Restart lost retained intent');
  await external('marker', { name: 'fail-original-upload', value: false });
  await review('both');
  assert.equal(await detail.getByRole('radio').count(), 1, 'Interrupted journal offered a different choice');
  assert.equal(await detail.getByRole('radio', { name: 'Keep both', exact: true }).count(), 1, 'Interrupted journal lost its saved choice');
  await confirm('Keep both', 'both', 'LOCAL both');
  records = await external('remote');
  copies = Object.values(records).filter(record => Buffer.from(record.bytes).toString() === 'DRIVE both');
  assert.equal(copies.length, 1, 'Retry duplicated preserved Drive contents');
  assert.equal(records.both.file.entry.name, 'both.bin', 'Keep both failed to restore original local name');
  assert.deepEqual(await external('versions-bytes', { name: copyName }), bytes('DRIVE both'));
  assert.deepEqual(await external('versions-bytes', { name: collisionName }), bytes('existing sibling must survive'));

  for (const [entry, choice] of [['remote-local', 'Keep local'], ['remote-drive', 'Keep Drive'], ['remote-both', 'Keep both']]) {
    await review(entry); await propose(choice);
    await external('versions-remote-edit', { entry, contents: 'NEW DRIVE ' + entry });
    await dialog.getByRole('button', { name: 'Confirm ' + choice, exact: true }).click();
    await page.getByRole('alert').filter({ hasText: /Resolution failed; pending work/ }).waitFor();
    await detail.getByText(/Review expired:/).waitFor();
    await until('expired review receives focus', () => focused(detail.locator('#content-review-expired')));
    assert.equal(await dialog.count(), 0, 'Stale review retained actionable modal');
    assert.equal(await detail.getByRole('radio', { checked: true }).count(), 0, 'Stale review retained consent');
    assert(await pending(entry), 'Stale review removed pending conflict');
    assert.deepEqual((await external('remote'))[entry].bytes, bytes('NEW DRIVE ' + entry));
    assert.deepEqual(await external('versions-bytes', { name: entry + '.bin' }), bytes('LOCAL ' + entry));
    await review(entry); await confirm('Keep Drive', entry, 'NEW DRIVE ' + entry);
  }

  // The pending-content hold must still reject a write before acknowledgement.
  const blockedReview = await review('blocked-local'); await propose('Keep Drive');
  const blocked = await external('versions-blocked-save', { entry: 'blocked-local' });
  assert.deepEqual(blocked.review, blockedReview);
  assert.deepEqual(blocked.bytes, bytes('LOCAL blocked-local'));
  await cancel();
  assert(await pending('blocked-local'), 'Attempted save/cancel resolved pending conflict');
  assert.deepEqual((await external('remote'))['blocked-local'].bytes, bytes('DRIVE blocked-local'));

  // Resolve through a second public client without changing Drive, then save an
  // unheld local generation offline. Only local state changes after this review.
  const localOnlyReview = await review('local-only'); await propose('Keep local');
  const localOnlyProvider = await external('remote');
  await external('versions-local-only-save', { entry: 'local-only' });
  assert.equal(await pending('local-only'), undefined, 'Second client did not clear the old conflict hold');
  assert.deepEqual(await external('versions-bytes', { name: 'local-only.bin' }), bytes('NEW acknowledged local version'));
  assert.deepEqual(await external('remote'), localOnlyProvider, 'Local-only setup changed Drive state');
  // Polling may already have dismissed the old modal. Otherwise submit its
  // original consent through the actual confirmation control.
  if (await dialog.count()) {
    try { await dialog.getByRole('button', { name: 'Confirm Keep local', exact: true }).click(); }
    catch (error) { if (await dialog.count()) throw error; }
  }
  await detail.getByText(/Review expired:/).waitFor();
  await until('local-only stale review receives focus', () => focused(detail.locator('#content-review-expired')));
  assert.equal(await dialog.count(), 0, 'Local-only stale review retained actionable confirmation');
  assert.equal(await detail.getByRole('radio', { checked: true }).count(), 0, 'Local-only stale review retained consent');
  // Independently exercise rejection of the retained request if background
  // polling closed the modal before its original confirmation could be sent.
  // This invokes only the public preload API; no component state is modified.
  const localOnlyRefusal = await page.evaluate(async review => {
    try { await window.syncjetty.resolveConflict('alice', 'local-only', review, 'KeepLocal'); return null; }
    catch (error) { return String(error); }
  }, localOnlyReview);
  assert.match(localOnlyRefusal || '', /Review expired:/, 'Public transport accepted stale local-only consent');
  assert.deepEqual(await external('versions-bytes', { name: 'local-only.bin' }), bytes('NEW acknowledged local version'), 'Stale approval overwrote acknowledged local bytes');
  assert.deepEqual(await external('remote'), localOnlyProvider, 'Stale local-only approval changed Drive state');
  await external('offline', { value: false });

  // Changed acknowledged local content + a recreated conflict through a second
  // public engine client must never reuse the original graphical consent.
  const old = await review('replaced'); await propose('Keep local');
  await external('versions-replace-conflict', { entry: 'replaced' });
  if (await dialog.count()) await dialog.getByRole('button', { name: 'Confirm Keep local', exact: true }).click();
  await detail.getByText(/Review expired:/).waitFor();
  assert.equal(await dialog.count(), 0);
  assert.equal(await detail.getByRole('radio', { checked: true }).count(), 0);
  assert(await pending('replaced'));
  assert.deepEqual(await external('versions-bytes', { name: 'replaced.bin' }), bytes('NEW acknowledged local version'));
  assert.deepEqual((await external('remote')).replaced.bytes, bytes('NEW concurrent Drive version'));
  const fresh = await review('replaced');
  assert.notEqual(fresh.local_digest, old.local_digest, 'Replacement failed to change authoritative local digest');
  assert.notEqual(fresh.remote.revision, old.remote.revision, 'Replacement failed to change remote validator');
  await confirm('Keep Drive', 'replaced', 'NEW concurrent Drive version');

  await review('blocked-local');
  await external('a11y', { required: ['Local version', 'Drive version', 'Keep local', 'Keep Drive', 'Keep both', 'Review conflict confirmation'] });
  for (const mode of ['light', 'dark']) {
    await external('desktop', { appearance: mode === 'dark' ? 1 : 2, accent: null });
    await until('conflict appearance applied', () => page.evaluate(expected => getComputedStyle(document.documentElement).colorScheme === expected, mode));
    for (const [width, height, factor] of [[1280, 800, 1], [360, 640, 1], [640, 480, 1], [1280, 800, 2]]) {
      await zoom(1); await resize([width, height]); await zoom(factor);
      await until('native conflict size and zoom', () => page.evaluate(([w, h]) => Math.abs(innerWidth - w) <= 1 && Math.abs(innerHeight - h) <= 1, [width / factor, height / factor]));
      assert.equal(await app.evaluate(({ BrowserWindow }) => BrowserWindow.getAllWindows()[0].webContents.getZoomFactor()), factor, 'Zoom was not native Electron zoom');
      assert(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), 'Comparison overflow');
      const localBounds = await detail.getByRole('region', { name: 'Local version metadata', exact: true }).boundingBox();
      const driveBounds = await detail.getByRole('region', { name: 'Drive version metadata', exact: true }).boundingBox();
      assert(localBounds && driveBounds, 'Comparison side disappeared');
      if (width / factor <= 520) assert(driveBounds.y >= localBounds.y + localBounds.height, 'Narrow comparison did not stack with explicit labels');
      else assert(Math.abs(driveBounds.y - localBounds.y) <= 1, 'Wide comparison is not side by side');
      await propose('Keep both');
      assert(await dialog.evaluate(element => element.scrollWidth <= element.clientWidth), 'Confirmation overflow');
      for (const action of [dialog.getByRole('button', { name: 'Confirm Keep both', exact: true }), cancelButton]) {
        await action.focus();
        await until('final action reachable', () => action.evaluate(element => { const r = element.getBoundingClientRect(); return document.activeElement === element && r.top >= 0 && r.bottom <= innerHeight && r.left >= 0 && r.right <= innerWidth; }));
        assert(await action.evaluate(element => element.getBoundingClientRect().height >= 40), 'Confirmation action below minimum target');
      }
      await captureEvidence(page, `conflicts-${backend}-${mode}-${width}x${height}-${factor}x`, [width / factor, height / factor]);
      await cancel(true);
    }
  }
  await zoom(1); await resize([1280, 800]);
  // Discovery can turn the content conflict into deletion/namespace review
  // while its confirmation is open. Expiry feedback must survive that change.
  for (const [entry, change] of [['transition-deleted', { deleted: true }], ['transition-outside', { outside: true }]]) {
    await review(entry); await propose('Keep local');
    const retained = await external('versions-bytes', { name: entry + '.bin' });
    await external('typed-remote', { entry, ...change });
    await until('classification change dismisses old confirmation', async () => await dialog.count() === 0);
    await until('classification expiry remains focused and explained', () => focused(detail.locator('#content-review-expired')));
    await detail.getByText(/Review expired: local or Drive state changed/).waitFor();
    assert.equal(await button('Refresh conflict versions').count(), 0, 'Changed conflict retained ordinary content controls');
    await button('Refresh conflict review').waitFor();
    assert.equal(await detail.getByRole('radio', { checked: true }).count(), 0, 'Classification transition retained consent');
    assert(await pending(entry), 'Classification transition resolved conflict');
    assert.deepEqual(await external('versions-bytes', { name: entry + '.bin' }), retained);
  }
  // A held remote folder deletion cannot inherit the ordinary content menu.
  await external('offline', { value: true });
  await external('delete-local', { entry: 'archive', name: 'Archive' });
  await external('offline', { value: false }); await external('sync'); await external('wait-pending');
  await refresh(); await page.locator('[data-pending-key="namespace:archive"]').click();
  await detail.getByText(/Remote folder deletion is unsupported/).first().waitFor();
  assert.equal(await detail.getByRole('radio').count(), 0, 'Folder deletion inherited content choices');
  assert.equal(await detail.getByRole('button', { name: 'Refresh conflict versions' }).count(), 0);
  assert.equal(await detail.getByRole('button', { name: /Retry|Review conflict confirmation|Confirm/ }).count(), 0, 'Folder hold exposed a bypass');
  assert((await external('remote')).archive, 'Folder hold deleted provider folder');
  assert.deepEqual(await account('bob'), bob, 'Conflict action affected another account');
  assert.deepEqual(await external('remote', { id: 'bob' }), bobProvider, 'Conflict action crossed provider identity');
  fs.writeFileSync(path.join(root, `conflicts-${backend}-coverage.json`), JSON.stringify({
    choices: ['KeepLocal', 'KeepDrive', 'KeepBoth'], remoteStaleChoices: 3,
    localPendingSave: 'EBUSY; unchanged contents/review; not acknowledged',
    changedLocalReview: 'public second-client KeepDrive without provider mutation + offline mounted acknowledged save; retained original graphical consent invalidated and public stale request rejected',
    changedBothReview: 'public second-client resolve + mounted save + concurrent provider edit; combined local/remote invalidation',
    collisionName, preservedCopy: copyName, failure: 'durable keep-both journal retained across restart; unrelated work uploaded',
  }, null, 2));
  console.log(`PASS ${backend}: real mounted three-choice contents, inspection/cancel, complete labelled metadata/modal focus, three remote-stale choices, EBUSY local hold, genuine local-only stale consent rejection after an acknowledged mounted save with unchanged Drive, combined replaced-review rejection, naming collision, failure/restart retention and unrelated eligible upload.`);
};
