/**
 * Guards the "no Ant Design `<Alert>` inside modals" rule.
 *
 * Ant Design's `<Alert>` switches to a 24px icon and oversized padding whenever
 * `description` is provided, and even its single-line layout is bulky inside
 * desktop configuration modals. Every modal (and every sub-component rendered
 * inside a modal) must use the self-drawn compact `InlineNotice` component
 * (`web/components/common/InlineNotice`) instead.
 *
 * Scope checked:
 * 1. Dedicated modal/dialog files (`*Modal*.tsx`, `*Dialog*.tsx`, `modals/**`,
 *    `dialogs/**`) — every antd `<Alert>` anywhere in the file is forbidden.
 * 2. Non-modal files that render inline `<Modal>...</Modal>` blocks — any antd
 *    `<Alert>` inside a `<Modal>...</Modal>` subtree is forbidden.
 * 3. Direct component imports of modal/dialog files (e.g. shared form sections
 *    embedded inside modals) — any antd `<Alert>` inside them is forbidden.
 */
import { existsSync } from 'node:fs';
import { readdir, readFile } from 'node:fs/promises';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const webRoot = fileURLToPath(new URL('../web', import.meta.url));
const SKIPPED_DIRECTORIES = new Set(['node_modules', '__tests__', 'test', 'fixtures']);

const isModalFilePath = (relativePosixPath) =>
  /(?:Modal|Dialog)(?:\/index)?\.tsx$/i.test(relativePosixPath)
  || /(?:^|\/)(?:modals|dialogs)\//.test(relativePosixPath);

async function collectTsxFiles(directory) {
  const entries = await readdir(directory, { withFileTypes: true });
  const found = [];
  for (const entry of entries) {
    if (entry.isDirectory()) {
      if (SKIPPED_DIRECTORIES.has(entry.name)) {
        continue;
      }
      found.push(...(await collectTsxFiles(path.join(directory, entry.name))));
      continue;
    }
    if (entry.isFile() && entry.name.endsWith('.tsx')) {
      found.push(path.join(directory, entry.name));
    }
  }
  return found;
}

