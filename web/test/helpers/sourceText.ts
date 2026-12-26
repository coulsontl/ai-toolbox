/// <reference types="node" />

import assert from 'node:assert/strict';
import { readdirSync, readFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const REPO_ROOT = fileURLToPath(new URL('../../..', import.meta.url));

/** Read a repository file as LF-normalized UTF-8 text. */
export function readRepoFile(relativePath: string): string {
  return readFileSync(path.resolve(REPO_ROOT, relativePath), 'utf8').replace(/\r\n/g, '\n');
}

export const escapeRegExp = (value: string): string =>
  value.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');

/** Extract the first top-level CSS block whose selector starts a line. */
export function extractCssBlock(css: string, selector: string): string {
  const match = new RegExp(`^${escapeRegExp(selector)}\\s*\\{`, 'm').exec(css);
  assert.ok(match, `Missing CSS block: ${selector}`);
  const blockStart = match.index;
  const braceStart = css.indexOf('{', blockStart);
  let depth = 0;
  for (let index = braceStart; index < css.length; index += 1) {
    if (css[index] === '{') {
      depth += 1;
    } else if (css[index] === '}') {
      depth -= 1;
      if (depth === 0) {
        return css.slice(blockStart, index + 1);
      }
    }
  }
  throw new Error(`Unclosed CSS block: ${selector}`);
}

/** Slice between two markers, failing loudly when either one is missing. */
export function sliceBetween(source: string, startMarker: string, endMarker: string): string {
  const startIndex = source.indexOf(startMarker);
  assert.notEqual(startIndex, -1, `Missing source marker: ${startMarker}`);
  const endIndex = source.indexOf(endMarker, startIndex + startMarker.length);
  assert.notEqual(endIndex, -1, `Missing source marker: ${endMarker}`);
  return source.slice(startIndex, endIndex);
}

/** Recursively collect files whose name ends with one of the given extensions. */
export function listFilesRecursive(
  directoryPath: string,
  extensions: readonly string[],
): string[] {
  const files: string[] = [];
  for (const entry of readdirSync(directoryPath, { withFileTypes: true })) {
    const entryPath = path.join(directoryPath, entry.name);
    if (entry.isDirectory()) {
      files.push(...listFilesRecursive(entryPath, extensions));
    } else if (
      entry.isFile()
      && extensions.some((extension) => entry.name.endsWith(extension))
    ) {
      files.push(entryPath);
    }
  }
  return files;
}
