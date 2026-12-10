'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const asar = require('@electron/asar');
const { getCurrentFuseWire, FuseV1Options, FuseState } = require('@electron/fuses');

async function verify(bundle) {
  assert(bundle && path.isAbsolute(bundle), 'Pass an absolute Forge bundle directory');
  const executable = path.join(bundle, 'syncjetty-workspace');
  const runtimeFiles = new Set(['syncjetty-workspace', 'resources', 'locales',
    'chrome-sandbox', 'chrome_crashpad_handler', 'chrome_100_percent.pak', 'chrome_200_percent.pak',
    'icudtl.dat', 'libffmpeg.so', 'libvk_swiftshader.so', 'libvulkan.so.1',
    'LICENSE', 'LICENSES.chromium.html', 'resources.pak', 'snapshot_blob.bin',
    'v8_context_snapshot.bin', 'vk_swiftshader_icd.json', 'version']);
  for (const entry of fs.readdirSync(bundle, { withFileTypes: true })) {
    assert(runtimeFiles.has(entry.name), 'Unexpected runtime file: ' + entry.name);
    assert(!entry.isSymbolicLink(), 'Unexpected runtime symlink: ' + entry.name);
  }
  for (const entry of fs.readdirSync(path.join(bundle, 'locales'), { withFileTypes: true })) {
    assert(entry.isFile() && /^[a-zA-Z0-9-]+\.pak$/.test(entry.name), 'Unexpected locale resource');
  }
  fs.accessSync(executable, fs.constants.X_OK);
  const resources = path.join(bundle, 'resources');
  assert(fs.lstatSync(resources).isDirectory(), 'Resources must be a real directory');
  assert.deepEqual(fs.readdirSync(resources).sort(), ['app.asar'], 'Unexpected unpacked application resources');
  const archive = path.join(resources, 'app.asar');
  assert(fs.lstatSync(archive).isFile(), 'Application archive must be a regular file');
  const entries = asar.listPackage(archive).map(name => name.replace(/^\//, ''));
  for (const name of entries) {
    assert(!name.split('/').includes('..'), 'Invalid archive path');
    const allowed = ['package.json', 'main.cjs', 'preload.cjs', 'dist', 'dist/browser', 'dist/3rdpartylicenses.txt'].includes(name) ||
      /^dist\/browser\/[a-zA-Z0-9._/-]+\.(?:html|js|css|woff2?|ttf|svg|png|ico)$/.test(name);
    assert(allowed, 'Unexpected production asset: ' + name);
    assert(!/(?:acceptance|capture|prototype|devtools|\.map$)/i.test(name), 'Development asset: ' + name);
  }
  for (const name of ['main.cjs', 'preload.cjs', 'dist/browser/index.html', 'dist/3rdpartylicenses.txt']) assert(entries.includes(name), 'Missing asset: ' + name);
  const manifest = JSON.parse(asar.extractFile(archive, 'package.json').toString());
  assert.equal(manifest.main, 'main.cjs');
  assert.equal(manifest.name, 'syncjetty-workspace');
  for (const key of ['dependencies', 'devDependencies', 'scripts', 'config']) assert(!(key in manifest), 'Shipped build metadata: ' + key);
  const html = asar.extractFile(archive, 'dist/browser/index.html').toString();
  assert(html.includes('Content-Security-Policy') && html.includes("connect-src 'none'"), 'Renderer must deny network access');
  for (const match of html.matchAll(/(?:src|href)=["']([^"']+)["']/g)) assert(!/^(?:[a-z]+:|\/\/)/i.test(match[1]), 'Remote renderer resource: ' + match[1]);
  const wire = await getCurrentFuseWire(executable);
  for (const fuse of [FuseV1Options.RunAsNode, FuseV1Options.EnableNodeOptionsEnvironmentVariable, FuseV1Options.EnableNodeCliInspectArguments]) assert.equal(wire[fuse], FuseState.DISABLE, 'Unsafe Electron fuse: ' + fuse);
  assert.equal(wire[FuseV1Options.OnlyLoadAppFromAsar], FuseState.ENABLE);
  console.log('Verified private production bundle: ' + bundle);
}
verify(process.argv[2]).catch(error => { console.error(error.message); process.exitCode = 1; });