/** Strip line and block comments while preserving line numbers. */
function stripComments(source) {
  return source
    .replace(/\/\*[\s\S]*?\*\//g, (match) => match.replace(/[^\n]/g, ' '))
    .replace(/\/\/[^\n]*/g, '');
}

/** Whether the file imports `Alert` from `antd` or the `@/ui` gateway. */
function importsAntdAlert(cleanedSource) {
  const importRegex = /import\s*\{([^}]+)\}\s*from\s*['"](?:antd|@\/ui)['"]/g;
  let match;
  while ((match = importRegex.exec(cleanedSource)) !== null) {
    const specifiers = match[1].split(',').map((item) => item.trim());
    for (const specifier of specifiers) {
      if (/^Alert(?:\s+as\s+\w+)?$/.test(specifier)) {
        return true;
      }
    }
  }
  return false;
}

/** Resolve relative or `@/` component import to an existing `.tsx` file under `web/`. */
function resolveLocalTsxImport(importerFile, specifier) {
  let base;
  if (specifier.startsWith('@/')) {
    base = path.join(webRoot, specifier.slice(2));
  } else if (specifier.startsWith('.')) {
    base = path.resolve(path.dirname(importerFile), specifier);
  } else {
    return null;
  }

  const candidates = [
    base,
    `${base}.tsx`,
    path.join(base, 'index.tsx'),
  ];
  for (const candidate of candidates) {
    if (candidate.endsWith('.tsx') && existsSync(candidate)) {
      return path.normalize(candidate);
    }
  }
  return null;
}

/** Return line numbers of every `<Alert` occurrence in `cleanedSource`. */
function findAllAlertLines(cleanedSource) {
  const lines = cleanedSource.split('\n');
  const hits = [];
  for (let i = 0; i < lines.length; i += 1) {
    if (/<Alert\b/.test(lines[i])) {
      hits.push(i + 1);
    }
  }
  return hits;
}

/** Return line numbers of `<Alert` occurrences nested inside `<Modal>...</Modal>`. */
function findInlineModalAlertLines(cleanedSource) {
  const lines = cleanedSource.split('\n');
  const hits = [];
  let modalDepth = 0;
  for (let i = 0; i < lines.length; i += 1) {
    const line = lines[i];
    // Count opening `<Modal` tags that are not self-closing on the same line.
    const opens = (line.match(/<Modal\b(?![^>]*\/>)/g) ?? []).length;
    const closes = (line.match(/<\/Modal>/g) ?? []).length;
    if (opens > 0) {
      modalDepth += opens;
    }
    if (modalDepth > 0 && /<Alert\b/.test(line)) {
      hits.push(i + 1);
    }
    if (closes > 0) {
      modalDepth = Math.max(0, modalDepth - closes);
    }
  }
  return hits;
}

const files = (await collectTsxFiles(webRoot)).sort();
const fileSourceMap = new Map();
for (const file of files) {
  fileSourceMap.set(path.normalize(file), await readFile(file, 'utf8'));
}

// Collect sub-components directly imported by modal/dialog files.
const modalImportedComponents = new Map();
const importFromRegex = /import\s+[\s\S]*?\s+from\s+['"]([^'"]+)['"]/g;
for (const file of files) {
  const relative = path.relative(webRoot, file).split(path.sep).join('/');
  if (!isModalFilePath(relative)) {
    continue;
  }
  const cleaned = stripComments(fileSourceMap.get(path.normalize(file)));
  let match;
  importFromRegex.lastIndex = 0;
  while ((match = importFromRegex.exec(cleaned)) !== null) {
    const target = resolveLocalTsxImport(file, match[1]);
    if (!target || target === path.normalize(file)) {
      continue;
    }
    const targetRelative = path.relative(webRoot, target).split(path.sep).join('/');
    if (isModalFilePath(targetRelative)) {
      continue;
    }
    if (!modalImportedComponents.has(target)) {
      modalImportedComponents.set(target, new Set());
    }
    modalImportedComponents.get(target).add(relative);
  }
}

const violations = [];
let scannedModalFiles = 0;

for (const file of files) {
  const normalized = path.normalize(file);
  const relative = path.relative(webRoot, file).split(path.sep).join('/');
  const cleaned = stripComments(fileSourceMap.get(normalized));
  const isModalFile = isModalFilePath(relative);
  const embeddedBy = modalImportedComponents.get(normalized);
  const hasInlineModal = /<Modal\b/.test(cleaned);

  if (isModalFile || embeddedBy || hasInlineModal) {
    scannedModalFiles += 1;
  } else {
    continue;
  }

  if (!importsAntdAlert(cleaned)) {
    continue;
  }

  if (isModalFile) {
    const lines = findAllAlertLines(cleaned);
    if (lines.length > 0) {
      violations.push({
        file: relative,
        reason: 'modal file uses antd <Alert>',
        lines,
      });
    }
    continue;
  }

  if (embeddedBy) {
    const lines = findAllAlertLines(cleaned);
    if (lines.length > 0) {
      const owners = [...embeddedBy].sort().join(', ');
      violations.push({
        file: relative,
        reason: `component embedded in modal (${owners}) uses antd <Alert>`,
        lines,
      });
    }
    continue;
  }

  if (hasInlineModal) {
    const lines = findInlineModalAlertLines(cleaned);
    if (lines.length > 0) {
      violations.push({
        file: relative,
        reason: 'inline <Modal> block uses antd <Alert>',
        lines,
      });
    }
  }
}

if (violations.length > 0) {
  console.error(
    'Modal Alert check failed. Ant Design <Alert> is forbidden inside modals; use `web/components/common/InlineNotice` instead:\n',
  );
  for (const item of violations) {
    console.error(`  - web/${item.file} (${item.reason}): ${item.lines.map((l) => `L${l}`).join(', ')}`);
  }
  process.exit(1);
}

console.log(`Modal Alert check passed (${scannedModalFiles} modal/embedded files scanned, 0 violations).`);
