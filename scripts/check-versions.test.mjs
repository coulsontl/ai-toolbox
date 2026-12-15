import test from 'node:test';
import assert from 'node:assert/strict';
import { mkdtemp, mkdir, readFile, rm, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';

import { findVersionMismatches } from './check-versions.mjs';
import { writeCrateVersion, writeTauriVersion } from './set-tauri-version.mjs';
import { VERSION_SYNC_TARGETS } from './sync-tauri-version.mjs';

const STABLE_VERSION = '1.2.6';
const BETA_VERSION = '1.2.5-beta.261130c';

async function writeFixture(root, overrides) {
  await mkdir(path.join(root, 'tauri', 'crates', 'server'), { recursive: true });
  await mkdir(path.join(root, 'tauri', 'crates', 'rpc-macros'), { recursive: true });
  await mkdir(path.join(root, 'cli'), { recursive: true });
  const versions = {
    packageJson: STABLE_VERSION,
    tauriConfig: BETA_VERSION,
    tauriCargo: BETA_VERSION,
    tauriLock: BETA_VERSION,
    serverCargo: BETA_VERSION,
    serverLock: BETA_VERSION,
    rpcMacrosCargo: BETA_VERSION,
    rpcMacrosLock: BETA_VERSION,
    cliCargo: BETA_VERSION,
    cliLock: BETA_VERSION,
    ...overrides,
  };

  await writeFile(
    path.join(root, 'package.json'),
    `${JSON.stringify({ version: versions.packageJson }, null, 2)}\n`,
  );
  await writeFile(
    path.join(root, 'tauri', 'tauri.conf.json'),
    `${JSON.stringify({ version: versions.tauriConfig }, null, 2)}\n`,
  );
  await writeFile(
    path.join(root, 'tauri', 'Cargo.toml'),
    `[package]\nname = "ai-toolbox"\nversion = "${versions.tauriCargo}"\n`,
  );
  await writeFile(
    path.join(root, 'tauri', 'crates', 'server', 'Cargo.toml'),
    `[package]\nname = "ai-toolbox-server"\nversion = "${versions.serverCargo}"\n`,
  );
  await writeFile(
    path.join(root, 'tauri', 'crates', 'rpc-macros', 'Cargo.toml'),
    `[package]\nname = "ai-toolbox-rpc-macros"\nversion = "${versions.rpcMacrosCargo}"\n`,
  );
  await writeFile(
    path.join(root, 'tauri', 'Cargo.lock'),
    [
      'version = 4',
      '',
      '[[package]]',
      'name = "unrelated-dependency"',
      'version = "9.9.9"',
      '',
      '[[package]]',
      'name = "ai-toolbox"',
      `version = "${versions.tauriLock}"`,
      '',
      '[[package]]',
      'name = "ai-toolbox-server"',
      `version = "${versions.serverLock}"`,
      '',
      '[[package]]',
      'name = "ai-toolbox-rpc-macros"',
      `version = "${versions.rpcMacrosLock}"`,
      '',
    ].join('\n'),
  );
  await writeFile(
    path.join(root, 'cli', 'Cargo.toml'),
    `[package]\nname = "aitoolbox"\nversion = "${versions.cliCargo}"\n`,
  );
  await writeFile(
    path.join(root, 'cli', 'Cargo.lock'),
    [
      'version = 4',
      '',
      '[[package]]',
      'name = "unrelated-dependency"',
      'version = "9.9.9"',
      '',
      '[[package]]',
      'name = "aitoolbox"',
      `version = "${versions.cliLock}"`,
      '',
    ].join('\n'),
  );
}

async function makeFixture(t, overrides = {}) {
  const root = await mkdtemp(path.join(os.tmpdir(), 'aitb-check-versions-'));
  t.after(() => rm(root, { recursive: true, force: true }));
  await writeFixture(root, overrides);
  return root;
}

test('accepts all manifests carrying the injected version', async (t) => {
  const root = await makeFixture(t);

  assert.deepEqual(await findVersionMismatches(root, BETA_VERSION), []);
});

test('reports every manifest that missed the injected version', async (t) => {
  const root = await makeFixture(t, {
    tauriCargo: '1.2.4',
    cliLock: '1.2.4',
  });

  const mismatches = await findVersionMismatches(root, BETA_VERSION);

  assert.deepEqual(
    mismatches.map(({ file }) => file).sort(),
    ['cli/Cargo.lock', 'tauri/Cargo.toml'],
  );
  assert.deepEqual(
    mismatches.map(({ expected, actual }) => ({ expected, actual })),
    [
      { expected: BETA_VERSION, actual: '1.2.4' },
      { expected: BETA_VERSION, actual: '1.2.4' },
    ],
  );
});

test('ignores package.json when it stays on the stable version during beta injection', async (t) => {
  const root = await makeFixture(t, {
    packageJson: STABLE_VERSION,
  });

  assert.deepEqual(await findVersionMismatches(root, BETA_VERSION), []);
});

test('set-tauri-version beta injection leaves no version mismatches', async (t) => {
  const root = await makeFixture(t, {
    packageJson: STABLE_VERSION,
    tauriConfig: STABLE_VERSION,
    tauriCargo: STABLE_VERSION,
    tauriLock: STABLE_VERSION,
    serverCargo: STABLE_VERSION,
    serverLock: STABLE_VERSION,
    rpcMacrosCargo: STABLE_VERSION,
    rpcMacrosLock: STABLE_VERSION,
    cliCargo: STABLE_VERSION,
    cliLock: STABLE_VERSION,
  });
  const nextBetaVersion = '1.2.7-beta.1';

  await writeTauriVersion(path.join(root, 'tauri', 'tauri.conf.json'), nextBetaVersion);
  for (const target of VERSION_SYNC_TARGETS) {
    await writeCrateVersion(
      path.join(root, target.manifestPath),
      path.join(root, target.lockPath),
      target.packageName,
      nextBetaVersion,
    );
  }

  assert.equal(
    JSON.parse(await readFile(path.join(root, 'package.json'), 'utf8')).version,
    STABLE_VERSION,
  );
  assert.deepEqual(await findVersionMismatches(root, nextBetaVersion), []);
});

test('reports server and rpc-macros manifests and lock entries', async (t) => {
  const root = await makeFixture(t, {
    serverCargo: '1.2.4',
    serverLock: '1.2.4',
    rpcMacrosCargo: '0.1.0',
    rpcMacrosLock: '0.1.0',
  });

  const mismatches = await findVersionMismatches(root, BETA_VERSION);

  assert.deepEqual(
    mismatches.map(({ file }) => file).sort(),
    [
      'tauri/Cargo.lock (ai-toolbox-rpc-macros)',
      'tauri/Cargo.lock (ai-toolbox-server)',
      'tauri/crates/rpc-macros/Cargo.toml',
      'tauri/crates/server/Cargo.toml',
    ],
  );
});
