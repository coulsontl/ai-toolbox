#!/usr/bin/env node
/**
 * Cross-platform build script for the Docker/Web frontend.
 *
 * Usage: node ./scripts/build-web.mjs [--out-dir <dir>]
 * Default outDir: dist-web. Runs `tsc --noEmit` first, then Vite with
 * VITE_RUNTIME=web so the web shim aliases in vite.config.ts take effect.
 */
import { spawnSync } from 'node:child_process';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const projectRoot = path.resolve(__dirname, '..');

const args = process.argv.slice(2);
let outDir = 'dist-web';
for (let i = 0; i < args.length; i += 1) {
  const arg = args[i];
  if (arg === '--out-dir' && args[i + 1]) {
    outDir = args[i + 1];
    i += 1;
  } else if (arg.startsWith('--out-dir=')) {
    outDir = arg.slice('--out-dir='.length);
  }
}

const env = {
  ...process.env,
  VITE_RUNTIME: 'web',
};

const run = (label, scriptPath, scriptArgs) => {
  console.log(`[build:web] ${label}`);
  const result = spawnSync(process.execPath, [scriptPath, ...scriptArgs], {
    cwd: projectRoot,
    env,
    stdio: 'inherit',
  });
  if (result.error) {
    console.error(`[build:web] ${label} failed:`, result.error);
    process.exit(1);
  }
  if (result.status !== 0) {
    process.exit(result.status ?? 1);
  }
};

const tscBin = path.join(projectRoot, 'node_modules', 'typescript', 'bin', 'tsc');
const viteBin = path.join(projectRoot, 'node_modules', 'vite', 'bin', 'vite.js');

run('TypeScript check', tscBin, ['--noEmit']);
run('Vite build', viteBin, ['build', '--outDir', outDir]);
