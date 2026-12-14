import { readFile, writeFile } from 'node:fs/promises';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const currentFilePath = fileURLToPath(import.meta.url);
const scriptsDirectory = path.dirname(currentFilePath);
const projectRoot = path.resolve(scriptsDirectory, '..');

/**
 * Every Cargo manifest that must report the app version, together with the
 * lockfile entry that has to move with it (`cargo build --locked` fails when a
 * workspace member's version and its Cargo.lock entry disagree).
 *
 * `ai-toolbox-server` exposes its `CARGO_PKG_VERSION` in logs and `/health`, so
 * it ships the same version as the desktop app; `ai-toolbox-rpc-macros` is an
 * internal workspace member and stays in lockstep for the same reason.
 */
export const VERSION_SYNC_TARGETS = [
  {
    packageName: 'ai-toolbox',
    manifestPath: 'tauri/Cargo.toml',
    lockPath: 'tauri/Cargo.lock',
  },
  {
    packageName: 'ai-toolbox-server',
    manifestPath: 'tauri/crates/server/Cargo.toml',
    lockPath: 'tauri/Cargo.lock',
  },
  {
    packageName: 'ai-toolbox-rpc-macros',
    manifestPath: 'tauri/crates/rpc-macros/Cargo.toml',
    lockPath: 'tauri/Cargo.lock',
  },
  {
    packageName: 'aitoolbox',
    manifestPath: 'cli/Cargo.toml',
    lockPath: 'cli/Cargo.lock',
  },
];

function detectLineEnding(fileContent) {
  return fileContent.includes('\r\n') ? '\r\n' : '\n';
}

function extractTrailingLineEndingSuffix(fileContent) {
  return fileContent.match(/(?:\r?\n)+$/)?.[0] ?? '';
}

function splitLines(fileContent) {
  const trailingLineEndingSuffix = extractTrailingLineEndingSuffix(fileContent);
  const contentWithoutTrailingLineEndings = trailingLineEndingSuffix
    ? fileContent.slice(0, -trailingLineEndingSuffix.length)
    : fileContent;

  if (contentWithoutTrailingLineEndings === '') {
    return [];
  }

  return contentWithoutTrailingLineEndings.split(/\r?\n/);
}

function joinLines(lines, lineEnding, trailingLineEndingSuffix) {
  const nextContent = lines.join(lineEnding);
  return `${nextContent}${trailingLineEndingSuffix}`;
}

