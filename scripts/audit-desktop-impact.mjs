/**
 * Audits the desktop impact of a branch's changes to existing files.
 *
 * The Docker/headless work migrates shared backend code from `tauri::*` to
 * `crate::host::*`, swaps `#[tauri::command]` for
 * `#[ai_toolbox_rpc_macros::command]`, renames tray refresh hooks, and adds
 * `#[cfg(feature = "desktop")]` gates. Those are mechanical and should not
 * change desktop behaviour. This script separates them from real logic edits:
 *
 * - mechanical-host-migration: every changed hunk is only one of the
 *   mechanical substitutions above, a cfg attribute change, or formatting.
 * - docs-or-tests-only: markdown/docs, test files, locale JSON, lock files, or
 *   source files whose hunks only touch comments or `#[cfg(test)]` modules.
 * - substantive-logic-change: anything else, split into `desktop-affected`
 *   (shared Rust backend/CLI/config that desktop builds or runs) and
 *   `web-or-server-only` (web UI, headless server crate, Docker/CI tooling).
 *
 * Only existing modified files (`M` in `git diff --name-status`) are audited;
 * brand-new files (`A`) are out of scope. The diff range is the branch's own
 * changes since the merge-base with `--base` (equivalent to `<base>...HEAD`),
 * so new upstream commits on the base ref are never reported as deletions.
 * Exit code is 0 whenever the audit completes (a report is informative, not a
 * pass/fail gate); it is non-zero only for invalid arguments or git failures.
 */
import { execFileSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const repoRoot = fileURLToPath(new URL('..', import.meta.url));

function parseArguments(argv) {
  let base = 'origin/main';
  let json = false;
  for (let index = 0; index < argv.length; index += 1) {
    const argument = argv[index];
    if (argument === '--base') {
      const value = argv[index + 1];
      if (!value || value.startsWith('--')) {
        throw new Error('--base requires a git ref');
      }
      base = value;
      index += 1;
    } else if (argument.startsWith('--base=')) {
      base = argument.slice('--base='.length);
      if (!base) throw new Error('--base requires a git ref');
    } else if (argument === '--json') {
      json = true;
    } else if (argument === '--help' || argument === '-h') {
      console.log('Usage: node scripts/audit-desktop-impact.mjs [--base <ref>] [--json]');
      process.exit(0);
    } else {
      throw new Error(`unknown argument: ${argument}`);
    }
  }
  return { base, json };
}

function runGit(args, options = {}) {
  return execFileSync('git', args, {
    cwd: repoRoot,
    encoding: 'utf8',
    maxBuffer: 128 * 1024 * 1024,
    ...options,
  });
}

function isDocsOrTestsPath(file) {
  const normalized = file.split(path.sep).join('/');
  if (/\.md$/i.test(normalized)) return true;
  if (normalized.startsWith('docs/')) return true;
  if (/(^|\/)(?:test|tests|__tests__)\//.test(normalized)) return true;
  if (/\.(?:test|spec)\.[cm]?[jt]sx?$/.test(normalized)) return true;
  if (/(^|\/)(?:[^/]*_)?tests?\.rs$/.test(normalized)) return true;
  if (/\.lock$/i.test(normalized) || /(^|\/)pnpm-lock\.yaml$/.test(normalized)) return true;
  if (/^web\/i18n\/locales\//.test(normalized)) return true;
  return false;
}

function classifyDomain(file) {
  if (
    file.startsWith('tauri/src/') ||
    file.startsWith('tauri/crates/rpc-macros/') ||
    file.startsWith('tauri/resources/') ||
    file.startsWith('cli/') ||
    file === 'tauri/Cargo.toml' ||
    file === 'tauri/build.rs'
  ) {
    return 'desktop-affected';
  }
  return 'web-or-server-only';
}

/** Masks Rust comments (and optionally strings), preserving offsets/newlines. */
function maskRust(source, maskStrings) {
  const out = source.split('');
  const length = source.length;
  const blank = (from, to) => {
    for (let i = from; i < to; i += 1) {
      if (out[i] !== '\n' && out[i] !== '\r') out[i] = ' ';
    }
  };
  const isIdentChar = ch => /[A-Za-z0-9_]/.test(ch);
  let i = 0;
  while (i < length) {
    const ch = source[i];
    const next = source[i + 1];
    if (ch === '/' && next === '/') {
      const start = i;
      i += 2;
      while (i < length && source[i] !== '\n') i += 1;
      blank(start, i);
      continue;
    }
    if (ch === '/' && next === '*') {
      const start = i;
      let depth = 0;
      while (i < length) {
        if (source[i] === '/' && source[i + 1] === '*') {
          depth += 1;
          i += 2;
        } else if (source[i] === '*' && source[i + 1] === '/') {
          depth -= 1;
          i += 2;
          if (depth === 0) break;
        } else {
          i += 1;
        }
      }
      blank(start, i);
      continue;
    }
    if (
      (ch === 'r' || (ch === 'b' && next === 'r')) &&
      (i === 0 || !isIdentChar(source[i - 1]))
    ) {
      let cursor = ch === 'b' ? i + 2 : i + 1;
      let hashes = 0;
      while (source[cursor] === '#') {
        hashes += 1;
        cursor += 1;
      }
      if (source[cursor] === '"') {
        const start = i;
        cursor += 1;
        const closing = `"${'#'.repeat(hashes)}`;
        const end = source.indexOf(closing, cursor);
        i = end === -1 ? length : end + closing.length;
        if (maskStrings) blank(start, i);
        continue;
      }
    }
    if (ch === '"') {
      const start = i;
      i += 1;
      while (i < length) {
        if (source[i] === '\\') {
          i += 2;
          continue;
        }
        if (source[i] === '"') {
          i += 1;
          break;
        }
        i += 1;
      }
      if (maskStrings) blank(start, i);
      continue;
    }
    if (ch === "'") {
      if (source[i + 1] === '\\') {
        const start = i;
        let cursor = i + 2;
        while (cursor < length && source[cursor] !== "'" && source[cursor] !== '\n') {
          cursor += 1;
        }
        if (source[cursor] === "'") {
          i = cursor + 1;
          if (maskStrings) blank(start, i);
          continue;
        }
      } else if (source[i + 2] === "'" && source[i + 1] !== '\n') {
        const start = i;
        i += 3;
        if (maskStrings) blank(start, i);
        continue;
      }
    }
    i += 1;
  }
  return out.join('');
}

function findMatchingDelimiter(masked, openIndex, openChar, closeChar) {
  let depth = 0;
  for (let i = openIndex; i < masked.length; i += 1) {
    if (masked[i] === openChar) depth += 1;
    else if (masked[i] === closeChar) {
      depth -= 1;
      if (depth === 0) return i;
    }
  }
  return -1;
}

function lineNumberAt(source, index) {
  let line = 1;
  for (let i = 0; i < index && i < source.length; i += 1) {
    if (source[i] === '\n') line += 1;
  }
  return line;
}

function isTestCfgExpression(rawExpression) {
  const expression = rawExpression.replace(/\s+/g, ' ').trim();
  if (expression === 'test') return true;
  if (!/^(?:all|any)\s*\(/.test(expression)) return false;
  if (/^not\s*\(/.test(expression)) return false;
  return /(?:^|[^\w])test(?=[^\w]|$)/.test(expression);
}

/** Line ranges (1-based, inclusive) covered by `#[cfg(test)]` items. */
function findTestLineRanges(source) {
  const commentFree = maskRust(source, false);
  const codeOnly = maskRust(source, true);
  const ranges = [];
  for (const match of commentFree.matchAll(/#\[\s*cfg\s*\(/g)) {
    if (codeOnly[match.index] !== '#') continue;
    if (ranges.some(([start, end]) => {
      const line = lineNumberAt(source, match.index);
      return line >= start && line <= end;
    })) {
      continue;
    }
    const close = findMatchingDelimiter(codeOnly, match.index + 1, '[', ']');
    if (close === -1) continue;
    const attrText = commentFree.slice(match.index, close + 1);
    const cfgMatch = attrText.match(/^#\[\s*cfg\s*\(([\s\S]*)\)\s*\]$/);
    if (!cfgMatch || !isTestCfgExpression(cfgMatch[1])) continue;

    let cursor = close + 1;
    while (cursor < codeOnly.length) {
      const ch = codeOnly[cursor];
      if (/\s/.test(ch)) {
        cursor += 1;
        continue;
      }
      if (ch === '#' && codeOnly[cursor + 1] === '[') {
        const nestedClose = findMatchingDelimiter(codeOnly, cursor + 1, '[', ']');
        if (nestedClose === -1) break;
        cursor = nestedClose + 1;
        continue;
      }
      break;
    }
    let parenDepth = 0;
    let bracketDepth = 0;
    let itemEnd = -1;
    while (cursor < codeOnly.length) {
      const ch = codeOnly[cursor];
      if (ch === '(') parenDepth += 1;
      else if (ch === ')') parenDepth -= 1;
      else if (ch === '[') bracketDepth += 1;
      else if (ch === ']') bracketDepth -= 1;
      else if (parenDepth === 0 && bracketDepth === 0) {
        if (ch === ';') {
          itemEnd = cursor + 1;
          break;
        }
        if (ch === '{') {
          const closeBrace = findMatchingDelimiter(codeOnly, cursor, '{', '}');
          if (closeBrace === -1) break;
          itemEnd = closeBrace + 1;
          break;
        }
      }
      cursor += 1;
    }
    if (itemEnd !== -1) {
      ranges.push([
        lineNumberAt(source, match.index),
        lineNumberAt(source, itemEnd - 1),
      ]);
    }
  }
  return ranges;
}

function lineInRanges(line, ranges) {
  return ranges.some(([start, end]) => line >= start && line <= end);
}

function isCommentOnly(lines) {
  return lines.every(line => {
    const trimmed = line.trim();
    if (!trimmed) return true;
    return (
      trimmed.startsWith('//') ||
      trimmed.startsWith('/*') ||
      trimmed.startsWith('*') ||
      trimmed.startsWith('*/')
    );
  });
}

/** Removes Rust `#[cfg(...)]` attributes (including multi-line ones). */
function stripCfgAttributes(text) {
  const out = text.split('');
  let i = 0;
  while (i < text.length) {
    if (text[i] === '#' && text[i + 1] === '[') {
      const head = text.slice(i).match(/^#\[\s*cfg\s*\(/);
      if (head) {
        const close = findMatchingDelimiter(text, i + 1, '[', ']');
        if (close !== -1) {
          for (let k = i; k <= close; k += 1) {
            if (out[k] !== '\n' && out[k] !== '\r') out[k] = ' ';
          }
          i = close + 1;
          continue;
        }
      }
    }
    i += 1;
  }
  return out.join('');
}

function normalizeMechanical(text) {
  let normalized = stripCfgAttributes(text);
  normalized = normalized.replace(
    /#\[\s*ai_toolbox_rpc_macros::command(?:\s*\([^)]*\))?\s*\]/g,
    '#[COMMAND]',
  );
  normalized = normalized.replace(
    /#\[\s*tauri::command(?:\s*\([^)]*\))?\s*\]/g,
    '#[COMMAND]',
  );
  normalized = normalized.replace(/\bcrate::tray::refresh_tray_menus\b/g, 'TRAY_REFRESH');
  normalized = normalized.replace(/\btray::refresh_tray_menus\b/g, 'TRAY_REFRESH');
  normalized = normalized.replace(/\bcrate::host::refresh_tray_menu\b/g, 'TRAY_REFRESH');
  normalized = normalized.replace(/\bhost::refresh_tray_menu\b/g, 'TRAY_REFRESH');
  normalized = normalized.replace(/\bcrate::host::/g, 'HOST::');
  normalized = normalized.replace(/\btauri::/g, 'HOST::');
  return normalized;
}

function tokenize(text) {
  return text.match(/[A-Za-z_][A-Za-z0-9_]*|\d+|[^\sA-Za-z0-9_]/g) ?? [];
}

function mechanicalTokensEqual(removedText, addedText) {
  const removedTokens = tokenize(normalizeMechanical(removedText)).sort().join('\u0001');
  const addedTokens = tokenize(normalizeMechanical(addedText)).sort().join('\u0001');
  return removedTokens === addedTokens;
}

function parseHunks(diffText) {
  const hunks = [];
  let current = null;
  for (const line of diffText.split('\n')) {
    const header = line.match(/^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@/);
    if (header) {
      current = {
        oldStart: Number(header[1]),
        newStart: Number(header[3]),
        removed: [],
        added: [],
      };
      hunks.push(current);
      continue;
    }
    if (!current) continue;
    if (line.startsWith('\\')) continue; // "\ No newline at end of file"
    if (line.startsWith('-')) {
      current.removed.push(line.slice(1));
    } else if (line.startsWith('+')) {
      current.added.push(line.slice(1));
    }
  }
  return hunks;
}

function testLineRangesAtBase(base, file) {
  if (!file.endsWith('.rs')) return [];
  try {
    const source = runGit(['show', `${base}:${file}`]);
    return findTestLineRanges(source);
  } catch {
    return [];
  }
}

function readCurrentTestRanges(file) {
  if (!file.endsWith('.rs')) return [];
  try {
    const source = readFileSync(path.join(repoRoot, file), 'utf8');
    return findTestLineRanges(source);
  } catch {
    return [];
  }
}

function classifyFile(mergeBase, file) {
  if (isDocsOrTestsPath(file)) {
    return { category: 'docs-or-tests-only', reason: 'path', additions: null, deletions: null, substantiveHunks: 0 };
  }
  const diffText = runGit([
    'diff',
    '--unified=0',
    '--no-color',
    '--no-ext-diff',
    `${mergeBase}..HEAD`,
    '--',
    file,
  ]);
  const hunks = parseHunks(diffText);
  const oldTestRanges = testLineRangesAtBase(mergeBase, file);
  const newTestRanges = readCurrentTestRanges(file);

  let additions = 0;
  let deletions = 0;
  const categories = [];
  for (const hunk of hunks) {
    additions += hunk.added.length;
    deletions += hunk.removed.length;
    const allLines = [...hunk.removed, ...hunk.added];
    if (allLines.every(line => line.trim() === '')) {
      categories.push('formatting');
      continue;
    }
    if (isCommentOnly(allLines)) {
      categories.push('comment');
      continue;
    }
    const removedInTests =
      hunk.removed.length === 0 ||
      hunk.removed.every((_, index) =>
        lineInRanges(hunk.oldStart + index, oldTestRanges),
      );
    const addedInTests =
      hunk.added.length === 0 ||
      hunk.added.every((_, index) => lineInRanges(hunk.newStart + index, newTestRanges));
    if (removedInTests && addedInTests) {
      categories.push('test');
      continue;
    }
    if (
      mechanicalTokensEqual(hunk.removed.join('\n'), hunk.added.join('\n'))
    ) {
      categories.push('mechanical');
      continue;
    }
    categories.push('substantive');
  }

  const substantiveHunks = categories.filter(category => category === 'substantive').length;
  if (substantiveHunks > 0) {
    return {
      category: 'substantive-logic-change',
      domain: classifyDomain(file),
      additions,
      deletions,
      substantiveHunks,
      mechanicalHunks: categories.filter(category => category === 'mechanical').length,
      testHunks: categories.filter(category => category === 'test').length,
    };
  }
  if (categories.includes('mechanical')) {
    return {
      category: 'mechanical-host-migration',
      additions,
      deletions,
      substantiveHunks: 0,
    };
  }
  return {
    category: 'docs-or-tests-only',
    reason: categories.length === 0 ? 'empty' : 'comments-or-tests',
    additions,
    deletions,
    substantiveHunks: 0,
  };
}

const { base, json } = parseArguments(process.argv.slice(2));
const headCommit = runGit(['rev-parse', '--short', 'HEAD']).trim();
const mergeBase = runGit(['merge-base', base, 'HEAD']).trim();
const mergeBaseShort = runGit(['rev-parse', '--short', mergeBase]).trim();
const statusOutput = runGit([
  'diff',
  '--name-status',
  '-z',
  '--diff-filter=M',
  `${mergeBase}..HEAD`,
]);
const tokens = statusOutput.split('\0').filter(token => token.length > 0);
const modifiedFiles = [];
for (let index = 0; index + 1 < tokens.length; index += 2) {
  const status = tokens[index];
  if (status !== 'M') continue;
  modifiedFiles.push(tokens[index + 1]);
}
modifiedFiles.sort();

const results = modifiedFiles.map(file => ({
  file,
  ...classifyFile(mergeBase, file),
}));

const counts = {
  'mechanical-host-migration': 0,
  'docs-or-tests-only': 0,
  'substantive-logic-change': 0,
};
for (const result of results) counts[result.category] += 1;

const substantive = results.filter(result => result.category === 'substantive-logic-change');
const desktopAffected = substantive.filter(result => result.domain === 'desktop-affected');
const webOrServerOnly = substantive.filter(result => result.domain === 'web-or-server-only');

if (json) {
  console.log(
    JSON.stringify(
      {
        base,
        mergeBase,
        head: headCommit,
        modifiedFiles: modifiedFiles.length,
        counts,
        substantiveLogicChanges: {
          desktopAffected: desktopAffected.map(({ file, additions, deletions, substantiveHunks }) => ({
            file,
            additions,
            deletions,
            substantiveHunks,
          })),
          webOrServerOnly: webOrServerOnly.map(({ file, additions, deletions, substantiveHunks }) => ({
            file,
            additions,
            deletions,
            substantiveHunks,
          })),
        },
      },
      null,
      2,
    ),
  );
} else {
  console.log(
    `Desktop impact audit for existing modified files in ${mergeBaseShort}..HEAD ` +
      `(base ${base}, merge-base ${mergeBaseShort}, HEAD ${headCommit})`,
  );
  console.log(`Modified files (M): ${modifiedFiles.length}`);
  console.log('Classification summary:');
  console.log(`  mechanical-host-migration : ${counts['mechanical-host-migration']}`);
  console.log(`  docs-or-tests-only        : ${counts['docs-or-tests-only']}`);
  console.log(`  substantive-logic-change  : ${counts['substantive-logic-change']}`);
  console.log(
    `    desktop-affected        : ${desktopAffected.length}`,
  );
  console.log(
    `    web-or-server-only      : ${webOrServerOnly.length}`,
  );
  console.log('');
  console.log(`Substantive logic changes (${substantive.length}):`);
  if (desktopAffected.length > 0) {
    console.log('  desktop-affected:');
    for (const result of desktopAffected) {
      console.log(
        `    ${result.file} (+${result.additions}/-${result.deletions}, ` +
          `${result.substantiveHunks} substantive hunk(s))`,
      );
    }
  }
  if (webOrServerOnly.length > 0) {
    console.log('  web-or-server-only:');
    for (const result of webOrServerOnly) {
      console.log(
        `    ${result.file} (+${result.additions}/-${result.deletions}, ` +
          `${result.substantiveHunks} substantive hunk(s))`,
      );
    }
  }
}
