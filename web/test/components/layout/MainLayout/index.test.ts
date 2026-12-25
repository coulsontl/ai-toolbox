import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
import test from 'node:test';

import { defaultSettings } from '../../../../services/settingsApi.ts';

const readSource = (relativePath: string) =>
  readFileSync(new URL(relativePath, import.meta.url), 'utf8');

const mainLayoutSource = readSource('../../../../components/layout/MainLayout/index.tsx');
const mainLayoutStylesSource = readSource(
  '../../../../components/layout/MainLayout/styles.module.less',
);
const leftNavSidebarSource = readSource(
  '../../../../components/layout/MainLayout/LeftNavSidebar.tsx',
);
const leftNavSidebarStylesSource = readSource(
  '../../../../components/layout/MainLayout/LeftNavSidebar.module.less',
);
const settingsSplitLayoutStylesSource = readSource(
  '../../../../components/layout/SettingsSplitLayout/SettingsSplitLayout.module.less',
);
const generalSettingsSource = readSource(
  '../../../../features/settings/pages/GeneralSettingsPage.tsx',
);
const generalSettingsStylesSource = readSource(
  '../../../../features/settings/pages/GeneralSettingsPage.module.less',
);
const settingsApiSource = readSource('../../../../services/settingsApi.ts');
const settingsStoreSource = readSource('../../../../stores/settingsStore.ts');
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
    nav: Record<string, string>;
    leftNav: Record<string, string>;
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

