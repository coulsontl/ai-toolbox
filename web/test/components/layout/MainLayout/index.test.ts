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
const runtimeVisibleTabsSource = readSource('../../../../utils/runtimeVisibleTabs.ts');
const toolbarCollapseSource = readSource('../../../../utils/toolbarCollapse.ts');
const modulesSource = readSource('../../../../constants/modules.tsx');
const pluginsPageSource = readSource(
  '../../../../features/coding/plugins/pages/PluginsPage.tsx',
);
const pluginsPageStylesSource = readSource(
  '../../../../features/coding/plugins/pages/PluginsPage.module.less',
);
const pluginPageFrameSource = readSource(
  '../../../../features/coding/plugins/components/PluginPageFrame.tsx',
);
const pluginPageFrameStylesSource = readSource(
  '../../../../features/coding/plugins/components/PluginPageFrame.module.less',
);
const usePluginPagesSource = readSource(
  '../../../../features/coding/shared/plugins/usePluginPages.ts',
);
const pluginAccountsViewSource = readSource(
  '../../../../features/coding/plugins/components/PluginAccountsView.tsx',
);
const pluginModelRoutesViewSource = readSource(
  '../../../../features/coding/plugins/components/PluginModelRoutesView.tsx',
);
const pluginPersonasViewSource = readSource(
  '../../../../features/coding/plugins/components/PluginPersonasView.tsx',
);
const gatewayPageSource = readSource(
  '../../../../features/coding/gateway/pages/GatewayPage.tsx',
);
const backendSettingsSource = readSource('../../../../../tauri/src/settings/types.rs');
const backendAdapterSource = readSource('../../../../../tauri/src/settings/adapter.rs');
interface LocaleFile {
  subModules: Record<string, string>;
  settings: {
    tabVisibility: Record<string, string>;
  };
  plugins: {
    pageHost: Record<string, string>;
  };
}
const zhLocale = JSON.parse(readSource('../../../../i18n/locales/zh-CN.json')) as LocaleFile;
const enLocale = JSON.parse(readSource('../../../../i18n/locales/en-US.json')) as LocaleFile;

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

test('plugin shortcut top tabs are opt-in and default off on every side', () => {
  const frontendDefault = settingsApiSource.match(/visible_tabs: \[([^\]]*)\]/)?.[1] ?? '';
  assert.notEqual(frontendDefault, '');
  assert.doesNotMatch(frontendDefault, /pluginAccounts/);
  assert.doesNotMatch(frontendDefault, /pluginRoutes/);
  assert.doesNotMatch(frontendDefault, /pluginPersonas/);
  assert.doesNotMatch(frontendDefault, /pluginTasks/);
  assert.doesNotMatch(runtimeVisibleTabsSource, /pluginAccounts/);
  assert.doesNotMatch(runtimeVisibleTabsSource, /pluginRoutes/);
  assert.doesNotMatch(runtimeVisibleTabsSource, /pluginPersonas/);
  assert.doesNotMatch(runtimeVisibleTabsSource, /pluginTasks/);
  // Neither the backend defaults nor any historical baseline may ship the keys.
  assert.doesNotMatch(backendSettingsSource, /pluginAccounts|pluginRoutes|pluginPersonas|pluginTasks/);
  assert.doesNotMatch(backendAdapterSource, /pluginAccounts|pluginRoutes|pluginPersonas|pluginTasks/);
  // These are top-tab shortcuts, not sidebar pages or syncable modules.
  assert.doesNotMatch(settingsApiSource, /SIDEBAR_PAGE_KEYS = \[[^\]]*pluginAccounts/);
  assert.doesNotMatch(settingsApiSource, /SIDEBAR_PAGE_KEYS = \[[^\]]*pluginRoutes/);
  assert.doesNotMatch(settingsApiSource, /SIDEBAR_PAGE_KEYS = \[[^\]]*pluginPersonas/);
  assert.doesNotMatch(settingsApiSource, /SIDEBAR_PAGE_KEYS = \[[^\]]*pluginTasks/);

  assert.equal(zhLocale.subModules.pluginAccounts, '渠道与账号');
  assert.equal(zhLocale.subModules.pluginRoutes, '模型路由');
  assert.equal(zhLocale.subModules.pluginPersonas, '人设管理');
  assert.equal(zhLocale.subModules.pluginTasks, '定时任务');
  assert.equal(enLocale.subModules.pluginAccounts, 'Channels & Accounts');
  assert.equal(enLocale.subModules.pluginRoutes, 'Model Routes');
  assert.equal(enLocale.subModules.pluginPersonas, 'Personas');
  assert.equal(enLocale.subModules.pluginTasks, 'Scheduled Tasks');
});

