/**
 * Guards the headless RPC surface against desktop/headless drift.
 *
 * Headless builds (`--no-default-features --features headless`) replace
 * `#[tauri::command]` with `#[ai_toolbox_rpc_macros::command]`, which generates
 * a `__rpc_<name>` bridge. `tauri/src/rpc.rs` routes JSON-RPC command names to
 * those bridges. This guard fails when:
 *
 * 1. A desktop `generate_handler!` registration is missing from the headless
 *    dispatcher (`H`) and is not explicitly listed as desktop-only (`O`).
 * 2. `rpc.rs` keeps a command that no longer exists on desktop, or a command
 *    appears in both `H` and `O`.
 * 3. A headless dispatch arm calls a `__rpc_<name>` helper whose name does not
 *    match its match arm.
 * 4. A shared business Rust file outside the desktop-only allowlist starts
 *    using bare Tauri APIs (`#[tauri::command]`, `tauri::State`,
 *    `tauri::AppHandle`, `tauri::async_runtime`) without a
 *    `#[cfg(feature = "desktop")]` gate, which would break headless builds.
 * 5. The web frontend statically invokes a command that is not registered in
 *    any desktop handler.
 *
 * As with the control API reuse guard, `runSelfTests()` feeds small positive
 * and negative fixtures into every scanner before running against the real
 * tree, so a broken regex or scan path fails loudly instead of passing.
 */
import { readdir, readFile } from 'node:fs/promises';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const repoRoot = fileURLToPath(new URL('..', import.meta.url));
const tauriSrcRoot = path.join(repoRoot, 'tauri', 'src');
const webRoot = path.join(repoRoot, 'web');

const DESKTOP_HANDLER_FILES = [
  'tauri/src/lib.rs',
  'tauri/src/plugins/mod.rs',
  'tauri/src/control_api/mod.rs',
];
const RPC_SOURCE_PATH = 'tauri/src/rpc.rs';

/** Files/directories that are intentionally desktop-only or host adapters. */
const EXEMPT_RUST_FILES = new Set([
  'lib.rs',
  'main.rs',
  'host.rs',
  'tray.rs',
  'tray_usage.rs',
  'lightweight.rs',
  'mini_browser.rs',
  'auto_launch.rs',
  'keep_awake.rs',
  'clipboard.rs',
  'linux_webview.rs',
  'single_instance.rs',
  'update.rs',
  'plugins/extension_webview.rs',
  'plugins/extension_tray.rs',
]);

