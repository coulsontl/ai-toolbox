#!/usr/bin/env node
/**
 * Writes the given semver string into tauri/tauri.conf.json's `version`, the
 * same version into every Cargo crate that reports the app version:
 * the desktop crate (`tauri/Cargo.toml` + `tauri/Cargo.lock`), the headless
 * server crate (`tauri/crates/server/Cargo.toml` + its lock entry), the
 * internal proc-macro crate (`tauri/crates/rpc-macros/Cargo.toml` + its lock
 * entry) and the `aitoolbox` CLI crate (`cli/Cargo.toml` + `cli/Cargo.lock`) so
 * the executable, `app.getVersion()`, `ai-toolbox-server` health/log version
 * and the bundled CLI all report the app version.
 *
 * Used by the release workflow to inject the rolling beta version right
 * before building, so `env!("CARGO_PKG_VERSION")`, `app.getVersion()`,
 * `aitoolbox --version` and the generated `latest.json` all carry it. The
 * committed files always keep the stable version; the injection never lands
 * in the repository.
 *
 * Usage: node scripts/set-tauri-version.mjs 1.2.1-beta.261024a
 */

import { readFile, writeFile } from 'node:fs/promises';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

import {
  VERSION_SYNC_TARGETS,
  updateCargoLockVersion,
  updateCargoTomlVersion,
} from './sync-tauri-version.mjs';

const repositoryRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const configPath = path.join(repositoryRoot, 'tauri', 'tauri.conf.json');

const SEMVER_PATTERN = /^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?$/;

export async function writeTauriVersion(configPath_, version) {
  if (!SEMVER_PATTERN.test(version)) {
    throw new Error(`Not a valid semver version: ${version}`);
  }
  const raw = await readFile(configPath_, 'utf8');
  const config = JSON.parse(raw);
  const previous = config.version;
  config.version = version;
  await writeFile(configPath_, `${JSON.stringify(config, null, 2)}\n`, 'utf8');
  return { previous, version };
}

/** Updates `[package].version` and the matching lockfile package entry. */
export async function writeCrateVersion(cargoTomlPath, cargoLockPath, packageName, version) {
  if (!SEMVER_PATTERN.test(version)) {
    throw new Error(`Not a valid semver version: ${version}`);
  }
  const cargoTomlContent = await readFile(cargoTomlPath, 'utf8');
  const cargoTomlUpdate = updateCargoTomlVersion(cargoTomlContent, version);
  if (cargoTomlUpdate.changed) {
    await writeFile(cargoTomlPath, cargoTomlUpdate.content, 'utf8');
  }

  const cargoLockContent = await readFile(cargoLockPath, 'utf8');
  const cargoLockUpdate = updateCargoLockVersion(cargoLockContent, version, packageName);
  if (cargoLockUpdate.changed) {
    await writeFile(cargoLockPath, cargoLockUpdate.content, 'utf8');
  }

  return {
    previous: cargoTomlUpdate.previousVersion,
    cargoTomlChanged: cargoTomlUpdate.changed,
    cargoLockChanged: cargoLockUpdate.changed,
  };
}

async function main() {
  const version = process.argv[2];
  if (!version) {
    console.error('Usage: node scripts/set-tauri-version.mjs <semver>');
    process.exit(1);
  }
  const { previous } = await writeTauriVersion(configPath, version);
  console.log(`tauri.conf.json version: ${previous} -> ${version}`);
  for (const target of VERSION_SYNC_TARGETS) {
    const manifestPath = path.join(repositoryRoot, target.manifestPath);
    const lockPath = path.join(repositoryRoot, target.lockPath);
    await writeCrateVersion(manifestPath, lockPath, target.packageName, version);
    console.log(`${target.manifestPath} + ${target.lockPath} (${target.packageName}) version: ${version}`);
  }
}

if (process.argv[1] && process.argv[1].endsWith('set-tauri-version.mjs')) {
  await main();
}
