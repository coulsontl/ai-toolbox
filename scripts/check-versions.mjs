#!/usr/bin/env node
/**
 * Verifies that the rolling beta version reached every manifest the build
 * consumes: tauri.conf.json, the Cargo manifests + lockfile entries for the
 * desktop crate (`tauri/Cargo.toml`), the headless server crate
 * (`tauri/crates/server/Cargo.toml`), the proc-macro crate
 * (`tauri/crates/rpc-macros/Cargo.toml`) and the `aitoolbox` CLI crate
 * (`cli/Cargo.toml` + `cli/Cargo.lock`).
 *
 * `package.json` is intentionally not checked here: rolling beta injection
 * (`scripts/set-tauri-version.mjs`) leaves `package.json` on the stable version,
 * while PR CI passes `package.json`'s version as the expected value to keep
 * the stable manifests in sync.
 *
 * The release workflow injects the version right before building. A file
 * missed by that injection ships a binary whose logs disagree with
 * `app.getVersion()` and `latest.json`; checking here turns that silent drift
 * into a failed build.
 *
 * Usage: node scripts/check-versions.mjs <expected-version>
 */

import { readFile } from 'node:fs/promises';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const repositoryRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');

/** Reads `[package].version` from a Cargo manifest. */
export function readCargoTomlVersion(content) {
  let insidePackage = false;
  for (const line of content.split(/\r?\n/)) {
    const sectionMatch = line.match(/^\s*\[([^\]]+)\]\s*$/);
    if (sectionMatch) {
      insidePackage = sectionMatch[1] === 'package';
      continue;
    }
    if (!insidePackage) {
      continue;
    }
    const versionMatch = line.match(/^\s*version\s*=\s*"([^"]+)"/);
    if (versionMatch) {
      return versionMatch[1];
    }
  }
  return null;
}

/** Reads the version of one `[[package]]` block from a Cargo lockfile. */
export function readCargoLockVersion(content, packageName) {
  let insidePackage = false;
  let currentPackageName = '';
  for (const line of content.split(/\r?\n/)) {
    if (/^\s*\[\[package\]\]\s*$/.test(line)) {
      insidePackage = true;
      currentPackageName = '';
      continue;
    }
    if (!insidePackage) {
      continue;
    }
    const nameMatch = line.match(/^\s*name\s*=\s*"([^"]+)"/);
    if (nameMatch) {
      currentPackageName = nameMatch[1];
      continue;
    }
    if (currentPackageName !== packageName) {
      continue;
    }
    const versionMatch = line.match(/^\s*version\s*=\s*"([^"]+)"/);
    if (versionMatch) {
      return versionMatch[1];
    }
  }
  return null;
}

/** Collects the version each consumer of the injected version reports. */
export async function collectVersions(root) {
  const tauriConfig = JSON.parse(
    await readFile(path.join(root, 'tauri', 'tauri.conf.json'), 'utf8'),
  );
  const tauriLockContent = await readFile(path.join(root, 'tauri', 'Cargo.lock'), 'utf8');
  return {
    'tauri/tauri.conf.json': tauriConfig.version,
    'tauri/Cargo.toml': readCargoTomlVersion(
      await readFile(path.join(root, 'tauri', 'Cargo.toml'), 'utf8'),
    ),
    'tauri/Cargo.lock': readCargoLockVersion(tauriLockContent, 'ai-toolbox'),
    'tauri/crates/server/Cargo.toml': readCargoTomlVersion(
      await readFile(path.join(root, 'tauri', 'crates', 'server', 'Cargo.toml'), 'utf8'),
    ),
    'tauri/Cargo.lock (ai-toolbox-server)': readCargoLockVersion(
      tauriLockContent,
      'ai-toolbox-server',
    ),
    'tauri/crates/rpc-macros/Cargo.toml': readCargoTomlVersion(
      await readFile(path.join(root, 'tauri', 'crates', 'rpc-macros', 'Cargo.toml'), 'utf8'),
    ),
    'tauri/Cargo.lock (ai-toolbox-rpc-macros)': readCargoLockVersion(
      tauriLockContent,
      'ai-toolbox-rpc-macros',
    ),
    'cli/Cargo.toml': readCargoTomlVersion(
      await readFile(path.join(root, 'cli', 'Cargo.toml'), 'utf8'),
    ),
    'cli/Cargo.lock': readCargoLockVersion(
      await readFile(path.join(root, 'cli', 'Cargo.lock'), 'utf8'),
      'aitoolbox',
    ),
  };
}

/** Returns every manifest whose version differs from `expectedVersion`. */
export async function findVersionMismatches(root, expectedVersion) {
  const versions = await collectVersions(root);
  return Object.entries(versions)
    .filter(([, actual]) => actual !== expectedVersion)
    .map(([file, actual]) => ({ file, expected: expectedVersion, actual }));
}

async function main() {
  const expectedVersion = process.argv[2];
  if (!expectedVersion) {
    console.error('Usage: node scripts/check-versions.mjs <expected-version>');
    process.exit(1);
  }

  const mismatches = await findVersionMismatches(repositoryRoot, expectedVersion);
  if (mismatches.length > 0) {
    for (const { file, expected, actual } of mismatches) {
      console.error(`${file}: expected ${expected}, found ${actual ?? '<missing>'}`);
    }
    process.exit(1);
  }

  console.log(`Versions match ${expectedVersion}`);
}

if (process.argv[1] && process.argv[1].endsWith('check-versions.mjs')) {
  await main();
}
