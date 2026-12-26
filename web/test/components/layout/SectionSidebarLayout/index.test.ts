import assert from 'node:assert/strict';
import test from 'node:test';

import { extractCssBlock, readRepoFile } from '../../../helpers/sourceText.ts';

const sectionSidebarLayoutSource = readRepoFile(
  'web/components/layout/SectionSidebarLayout/SectionSidebarLayout.tsx',
);
const sectionSidebarLayoutStylesSource = readRepoFile(
  'web/components/layout/SectionSidebarLayout/SectionSidebarLayout.module.less',
);

/**
 * The expanded rail used to be a fixed 240px, which left a wide blank band
 * next to short labels like "Codex" / "Claude Code". It now hugs its content
 * between a compact minimum and a hard maximum so long titles ellipsize.
 */
test('SectionSidebarLayout expanded sidebar sizes to its content within bounds', () => {
  const sidebarBlock = extractCssBlock(sectionSidebarLayoutStylesSource, '.sidebar');
  assert.match(sidebarBlock, /flex:\s*0 0 auto;/);
  assert.match(sidebarBlock, /width:\s*max-content;/);
  assert.match(sidebarBlock, /min-width:\s*164px;/);
  assert.match(sidebarBlock, /max-width:\s*232px;/);
  assert.match(sidebarBlock, /padding:\s*10px;/);
  assert.match(sidebarBlock, /border:\s*1px solid var\(--color-border-card\);/);
  assert.doesNotMatch(sectionSidebarLayoutStylesSource, /width:\s*240px/);
  assert.doesNotMatch(sectionSidebarLayoutStylesSource, /flex:\s*0 0 240px/);
});

test('SectionSidebarLayout collapsed sidebar stays a fixed 56px rail with a full border', () => {
  const collapsedBlock = extractCssBlock(
    sectionSidebarLayoutStylesSource,
    '.sidebarCollapsed',
  );
  assert.match(collapsedBlock, /flex:\s*0 0 56px;/);
  assert.match(collapsedBlock, /width:\s*56px;/);
  assert.match(collapsedBlock, /min-width:\s*56px;/);
  assert.match(collapsedBlock, /max-width:\s*56px;/);
  assert.match(collapsedBlock, /padding:\s*8px 0;/);
  // The rail keeps its four-sided border: the expanded .sidebar rule owns the
  // 1px border, the right side is never stripped, and the collapsed state does
  // not override it.
  const expandedBlock = extractCssBlock(sectionSidebarLayoutStylesSource, '.sidebar');
  assert.match(expandedBlock, /border:\s*1px solid var\(--color-border-card\);/);
  assert.doesNotMatch(sectionSidebarLayoutStylesSource, /border-right:\s*none/);
  assert.doesNotMatch(collapsedBlock, /border(?:-[a-z]+)?:\s*(?:none|0)\b/);
});

test('SectionSidebarLayout tightens menu indentation and guards long titles', () => {
  // antd's default 24px inline indent pushed icons far from the rail edge.
  assert.match(sectionSidebarLayoutSource, /<Menu[\s\S]*?inlineIndent=\{10\}/);
  assert.match(
    sectionSidebarLayoutSource,
    /<Text strong className=\{styles\.sidebarTitle\}>\{sidebarTitle\}<\/Text>/,
  );

  const headerBlock = extractCssBlock(sectionSidebarLayoutStylesSource, '.sidebarHeader');
  assert.match(headerBlock, /gap:\s*10px;/);
  assert.match(headerBlock, /padding:\s*0 2px 0 6px;/);
  assert.match(headerBlock, /margin-bottom:\s*6px;/);

  const collapsedHeaderBlock = extractCssBlock(
    sectionSidebarLayoutStylesSource,
    '.sidebarCollapsed .sidebarHeader',
  );
  assert.match(collapsedHeaderBlock, /justify-content:\s*center;/);
  assert.match(collapsedHeaderBlock, /gap:\s*0;/);
  assert.match(collapsedHeaderBlock, /padding:\s*0;/);

  const titleBlock = extractCssBlock(sectionSidebarLayoutStylesSource, '.sidebarTitle');
  assert.match(titleBlock, /min-width:\s*0;/);
  assert.match(titleBlock, /flex:\s*1;/);
  assert.match(titleBlock, /overflow:\s*hidden;/);
  assert.match(titleBlock, /text-overflow:\s*ellipsis;/);
  assert.match(titleBlock, /white-space:\s*nowrap;/);
  assert.match(titleBlock, /font-size:\s*13px;/);
  assert.match(titleBlock, /line-height:\s*20px;/);
  assert.match(titleBlock, /color:\s*var\(--color-text-primary\);/);
});

test('SectionSidebarLayout expanded menu rows are compact and match the shared selected-state colors', () => {
  const expandedMenuBlock = extractCssBlock(
    sectionSidebarLayoutStylesSource,
    '.sidebar:not(.sidebarCollapsed)',
  );
  assert.match(expandedMenuBlock, /:global\(\.ant-menu\)\s*\{\s*background:\s*transparent;\s*\}/);
  assert.match(
    expandedMenuBlock,
    /:global\(\.ant-menu-item\)\s*\{[\s\S]*?height:\s*34px;[\s\S]*?line-height:\s*34px;[\s\S]*?margin:\s*2px 0;[\s\S]*?padding-inline:\s*10px !important;[\s\S]*?width:\s*100%;[\s\S]*?border-radius:\s*8px;[\s\S]*?font-size:\s*13px;[\s\S]*?color:\s*var\(--color-text-primary\);/,
  );
  // Keep descenders clear of the item's overflow clipping without losing ellipsis.
  assert.match(
    expandedMenuBlock,
    /:global\(\.ant-menu-title-content\)\s*\{\s*line-height:\s*20px;\s*\}/,
  );

  // Light theme: darker primary-active text on the selected pill (WCAG AA).
  assert.match(
    expandedMenuBlock,
    /:global\(\.ant-menu-item-selected\)\s*\{\s*background:\s*var\(--color-bg-selected\);\s*color:\s*var\(--ant-color-primary-active, #096dd9\);\s*\}/,
  );
  // Dark theme: 18% primary tint with the lighter primary-hover text.
  assert.match(
    sectionSidebarLayoutStylesSource,
    /:global\(\[data-theme='dark'\]\) \.sidebar:not\(\.sidebarCollapsed\) :global\(\.ant-menu-item-selected\)\s*\{\s*background:\s*color-mix\(in srgb, var\(--ant-color-primary, var\(--color-primary\)\) 18%, transparent\);\s*color:\s*var\(--ant-color-primary-hover, #3c9ae8\);\s*\}/,
  );
});
