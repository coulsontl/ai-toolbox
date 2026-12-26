/// <reference types="node" />

import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

import {
  extractCssBlock,
  listFilesRecursive,
  readRepoFile,
} from '../../../helpers/sourceText.ts';

const segmentedTabsSource = readRepoFile('web/components/common/SegmentedTabs/index.tsx');
const segmentedTabsStyles = readRepoFile(
  'web/components/common/SegmentedTabs/SegmentedTabs.module.less',
);
const managementControlsSource = readRepoFile(
  'web/features/coding/shared/management/ManagementControls.tsx',
);
const webRoot = fileURLToPath(new URL('../../../..', import.meta.url));
const webTestRoot = path.join(webRoot, 'test');

function importsAntdSegmented(source: string): boolean {
  const namedImportPattern = /import\s+(?:type\s+)?\{([^}]*)\}\s+from\s+['"]antd['"]/g;
  for (const match of source.matchAll(namedImportPattern)) {
    const importedNames = match[1]
      .split(',')
      .map((part) => part.trim().split(/\s+as\s+/)[0].trim());
    if (importedNames.includes('Segmented')) {
      return true;
    }
  }
  return /import\s+Segmented\b[^;]*from\s+['"]antd['"]/.test(source);
}

test('SegmentedTabs exposes shared types and accessible option controls', () => {
  assert.match(
    segmentedTabsSource,
    /export interface SegmentedTabsOption<TValue extends string \| number = string>/,
  );
  assert.match(
    segmentedTabsSource,
    /export interface SegmentedTabsProps<TValue extends string \| number = string>/,
  );
  assert.match(
    segmentedTabsSource,
    /export function SegmentedTabs<TValue extends string \| number = string>\(/,
  );
  assert.match(segmentedTabsSource, /export default SegmentedTabs;/);

  assert.match(segmentedTabsSource, /styles\.track/);
  assert.match(segmentedTabsSource, /role=\{role\}/);
  assert.match(segmentedTabsSource, /aria-label=\{ariaLabel\}/);
  assert.match(segmentedTabsSource, /aria-disabled=\{disabled \|\| undefined\}/);
  assert.match(segmentedTabsSource, /role=\{isTabList \? 'tab' : 'radio'\}/);
  assert.match(segmentedTabsSource, /aria-selected=\{isTabList \? isActive : undefined\}/);
  assert.match(segmentedTabsSource, /aria-checked=\{isTabList \? undefined : isActive\}/);
  assert.match(segmentedTabsSource, /type="button"/);
  assert.match(segmentedTabsSource, /disabled=\{disabled \|\| option\.disabled\}/);
  assert.match(segmentedTabsSource, /if \(value !== option\.value\) \{/);
  assert.match(segmentedTabsSource, /onChange\(option\.value\);/);
  assert.match(
    segmentedTabsSource,
    /option\.count !== undefined && option\.count !== null/,
  );
});

test('SegmentedTabs styles keep the borderless Magpie track and raised active thumb', () => {
  const trackBlock = extractCssBlock(segmentedTabsStyles, '.track');
  assert.match(trackBlock, /\bborder:\s*none;/);
  assert.doesNotMatch(trackBlock, /\bborder:\s+(?!none\b)[^;]+;/);
  assert.match(trackBlock, /width:\s*fit-content;/);
  assert.match(trackBlock, /max-width:\s*100%;/);
  assert.match(trackBlock, /border-radius:\s*7px;/);
  assert.ok(
    trackBlock.includes(
      'background: color-mix(in srgb, var(--color-text-primary) 6%, var(--color-bg-container));',
    ),
  );
  assert.match(
    segmentedTabsStyles,
    /:global\(\[data-theme='dark'\]\) \.track\s*\{\s*background:\s*color-mix\(in srgb, #ffffff 7%, var\(--color-bg-container\)\);/,
  );

  const itemBlock = extractCssBlock(segmentedTabsStyles, '.item');
  assert.match(itemBlock, /height:\s*22px;/);
  assert.match(itemBlock, /line-height:\s*20px;/);
  assert.match(itemBlock, /\bborder:\s*none;/);
  assert.match(itemBlock, /background:\s*transparent;/);
  assert.match(itemBlock, /font-size:\s*12px;/);

  const activeBlock = extractCssBlock(segmentedTabsStyles, '.itemActive');
  assert.match(activeBlock, /background:\s*var\(--color-bg-container\);/);
  assert.match(activeBlock, /font-weight:\s*500;/);
  assert.match(activeBlock, /box-shadow:/);
  assert.match(
    segmentedTabsStyles,
    /:global\(\[data-theme='dark'\]\) \.itemActive\s*\{\s*background:\s*color-mix\(in srgb, #ffffff 15%, var\(--color-bg-container\)\);/,
  );

  const reducedMotionBlock = extractCssBlock(
    segmentedTabsStyles,
    '@media (prefers-reduced-motion: reduce)',
  );
  assert.match(reducedMotionBlock, /\.item\s*\{\s*transition:\s*none;/);
  assert.doesNotMatch(segmentedTabsStyles, /:global\(\.ant-segmented/);
});

test('SegmentedTabs supports keyboard navigation and roving tabIndex', () => {
  assert.match(segmentedTabsSource, /case 'ArrowLeft':/);
  assert.match(segmentedTabsSource, /case 'ArrowRight':/);
  assert.match(segmentedTabsSource, /case 'Home':/);
  assert.match(segmentedTabsSource, /case 'End':/);
  assert.match(segmentedTabsSource, /event\.preventDefault\(\);/);
  assert.match(segmentedTabsSource, /\.focus\(\)/);
  assert.match(segmentedTabsSource, /onChange\(nextOption\.value\);/);
  assert.match(segmentedTabsSource, /tabIndex=\{[^}]*\?\s*0\s*:\s*-1\}/);
  assert.match(segmentedTabsSource, /onKeyDown=\{/);
});

test('SegmentedTabs count keeps readable contrast in inactive options', () => {
  const countBlock = extractCssBlock(segmentedTabsStyles, '.count');
  assert.match(countBlock, /color:\s*var\(--color-text-secondary\);/);
  assert.doesNotMatch(countBlock, /color:\s*var\(--color-text-tertiary\);/);
});

test('ManagementSegmented delegates to SegmentedTabs', () => {
  assert.match(
    managementControlsSource,
    /import \{ SegmentedTabs \} from '@\/components\/common\/SegmentedTabs';/,
  );
  assert.match(managementControlsSource, /<SegmentedTabs \{\.\.\.props\} \/>/);
  assert.match(
    managementControlsSource,
    /export interface ManagementSegmentedOption<TValue extends string> \{/,
  );
});

test('web source never imports or renders antd Segmented directly', () => {
  const sourceFiles = listFilesRecursive(webRoot, ['.ts', '.tsx', '.js', '.jsx']).filter(
    (filePath) => !filePath.startsWith(`${webTestRoot}${path.sep}`),
  );
  assert.ok(sourceFiles.length > 0, 'Expected web source files');

  const offendingFiles = sourceFiles
    .filter((filePath) => {
      const source = readFileSync(filePath, 'utf8');
      return importsAntdSegmented(source) || /<Segmented(?=[\s/>])/.test(source);
    })
    .map((filePath) => path.relative(webRoot, filePath).split(path.sep).join('/'))
    .sort();

  assert.deepEqual(offendingFiles, []);
});
