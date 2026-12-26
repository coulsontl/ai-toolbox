/**
 * Fast single-process static guard for the DESIGN.md / web/styles/themeTokens.ts
 * design system. Pure Node `fs` / `path`, no dependencies, runs in well under
 * 500 ms.
 *
 * Rules checked (web/** except web/test/):
 * 1. No raw `#hex` colors in .less/.css (skips web/App.css and
 *    pluginTheme.less). Pure white `#fff` / `#ffffff` and `var()` fallbacks are
 *    allowed. Use `var(--color-*)` / `var(--ant-*)`.
 * 2. No `line-height: 1` on truncating rules (same rule block also sets
 *    `white-space: nowrap` / `overflow: hidden` / `text-overflow: ellipsis`).
 *    Only the three pure icon/glyph rules in PluginIcon.module.less (.icon) and
 *    PluginPageGlyph.module.less (.glyph / .imageGlyph) are whitelisted.
 * 3. No raw `font-family` stacks in .less/.css (skips web/App.css); only
 *    `var(--font-*)` or `inherit`.
 * 4. No undefined CSS variables (`--color-text`, `--font-family-mono`) in
 *    .ts/.tsx/.less/.css, and no removed antd v5 selectors
 *    (`.ant-collapse-content*`, `.ant-select-selector`) in .less/.css.
 * 5. No deprecated/hand-written base controls: `<Input.Search>`, `Segmented`
 *    imports from `antd` or `@/ui`, hand-written `.segmented*` classes in
 *    feature styles, and no new standalone `<Switch>` imported from `antd` or
 *    `@/ui` (ratchet baseline may only shrink).
 * 6. Common-config / prompt modals use `STANDARD_FORM_MODAL_WIDTH` from
 *    `@/components/common/modalLayout` plus `centered` (or `preset="form"`);
 *    config-preview modals use `CONFIG_PREVIEW_MODAL_WIDTH` from
 *    `@/components/common/configPreviewLayout` plus `centered` (or
 *    `preset="preview"`). Explicit `centered={false}` is rejected.
 * 7. In-memory positive/negative self-test for rules 1-8 runs on every run.
 * 8. Business code must import UI through `@/ui`. Direct `antd` / `antd/*`
 *    imports are permanently allowed only in `web/ui/**`,
 *    `web/styles/themeTokens.ts`, `web/app/providers.tsx`,
 *    `web/app/RecoveryApp.tsx`, `web/features/auth/PanelAuthGate.tsx` and
 *    `web/components/common/**`. All other direct-import files are recorded in
 *    `scripts/legacy-antd-imports-baseline.json`, which may only shrink.
 */
