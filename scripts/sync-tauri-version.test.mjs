import test from 'node:test';
import assert from 'node:assert/strict';

import {
  syncVersionFromTauriConfig,
  updateCargoLockVersion,
  updateCargoTomlVersion,
  updatePackageJsonVersion,
} from './sync-tauri-version.mjs';
import { writeCrateVersion } from './set-tauri-version.mjs';

test('updateCargoLockVersion keeps a single trailing newline unchanged', () => {
  const before = [
    '[[package]]',
    'name = "ai-toolbox"',
    'version = "0.7.6"',
    'dependencies = [',
    ' "anyhow",',
    ']',
    '',
  ].join('\n');

  const result = updateCargoLockVersion(before, '0.7.7');

  assert.equal(result.changed, true);
  assert.equal(result.previousVersion, '0.7.6');
  assert.equal(result.content, before.replace('0.7.6', '0.7.7'));
});

test('updateCargoTomlVersion preserves multiple trailing newlines exactly', () => {
  const before = '[package]\nname = "ai-toolbox"\nversion = "0.7.6"\n\n\n';

  const result = updateCargoTomlVersion(before, '0.7.7');

  assert.equal(result.changed, true);
  assert.equal(result.content, '[package]\nname = "ai-toolbox"\nversion = "0.7.7"\n\n\n');
});

test('updatePackageJsonVersion preserves missing trailing newline', () => {
  const before = '{\n  "name": "ai-toolbox",\n  "version": "0.7.6"\n}';

  const result = updatePackageJsonVersion(before, '0.7.7');

  assert.equal(result.changed, true);
  assert.equal(result.content, '{\n  "name": "ai-toolbox",\n  "version": "0.7.7"\n}');
});

test('updateCargoLockVersion can target the aitoolbox CLI package', () => {
  const before = [
    '[[package]]',
    'name = "ai-toolbox"',
    'version = "1.2.4"',
    '',
    '[[package]]',
    'name = "aitoolbox"',
    'version = "1.2.4"',
    '',
  ].join('\n');

  const result = updateCargoLockVersion(before, '1.2.5-beta.261128a', 'aitoolbox');

  assert.equal(result.changed, true);
  assert.equal(result.previousVersion, '1.2.4');
  assert.match(result.content, /name = "ai-toolbox"\nversion = "1\.2\.4"/);
  assert.match(result.content, /name = "aitoolbox"\nversion = "1\.2\.5-beta\.261128a"/);
});

test('writeCrateVersion updates both the manifest and its lockfile', async () => {
  const { mkdtemp, readFile, rm, writeFile } = await import('node:fs/promises');
  const { tmpdir } = await import('node:os');
  const path = await import('node:path');
  const directory = await mkdtemp(path.join(tmpdir(), 'crate-version-'));
  const manifestPath = path.join(directory, 'Cargo.toml');
  const lockPath = path.join(directory, 'Cargo.lock');
  await writeFile(
    manifestPath,
    '[package]\nname = "aitoolbox"\nversion = "1.2.4"\n',
    'utf8',
  );
  await writeFile(
    lockPath,
    '[[package]]\nname = "aitoolbox"\nversion = "1.2.4"\n',
    'utf8',
  );

  const result = await writeCrateVersion(
    manifestPath,
    lockPath,
    'aitoolbox',
    '1.2.5-beta.261128a',
  );

  assert.equal(result.cargoTomlChanged, true);
  assert.equal(result.cargoLockChanged, true);
  assert.match(await readFile(manifestPath, 'utf8'), /version = "1\.2\.5-beta\.261128a"/);
  assert.match(await readFile(lockPath, 'utf8'), /version = "1\.2\.5-beta\.261128a"/);
  await rm(directory, { recursive: true, force: true });
});

test('updateCargoLockVersion is a no-op when version is already synced', () => {
  const before = [
    '[[package]]',
    'name = "ai-toolbox"',
    'version = "0.7.7"',
    '',
  ].join('\n');

  const result = updateCargoLockVersion(before, '0.7.7');

  assert.equal(result.changed, false);
  assert.equal(result.previousVersion, '0.7.7');
  assert.equal(result.content, before);
});

