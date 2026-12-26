/// <reference types="node" />

import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';

const readSource = (relativePath: string) =>
  readFileSync(new URL(relativePath, import.meta.url), 'utf8').replace(/\r\n/g, '\n');

const escapeRegExp = (value: string) => value.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');

function findCssBlock(
  source: string,
  selector: string,
): { block: string; start: number; end: number } {
  const match = new RegExp(`^${escapeRegExp(selector)}\\s*\\{`, 'm').exec(source);
  assert.ok(match, `Missing CSS block: ${selector}`);
  const blockStart = match.index;
  const braceStart = source.indexOf('{', blockStart);
  let depth = 0;
  for (let index = braceStart; index < source.length; index += 1) {
    if (source[index] === '{') {
      depth += 1;
    } else if (source[index] === '}') {
      depth -= 1;
      if (depth === 0) {
        return { block: source.slice(blockStart, index + 1), start: blockStart, end: index + 1 };
      }
    }
  }
  throw new Error(`Unclosed CSS block: ${selector}`);
}

const extractCssBlock = (source: string, selector: string) => findCssBlock(source, selector).block;

function extractPropertyBlock(source: string, propertyName: string): string {
  const startMarker = `${propertyName}: {`;
  const startIndex = source.indexOf(startMarker);
  assert.notEqual(startIndex, -1, `Missing property block: ${propertyName}`);
  const braceStart = source.indexOf('{', startIndex);
  let depth = 0;
  for (let index = braceStart; index < source.length; index += 1) {
    if (source[index] === '{') {
      depth += 1;
    } else if (source[index] === '}') {
      depth -= 1;
      if (depth === 0) {
        return source.slice(braceStart + 1, index);
      }
    }
  }
  throw new Error(`Unclosed property block: ${propertyName}`);
}

function sliceBetween(source: string, startMarker: string, endMarker: string): string {
  const startIndex = source.indexOf(startMarker);
  assert.notEqual(startIndex, -1, `Missing source marker: ${startMarker}`);
  const endIndex = source.indexOf(endMarker, startIndex + startMarker.length);
  assert.notEqual(endIndex, -1, `Missing source marker: ${endMarker}`);
  return source.slice(startIndex, endIndex);
}

const settingsApiSource = readSource('../../services/settingsApi.ts');
const settingsStoreSource = readSource('../../stores/settingsStore.ts');
const providersSource = readSource('../../app/providers.tsx');
const appCssSource = readSource('../../App.css');
const generalSettingsSource = readSource('../../features/settings/pages/GeneralSettingsPage.tsx');
const generalSettingsStyles = readSource(
  '../../features/settings/pages/GeneralSettingsPage.module.less',
);
const zhLocale = JSON.parse(readSource('../../i18n/locales/zh-CN.json'));
const enLocale = JSON.parse(readSource('../../i18n/locales/en-US.json'));

