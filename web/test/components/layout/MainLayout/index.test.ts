import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';

const readSource = (relativePath: string) =>
  readFileSync(new URL(relativePath, import.meta.url), 'utf8');

const mainLayoutSource = readSource('../../../../components/layout/MainLayout/index.tsx');
const generalSettingsSource = readSource(
  '../../../../features/settings/pages/GeneralSettingsPage.tsx',
);
const settingsApiSource = readSource('../../../../services/settingsApi.ts');
const toolbarCollapseSource = readSource('../../../../utils/toolbarCollapse.ts');
const backendSettingsSource = readSource('../../../../../tauri/src/settings/types.rs');
const backendAdapterSource = readSource('../../../../../tauri/src/settings/adapter.rs');
const zhLocale = JSON.parse(readSource('../../../../i18n/locales/zh-CN.json')) as {
  subModules: Record<string, string>;
};
const enLocale = JSON.parse(readSource('../../../../i18n/locales/en-US.json')) as {
  subModules: Record<string, string>;
};

/**
 * The embedded browser has no route of its own, so `visibleTabs` is the only gate
 * on its toolbar entry. It is an opt-in tab: absent from the backend default
 * `visible_tabs` and from the frontend default settings, so a fresh install shows
 * no browser entry until the user turns it on in 设置 -> 模块显示（右侧）.
 */
test('the browser toolbar entry is opt-in and gated by visibleTabs', () => {
  assert.match(
    mainLayoutSource,
    /const isMiniBrowserVisible = capabilities\.supportsMiniBrowser && visibleTabs\.includes\('miniBrowser'\);/,
  );
  assert.match(mainLayoutSource, /if \(isMiniBrowserVisible\) \{/);
  assert.match(
    mainLayoutSource,
    /rightToolbarNodeByKey\.set\('miniBrowser', <MiniBrowserButton \/>\);/,
  );

  // Default hidden: neither default set may ship the key.
  const frontendDefault = settingsApiSource.match(/visible_tabs: \[([^\]]*)\]/)?.[1] ?? '';
  assert.notEqual(frontendDefault, '');
  assert.doesNotMatch(frontendDefault, /miniBrowser/);
  // The backend default and every historical baseline must stay free of the key:
  // adding it to either would make the tab visible on a fresh install.
  assert.doesNotMatch(backendSettingsSource, /miniBrowser/);
  assert.doesNotMatch(backendAdapterSource, /miniBrowser/);

  // The right-side toggle rows share the toolbar order with MainLayout, and the
  // shared order still ships the opt-in browser key. Both locales label it.
  assert.match(
    generalSettingsSource,
    /const defaultRightTabs = React\.useMemo\(\(\) => getRightToolbarOrder\(isWindows\), \[isWindows\]\);/,
  );
  assert.match(generalSettingsSource, /resolveRightToolbarOrder\(isWindows, rightToolbarOrder\)/);
  assert.match(toolbarCollapseSource, /'miniBrowser'/);
  assert.equal(zhLocale.subModules.miniBrowser, '浏览器');
  assert.equal(enLocale.subModules.miniBrowser, 'Browser');
});

