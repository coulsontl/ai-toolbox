import assert from 'node:assert/strict';
import test from 'node:test';

import { extractCssBlock, readRepoFile } from '../../../helpers/sourceText.ts';

const sidebarRailSource = readRepoFile('web/components/layout/SidebarRail/index.tsx');
const sidebarRailStylesSource = readRepoFile(
  'web/components/layout/SidebarRail/SidebarRail.module.less',
);

test('SidebarRail owns the shared rail chrome and collapse toggle', () => {
  const railBlock = extractCssBlock(sidebarRailStylesSource, '.rail');
  assert.match(railBlock, /display:\s*flex;/);
  assert.match(railBlock, /flex-direction:\s*column;/);
  assert.match(railBlock, /gap:\s*8px;/);
  assert.match(railBlock, /padding:\s*10px;/);
  assert.match(railBlock, /border:\s*1px solid var\(--color-border-card\);/);
  assert.match(railBlock, /border-radius:\s*12px;/);
  assert.match(railBlock, /background:\s*var\(--color-bg-container\);/);
  assert.match(railBlock, /box-shadow:\s*var\(--shadow-surface\);/);
  assert.match(railBlock, /transition:\s*flex-basis 0\.16s ease,\s*width 0\.16s ease;/);
  // Light preview removes the card border; dark keeps it.
  assert.match(railBlock, /:global\(\[data-theme='light'\]\) & \{\s*border-color:\s*transparent;\s*\}/);

  const collapsedBlock = extractCssBlock(sidebarRailStylesSource, '.rail.railCollapsed');
  assert.match(collapsedBlock, /flex:\s*0 0 56px;/);
  assert.match(collapsedBlock, /width:\s*56px;/);
  assert.match(collapsedBlock, /min-width:\s*56px;/);
  assert.match(collapsedBlock, /max-width:\s*56px;/);
  assert.match(collapsedBlock, /padding:\s*10px 8px;/);
  assert.match(collapsedBlock, /align-items:\s*center;/);
  // Collapsed keeps all four borders instead of stripping the rail border.
  assert.doesNotMatch(collapsedBlock, /border(?:-[a-z]+)?:\s*(?:none|0)\b/);

  const headerBlock = extractCssBlock(sidebarRailStylesSource, '.header');
  assert.match(headerBlock, /min-height:\s*32px;/);
  assert.match(headerBlock, /gap:\s*8px;/);
  assert.match(headerBlock, /padding:\s*0 2px 0 6px;/);

  const collapsedHeaderBlock = extractCssBlock(sidebarRailStylesSource, '.railCollapsed .header');
  assert.match(collapsedHeaderBlock, /justify-content:\s*center;/);
  assert.match(collapsedHeaderBlock, /gap:\s*0;/);
  assert.match(collapsedHeaderBlock, /padding:\s*0;/);

  const titleBlock = extractCssBlock(sidebarRailStylesSource, '.title');
  assert.match(titleBlock, /min-width:\s*0;/);
  assert.match(titleBlock, /flex:\s*1;/);
  assert.match(titleBlock, /overflow:\s*hidden;/);
  assert.match(titleBlock, /text-overflow:\s*ellipsis;/);
  assert.match(titleBlock, /white-space:\s*nowrap;/);
  assert.match(titleBlock, /font-size:\s*14px;/);
  assert.match(titleBlock, /font-weight:\s*600;/);
  assert.match(titleBlock, /line-height:\s*20px;/);
  assert.match(titleBlock, /color:\s*var\(--color-text-primary\);/);

  const collapseButtonBlock = extractCssBlock(sidebarRailStylesSource, '.collapseButton');
  assert.match(collapseButtonBlock, /width:\s*30px;/);
  assert.match(collapseButtonBlock, /height:\s*30px;/);
  assert.match(collapseButtonBlock, /border-radius:\s*6px;/);
  assert.match(collapseButtonBlock, /color:\s*var\(--color-text-primary\);/);
  assert.match(collapseButtonBlock, /background:\s*var\(--color-bg-hover\);/);
  assert.match(
    collapseButtonBlock,
    /outline:\s*2px solid var\(--ant-color-primary, var\(--color-primary\)\);/,
  );

  const navBlock = extractCssBlock(sidebarRailStylesSource, '.nav');
  assert.match(navBlock, /flex-direction:\s*column;/);
  assert.match(navBlock, /gap:\s*2px;/);
  assert.match(navBlock, /overflow-x:\s*hidden;/);
  assert.match(navBlock, /overflow-y:\s*auto;/);
  assert.match(navBlock, /padding:\s*2px 0;/);
  assert.match(navBlock, /min-height:\s*0;/);
  assert.match(navBlock, /flex:\s*1;/);
  assert.match(navBlock, /width:\s*100%;/);

  assert.match(sidebarRailSource, /export const SidebarRail\b/);
  assert.match(sidebarRailSource, /export default SidebarRail;/);
  assert.match(sidebarRailSource, /import \{ Tooltip \} from '@\/ui';/);
  assert.doesNotMatch(sidebarRailSource, /from 'antd'/);
  assert.match(sidebarRailSource, /aria-expanded=\{!collapsed\}/);
  assert.match(sidebarRailSource, /placement="right"/);
  assert.match(
    sidebarRailSource,
    /collapsed \? <PanelLeftOpen size=\{16\} \/> : <PanelLeftClose size=\{16\} \/>/,
  );
  assert.match(sidebarRailSource, /showHeader = Boolean\(title\) \|\| collapsible;/);
});