test('gateway shortcut top tabs are opt-in and render standalone Gateway views', () => {
  const frontendDefault = settingsApiSource.match(/visible_tabs: \[([^\]]*)\]/)?.[1] ?? '';
  assert.notEqual(frontendDefault, '');
  assert.doesNotMatch(frontendDefault, /gatewayStatistics/);
  assert.doesNotMatch(frontendDefault, /gatewayRequests/);
  assert.doesNotMatch(runtimeVisibleTabsSource, /gatewayStatistics/);
  assert.doesNotMatch(runtimeVisibleTabsSource, /gatewayRequests/);
  // Neither the backend defaults nor any historical baseline may ship the keys.
  assert.doesNotMatch(backendSettingsSource, /gatewayStatistics|gatewayRequests/);
  assert.doesNotMatch(backendAdapterSource, /gatewayStatistics|gatewayRequests/);
  // These are top-tab shortcuts, not sidebar pages or syncable modules.
  assert.doesNotMatch(settingsApiSource, /SIDEBAR_PAGE_KEYS = \[[^\]]*gatewayStatistics/);
  assert.doesNotMatch(settingsApiSource, /SIDEBAR_PAGE_KEYS = \[[^\]]*gatewayRequests/);

  assert.equal(zhLocale.subModules.gatewayStatistics, '用量统计');
  assert.equal(zhLocale.subModules.gatewayRequests, '请求明细');
  assert.equal(enLocale.subModules.gatewayStatistics, 'Usage Stats');
  assert.equal(enLocale.subModules.gatewayRequests, 'Request Logs');

  // The gateway workspace tabs keep their own shorter labels.
  assert.match(
    readSource('../../../../features/coding/gateway/utils/gatewayNavigation.ts'),
    /labelKey: 'gateway\.page\.tabs\.statistics'/,
  );
});

