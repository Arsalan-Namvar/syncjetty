'use strict';
// Actual Electron controls -> Rust workspace bridge -> atomic preferences.
// Only the external Settings portal and disk access are controlled.
const { _electron: electron } = require('playwright-core');
const { spawn, spawnSync } = require('node:child_process');
const readline = require('node:readline');
const fs = require('node:fs');
const path = require('node:path');
const os = require('node:os');
const assert = require('node:assert/strict');
const engine = process.env.SYNCJETTY_ENGINE;
const executable = process.env.SYNCJETTY_SETTINGS_FIXTURE;
assert(engine && path.isAbsolute(engine), 'Set absolute SYNCJETTY_ENGINE');
const unmountedDiagnostics = process.argv.includes('--unmounted-diagnostics');
const liveDesktop = process.argv.includes('--live-desktop');
const desktopBus = process.env.DBUS_SESSION_BUS_ADDRESS;
assert(!liveDesktop || desktopBus, 'Live desktop acceptance requires the original desktop session bus');
assert(executable && path.isAbsolute(executable), 'Set absolute SYNCJETTY_SETTINGS_FIXTURE');
const root = fs.mkdtempSync(path.join(os.tmpdir(), 'syncjetty-88-'));
console.log('Private appearance evidence:', root);
const fixture = spawn('python3', [path.join(__dirname, '../tests/support/workspace.py'), executable, root], { stdio: ['pipe', 'pipe', 'inherit'] });
let waiting;
readline.createInterface({ input: fixture.stdout }).on('line', line => {
  const request = waiting; waiting = undefined;
  if (!request) throw new Error('Unsolicited fixture response');
  clearTimeout(request.timer);
  try { const reply = JSON.parse(line); if ('error' in reply) request.reject(new Error(reply.error)); else request.resolve(reply.ok); }
  catch (error) { request.reject(error); }
});
fixture.on('exit', code => { if (waiting) { clearTimeout(waiting.timer); waiting.reject(new Error('Fixture exited: ' + code)); waiting = undefined; } });
function external(action, values = {}) {
  assert(!waiting);
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => { waiting = undefined; reject(new Error('External fixture timeout: ' + action)); }, 15000);
    waiting = { resolve, reject, timer };
    fixture.stdin.write(JSON.stringify({ action, ...values }) + '\n');
  });
}
async function until(description, predicate) {
  const deadline = Date.now() + 12000;
  while (Date.now() < deadline) { if (await predicate()) return; await new Promise(resolve => setTimeout(resolve, 60)); }
  throw new Error('Timed out: ' + description);
}
// Approved control/focus tones, independently asserted against the live CSS.
const accentTones = {
  Indigo: ['#4f46a5', '#c6bfff'], Blue: ['#185b9d', '#a0caff'],
  Teal: ['#006b60', '#82d5c6'], Green: ['#38683d', '#a0d4a0'],
  Rose: ['#984167', '#ffb0d1'], Amber: ['#7c5700', '#f4c459'],
};
function helperProcess() {
  const pid = app.process().pid;
  const children = fs.readFileSync(`/proc/${pid}/task/${pid}/children`, 'utf8').trim().split(/\s+/).filter(Boolean);
  const matches = children.filter(child => {
    try {
      const args = fs.readFileSync(`/proc/${child}/cmdline`, 'utf8').split('\0');
      return args[1] === 'workspace-bridge' && fs.readlinkSync(`/proc/${child}/exe`) === fs.realpathSync(engine);
    } catch (error) {
      if (error.code === 'ENOENT' || error.code === 'ESRCH') return false;
      throw error;
    }
  });
  assert(matches.length <= 1, 'Multiple engine helpers belong to the appearance host');
  return matches.length ? Number(matches[0]) : undefined;
}
let app;
(async () => {
  try {
    const env = await external('start', liveDesktop ? {} : { lifecycle_engine: engine, graphical: __dirname, electron: require('electron') });
    const backend = process.env.SYNCJETTY_WORKSPACE_BACKEND || 'wayland';
    assert(env[backend === 'wayland' ? 'WAYLAND_DISPLAY' : 'DISPLAY'], 'Required desktop backend unavailable');
    await external('connect', { id: 'alice' });
    if (liveDesktop) {
      // The daemon remains on its private fixture bus. Only the real host/helper
      // reads the original desktop portal; no setting is written or simulated.
      env.DBUS_SESSION_BUS_ADDRESS = desktopBus;
      env.SYNCJETTY_LIVE_DESKTOP = '1';
    }
    await external(unmountedDiagnostics ? 'activate-refused' : 'activate', { id: 'alice' });
    if (!unmountedDiagnostics) await external('hydrate', { id: 'alice' });
    const accountBefore = (await external('snapshot')).accounts[0];
    if (!liveDesktop) await external('desktop', { appearance: 1, accent: [0.09, 0.36, 0.62] });
    async function launch() {
      app = await electron.launch({ args: [__dirname, '--engine', engine, '--ozone-platform=' + backend, '--force-renderer-accessibility'],
        env, executablePath: require('electron'), timeout: 15000 });
      const page = await app.firstWindow(); page.setDefaultTimeout(12000);
      await page.getByRole('button', { name: /alice@example.test/ }).first().click();
      await page.getByRole('button', { name: 'App preferences', exact: true }).click();
      await until('preferences navigation focus settled', () => page.locator('#workspace-heading').evaluate(node => document.activeElement === node));
      await until('startup controls ready', () => page.getByRole('button', { name: 'Refresh login startup', exact: true }).isEnabled());
      return page;
    }
    let page = await launch();
    const button = name => page.getByRole('button', { name, exact: true });
    const resize = async size => {
      await app.evaluate(({ BrowserWindow }, dimensions) => {
        const window = BrowserWindow.getAllWindows()[0];
        window.setMinimumSize(0, 0); window.setMaximumSize(...dimensions);
        window.setResizable(false); window.setContentSize(...dimensions); window.hide();
      }, size);
      await app.evaluate(({ BrowserWindow }, dimensions) => {
        const window = BrowserWindow.getAllWindows()[0]; window.show(); window.setContentSize(...dimensions);
      }, size);
      await until('native appearance viewport ' + size, () => page.evaluate(dimensions => innerWidth === dimensions[0] && innerHeight === dimensions[1], size));
    };
    const capture = async name => {
      const geometry = await page.evaluate(() => ({ width: innerWidth, height: innerHeight, devicePixelRatio, scroll: [scrollX, scrollY] }));
      const native = await app.evaluate(async ({ BrowserWindow }) => {
        const window = BrowserWindow.getAllWindows()[0];
        const image = await window.webContents.capturePage();
        if (image.isEmpty()) throw new Error('Empty native appearance capture');
        const bitmap = image.toBitmap();
        let uniform = true;
        for (let offset = 4; offset < bitmap.length; offset += 4) {
          if (bitmap.readUInt32LE(offset) !== bitmap.readUInt32LE(0)) { uniform = false; break; }
        }
        return { png: image.toPNG().toString('base64'), uniform, size: window.getContentSize(), zoom: window.webContents.getZoomFactor() };
      });
      assert(!native.uniform, 'Blank native appearance capture: ' + name);
      assert.deepEqual(native.size, [geometry.width * native.zoom, geometry.height * native.zoom], 'Native/CSS viewport mismatch');
      const pixels = Buffer.from(native.png, 'base64');
      if (native.zoom !== 1) assert.deepEqual([pixels.readUInt32BE(16), pixels.readUInt32BE(20)],
        [Math.round(geometry.width * geometry.devicePixelRatio), Math.round(geometry.height * geometry.devicePixelRatio)], 'Zoom capture geometry mismatch');
      const filename = `${backend}-${name}.png`;
      fs.writeFileSync(path.join(root, filename), pixels);
      return { filename, ...geometry, nativeSize: native.size, zoom: native.zoom, source: 'webContents.capturePage' };
    };
    // Set Chromium's real user media preference, not renderer/application state.
    // Read the actual rendered controls including their pseudo-elements.
    const motion = [];
    for (const reducedMotion of ['no-preference', 'reduce']) {
      await page.emulateMedia({ reducedMotion });
      await page.getByRole('button', { name: 'Refresh login startup', exact: true }).focus();
      // Exercise a real external update under each OS motion preference as well
      // as observing the steady-state controls. No renderer state is injected.
      if (!liveDesktop) {
        await external('desktop', { appearance: 2, accent: [0.60, 0.25, 0.40] });
        await until('live light appearance under ' + reducedMotion, () => page.evaluate(() => document.documentElement.dataset.appearance === 'light'));
        await external('desktop', { appearance: 1, accent: [0.09, 0.36, 0.62] });
        await until('live dark appearance under ' + reducedMotion, () => page.evaluate(() => document.documentElement.dataset.appearance === 'dark'));
      }
      const sample = await page.evaluate(() => {
        const controls = [...document.querySelectorAll('header, main, nav, button, mat-radio-button')];
        return { reduced: matchMedia('(prefers-reduced-motion: reduce)').matches,
          styles: controls.flatMap(node => [null, '::before', '::after'].map(pseudo => {
            const style = getComputedStyle(node, pseudo);
            return { tag: node.tagName, pseudo, transition: style.transitionDuration, animation: style.animationName, duration: style.animationDuration };
          })), running: document.getAnimations().filter(animation => {
            const target = animation.effect?.target;
            return target instanceof Element && !!target.closest('header, nav, button, mat-radio-button');
          }).map(animation => ({ duration: animation.effect.getComputedTiming().duration, playState: animation.playState })) };
      });
      assert.equal(sample.reduced, reducedMotion === 'reduce');
      const seconds = value => value.split(',').map(part => parseFloat(part) * (part.trim().endsWith('ms') ? 1 : 1000));
      for (const style of sample.styles) {
        assert(seconds(style.transition).every(ms => ms <= (sample.reduced ? 0 : 120)), 'Rendered transition exceeds approved motion contract');
        if (sample.reduced) assert.equal(style.animation, 'none', 'Reduced motion retained a rendered animation');
      }
      assert(sample.running.every(animation => typeof animation.duration === 'number' && animation.duration <= (sample.reduced ? 0 : 120)), 'Rendered controls retain non-approved motion');
      assert(await page.getByRole('button', { name: 'Refresh login startup', exact: true }).evaluate(node => document.activeElement === node), 'Reduced-motion preference stole control focus');
      motion.push(sample);
    }
    await page.emulateMedia({ reducedMotion: 'no-preference' });
    fs.writeFileSync(path.join(root, backend + '-motion.json'), JSON.stringify(motion, null, 2));
    const choose = async (group, name) => {
      await page.getByRole('radiogroup', { name: group, exact: true }).getByRole('radio', { name, exact: true }).check();
      await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
      await until('saved ' + group + ' ' + name, () => page.getByText('Preferences saved.', { exact: true }).isVisible());
      await until('preference controls ready', async () => !(await page.getByRole('radiogroup', { name: group, exact: true }).getByRole('radio', { name, exact: true }).isDisabled()));
    };
    const effective = async (appearance, accent) => {
      await page.getByText(appearance, { exact: true }).waitFor();
      await page.getByText(accent, { exact: true }).waitFor();
      const name = Object.keys(accentTones).find(name => new RegExp('\\b' + name + '\\b').test(accent));
      assert(name, 'No approved tone for effective accent: ' + accent);
      const mode = appearance.startsWith('Dark') ? 'dark' : 'light';
      const tone = accentTones[name][mode === 'dark' ? 1 : 0];
      const rendered = await page.locator(`[data-swatch="${name.toLowerCase()}"]`).evaluate(node => {
        const theme = getComputedStyle(document.documentElement);
        const activeNavigation = document.querySelector('.nav-button[aria-current="page"]');
        return { appearance: document.documentElement.dataset.appearance,
          accent: document.documentElement.dataset.accent,
          primary: theme.getPropertyValue('--mat-sys-primary').trim(),
          focus: theme.getPropertyValue('--sj-focus').trim(),
          swatch: getComputedStyle(node).backgroundColor,
          selection: activeNavigation ? getComputedStyle(activeNavigation).boxShadow : null };
      });
      assert.equal(rendered.appearance, mode, 'Rendered appearance does not match the effective label');
      assert.equal(rendered.accent, name.toLowerCase(), 'Rendered accent does not match the effective label');
      assert.equal(rendered.primary.toLowerCase(), tone, 'Effective primary token lost the approved accent tone');
      assert.equal(rendered.focus.toLowerCase(), tone, 'Effective focus token lost the approved accent tone');
      const channels = tone.slice(1).match(/../g).map(value => parseInt(value, 16));
      const rgb = `rgb(${channels.join(', ')})`;
      assert.equal(rendered.swatch, rgb, 'Rendered swatch lost the effective accent tone');
      assert(rendered.selection?.includes(rgb), 'Rendered navigation selection lost the effective accent tone');
    };
    const selected = async (group, name) => assert(await page.getByRole('radiogroup', { name: group, exact: true }).getByRole('radio', { name, exact: true }).isChecked());
    if (liveDesktop) {
      const observedPortal = [];
      const checkSystem = async () => {
        const probe = spawnSync('python3', ['-c', `import gi,json
gi.require_version('Gio', '2.0')
from gi.repository import Gio,GLib
def unpack(value):
    if isinstance(value, GLib.Variant): return unpack(value.unpack())
    if isinstance(value, dict): return {key: unpack(item) for key,item in value.items()}
    if isinstance(value, (tuple,list)): return [unpack(item) for item in value]
    return value
bus=Gio.bus_get_sync(Gio.BusType.SESSION,None)
reply=bus.call_sync('org.freedesktop.portal.Desktop','/org/freedesktop/portal/desktop','org.freedesktop.portal.Settings','ReadAll',GLib.Variant('(as)',(['org.freedesktop.appearance'],)),None,Gio.DBusCallFlags.NONE,3000,None)
print(json.dumps(unpack(reply)[0].get('org.freedesktop.appearance',{})))`], { env, encoding: 'utf8' });
        assert.equal(probe.status, 0, 'Independent real desktop portal read failed: ' + probe.stderr);
        const input = JSON.parse(probe.stdout);
        observedPortal.push(input);
        const appearance = input['color-scheme'] === 1 ? 'Dark — following system' : input['color-scheme'] === 2 ? 'Light — following system' : 'Light — app fallback; system appearance unavailable';
        const rgb = input['accent-color'];
        let accent = 'System accent unavailable; using Indigo — app default.';
        if (Array.isArray(rgb) && rgb.length === 3 && rgb.every(value => Number.isFinite(value) && value >= 0 && value <= 1)) {
          const lab = values => {
            const [r, g, b] = values.map(value => value <= .04045 ? value / 12.92 : ((value + .055) / 1.055) ** 2.4);
            const l = Math.cbrt(.4122214708 * r + .5363325363 * g + .0514459929 * b);
            const m = Math.cbrt(.2119034982 * r + .6806995451 * g + .1073969566 * b);
            const s = Math.cbrt(.0883024619 * r + .2817188376 * g + .6299787005 * b);
            return [.2104542553 * l + .793617785 * m - .0040720468 * s, 1.9779984951 * l - 2.428592205 * m + .4505937099 * s, .0259040371 * l + .7827717662 * m - .808675766 * s];
          };
          const inputLab = lab(rgb);
          let best = Infinity;
          for (const [name, tones] of Object.entries(accentTones)) for (const tone of tones) {
            const distance = lab(tone.slice(1).match(/../g).map(value => parseInt(value, 16) / 255)).reduce((sum, value, index) => sum + (value - inputLab[index]) ** 2, 0);
            if (distance < best) { best = distance; accent = 'System accent mapped to ' + name; }
          }
        }
        await effective(appearance, accent);
      };
      await selected('Appearance', 'Follow system'); await selected('Accent', 'Follow system');
      await checkSystem();
      const captureLive = async name => {
        const rendered = await page.evaluate(() => {
          const theme = getComputedStyle(document.documentElement);
          return { appearance: document.documentElement.dataset.appearance, accent: document.documentElement.dataset.accent,
            primary: theme.getPropertyValue('--mat-sys-primary').trim(), focus: theme.getPropertyValue('--sj-focus').trim(),
            body: document.body.innerText };
        });
        await capture('live-' + name);
        return { name, ...rendered };
      };
      const evidence = [await captureLive('system')];
      await choose('Appearance', 'Light'); await choose('Accent', 'Rose');
      await effective('Light — manual', 'Rose — manual');
      evidence.push(await captureLive('manual'));
      await choose('Appearance', 'Follow system'); await choose('Accent', 'Follow system');
      await checkSystem();
      evidence.push(await captureLive('system-restored'));
      assert.deepEqual((await external('snapshot')).accounts[0], accountBefore, 'Desktop preferences changed the account');
      fs.writeFileSync(path.join(root, `${backend}-live-desktop.json`), JSON.stringify({ backend,
        desktop: process.env.XDG_CURRENT_DESKTOP, observedPortal, evidence,
        boundary: 'Read-only existing desktop portal; no live preference-change, GNOME or Plasma evidence claimed.' }, null, 2));
      console.log(`${unmountedDiagnostics ? 'DIAGNOSTIC ONLY — mounted acceptance NOT PASSED' : 'PASS'} ${backend}: actual read-only desktop portal values independently observed, rendered appearance/accent or labelled fallbacks, manual overrides and System restoration. No desktop settings changed; no live desktop preference CHANGE, GNOME or Plasma evidence claimed.`);
      return;
    }
    await effective('Dark — following system', 'System accent mapped to Blue');
    await selected('Appearance', 'Follow system'); await selected('Accent', 'Follow system');
    await choose('Appearance', 'Light');
    await external('desktop', { appearance: 1, accent: [0, 0.42, 0.38] });
    await effective('Light — manual', 'System accent mapped to Teal');
    await choose('Accent', 'Rose');
    await external('desktop', { appearance: 2, accent: [0.22, 0.41, 0.24] });
    await effective('Light — manual', 'Rose — manual');
    await choose('Appearance', 'Dark');
    await effective('Dark — manual', 'Rose — manual');
    await choose('Appearance', 'Follow system');
    await effective('Light — following system', 'Rose — manual');
    await choose('Accent', 'Follow system');
    await effective('Light — following system', 'System accent mapped to Green');
    // Exact supported tones plus perturbed colors establish nearest mapping, not RGB equality.
    for (const [accent, expected] of [
      [[0.78, 0.75, 1.00], 'Indigo'], [[0.63, 0.79, 1.00], 'Blue'],
      [[0.51, 0.84, 0.78], 'Teal'], [[0.63, 0.83, 0.63], 'Green'],
      [[1.00, 0.69, 0.82], 'Rose'], [[0.96, 0.77, 0.35], 'Amber'],
      [[0.31, 0.27, 0.65], 'Indigo'], [[0.10, 0.36, 0.61], 'Blue'],
      [[0.01, 0.42, 0.38], 'Teal'], [[0.22, 0.41, 0.24], 'Green'],
      [[0.60, 0.25, 0.40], 'Rose'], [[0.49, 0.34, 0.01], 'Amber'],
    ]) {
      await external('desktop', { appearance: 1, accent });
      await effective('Dark — following system', 'System accent mapped to ' + expected);
    }
    await page.getByRole('radio', { name: 'Amber', exact: true }).focus();
    const scrollBefore = await page.evaluate(() => scrollY);
    await external('desktop', { appearance: 2, accent: [0.60, 0.25, 0.40] });
    await effective('Light — following system', 'System accent mapped to Rose');
    assert(await page.getByRole('radio', { name: 'Amber', exact: true }).evaluate(node => node === document.activeElement), 'Live input stole focus');
    assert.equal(await page.evaluate(() => scrollY), scrollBefore, 'Live input changed scroll');
    await page.getByRole('region', { name: 'Selected account', exact: true }).getByText('alice@example.test', { exact: true }).waitFor();
    for (const name of Object.keys(accentTones)) {
      await choose('Accent', name);
      await effective('Light — following system', name + ' — manual');
    }
    await choose('Accent', 'Follow system');
    await external('desktop', { appearance: null, accent: [0.09, 0.36, 0.62] });
    await effective('Light — app fallback; system appearance unavailable', 'System accent mapped to Blue');
    await external('desktop', { appearance: 1, accent: null });
    await effective('Dark — following system', 'System accent unavailable; using Indigo — app default.');
    for (const input of [{ appearance: null, accent: null }, { appearance: 0, accent: [-1, 0, 2] }, { appearance: 'invalid', accent: 'invalid' }]) {
      await external('desktop', input);
      await effective('Light — app fallback; system appearance unavailable', 'System accent unavailable; using Indigo — app default.');
      await selected('Appearance', 'Follow system'); await selected('Accent', 'Follow system');
    }
    await external('desktop', { appearance: 1, accent: [0.09, 0.36, 0.62] });
    await effective('Dark — following system', 'System accent mapped to Blue');
    const native = await external('a11y', { id: 'alice' });
    for (const name of ['Follow system', 'Light', 'Dark', 'Indigo', 'Blue', 'Teal', 'Green', 'Rose', 'Amber']) {
      assert(native.includes(name), 'Native accessibility lost preference: ' + name);
    }
    fs.writeFileSync(path.join(root, backend + '-atspi.json'), JSON.stringify(native, null, 2));
    await external('desktop-owner', { value: false });
    await effective('Light — app fallback; system appearance unavailable', 'System accent unavailable; using Indigo — app default.');
    await external('desktop', { appearance: 1, accent: [0, 0.42, 0.38] });
    await external('desktop-owner', { value: true });
    await effective('Dark — following system', 'System accent mapped to Teal');
    assert.equal(await page.getByRole('alert').count(), 0, 'System appearance update became an interrupting alert');
    assert.equal(await page.getByRole('status').filter({ hasText: 'Dark — following system' }).count(), 1, 'System update duplicated its polite appearance notice');
    assert.equal(await page.getByRole('navigation', { name: 'Main navigation', exact: true }).getByRole('button', { name: 'Help', exact: true }).count(), 0, 'Appearance added a dedicated Help destination');
    // A selected, genuinely scrolled task and its focused row survive live inputs.
    const originalHelper = helperProcess();
    await button('Account settings').click();
    const selectedFile = page.locator('sj-account-cache details').filter({ has: page.getByText('How offline storage works', { exact: true }) });
    await selectedFile.locator('summary').click();
    await selectedFile.locator('summary').scrollIntoViewIfNeeded(); await selectedFile.locator('summary').focus();
    const retainedRow = await selectedFile.locator('summary').elementHandle();
    const taskScroll = await page.evaluate(() => [scrollX, scrollY]);
    assert(taskScroll[1] > 0, 'Live task case did not exercise a scrolled workspace');
    await external('desktop', { appearance: 2, accent: [0.60, 0.25, 0.40] });
    await until('light task update', () => page.evaluate(() => document.documentElement.dataset.appearance === 'light' && document.documentElement.dataset.accent === 'rose'));
    assert(await retainedRow.evaluate(node => node.isConnected && document.activeElement === node), 'Live theme remounted task content or stole focus');
    assert.equal(await selectedFile.getAttribute('open'), '', 'Live theme lost disclosure state');
    assert.deepEqual(await page.evaluate(() => [scrollX, scrollY]), taskScroll, 'Live theme reset task scroll');
    await capture('selected-scrolled-task-light');
    await external('desktop', { appearance: 1, accent: [0, 0.42, 0.38] });
    await until('dark task update', () => page.evaluate(() => document.documentElement.dataset.appearance === 'dark' && document.documentElement.dataset.accent === 'teal'));
    assert(await retainedRow.evaluate(node => node.isConnected && document.activeElement === node));
    assert.equal(await selectedFile.getAttribute('open'), '');
    assert.deepEqual(await page.evaluate(() => [scrollX, scrollY]), taskScroll);
    await button('Connect Google').click();
    const liveDialog = page.getByRole('dialog');
    await liveDialog.waitFor();
    await liveDialog.getByRole('button', { name: 'Cancel setup', exact: true }).focus();
    const dialogHandle = await liveDialog.elementHandle();
    await external('desktop', { appearance: 2, accent: [0.09, 0.36, 0.62] });
    await until('open dialog theme update', () => page.evaluate(() => document.documentElement.dataset.appearance === 'light' && document.documentElement.dataset.accent === 'blue'));
    assert(await dialogHandle.evaluate(node => node.isConnected && node.contains(document.activeElement)), 'Theme recreated the open dialog or stole modal focus');
    await capture('live-dialog-light');
    await liveDialog.getByRole('button', { name: 'Cancel setup', exact: true }).click();
    assert.equal(await selectedFile.getAttribute('open'), '', 'Cancelling themed dialog lost disclosure state');
    assert.equal(helperProcess(), originalHelper, 'Appearance restarted the engine helper');
    await button('App preferences').click();
    // Startup is opt-in, independent from appearance and account activation.
    await page.getByText('Login startup: Disabled', { exact: false }).waitFor();
    assert.equal((await external('service-evidence')).enabled, false, 'Activation silently enabled startup');
    await button('Enable login startup').click();
    await page.getByText('Login startup: Enabled', { exact: false }).waitFor();
    assert.equal((await external('service-evidence')).enabled, true);
    await external('service-mode', { value: 'permission' });
    await button('Disable login startup').click();
    await page.getByRole('alert').filter({ hasText: /Login startup.*could not be confirmed/ }).waitFor();
    assert.equal((await external('service-evidence')).enabled, true, 'Failed startup change was reported as saved');
    await external('service-mode', { value: 'missing' });
    await button('Refresh login startup').click();
    await page.getByRole('alert').filter({ hasText: 'Login startup unavailable' }).waitFor();
    assert.equal(await button('Enable login startup').count(), 0, 'Unavailable startup remained operable');
    await external('service-mode', { value: 'disabled' });
    await button('Refresh login startup').click();
    await page.getByText('Login startup: Enabled', { exact: false }).waitFor();
    await button('Disable login startup').click();
    await page.getByText('Login startup: Disabled', { exact: false }).waitFor();
    await button('Account settings').click();
    await page.getByRole('heading', { name: 'Account settings', exact: true }).waitFor();
    assert.equal(await page.getByRole('radiogroup', { name: 'Appearance', exact: true }).count(), 0, 'App preferences leaked into account settings');
    assert.equal(await button('Enable login startup').count(), 0);
    await button('App preferences').click();
    const appearanceDetails = page.getByText('Appearance details', { exact: true });
    assert.equal(await page.getByText(/read-only desktop Settings portal/).isVisible(), false, 'Routine preferences expose implementation explanations');
    await appearanceDetails.click();
    await page.getByText(/read-only desktop Settings portal/).waitFor();
    await appearanceDetails.click();
    // Persistence remains independent of transient detected inputs across both restarts.
    await choose('Appearance', 'Dark'); await choose('Accent', 'Amber'); await choose('Accent', 'Follow system');
    await app.close(); app = undefined;
    if (!unmountedDiagnostics) await external('unmount', { id: 'alice' });
    await external('stop'); await external('start');
    await external('offline', { id: 'alice', value: true });
    await external('paused', { id: 'alice', value: true });
    const stableAccount = (await external('snapshot')).accounts[0];
    await external('desktop', { appearance: 2, accent: [0.60, 0.25, 0.40] });
    page = await launch();
    await selected('Appearance', 'Dark'); await selected('Accent', 'Follow system');
    await effective('Dark — manual', 'System accent mapped to Rose');
    await page.getByText('Appearance details', { exact: true }).click();
    await page.getByText('Last manual accent: Amber', { exact: true }).waitFor();
    await choose('Accent', 'Amber');
    await effective('Dark — manual', 'Amber — manual');
    await choose('Accent', 'Follow system');
    // Stop only this host's real helper, allowing its next preference poll to
    // block before actual process loss. No renderer/IPC state is injected.
    await page.getByRole('progressbar', { name: 'Loading account health', exact: true }).waitFor({ state: 'hidden' });
    const choicesBeforeLoss = await page.getByRole('radio').evaluateAll(nodes => nodes.filter(node => node.checked).map(node => node.value));
    const lostHelper = helperProcess();
    assert(lostHelper, 'No live engine helper to terminate');
    process.kill(lostHelper, 'SIGSTOP');
    try { await new Promise(resolve => setTimeout(resolve, 1200)); }
    finally { process.kill(lostHelper, 'SIGKILL'); }
    const readAlert = page.getByRole('alert').filter({ hasText: 'Engine bridge disconnected. Retry the connection.' });
    await readAlert.waitFor();
    await until('replacement engine helper', () => { const replacement = helperProcess(); return replacement !== undefined && replacement !== lostHelper; });
    await effective('Dark — manual', 'System accent mapped to Rose');
    const retryHealth = button('Retry connection');
    if (await retryHealth.isVisible()) await retryHealth.click();
    await readAlert.waitFor({ state: 'hidden' });
    assert.deepEqual(await page.getByRole('radio').evaluateAll(nodes => nodes.filter(node => node.checked).map(node => node.value)), choicesBeforeLoss,
      'Helper recovery changed saved preference selections');
    await page.getByText('Last manual accent: Amber', { exact: true }).waitFor();
    // Real filesystem refusal must not report a saved preference or retain an unsaved preview.
    await external('preference-disk', { writable: false });
    await page.getByRole('radiogroup', { name: 'Appearance', exact: true }).getByRole('radio', { name: 'Light', exact: true }).click();
    await page.getByRole('alert').filter({ hasText: 'Could not save preferences' }).waitFor();
    await page.getByRole('alert').filter({ hasText: /preview.*temporary.*last confirmed/i }).waitFor();
    assert.equal(await page.getByText('Preferences saved.', { exact: true }).count(), 0, 'Failed save claimed persistence');
    await button('Dismiss save error').click();
    await page.getByRole('alert').filter({ hasText: 'Could not save preferences' }).waitFor({ state: 'hidden' });
    await selected('Appearance', 'Dark'); await effective('Dark — manual', 'System accent mapped to Rose');
    await app.close(); app = undefined;
    page = await launch();
    await selected('Appearance', 'Dark'); await effective('Dark — manual', 'System accent mapped to Rose');
    await page.getByRole('radiogroup', { name: 'Appearance', exact: true }).getByRole('radio', { name: 'Light', exact: true }).click();
    await page.getByRole('alert').filter({ hasText: 'Could not save preferences' }).waitFor();
    await external('preference-disk', { writable: true });
    await page.getByRole('button', { name: 'Retry preference save', exact: true }).click();
    await effective('Light — manual', 'System accent mapped to Rose');
    await page.getByText('Preferences saved.', { exact: true }).waitFor();
    await page.getByRole('radiogroup', { name: 'Appearance', exact: true }).getByRole('radio', { name: 'Light', exact: true }).focus();
    await page.keyboard.press('ArrowRight');
    await effective('Dark — manual', 'System accent mapped to Rose');
    // All six accents have rendered control, focus, selection and glass contrast
    // evidence in both modes. Conservative black/white backdrop bounds cover
    // transparency and ambient glow instead of treating glass as opaque.
    const evidence = [];
    const channels = color => color.startsWith('#') ? color.slice(1).match(/../g).map(v => parseInt(v, 16)) : color.match(/[\d.]+/g).map(Number);
    const luminance = color => {
      const rgb = color.slice(0, 3).map(v => { v /= 255; return v <= .04045 ? v / 12.92 : ((v + .055) / 1.055) ** 2.4; });
      return rgb[0] * .2126 + rgb[1] * .7152 + rgb[2] * .0722;
    };
    const contrast = (a, b) => { a = luminance(a); b = luminance(b); return (Math.max(a, b) + .05) / (Math.min(a, b) + .05); };
    const backgrounds = color => {
      const rgba = channels(color), alpha = rgba[3] ?? 1;
      return [0, 255].map(back => rgba.slice(0, 3).map(value => value * alpha + back * (1 - alpha)));
    };
    const viewportEvidence = [];
    for (const mode of ['Light', 'Dark']) {
      await resize([1280, 800]);
      await choose('Appearance', mode);
      let semanticColors;
      for (const name of Object.keys(accentTones)) {
        await choose('Accent', name); await effective(mode + ' — manual', name + ' — manual');
        await selected('Appearance', mode); await selected('Accent', name);
        const radio = page.getByRole('radiogroup', { name: 'Accent', exact: true }).getByRole('radio', { name, exact: true });
        await page.keyboard.press('Tab'); await radio.focus();
        const sample = await radio.evaluate(node => {
          const target = node.closest('mat-radio-button'), panel = node.closest('mat-card');
          const theme = getComputedStyle(document.documentElement), panelStyle = getComputedStyle(panel), focus = getComputedStyle(target);
          const navigation = document.querySelector('nav [aria-current="page"]'), selection = getComputedStyle(navigation);
          const box = target.getBoundingClientRect();
          return { text: getComputedStyle(node.labels[0]).color, supporting: getComputedStyle(document.querySelector('sj-appearance .supporting')).color,
            panel: panelStyle.backgroundColor, body: getComputedStyle(document.body).backgroundColor,
            selectionText: selection.color, selectionBackground: selection.backgroundColor, selectionMarker: selection.boxShadow,
            focusColor: focus.outlineColor, focusWidth: parseFloat(focus.outlineWidth), focusStyle: focus.outlineStyle,
            target: { width: box.width, height: box.height }, font: parseFloat(getComputedStyle(target).fontSize),
            semantic: ['--sj-upload', '--sj-conflict', '--sj-held', '--sj-error-text', '--sj-error-surface', '--sj-warning-surface'].map(key => theme.getPropertyValue(key).trim()) };
        });
        for (const back of backgrounds(sample.panel)) {
          assert(contrast(channels(sample.text), back) >= 4.5, 'Unreadable radio label over rendered glass');
          assert(contrast(channels(sample.supporting), back) >= 4.5, 'Unreadable supporting text over rendered glass');
          assert(contrast(channels(sample.focusColor), back) >= 3, 'Unreadable focus ring over rendered glass');
        }
        assert(contrast(channels(sample.selectionText), channels(sample.selectionBackground)) >= 4.5, 'Unreadable selected navigation');
        const marker = sample.selectionMarker.match(/rgba?\([^)]+\)/)?.[0];
        assert(marker && contrast(channels(marker), channels(sample.selectionBackground)) >= 3, 'Unreadable selected navigation marker');
        assert(sample.selectionMarker !== 'none', 'Selection lost its visible marker');
        assert(sample.focusWidth >= 3 && sample.focusStyle !== 'none', 'Missing visible keyboard focus');
        assert(sample.target.width >= 40 && sample.target.height >= 40, 'Undersized accent target');
        assert(sample.font >= 13, 'Accent labels no longer scale with readable body type');
        if (semanticColors) assert.deepEqual(sample.semantic, semanticColors, 'Accent changed warning/error semantics');
        else semanticColors = sample.semantic;
        const neutral = channels(sample.body);
        assert(Math.max(...neutral.slice(0, 3)) - Math.min(...neutral.slice(0, 3)) <= 6, 'Accent tinted the page instead of neutral glass');
        await radio.scrollIntoViewIfNeeded();
        const preferenceCapture = await capture(`${mode}-${name}-preferences-focus`);
        await button('Connect Google').click();
        const dialog = page.getByRole('dialog');
        const connect = dialog.getByRole('button', { name: 'Connect Google', exact: true });
        await connect.waitFor();
        const control = await connect.evaluate(node => { const style = getComputedStyle(node); return { text: style.color, background: style.backgroundColor }; });
        assert(contrast(channels(control.text), channels(control.background)) >= 4.5, 'Unreadable rendered filled dialog control');
        const approved = channels(accentTones[name][mode === 'Dark' ? 1 : 0]);
        assert.deepEqual(channels(control.background).slice(0, 3), approved, 'Future dialog did not inherit current accent');
        const dialogCapture = await capture(`${mode}-${name}-future-dialog`);
        await dialog.getByRole('button', { name: 'Cancel setup', exact: true }).click();
        evidence.push({ mode, name, sample, control, preferenceCapture, dialogCapture });
      }
      await choose('Accent', 'Blue');
      for (const [width, height] of [[360, 640], [640, 480], [1280, 800]]) {
        await resize([width, height]);
        assert(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), 'Preferences horizontal overflow');
        for (const control of [page.getByRole('radio', { name: 'Amber', exact: true }), button('Refresh login startup')]) {
          await control.scrollIntoViewIfNeeded();
          const box = await control.boundingBox();
          assert(box && box.x >= 0 && box.x + box.width <= width && box.y >= 0 && box.y + box.height <= height, 'Constrained preference control is unreachable');
          await control.focus();
        }
        viewportEvidence.push(await capture(`${mode}-${width}x${height}-startup`));
        await page.getByRole('radio', { name: 'Amber', exact: true }).scrollIntoViewIfNeeded();
        viewportEvidence.push(await capture(`${mode}-${width}x${height}-accents`));
      }
      await app.evaluate(({ BrowserWindow }) => BrowserWindow.getAllWindows()[0].webContents.setZoomFactor(2));
      await until('actual 200% preference zoom', () => page.evaluate(() => innerWidth === 640 && innerHeight === 400));
      assert(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), 'Preferences overflow at real 200% zoom');
      await button('Refresh login startup').scrollIntoViewIfNeeded(); await button('Refresh login startup').focus();
      viewportEvidence.push(await capture(`${mode}-200-percent-startup`));
      await page.getByRole('radio', { name: 'Amber', exact: true }).scrollIntoViewIfNeeded();
      viewportEvidence.push(await capture(`${mode}-200-percent-accents`));
      await app.evaluate(({ BrowserWindow }) => BrowserWindow.getAllWindows()[0].webContents.setZoomFactor(1));
      await until('100% preference zoom restored', () => page.evaluate(() => innerWidth === 1280 && innerHeight === 800));
    }
    assert.notEqual(evidence[0].sample.body, evidence[6].sample.body, 'Light and dark surfaces are indistinguishable');
    fs.writeFileSync(path.join(root, backend + '-rendering.json'), JSON.stringify({ evidence, viewportEvidence,
      boundary: 'Actual Electron native pixels and rendered styles; controlled external desktop portal, not live GNOME/Plasma detection or screen-reader certification.' }, null, 2));
    await app.close(); app = undefined;
    page = await launch();
    await selected('Appearance', 'Dark'); await selected('Accent', 'Blue');
    assert.equal((await external('snapshot')).accounts[0].identity.id, accountBefore.identity.id);
    assert.deepEqual((await external('snapshot')).accounts[0], stableAccount, 'Appearance preferences changed account state');
    await choose('Appearance', 'Follow system');
    await app.close(); app = undefined;
    await external('desktop', { appearance: 1, accent: null });
    page = await launch();
    await selected('Appearance', 'Follow system'); await selected('Accent', 'Blue');
    await effective('Dark — following system', 'Blue — manual');
    await external('connect', { id: 'bob' });
    await button('Refresh health').click();
    await page.getByRole('button', { name: 'Select account bob@example.test', exact: true }).click();
    await button('Review disconnect').click();
    await button('Review final disconnect confirmation').click();
    await page.getByRole('dialog').getByRole('button', { name: 'Confirm disconnect this account', exact: true }).click();
    await until('clean account disconnected', async () => !(await external('snapshot')).accounts.some(account => account.identity.id === 'bob'));
    await button('App preferences').click();
    await selected('Appearance', 'Follow system'); await selected('Accent', 'Blue');
    await effective('Dark — following system', 'Blue — manual');
    console.log(`${unmountedDiagnostics ? 'DIAGNOSTIC ONLY — mounted acceptance NOT PASSED' : 'PASS'} controlled external portal: independent overrides, rendered live inputs, six nearest mappings, invalid/missing, owner loss/return, focus/selection, persistence, helper loss/restart, real disk failure/retry, constrained light/dark. Not GNOME/Plasma/backend integration evidence.`);
  } catch (error) {
    if (app) {
      for (const [index, page] of app.windows().entries()) {
        try {
          fs.writeFileSync(path.join(root, `failure-window-${index}.txt`), await page.locator('body').innerText());
          const png = await app.evaluate(async ({ BrowserWindow }) => (await BrowserWindow.getAllWindows()[0].webContents.capturePage()).toPNG().toString('base64'));
          fs.writeFileSync(path.join(root, `failure-window-${index}.png`), Buffer.from(png, 'base64'));
        } catch (captureError) {
          console.error('Could not capture failure window:', captureError);
        }
      }
    }
    throw error;
  } finally {
    if (app) await app.close();
    fixture.stdin.end();
    await new Promise((resolve, reject) => { if (fixture.exitCode !== null) return fixture.exitCode === 0 ? resolve() : reject(new Error('Fixture cleanup failed')); fixture.once('exit', code => code === 0 ? resolve() : reject(new Error('Safe fixture cleanup failed: ' + code))); });
  }
})().catch(error => { console.error(error); process.exitCode = 1; });