const FORBIDDEN_TAURI_PATTERNS = [
  { name: '#[tauri::command]', pattern: /#\[\s*tauri::command\b/ },
  { name: 'tauri::State', pattern: /\btauri::State\b/ },
  { name: 'tauri::AppHandle', pattern: /\btauri::AppHandle\b/ },
  { name: 'tauri::async_runtime', pattern: /\btauri::async_runtime\b/ },
];

/** Masks Rust comments (and optionally string/char contents), preserving offsets. */
function maskRust(source, maskStrings) {
  const out = source.split('');
  const length = source.length;
  const blank = (from, to) => {
    for (let i = from; i < to; i += 1) {
      if (out[i] !== '\n' && out[i] !== '\r') {
        out[i] = ' ';
      }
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
    // Raw strings: r"..." / r#"..."# / br#"..."#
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
      // Char literal vs lifetime: only mask single-character/escape literals.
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

function lineNumberAt(source, index) {
  let line = 1;
  for (let i = 0; i < index && i < source.length; i += 1) {
    if (source[i] === '\n') line += 1;
  }
  return line;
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

/** Extracts command names from every `tauri::generate_handler![...]` call. */
function extractDesktopCommands(fileMap) {
  const commands = [];
  const failures = [];
  for (const [file, source] of Object.entries(fileMap)) {
    const commentFree = maskRust(source, false);
    let searchFrom = 0;
    let foundMacro = false;
    while (true) {
      const macroIndex = commentFree.indexOf('tauri::generate_handler!', searchFrom);
      if (macroIndex === -1) break;
      foundMacro = true;
      const openIndex = commentFree.indexOf('[', macroIndex);
      if (openIndex === -1) {
        failures.push(`${file}: generate_handler! has no opening bracket`);
        break;
      }
      const closeIndex = findMatchingDelimiter(commentFree, openIndex, '[', ']');
      if (closeIndex === -1) {
        failures.push(`${file}: generate_handler! has no closing bracket`);
        break;
      }
      const body = commentFree.slice(openIndex + 1, closeIndex);
      for (const rawEntry of body.split(',')) {
        const entry = rawEntry.trim();
        if (!entry) continue;
        const simplePath = /^(?:[A-Za-z_][A-Za-z0-9_]*::)*([A-Za-z_][A-Za-z0-9_]*)$/;
        const match = entry.match(simplePath);
        if (!match) {
          failures.push(`${file}: unsupported generate_handler! entry \`${entry}\``);
          continue;
        }
        commands.push({ name: match[1], file });
      }
      searchFrom = closeIndex + 1;
    }
    if (!foundMacro) {
      failures.push(`${file}: no tauri::generate_handler! registration found`);
    }
  }
  const seen = new Map();
  const duplicates = [];
  for (const command of commands) {
    if (seen.has(command.name)) {
      duplicates.push(command.name);
    } else {
      seen.set(command.name, command);
    }
  }
  return { commands: new Set(seen.keys()), duplicates, failures };
}

/** Extracts the headless dispatch set H and desktop-only set O from rpc.rs. */
function extractRpcSurface(source) {
  const commentFree = maskRust(source, false);
  const failures = [];

  const desktopOnly = new Set();
  const desktopOnlyDuplicates = [];
  const functionMatch = /pub\s+fn\s+is_desktop_only_command\s*\(/.exec(commentFree);
  if (!functionMatch) {
    failures.push('rpc.rs: missing is_desktop_only_command function');
  } else {
    const matchesIndex = commentFree.indexOf('matches!', functionMatch.index);
    const openParen = matchesIndex === -1 ? -1 : commentFree.indexOf('(', matchesIndex);
    const closeParen =
      openParen === -1 ? -1 : findMatchingDelimiter(commentFree, openParen, '(', ')');
    if (openParen === -1 || closeParen === -1) {
      failures.push('rpc.rs: could not parse is_desktop_only_command matches! list');
    } else {
      const body = commentFree.slice(openParen + 1, closeParen);
      for (const literal of body.matchAll(/"([^"\\]+)"/g)) {
        if (desktopOnly.has(literal[1])) desktopOnlyDuplicates.push(literal[1]);
        desktopOnly.add(literal[1]);
      }
    }
  }

  const dispatchCommands = [];
  const armPattern =
    /"([A-Za-z_][A-Za-z0-9_]*)"\s*=>\s*invoke_rpc!\(\s*([A-Za-z_][A-Za-z0-9_]*(?:::[A-Za-z_][A-Za-z0-9_]*)*)\s*,/g;
  for (const arm of commentFree.matchAll(armPattern)) {
    const [full, command, target] = arm;
    const helper = target.split('::').pop();
    dispatchCommands.push({
      command,
      target,
      helper,
      line: lineNumberAt(source, arm.index),
      expectedHelper: `__rpc_${command}`,
      spawn: full,
    });
  }
  const headless = new Map();
  const duplicateArms = [];
  for (const arm of dispatchCommands) {
    if (headless.has(arm.command)) duplicateArms.push(arm.command);
    else headless.set(arm.command, arm);
  }

  return {
    headless,
    desktopOnly,
    desktopOnlyDuplicates,
    dispatchCommands,
    duplicateArms,
    failures,
  };
}

/** Validates D == H ∪ O, H ∩ O == ∅, and every H arm target name. */
function checkRpcParity(desktopCommands, rpcSurface, duplicateDesktopCommands = []) {
  const failures = [];
  const { headless, desktopOnly } = rpcSurface;

  for (const command of duplicateDesktopCommands) {
    failures.push(`desktop command \`${command}\` is registered more than once`);
  }
  for (const command of rpcSurface.desktopOnlyDuplicates ?? []) {
    failures.push(`desktop-only command \`${command}\` is listed more than once`);
  }
  for (const command of rpcSurface.duplicateArms ?? []) {
    failures.push(`headless command \`${command}\` has more than one dispatch arm`);
  }

  const overlap = [...headless.keys()].filter(command => desktopOnly.has(command)).sort();
  for (const command of overlap) {
    failures.push(
      `command \`${command}\` is listed in both the headless dispatcher and is_desktop_only_command`,
    );
  }

  const covered = new Set([...headless.keys(), ...desktopOnly]);
  const missing = [...desktopCommands].filter(command => !covered.has(command)).sort();
  for (const command of missing) {
    failures.push(
      `desktop command \`${command}\` is missing from rpc.rs (add a headless arm or is_desktop_only_command entry)`,
    );
  }

  const extraHeadless = [...headless.keys()]
    .filter(command => !desktopCommands.has(command))
    .sort();
  for (const command of extraHeadless) {
    failures.push(
      `headless rpc.rs arm \`${command}\` is not registered in any desktop generate_handler!`,
    );
  }
  const extraDesktopOnly = [...desktopOnly]
    .filter(command => !desktopCommands.has(command))
    .sort();
  for (const command of extraDesktopOnly) {
    failures.push(
      `is_desktop_only_command entry \`${command}\` is not registered in any desktop generate_handler!`,
    );
  }

  for (const arm of rpcSurface.dispatchCommands) {
    if (arm.helper !== arm.expectedHelper) {
      failures.push(
        `headless rpc.rs arm \`${arm.command}\` calls ${arm.target} (expected helper ${arm.expectedHelper})`,
      );
    }
  }

  return failures;
}

/** True when a Rust path relative to tauri/src is exempt from the Tauri scan. */
function isExemptRustFile(relativePath) {
  const normalized = relativePath.split(path.sep).join('/');
  if (EXEMPT_RUST_FILES.has(normalized)) return true;
  return normalized.startsWith('coding/deeplink/');
}

function normalizeCfgExpression(expression) {
  return expression.replace(/\s+/g, ' ').trim();
}

function isTestCfgExpression(rawExpression) {
  const expression = normalizeCfgExpression(rawExpression);
  if (expression === 'test') return true;
  if (!/^(?:all|any)\s*\(/.test(expression)) return false;
  if (/^not\s*\(/.test(expression)) return false;
  return /(?:^|[^\w])test(?=[^\w]|$)/.test(expression);
}

function isDesktopCfgExpression(rawExpression) {
  const expression = normalizeCfgExpression(rawExpression);
  if (/^not\s*\(/.test(expression)) return false;
  if (/^feature\s*=\s*"desktop"$/.test(expression)) return true;
  if (/^all\s*\(/.test(expression)) {
    return /(?:^|[^\w])feature\s*=\s*"desktop"(?=[^\w]|$)/.test(expression);
  }
  return false;
}

/**
 * Finds source ranges guarded by `#[cfg(test)]` or
 * `#[cfg(feature = "desktop")]`, including the annotated item/block.
 */
function findSkippedCfgRanges(commentFree, codeOnly) {
  const ranges = [];
  const cfgStartPattern = /#\[\s*cfg\s*\(/g;
  for (const match of commentFree.matchAll(cfgStartPattern)) {
    if (codeOnly[match.index] !== '#') continue; // inside a string literal
    if (ranges.some(([start, end]) => match.index >= start && match.index < end)) continue;
    const attrOpenBracket = match.index + 1;
    const attrCloseBracket = findMatchingDelimiter(
      codeOnly,
      attrOpenBracket,
      '[',
      ']',
    );
    if (attrCloseBracket === -1) continue;
    const attrText = commentFree.slice(match.index, attrCloseBracket + 1);
    const cfgMatch = attrText.match(/^#\[\s*cfg\s*\(([\s\S]*)\)\s*\]$/);
    if (!cfgMatch) continue;
    const expression = cfgMatch[1];
    if (!isTestCfgExpression(expression) && !isDesktopCfgExpression(expression)) {
      continue;
    }

    // Skip the item (or block) following the attribute: scan to the first
    // top-level `{` or `;` on the noise-free copy, then match the brace body.
    let cursor = attrCloseBracket + 1;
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
    let itemStart = cursor;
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
    if (itemEnd !== -1 && itemEnd > itemStart) {
      ranges.push([match.index, itemEnd]);
    }
  }
  return ranges;
}

/** Scans one business Rust source for un-gated Tauri API usage. */
function scanBusinessRustSource(relativePath, source) {
  const commentFree = maskRust(source, false);
  const codeOnly = maskRust(source, true);
  const skipRanges = findSkippedCfgRanges(commentFree, codeOnly);
  const scrubbed = codeOnly.split('');
  for (const [start, end] of skipRanges) {
    for (let i = start; i < end; i += 1) {
      if (scrubbed[i] !== '\n' && scrubbed[i] !== '\r') scrubbed[i] = ' ';
    }
  }
  const scanText = scrubbed.join('');
  const failures = [];
  for (const rule of FORBIDDEN_TAURI_PATTERNS) {
    const pattern = new RegExp(rule.pattern.source, 'g');
    for (const match of scanText.matchAll(pattern)) {
      const line = lineNumberAt(source, match.index);
      const lineText = source.split('\n')[line - 1]?.trim() ?? '';
      failures.push({
        file: `tauri/src/${relativePath}`,
        line,
        text: lineText,
        what: `un-gated ${rule.name} in shared business code`,
        fix: 'use crate::host::* or gate the item/block with #[cfg(feature = "desktop")]',
      });
    }
  }
  return failures;
}

/** Masks JavaScript/TypeScript comments while preserving strings and offsets. */
function maskJsComments(source, maskStrings = false) {
  const out = source.split('');
  const length = source.length;
  const blank = (from, to) => {
    for (let i = from; i < to; i += 1) {
      if (out[i] !== '\n' && out[i] !== '\r') out[i] = ' ';
    }
  };
  let i = 0;
  while (i < length) {
    const ch = source[i];
    const next = source[i + 1];
    if (ch === '\\') {
      i += 2;
      continue;
    }
    if (ch === "'" || ch === '"' || ch === '`') {
      const start = i;
      const quote = ch;
      i += 1;
      while (i < length) {
        if (source[i] === '\\') {
          i += 2;
          continue;
        }
        if (source[i] === quote) {
          i += 1;
          break;
        }
        i += 1;
      }
      if (maskStrings) blank(start, i);
      continue;
    }
    if (ch === '/' && next === '/') {
      const start = i;
      i += 2;
      while (i < length && source[i] !== '\n') i += 1;
      blank(start, i);
      continue;
    }
    if (ch === '/' && next === '*') {
      const start = i;
      i += 2;
      while (i < length && !(source[i] === '*' && source[i + 1] === '/')) i += 1;
      i = Math.min(length, i + 2);
      blank(start, i);
      continue;
    }
    i += 1;
  }
  return out.join('');
}

function skipJsWhitespace(source, index) {
  let cursor = index;
  while (cursor < source.length && /\s/.test(source[cursor])) cursor += 1;
  return cursor;
}

/** Extracts static `invoke('command'...)` / `invoke<Type>('command'...)` calls. */
function extractStaticWebInvokes(file, source) {
  const masked = maskJsComments(source, false);
  const codeOnly = maskJsComments(source, true);
  const invokes = [];
  const invokePattern = /\binvoke\b/g;
  for (const match of masked.matchAll(invokePattern)) {
    if (codeOnly[match.index] !== 'i') continue; // inside a string literal
    let cursor = match.index + 'invoke'.length;
    cursor = skipJsWhitespace(masked, cursor);
    if (masked[cursor] === '<') {
      let angleDepth = 0;
      let genericEnd = -1;
      for (let i = cursor; i < masked.length; i += 1) {
        if (masked[i] === '<') angleDepth += 1;
        else if (masked[i] === '>') {
          if (masked[i - 1] === '=') continue; // arrow => inside a function type
          angleDepth -= 1;
          if (angleDepth === 0) {
            genericEnd = i;
            break;
          }
        }
      }
      if (genericEnd === -1) continue;
      cursor = skipJsWhitespace(masked, genericEnd + 1);
    }
    if (masked[cursor] !== '(') continue;
    cursor = skipJsWhitespace(masked, cursor + 1);
    const quote = masked[cursor];
    if (quote !== "'" && quote !== '"' && quote !== '`') continue;
    let literalEnd = -1;
    let content = '';
    for (let i = cursor + 1; i < masked.length; i += 1) {
      if (masked[i] === '\\') {
        content += masked[i] + (masked[i + 1] ?? '');
        i += 1;
        continue;
      }
      if (masked[i] === quote) {
        literalEnd = i;
        break;
      }
      content += masked[i];
    }
    if (literalEnd === -1) continue;
    if (quote === '`' && content.includes('${')) continue;
    if (!/^[A-Za-z_][A-Za-z0-9_]*$/.test(content)) continue;
    cursor = skipJsWhitespace(masked, literalEnd + 1);
    if (masked[cursor] !== ',' && masked[cursor] !== ')') continue;
    invokes.push({
      file,
      command: content,
      line: lineNumberAt(source, match.index),
    });
  }
  return invokes;
}

async function collectRustFiles(directory, relativePrefix = '') {
  const entries = await readdir(directory, { withFileTypes: true });
  const files = [];
  for (const entry of entries.sort((a, b) => a.name.localeCompare(b.name))) {
    const relative = relativePrefix ? `${relativePrefix}/${entry.name}` : entry.name;
    const absolute = path.join(directory, entry.name);
    if (entry.isDirectory()) {
      files.push(...(await collectRustFiles(absolute, relative)));
    } else if (entry.isFile() && entry.name.endsWith('.rs')) {
      files.push({ relative, absolute });
    }
  }
  return files;
}

async function collectWebSourceFiles(directory, relativePrefix = '') {
  const entries = await readdir(directory, { withFileTypes: true });
  const files = [];
  for (const entry of entries.sort((a, b) => a.name.localeCompare(b.name))) {
    const relative = relativePrefix ? `${relativePrefix}/${entry.name}` : entry.name;
    const absolute = path.join(directory, entry.name);
    if (entry.isDirectory()) {
      if (relative === 'test' || relative === 'platform/web-shim') continue;
      files.push(...(await collectWebSourceFiles(absolute, relative)));
    } else if (entry.isFile() && /\.(?:[cm]?[jt]sx?)$/.test(entry.name)) {
      files.push({ relative: `web/${relative}`, absolute });
    }
  }
  return files;
}

function assert(condition, message) {
  if (!condition) {
    throw new Error(`headless RPC parity guard self-test failed: ${message}`);
  }
}

/** Positive/negative fixtures for every scanner. */
function runSelfTests() {
  const fixtureHandlers = {
    'tauri/src/lib.rs': `
      let handler = tauri::generate_handler![
        // common
        open_folder,
        host::get_runtime_capabilities,
        coding::foo::do_thing,
      ];
    `,
    'tauri/src/plugins/mod.rs': `
      let handler = tauri::generate_handler![
        commands::plugins_list_installed,
      ];
    `,
    'tauri/src/control_api/mod.rs': `
      tauri::generate_handler![commands::control_api_status,];
    `,
  };
  const extracted = extractDesktopCommands(fixtureHandlers);
  assert(extracted.failures.length === 0, 'valid generate_handler! fixtures must parse');
  assert(
    [...extracted.commands].sort().join('|') ===
      [
        'control_api_status',
        'do_thing',
        'get_runtime_capabilities',
        'open_folder',
        'plugins_list_installed',
      ].join('|'),
    'desktop command extraction must collect the last path segment only once',
  );

  const fixtureRpc = `
    pub fn is_desktop_only_command(command: &str) -> bool {
      matches!(command, "open_folder" | "refresh_tray_menu")
    }
    async fn host_settings(app: &AppHandle, command: &str, args: Value) -> Result<Value, RpcError> {
      match command {
        "get_runtime_capabilities" => invoke_rpc!(crate::host::__rpc_get_runtime_capabilities, app, args),
        _ => Err(unknown_command(command)),
      }
    }
  `;
  const fixtureSurface = extractRpcSurface(fixtureRpc);
  const fixtureDesktop = new Set([
    'open_folder',
    'refresh_tray_menu',
    'get_runtime_capabilities',
  ]);
  assert(
    fixtureSurface.failures.length === 0 &&
      checkRpcParity(fixtureDesktop, fixtureSurface).length === 0,
    'a complete parity fixture must pass',
  );
  assert(
    checkRpcParity(new Set([...fixtureDesktop, 'ghost_command']), fixtureSurface).some(message =>
      message.includes('ghost_command'),
    ),
    'a desktop command missing from rpc.rs must be flagged by name',
  );
  assert(
    checkRpcParity(
      new Set(['open_folder', 'refresh_tray_menu']),
      fixtureSurface,
    ).some(message => message.includes('get_runtime_capabilities')),
    'a headless arm absent from desktop handlers must be flagged by name',
  );
  const overlapRpc = fixtureRpc.replace(
    '"get_runtime_capabilities" =>',
    '"open_folder" => invoke_rpc!(crate::host::__rpc_open_folder, app, args),\\n"get_runtime_capabilities" =>',
  );
  const overlapSurface = extractRpcSurface(overlapRpc);
  assert(
    checkRpcParity(fixtureDesktop, overlapSurface).some(
      message => message.includes('open_folder') && message.includes('both'),
    ),
    'a command in both H and O must be flagged',
  );
  const mismatchedRpc = fixtureRpc.replace(
    '__rpc_get_runtime_capabilities',
    '__rpc_wrong_helper',
  );
  const mismatchedSurface = extractRpcSurface(mismatchedRpc);
  assert(
    checkRpcParity(fixtureDesktop, mismatchedSurface).some(message =>
      message.includes('__rpc_wrong_helper'),
    ),
    'a mismatched __rpc_ helper target must be flagged',
  );

  const forbiddenFixture = `
    #[tauri::command]
    fn command_fixture(state: tauri::State<'_, X>, app: tauri::AppHandle) {
      tauri::async_runtime::spawn(async move {});
    }
  `;
  const forbiddenFailures = scanBusinessRustSource('fixture.rs', forbiddenFixture);
  assert(
    forbiddenFailures.length === 4 &&
      forbiddenFailures.every(failure => failure.file === 'tauri/src/fixture.rs'),
    'all four bare Tauri API patterns must be flagged',
  );
  assert(
    scanBusinessRustSource(
      'fixture.rs',
      `
      #[cfg(feature = "desktop")]
      pub fn desktop_only(app: tauri::AppHandle) {
        tauri::async_runtime::spawn(async move {});
      }
      `,
    ).length === 0,
    'items gated by #[cfg(feature = "desktop")] must be skipped',
  );
  assert(
    scanBusinessRustSource(
      'fixture.rs',
      `
      pub fn shared(app: crate::host::AppHandle) {
        #[cfg(feature = "desktop")]
        {
          tauri::async_runtime::spawn(async move {});
        }
        tauri::State::<X>::from(&app);
      }
      `,
    ).length === 1,
    'desktop-gated blocks must be skipped while shared code stays checked',
  );
  assert(
    scanBusinessRustSource(
      'fixture.rs',
      `
      #[cfg(test)]
      mod tests {
        fn makes_app() -> tauri::AppHandle { loop {} }
      }
      #[ai_toolbox_rpc_macros::command]
      pub fn shared(state: crate::host::State<'_, X>) {}
      `,
    ).length === 0,
    'test modules and host aliases must be allowed',
  );
  assert(
    scanBusinessRustSource(
      'fixture.rs',
      `
      // tauri::State in a comment
      const TEXT: &str = "tauri::AppHandle";
      /* tauri::async_runtime */
      `,
    ).length === 0,
    'comments and string literals must be ignored',
  );
  assert(
    scanBusinessRustSource(
      'fixture.rs',
      `
      #[cfg(not(feature = "desktop"))]
      pub fn headless_only(app: tauri::AppHandle) {}
      `,
    ).length === 1,
    'headless-only code must still be checked for bare Tauri APIs',
  );
  assert(
    isExemptRustFile('plugins/extension_webview.rs') &&
      isExemptRustFile('coding/deeplink/mod.rs') &&
      !isExemptRustFile('coding/claude_code/commands.rs'),
    'exemption matcher must follow the exact desktop-only allowlist',
  );

  const webFixture = `
    await invoke('get_settings', {});
    await invoke<Foo[]>('fetch_models');
    await invoke<Record<string, Foo>>("image_list_jobs");
    await invoke(\`open_folder\`);
    await invoke(dynamicCommand);
    // invoke('commented_out')
    const text = "invoke('in_string')";
  `;
  const webInvokes = extractStaticWebInvokes('web/fixture.tsx', webFixture);
  assert(
    webInvokes.map(invoke => invoke.command).join('|') ===
      ['get_settings', 'fetch_models', 'image_list_jobs', 'open_folder'].join('|'),
    'static web invokes must be extracted while dynamic calls/comments/strings are ignored',
  );
}

runSelfTests();

const handlerSources = {};
for (const relativePath of DESKTOP_HANDLER_FILES) {
  handlerSources[relativePath] = await readFile(path.join(repoRoot, relativePath), 'utf8');
}
const desktopExtraction = extractDesktopCommands(handlerSources);

const rpcSource = await readFile(path.join(repoRoot, RPC_SOURCE_PATH), 'utf8');
const rpcSurface = extractRpcSurface(rpcSource);

const failures = [];
for (const message of [...desktopExtraction.failures, ...rpcSurface.failures]) {
  failures.push({ file: 'tauri/src/rpc.rs', line: 1, text: message });
}
for (const message of checkRpcParity(
  desktopExtraction.commands,
  rpcSurface,
  desktopExtraction.duplicates,
)) {
  failures.push({ file: 'tauri/src/rpc.rs', line: 1, text: message });
}

const rustFiles = await collectRustFiles(tauriSrcRoot);
let scannedRustFiles = 0;
for (const file of rustFiles) {
  if (isExemptRustFile(file.relative)) continue;
  const source = await readFile(file.absolute, 'utf8');
  scannedRustFiles += 1;
  failures.push(...scanBusinessRustSource(file.relative, source));
}
if (scannedRustFiles === 0) {
  failures.push({
    file: 'tauri/src',
    line: 1,
    text: 'no business Rust files found — the scan path is wrong',
  });
}

const webFiles = await collectWebSourceFiles(webRoot);
let scannedWebFiles = 0;
let staticInvokeCount = 0;
for (const file of webFiles) {
  const source = await readFile(file.absolute, 'utf8');
  scannedWebFiles += 1;
  for (const invoke of extractStaticWebInvokes(file.relative, source)) {
    staticInvokeCount += 1;
    if (!desktopExtraction.commands.has(invoke.command)) {
      failures.push({
        file: invoke.file,
        line: invoke.line,
        text: `invoke('${invoke.command}')`,
        what: `web invokes command \`${invoke.command}\` that no desktop generate_handler! registers`,
        fix: 'register the command in a desktop generate_handler! list (and headless rpc.rs)',
      });
    }
  }
}
if (scannedWebFiles === 0) {
  failures.push({
    file: 'web',
    line: 1,
    text: 'no web source files found — the scan path is wrong',
  });
}

if (failures.length > 0) {
  console.error('Headless RPC parity guard failed.\n');
  for (const failure of failures) {
    console.error(`  ${failure.file}:${failure.line} — ${failure.text}`);
    if (failure.what) console.error(`    ${failure.what}`);
    if (failure.fix) console.error(`    Fix: ${failure.fix}`);
    console.error('');
  }
  process.exit(1);
}

console.log(
  `Headless RPC parity check passed (${desktopExtraction.commands.size} desktop commands, ` +
    `${rpcSurface.headless.size} headless arms, ${rpcSurface.desktopOnly.size} desktop-only commands, ` +
    `${scannedRustFiles} business Rust files scanned, ${scannedWebFiles} web files / ` +
    `${staticInvokeCount} static invokes checked, self-tests passed).`,
);