test('navigation layout settings default to the top bar and normalize persisted values', () => {
  assert.equal(defaultSettings.nav_layout, 'top');
  assert.equal(defaultSettings.left_nav_collapsed, false);

  assert.match(settingsApiSource, /export type NavLayout = 'top' \| 'left';/);
  assert.match(settingsApiSource, /nav_layout: NavLayout;/);
  assert.match(settingsApiSource, /left_nav_collapsed: boolean;/);
  assert.match(settingsApiSource, /nav_layout: 'top',/);
  assert.match(settingsApiSource, /left_nav_collapsed: false,/);
  assert.match(settingsApiSource, /nav_layout: settings\.nav_layout === 'left' \? 'left' : 'top',/);
  assert.match(settingsApiSource, /left_nav_collapsed: settings\.left_nav_collapsed \?\? false,/);

  assert.match(settingsStoreSource, /navLayout: NavLayout;/);
  assert.match(settingsStoreSource, /leftNavCollapsed: boolean;/);
  assert.match(settingsStoreSource, /setNavLayout: \(layout: NavLayout\) => Promise<void>;/);
  assert.match(settingsStoreSource, /setLeftNavCollapsed: \(collapsed: boolean\) => Promise<void>;/);
  assert.match(settingsStoreSource, /navLayout: defaultSettings\.nav_layout,/);
  assert.match(settingsStoreSource, /leftNavCollapsed: defaultSettings\.left_nav_collapsed,/);
  assert.match(settingsStoreSource, /navLayout: settings\.nav_layout === 'left' \? 'left' : 'top',/);
  assert.match(settingsStoreSource, /leftNavCollapsed: settings\.left_nav_collapsed \?\? false,/);
  // Both setters save optimistically and roll back on failure.
  assert.match(
    settingsStoreSource,
    /setNavLayout: async \(layout\) => \{[\s\S]*?const previousLayout = get\(\)\.navLayout;[\s\S]*?nav_layout: layout,[\s\S]*?set\(\{ navLayout: previousLayout \}\);[\s\S]*?throw error;/,
  );
  assert.match(
    settingsStoreSource,
    /setLeftNavCollapsed: async \(collapsed\) => \{[\s\S]*?const previousValue = get\(\)\.leftNavCollapsed;[\s\S]*?left_nav_collapsed: collapsed,[\s\S]*?set\(\{ leftNavCollapsed: previousValue \}\);[\s\S]*?throw error;/,
  );
});

test('MainLayout renders the left sidebar and drops the top header height in left layout mode', () => {
  assert.match(
    mainLayoutSource,
    /import LeftNavSidebar, \{ type LeftNavSidebarItem \} from '\.\/LeftNavSidebar';/,
  );
  assert.match(
    mainLayoutSource,
    /const \{ navLayout, leftNavCollapsed, setLeftNavCollapsed \} = useSettingsStore\(\);/,
  );
  assert.match(mainLayoutSource, /const useLeftNav = navLayout === 'left' && showAppHeader;/);
  assert.match(
    mainLayoutSource,
    /const contentTopOffset = useLeftNav \? DRAG_BAR_HEIGHT : showAppHeader \? CONTENT_TOP_OFFSET : DRAG_BAR_HEIGHT;/,
  );
  assert.match(mainLayoutSource, /styles\.layoutLeftNav/);
  assert.match(
    mainLayoutSource,
    /<LeftNavSidebar[\s\S]*?collapsed=\{leftNavCollapsed\}[\s\S]*?onToggleCollapsed=\{handleToggleLeftNavCollapsed\}/,
  );
  assert.match(mainLayoutSource, /setLeftNavCollapsed\(!leftNavCollapsed\)/);
  assert.match(
    mainLayoutSource,
    /className=\{`\$\{styles\.main\} \$\{useLeftNav \? styles\.mainLeftNav : ''\}`\}/,
  );

  assert.match(mainLayoutStylesSource, /\.layoutLeftNav \{\s*flex-direction: row;\s*\}/);
  assert.match(
    mainLayoutStylesSource,
    /\.mainLeftNav \{\s*position: relative;\s*flex: 1;\s*min-width: 0;\s*height: 100vh;\s*box-sizing: border-box;\s*overflow-y: auto;\s*padding-top: var\(--content-top-offset\);\s*\}/,
  );
});

test('LeftNavSidebar reuses top-tab icons, bottom entries and keeps the collapsed group inert', () => {
  // One shared icon renderer feeds both the top tab strip and the sidebar.
  assert.match(mainLayoutSource, /const renderSubTabIcon = \(tab: SubTab\): React\.ReactNode => \{/);
  assert.match(mainLayoutSource, /icon: renderSubTabIcon\(tab\),/);
  assert.match(mainLayoutSource, /\{renderSubTabIcon\(tab\)\}/);

  // Bottom entries mirror top-toolbar visibility, status rules and drag order.
  for (const key of ['ssh', 'wsl', 'skills', 'mcp', 'miniBrowser', 'gateway', 'plugins', 'image']) {
    assert.match(mainLayoutSource, new RegExp(`leftNavBottomItemByKey\\.set\\('${key}',`));
  }
  assert.match(
    mainLayoutSource,
    /partitionRightToolbarItems\(leftNavBottomItems, collapsedToolbarTabs\)/,
  );
  assert.match(mainLayoutSource, /leftNavSettingsItem/);
  assert.match(mainLayoutSource, /new CustomEvent\('open-ssh-settings'\)/);
  assert.match(mainLayoutSource, /new CustomEvent\('open-wsl-settings'\)/);
  assert.match(mainLayoutSource, /settings\.ssh\.indicator\.tooltip/);
  assert.match(mainLayoutSource, /settings\.wsl\.indicator\.tooltip/);
  assert.match(mainLayoutSource, /navigate\(getLastGatewayPath\(\)\)/);
  assert.match(mainLayoutSource, /navigate\(getLastPluginsPath\(\)\)/);

  // SSH / WSL dots stay visual-only, but each color gets a matching status
  // label for the accessible name and tooltip.
  assert.match(mainLayoutSource, /const getLeftNavStatusLabel = \(/);
  assert.match(mainLayoutSource, /statusLabel: getLeftNavStatusLabel\(sshStatusColor\)/);
  assert.match(mainLayoutSource, /statusLabel: getLeftNavStatusLabel\(wslStatusColor\)/);
  for (const key of ['statusDisabled', 'statusConnected', 'statusIdle', 'statusError']) {
    assert.match(mainLayoutSource, new RegExp(`settings\\.leftNav\\.${key}`));
  }
  assert.match(leftNavSidebarSource, /statusLabel\?: string;/);
  assert.match(leftNavSidebarSource, /const baseTooltip = item\.tooltip \?\? item\.label;/);
  assert.match(
    leftNavSidebarSource,
    /item\.statusLabel && !baseTooltip\.includes\(item\.statusLabel\)\s*\?\s*`\$\{baseTooltip\} · \$\{item\.statusLabel\}`\s*:\s*baseTooltip;/,
  );
  assert.match(
    leftNavSidebarSource,
    /const tooltipTitle = collapsed \|\| item\.statusLabel \? statusTooltip : undefined;/,
  );
  assert.match(
    leftNavSidebarSource,
    /const ariaLabel = item\.statusLabel\s*\?\s*`\$\{item\.label\} \(\$\{item\.statusLabel\}\)`\s*:\s*item\.label;/,
  );

  // Sidebar chrome: scheme A wordmark header, collapse toggle, right-side tooltips.
  // The brand mark reuses the app-icon AI glyph without its blue background,
  // paired with the "Toolbox" wordmark.
  assert.doesNotMatch(leftNavSidebarSource, /icon\.png|tray-icon\.png/);
  assert.doesNotMatch(leftNavSidebarSource, /styles\.brandIcon|styles\.brandTitle/);
  assert.match(leftNavSidebarSource, /styles\.brandWordmark/);
  assert.match(
    leftNavSidebarSource,
    /import AiMarkIcon from '@\/assets\/ai-mark\.png';/,
  );
  // macOS drag regions do not inherit: both brand children carry the attribute too.
  assert.match(
    leftNavSidebarSource,
    /<img\s+src=\{AiMarkIcon\}\s+alt=""\s+className=\{styles\.brandMark\}\s+aria-hidden="true"\s+data-tauri-drag-region\s*\/>\s*<span data-tauri-drag-region>Toolbox<\/span>/,
  );
  assert.doesNotMatch(
    leftNavSidebarSource,
    /styles\.brandSpark|styles\.brandWordmarkDim|Sparkle|AIBOX|>BOX</,
  );
  assert.match(leftNavSidebarSource, /<PanelLeft size=\{16\} strokeWidth=\{1\.6\} \/>/);
  assert.match(leftNavSidebarSource, /<PanelRight size=\{16\} strokeWidth=\{1\.6\} \/>/);
  // The collapsed expand button mirrors the reference rail glyph: narrow
  // column on the right, while the expanded header keeps the left-side glyph.
  assert.match(
    leftNavSidebarSource,
    /collapsed \? \([\s\S]*?<PanelRight size=\{16\} strokeWidth=\{1\.6\} \/>/,
  );
  assert.doesNotMatch(leftNavSidebarSource, /PanelLeftClose|PanelLeftOpen|PanelRightClose|PanelRightOpen/);
  assert.match(leftNavSidebarSource, /t\('settings\.nav\.collapse'\)/);
  assert.match(leftNavSidebarSource, /t\('settings\.nav\.expand'\)/);
  assert.match(leftNavSidebarSource, /placement="right"/);

  // Bottom collapsed group is collapsed by default, expands above the arrow
  // toggle and stays unreachable by keyboard while hidden (aria-hidden + inert).
  assert.match(leftNavSidebarSource, /const collapsedGroupToggleLabel = collapsedGroupExpanded/);
  assert.match(leftNavSidebarSource, /aria-expanded=\{collapsedGroupExpanded\}/);
  assert.match(leftNavSidebarSource, /aria-hidden=\{!collapsedGroupExpanded\}/);
  assert.match(leftNavSidebarSource, /inert=\{!collapsedGroupExpanded \? true : undefined\}/);
  assert.match(leftNavSidebarSource, /settings\.leftNav\.expandGroup/);
  assert.match(leftNavSidebarSource, /settings\.leftNav\.collapseGroup/);
  assert.match(
    leftNavSidebarSource,
    /import \{ ChevronsUp, PanelLeft, PanelRight \} from 'lucide-react';/,
  );
  assert.doesNotMatch(leftNavSidebarSource, /Ellipsis|ChevronDown/);
  assert.match(leftNavSidebarSource, /<ChevronsUp[\s\S]*?size=\{16\}/);
  assert.match(
    leftNavSidebarSource,
    /aria-hidden=\{!collapsedGroupExpanded\}[\s\S]*?inert=\{!collapsedGroupExpanded \? true : undefined\}[\s\S]*?<Tooltip title=\{collapsedGroupToggleLabel\} placement="right">[\s\S]*?className=\{joinClassNames\(styles\.navItem, styles\.groupToggle\)\}[\s\S]*?<ChevronsUp/,
  );
  assert.match(leftNavSidebarSource, /styles\.groupToggleIconFlipped/);
  assert.match(
    leftNavSidebarSource,
    /className=\{joinClassNames\(styles\.navItem, styles\.groupToggle\)\}/,
  );
  assert.match(leftNavSidebarSource, /t\('settings\.leftNav\.expand'\)/);
  assert.match(leftNavSidebarSource, /t\('settings\.leftNav\.collapse'\)/);
  assert.doesNotMatch(leftNavSidebarSource, /settings\.leftNav\.more/);
  assert.doesNotMatch(leftNavSidebarSource, /styles\.groupLabel/);

  assert.match(leftNavSidebarStylesSource, /\.sidebar \{[\s\S]*?flex: 0 0 192px;/);
  assert.match(
    leftNavSidebarStylesSource,
    /\.sidebar \{[\s\S]*?border-right: 1px solid var\(--color-border\);[\s\S]*?background: var\(--color-bg-container\);/,
  );
  assert.match(leftNavSidebarStylesSource, /\.sidebarCollapsed \{[\s\S]*?flex: 0 0 56px;/);
  assert.match(
    leftNavSidebarStylesSource,
    /\.sidebarCollapsed \.statusDot \{[\s\S]*?box-shadow: 0 0 0 2px var\(--color-bg-container\);/,
  );
  assert.match(leftNavSidebarStylesSource, /\.bottomArea \{[\s\S]*?max-height: 45%;/);
  assert.doesNotMatch(leftNavSidebarStylesSource, /\.bottomArea \{[^}]*border-top/);
  assert.doesNotMatch(leftNavSidebarStylesSource, /\.groupLabel/);
  assert.match(leftNavSidebarStylesSource, /\.statusDotGreen \{[\s\S]*?var\(--ant-color-success/);
  assert.match(leftNavSidebarStylesSource, /\.statusDotOrange \{[\s\S]*?var\(--ant-color-warning/);
  assert.match(leftNavSidebarStylesSource, /\.statusDotRed \{[\s\S]*?var\(--ant-color-error/);

  // Minimal pill styling: transparent rows, pill hover/selected fills and
  // circular icon-only buttons when the rail is collapsed.
  assert.match(
    leftNavSidebarStylesSource,
    /\.navItem \{[\s\S]*?padding: 0 12px;[\s\S]*?border: none;[\s\S]*?border-radius: 999px;[\s\S]*?background: transparent;/,
  );
  // 13px labels inside overflow: hidden need a taller line box so descenders
  // (g/y/p/q) are not clipped in the left sidebar and Settings sidebar.
  assert.match(leftNavSidebarStylesSource, /\.navItem \{[^}]*?line-height: 20px;/);
  assert.doesNotMatch(leftNavSidebarStylesSource, /\.navItem \{[^}]*?line-height: 1;/);
  assert.match(settingsSplitLayoutStylesSource, /\.navItem \{[^}]*?line-height: 20px;/);
  assert.doesNotMatch(settingsSplitLayoutStylesSource, /\.navItem \{[^}]*?line-height: 1;/);
  // Primary text colour keeps sidebar labels as crisp as the top tabs in both
  // the left navigation rail and the settings sidebar.
  assert.match(leftNavSidebarStylesSource, /\.navItem \{[^}]*?color: var\(--color-text-primary\);/);
  assert.doesNotMatch(leftNavSidebarStylesSource, /\.navItem \{[^}]*?color: var\(--color-text-secondary\);/);
  assert.match(settingsSplitLayoutStylesSource, /\.navItem \{[^}]*?color: var\(--color-text-primary\);/);
  assert.doesNotMatch(
    settingsSplitLayoutStylesSource,
    /\.navItem \{[^}]*?color: var\(--color-text-secondary\);/,
  );
  // Light-theme active text uses the darker primary-active tone so the label
  // stays WCAG AA (4.63:1 on the selected pill); hover matches.
  assert.match(
    leftNavSidebarStylesSource,
    /\.navItemActive \{[\s\S]*?background: var\(--color-bg-selected\);[\s\S]*?color: var\(--ant-color-primary-active, #096dd9\);[\s\S]*?&:hover \{[\s\S]*?color: var\(--ant-color-primary-active, #096dd9\);/,
  );
  assert.doesNotMatch(
    leftNavSidebarStylesSource,
    /\.navItemActive \{[\s\S]*?color: var\(--ant-color-primary, #1677ff\);/,
  );
  assert.match(
    leftNavSidebarStylesSource,
    /:global\(\[data-theme='dark'\]\) \.navItemActive \{[\s\S]*?color-mix\(in srgb, var\(--ant-color-primary, var\(--color-primary\)\) 18%, transparent\);/,
  );
  assert.match(
    leftNavSidebarStylesSource,
    /\.sidebarCollapsed \.navItem \{[\s\S]*?width: 36px;/,
  );
  assert.match(leftNavSidebarStylesSource, /\.groupToggleIconFlipped \{\s*transform: rotate\(180deg\);\s*\}/);

  // Scheme A wordmark uses theme tokens; the old bitmap icon class is gone.
  assert.doesNotMatch(leftNavSidebarStylesSource, /\.brandIcon\b/);
  assert.doesNotMatch(leftNavSidebarStylesSource, /\.brandTitle\b/);
  assert.match(
    leftNavSidebarStylesSource,
    /\.brandWordmark \{[\s\S]*?font-family: ui-monospace, 'SFMono-Regular', 'JetBrains Mono', Menlo, Consolas, monospace;[\s\S]*?font-size: 13px;[\s\S]*?font-weight: 700;[\s\S]*?letter-spacing: 0\.08em;/,
  );
  // The brand row shares the nav-item columns: mark centre on x=28px
  // (14px header padding + 5px + 18px/2) and label left on x=46px.
  assert.match(
    leftNavSidebarStylesSource,
    /\.brandWordmark \{[\s\S]*?gap: 9px;[\s\S]*?padding-left: 5px;/,
  );
  assert.doesNotMatch(leftNavSidebarStylesSource, /\.brandSpark\b|\.brandWordmarkDim\b/);
  assert.match(
    leftNavSidebarStylesSource,
    /\.brandMark \{[\s\S]*?display: block;[\s\S]*?width: 18px;[\s\S]*?height: 18px;[\s\S]*?flex: 0 0 auto;[\s\S]*?object-fit: contain;[\s\S]*?transform: translateY\(-0\.5px\);/,
  );
  assert.ok(existsSync(new URL('../../../../assets/ai-mark.png', import.meta.url)));
  assert.match(
    leftNavSidebarStylesSource,
    /\.header \{[\s\S]*?justify-content: space-between;[\s\S]*?padding: 12px 10px 10px 14px;/,
  );
  assert.match(
    leftNavSidebarStylesSource,
    /\.navCollapse \{[\s\S]*?width: 28px;[\s\S]*?height: 28px;[\s\S]*?border-radius: 7px;[\s\S]*?color: var\(--color-text-tertiary\);/,
  );
  assert.match(leftNavSidebarStylesSource, /\.navCollapse \{[\s\S]*?margin-left: auto;/);
  assert.doesNotMatch(leftNavSidebarSource, /settings\.tabVisibility\.bottomEntries/);

  // Bottom toggle reuses the .navItem row so expanded labels align with the
  // entries below; its arrow flips downward while expanded.
  assert.match(
    leftNavSidebarStylesSource,
    /\.groupToggle \{\s*color: var\(--color-text-secondary\);\s*\}/,
  );
  // Expanded header: wordmark first, then the right-aligned PanelLeft toggle.
  assert.match(
    leftNavSidebarSource,
    /styles\.brandWordmark[\s\S]*?<Tooltip title=\{t\('settings\.nav\.collapse'\)\}[\s\S]*?<PanelLeft size=\{16\} strokeWidth=\{1\.6\} \/>/,
  );
});

test('Module Visibility exposes navigation layout and left sidebar label settings', () => {
  assert.match(
    generalSettingsSource,
    /navLayout,\s*\n\s*setNavLayout,\s*\n\s*leftNavCollapsed,\s*\n\s*setLeftNavCollapsed,/,
  );
  assert.match(
    generalSettingsSource,
    /import \{ ManagementSegmented \} from '@\/features\/coding\/shared\/management';/,
  );
  assert.match(
    generalSettingsSource,
    /<ManagementSegmented<'top' \| 'left'>[\s\S]*?value=\{navLayout\}[\s\S]*?ariaLabel=\{t\('settings\.tabVisibility\.navLayout'\)\}/,
  );
  assert.match(
    generalSettingsSource,
    /<ManagementSegmented<'expanded' \| 'collapsed'>[\s\S]*?value=\{leftNavCollapsed \? 'collapsed' : 'expanded'\}[\s\S]*?ariaLabel=\{t\('settings\.tabVisibility\.leftNavDisplay'\)\}/,
  );
  assert.doesNotMatch(generalSettingsSource, /<Segmented\b/);
  assert.doesNotMatch(generalSettingsSource, /\bSegmented,|\bSegmented\s*\}/);
  assert.match(generalSettingsSource, /setNavLayout\(value === 'left' \? 'left' : 'top'\)/);
  assert.match(generalSettingsSource, /value=\{leftNavCollapsed \? 'collapsed' : 'expanded'\}/);
  assert.match(generalSettingsSource, /setLeftNavCollapsed\(value === 'collapsed'\)/);
  assert.match(
    generalSettingsSource,
    /\{navLayout === 'left'\s*\n\s*\? t\('settings\.tabVisibility\.hintLeft'\)\s*\n\s*: t\('settings\.tabVisibility\.hint'\)\}/,
  );
  assert.match(generalSettingsSource, /settings\.tabVisibility\.mainNav/);
  assert.match(generalSettingsSource, /settings\.tabVisibility\.bottomEntries/);
  assert.match(generalSettingsSource, /settings\.tabVisibility\.collapsedEmptyLeft/);
  assert.match(generalSettingsSource, /settings\.tabVisibility\.collapsedHintLeft/);
  assert.match(generalSettingsSource, /t\('settings\.tabVisibility\.navLayout'\)/);
  assert.match(generalSettingsSource, /t\('settings\.tabVisibility\.navLayoutTop'\)/);
  assert.match(generalSettingsSource, /t\('settings\.tabVisibility\.navLayoutLeft'\)/);
  assert.match(generalSettingsSource, /t\('settings\.tabVisibility\.leftNavDisplay'\)/);
  assert.match(generalSettingsSource, /t\('settings\.tabVisibility\.leftNavExpanded'\)/);
  assert.match(generalSettingsSource, /t\('settings\.tabVisibility\.leftNavCollapsed'\)/);
  assert.match(generalSettingsSource, /t\('settings\.tabVisibility\.navLayoutHint'\)/);
  assert.match(generalSettingsStylesSource, /\.navLayoutConfig \{/);

  // Existing top-layout copy stays available in both locales, and every new
  // key exists symmetrically in Chinese and English.
  const tabVisibilityKeys = [
    'hint',
    'hintLeft',
    'codingTabs',
    'mainNav',
    'otherModules',
    'bottomEntries',
    'collapsedModules',
    'collapsedEmpty',
    'collapsedEmptyLeft',
    'collapsedHint',
    'collapsedHintLeft',
    'navLayout',
    'navLayoutTop',
    'navLayoutLeft',
    'leftNavDisplay',
    'leftNavExpanded',
    'leftNavCollapsed',
    'navLayoutHint',
  ];
  for (const key of tabVisibilityKeys) {
    assert.equal(
      typeof zhLocale.settings.tabVisibility[key],
      'string',
      `zh-CN settings.tabVisibility.${key}`,
    );
    assert.equal(
      typeof enLocale.settings.tabVisibility[key],
      'string',
      `en-US settings.tabVisibility.${key}`,
    );
  }
  for (const key of [
    'ariaLabel',
    'expand',
    'collapse',
    'expandGroup',
    'collapseGroup',
    'statusDisabled',
    'statusConnected',
    'statusIdle',
    'statusError',
  ]) {
    assert.equal(typeof zhLocale.settings.leftNav[key], 'string', `zh-CN settings.leftNav.${key}`);
    assert.equal(typeof enLocale.settings.leftNav[key], 'string', `en-US settings.leftNav.${key}`);
  }
  assert.equal(zhLocale.settings.leftNav.expand, '展开');
  assert.equal(zhLocale.settings.leftNav.collapse, '收起');
  assert.equal(enLocale.settings.leftNav.expand, 'Expand');
  assert.equal(enLocale.settings.leftNav.collapse, 'Collapse');
  assert.equal(zhLocale.settings.leftNav.statusDisabled, '未启用');
  assert.equal(zhLocale.settings.leftNav.statusConnected, '正常');
  assert.equal(zhLocale.settings.leftNav.statusIdle, '待同步');
  assert.equal(zhLocale.settings.leftNav.statusError, '同步失败');
  assert.equal(enLocale.settings.leftNav.statusDisabled, 'Disabled');
  assert.equal(enLocale.settings.leftNav.statusConnected, 'Synced');
  assert.equal(enLocale.settings.leftNav.statusIdle, 'Pending sync');
  assert.equal(enLocale.settings.leftNav.statusError, 'Sync failed');
  assert.equal(zhLocale.settings.leftNav.more, undefined);
  assert.equal(enLocale.settings.leftNav.more, undefined);
  assert.doesNotMatch(zhLocale.settings.tabVisibility.collapsedHintLeft, /更多/);
  assert.match(zhLocale.settings.tabVisibility.collapsedHintLeft, /点击展开图标一键展开/);
  assert.match(enLocale.settings.tabVisibility.collapsedHintLeft, /arrow button/);
  assert.equal(zhLocale.settings.nav.collapse, '收起导航');
  assert.equal(enLocale.settings.nav.expand, 'Expand navigation');
});