test('syncVersionFromTauriConfig syncs workspace crates and lock entries', async () => {
  const { mkdir, mkdtemp, readFile, rm, writeFile } = await import('node:fs/promises');
  const { tmpdir } = await import('node:os');
  const path = await import('node:path');
  const root = await mkdtemp(path.join(tmpdir(), 'sync-tauri-version-'));
  const originalLog = console.log;

  try {
    await mkdir(path.join(root, 'tauri', 'crates', 'server'), { recursive: true });
    await mkdir(path.join(root, 'tauri', 'crates', 'rpc-macros'), { recursive: true });
    await mkdir(path.join(root, 'cli'), { recursive: true });
    await writeFile(
      path.join(root, 'tauri', 'tauri.conf.json'),
      `${JSON.stringify({ version: '1.2.6' }, null, 2)}\n`,
      'utf8',
    );
    await writeFile(
      path.join(root, 'package.json'),
      `${JSON.stringify({ name: 'ai-toolbox', version: '1.2.5' }, null, 2)}\n`,
      'utf8',
    );
    await writeFile(
      path.join(root, 'tauri', 'Cargo.toml'),
      '[package]\nname = "ai-toolbox"\nversion = "1.2.5"\n',
      'utf8',
    );
    await writeFile(
      path.join(root, 'tauri', 'crates', 'server', 'Cargo.toml'),
      '[package]\nname = "ai-toolbox-server"\nversion = "1.2.5"\n',
      'utf8',
    );
    await writeFile(
      path.join(root, 'tauri', 'crates', 'rpc-macros', 'Cargo.toml'),
      '[package]\nname = "ai-toolbox-rpc-macros"\nversion = "0.1.0"\n',
      'utf8',
    );
    await writeFile(
      path.join(root, 'tauri', 'Cargo.lock'),
      [
        '[[package]]',
        'name = "ai-toolbox"',
        'version = "1.2.5"',
        '',
        '[[package]]',
        'name = "ai-toolbox-server"',
        'version = "1.2.5"',
        '',
        '[[package]]',
        'name = "ai-toolbox-rpc-macros"',
        'version = "0.1.0"',
        '',
      ].join('\n'),
      'utf8',
    );
    await writeFile(
      path.join(root, 'cli', 'Cargo.toml'),
      '[package]\nname = "aitoolbox"\nversion = "1.2.5"\n',
      'utf8',
    );
    await writeFile(
      path.join(root, 'cli', 'Cargo.lock'),
      ['[[package]]', 'name = "aitoolbox"', 'version = "1.2.5"', ''].join('\n'),
      'utf8',
    );

    console.log = () => {};
    await syncVersionFromTauriConfig(root);

    assert.match(
      await readFile(path.join(root, 'package.json'), 'utf8'),
      /"version": "1\.2\.6"/,
    );
    for (const relativeManifest of [
      path.join('tauri', 'Cargo.toml'),
      path.join('tauri', 'crates', 'server', 'Cargo.toml'),
      path.join('tauri', 'crates', 'rpc-macros', 'Cargo.toml'),
      path.join('cli', 'Cargo.toml'),
    ]) {
      assert.match(
        await readFile(path.join(root, relativeManifest), 'utf8'),
        /version = "1\.2\.6"/,
        relativeManifest,
      );
    }
    const tauriLock = await readFile(path.join(root, 'tauri', 'Cargo.lock'), 'utf8');
    assert.match(tauriLock, /name = "ai-toolbox"\nversion = "1\.2\.6"/);
    assert.match(tauriLock, /name = "ai-toolbox-server"\nversion = "1\.2\.6"/);
    assert.match(tauriLock, /name = "ai-toolbox-rpc-macros"\nversion = "1\.2\.6"/);
    assert.match(
      await readFile(path.join(root, 'cli', 'Cargo.lock'), 'utf8'),
      /name = "aitoolbox"\nversion = "1\.2\.6"/,
    );
  } finally {
    console.log = originalLog;
    await rm(root, { recursive: true, force: true });
  }
});