test('MainLayout wires plugin shortcut tabs, pinned plugin pages, and PluginsButton exclusion', () => {
  assert.match(mainLayoutSource, /PLUGIN_SHORTCUT_SUB_TABS/);
  assert.match(
    mainLayoutSource,
    /\[\s*\.\.\.\(codingModule\?\.subTabs \|\| \[\]\),\s*\.\.\.PLUGIN_SHORTCUT_SUB_TABS,\s*\.\.\.GATEWAY_SHORTCUT_SUB_TABS,\s*\]/,
  );
  assert.match(modulesSource, /key: 'pluginAccounts'[^\n]*path: '\/plugins\/tab\/accounts'/);
  assert.match(modulesSource, /key: 'pluginRoutes'[^\n]*path: '\/plugins\/tab\/routes'/);
  assert.match(modulesSource, /key: 'pluginPersonas'[^\n]*path: '\/plugins\/tab\/personas'/);
  assert.match(modulesSource, /key: 'pluginTasks'[^\n]*path: '\/plugins\/tab\/tasks'/);
  assert.match(modulesSource, /key: 'gatewayStatistics'[^\n]*path: '\/gateway\/tab\/statistics'/);
  assert.match(modulesSource, /key: 'gatewayRequests'[^\n]*path: '\/gateway\/tab\/requests'/);
  assert.match(
    usePluginPagesSource,
    /path: getPluginsStandalonePagePath\(page\.pluginId, page\.pageId\)/,
  );
  assert.match(mainLayoutSource, /usePluginPages\(\)/);
  assert.match(
    mainLayoutSource,
    /pluginPageSubTabs\.filter\(\(tab\) => visibleTabs\.includes\(tab\.key\)\)/,
  );
  assert.match(
    mainLayoutSource,
    /resolvePluginTopTabKeyForPath\(pathname, pluginPages\)/,
  );
  assert.match(
    mainLayoutSource,
    /const isPluginsPathInTopTabs = isPluginsPage && matchedSubTab !== null;/,
  );
  assert.match(
    mainLayoutSource,
    /const isGatewayPathInTopTabs = isGatewayPage && matchedSubTab !== null;/,
  );
  assert.match(
    mainLayoutSource,
    /!isPluginsPathInTopTabs && !isGatewayPathInTopTabs\s*&& \(isStandalonePage \|\| routeChrome\.mode !== 'default'\)/,
  );
  assert.match(mainLayoutSource, /tab\.key === 'pluginAccounts'/);
  assert.match(
    mainLayoutSource,
    /<Users size=\{16\} className=\{styles\.tabIconColor\} \/>/,
  );
  assert.match(mainLayoutSource, /tab\.key === 'pluginRoutes'/);
  assert.match(
    mainLayoutSource,
    /<Route size=\{16\} className=\{styles\.tabIconColor\} \/>/,
  );
  assert.match(mainLayoutSource, /tab\.key === 'pluginPersonas'/);
  assert.match(
    mainLayoutSource,
    /<UserCog size=\{16\} className=\{styles\.tabIconColor\} \/>/,
  );
  assert.match(mainLayoutSource, /tab\.key === 'pluginTasks'/);
  assert.match(
    mainLayoutSource,
    /<Clock size=\{16\} className=\{styles\.tabIconColor\} \/>/,
  );
  assert.match(mainLayoutSource, /tab\.key === 'gatewayStatistics'/);
  assert.match(
    mainLayoutSource,
    /<BarChart3 size=\{16\} className=\{styles\.tabIconColor\} \/>/,
  );
  assert.match(mainLayoutSource, /tab\.key === 'gatewayRequests'/);
  assert.match(
    mainLayoutSource,
    /<FileText size=\{16\} className=\{styles\.tabIconColor\} \/>/,
  );
  assert.match(mainLayoutSource, /tab\.key\.startsWith\('page:'\)/);
  assert.match(
    mainLayoutSource,
    /<PluginsButton\s+hasActiveTopTab=\{isPluginsPathInTopTabs\}\s+targetPath=\{getLastPluginsPath\(\)\}\s*\/>/,
  );
  assert.match(
    mainLayoutSource,
    /<GatewayButton\s+hasActiveTopTab=\{isGatewayPathInTopTabs\}\s+targetPath=\{getLastGatewayPath\(\)\}\s*\/>/,
  );
  assert.match(
    mainLayoutSource,
    /isGatewayPathPinnedToTopTab\(location\.pathname, visibleTabs\)/,
  );
  assert.match(mainLayoutSource, /isStandaloneGatewayTabPath\(location\.pathname\)/);
  assert.match(
    mainLayoutSource,
    /if \(isStandaloneGatewayTabPath\(location\.pathname\)\) \{[\s\S]*?isGatewayPathPinnedToTopTab\(location\.pathname, visibleTabs\)[\s\S]*?navigate\(subTabs\[0\]\?\.path \?\? '\/settings', \{ replace: true \}\);/,
  );
  assert.match(
    mainLayoutSource,
    /currentSubTab\?\.startsWith\('page:'\) && !pluginPagesReady/,
  );
  assert.match(
    mainLayoutSource,
    /isPluginsPathPinnedToTopTab\(location\.pathname, visibleTabs, pluginPages\)/,
  );
  assert.match(mainLayoutSource, /isStandalonePluginsTabPath\(location\.pathname\)/);
  assert.match(mainLayoutSource, /location\.pathname\.startsWith\('\/plugins\/tab\/page\/'\)/);
  assert.match(mainLayoutSource, /visibleTabs\.some\(isPluginPageTabKey\)/);

  assert.equal(zhLocale.settings.tabVisibility.pluginPageTabHint !== undefined, true);
  assert.equal(enLocale.settings.tabVisibility.pluginPageTabHint !== undefined, true);
});

test('GatewayPage hides its header and control notices in standalone top tabs', () => {
  assert.match(
    gatewayPageSource,
    /const isStandaloneTab = isStandaloneGatewayTabPath\(location\.pathname\);/,
  );
  assert.match(gatewayPageSource, /if \(isStandaloneTab\) return;/);
  assert.match(gatewayPageSource, /\}, \[isStandaloneTab\]\);/);
  assert.match(gatewayPageSource, /\{isStandaloneTab \? null : \(/);
  assert.match(
    gatewayPageSource,
    /\['--gateway-header-height' as any\]: isStandaloneTab \? '0px' : `\$\{headerHeight\}px`/,
  );
  assert.match(gatewayPageSource, /\{!isStandaloneTab && notice \? \(/);
  assert.match(gatewayPageSource, /\{!isStandaloneTab && status\?\.last_error \? \(/);
  assert.match(gatewayPageSource, /rememberLastGatewayPath\(`\$\{location\.pathname\}\$\{location\.search\}`\)/);
});

test('standalone top-bar plugin tabs render without plugin-center chrome', () => {
  // PluginsPage hides the sidebar/scrim in standalone mode and switches root
  // padding per route kind; management mode keeps the existing sidebar.
  assert.match(pluginsPageSource, /const isStandaloneTab = isStandalonePluginsTabPath\(location\.pathname\);/);
  assert.match(pluginsPageSource, /\{isStandaloneTab \? null : \(/);
  assert.match(pluginsPageSource, /styles\.pluginsPageStandalonePage/);
  assert.match(pluginsPageSource, /styles\.pluginsPageStandaloneManage/);
  assert.match(pluginsPageSource, /standalone=\{isStandaloneTab\}/);
  assert.match(pluginsPageStylesSource, /\.pluginsPageStandalonePage\s*\{[^}]*padding: 0;/);
  assert.match(
    pluginsPageStylesSource,
    /\.pluginsPageStandalonePage\s*\{[^}]*background: var\(--color-bg-container\);/,
  );
  assert.match(pluginsPageStylesSource, /\.pluginsPageStandaloneManage\s*\{[^}]*padding: 16px 24px 0;/);

  // PluginPageFrame hides the whole top bar in standalone mode and drops the
  // rounded card border so the iframe fills the viewport.
  assert.match(pluginPageFrameSource, /standalone\?: boolean;/);
  assert.match(pluginPageFrameSource, /standalone = false/);
  assert.match(pluginPageFrameSource, /\{standalone \? null : \(/);
  assert.match(pluginPageFrameSource, /standalone \? styles\.frameStandalone : ''/);
  assert.match(pluginPageFrameStylesSource, /\.frameStandalone\s*\{[^}]*border: 0;/);
  assert.match(pluginPageFrameStylesSource, /\.frameStandalone\s*\{[^}]*border-radius: 0;/);
});

test('Module Visibility exposes plugin shortcuts and pinned plugin pages on the left row', () => {
  assert.match(
    generalSettingsSource,
    /const PLUGIN_SHORTCUT_TABS = \['pluginAccounts', 'pluginRoutes', 'pluginPersonas', 'pluginTasks'\] as const;/,
  );
  assert.match(
    generalSettingsSource,
    /const GATEWAY_SHORTCUT_TABS = \['gatewayStatistics', 'gatewayRequests'\] as const;/,
  );
  assert.match(
    generalSettingsSource,
    /const LEFT_TOGGLEABLE_TABS = \[\s*\.\.\.CODING_TABS,\s*\.\.\.PLUGIN_SHORTCUT_TABS,\s*\.\.\.GATEWAY_SHORTCUT_TABS,\s*\] as const;/,
  );
  assert.match(generalSettingsSource, /usePluginPages\(\)/);
  assert.match(
    generalSettingsSource,
    /pluginPageSubTabs\.filter\(\(tab\) => visibleTabs\.includes\(tab\.key\)\)/,
  );
  assert.match(generalSettingsSource, /pluginPagePathByKey/);
  assert.match(
    generalSettingsSource,
    /getPluginPageTabKey\(page\),\s*getPluginsCustomPagePath\(page\.pluginId, page\.pageId\)/,
  );
  assert.match(
    generalSettingsSource,
    /const handlePluginPageChipClick = \(key: string\) => \{\s*if \(!visibleTabs\.includes\('plugins'\)\)/,
  );
  assert.match(generalSettingsSource, /buildCodingTabOrder\(\s*LEFT_TOGGLEABLE_TABS/);
  assert.match(
    generalSettingsSource,
    /rebuildVisibleTabsAfterCodingReorder\([\s\S]*?LEFT_TOGGLEABLE_TABS/,
  );
  assert.match(
    generalSettingsSource,
    /rebuildVisibleTabsAfterCodingToggle\([\s\S]*?LEFT_TOGGLEABLE_TABS/,
  );
  assert.match(generalSettingsSource, /isPluginPageTabKey\(key\)/);
  assert.match(generalSettingsSource, /t\('settings\.tabVisibility\.pluginPageTabHint'\)/);

  // The "show in top bar" switch belongs to plugin pages only, not the
  // shortcut views.
  assert.match(
    pluginPageFrameSource,
    /<Switch[\s\S]*?size="small"[\s\S]*?checked=\{pinnedToTop\}[\s\S]*?onChange=\{onTogglePinToTop\}/,
  );
  assert.match(pluginPageFrameSource, /t\('plugins\.pageHost\.showInTopBar'\)/);
  assert.match(pluginPageFrameSource, /t\('plugins\.pageHost\.showInTopBarTooltip'\)/);
  assert.match(pluginPageFrameSource, /styles\.actionsDivider/);
  assert.doesNotMatch(pluginAccountsViewSource, /showInTopBar/);
  assert.doesNotMatch(pluginModelRoutesViewSource, /showInTopBar/);
  assert.doesNotMatch(pluginPersonasViewSource, /showInTopBar/);
});
