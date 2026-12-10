'use strict';
const path = require('node:path');
const fs = require('node:fs/promises');
const { spawnSync } = require('node:child_process');
const { FusesPlugin } = require('@electron-forge/plugin-fuses');
const { FuseV1Options, FuseVersion } = require('@electron/fuses');
const manifest = require('./package.json');
const output = process.env.SYNCJETTY_GRAPHICAL_OUTPUT || path.join(__dirname, 'out');
if (!path.isAbsolute(output)) throw new Error('SYNCJETTY_GRAPHICAL_OUTPUT must be absolute');

// Angular bundles every renderer dependency. The host uses only Electron and
// Node builtins: never copy pnpm's dependency tree into the shipped application.
function include(candidate) {
  const name = candidate.replaceAll('\\', '/').replace(/^\//, '');
  return !name || ['package.json', 'main.cjs', 'preload.cjs', 'dist', 'dist/browser', 'dist/3rdpartylicenses.txt'].includes(name) || name.startsWith('dist/browser/');
}
module.exports = {
  outDir: output,
  packagerConfig: {
    name: 'syncjetty-workspace',
    executableName: 'syncjetty-workspace',
    asar: true,
    prune: false,
    ignore: candidate => !include(candidate),
  },
  makers: [],
  publishers: [],
  plugins: [new FusesPlugin({
    version: FuseVersion.V1,
    [FuseV1Options.RunAsNode]: false,
    [FuseV1Options.EnableNodeOptionsEnvironmentVariable]: false,
    [FuseV1Options.EnableNodeCliInspectArguments]: false,
    [FuseV1Options.OnlyLoadAppFromAsar]: true,
  })],
  hooks: {
    prePackage: async (_config, platform, arch) => {
      if (platform !== 'linux' || arch !== 'x64') throw new Error('Private packaging supports Linux x64 only');
      const built = spawnSync('pnpm', ['run', 'build'], { cwd: __dirname, stdio: 'inherit' });
      if (built.error) throw built.error;
      if (built.status !== 0) throw new Error('Production Angular build failed');
    },
    packageAfterCopy: async (_config, buildPath) => {
      await fs.writeFile(path.join(buildPath, 'package.json'), JSON.stringify({
        name: 'syncjetty-workspace', version: manifest.version, private: true,
        description: manifest.description, main: 'main.cjs',
      }, null, 2) + '\n');
    },
    postPackage: async (_config, { outputPaths }) => {
      for (const bundle of outputPaths) {
        const checked = spawnSync(process.execPath, [path.join(__dirname, 'verify-package.cjs'), bundle], { stdio: 'inherit' });
        if (checked.error) throw checked.error;
        if (checked.status !== 0) throw new Error('Production bundle verification failed');
      }
    },
  },
};
