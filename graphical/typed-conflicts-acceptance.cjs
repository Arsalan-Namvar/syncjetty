'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
module.exports = async ({ page, app, external, until, backend, root, resize, zoom, captureEvidence }) => {
  const click = name => page.getByRole('button', { name, exact: true }).click();
  const account = async id => (await external('snapshot')).accounts.find(a => a.identity.id === id);
  const remote = () => external('remote');
  const refresh = async () => {
    await click('Refresh pending work');
    await until('pending refresh', async () => await page.getByRole('button', { name: 'Refresh pending work', exact: true }).getAttribute('aria-busy') === 'false');
  };
  const select = async key => {
    await refresh();
    await page.locator(`[data-pending-key="conflict:${key}"]`).click();
    await click('Refresh conflict review');
    await page.getByRole('heading', { name: 'Reviewed local and Drive states' }).waitFor();
    assert.equal(await page.getByRole('radio', { checked: true }).count(), 0, 'Resolution was preselected');
    const savedAccount = await account('alice');
    const deletion = savedAccount.conflicts.find(conflict => conflict.entry_id === key)?.deletion_review;
    const namespace = savedAccount.namespace_changes.find(change => change.entry_id === key);
    const reviewedEntries = deletion
      ? { Local: deletion.local, Drive: deletion.remote.file.entry }
      : { Local: namespace.desired, Drive: namespace.observed.entry };
    for (const side of ['Local', 'Drive']) {
      const metadata = page.locator('.pending-actions').getByRole('region', { name: side + ' reviewed state', exact: true });
      await metadata.waitFor();
      for (const label of ['State', 'Name', 'Type', 'Size in bytes', 'Modified time (saved metadata)']) {
        assert(await metadata.getByText(label, { exact: true }).isVisible(), `${side} lacks labelled ${label}`);
      }
      const expectedTime = reviewedEntries[side].modified_time ?? 'Unavailable';
      assert.equal(await metadata.locator('dt').filter({ hasText: /^Modified time \(saved metadata\)$/ }).locator('xpath=following-sibling::dd[1]').innerText(), expectedTime, `${side} discarded reviewed saved modification time`);
      assert.doesNotMatch(await metadata.innerText(), /Content revision|Metadata version|Parent identities|Shortcut target identity/, 'Routine typed metadata exposes support identities');
    }
    assert(await page.getByRole('button', { name: 'Review conflict confirmation', exact: true }).isDisabled(), 'Unchosen typed review allowed confirmation');
    const support = page.getByText('Conflict support details', { exact: true });
    assert(await support.isVisible(), 'Typed review lost requested technical support');
    await support.click();
    await support.locator('..').getByText(/validator:/).waitFor();
    const disclosed = await support.locator('..').innerText();
    for (const entry of Object.values(reviewedEntries)) {
      assert(disclosed.includes(entry.id), 'Support omitted reviewed item identity');
      if (entry.content_revision) assert(disclosed.includes(entry.content_revision), 'Support omitted content revision');
      for (const parent of entry.parents) assert(disclosed.includes(parent), 'Support omitted parent identity');
      if (entry.shortcut) assert(disclosed.includes(entry.shortcut.targetId), 'Support omitted shortcut target');
    }
    await support.click();
    assert.equal(await page.getByRole('radio', { name: 'Keep both', exact: true }).count(), 0);
  };
  const choose = async label => {
    await page.getByRole('radio', { name: label, exact: true }).check();
    await until('Chosen conflict consequence includes scope and target safety', async () => {
      const consequence = await page.locator('.pending-actions > p').last().innerText();
      assert.doesNotMatch(consequence, /Local digest:|content revision|validator|target-a|target-b/, 'Routine consequence exposes technical support facts');
      return consequence.includes('Only this account') && consequence.includes('Shortcut targets');
    });
    await click('Review conflict confirmation');
    const modal = page.getByRole('dialog', { name: 'Confirm conflict resolution' });
    await modal.waitFor();
    assert(await modal.getByRole('button', { name: 'Cancel', exact: true }).evaluate(el => el === document.activeElement));
    assert.match(await modal.innerText(), /alice@example.test/);
    assert.match(await modal.innerText(), /Path:/);
    for (const side of ['Local', 'Drive']) {
      const inline = page.locator('.pending-actions > sj-typed-conflict-metadata').getByRole('region', { name: side + ' reviewed state', exact: true });
      const confirmed = modal.getByRole('region', { name: side + ' reviewed state', exact: true });
      await confirmed.waitFor();
      assert.equal(await confirmed.innerText(), await inline.innerText(), 'Confirmation changed the reviewed metadata');
    }
    const consequences = {
      'Keep local placement': /Apply the reviewed local name and parent placement[\s\S]*contents remain unchanged/,
      'Keep Drive placement': /Discard the reviewed local rename\/move intent[\s\S]*contents remain unchanged/,
      'Preserve the edited file on both sides': /Preserve edited (Drive|local) survivor[\s\S]*both sides/,
      'Permanently delete on both sides': /Permanently remove[\s\S]*surviving contents[\s\S]*No Trash or recovery copy/,
    };
    assert.match(await modal.innerText(), consequences[label], 'Selected consequence missing from separate confirmation');
    await page.keyboard.press('Shift+Tab');
    assert(await modal.evaluate(el => el.contains(document.activeElement)), 'Backward Tab escaped typed modal');
    await page.keyboard.press('Tab'); await page.keyboard.press('Tab');
    const contrast = await modal.getByRole('heading', { name: label, exact: true }).evaluate(element => {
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
    assert(contrast >= 4.5, 'Typed consequence heading unreadable against composed surface');
    assert(await modal.evaluate(el => el.contains(document.activeElement)), 'Forward Tab escaped typed modal');
    const cancelAction = modal.getByRole('button', { name: 'Cancel', exact: true });
    await cancelAction.focus(); await page.keyboard.press('Tab'); await page.keyboard.press('Shift+Tab');
    assert.equal(await cancelAction.evaluate(el => getComputedStyle(el).outlineWidth), '3px', 'Typed keyboard confirmation lost visible focus');
    return modal;
  };
  const confirm = async (failed = false) => {
    const previous = await page.locator('[data-pending-row]').evaluateAll(rows => ({
      keys: rows.map(row => row.getAttribute('data-pending-key')),
      selected: rows.find(row => row.getAttribute('aria-pressed') === 'true')?.getAttribute('data-pending-key'),
    }));
    await click('Confirm reviewed conflict choice');
    await until('confirmation dismissed', async () => await page.getByRole('dialog', { name: 'Confirm conflict resolution' }).count() === 0 || !await page.getByRole('dialog', { name: 'Confirm conflict resolution' }).isVisible());
    if (failed) {
      await until('rejected conflict focuses review-expired message', async () => await page.locator('#pending-error').evaluate(el => el === document.activeElement));
      assert.match(await page.locator('#pending-error').innerText(), /Review expired or resolution failed/);
    } else {
      await until('accepted conflict focuses next surviving row or empty heading', async () => await page.locator('sj-pending-work').evaluate((host, previous) => {
        const rows = Array.from(host.querySelectorAll('[data-pending-row]'));
        const index = Math.max(0, previous.keys.indexOf(previous.selected));
        const survives = rows.some(row => row.getAttribute('data-pending-key') === previous.selected);
        const next = rows[Math.min(index + (survives ? 1 : 0), rows.length - 1)] ?? host.querySelector('#pending-empty-heading');
        return !!next && next === document.activeElement;
      }, previous));
    }
  };
  const native = async (label, options) => {
    const observed = await external('a11y', { details: true, ...options });
    fs.writeFileSync(path.join(root, `typed-${backend}-${label}-atspi.json`), JSON.stringify(observed, null, 2));
    return observed;
  };
  const layout = async longName => {
    for (const mode of ['light', 'dark']) {
      await external('desktop', { appearance: mode === 'dark' ? 1 : 2, accent: null });
      await until('typed appearance applied', () => page.evaluate(expected => getComputedStyle(document.documentElement).colorScheme === expected, mode));
      for (const [width, height, factor] of [[1280, 800, 1], [360, 640, 1], [640, 480, 1], [1280, 800, 2]]) {
        await zoom(1); await resize([width, height]); await zoom(factor);
        await until('native typed dimensions and zoom', () => page.evaluate(([w, h]) => Math.abs(innerWidth - w) <= 1 && Math.abs(innerHeight - h) <= 1, [width / factor, height / factor]));
        assert.equal(await app.evaluate(({ BrowserWindow }) => BrowserWindow.getAllWindows()[0].webContents.getZoomFactor()), factor);
        const capture = `typed-${backend}-${mode}-${width}x${height}-${factor}x`;
        const jump = page.getByRole('button', { name: 'Read selected details', exact: true });
        if (await jump.isVisible()) await jump.click();
        const inline = page.locator('.pending-actions');
        assert((await inline.innerText()).includes(longName), 'Long Unicode reviewed identity truncated');
        assert(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), 'Inline typed review overflows native window');
        const localBounds = await inline.getByRole('region', { name: 'Local reviewed state', exact: true }).boundingBox();
        const driveBounds = await inline.getByRole('region', { name: 'Drive reviewed state', exact: true }).boundingBox();
        assert(localBounds && driveBounds, 'Typed comparison side missing');
        if (width / factor <= 520) assert(driveBounds.y >= localBounds.y + localBounds.height, 'Typed sides did not stack');
        else assert(Math.abs(driveBounds.y - localBounds.y) <= 1, 'Typed sides not side by side');
        const radio = page.getByRole('radio', { name: 'Keep local placement', exact: true });
        await radio.scrollIntoViewIfNeeded(); await radio.focus(); await page.keyboard.press('Space');
        await native(`namespace-${mode}-${width}-${factor}-checked`, { radios: { 'Keep local placement': true, 'Keep Drive placement': false } });
        await captureEvidence(page, capture + '-inline', [width / factor, height / factor]);
        const modal = await choose('Keep local placement');
        assert((await modal.innerText()).includes(longName));
        await native(`namespace-${mode}-${width}-${factor}-modal`, { required: ['Confirm conflict resolution', 'Cancel', 'Confirm reviewed conflict choice'], contains: ['alice@example.test', 'Path:', longName, 'Apply the reviewed local name and parent placement'] });
        assert(await modal.evaluate(el => { const r = el.getBoundingClientRect(); return r.left >= 0 && r.right <= innerWidth && el.scrollWidth <= el.clientWidth + 1; }), 'Typed modal overflows native window');
        for (const action of [modal.getByRole('button', { name: 'Confirm reviewed conflict choice', exact: true }), modal.getByRole('button', { name: 'Cancel', exact: true })]) {
          await action.focus();
          await until('typed final action reachable', () => action.evaluate(el => { const r = el.getBoundingClientRect(); return document.activeElement === el && r.top >= 0 && r.bottom <= innerHeight && r.left >= 0 && r.right <= innerWidth; }));
          assert(await action.evaluate(el => el.getBoundingClientRect().height >= 40), 'Typed action below minimum target');
        }
        await captureEvidence(page, capture + '-modal', [width / factor, height / factor]);
        await page.keyboard.press('Escape');
        await until('Escape restores typed initiator', () => page.getByRole('button', { name: 'Review conflict confirmation', exact: true }).evaluate(el => el === document.activeElement));
      }
    }
    await zoom(1); await resize([1280, 800]);
  };
  await external('connect', { id: 'alice' }); await external('connect', { id: 'bob' });
  await external('typed-seed'); await external('activate');
  const bob = await account('bob');
  await click('Refresh health');
  await page.getByRole('button', { name: /Open Overview.*alice@example.test/ }).click(); await click('Pending work');
  for (const key of ['preserve', 'erase']) {
    await external('typed-local', { entry: key, operation: 'delete' });
    await external('typed-remote', { entry: key });
    await select(key);
    assert.equal(await page.getByRole('radio').count(), 2);
    const before = await remote();
    if (key === 'preserve') {
      await native('deletion-unchecked', { required: ['Preserve the edited file on both sides', 'Permanently delete on both sides'], radios: { 'Preserve the edited file on both sides': false, 'Permanently delete on both sides': false } });
      await page.getByRole('radio', { name: 'Preserve the edited file on both sides', exact: true }).check();
      await native('deletion-checked', { radios: { 'Preserve the edited file on both sides': true, 'Permanently delete on both sides': false } });
    }
    await choose('Preserve the edited file on both sides'); await click('Cancel');
    assert(await page.getByRole('button', { name: 'Review conflict confirmation', exact: true }).evaluate(el => el === document.activeElement), 'Cancel did not restore its initiating control');
    assert.deepEqual(await remote(), before, 'Cancel mutated provider');
    await choose('Permanently delete on both sides'); await click('Cancel');
    assert.deepEqual(await remote(), before, 'Permanent-delete cancellation changed provider');
    assert((await account('alice')).conflicts.some(c => c.entry_id === key), 'Permanent-delete cancellation removed pending work');
    assert((await account('alice')).conflicts.some(c => c.entry_id === key));
    if (key === 'preserve') {
      await choose('Preserve the edited file on both sides');
      await native('deletion-modal', { required: ['Confirm conflict resolution', 'Cancel', 'Confirm reviewed conflict choice'], contains: ['alice@example.test', 'Path:', 'Preserve edited Drive survivor', 'preserve'] });
      await external('typed-remote', { entry: key, sync: false });
      await confirm(true);
      await page.getByText(/Review expired or resolution failed/).waitFor();
      assert.equal(await page.getByRole('radio', { checked: true }).count(), 0);
      await select(key);
      await choose('Preserve the edited file on both sides');
      const changed = await remote();
      await external('typed-remote', { entry: key, sync: false });
      await external('typed-public-review', { entry: key });
      await page.getByText(/Review expired: pending identity or reviewed local\/Drive states changed/).waitFor();
      await until('Drive expiry focuses actionable message', () => page.locator('#pending-error').evaluate(el => el === document.activeElement));
      assert.equal(await page.getByRole('radio', { checked: true }).count(), 0, 'Changed saved review retained consent');
      assert.equal(await page.getByRole('button', { name: 'Confirm reviewed conflict choice', exact: true }).count(), 0, 'Expired review retained an actionable confirmation');
      assert.deepEqual((await remote())[key].bytes, changed[key].bytes, 'Public re-review resolved the conflict');
      assert((await account('alice')).conflicts.some(c => c.entry_id === key && !c.deletion_journal), 'Public re-review applied a resolution');
      await select(key);
      await choose('Preserve the edited file on both sides'); await confirm();
      await until('edited survivor restored', async () => !(await account('alice')).conflicts.some(c => c.entry_id === key));
      assert.deepEqual(await external('typed-bytes', { name: key + '.bin' }), (await remote())[key].bytes);
    } else {
      await external('marker', { name: 'deny-delete', value: true });
      await choose('Permanently delete on both sides'); await confirm(true);
      await page.getByText(/Acknowledged work remains retained/).waitFor();
      assert((await account('alice')).conflicts.some(c => c.entry_id === key));
      assert.deepEqual((await remote())[key].bytes, before[key].bytes);
      await external('marker', { name: 'deny-delete', value: false });
      await select(key); await choose('Permanently delete on both sides'); await confirm();
      await until('permanent deletion acknowledged', async () => !(await account('alice')).conflicts.some(c => c.entry_id === key));
      assert(!(await remote())[key], 'Permanent deletion substituted Trash or retained the provider identity');
      await external('typed-bytes', { name: key + '.bin', missing: true });
    }
  }
  for (const key of ['remote-delete', 'move-outside']) {
    const contents = 'Local survivor ' + key + ' 流-é';
    await external('typed-bytes', { name: key + '.bin' });
    await external('typed-local', { entry: key, operation: 'edit', contents });
    await external('typed-remote', { entry: key, deleted: key === 'remote-delete', outside: key === 'move-outside' });
    await select(key);
    assert.equal(await page.locator('.pending-actions').getByRole('region', { name: 'Drive reviewed state', exact: true }).locator('dt').filter({ hasText: /^State$/ }).locator('xpath=following-sibling::dd[1]').innerText(), key === 'remote-delete' ? 'Deleted / trashed on Drive' : 'Present on Drive');
    const modal = await choose('Preserve the edited file on both sides');
    assert.match(await modal.innerText(), key === 'remote-delete' ? /replacement with a fresh Drive identity/ : /moved-out Drive item back/);
    await confirm();
    await until('local survivor preserved', async () => !(await account('alice')).conflicts.some(c => c.entry_id === key));
    const records = await remote();
    const survivors = Object.values(records).filter(record => !record.trashed && record.file.entry.name === key + '.bin');
    assert.equal(survivors.length, 1, 'Preservation duplicated or lost the destination');
    assert.deepEqual(survivors[0].bytes, [...Buffer.from(contents)]);
    assert.deepEqual(await external('typed-bytes', { name: key + '.bin' }), [...Buffer.from(contents)]);
    assert.deepEqual(survivors[0].file.entry.parents, ['root']);
    if (key === 'remote-delete') {
      assert.notEqual(survivors[0].file.entry.id, key, 'Deleted Drive identity was reused');
      assert(records[key].trashed, 'Original deleted identity was resurrected');
    } else assert.equal(survivors[0].file.entry.id, key, 'Moved-out Drive identity was replaced');
  }
  for (const key of ['shortcut-delete', 'shortcut-restore']) {
    const before = await remote();
    await external('typed-local', { entry: key, operation: 'delete' });
    await external('typed-remote', { entry: key });
    await select(key);
    const modal = await choose(key === 'shortcut-delete' ? 'Permanently delete on both sides' : 'Preserve the edited file on both sides');
    assert.doesNotMatch(await modal.innerText(), /target-a|target-b/);
    await modal.getByText('Confirmation support details', { exact: true }).click();
    assert.match(await modal.innerText(), /target-a/); assert.match(await modal.innerText(), /target-b/);
    await confirm();
    await until('shortcut deletion-side choice accepted', async () => !(await account('alice')).conflicts.some(c => c.entry_id === key));
    const after = await remote();
    assert.deepEqual(after['target-a'], before['target-a']); assert.deepEqual(after['target-b'], before['target-b']);
    if (key === 'shortcut-delete') {
      assert(!after[key], 'Shortcut identity survived permanent deletion');
      await external('typed-bytes', { name: key + '.bin', missing: true });
    } else {
      assert.equal(after[key].file.entry.id, key);
      assert.equal(after[key].file.entry.name, key + '.bin');
      assert.equal(after[key].file.entry.shortcut.targetId, 'target-b', 'Edited shortcut target details were discarded');
      assert.deepEqual(after[key].file.entry.parents, ['root']);
    }
  }
  for (const key of ['namespace', 'shortcut']) {
    const before = await remote();
    await external('typed-local', { entry: key, operation: 'rename' });
    const longName = 'Drive 流-é namespace ' + '長い名前-é'.repeat(12) + '.bin';
    await external('typed-remote', { entry: key, namespace: true, ...(key === 'namespace' ? { name: longName } : {}) });
    await select(key);
    assert.equal(await page.getByRole('radio').count(), 2);
    await external('typed-local-guard', { entry: key });
    await external('typed-stale-local-review', { entry: key });
    if (key === 'namespace') {
      await native('namespace-unchecked', { required: ['Keep local placement', 'Keep Drive placement'], radios: { 'Keep local placement': false, 'Keep Drive placement': false } });
      await layout(longName);
    }
    const unchangedReview = await remote();
    for (const label of ['Keep local placement', 'Keep Drive placement']) {
      await choose(label); await click('Cancel');
      assert.deepEqual(await remote(), unchangedReview, 'Placement cancellation changed provider state');
    }
    const modal = await choose(key === 'namespace' ? 'Keep local placement' : 'Keep Drive placement');
    await modal.getByText(/Shortcut targets and target contents are never modified/).waitFor();
    if (key === 'shortcut') {
      assert.doesNotMatch(await modal.innerText(), /target-a|target-b/);
      await modal.getByText('Confirmation support details', { exact: true }).click();
      assert.match(await modal.innerText(), /target-a/); assert.match(await modal.innerText(), /target-b/);
    }
    await confirm();
    await until('namespace choice accepted', async () => !(await account('alice')).conflicts.some(c => c.entry_id === key));
    await external('sync');
    const after = await remote();
    assert.deepEqual(after['target-a'], before['target-a']); assert.deepEqual(after['target-b'], before['target-b']);
    assert.deepEqual(after[key].bytes, before[key].bytes);
  }
  // The pending-conflict EBUSY guard above remains intact. A second explicit
  // public choice releases it before this independently acknowledged FUSE edit.
  await external('typed-bytes', { name: 'stale-local.bin' });
  await external('typed-local', { entry: 'stale-local', operation: 'rename' });
  await external('typed-remote', { entry: 'stale-local', namespace: true });
  await external('paused', { value: true });
  await select('stale-local');
  const saved = (await account('alice')).namespace_changes.find(change => change.entry_id === 'stale-local');
  const held = await choose('Keep local placement');
  assert((await held.innerText()).includes(saved.desired.name));
  await held.getByText('Confirmation support details', { exact: true }).click();
  assert((await held.innerText()).includes(saved.observed.revision));
  const changedLocal = await external('typed-real-local-change', { entry: 'stale-local', review: { local: saved.desired, remote: saved.observed } });
  assert.match(changedLocal.rejection, /local namespace changed since review/);
  await page.getByText(/Review expired: pending identity or reviewed local\/Drive states changed/).waitFor();
  await until('Local expiry focuses actionable message', () => page.locator('#pending-error').evaluate(el => el === document.activeElement));
  assert.equal(await page.getByRole('radio', { checked: true }).count(), 0, 'Actual local change retained graphical consent');
  assert.equal(await page.getByRole('button', { name: 'Confirm reviewed conflict choice', exact: true }).count(), 0, 'Actual local change retained actionable confirmation');
  assert.deepEqual((await account('alice')).namespace_changes, changedLocal.namespace_changes, 'Graphical expiry changed acknowledged local intent');
  assert.deepEqual(await remote(), changedLocal.provider, 'Graphical expiry mutated provider state');
  assert.deepEqual(await external('typed-bytes', { name: changedLocal.name }), changedLocal.bytes);
  fs.writeFileSync(path.join(root, `typed-${backend}-real-stale-local.json`), JSON.stringify(changedLocal, null, 2));
  await external('paused', { value: false });
  await external('sync');
  await until('acknowledged replacement local intent synchronized', async () => !(await account('alice')).namespace_changes.some(change => change.entry_id === 'stale-local'));
  await external('typed-local', { entry: 'folder', operation: 'delete' });
  await external('typed-remote', { entry: 'folder', namespace: true }); await refresh();
  await external('typed-folder-review-refused');
  await page.locator('[data-pending-key="conflict:folder"]').click();
  await click('Refresh conflict review');
  await page.getByText(/Only ordinary-file and shortcut deletion conflicts can be resolved/).waitFor();
  assert.equal(await page.getByRole('radio').count(), 0, 'Folder exposed an unsupported deletion choice');
  assert.equal(await page.getByRole('button', { name: 'Confirm reviewed conflict choice', exact: true }).count(), 0);
  await page.locator('[data-pending-key="namespace:folder"]').click();
  await page.getByText(/Remote folder deletion is unsupported/).first().waitFor();
  assert.equal(await page.getByRole('region', { name: 'Selected pending work detail', exact: true }).getByRole('button', { name: /Retry|Review conflict confirmation|Confirm/ }).count(), 0, 'Held folder exposed a retry or confirmation bypass');
  assert((await remote()).folder, 'Held folder was deleted');
  assert.deepEqual(await account('bob'), bob, 'Typed resolution changed another account');
  console.log(`PASS ${backend}: graphical typed deletion in both directions/replacement identity, moved-out survivor identity, saved review expiry, genuine acknowledged local-change stale-token rejection, namespace choices, shortcut deletion/restore target immutability, folder hold, native AT-SPI choice/dialog observations, constrained Unicode layouts and focus through real controls/FUSE`);
};
