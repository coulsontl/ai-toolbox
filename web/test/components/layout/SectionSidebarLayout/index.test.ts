import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';

const readSource = (relativePath: string) =>
  readFileSync(new URL(relativePath, import.meta.url), 'utf8');

const sectionSidebarLayoutSource = readSource(
  '../../../../components/layout/SectionSidebarLayout/SectionSidebarLayout.tsx',
);
const sectionSidebarLayoutStylesSource = readSource(
  '../../../../components/layout/SectionSidebarLayout/SectionSidebarLayout.module.less',
);

/**
 * The expanded rail used to be a fixed 240px, which left a wide blank band
 * next to short labels like "Codex" / "Claude Code". It now hugs its content
 * between a compact minimum and a hard maximum so long titles ellipsize.
 */
test('SectionSidebarLayout expanded sidebar sizes to its content within bounds', () => {
  const sidebarRule = sectionSidebarLayoutStylesSource.match(/^\.sidebar \{([\s\S]*?)\n\}/m)?.[1] ?? '';
  assert.notEqual(sidebarRule, '');
  assert.match(sidebarRule, /flex: 0 0 auto;/);
  assert.match(sidebarRule, /width: max-content;/);
  assert.match(sidebarRule, /min-width: 164px;/);
  assert.match(sidebarRule, /max-width: 232px;/);
  assert.match(sidebarRule, /padding: 10px;/);
  assert.match(sidebarRule, /border: 1px solid var\(--color-border-card\);/);
  assert.doesNotMatch(sectionSidebarLayoutStylesSource, /width: 240px/);
  assert.doesNotMatch(sectionSidebarLayoutStylesSource, /flex: 0 0 240px/);
});

test('SectionSidebarLayout collapsed sidebar stays a fixed 56px rail with a full border', () => {
  const collapsedRule = sectionSidebarLayoutStylesSource.match(/^\.sidebarCollapsed \{([\s\S]*?)\n\}/m)?.[1] ?? '';
  assert.notEqual(collapsedRule, '');
  assert.match(collapsedRule, /flex: 0 0 56px;/);
  assert.match(collapsedRule, /width: 56px;/);
  assert.match(collapsedRule, /min-width: 56px;/);
  assert.match(collapsedRule, /max-width: 56px;/);
  assert.match(collapsedRule, /padding: 8px 0;/);
  // The right border used to be stripped, leaving the rail open on that side.
  assert.doesNotMatch(sectionSidebarLayoutStylesSource, /border-right:\s*none/);
});

test('SectionSidebarLayout tightens menu indentation and guards long titles', () => {
  // antd's default 24px inline indent pushed icons far from the rail edge.
  assert.match(sectionSidebarLayoutSource, /<Menu[\s\S]*?inlineIndent=\{10\}/);
  assert.match(
    sectionSidebarLayoutSource,
    /<Text strong className=\{styles\.sidebarTitle\}>\{sidebarTitle\}<\/Text>/,
  );

  const headerRule = sectionSidebarLayoutStylesSource.match(/^\.sidebarHeader \{([\s\S]*?)\n\}/m)?.[1] ?? '';
  assert.match(headerRule, /gap: 10px;/);
  assert.match(headerRule, /padding: 0 2px 0 6px;/);
  assert.match(headerRule, /margin-bottom: 6px;/);

  const collapsedHeaderRule = sectionSidebarLayoutStylesSource.match(
    /^\.sidebarCollapsed \.sidebarHeader \{([\s\S]*?)\n\}/m,
  )?.[1] ?? '';
  assert.match(collapsedHeaderRule, /justify-content: center;/);
  assert.match(collapsedHeaderRule, /gap: 0;/);
  assert.match(collapsedHeaderRule, /padding: 0;/);

  const titleRule = sectionSidebarLayoutStylesSource.match(/^\.sidebarTitle \{([\s\S]*?)\n\}/m)?.[1] ?? '';
  assert.match(titleRule, /min-width: 0;/);
  assert.match(titleRule, /flex: 1;/);
  assert.match(titleRule, /overflow: hidden;/);
  assert.match(titleRule, /text-overflow: ellipsis;/);
  assert.match(titleRule, /white-space: nowrap;/);
  assert.match(titleRule, /font-size: 13px;/);
  assert.match(titleRule, /line-height: 20px;/);
  assert.match(titleRule, /color: var\(--color-text-primary\);/);
});

test('SectionSidebarLayout expanded menu rows are compact and match the shared selected-state colors', () => {
  assert.match(sectionSidebarLayoutStylesSource, /\.sidebar:not\(\.sidebarCollapsed\) \{/);
  assert.match(
    sectionSidebarLayoutStylesSource,
    /:global\(\.ant-menu\) \{\s*background: transparent;\s*\}/,
  );
  assert.match(
    sectionSidebarLayoutStylesSource,
    /:global\(\.ant-menu-item\) \{[\s\S]*?height: 34px;[\s\S]*?line-height: 34px;[\s\S]*?margin: 2px 0;[\s\S]*?padding-inline: 10px !important;[\s\S]*?width: 100%;[\s\S]*?border-radius: 8px;[\s\S]*?font-size: 13px;[\s\S]*?color: var\(--color-text-primary\);/,
  );
  // Keep descenders clear of the item's overflow clipping without losing ellipsis.
  assert.match(
    sectionSidebarLayoutStylesSource,
    /:global\(\.ant-menu-title-content\) \{\s*line-height: 20px;\s*\}/,
  );

  // Light theme: darker primary-active text on the selected pill (WCAG AA).
  assert.match(
    sectionSidebarLayoutStylesSource,
    /:global\(\.ant-menu-item-selected\) \{\s*background: var\(--color-bg-selected\);\s*color: var\(--ant-color-primary-active, #096dd9\);\s*\}/,
  );
  // Dark theme: 18% primary tint with the lighter primary-hover text.
  assert.match(
    sectionSidebarLayoutStylesSource,
    /:global\(\[data-theme='dark'\]\) \.sidebar:not\(\.sidebarCollapsed\) :global\(\.ant-menu-item-selected\) \{\s*background: color-mix\(in srgb, var\(--ant-color-primary, var\(--color-primary\)\) 18%, transparent\);\s*color: var\(--ant-color-primary-hover, #3c9ae8\);\s*\}/,
  );
});