export function updatePackageJsonVersion(packageJsonContent, tauriVersion) {
  const lineEnding = detectLineEnding(packageJsonContent);
  const trailingLineEndingSuffix = extractTrailingLineEndingSuffix(packageJsonContent);
  const lines = splitLines(packageJsonContent);

  for (let lineIndex = 0; lineIndex < lines.length; lineIndex += 1) {
    const versionMatch = lines[lineIndex].match(/^(\s*"version"\s*:\s*")([^"]+)(".*)$/);
    if (!versionMatch) {
      continue;
    }

    const originalVersion = versionMatch[2];
    if (originalVersion === tauriVersion) {
      return {
        changed: false,
        previousVersion: originalVersion,
        content: packageJsonContent,
      };
    }

    lines[lineIndex] = `${versionMatch[1]}${tauriVersion}${versionMatch[3]}`;
    return {
      changed: true,
      previousVersion: originalVersion,
      content: joinLines(lines, lineEnding, trailingLineEndingSuffix),
    };
  }

  throw new Error('Failed to locate version in package.json');
}

export function updateCargoTomlVersion(cargoTomlContent, tauriVersion) {
  const lineEnding = detectLineEnding(cargoTomlContent);
  const trailingLineEndingSuffix = extractTrailingLineEndingSuffix(cargoTomlContent);
  const lines = splitLines(cargoTomlContent);
  let currentSectionName = '';

  for (let lineIndex = 0; lineIndex < lines.length; lineIndex += 1) {
    const sectionMatch = lines[lineIndex].match(/^\s*\[([^\]]+)\]\s*$/);
    if (sectionMatch) {
      currentSectionName = sectionMatch[1];
      continue;
    }

    if (currentSectionName !== 'package') {
      continue;
    }

    const versionMatch = lines[lineIndex].match(/^(\s*version\s*=\s*")([^"]+)(".*)$/);
    if (!versionMatch) {
      continue;
    }

    const originalVersion = versionMatch[2];
    if (originalVersion === tauriVersion) {
      return {
        changed: false,
        previousVersion: originalVersion,
        content: cargoTomlContent,
      };
    }

    lines[lineIndex] = `${versionMatch[1]}${tauriVersion}${versionMatch[3]}`;
    return {
      changed: true,
      previousVersion: originalVersion,
      content: joinLines(lines, lineEnding, trailingLineEndingSuffix),
    };
  }

  throw new Error('Failed to locate [package].version in Cargo.toml');
}

export function updateCargoLockVersion(cargoLockContent, tauriVersion, packageName = 'ai-toolbox') {
  const lineEnding = detectLineEnding(cargoLockContent);
  const trailingLineEndingSuffix = extractTrailingLineEndingSuffix(cargoLockContent);
  const lines = splitLines(cargoLockContent);
  let isInsidePackageBlock = false;
  let currentPackageName = '';

  for (let lineIndex = 0; lineIndex < lines.length; lineIndex += 1) {
    const line = lines[lineIndex];

    if (/^\s*\[\[package\]\]\s*$/.test(line)) {
      isInsidePackageBlock = true;
      currentPackageName = '';
      continue;
    }

    if (!isInsidePackageBlock) {
      continue;
    }

    const nameMatch = line.match(/^(\s*name\s*=\s*")([^"]+)(".*)$/);
    if (nameMatch) {
      currentPackageName = nameMatch[2];
      continue;
    }

    if (currentPackageName !== packageName) {
      continue;
    }

    const versionMatch = line.match(/^(\s*version\s*=\s*")([^"]+)(".*)$/);
    if (!versionMatch) {
      continue;
    }

    const originalVersion = versionMatch[2];
    if (originalVersion === tauriVersion) {
      return {
        changed: false,
        previousVersion: originalVersion,
        content: cargoLockContent,
      };
    }

    lines[lineIndex] = `${versionMatch[1]}${tauriVersion}${versionMatch[3]}`;
    return {
      changed: true,
      previousVersion: originalVersion,
      content: joinLines(lines, lineEnding, trailingLineEndingSuffix),
    };
  }

  throw new Error(`Failed to locate ${packageName} version in the Cargo.lock`);
}

export async function syncVersionFromTauriConfig(root = projectRoot) {
  const configPath = path.join(root, 'tauri', 'tauri.conf.json');
  const tauriConfigContent = await readFile(configPath, 'utf8');
  const tauriConfig = JSON.parse(tauriConfigContent);
  const tauriVersion = tauriConfig.version;

  if (typeof tauriVersion !== 'string' || tauriVersion.trim() === '') {
    throw new Error('tauri.conf.json version is missing or invalid');
  }

  const packageJsonFile = path.join(root, 'package.json');
  const packageJsonContent = await readFile(packageJsonFile, 'utf8');
  const packageJsonUpdate = updatePackageJsonVersion(packageJsonContent, tauriVersion);
  let changedFileCount = 0;
  if (packageJsonUpdate.changed) {
    await writeFile(packageJsonFile, packageJsonUpdate.content, 'utf8');
    console.log(`Synced package.json version: ${packageJsonUpdate.previousVersion} -> ${tauriVersion}`);
    changedFileCount += 1;
  }

  for (const target of VERSION_SYNC_TARGETS) {
    const manifestFile = path.join(root, target.manifestPath);
    const manifestContent = await readFile(manifestFile, 'utf8');
    const manifestUpdate = updateCargoTomlVersion(manifestContent, tauriVersion);
    if (manifestUpdate.changed) {
      await writeFile(manifestFile, manifestUpdate.content, 'utf8');
      console.log(`Synced ${target.manifestPath} version: ${manifestUpdate.previousVersion} -> ${tauriVersion}`);
      changedFileCount += 1;
    }

    const lockFile = path.join(root, target.lockPath);
    const lockContent = await readFile(lockFile, 'utf8');
    const lockUpdate = updateCargoLockVersion(lockContent, tauriVersion, target.packageName);
    if (lockUpdate.changed) {
      await writeFile(lockFile, lockUpdate.content, 'utf8');
      console.log(
        `Synced ${target.lockPath} (${target.packageName}) version: ${lockUpdate.previousVersion} -> ${tauriVersion}`,
      );
      changedFileCount += 1;
    }
  }

  if (changedFileCount === 0) {
    console.log(`Versions already in sync: ${tauriVersion}`);
  }
}

const invokedScriptPath = process.argv[1] ? path.resolve(process.argv[1]) : null;

if (invokedScriptPath === currentFilePath) {
  syncVersionFromTauriConfig().catch((error) => {
    console.error(`Failed to sync Tauri version: ${error instanceof Error ? error.message : String(error)}`);
    process.exit(1);
  });
}
