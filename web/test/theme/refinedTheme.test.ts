/// <reference types="node" />

import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import { theme as antdTheme } from 'antd';

import {
  THEME_CONTROL_HEIGHT,
  THEME_FONT_MONO,
  THEME_FONT_SANS,
  THEME_PALETTE,
  THEME_RADIUS,
  THEME_SWITCH_TOKENS,
  buildAntdTheme,
  getWindowBackgroundRgb,
} from '../../styles/themeTokens.ts';
import {
  extractCssBlock,
  listFilesRecursive,
  readRepoFile,
} from '../helpers/sourceText.ts';

const webRoot = fileURLToPath(new URL('../..', import.meta.url));
const webTestRoot = path.join(webRoot, 'test');

function isTestPath(filePath: string): boolean {
  return filePath.startsWith(`${webTestRoot}${path.sep}`);
}

function relativeWebPath(filePath: string): string {
  return path.relative(webRoot, filePath).split(path.sep).join('/');
}

/** Strip CSS/Less comments while preserving line numbers. */
function stripStyleComments(source: string): string {
  return source
    .replace(/\/\*[\s\S]*?\*\//g, (comment) => comment.replace(/[^\n]/g, ' '))
    .split('\n')
    .map((line) => line.replace(/(^|\s)\/\/.*$/, '$1'))
    .join('\n');
}

function parseCssVariables(block: string): Record<string, string> {
  const variables: Record<string, string> = {};
  for (const line of block.split('\n')) {
    const match = /^\s*(--[\w-]+)\s*:\s*([^;]+);\s*$/.exec(line);
    if (match) {
      variables[match[1]] = match[2].trim();
    }
  }
  return variables;
}

function parseFrontmatterSection(frontmatter: string, sectionName: string): Record<string, string> {
  const entries: Record<string, string> = {};
  const lines = frontmatter.split('\n');
  const sectionStart = lines.findIndex((line) => line.trim() === `${sectionName}:`);
  assert.notEqual(sectionStart, -1, `DESIGN.md frontmatter is missing ${sectionName}`);
  for (let index = sectionStart + 1; index < lines.length; index += 1) {
    const line = lines[index];
    if (line.trim() === '') continue;
    if (!/^\s/.test(line)) break;
    const match = /^\s{2}([\w-]+):\s*(.+?)\s*$/.exec(line);
    if (match) {
      entries[match[1]] = match[2].replace(/^['"]|['"]$/g, '');
    }
  }
  return entries;
}

test('themeTokens exposes the refined runtime palette, typography, radius and control scale', () => {
  assert.equal(THEME_PALETTE.light.primary, '#1890ff');
  assert.equal(THEME_PALETTE.light.primaryBtn, '#096dd9');
  assert.equal(THEME_PALETTE.light.primaryBtnHover, '#0958d9');
  assert.equal(THEME_PALETTE.light.primaryBtnActive, '#0050b3');
  assert.equal(THEME_PALETTE.light.bgLayout, '#f4f4f6');
  assert.equal(THEME_PALETTE.light.bgContainer, '#ffffff');
  assert.equal(THEME_PALETTE.light.bgElevated, '#f9f9fb');
  assert.equal(THEME_PALETTE.light.bgDialog, '#ffffff');
  assert.equal(THEME_PALETTE.light.textPrimary, '#1c1c21');
  assert.equal(THEME_PALETTE.light.textSecondary, '#4b4b53');
  assert.equal(THEME_PALETTE.light.textTertiary, '#68686f');

  assert.equal(THEME_PALETTE.dark.primary, '#177ddc');
  assert.equal(THEME_PALETTE.dark.primaryBtn, '#1668dc');
  assert.equal(THEME_PALETTE.dark.primaryBtnHover, '#1554ad');
  assert.equal(THEME_PALETTE.dark.primaryBtnActive, '#15417e');
  assert.equal(THEME_PALETTE.dark.bgLayout, '#1a1a1e');
  assert.equal(THEME_PALETTE.dark.bgContainer, '#232327');
  assert.equal(THEME_PALETTE.dark.bgElevated, '#2a2a30');
  assert.equal(THEME_PALETTE.dark.bgDialog, '#2a2a30');
  assert.equal(THEME_PALETTE.dark.textPrimary, '#ededf1');
  assert.equal(THEME_PALETTE.dark.textSecondary, '#b9b9c1');
  assert.equal(THEME_PALETTE.dark.textTertiary, '#94949f');

  assert.match(THEME_FONT_SANS, /sans-serif$/);
  assert.match(THEME_FONT_MONO, /monospace$/);

  assert.equal(THEME_RADIUS.control, 7);
  assert.equal(THEME_RADIUS.card, 12);
  assert.equal(THEME_CONTROL_HEIGHT.md, 28);
  assert.equal(THEME_CONTROL_HEIGHT.sm, 24);
  assert.equal(THEME_CONTROL_HEIGHT.lg, 32);
  assert.deepEqual(THEME_SWITCH_TOKENS, {
    trackHeight: 19,
    trackMinWidth: 32,
    trackPadding: 2,
    handleSize: 15,
    trackHeightSM: 16,
    trackMinWidthSM: 28,
    handleSizeSM: 12,
  });

  assert.deepEqual(getWindowBackgroundRgb('light'), { r: 255, g: 255, b: 255 });
  assert.deepEqual(getWindowBackgroundRgb('dark'), { r: 35, g: 35, b: 39 });
});

test('buildAntdTheme maps the refined tokens for light and dark themes', () => {
  for (const resolvedTheme of ['light', 'dark'] as const) {
    const palette = THEME_PALETTE[resolvedTheme];
    const isDark = resolvedTheme === 'dark';
    const config = buildAntdTheme(resolvedTheme);

    assert.equal(
      config.algorithm,
      isDark ? antdTheme.darkAlgorithm : antdTheme.defaultAlgorithm,
    );
    assert.equal(config.token?.colorPrimary, THEME_PALETTE.light.primary);
    assert.equal(config.token?.fontFamily, THEME_FONT_SANS);
    assert.equal(config.token?.fontFamilyCode, THEME_FONT_MONO);
    assert.equal(config.token?.fontSize, 13);
    assert.equal(config.token?.borderRadius, THEME_RADIUS.control);
    assert.equal(config.token?.borderRadiusSM, THEME_RADIUS.sm);
    assert.equal(config.token?.borderRadiusLG, THEME_RADIUS.card);
    assert.equal(config.token?.controlHeight, THEME_CONTROL_HEIGHT.md);
    assert.equal(config.token?.controlHeightSM, THEME_CONTROL_HEIGHT.sm);
    assert.equal(config.token?.controlHeightLG, THEME_CONTROL_HEIGHT.lg);
    assert.equal(config.token?.colorBgLayout, palette.bgLayout);
    assert.equal(config.token?.colorBgContainer, palette.bgContainer);
    assert.equal(config.token?.colorBgElevated, palette.bgElevated);
    assert.equal(config.token?.colorBorder, palette.border);
    assert.equal(config.token?.colorBorderSecondary, palette.borderSecondary);
    assert.equal(config.token?.colorText, palette.textPrimary);
    assert.equal(config.token?.colorTextSecondary, palette.textSecondary);
    assert.equal(config.token?.colorTextTertiary, palette.textTertiary);

    const components = config.components ?? {};

    const button = components.Button;
    assert.equal(button?.colorPrimary, palette.primaryBtn);
    assert.equal(button?.colorPrimaryHover, palette.primaryBtnHover);
    assert.equal(button?.colorPrimaryActive, palette.primaryBtnActive);
    assert.equal(button?.controlHeight, THEME_CONTROL_HEIGHT.md);
    assert.equal(button?.controlHeightSM, THEME_CONTROL_HEIGHT.sm);
    assert.equal(button?.controlHeightLG, THEME_CONTROL_HEIGHT.lg);
    assert.equal(button?.contentFontSize, 12);
    assert.equal(button?.contentFontSizeSM, 12);
    assert.equal(button?.contentFontSizeLG, 13);
    assert.equal(button?.borderRadius, THEME_RADIUS.control);
    assert.equal(button?.borderRadiusSM, THEME_RADIUS.controlSm);
    assert.equal(button?.primaryShadow, 'none');
    assert.equal(
      button?.defaultShadow,
      isDark ? 'none' : '0 1px 1px rgba(0, 0, 0, 0.04)',
    );

    assert.deepEqual(components.Switch, THEME_SWITCH_TOKENS);
    assert.equal(components.Form?.itemMarginBottom, 14);

    for (const inputComponent of [components.Input, components.InputNumber]) {
      assert.equal(inputComponent?.controlHeight, THEME_CONTROL_HEIGHT.md);
      assert.equal(inputComponent?.controlHeightSM, THEME_CONTROL_HEIGHT.inputSm);
      assert.equal(inputComponent?.borderRadius, THEME_RADIUS.control);
      assert.equal(inputComponent?.borderRadiusSM, THEME_RADIUS.controlSm);
      assert.equal(inputComponent?.fontSize, 12.5);
      assert.equal(inputComponent?.inputFontSize, 12.5);
    }

    assert.equal(components.Select?.controlHeight, THEME_CONTROL_HEIGHT.md);
    assert.equal(components.Select?.controlHeightSM, THEME_CONTROL_HEIGHT.inputSm);
    assert.equal(components.Select?.borderRadius, THEME_RADIUS.control);
    assert.equal(components.Select?.borderRadiusSM, THEME_RADIUS.controlSm);
    assert.equal(components.Select?.fontSize, 12.5);
    assert.equal(components.Select?.optionFontSize, 12.5);
    assert.equal(components.Select?.optionActiveBg, palette.bgHover);
    assert.equal(components.Select?.optionSelectedBg, palette.bgSelected);
    assert.equal(components.Select?.colorBgElevated, palette.bgDialog);
    assert.equal(components.Dropdown?.colorBgElevated, palette.bgDialog);
    assert.equal(components.Popover?.colorBgElevated, palette.bgDialog);
    assert.equal(components.DatePicker?.colorBgElevated, palette.bgDialog);

    assert.equal(components.Card?.borderRadiusLG, THEME_RADIUS.card);
    assert.equal(components.Card?.headerFontSize, 14);
    assert.equal(components.Descriptions?.borderRadiusLG, THEME_RADIUS.table);
    assert.equal(components.Table?.fontSize, 12.5);
    assert.equal(components.Table?.headerBorderRadius, THEME_RADIUS.table);
    assert.equal(components.Tag?.borderRadiusSM, THEME_RADIUS.sm);
    assert.equal(components.Modal?.borderRadiusLG, THEME_RADIUS.modal);
    assert.equal(components.Modal?.titleFontSize, 15);
    assert.equal(components.Modal?.contentBg, palette.bgDialog);
    assert.equal(components.Drawer?.colorBgElevated, palette.bgDialog);
  }
});

test('entry providers consume buildAntdTheme without hardcoded brand hex', () => {
  const entryFiles = [
    'web/app/providers.tsx',
    'web/app/RecoveryApp.tsx',
    'web/features/auth/PanelAuthGate.tsx',
  ];

  for (const entryFile of entryFiles) {
    const source = readRepoFile(entryFile);
    assert.match(
      source,
      /import \{[^}]*buildAntdTheme[^}]*\} from '@\/styles\/themeTokens';/,
      `${entryFile} should import buildAntdTheme from the theme token module`,
    );
    assert.match(
      source,
      /buildAntdTheme\(/,
      `${entryFile} should consume buildAntdTheme`,
    );
    assert.doesNotMatch(
      source,
      /#1890ff/i,
      `${entryFile} must not hardcode the brand primary`,
    );
  }

  const providersSource = readRepoFile('web/app/providers.tsx');
  assert.match(providersSource, /getWindowBackgroundRgb\(resolvedTheme\)/);
  assert.doesNotMatch(providersSource, /uiSurfaceStyle|ui_surface_style|data-surface/);
});

test('App.css :root and dark theme variables match themeTokens exactly', () => {
  const appCssSource = readRepoFile('web/App.css');
  const lightVariables = parseCssVariables(extractCssBlock(appCssSource, ':root'));
  const darkVariables = parseCssVariables(
    extractCssBlock(appCssSource, "[data-theme='dark']"),
  );

  const expectedLightVariables: Record<string, string> = {
    '--color-bg-base': THEME_PALETTE.light.bgBase,
    '--color-bg-container': THEME_PALETTE.light.bgContainer,
    '--color-bg-layout': THEME_PALETTE.light.bgLayout,
    '--color-bg-elevated': THEME_PALETTE.light.bgElevated,
    '--color-bg-dialog': THEME_PALETTE.light.bgDialog,
    '--color-bg-hover': THEME_PALETTE.light.bgHover,
    '--color-bg-selected': THEME_PALETTE.light.bgSelected,
    '--color-text-primary': THEME_PALETTE.light.textPrimary,
    '--color-text-secondary': THEME_PALETTE.light.textSecondary,
    '--color-text-tertiary': THEME_PALETTE.light.textTertiary,
    '--color-border': THEME_PALETTE.light.border,
    '--color-border-secondary': THEME_PALETTE.light.borderSecondary,
    '--color-border-card': THEME_PALETTE.light.border,
    '--color-border-control': THEME_PALETTE.light.borderControl,
    '--color-primary': THEME_PALETTE.light.primary,
    '--color-primary-btn': THEME_PALETTE.light.primaryBtn,
    '--color-primary-btn-hover': THEME_PALETTE.light.primaryBtnHover,
    '--color-primary-btn-active': THEME_PALETTE.light.primaryBtnActive,
    '--font-sans': THEME_FONT_SANS,
    '--font-mono': THEME_FONT_MONO,
  };
  for (const [variableName, expectedValue] of Object.entries(expectedLightVariables)) {
    assert.equal(
      lightVariables[variableName],
      expectedValue,
      `:root ${variableName} should match themeTokens`,
    );
  }

  const expectedDarkVariables: Record<string, string> = {
    '--color-bg-base': THEME_PALETTE.dark.bgBase,
    '--color-bg-container': THEME_PALETTE.dark.bgContainer,
    '--color-bg-layout': THEME_PALETTE.dark.bgLayout,
    '--color-bg-elevated': THEME_PALETTE.dark.bgElevated,
    '--color-bg-dialog': THEME_PALETTE.dark.bgDialog,
    '--color-bg-hover': THEME_PALETTE.dark.bgHover,
    '--color-bg-selected': THEME_PALETTE.dark.bgSelected,
    '--color-text-primary': THEME_PALETTE.dark.textPrimary,
    '--color-text-secondary': THEME_PALETTE.dark.textSecondary,
    '--color-text-tertiary': THEME_PALETTE.dark.textTertiary,
    '--color-border': THEME_PALETTE.dark.border,
    '--color-border-secondary': THEME_PALETTE.dark.borderSecondary,
    '--color-border-card': THEME_PALETTE.dark.border,
    '--color-border-control': THEME_PALETTE.dark.borderControl,
    '--color-primary': THEME_PALETTE.dark.primary,
    '--color-primary-btn': THEME_PALETTE.dark.primaryBtn,
    '--color-primary-btn-hover': THEME_PALETTE.dark.primaryBtnHover,
    '--color-primary-btn-active': THEME_PALETTE.dark.primaryBtnActive,
  };
  for (const [variableName, expectedValue] of Object.entries(expectedDarkVariables)) {
    assert.equal(
      darkVariables[variableName],
      expectedValue,
      `[data-theme='dark'] ${variableName} should match themeTokens`,
    );
  }

  assert.doesNotMatch(appCssSource, /data-surface/);
});

test('DESIGN.md frontmatter matches the runtime theme tokens', () => {
  const designDoc = readRepoFile('DESIGN.md');
  const frontmatterMatch = /^---\n([\s\S]*?)\n---\n/.exec(designDoc);
  assert.ok(frontmatterMatch, 'DESIGN.md must start with YAML frontmatter');
  const frontmatter = frontmatterMatch[1];

  const colors = parseFrontmatterSection(frontmatter, 'colors');
  assert.equal(colors.primary, THEME_PALETTE.light.primary);
  assert.equal(colors.primaryButton, THEME_PALETTE.light.primaryBtn);
  assert.equal(colors.background, THEME_PALETTE.light.bgLayout);
  assert.equal(colors.surface, THEME_PALETTE.light.bgContainer);
  assert.equal(colors.text, THEME_PALETTE.light.textPrimary);
  assert.equal(colors.textSecondary, THEME_PALETTE.light.textSecondary);
  assert.equal(colors.textTertiary, THEME_PALETTE.light.textTertiary);

  const rounded = parseFrontmatterSection(frontmatter, 'rounded');
  assert.equal(rounded.control, `${THEME_RADIUS.control}px`);
  assert.equal(rounded.card, `${THEME_RADIUS.card}px`);
});

test('App.css applies refined typography and the card outline globally', () => {
  const appCssSource = readRepoFile('web/App.css');

  const bodyBlock = extractCssBlock(appCssSource, 'body');
  assert.match(bodyBlock, /font-family:\s*var\(--font-sans\);/);
  assert.match(bodyBlock, /font-size:\s*13px;/);
  assert.match(bodyBlock, /line-height:\s*1\.45;/);
  assert.match(bodyBlock, /color:\s*var\(--color-text-primary\);/);

  const codeBlock = extractCssBlock(appCssSource, 'code,\npre,\nkbd');
  assert.match(codeBlock, /font-family:\s*var\(--font-mono\);/);

  const cardBlock = extractCssBlock(appCssSource, '.ant-card');
  assert.match(cardBlock, /border-color:\s*var\(--color-border-card\);/);
});

test('App.css rounds bordered tables symmetrically on all four corners', () => {
  const appCssSource = readRepoFile('web/App.css');

  const containerBlock = extractCssBlock(
    appCssSource,
    '.ant-table-wrapper .ant-table-bordered > .ant-table-container:last-child',
  );
  assert.match(
    containerBlock,
    /border: var\(--ant-line-width, 1px\) var\(--ant-line-type, solid\) var\(--ant-table-border-color, #d4d4dc\);/,
  );
  assert.match(containerBlock, /border-radius: var\(--ant-table-header-border-radius, 8px\);/);

  const wrappersBlock = extractCssBlock(
    appCssSource,
    '.ant-table-wrapper .ant-table-bordered > .ant-table-container:last-child > .ant-table-content,\n'
      + '.ant-table-wrapper .ant-table-bordered > .ant-table-container:last-child > .ant-table-body',
  );
  assert.match(wrappersBlock, /border-end-start-radius: var\(--ant-table-header-border-radius, 8px\);/);
  assert.match(wrappersBlock, /border-end-end-radius: var\(--ant-table-header-border-radius, 8px\);/);

  const outerCellBorderBlock = extractCssBlock(
    appCssSource,
    '.ant-table-wrapper .ant-table-bordered > .ant-table-container:last-child > :is(.ant-table-content, .ant-table-body, .ant-table-header) > table > :is(thead, tbody, tfoot) > tr > *:last-child',
  );
  assert.match(outerCellBorderBlock, /border-inline-end: 0;/);

  const lastRowBlock = extractCssBlock(
    appCssSource,
    '.ant-table-wrapper .ant-table-bordered > .ant-table-container:last-child > :is(.ant-table-content, .ant-table-body) > table > :is(tbody, tfoot):last-child > tr:last-child > *',
  );
  assert.match(lastRowBlock, /border-bottom: 0;/);

  const lastRowFirstCellBlock = extractCssBlock(
    appCssSource,
    '.ant-table-wrapper .ant-table-bordered > .ant-table-container:last-child > :is(.ant-table-content, .ant-table-body) > table > :is(tbody, tfoot):last-child > tr:last-child > *:first-child',
  );
  assert.match(
    lastRowFirstCellBlock,
    /border-end-start-radius: var\(--ant-table-header-border-radius, 8px\);/,
  );

  const lastRowLastCellBlock = extractCssBlock(
    appCssSource,
    '.ant-table-wrapper .ant-table-bordered > .ant-table-container:last-child > :is(.ant-table-content, .ant-table-body) > table > :is(tbody, tfoot):last-child > tr:last-child > *:last-child',
  );
  assert.match(
    lastRowLastCellBlock,
    /border-end-end-radius: var\(--ant-table-header-border-radius, 8px\);/,
  );
});

test('the surface style switch stays removed from settings API, store, settings page and providers', () => {
  const remnantPattern =
    /ui_surface_style|UiSurfaceStyle|uiSurfaceStyle|data-surface|settings\.uiSurfaceStyle|uiSurface(Row|LabelGroup|Hint|Segmented)/;

  const settingsPageSource = readRepoFile('web/features/settings/pages/GeneralSettingsPage.tsx');
  assert.doesNotMatch(readRepoFile('web/services/settingsApi.ts'), remnantPattern);
  assert.doesNotMatch(readRepoFile('web/stores/settingsStore.ts'), remnantPattern);
  assert.doesNotMatch(settingsPageSource, remnantPattern);
  assert.doesNotMatch(settingsPageSource, /SegmentedTabs/);
  assert.doesNotMatch(
    readRepoFile('web/features/settings/pages/GeneralSettingsPage.module.less'),
    /uiSurface/,
  );
  assert.doesNotMatch(
    readRepoFile('web/app/providers.tsx'),
    /uiSurfaceStyle|ui_surface_style|data-surface/,
  );
});

test('GeneralSettingsPage gives every AppSwitch an accessible name', () => {
  const generalSettingsSource = readRepoFile(
    'web/features/settings/pages/GeneralSettingsPage.tsx',
  );
  const appSwitchTags = generalSettingsSource.match(/<AppSwitch[\s\S]*?\/>/g) ?? [];
  assert.ok(appSwitchTags.length > 0, 'Expected AppSwitch controls on the settings page');

  for (const switchTag of appSwitchTags) {
    assert.match(
      switchTag,
      /ariaLabel=\{t\('[^']+'\)\}/,
      `AppSwitch is missing an ariaLabel: ${switchTag}`,
    );
  }
});

test('web styles declare no raw font-family stacks', () => {
  const styleFiles = listFilesRecursive(webRoot, ['.less', '.css']).filter(
    (filePath) => !isTestPath(filePath),
  );
  assert.ok(styleFiles.length > 0, 'Expected style files under web/');

  const offenders: string[] = [];
  for (const filePath of styleFiles) {
    const lines = stripStyleComments(
      readFileSync(filePath, 'utf8').replace(/\r\n/g, '\n'),
    ).split('\n');
    lines.forEach((line, index) => {
      const match = /font-family\s*:\s*([^;]+);?/.exec(line);
      if (!match) return;
      const value = match[1].trim();
      const referencesThemeFont = /^var\(--font-[\w-]+/.test(value);
      if (!referencesThemeFont && value !== 'inherit') {
        offenders.push(`${relativeWebPath(filePath)}:${index + 1} ${line.trim()}`);
      }
    });
  }

  assert.deepEqual(offenders, []);
});

test('web sources never reference undefined theme variables', () => {
  const sourceFiles = listFilesRecursive(webRoot, ['.less', '.css', '.ts', '.tsx']).filter(
    (filePath) => !isTestPath(filePath),
  );
  assert.ok(sourceFiles.length > 0, 'Expected source files under web/');

  const undefinedVariablePatterns = [
    /var\(--color-text(?:\s*,|\))/,
    /var\(--font-family-mono/,
  ];
  const offenders: string[] = [];
  for (const filePath of sourceFiles) {
    const isStyleFile = filePath.endsWith('.less') || filePath.endsWith('.css');
    const rawSource = readFileSync(filePath, 'utf8').replace(/\r\n/g, '\n');
    const source = isStyleFile ? stripStyleComments(rawSource) : rawSource;
    source.split('\n').forEach((line, index) => {
      if (undefinedVariablePatterns.some((pattern) => pattern.test(line))) {
        offenders.push(`${relativeWebPath(filePath)}:${index + 1} ${line.trim()}`);
      }
    });
  }

  assert.deepEqual(offenders, []);
});

test('web styles never reference removed antd v5 selectors', () => {
  const styleFiles = listFilesRecursive(webRoot, ['.less', '.css']).filter(
    (filePath) => !isTestPath(filePath),
  );
  assert.ok(styleFiles.length > 0, 'Expected style files under web/');

  const deadSelectorPatterns = [/\.ant-collapse-content\b/, /\.ant-select-selector\b/];
  const offenders: string[] = [];
  for (const filePath of styleFiles) {
    const source = stripStyleComments(
      readFileSync(filePath, 'utf8').replace(/\r\n/g, '\n'),
    );
    source.split('\n').forEach((line, index) => {
      if (deadSelectorPatterns.some((pattern) => pattern.test(line))) {
        offenders.push(`${relativeWebPath(filePath)}:${index + 1} ${line.trim()}`);
      }
    });
  }

  assert.deepEqual(offenders, []);
});