test('Skills and MCP entries follow visibleTabs and participate in the collapsed group', () => {
  // Both buttons used to render unconditionally; their visibility and route
  // eviction now follow the same `visibleTabs` entry as the toolbar split.
  assert.match(mainLayoutSource, /const isSkillsVisible = visibleTabs\.includes\('skills'\);/);
  assert.match(mainLayoutSource, /const isMcpVisible = visibleTabs\.includes\('mcp'\);/);
  assert.match(mainLayoutSource, /if \(isSkillsVisible\) \{/);
  assert.match(mainLayoutSource, /if \(isMcpVisible\) \{/);
  assert.match(mainLayoutSource, /rightToolbarNodeByKey\.set\('skills', <SkillsButton \/>\);/);
  assert.match(mainLayoutSource, /rightToolbarNodeByKey\.set\('mcp', <McpButton \/>\);/);
  assert.match(mainLayoutSource, /!isSkillsPage \|\| isSkillsVisible/);
  assert.match(mainLayoutSource, /!isMcpPage \|\| isMcpVisible/);

  // Default settings show both entries; the opt-in browser stays absent.
  const frontendDefault = settingsApiSource.match(/visible_tabs: \[([^\]]*)\]/)?.[1] ?? '';
  assert.match(frontendDefault, /'skills', 'mcp'/);
  assert.doesNotMatch(frontendDefault, /miniBrowser/);
  assert.match(settingsApiSource, /collapsed_toolbar_tabs: \[\]/);
  assert.match(settingsApiSource, /right_toolbar_order: \[\]/);
  assert.equal(zhLocale.subModules.skills, 'Skills');
  assert.equal(zhLocale.subModules.mcp, 'MCP');
  assert.equal(enLocale.subModules.skills, 'Skills');
  assert.equal(enLocale.subModules.mcp, 'MCP');
});

test('the toolbar partition stays collapsed by default and only shows the toggle when needed', () => {
  assert.match(
    mainLayoutSource,
    /const \{ visibleTabs, collapsedToolbarTabs, rightToolbarOrder \} = useSettingsStore\(\);/,
  );
  assert.match(
    mainLayoutSource,
    /partitionRightToolbarItems\(rightToolbarItems, collapsedToolbarTabs\)/,
  );
  assert.match(
    mainLayoutSource,
    /const \[collapsedToolbarExpanded, setCollapsedToolbarExpanded\] = React\.useState\(false\);/,
  );
  // No collapsed entries means no toggle button and no stale expanded state.
  assert.match(mainLayoutSource, /collapsedToolbarItems\.length === 0/);
  assert.match(mainLayoutSource, /setCollapsedToolbarExpanded\(false\)/);
  assert.match(mainLayoutSource, /collapsedToolbarItems\.length > 0/);
  assert.match(mainLayoutSource, /aria-expanded=\{collapsedToolbarExpanded\}/);
  assert.match(mainLayoutSource, /aria-hidden=\{!collapsedToolbarExpanded\}/);
  assert.match(mainLayoutSource, /inert=\{!collapsedToolbarExpanded \? true : undefined\}/);
});

test('right-side entries render in the saved drag order and can be reordered in Settings', () => {
  // MainLayout renders the resolved order, so pinned and collapsed entries both
  // follow the user's drag result.
  assert.match(
    mainLayoutSource,
    /for \(const key of resolveRightToolbarOrder\(isWindows, rightToolbarOrder\)\) \{/,
  );

  // Settings persists a right-row drag through mergeRightToolbarOrder so
  // cross-platform keys (e.g. WSL saved on Windows) survive a macOS/Linux edit.
  assert.match(
    generalSettingsSource,
    /\n\s*rightToolbarOrder,\s*\n\s*setRightToolbarOrder,\s*\n\s*\} = useSettingsStore\(\);/,
  );
  assert.match(
    generalSettingsSource,
    /const orderedRightTabs = React\.useMemo\(\s*\(\) => resolveRightToolbarOrder\(isWindows, rightToolbarOrder\),\s*\[isWindows, rightToolbarOrder\],\s*\);/,
  );
  assert.match(
    generalSettingsSource,
    /setRightToolbarOrder\(mergeRightToolbarOrder\(newOrder, rightToolbarOrder, isWindows\)\);/,
  );
  assert.match(generalSettingsSource, /onDragEnd=\{handleRightDragEnd\}/);
  assert.match(generalSettingsSource, /<SortableTabChip/);
  assert.match(
    generalSettingsSource,
    /const visibleRightTabs = orderedRightTabs\.filter\(\(key\) => visibleTabs\.includes\(key\)\);/,
  );
  assert.match(generalSettingsSource, /reorderMode=\{reorderMode\}/);
});