test('SidebarRailItem owns the shared nav row baseline and active states', () => {
  const itemBlock = extractCssBlock(sidebarRailStylesSource, '.item');
  assert.match(itemBlock, /display:\s*flex;/);
  assert.match(itemBlock, /width:\s*100%;/);
  assert.match(itemBlock, /min-width:\s*0;/);
  assert.match(itemBlock, /min-height:\s*34px;/);
  assert.match(itemBlock, /gap:\s*8px;/);
  assert.match(itemBlock, /padding:\s*0 10px;/);
  assert.match(itemBlock, /border:\s*1px solid transparent;/);
  assert.match(itemBlock, /border-radius:\s*8px;/);
  assert.match(itemBlock, /background:\s*transparent;/);
  assert.match(itemBlock, /color:\s*var\(--color-text-secondary\);/);
  assert.match(itemBlock, /font-size:\s*13px;/);
  assert.match(itemBlock, /font-weight:\s*400;/);
  assert.match(itemBlock, /line-height:\s*20px;/);
  assert.doesNotMatch(itemBlock, /line-height:\s*1\s*;/);
  assert.match(
    itemBlock,
    /transition:\s*background-color 0\.16s ease,\s*color 0\.16s ease;/,
  );
  assert.match(
    itemBlock,
    /&:hover \{\s*background:\s*var\(--color-bg-hover\);\s*color:\s*var\(--color-text-primary\);\s*\}/,
  );
  assert.match(
    itemBlock,
    /&:focus-visible \{\s*outline:\s*2px solid var\(--ant-color-primary, var\(--color-primary\)\);\s*outline-offset:\s*-2px;\s*\}/,
  );

  const activeBlock = extractCssBlock(sidebarRailStylesSource, '.itemActive');
  assert.match(activeBlock, /background:\s*var\(--color-bg-selected\);/);
  assert.match(activeBlock, /color:\s*var\(--ant-color-primary-active, #096dd9\);/);
  assert.match(activeBlock, /font-weight:\s*500;/);
  assert.match(
    activeBlock,
    /&:hover \{\s*background:\s*color-mix\(in srgb, var\(--ant-color-primary, var\(--color-primary\)\) 16%, var\(--color-bg-container\)\);\s*color:\s*var\(--ant-color-primary-active, #096dd9\);\s*\}/,
  );

  const darkActiveBlock = extractCssBlock(
    sidebarRailStylesSource,
    ":global([data-theme='dark']) .itemActive",
  );
  assert.match(
    darkActiveBlock,
    /background:\s*color-mix\(in srgb, var\(--ant-color-primary, var\(--color-primary\)\) 18%, transparent\);/,
  );
  assert.match(
    darkActiveBlock,
    /color:\s*var\(--ant-color-primary-hover, var\(--ant-color-primary, #3c9ae8\)\);/,
  );
  assert.match(
    darkActiveBlock,
    /&:hover \{\s*background:\s*color-mix\(in srgb, var\(--ant-color-primary, var\(--color-primary\)\) 26%, transparent\);\s*color:\s*var\(--ant-color-primary-hover, var\(--ant-color-primary, #3c9ae8\)\);\s*\}/,
  );

  const collapsedItemBlock = extractCssBlock(sidebarRailStylesSource, '.itemCollapsed');
  assert.match(collapsedItemBlock, /width:\s*34px;/);
  assert.match(collapsedItemBlock, /min-height:\s*34px;/);
  assert.match(collapsedItemBlock, /justify-content:\s*center;/);
  assert.match(collapsedItemBlock, /padding:\s*0;/);
  assert.match(
    sidebarRailStylesSource,
    /\.itemCollapsed \.label \{\s*display:\s*none;\s*\}/,
  );

  const iconBlock = extractCssBlock(sidebarRailStylesSource, '.icon');
  assert.match(iconBlock, /display:\s*inline-flex;/);
  assert.match(iconBlock, /flex:\s*0 0 auto;/);
  // Only direct svg children are sized, so PluginPageGlyph's 24px wrapper
  // keeps its own dimensions.
  assert.match(
    iconBlock,
    /> svg \{\s*width:\s*15px;\s*height:\s*15px;\s*stroke-width:\s*1\.75;\s*\}/,
  );
  // CLI sidebars render @ant-design/icons, which wrap their svg in .anticon;
  // size the wrapper with a targeted rule instead of a broad `.icon svg`.
  assert.match(
    iconBlock,
    /> :global\(\.anticon\) \{\s*font-size:\s*15px;\s*\}/,
  );

  const labelBlock = extractCssBlock(sidebarRailStylesSource, '.label');
  assert.match(labelBlock, /min-width:\s*0;/);
  assert.match(labelBlock, /flex:\s*1;/);
  assert.match(labelBlock, /overflow:\s*hidden;/);
  assert.match(labelBlock, /text-overflow:\s*ellipsis;/);
  assert.match(labelBlock, /white-space:\s*nowrap;/);

  assert.match(
    sidebarRailSource,
    /export const SidebarRailItem = React\.forwardRef<HTMLButtonElement, SidebarRailItemProps>/,
  );
  assert.match(
    sidebarRailSource,
    /const resolvedTooltip = collapsed\s*\?\s*\(tooltip \?\? \(typeof label === 'string' \? label : undefined\)\)\s*:\s*undefined;/,
  );
  // Collapsed icon-only rows fall back to the string label as their accessible
  // name when no explicit aria-label is provided.
  assert.match(sidebarRailSource, /'aria-label': ariaLabel,/);
  assert.match(
    sidebarRailSource,
    /const resolvedAriaLabel = ariaLabel \?\? \(collapsed && typeof label === 'string' \? label : undefined\);/,
  );
  assert.match(sidebarRailSource, /aria-label=\{resolvedAriaLabel\}/);
  // Expanded rows render the bare button so dnd-kit refs and clicks are never
  // wrapped in an extra Tooltip.
  assert.match(
    sidebarRailSource,
    /if \(resolvedTooltip === undefined \|\| resolvedTooltip === null \|\| resolvedTooltip === ''\) \{\s*return button;/,
  );
});

test('SidebarRail responsiveHorizontal degrades the rail to a horizontal strip on narrow windows', () => {
  const responsiveStart = sidebarRailStylesSource.indexOf('@media (max-width: 760px)');
  assert.notEqual(responsiveStart, -1);
  const responsiveSection = sidebarRailStylesSource
    .slice(responsiveStart)
    .replace(/^ {2}/gm, '');

  const railReset = extractCssBlock(
    responsiveSection,
    'aside.rail.responsiveHorizontal',
  );
  assert.match(railReset, /position:\s*static;/);
  assert.match(railReset, /width:\s*100%;/);
  assert.match(railReset, /min-width:\s*0;/);
  assert.match(railReset, /max-width:\s*none;/);
  assert.match(railReset, /height:\s*auto;/);
  assert.match(railReset, /min-height:\s*0;/);
  assert.match(railReset, /max-height:\s*none;/);
  assert.match(railReset, /flex:\s*0 0 auto;/);
  assert.match(railReset, /align-items:\s*stretch;/);
  assert.match(railReset, /gap:\s*0;/);
  assert.match(railReset, /margin:\s*0;/);
  assert.match(railReset, /padding:\s*8px 12px;/);
  assert.match(railReset, /border:\s*none;/);
  assert.match(railReset, /border-bottom:\s*1px solid var\(--color-border\);/);
  assert.match(railReset, /border-radius:\s*0;/);

  assert.match(
    responsiveSection,
    /aside\.rail\.responsiveHorizontal \.header \{\s*display:\s*none;\s*\}/,
  );
  const navReset = extractCssBlock(responsiveSection, 'aside.rail.responsiveHorizontal .nav');
  assert.match(navReset, /flex-direction:\s*row;/);
  assert.match(navReset, /gap:\s*6px;/);
  assert.match(navReset, /padding:\s*0;/);
  assert.match(navReset, /overflow-x:\s*auto;/);
  assert.match(navReset, /overflow-y:\s*hidden;/);
  const itemReset = extractCssBlock(responsiveSection, 'aside.rail.responsiveHorizontal .item');
  assert.match(itemReset, /width:\s*auto;/);
  assert.match(itemReset, /flex:\s*0 0 auto;/);
  assert.match(itemReset, /justify-content:\s*flex-start;/);
  assert.match(itemReset, /gap:\s*8px;/);
  assert.match(itemReset, /padding:\s*0 10px;/);
  assert.match(
    responsiveSection,
    /aside\.rail\.responsiveHorizontal \.label \{\s*display:\s*inline;\s*\}/,
  );
});