import { readdirSync, readFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const repoRoot = fileURLToPath(new URL('..', import.meta.url));
const webRoot = path.join(repoRoot, 'web');
const SOURCE_EXTENSIONS = ['.ts', '.tsx', '.less', '.css'];

const HEX_COLOR_PATTERN =
  /#(?:[0-9a-fA-F]{8}|[0-9a-fA-F]{6}|[0-9a-fA-F]{4}|[0-9a-fA-F]{3})\b/g;
const ALLOWED_WHITE_HEX = new Set(['#fff', '#ffffff']);
const HEX_COLOR_EXCLUDED_FILES = new Set([
  'web/App.css',
  'web/features/coding/plugins/styles/pluginTheme.less',
]);

const LINE_HEIGHT_ONE_PATTERN = /line-height\s*:\s*1\s*(?:;|$)/m;
const TRUNCATION_PATTERN =
  /white-space\s*:\s*nowrap|overflow\s*:\s*hidden|text-overflow\s*:\s*ellipsis/;
const LINE_HEIGHT_ONE_WHITELIST = new Map([
  ['PluginIcon.module.less', new Set(['.icon'])],
  ['PluginPageGlyph.module.less', new Set(['.glyph', '.imageGlyph'])],
]);

const FONT_FAMILY_PATTERN = /font-family\s*:\s*([^;{}]+)/g;

const UNDEFINED_VARIABLE_RULES = [
  {
    pattern: /var\(--color-text(?:\s*,|\))/g,
    reason: '未定义 CSS 变量 var(--color-text)',
    fix: '改用 var(--color-text-primary)（定义见 web/App.css）',
  },
  {
    pattern: /var\(--font-family-mono(?:\s*,|\))/g,
    reason: '未定义 CSS 变量 var(--font-family-mono)',
    fix: '改用 var(--font-mono)（定义见 web/App.css）',
  },
];

const DEAD_SELECTOR_RULES = [
  {
    pattern: /\.ant-collapse-content\b/g,
    reason: 'antd v6 已移除选择器 .ant-collapse-content（含 -box）',
    fix: '改用 .ant-collapse-panel / .ant-collapse-body',
  },
  {
    pattern: /\.ant-select-selector\b/g,
    reason: 'antd v6 已移除选择器 .ant-select-selector',
    fix: '直接作用于 .ant-select（边框与内边距在根元素）',
  },
];

const SEGMENTED_CLASS_PATTERN =
  /\.(?:segmentedButton|segmentedControl|segmentedTrack|segmentButton|segmented)\b/g;

/**
 * Existing files that still import antd `Switch` outside `<Form.Item>`.
 *
 * **This baseline may only shrink.** New standalone antd `<Switch>` usage is
 * rejected — use `AppSwitch` instead. Removing the last standalone switch from
 * a listed file is an error until its entry is deleted here, so the baseline
 * cannot silently go stale.
 *
 * Snapshot: 30 files as of 2026-12-26.
 */
const LEGACY_STANDALONE_SWITCH_FILES = new Set([
  'web/features/coding/claudecode/components/ClaudePluginsPanel.tsx',
  'web/features/coding/gateway/components/GatewayDashboardCustomizeDrawer.tsx',
  'web/features/coding/gateway/components/GatewayPrivacyActionsSection.tsx',
  'web/features/coding/gateway/components/GatewayPrivacyBuiltinSection.tsx',
  'web/features/coding/gateway/components/GatewayPrivacyCustomRulesSection.tsx',
  'web/features/coding/gateway/components/GatewayPrivacyModelSection.tsx',
  'web/features/coding/gateway/components/GatewayPrivacyRulePacksSection.tsx',
  'web/features/coding/gateway/components/GatewayPrivacyWordsSection.tsx',
  'web/features/coding/gateway/components/GatewayStatisticsView.tsx',
  'web/features/coding/gateway/components/GatewayWidgetEditorModal.tsx',
  'web/features/coding/hermes/components/HermesMemoryPanel.tsx',
  'web/features/coding/image/components/ImageChannelModal.tsx',
  'web/features/coding/oh_my_pi/components/OmpAgentsSettings.tsx',
  'web/features/coding/opencode/components/OhMyOpenAgentConfigCard.tsx',
  'web/features/coding/opencode/components/OhMyOpenCodeSlimConfigCard.tsx',
  'web/features/coding/plugins/components/CheckinOrchestrationModal.tsx',
  'web/features/coding/plugins/components/CustomChannelEndpointsModal.tsx',
  'web/features/coding/plugins/components/CustomChannelKeysModal.tsx',
  'web/features/coding/plugins/components/CustomChannelUsageModal.tsx',
  'web/features/coding/plugins/components/MarketRegistryModal.tsx',
  'web/features/coding/plugins/components/ModelRouteAssociationsModal.tsx',
  'web/features/coding/plugins/components/PersonaScopeDrawer.tsx',
  'web/features/coding/plugins/components/PluginProviderDetailDrawer.tsx',
  'web/features/coding/plugins/components/TaskDeclarativeForm.tsx',
  'web/features/coding/plugins/components/TaskNotifyModal.tsx',
  'web/features/coding/plugins/components/TaskScriptEditorModal.tsx',
  'web/features/coding/shared/cliExtensions/CliExtensionsSection.tsx',
  'web/features/settings/components/ControlApiSettingsCard.tsx',
  'web/features/settings/components/SSHSyncModal.tsx',
  'web/features/settings/components/WSLSyncModal.tsx',
]);

const MODAL_SIZE_RULES = [
  {
    matches: (baseName) => /ConfigPreviewModal\.tsx$/.test(baseName),
    constant: 'CONFIG_PREVIEW_MODAL_WIDTH',
    modulePath: '@/components/common/configPreviewLayout',
    preset: 'preview',
  },
  {
    matches: (baseName) =>
      /CommonConfigModal\.tsx$/.test(baseName) || /PromptModal\.tsx$/.test(baseName),
    constant: 'STANDARD_FORM_MODAL_WIDTH',
    modulePath: '@/components/common/modalLayout',
    preset: 'form',
  },
];

const ANTD_IMPORT_BASELINE_PATH = path.join(
  repoRoot,
  'scripts',
  'legacy-antd-imports-baseline.json',
);

const PERMANENT_ANTD_BOUNDARY_FILES = new Set([
  'web/styles/themeTokens.ts',
  'web/app/providers.tsx',
  'web/app/RecoveryApp.tsx',
  'web/features/auth/PanelAuthGate.tsx',
]);

const PERMANENT_ANTD_BOUNDARY_PREFIXES = [
  'web/ui/',
  'web/components/common/',
];

function isPermanentAntdBoundary(relativePath) {
  return PERMANENT_ANTD_BOUNDARY_FILES.has(relativePath)
    || PERMANENT_ANTD_BOUNDARY_PREFIXES.some((prefix) => relativePath.startsWith(prefix));
}

function lineNumberAt(source, index) {
  let line = 1;
  for (let cursor = 0; cursor < index; cursor += 1) {
    if (source[cursor] === '\n') {
      line += 1;
    }
  }
  return line;
}

function violation(file, line, reason, fix, designReference) {
  return { file, line, reason, fix, designReference };
}

/** Strip `/* ... *\/` and `// ...` comments while preserving line numbers. */
function stripComments(source) {
  return source
    .replace(/\/\*[\s\S]*?\*\//g, (match) => match.replace(/[^\n]/g, ' '))
    .replace(
      /(^|[^:])\/\/[^\n]*/gm,
      (match, prefix) => prefix + ' '.repeat(match.length - prefix.length),
    );
}

/** Blank out `var(--name, fallback)` fallback colors while preserving lines. */
function stripVarFallbacks(source) {
  let result = '';
  let cursor = 0;
  const varCallPattern = /var\s*\(/g;

  while (cursor < source.length) {
    varCallPattern.lastIndex = cursor;
    const callMatch = varCallPattern.exec(source);
    if (!callMatch) {
      result += source.slice(cursor);
      break;
    }

    const callStart = callMatch.index;
    const openParenIndex = callStart + callMatch[0].length - 1;
    result += source.slice(cursor, callStart);

    let depth = 0;
    let commaIndex = -1;
    let closeIndex = -1;
    for (let index = openParenIndex + 1; index < source.length; index += 1) {
      const character = source[index];
      if (character === '(') {
        depth += 1;
      } else if (character === ')') {
        if (depth === 0) {
          closeIndex = index;
          break;
        }
        depth -= 1;
      } else if (character === ',' && depth === 0 && commaIndex === -1) {
        commaIndex = index;
      }
    }

    if (closeIndex === -1) {
      result += source.slice(callStart);
      break;
    }

    if (commaIndex === -1) {
      result += source.slice(callStart, closeIndex + 1);
    } else {
      result +=
        source.slice(callStart, commaIndex)
        + source.slice(commaIndex, closeIndex).replace(/[^\n]/g, ' ')
        + ')';
    }
    cursor = closeIndex + 1;
  }

  return result;
}

function maskNonNewlines(text) {
  return text.replace(/[^\n]/g, ' ');
}

/** Collect every `{ ... }` rule block with its selector and direct declarations. */
function findStyleRuleBlocks(source) {
  const blocks = [];
  const stack = [];
  let segmentStart = 0;

  for (let index = 0; index < source.length; index += 1) {
    const character = source[index];
    if (character === '{') {
      const frame = {
        selectorStart: segmentStart,
        selector: source.slice(segmentStart, index).trim().replace(/\s+/g, ' '),
        openIndex: index,
        children: [],
      };
      if (stack.length > 0) {
        stack[stack.length - 1].children.push(frame);
      }
      stack.push(frame);
      segmentStart = index + 1;
    } else if (character === '}') {
      const frame = stack.pop();
      if (frame) {
        frame.closeIndex = index;
        blocks.push(frame);
      }
      segmentStart = index + 1;
    } else if (character === ';') {
      segmentStart = index + 1;
    }
  }

  return blocks;
}

/** Rule declarations with nested child blocks masked, preserving offsets. */
function ruleOwnText(source, frame) {
  let ownText = '';
  let cursor = frame.openIndex + 1;
  for (const child of frame.children) {
    ownText += source.slice(cursor, child.selectorStart);
    ownText += maskNonNewlines(source.slice(child.selectorStart, child.closeIndex + 1));
    cursor = child.closeIndex + 1;
  }
  ownText += source.slice(cursor, frame.closeIndex);
  return ownText;
}

function checkHexColors(relativePath, strippedSource) {
  if (HEX_COLOR_EXCLUDED_FILES.has(relativePath)) {
    return [];
  }

  const scanSource = stripVarFallbacks(strippedSource);
  const violations = [];
  HEX_COLOR_PATTERN.lastIndex = 0;
  for (const match of scanSource.matchAll(HEX_COLOR_PATTERN)) {
    if (ALLOWED_WHITE_HEX.has(match[0].toLowerCase())) {
      continue;
    }
    violations.push(
      violation(
        relativePath,
        lineNumberAt(scanSource, match.index),
        `裸十六进制颜色 ${match[0]} 禁止使用`,
        '改用 var(--color-*) 或 var(--ant-*) 主题变量（定义见 web/App.css 与 web/styles/themeTokens.ts）',
        'DESIGN.md「色彩」「Do」',
      ),
    );
  }
  return violations;
}

function checkLineHeightOne(relativePath, strippedSource) {
  const whitelistSelectors = LINE_HEIGHT_ONE_WHITELIST.get(path.posix.basename(relativePath));
  const violations = [];

  for (const block of findStyleRuleBlocks(strippedSource)) {
    const ownText = ruleOwnText(strippedSource, block);
    const lineHeightMatch = LINE_HEIGHT_ONE_PATTERN.exec(ownText);
    if (!lineHeightMatch || !TRUNCATION_PATTERN.test(ownText)) {
      continue;
    }
    if (whitelistSelectors?.has(block.selector)) {
      continue;
    }
    violations.push(
      violation(
        relativePath,
        lineNumberAt(strippedSource, block.openIndex + 1 + lineHeightMatch.index),
        `截断文本规则 ${block.selector || '(anonymous)'} 禁止 line-height: 1（会裁切 g/y/p/q/j 降部）`,
        '改用 line-height: 16px（紧凑徽章）或 20px（13px 文本）',
        'DESIGN.md「设置项与紧凑工具条控件尺寸 → 单行截断文字行高约束」',
      ),
    );
  }

  return violations;
}

function checkFontFamily(relativePath, strippedSource) {
  if (relativePath === 'web/App.css') {
    return [];
  }

  const violations = [];
  FONT_FAMILY_PATTERN.lastIndex = 0;
  for (const match of strippedSource.matchAll(FONT_FAMILY_PATTERN)) {
    const value = match[1].trim();
    if (value === 'inherit' || value.includes('var(--font-')) {
      continue;
    }
    violations.push(
      violation(
        relativePath,
        lineNumberAt(strippedSource, match.index),
        `裸 font-family 声明 \`font-family: ${value}\` 禁止使用`,
        '改用 var(--font-mono) 或 var(--font-sans)（定义见 web/App.css）',
        'DESIGN.md「字体与文字层级」「Do」',
      ),
    );
  }
  return violations;
}

function checkUndefinedVarsAndDeadSelectors(relativePath, strippedSource) {
  const isStyleFile = relativePath.endsWith('.less') || relativePath.endsWith('.css');
  const violations = [];

  for (const rule of UNDEFINED_VARIABLE_RULES) {
    rule.pattern.lastIndex = 0;
    for (const match of strippedSource.matchAll(rule.pattern)) {
      violations.push(
        violation(
          relativePath,
          lineNumberAt(strippedSource, match.index),
          rule.reason,
          rule.fix,
          'DESIGN.md「Source of Truth」「新增/修改 UI 必选组件决策表」',
        ),
      );
    }
  }

  if (isStyleFile) {
    for (const rule of DEAD_SELECTOR_RULES) {
      rule.pattern.lastIndex = 0;
      for (const match of strippedSource.matchAll(rule.pattern)) {
        violations.push(
          violation(
            relativePath,
            lineNumberAt(strippedSource, match.index),
            rule.reason,
            rule.fix,
            'DESIGN.md「弹窗」「新增/修改 UI 必选组件决策表」',
          ),
        );
      }
    }
  }

  return violations;
}

/** Line numbers of `import { ... name ... } from 'antd' | '@/ui'` statements. */
function findUiNamedImportLines(source, importedName) {
  const lines = [];
  const namedImportPattern =
    /import\s+(?:type\s+)?\{([^}]*)\}\s+from\s*['"](?:antd|@\/ui)['"]/g;
  for (const match of source.matchAll(namedImportPattern)) {
    const specifiers = match[1]
      .split(',')
      .map((specifier) => specifier.trim())
      .filter(Boolean);
    const importsName = specifiers.some((specifier) => {
      const baseName = specifier.split(/\s+as\s+/)[0].trim();
      return baseName === importedName;
    });
    if (importsName) {
      lines.push(lineNumberAt(source, match.index));
    }
  }

  const defaultImportPattern = new RegExp(
    `import\\s+${importedName}\\b[^;\\n]*from\\s*['"](?:antd|@/ui)['"]`,
    'g',
  );
  for (const match of source.matchAll(defaultImportPattern)) {
    lines.push(lineNumberAt(source, match.index));
  }

  return [...new Set(lines)].sort((left, right) => left - right);
}

function checkDeprecatedControls(relativePath, strippedSource) {
  const isTsx = relativePath.endsWith('.tsx');
  const isScript = relativePath.endsWith('.ts') || isTsx;
  const isStyleFile = relativePath.endsWith('.less') || relativePath.endsWith('.css');
  const violations = [];

  if (isTsx) {
    const inputSearchPattern = /<Input\.Search\b/g;
    for (const match of strippedSource.matchAll(inputSearchPattern)) {
      violations.push(
        violation(
          relativePath,
          lineNumberAt(strippedSource, match.index),
          '禁止使用 antd <Input.Search>',
          "改用 AppSearchInput：import { AppSearchInput } from '@/components/common/AppInput'",
          'DESIGN.md「新增/修改 UI 必选组件决策表」「共享基础控件 → AppSearchInput」',
        ),
      );
    }
  }

  if (isScript) {
    for (const line of findUiNamedImportLines(strippedSource, 'Segmented')) {
      violations.push(
        violation(
          relativePath,
          line,
          "禁止从 'antd' 或 '@/ui' 导入 Segmented",
          "改用 SegmentedTabs：import { SegmentedTabs } from '@/ui'",
          'DESIGN.md「设置项与紧凑工具条控件尺寸」「新增/修改 UI 必选组件决策表」',
        ),
      );
    }
  }

  if (isStyleFile && relativePath.startsWith('web/features/')) {
    SEGMENTED_CLASS_PATTERN.lastIndex = 0;
    for (const match of strippedSource.matchAll(SEGMENTED_CLASS_PATTERN)) {
      violations.push(
        violation(
          relativePath,
          lineNumberAt(strippedSource, match.index),
          `禁止手写 segmented 类名 ${match[0]}`,
          "改用 SegmentedTabs：import { SegmentedTabs } from '@/components/common/SegmentedTabs'",
          'DESIGN.md「设置项与紧凑工具条控件尺寸」「新增/修改 UI 必选组件决策表」',
        ),
      );
    }
  }

  return violations;
}

function checkStandaloneSwitchRatchet(scriptEntries, baselineFiles = LEGACY_STANDALONE_SWITCH_FILES) {
  const hits = new Map();
  for (const { relativePath, strippedSource } of scriptEntries) {
    if (!relativePath.startsWith('web/features/') || !relativePath.endsWith('.tsx')) {
      continue;
    }
    const importLines = findUiNamedImportLines(strippedSource, 'Switch');
    if (importLines.length === 0) {
      continue;
    }
    if (/<Form\.Item\b/.test(strippedSource)) {
      continue;
    }
    hits.set(relativePath, importLines[0]);
  }

  const violations = [];
  for (const [file, line] of hits) {
    if (baselineFiles.has(file)) {
      continue;
    }
    violations.push(
      violation(
        file,
        line,
        '独立受控 <Switch> 禁止新增（从 antd 或 @/ui 导入 Switch 且未使用 <Form.Item>）',
        "改用 AppSwitch：import { AppSwitch } from '@/ui'（表单项托管开关请放入 <Form.Item> 内继续使用 <Switch>）",
        'DESIGN.md「新增/修改 UI 必选组件决策表」「共享基础控件 → AppSwitch」',
      ),
    );
  }

  const staleBaselineFiles = [...baselineFiles]
    .filter((file) => !hits.has(file))
    .sort();
  return { violations, staleBaselineFiles };
}

function escapeRegExp(value) {
  return value.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
}

function matchesModalPreset(strippedSource, preset) {
  const presetPattern = new RegExp(
    `\\bpreset\\s*=\\s*(?:"${preset}"|'${preset}'|\\{\\s*["']${preset}["']\\s*\\})`,
  );
  return presetPattern.test(strippedSource);
}

function checkModalSizes(scriptEntries) {
  const violations = [];
  for (const { relativePath, strippedSource } of scriptEntries) {
    if (!relativePath.startsWith('web/features/') || !relativePath.endsWith('.tsx')) {
      continue;
    }
    const baseName = path.posix.basename(relativePath);
    const rule = MODAL_SIZE_RULES.find((candidate) => candidate.matches(baseName));
    if (!rule) {
      continue;
    }

    const modalIndex = strippedSource.indexOf('<Modal');
    const modalLine = modalIndex === -1 ? 1 : lineNumberAt(strippedSource, modalIndex);
    const hasExplicitCenteredFalse = /\bcentered\s*=\s*\{\s*false\s*\}/.test(strippedSource);

    if (matchesModalPreset(strippedSource, rule.preset)) {
      if (hasExplicitCenteredFalse) {
        violations.push(
          violation(
            relativePath,
            modalLine,
            `${baseName} 使用 preset="${rule.preset}" 时禁止显式 centered={false}`,
            `移除 centered={false}；preset="${rule.preset}" 已默认居中`,
            'DESIGN.md「弹窗」',
          ),
        );
      }
      continue;
    }

    const importPattern = new RegExp(
      `import\\s*\\{[^}]*\\b${rule.constant}\\b[^}]*\\}\\s*from\\s*['"]${escapeRegExp(rule.modulePath)}['"]`,
    );
    const widthPattern = new RegExp(`\\bwidth=\\{[^}]*\\b${rule.constant}\\b`);

    if (!importPattern.test(strippedSource)) {
      violations.push(
        violation(
          relativePath,
          modalLine,
          `${baseName} 未从 ${rule.modulePath} 导入 ${rule.constant}`,
          `import { ${rule.constant} } from '${rule.modulePath}'，或在 <Modal> 上使用 preset="${rule.preset}"`,
          'DESIGN.md「弹窗」',
        ),
      );
    } else if (!widthPattern.test(strippedSource)) {
      violations.push(
        violation(
          relativePath,
          modalLine,
          `${baseName} 未把 <Modal> 宽度设置为 ${rule.constant}`,
          `在 <Modal> 上设置 width={${rule.constant}}（来自 '${rule.modulePath}'），或使用 preset="${rule.preset}"`,
          'DESIGN.md「弹窗」',
        ),
      );
    }

    if (!/\bcentered\b/.test(strippedSource)) {
      violations.push(
        violation(
          relativePath,
          modalLine,
          `${baseName} 的 <Modal> 缺少 centered`,
          `在 <Modal> 上添加 centered 属性，或改用 preset="${rule.preset}"`,
          'DESIGN.md「弹窗」',
        ),
      );
    } else if (hasExplicitCenteredFalse) {
      violations.push(
        violation(
          relativePath,
          modalLine,
          `${baseName} 的 <Modal> 禁止显式 centered={false}`,
          '移除 centered={false}',
          'DESIGN.md「弹窗」',
        ),
      );
    }
  }
  return violations;
}

const DIRECT_ANTD_MODULE_PATTERN = `antd(?:\\/[^'"]*)?`;
const DIRECT_ANTD_IMPORT_PATTERNS = [
  new RegExp(
    `\\bimport\\s+(?:type\\s+)?(?:[^'";]*?\\s+from\\s*)?['"](${DIRECT_ANTD_MODULE_PATTERN})['"]`,
    'g',
  ),
  new RegExp(
    `\\bexport\\s+(?:type\\s+)?(?:\\*|\\{[^}]*\\})\\s+from\\s*['"](${DIRECT_ANTD_MODULE_PATTERN})['"]`,
    'g',
  ),
  new RegExp(
    `\\bimport\\s*\\(\\s*['"](${DIRECT_ANTD_MODULE_PATTERN})['"]\\s*\\)`,
    'g',
  ),
];

/** Direct `antd` / `antd/*` import statement lines in a comment-stripped source. */
function findDirectAntdImportLines(source) {
  const hits = new Map();
  for (const pattern of DIRECT_ANTD_IMPORT_PATTERNS) {
    pattern.lastIndex = 0;
    for (const match of source.matchAll(pattern)) {
      const line = lineNumberAt(source, match.index);
      if (!hits.has(line)) {
        hits.set(line, match[1]);
      }
    }
  }
  return [...hits.entries()]
    .sort(([leftLine], [rightLine]) => leftLine - rightLine)
    .map(([line, sourceModule]) => ({ line, source: sourceModule }));
}

function checkAntdImportBoundary(scriptEntries, baselineFiles) {
  const baseline = baselineFiles instanceof Set ? baselineFiles : new Set(baselineFiles);
  const hitFiles = new Set();
  const violations = [];

  for (const { relativePath, strippedSource } of scriptEntries) {
    if (!/\.(?:ts|tsx)$/.test(relativePath) || isPermanentAntdBoundary(relativePath)) {
      continue;
    }
    const directImports = findDirectAntdImportLines(strippedSource);
    if (directImports.length === 0) {
      continue;
    }
    hitFiles.add(relativePath);
    if (baseline.has(relativePath)) {
      continue;
    }
    violations.push(
      violation(
        relativePath,
        directImports[0].line,
        `业务代码禁止直接导入 \`${directImports[0].source}\`（发现于第 ${directImports[0].line} 行）`,
        "请统一改为 from '@/ui'；若缺少能力请在 web/ui/ 内扩展",
        'AGENTS.md Hard Rule 19 / web/ui/AGENTS.md',
      ),
    );
  }

  const staleBaselineFiles = [...baseline]
    .filter((file) => !hitFiles.has(file))
    .sort();
  return { violations, staleBaselineFiles };
}

function loadAntdImportBaseline() {
  const parsed = JSON.parse(readFileSync(ANTD_IMPORT_BASELINE_PATH, 'utf8'));
  if (!Array.isArray(parsed) || parsed.some((entry) => typeof entry !== 'string')) {
    throw new Error(
      'scripts/legacy-antd-imports-baseline.json must be a JSON array of POSIX relative paths',
    );
  }
  return new Set(parsed.map((entry) => entry.replace(/\\/g, '/')));
}

function assertSelfTest(condition, message) {
  if (!condition) {
    throw new Error(`design-system guard self-test failed: ${message}`);
  }
}

/** Pure in-memory positive/negative self-test for rules 1-6. */
function runSelfTests() {
  const startedAt = performance.now();
  let caseCount = 0;

  // Rule 1: raw hex colors.
  assertSelfTest(
    checkHexColors('web/demo/sample.less', stripComments('.x { color: #123456; }')).length === 1,
    'rule 1 should flag a raw hex color',
  );
  assertSelfTest(
    checkHexColors(
      'web/demo/sample.less',
      stripComments(
        '.x { color: var(--color-text-primary, #123456); background: color-mix(in srgb, #ffffff 10%, transparent); border-color: #fff; /* #abcdef */ }',
      ),
    ).length === 0,
    'rule 1 should allow var() fallbacks, pure white and comments',
  );
  assertSelfTest(
    checkHexColors('web/App.css', ':root { --color-primary: #123456; }').length === 0,
    'rule 1 should skip web/App.css',
  );
  caseCount += 3;

  // Rule 2: line-height: 1 truncation.
  assertSelfTest(
    checkLineHeightOne(
      'web/demo/sample.less',
      stripComments('.title { line-height: 1; white-space: nowrap; }'),
    ).length === 1,
    'rule 2 should flag line-height: 1 in a truncating rule',
  );
  assertSelfTest(
    checkLineHeightOne(
      'web/demo/sample.less',
      stripComments(
        '.title { line-height: 20px; white-space: nowrap; } .icon { line-height: 1; } .parent { line-height: 1; .child { overflow: hidden; } }',
      ),
    ).length === 0,
    'rule 2 should allow non-1 line-height, icon-only rules and nested siblings',
  );
  assertSelfTest(
    checkLineHeightOne(
      'web/features/coding/plugins/components/PluginIcon.module.less',
      stripComments('.icon { line-height: 1; white-space: nowrap; }'),
    ).length === 0,
    'rule 2 should allow the PluginIcon .icon whitelist entry',
  );
  assertSelfTest(
    checkLineHeightOne(
      'web/features/coding/plugins/components/PluginPageGlyph.module.less',
      stripComments('.glyph { line-height: 1; overflow: hidden; } .imageGlyph { line-height: 1; overflow: hidden; }'),
    ).length === 0,
    'rule 2 should allow the PluginPageGlyph .glyph/.imageGlyph whitelist entries',
  );
  caseCount += 4;

  // Rule 3: raw font-family.
  assertSelfTest(
    checkFontFamily('web/demo/sample.less', stripComments('.x { font-family: Arial, sans-serif; }')).length === 1,
    'rule 3 should flag a raw font-family stack',
  );
  assertSelfTest(
    checkFontFamily(
      'web/demo/sample.less',
      stripComments('.x { font-family: var(--font-mono); } .y { font-family: inherit; }'),
    ).length === 0,
    'rule 3 should allow var(--font-*) and inherit',
  );
  assertSelfTest(
    checkFontFamily('web/App.css', '.x { font-family: sans-serif; }').length === 0,
    'rule 3 should skip web/App.css',
  );
  caseCount += 3;

  // Rule 4: undefined CSS variables and removed antd v5 selectors.
  assertSelfTest(
    checkUndefinedVarsAndDeadSelectors(
      'web/demo/sample.less',
      stripComments('.x { color: var(--color-text); font-family: var(--font-family-mono); }'),
    ).length === 2,
    'rule 4 should flag undefined CSS variables',
  );
  assertSelfTest(
    checkUndefinedVarsAndDeadSelectors(
      'web/demo/sample.less',
      stripComments('.x .ant-select-selector {} .ant-collapse-content-box {}'),
    ).length === 2,
    'rule 4 should flag removed antd v5 selectors in styles',
  );
  assertSelfTest(
    checkUndefinedVarsAndDeadSelectors(
      'web/demo/sample.less',
      stripComments(
        '/* var(--color-text) .ant-select-selector */ .x { color: var(--color-text-primary); font-family: var(--font-mono); } .x .ant-select {} .x .ant-collapse-panel {}',
      ),
    ).length === 0,
    'rule 4 should allow valid tokens, antd v6 selectors and comments',
  );
  assertSelfTest(
    checkUndefinedVarsAndDeadSelectors(
      'web/demo/sample.tsx',
      stripComments("const cls = 'var(--color-text)'; const raw = '.ant-select-selector';"),
    ).length === 1,
    'rule 4 should scan TS files for undefined variables but not dead selectors',
  );
  caseCount += 4;

  // Rule 5: deprecated controls and the standalone Switch ratchet.
  assertSelfTest(
    checkDeprecatedControls(
      'web/features/demo/Demo.tsx',
      stripComments("import { Segmented } from 'antd'; const view = <Input.Search />;"),
    ).length === 2,
    'rule 5 should flag <Input.Search> and antd Segmented imports',
  );
  assertSelfTest(
    checkDeprecatedControls(
      'web/features/demo/Demo.tsx',
      stripComments("import { Segmented } from '@/ui';"),
    ).length === 1,
    'rule 5 should flag Segmented imported from @/ui',
  );
  assertSelfTest(
    checkDeprecatedControls(
      'web/features/demo/Demo.tsx',
      stripComments(
        "import { SegmentedTabs } from '@/components/common/SegmentedTabs'; const view = <AppSearchInput />;",
      ),
    ).length === 0,
    'rule 5 should allow SegmentedTabs and AppSearchInput',
  );
  assertSelfTest(
    checkDeprecatedControls(
      'web/features/demo/demo.module.less',
      stripComments('.segmentedControl { } .segmentedTabs { }'),
    ).length === 1,
    'rule 5 should flag hand-written segmented classes in feature styles only',
  );
  const switchTestBaseline = new Set(['web/features/demo/Legacy.tsx']);
  const switchNew = checkStandaloneSwitchRatchet(
    [
      {
        relativePath: 'web/features/demo/New.tsx',
        strippedSource: "import { Switch } from 'antd';\nconst x = <Switch />;",
      },
      {
        relativePath: 'web/features/demo/NewUi.tsx',
        strippedSource: "import { Switch } from '@/ui';\nconst x = <Switch />;",
      },
      {
        relativePath: 'web/features/demo/FormManaged.tsx',
        strippedSource:
          "import { Form, Switch } from 'antd';\nconst x = <Form.Item><Switch /></Form.Item>;",
      },
      {
        relativePath: 'web/features/demo/FormManagedUi.tsx',
        strippedSource:
          "import { Form, Switch } from '@/ui';\nconst x = <Form.Item><Switch /></Form.Item>;",
      },
      {
        relativePath: 'web/features/demo/Legacy.tsx',
        strippedSource: "import { Switch } from 'antd';\nconst x = <Switch />;",
      },
    ],
    switchTestBaseline,
  );
  assertSelfTest(
    switchNew.violations.length === 2
      && switchNew.violations.some((item) => item.file === 'web/features/demo/New.tsx')
      && switchNew.violations.some((item) => item.file === 'web/features/demo/NewUi.tsx')
      && switchNew.staleBaselineFiles.length === 0,
    'rule 5 should flag new standalone antd/@/ui Switch and allow Form.Item-managed or baselined files',
  );
  const switchStale = checkStandaloneSwitchRatchet(
    [
      {
        relativePath: 'web/features/demo/Other.tsx',
        strippedSource: "import { AppSwitch } from '@/components/common/AppSwitch';",
      },
    ],
    switchTestBaseline,
  );
  assertSelfTest(
    switchStale.staleBaselineFiles.length === 1
      && switchStale.staleBaselineFiles[0] === 'web/features/demo/Legacy.tsx',
    'rule 5 should report stale baseline entries',
  );
  caseCount += 6;

  // Rule 6: modal width constants, presets and centered.
  const commonModalBad = checkModalSizes([
    {
      relativePath: 'web/features/demo/DemoCommonConfigModal.tsx',
      strippedSource: '<Modal open width={480} />',
    },
  ]);
  assertSelfTest(
    commonModalBad.length >= 1,
    'rule 6 should flag a common config modal without STANDARD_FORM_MODAL_WIDTH',
  );
  const commonModalGood = checkModalSizes([
    {
      relativePath: 'web/features/demo/DemoCommonConfigModal.tsx',
      strippedSource:
        "import { STANDARD_FORM_MODAL_WIDTH } from '@/components/common/modalLayout';\n<Modal centered width={STANDARD_FORM_MODAL_WIDTH} />",
    },
  ]);
  assertSelfTest(
    commonModalGood.length === 0,
    'rule 6 should allow a common config modal with the shared width and centered',
  );
  const promptModalBad = checkModalSizes([
    {
      relativePath: 'web/features/demo/DemoPromptModal.tsx',
      strippedSource:
        "import { STANDARD_FORM_MODAL_WIDTH } from '@/components/common/modalLayout';\n<Modal width={STANDARD_FORM_MODAL_WIDTH} />",
    },
  ]);
  assertSelfTest(promptModalBad.length === 1, 'rule 6 should require centered on prompt modals');
  const previewModalBad = checkModalSizes([
    {
      relativePath: 'web/features/demo/DemoConfigPreviewModal.tsx',
      strippedSource:
        "import { STANDARD_FORM_MODAL_WIDTH } from '@/components/common/modalLayout';\n<Modal centered width={STANDARD_FORM_MODAL_WIDTH} />",
    },
  ]);
  assertSelfTest(
    previewModalBad.length >= 1,
    'rule 6 should require CONFIG_PREVIEW_MODAL_WIDTH on config preview modals',
  );
  const previewModalGood = checkModalSizes([
    {
      relativePath: 'web/features/demo/DemoConfigPreviewModal.tsx',
      strippedSource:
        "import { CONFIG_PREVIEW_MODAL_WIDTH } from '@/components/common/configPreviewLayout';\n<Modal centered width={CONFIG_PREVIEW_MODAL_WIDTH} />",
    },
  ]);
  assertSelfTest(
    previewModalGood.length === 0,
    'rule 6 should allow a config preview modal with the shared width and centered',
  );
  const formPresetGood = checkModalSizes([
    {
      relativePath: 'web/features/demo/DemoCommonConfigModal.tsx',
      strippedSource: "import { Modal } from '@/ui';\n<Modal preset=\"form\" />",
    },
    {
      relativePath: 'web/features/demo/DemoPromptModal.tsx',
      strippedSource: "import { Modal } from '@/ui';\n<Modal preset=\"form\" />",
    },
  ]);
  assertSelfTest(
    formPresetGood.length === 0,
    'rule 6 should allow preset="form" on common-config and prompt modals',
  );
  const formPresetCenteredFalse = checkModalSizes([
    {
      relativePath: 'web/features/demo/DemoCommonConfigModal.tsx',
      strippedSource:
        "import { Modal } from '@/ui';\n<Modal preset=\"form\" centered={false} />",
    },
  ]);
  assertSelfTest(
    formPresetCenteredFalse.length === 1,
    'rule 6 should reject centered={false} alongside preset="form"',
  );
  const previewPresetGood = checkModalSizes([
    {
      relativePath: 'web/features/demo/DemoConfigPreviewModal.tsx',
      strippedSource: "import { Modal } from '@/ui';\n<Modal preset=\"preview\" />",
    },
  ]);
  assertSelfTest(
    previewPresetGood.length === 0,
    'rule 6 should allow preset="preview" on config preview modals',
  );
  const previewPresetCenteredFalse = checkModalSizes([
    {
      relativePath: 'web/features/demo/DemoConfigPreviewModal.tsx',
      strippedSource:
        "import { Modal } from '@/ui';\n<Modal preset=\"preview\" centered={false} />",
    },
  ]);
  assertSelfTest(
    previewPresetCenteredFalse.length === 1,
    'rule 6 should reject centered={false} alongside preset="preview"',
  );
  caseCount += 9;

  // Rule 8: @/ui single gateway and legacy direct-antd baseline.
  const newDirectAntd = checkAntdImportBoundary(
    [
      {
        relativePath: 'web/features/demo/New.tsx',
        strippedSource: "import { Button } from 'antd';",
      },
    ],
    new Set(),
  );
  assertSelfTest(
    newDirectAntd.violations.length === 1
      && newDirectAntd.violations[0].file === 'web/features/demo/New.tsx'
      && newDirectAntd.violations[0].reason.includes('禁止直接导入'),
    'rule 8 should reject a new direct antd import outside the boundary',
  );
  const newSubpathAntd = checkAntdImportBoundary(
    [
      {
        relativePath: 'web/features/demo/TableTypes.ts',
        strippedSource: "import type { ColumnsType } from 'antd/es/table';",
      },
    ],
    new Set(),
  );
  assertSelfTest(
    newSubpathAntd.violations.length === 1,
    'rule 8 should reject direct antd subpath imports too',
  );
  const boundaryAllowed = checkAntdImportBoundary(
    [
      {
        relativePath: 'web/ui/index.ts',
        strippedSource: "export { Button } from 'antd';",
      },
      {
        relativePath: 'web/components/common/AppButton/index.tsx',
        strippedSource: "import { Button } from 'antd';",
      },
      {
        relativePath: 'web/styles/themeTokens.ts',
        strippedSource: "import type { ThemeConfig } from 'antd';",
      },
      {
        relativePath: 'web/app/providers.tsx',
        strippedSource: "import { App } from 'antd';",
      },
      {
        relativePath: 'web/app/RecoveryApp.tsx',
        strippedSource: "import { Button } from 'antd';",
      },
      {
        relativePath: 'web/features/auth/PanelAuthGate.tsx',
        strippedSource: "import { Button } from 'antd';",
      },
    ],
    new Set(),
  );
  assertSelfTest(
    boundaryAllowed.violations.length === 0,
    'rule 8 should allow direct antd imports in permanent boundary files',
  );
  const baselineAllowed = checkAntdImportBoundary(
    [
      {
        relativePath: 'web/features/demo/Legacy.tsx',
        strippedSource: "import { Modal } from 'antd';",
      },
      {
        relativePath: 'web/features/demo/Migrated.tsx',
        strippedSource: "import { Button } from '@/ui';",
      },
    ],
    new Set(['web/features/demo/Legacy.tsx']),
  );
  assertSelfTest(
    baselineAllowed.violations.length === 0
      && baselineAllowed.staleBaselineFiles.length === 0,
    'rule 8 should allow baselined direct imports and @/ui imports',
  );
  const staleAntdBaseline = checkAntdImportBoundary(
    [
      {
        relativePath: 'web/features/demo/Migrated.tsx',
        strippedSource: "import { Button } from '@/ui';",
      },
    ],
    new Set(['web/features/demo/Legacy.tsx']),
  );
  assertSelfTest(
    staleAntdBaseline.violations.length === 0
      && staleAntdBaseline.staleBaselineFiles.length === 1
      && staleAntdBaseline.staleBaselineFiles[0] === 'web/features/demo/Legacy.tsx',
    'rule 8 should report stale baseline entries after a file migrates to @/ui',
  );
  caseCount += 5;

  return { caseCount, elapsedMs: performance.now() - startedAt };
}

/** Every relevant source file under web/, excluding web/test/. */
function collectWebFiles() {
  const collected = [];
  const stack = [webRoot];
  while (stack.length > 0) {
    const directory = stack.pop();
    for (const entry of readdirSync(directory, { withFileTypes: true })) {
      const fullPath = path.join(directory, entry.name);
      if (entry.isDirectory()) {
        if (entry.name === 'node_modules') {
          continue;
        }
        const relativeDirectory = path.relative(webRoot, fullPath).split(path.sep).join('/');
        if (relativeDirectory === 'test' || relativeDirectory.startsWith('test/')) {
          continue;
        }
        stack.push(fullPath);
      } else if (
        entry.isFile()
        && SOURCE_EXTENSIONS.some((extension) => entry.name.endsWith(extension))
      ) {
        collected.push(fullPath);
      }
    }
  }
  return collected.sort();
}

function main() {
  const startedAt = performance.now();
  const selfTest = runSelfTests();

  const violations = [];
  const scriptEntries = [];
  let styleFileCount = 0;
  let scriptFileCount = 0;

  for (const fullPath of collectWebFiles()) {
    const relativePath = `web/${path.relative(webRoot, fullPath).split(path.sep).join('/')}`;
    const source = readFileSync(fullPath, 'utf8').replace(/\r\n/g, '\n');
    const strippedSource = stripComments(source);
    const isStyleFile = fullPath.endsWith('.less') || fullPath.endsWith('.css');

    if (isStyleFile) {
      styleFileCount += 1;
      violations.push(...checkHexColors(relativePath, strippedSource));
      violations.push(...checkLineHeightOne(relativePath, strippedSource));
      violations.push(...checkFontFamily(relativePath, strippedSource));
      violations.push(...checkUndefinedVarsAndDeadSelectors(relativePath, strippedSource));
      violations.push(...checkDeprecatedControls(relativePath, strippedSource));
    } else {
      scriptFileCount += 1;
      violations.push(...checkUndefinedVarsAndDeadSelectors(relativePath, strippedSource));
      violations.push(...checkDeprecatedControls(relativePath, strippedSource));
      scriptEntries.push({ relativePath, strippedSource });
    }
  }

  const switchRatchet = checkStandaloneSwitchRatchet(scriptEntries);
  violations.push(...switchRatchet.violations);
  violations.push(...checkModalSizes(scriptEntries));

  const antdImportBaseline = loadAntdImportBaseline();
  const antdBoundary = checkAntdImportBoundary(scriptEntries, antdImportBaseline);
  violations.push(...antdBoundary.violations);

  if (
    violations.length > 0
    || switchRatchet.staleBaselineFiles.length > 0
    || antdBoundary.staleBaselineFiles.length > 0
  ) {
    console.error('Design system check failed (see DESIGN.md and web/styles/themeTokens.ts):\n');
    for (const item of violations) {
      console.error(`  ${item.file}:${item.line} — ${item.reason}`);
      console.error(`    替代: ${item.fix}`);
      console.error(`    参考: ${item.designReference}\n`);
    }
    if (switchRatchet.staleBaselineFiles.length > 0) {
      console.error(
        'LEGACY_STANDALONE_SWITCH_FILES lists files that no longer use a standalone antd <Switch> — remove these entries from the baseline:',
      );
      for (const file of switchRatchet.staleBaselineFiles) {
        console.error(`  - ${file}`);
      }
      console.error('');
    }
    if (antdBoundary.staleBaselineFiles.length > 0) {
      console.error(
        'scripts/legacy-antd-imports-baseline.json lists files that no longer import antd directly — remove these entries from the baseline:',
      );
      for (const file of antdBoundary.staleBaselineFiles) {
        console.error(`  - ${file}`);
      }
      console.error('');
    }
    process.exit(1);
  }

  const elapsedMs = performance.now() - startedAt;
  console.log(
    `Design system check passed (${styleFileCount} style files, ${scriptFileCount} script files scanned, ` +
      `${antdImportBaseline.size} legacy antd import files baselined, ${violations.length} violations, ` +
      `${elapsedMs.toFixed(0)}ms; self-test ${selfTest.caseCount} cases in ${selfTest.elapsedMs.toFixed(1)}ms).`,
  );
}

main();
