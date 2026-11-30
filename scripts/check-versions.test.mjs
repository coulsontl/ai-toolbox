import test from 'node:test';
import assert from 'node:assert/strict';
import { mkdtemp, mkdir, rm, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';

import { findVersionMismatches } from './check-versions.mjs';

const BETA_VERSION = '1.2.5-beta.261130c';

async function writeFixture(root, versions) {
  await mkdir(path.join(root, 'tauri'), { recursive: true });
  await mkdir(path.join(root, 'cli'), { recursive: true });

  await writeFile(
    path.join(root, 'tauri', 'tauri.conf.json'),
    `${JSON.stringify({ version: versions.tauriConfig }, null, 2)}\n`,
  );
  await writeFile(
    path.join(root, 'tauri', 'Cargo.toml'),
    `[package]\nname = "ai-toolbox"\nversion = "${versions.tauriCargo}"\n`,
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

async function makeFixture(t, versions) {
  const root = await mkdtemp(path.join(os.tmpdir(), 'aitb-check-versions-'));
  t.after(() => rm(root, { recursive: true, force: true }));
  await writeFixture(root, versions);
  return root;
}

test('accepts five manifests carrying the injected version', async (t) => {
  const root = await makeFixture(t, {
    tauriConfig: BETA_VERSION,
    tauriCargo: BETA_VERSION,
    tauriLock: BETA_VERSION,
    cliCargo: BETA_VERSION,
    cliLock: BETA_VERSION,
  });

  assert.deepEqual(await findVersionMismatches(root, BETA_VERSION), []);
});

test('reports every manifest that missed the injected version', async (t) => {
  const root = await makeFixture(t, {
    tauriConfig: BETA_VERSION,
    tauriCargo: '1.2.4',
    tauriLock: BETA_VERSION,
    cliCargo: BETA_VERSION,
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
