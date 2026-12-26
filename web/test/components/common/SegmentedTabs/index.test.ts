/// <reference types="node" />

import assert from 'node:assert/strict';
import { readdirSync, readFileSync } from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

const readSource = (relativePath: string) =>
  readFileSync(new URL(relativePath, import.meta.url), 'utf8');

const segmentedTabsSource = readSource(
  '../../../../components/common/SegmentedTabs/index.tsx',
);
const segmentedTabsStyles = readSource(
  '../../../../components/common/SegmentedTabs/SegmentedTabs.module.less',
);
const managementControlsSource = readSource(
  '../../../../features/coding/shared/management/ManagementControls.tsx',
);
const featuresRoot = fileURLToPath(new URL('../../../../features', import.meta.url));

const escapeRegExp = (value: string) => value.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');

function extractCssBlock(source: string, selector: string): string {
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
        return source.slice(blockStart, index + 1);
      }
    }
  }
  throw new Error(`Unclosed CSS block: ${selector}`);
}

function collectFeatureSourceFiles(directoryPath: string): string[] {
  const files: string[] = [];
  for (const entry of readdirSync(directoryPath, { withFileTypes: true })) {
    const entryPath = path.join(directoryPath, entry.name);
    if (entry.isDirectory()) {
      files.push(...collectFeatureSourceFiles(entryPath));
    } else if (
      entry.isFile()
      && (entry.name.endsWith('.ts') || entry.name.endsWith('.tsx'))
    ) {
      files.push(entryPath);
    }
  }
  return files;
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

  assert.match(segmentedTabsSource, /className=\{joinClassNames\(styles\.track, block && styles\.trackBlock, className\)\}/);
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
  assert.match(trackBlock, /border-radius:\s*7px;/);
  assert.ok(
    trackBlock.includes(
      'background: color-mix(in srgb, var(--color-text-primary) 6%, var(--color-bg-container));',
    ),
  );
  assert.ok(
    segmentedTabsStyles.includes(
      ":global([data-theme='dark']) .track {\n  background: color-mix(in srgb, #ffffff 7%, var(--color-bg-container));",
    ),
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
  assert.ok(
    segmentedTabsStyles.includes(
      ":global([data-theme='dark']) .itemActive {\n  background: color-mix(in srgb, #ffffff 15%, var(--color-bg-container));",
    ),
  );

  const reducedMotionBlock = extractCssBlock(
    segmentedTabsStyles,
    '@media (prefers-reduced-motion: reduce)',
  );
  assert.match(reducedMotionBlock, /\.item\s*\{\s*transition:\s*none;/);
  assert.doesNotMatch(segmentedTabsStyles, /:global\(\.ant-segmented/);
});

test('SegmentedTabs supports keyboard navigation and roving tabIndex', () => {
  assert.match(
    segmentedTabsSource,
    /const buttonRefs = React\.useRef<Array<HTMLButtonElement \| null>>\(\[\]\);/,
  );
  assert.match(segmentedTabsSource, /const enabledOptionIndexes = options\.reduce<number\[\]>/);
  assert.match(segmentedTabsSource, /case 'ArrowLeft':/);
  assert.match(segmentedTabsSource, /case 'ArrowRight':/);
  assert.match(segmentedTabsSource, /case 'Home':/);
  assert.match(segmentedTabsSource, /case 'End':/);
  assert.match(segmentedTabsSource, /% enabledOptionIndexes\.length/);
  assert.match(segmentedTabsSource, /event\.preventDefault\(\);/);
  assert.match(segmentedTabsSource, /buttonRefs\.current\[nextEnabledIndex\]\?\.focus\(\);/);
  assert.match(
    segmentedTabsSource,
    /if \(value !== nextOption\.value\) \{\s*onChange\(nextOption\.value\);\s*\}/,
  );
  assert.match(
    segmentedTabsSource,
    /const tabbableOptionIndex = isActiveOptionFocusable\s*\?\s*activeOptionIndex\s*:\s*\(enabledOptionIndexes\[0\] \?\? -1\);/,
  );
  assert.match(
    segmentedTabsSource,
    /tabIndex=\{index === tabbableOptionIndex \? 0 : -1\}/,
  );
  assert.match(
    segmentedTabsSource,
    /onKeyDown=\{\(event\) => handleKeyDown\(event, index\)\}/,
  );
  assert.match(
    segmentedTabsSource,
    /ref=\{\(node\) => \{\s*buttonRefs\.current\[index\] = node;\s*\}\}/,
  );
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
  assert.match(
    managementControlsSource,
    /export function ManagementSegmented<TValue extends string>\(props: ManagementSegmentedProps<TValue>\) \{\s*return <SegmentedTabs \{\.\.\.props\} \/>;\s*\}/,
  );
  assert.match(
    managementControlsSource,
    /export interface ManagementSegmentedOption<TValue extends string> \{/,
  );
});

test('web/features has no direct antd Segmented usage', () => {
  const featureFiles = collectFeatureSourceFiles(featuresRoot);
  assert.ok(featureFiles.length > 0, 'Expected feature source files');

  const offendingFiles = featureFiles
    .filter((filePath) => /\bSegmented\b/.test(readFileSync(filePath, 'utf8')))
    .map((filePath) => path.relative(featuresRoot, filePath).split(path.sep).join('/'))
    .sort();

  assert.deepEqual(offendingFiles, []);
});
