import assert from 'node:assert/strict';
import test from 'node:test';

import { extractCssBlock, readRepoFile } from '../../../helpers/sourceText.ts';

const sectionSidebarLayoutSource = readRepoFile(
  'web/components/layout/SectionSidebarLayout/SectionSidebarLayout.tsx',
);
const sectionSidebarLayoutStylesSource = readRepoFile(
  'web/components/layout/SectionSidebarLayout/SectionSidebarLayout.module.less',
);

test('SectionSidebarLayout reuses the shared SidebarRail primitives instead of antd Menu', () => {
  assert.match(
    sectionSidebarLayoutSource,
    /import SidebarRail, \{ SidebarRailItem \} from '\.\.\/SidebarRail';/,
  );
  assert.match(sectionSidebarLayoutSource, /<SidebarRail\b/);
  assert.match(sectionSidebarLayoutSource, /<SidebarRailItem\b/);
  assert.match(sectionSidebarLayoutSource, /collapsible/);
  assert.match(sectionSidebarLayoutSource, /collapsed=\{internalSidebarCollapsed\}/);
  assert.match(sectionSidebarLayoutSource, /onToggleCollapsed=/);
  assert.match(sectionSidebarLayoutSource, /aria-label=\{section\.title\}/);
  assert.match(sectionSidebarLayoutSource, /className=\{`\$\{styles\.rail\} \$\{!internalSidebarCollapsed \? styles\.railExpanded : ''\}`\}/);
  assert.doesNotMatch(sectionSidebarLayoutSource, /\bMenu\b/);
  assert.doesNotMatch(sectionSidebarLayoutSource, /from '@\/ui'/);
  assert.doesNotMatch(sectionSidebarLayoutSource, /Typography|Tooltip|PanelLeftClose|PanelLeftOpen/);

  assert.doesNotMatch(sectionSidebarLayoutStylesSource, /\.ant-menu/);
  assert.doesNotMatch(sectionSidebarLayoutStylesSource, /!important/);
  assert.doesNotMatch(
    sectionSidebarLayoutStylesSource,
    /\.sidebar\b|\.sidebarHeader|\.sidebarTitle|\.sidebarCollapsed|\.collapseButton/,
  );
});

test('SectionSidebarLayout expanded rail sizes to its content within bounds and stays sticky', () => {
  const expandedBlock = extractCssBlock(sectionSidebarLayoutStylesSource, '.rail.railExpanded');
  assert.match(expandedBlock, /flex:\s*0 0 auto;/);
  assert.match(expandedBlock, /width:\s*max-content;/);
  assert.match(expandedBlock, /min-width:\s*164px;/);
  assert.match(expandedBlock, /max-width:\s*232px;/);

  const railBlock = extractCssBlock(sectionSidebarLayoutStylesSource, '.rail');
  assert.match(railBlock, /position:\s*sticky;/);
  assert.match(railBlock, /top:\s*16px;/);
  assert.match(railBlock, /max-height:\s*calc\(100vh - 88px\);/);
  assert.match(railBlock, /z-index:\s*1;/);
  assert.match(railBlock, /align-self:\s*flex-start;/);

  assert.doesNotMatch(sectionSidebarLayoutStylesSource, /width:\s*240px/);
  assert.doesNotMatch(sectionSidebarLayoutStylesSource, /flex:\s*0 0 240px/);
});

test('SectionSidebarLayout keeps its content column and section scroll offset', () => {
  const contentBlock = extractCssBlock(sectionSidebarLayoutStylesSource, '.content');
  assert.match(contentBlock, /flex:\s*1;/);
  assert.match(contentBlock, /min-width:\s*0;/);
  assert.match(sectionSidebarLayoutStylesSource, /scroll-margin-top:\s*84px;/);
});
