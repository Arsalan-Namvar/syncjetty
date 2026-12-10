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
    const env = await external('start');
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
      return page;
    }
    let page = await launch();
    // Set Chromium's real user media preference, not renderer/application state.
    // Read the actual rendered controls including their pseudo-elements.
    const motion = [];
    for (const reducedMotion of ['no-preference', 'reduce']) {
      await page.emulateMedia({ reducedMotion });
      await page.getByRole('button', { name: 'Refresh login startup', exact: true }).focus();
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
      await selected('Appearance', 'System'); await selected('Accent', 'System');
      await checkSystem();
      const capture = async name => {
        const rendered = await page.evaluate(() => {
          const theme = getComputedStyle(document.documentElement);
          return { appearance: document.documentElement.dataset.appearance, accent: document.documentElement.dataset.accent,
            primary: theme.getPropertyValue('--mat-sys-primary').trim(), focus: theme.getPropertyValue('--sj-focus').trim(),
            body: document.body.innerText };
        });
        await page.screenshot({ path: path.join(root, `${backend}-live-${name}.png`), fullPage: true });
        return { name, ...rendered };
      };
      const evidence = [await capture('system')];
      await choose('Appearance', 'Light'); await choose('Accent', 'Rose');
      await effective('Light — manual', 'Rose — manual');
      evidence.push(await capture('manual'));
      await choose('Appearance', 'System'); await choose('Accent', 'System');
      await checkSystem();
      evidence.push(await capture('system-restored'));
      assert.deepEqual((await external('snapshot')).accounts[0], accountBefore, 'Desktop preferences changed the account');
      fs.writeFileSync(path.join(root, `${backend}-live-desktop.json`), JSON.stringify({ backend,
        desktop: process.env.XDG_CURRENT_DESKTOP, observedPortal, evidence,
        boundary: 'Read-only existing desktop portal; no live preference-change, GNOME or Plasma evidence claimed.' }, null, 2));
      console.log(`${unmountedDiagnostics ? 'DIAGNOSTIC ONLY — mounted acceptance NOT PASSED' : 'PASS'} ${backend}: actual read-only desktop portal values independently observed, rendered appearance/accent or labelled fallbacks, manual overrides and System restoration. No desktop settings changed; no live desktop preference CHANGE, GNOME or Plasma evidence claimed.`);
      return;
    }
    await effective('Dark — following system', 'System accent mapped to Blue');
    await selected('Appearance', 'System'); await selected('Accent', 'System');
    await choose('Appearance', 'Light');
    await external('desktop', { appearance: 1, accent: [0, 0.42, 0.38] });
    await effective('Light — manual', 'System accent mapped to Teal');
    await choose('Accent', 'Rose');
    await external('desktop', { appearance: 2, accent: [0.22, 0.41, 0.24] });
    await effective('Light — manual', 'Rose — manual');
    await choose('Appearance', 'Dark');
    await effective('Dark — manual', 'Rose — manual');
    await choose('Appearance', 'System');
    await effective('Light — following system', 'Rose — manual');
    await choose('Accent', 'System');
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
    await choose('Accent', 'System');
    await external('desktop', { appearance: null, accent: [0.09, 0.36, 0.62] });
    await effective('Light — app fallback; system appearance unavailable', 'System accent mapped to Blue');
    await external('desktop', { appearance: 1, accent: null });
    await effective('Dark — following system', 'System accent unavailable; using Indigo — app default.');
    for (const input of [{ appearance: null, accent: null }, { appearance: 0, accent: [-1, 0, 2] }, { appearance: 'invalid', accent: 'invalid' }]) {
      await external('desktop', input);
      await effective('Light — app fallback; system appearance unavailable', 'System accent unavailable; using Indigo — app default.');
      await selected('Appearance', 'System'); await selected('Accent', 'System');
    }
    await external('desktop', { appearance: 1, accent: [0.09, 0.36, 0.62] });
    await effective('Dark — following system', 'System accent mapped to Blue');
    const native = await external('a11y', { id: 'alice' });
    for (const name of ['System', 'Light', 'Dark', 'Indigo', 'Blue', 'Teal', 'Green', 'Rose', 'Amber']) {
      assert(native.includes(name), 'Native accessibility lost preference: ' + name);
    }
    fs.writeFileSync(path.join(root, backend + '-atspi.json'), JSON.stringify(native, null, 2));
    await external('desktop-owner', { value: false });
    await effective('Light — app fallback; system appearance unavailable', 'System accent unavailable; using Indigo — app default.');
    await external('desktop', { appearance: 1, accent: [0, 0.42, 0.38] });
    await external('desktop-owner', { value: true });
    await effective('Dark — following system', 'System accent mapped to Teal');
    // Persistence remains independent of transient detected inputs across both restarts.
    await choose('Appearance', 'Dark'); await choose('Accent', 'Amber'); await choose('Accent', 'System');
    await app.close(); app = undefined;
    if (!unmountedDiagnostics) await external('unmount', { id: 'alice' });
    await external('stop'); await external('start');
    await external('offline', { id: 'alice', value: true });
    await external('paused', { id: 'alice', value: true });
    const stableAccount = (await external('snapshot')).accounts[0];
    await external('desktop', { appearance: 2, accent: [0.60, 0.25, 0.40] });
    page = await launch();
    await selected('Appearance', 'Dark'); await selected('Accent', 'System');
    await effective('Dark — manual', 'System accent mapped to Rose');
    await page.getByText('Last manual accent: Amber', { exact: true }).waitFor();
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
    await readAlert.waitFor({ state: 'hidden' });
    await effective('Dark — manual', 'System accent mapped to Rose');
    assert.deepEqual(await page.getByRole('radio').evaluateAll(nodes => nodes.filter(node => node.checked).map(node => node.value)), choicesBeforeLoss,
      'Helper recovery changed saved preference selections');
    await page.getByText('Last manual accent: Amber', { exact: true }).waitFor();
    // Real filesystem refusal must not report a saved preference or retain an unsaved preview.
    await external('preference-disk', { writable: false });
    await page.getByRole('radiogroup', { name: 'Appearance', exact: true }).getByRole('radio', { name: 'Light', exact: true }).click();
    await page.getByRole('alert').filter({ hasText: 'Could not save preferences' }).waitFor();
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
    // Record actual neutral surfaces/control contrast and native constrained windows in both modes.
    const evidence = [];
    for (const mode of ['Light', 'Dark']) {
      await choose('Appearance', mode); await choose('Accent', 'Blue');
      for (const [width, height] of [[360, 640], [640, 480]]) {
        await app.evaluate(({ BrowserWindow }, size) => {
          const window = BrowserWindow.getAllWindows()[0];
          window.setMinimumSize(0, 0); window.setMaximumSize(...size);
          window.setResizable(false); window.setContentSize(...size); window.hide();
        }, [width, height]);
        await page.waitForTimeout(100);
        await app.evaluate(({ BrowserWindow }, size) => {
          const window = BrowserWindow.getAllWindows()[0];
          window.setContentSize(...size); window.show();
        }, [width, height]);
        await until('constrained native window', () => page.evaluate(size => innerWidth === size[0] && innerHeight === size[1], [width, height]));
        await page.waitForTimeout(500);
        assert.deepEqual(await page.evaluate(() => [innerWidth, innerHeight]), [width, height], 'Compositor changed the constrained viewport');
        assert(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), 'Horizontal overflow');
        const rendered = await page.evaluate(() => {
          const styles = getComputedStyle(document.body);
          const theme = getComputedStyle(document.documentElement);
          return { background: styles.backgroundColor, text: styles.color, primary: theme.getPropertyValue('--mat-sys-primary').trim(),
            onPrimary: theme.getPropertyValue('--mat-sys-on-primary').trim() };
        });
        const luminance = color => {
          const numbers = color.startsWith('#') ? color.slice(1).match(/../g).map(v => parseInt(v, 16)) : color.match(/[\d.]+/g).slice(0, 3).map(Number);
          const channels = numbers.map(v => { v /= 255; return v <= 0.04045 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4; });
          return channels[0] * 0.2126 + channels[1] * 0.7152 + channels[2] * 0.0722;
        };
        const contrast = (a, b) => { a = luminance(a); b = luminance(b); return (Math.max(a, b) + 0.05) / (Math.min(a, b) + 0.05); };
        assert(contrast(rendered.background, rendered.text) >= 4.5, 'Unreadable body contrast');
        assert(contrast(rendered.primary, rendered.onPrimary) >= 4.5, 'Unreadable control contrast');
        evidence.push({ mode, width, height, ...rendered });
        await page.screenshot({ path: path.join(root, `${backend}-${mode}-${width}x${height}.png`), fullPage: true });
        assert.deepEqual(await page.evaluate(() => [innerWidth, innerHeight]), [width, height], 'Screenshot viewport changed');
      }
    }
    assert.notEqual(evidence[0].background, evidence[2].background);
    fs.writeFileSync(path.join(root, backend + '-rendering.json'), JSON.stringify(evidence, null, 2));
    await app.close(); app = undefined;
    page = await launch();
    await selected('Appearance', 'Dark'); await selected('Accent', 'Blue');
    assert.equal((await external('snapshot')).accounts[0].identity.id, accountBefore.identity.id);
    assert.deepEqual((await external('snapshot')).accounts[0], stableAccount, 'Appearance preferences changed account state');
    await choose('Appearance', 'System');
    await app.close(); app = undefined;
    await external('desktop', { appearance: 1, accent: null });
    page = await launch();
    await selected('Appearance', 'System'); await selected('Accent', 'Blue');
    await effective('Dark — following system', 'Blue — manual');
    console.log(`${unmountedDiagnostics ? 'DIAGNOSTIC ONLY — mounted acceptance NOT PASSED' : 'PASS'} controlled external portal: independent overrides, rendered live inputs, six nearest mappings, invalid/missing, owner loss/return, focus/selection, persistence, helper loss/restart, real disk failure/retry, constrained light/dark. Not GNOME/Plasma/backend integration evidence.`);
  } catch (error) {
    if (app) {
      for (const [index, page] of app.windows().entries()) {
        try {
          fs.writeFileSync(path.join(root, `failure-window-${index}.txt`), await page.locator('body').innerText());
          await page.screenshot({ path: path.join(root, `failure-window-${index}.png`), fullPage: true });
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