test('App.css defines the refined light and dark palettes on :root and [data-theme="dark"] with no data-surface selectors', () => {
  const lightRoot = extractCssBlock(appCssSource, ':root');
  assert.match(lightRoot, /--color-bg-container: #ffffff;/);
  assert.match(lightRoot, /--color-bg-layout: #f4f4f6;/);
  assert.match(lightRoot, /--color-bg-elevated: #f9f9fb;/);
  assert.match(lightRoot, /--color-text-primary: #1c1c21;/);
  assert.match(lightRoot, /--color-text-secondary: #4b4b53;/);
  assert.match(lightRoot, /--color-border: #e3e3e8;/);
  assert.match(lightRoot, /--color-border-card: #e3e3e8;/);
  assert.match(lightRoot, /--color-primary: #1890ff;/);
  assert.match(lightRoot, /--shadow-card: 0 1px 2px rgba\(15, 23, 42, 0\.04\);/);
  assert.match(lightRoot, /--shadow-card-sm: 0 1px 2px rgba\(15, 23, 42, 0\.04\);/);
  assert.match(lightRoot, /--shadow-card-sm-hover: 0 3px 10px rgba\(15, 23, 42, 0\.07\);/);
  assert.match(lightRoot, /--font-sans: [^;]*sans-serif;/);
  assert.match(lightRoot, /--font-mono: [^;]*monospace;/);

  const darkRoot = extractCssBlock(appCssSource, "[data-theme='dark']");
  assert.match(darkRoot, /--color-bg-layout: #1a1a1e;/);
  assert.match(darkRoot, /--color-bg-container: #232327;/);
  assert.match(darkRoot, /--color-bg-elevated: #2a2a30;/);
  assert.match(darkRoot, /--color-text-primary: #ededf1;/);
  assert.match(darkRoot, /--color-border: #333339;/);
  assert.match(darkRoot, /--color-border-card: #333339;/);
  // Dark primary must match the antd darkAlgorithm colorPrimary token (#177ddc).
  assert.match(darkRoot, /--color-primary: #177ddc;/);
  assert.doesNotMatch(darkRoot, /--color-primary: #1668dc;/);
  assert.match(darkRoot, /--shadow-card: none;/);
  assert.match(darkRoot, /--shadow-card-hover: 0 2px 8px rgba\(0, 0, 0, 0\.32\);/);
  assert.match(darkRoot, /--shadow-card-sm: none;/);

  assert.doesNotMatch(appCssSource, /data-surface/);
  assert.doesNotMatch(appCssSource, /classic/i);
});

test('App.css applies refined typography, card outline, and inline collapse border globally with modal overflow hidden after it', () => {
  const bodyBlock = extractCssBlock(appCssSource, 'body');
  assert.match(bodyBlock, /font-family: var\(--font-sans\);/);
  assert.match(bodyBlock, /font-size: 13px;/);
  assert.match(bodyBlock, /line-height: 1\.45;/);
  assert.match(bodyBlock, /color: var\(--color-text-primary\);/);

  const codeBlock = extractCssBlock(appCssSource, 'code,\npre,\nkbd');
  assert.match(codeBlock, /font-family: var\(--font-mono\);/);

  const cardBlock = extractCssBlock(appCssSource, '.ant-card');
  assert.match(cardBlock, /border-color: var\(--color-border-card\);/);

  const baseCollapse = findCssBlock(appCssSource, '.ant-collapse');
  assert.match(baseCollapse.block, /border: 1px solid var\(--color-border\);/);
  assert.match(baseCollapse.block, /box-shadow: var\(--shadow-container\);/);
  assert.match(baseCollapse.block, /overflow: visible;/);
  assert.match(baseCollapse.block, /overflow: clip;/);
  assert.doesNotMatch(baseCollapse.block, /border: none;/);

  const modalCollapse = findCssBlock(
    appCssSource,
    '.ant-modal .ant-collapse,\n.ant-drawer .ant-collapse',
  );
  assert.match(modalCollapse.block, /overflow: hidden;/);
  assert.ok(
    modalCollapse.start > baseCollapse.start,
    'The modal/drawer collapse overflow override must come after the base .ant-collapse rule',
  );
});

test('providers.tsx always returns the unified refined Ant Design theme and has no surface switch remnants', () => {
  assert.doesNotMatch(providersSource, /data-surface/);
  assert.doesNotMatch(providersSource, /uiSurfaceStyle|ui_surface_style/);
  assert.doesNotMatch(providersSource, /classic/i);

  const themeMemo = sliceBetween(
    providersSource,
    'const antdThemeConfig = React.useMemo<ThemeConfig>(() => {',
    '}, [resolvedTheme]);',
  );
  assert.match(themeMemo, /token: \{\s*\.\.\.refinedThemeBaseToken,/);
  assert.match(themeMemo, /colorBgLayout: isDark \? '#1a1a1e' : '#f4f4f6',/);
  assert.match(themeMemo, /colorBgContainer: isDark \? '#232327' : '#ffffff',/);
  assert.match(themeMemo, /colorBgElevated: isDark \? '#2a2a30' : '#f9f9fb',/);
  assert.match(themeMemo, /colorBorder: isDark \? '#333339' : '#e3e3e8',/);
  assert.match(themeMemo, /colorBorderSecondary: isDark \? '#42424b' : '#d4d4dc',/);
  assert.match(themeMemo, /colorText: isDark \? '#ededf1' : '#1c1c21',/);
  assert.match(themeMemo, /colorTextSecondary: isDark \? '#b9b9c1' : '#4b4b53',/);
  assert.match(themeMemo, /colorTextTertiary: isDark \? '#94949f' : '#68686f',/);

  const switchTokens = extractPropertyBlock(themeMemo, 'Switch');
  // 32×19 default scale.
  assert.match(switchTokens, /trackHeight: 19,/);
  assert.match(switchTokens, /trackMinWidth: 32,/);
  assert.match(switchTokens, /trackPadding: 2,/);
  assert.match(switchTokens, /handleSize: 15,/);
  // 28×16 compact scale.
  assert.match(switchTokens, /trackHeightSM: 16,/);
  assert.match(switchTokens, /trackMinWidthSM: 28,/);
  assert.match(switchTokens, /handleSizeSM: 12,/);

  const buttonTokens = extractPropertyBlock(themeMemo, 'Button');
  // Button-level primary matches AppButton variant="primary" (contrast 5.00:1
  // light, 5.19:1 dark) while the global seed stays #1890ff.
  assert.match(buttonTokens, /colorPrimary: isDark \? '#1668dc' : '#096dd9',/);
  assert.match(buttonTokens, /colorPrimaryHover: isDark \? '#1554ad' : '#0958d9',/);
  assert.match(buttonTokens, /colorPrimaryActive: isDark \? '#15417e' : '#0050b3',/);
  assert.match(buttonTokens, /controlHeight: 28,/);
  assert.match(buttonTokens, /controlHeightSM: 24,/);
  assert.match(buttonTokens, /controlHeightLG: 32,/);
  assert.match(buttonTokens, /contentFontSize: 12,/);
  assert.match(buttonTokens, /contentFontSizeSM: 12,/);
  assert.match(buttonTokens, /contentFontSizeLG: 13,/);
  assert.match(buttonTokens, /borderRadius: 7,/);
  assert.match(buttonTokens, /borderRadiusSM: 6,/);
  assert.match(buttonTokens, /primaryShadow: 'none',/);
  assert.match(buttonTokens, /defaultShadow: isDark \? 'none' : '0 1px 1px rgba\(0, 0, 0, 0\.04\)',/);

  const inputTokens = extractPropertyBlock(themeMemo, 'Input');
  assert.match(inputTokens, /controlHeight: 28,/);
  assert.match(inputTokens, /controlHeightSM: 26,/);
  assert.match(inputTokens, /borderRadius: 7,/);
  assert.match(inputTokens, /borderRadiusSM: 6,/);
  assert.match(inputTokens, /fontSize: 12\.5,/);
  assert.match(inputTokens, /inputFontSize: 12\.5,/);

  const selectTokens = extractPropertyBlock(themeMemo, 'Select');
  assert.match(selectTokens, /controlHeight: 28,/);
  assert.match(selectTokens, /controlHeightSM: 26,/);
  assert.match(selectTokens, /borderRadius: 7,/);
  assert.match(selectTokens, /borderRadiusSM: 6,/);
  assert.match(selectTokens, /fontSize: 12\.5,/);
  assert.match(selectTokens, /optionFontSize: 12\.5,/);

  // Embedded surfaces use the 8px inner radius: bordered tables derive
  // `tableRadius` from headerBorderRadius, and bordered descriptions read
  // borderRadiusLG directly.
  const descriptionsTokens = extractPropertyBlock(themeMemo, 'Descriptions');
  assert.match(descriptionsTokens, /borderRadiusLG: 8,/);

  const tableTokens = extractPropertyBlock(themeMemo, 'Table');
  assert.match(tableTokens, /fontSize: 12\.5,/);
  assert.match(tableTokens, /headerBorderRadius: 8,/);

  assert.match(providersSource, /\}, \[resolvedTheme\]\);/);

  const windowBackgroundEffect = sliceBetween(
    providersSource,
    '// Set window background color for macOS titlebar',
    '// Sync i18n language when app language changes',
  );
  assert.match(
    windowBackgroundEffect,
    /const bgColor = resolvedTheme === 'dark'\s*\?\s*\{ r: 35, g: 35, b: 39 \}\s*:\s*\{ r: 255, g: 255, b: 255 \};/,
  );
  assert.match(windowBackgroundEffect, /\}, \[resolvedTheme, themeInitialized, runtimeMode\]\);/);
  assert.doesNotMatch(windowBackgroundEffect, /uiSurfaceStyle|classic|r: 31/);
});

test('App.css rounds bordered tables symmetrically on all four corners', () => {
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

test('the surface style switch is removed from settings API, store, settings page and locales', () => {
  const remnantPattern =
    /ui_surface_style|UiSurfaceStyle|uiSurfaceStyle|data-surface|settings\.uiSurfaceStyle|uiSurface(Row|LabelGroup|Hint|Segmented)/;

  assert.doesNotMatch(settingsApiSource, remnantPattern);
  assert.doesNotMatch(settingsStoreSource, remnantPattern);
  assert.doesNotMatch(generalSettingsSource, remnantPattern);
  assert.doesNotMatch(generalSettingsSource, /SegmentedTabs/);
  assert.doesNotMatch(generalSettingsStyles, /uiSurface/);

  assert.equal(zhLocale.settings.uiSurfaceStyle, undefined);
  assert.equal(enLocale.settings.uiSurfaceStyle, undefined);
});

test('GeneralSettingsPage gives every AppSwitch an accessible name', () => {
  const appSwitchTags = generalSettingsSource.match(/<AppSwitch[\s\S]*?\/>/g) ?? [];
  assert.equal(appSwitchTags.length, 8, 'Expected eight AppSwitch controls on the settings page');

  for (const switchTag of appSwitchTags) {
    assert.match(
      switchTag,
      /ariaLabel=\{t\('[^']+'\)\}/,
      `AppSwitch is missing an ariaLabel: ${switchTag}`,
    );
  }

  const expectedAriaLabels: Record<string, string> = {
    launchOnStartup: 'settings.window.launchOnStartup',
    startMinimized: 'settings.window.startMinimized',
    startLightweight: 'settings.window.startLightweight',
    minimizeToTrayOnClose: 'settings.window.minimizeToTrayOnClose',
    lightweightOnClose: 'settings.window.lightweightOnClose',
    autoCheckUpdate: 'settings.about.autoCheckUpdate',
    receiveBetaUpdates: 'settings.about.receiveBetaUpdates',
  };

  for (const [checkedState, expectedKey] of Object.entries(expectedAriaLabels)) {
    const switchTag = appSwitchTags.find((tag) => tag.includes(`checked={${checkedState}}`));
    assert.ok(switchTag, `Missing AppSwitch for ${checkedState}`);
    assert.ok(
      switchTag.includes(`ariaLabel={t('${expectedKey}')}`),
      `AppSwitch for ${checkedState} should have ariaLabel={t('${expectedKey}')}`,
    );

    for (const [localeName, locale] of [
      ['zh-CN', zhLocale],
      ['en-US', enLocale],
    ] as const) {
      const localizedValue = expectedKey
        .split('.')
        .reduce<unknown>(
          (current, segment) =>
            current && typeof current === 'object'
              ? (current as Record<string, unknown>)[segment]
              : undefined,
          locale,
        );
      assert.equal(typeof localizedValue, 'string', `${localeName} is missing ${expectedKey}`);
      assert.ok(String(localizedValue).trim().length > 0, `${localeName} ${expectedKey} is empty`);
    }
  }
});
