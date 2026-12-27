import type { RegisteredPluginPage } from '../../../../services/pluginsApi';
import { buildPluginPageTabKey } from '../../../../utils/codingTabOrder.ts';

export const PLUGIN_ACCOUNTS_TAB_KEY = 'pluginAccounts';
export const PLUGIN_ROUTES_TAB_KEY = 'pluginRoutes';
export const PLUGIN_PERSONAS_TAB_KEY = 'pluginPersonas';
export const PLUGIN_TASKS_TAB_KEY = 'pluginTasks';

/**
 * Prefix of routes rendered as full standalone top-bar tabs (no plugin-center
 * sidebar or page top bar). The management routes stay under `/plugins/*`.
 */
export const PLUGINS_STANDALONE_TAB_PREFIX = '/plugins/tab';

export type PluginsPageTab =
  | 'installed'
  | 'accounts'
  | 'routes'
  | 'tools'
  | 'api-keys'
  | 'personas'
  | 'tasks'
  | 'market'
  | 'runtime'
  | 'logs';

/** Sub-tabs inside the unified Tools Center (`/plugins/tools/:toolTab`). */
export type PluginToolTabKey = 'search' | 'mcp';

export const DEFAULT_PLUGIN_TOOL_TAB: PluginToolTabKey = 'search';

const PLUGIN_TOOL_TAB_KEYS: readonly PluginToolTabKey[] = ['search', 'mcp'];

/** The management tab or one plugin page the `/plugins` workspace shows. */
export type PluginsRoute =
  | { kind: 'tab'; tab: PluginsPageTab }
  | { kind: 'page'; pluginId: string; pageId: string | null };

export interface PluginsTabConfig {
  key: PluginsPageTab;
  labelKey: string;
  path: string;
}

export const PLUGIN_TABS: PluginsTabConfig[] = [
  {
    key: 'installed',
    labelKey: 'plugins.page.tabs.installed',
    path: '/plugins/installed',
  },
  {
    key: 'accounts',
    labelKey: 'plugins.page.tabs.accounts',
    path: '/plugins/accounts',
  },
  {
    key: 'routes',
    labelKey: 'plugins.page.tabs.routes',
    path: '/plugins/routes',
  },
  {
    key: 'tools',
    labelKey: 'plugins.page.tabs.tools',
    path: '/plugins/tools',
  },
  {
    key: 'api-keys',
    labelKey: 'plugins.page.tabs.apiKeys',
    path: '/plugins/api-keys',
  },
  {
    key: 'personas',
    labelKey: 'plugins.page.tabs.personas',
    path: '/plugins/personas',
  },
  {
    key: 'tasks',
    labelKey: 'plugins.page.tabs.tasks',
    path: '/plugins/tasks',
  },
  {
    key: 'market',
    labelKey: 'plugins.page.tabs.market',
    path: '/plugins/market',
  },
  {
    key: 'runtime',
    labelKey: 'plugins.page.tabs.runtime',
    path: '/plugins/runtime',
  },
  {
    key: 'logs',
    labelKey: 'plugins.page.tabs.logs',
    path: '/plugins/logs',
  },
];

export const DEFAULT_PLUGINS_PATH = PLUGIN_TABS[0].path;

let lastPluginsPath = DEFAULT_PLUGINS_PATH;

const stripPathQuery = (pathWithSearch: string): string =>
  pathWithSearch.split(/[?#]/, 1)[0] ?? '';

export const isPluginsPath = (pathname: string) =>
  pathname === '/plugins' || pathname.startsWith('/plugins/');

export const isStandalonePluginsTabPath = (pathname: string): boolean =>
  pathname === PLUGINS_STANDALONE_TAB_PREFIX
  || pathname.startsWith(`${PLUGINS_STANDALONE_TAB_PREFIX}/`);

/** Strip the `/tab` segment so standalone routes reuse the workspace parser. */
const normalizePluginsRoutePathname = (pathname: string): string => {
  if (!isStandalonePluginsTabPath(pathname)) {
    return pathname;
  }
  const rest = pathname.slice(PLUGINS_STANDALONE_TAB_PREFIX.length);
  return rest ? `/plugins${rest}` : '/plugins';
};

/**
 * Remember the last concrete plugin-center management sub-route visited in
 * this session. Standalone top-bar routes (`/plugins/tab/*`) are ignored so
 * the toolbar Plugins button always returns to the management workspace.
 */
export const rememberLastPluginsPath = (pathWithSearch: string) => {
  const pathname = stripPathQuery(pathWithSearch);
  if (
    pathname === '/plugins'
    || !pathname.startsWith('/plugins/')
    || isStandalonePluginsTabPath(pathname)
  ) {
    return;
  }
  lastPluginsPath = pathWithSearch;
};

export const getLastPluginsPath = () => lastPluginsPath;

/** Where the toolbar Plugins button navigates: the last plugin-center sub-route. */
export const getPluginsButtonTargetPath = () => getLastPluginsPath();

export const resetPluginsNavigationHistoryForTest = () => {
  lastPluginsPath = DEFAULT_PLUGINS_PATH;
};

export const resolvePluginsTabFromPath = (pathname: string): PluginsPageTab => {
  const normalizedPathname = normalizePluginsRoutePathname(stripPathQuery(pathname));
  const matchedTab = PLUGIN_TABS.find(
    (tab) => normalizedPathname === tab.path || normalizedPathname.startsWith(`${tab.path}/`),
  );
  return matchedTab?.key ?? 'installed';
};

export const getPluginsPathForTab = (tabKey: PluginsPageTab) =>
  PLUGIN_TABS.find((tab) => tab.key === tabKey)?.path ?? DEFAULT_PLUGINS_PATH;

/** Deep-link to the accounts tab with one provider preselected. */
export const getPluginsAccountsPath = (providerId?: string) => {
  const basePath = getPluginsPathForTab('accounts');
  return providerId ? `${basePath}?provider=${encodeURIComponent(providerId)}` : basePath;
};

/** Deep-link to the model routes tab. */
export const getPluginsRoutesPath = () => getPluginsPathForTab('routes');

/** Deep-link to the unified Tools Center (`/plugins/tools`). */
export const getPluginsToolsPath = () => getPluginsPathForTab('tools');

/** Deep-link to one Tools Center tab (`/plugins/tools/search` or `/mcp`). */
export const getPluginsToolTabPath = (toolTab: PluginToolTabKey) =>
  `${getPluginsPathForTab('tools')}/${toolTab}`;

/**
 * Resolve the Tools Center sub-tab from a pathname. `/plugins/tools` and
 * unknown sub-segments fall back to the default `search` tab; standalone
 * `/plugins/tab/tools/...` paths normalize the same way.
 */
export const resolvePluginToolTabFromPath = (pathname: string): PluginToolTabKey => {
  const normalizedPathname = normalizePluginsRoutePathname(stripPathQuery(pathname));
  const toolsPath = getPluginsPathForTab('tools');
  if (normalizedPathname !== toolsPath && !normalizedPathname.startsWith(`${toolsPath}/`)) {
    return DEFAULT_PLUGIN_TOOL_TAB;
  }
  const remainder = normalizedPathname.slice(toolsPath.length).replace(/^\/+/, '');
  const [rawToolTab = ''] = remainder.split('/');
  return PLUGIN_TOOL_TAB_KEYS.includes(rawToolTab as PluginToolTabKey)
    ? (rawToolTab as PluginToolTabKey)
    : DEFAULT_PLUGIN_TOOL_TAB;
};

/** Deep-link to the plugin gateway API keys tab. */
export const getPluginsApiKeysPath = () => getPluginsPathForTab('api-keys');

/** Deep-link to the prompt personas tab. */
export const getPluginsPersonasPath = () => getPluginsPathForTab('personas');

/** Deep-link to the scheduled tasks tab. */
export const getPluginsTasksPath = () => getPluginsPathForTab('tasks');

const PLUGINS_PAGE_PREFIX = '/plugins/page/';

/** Deep-link to a plugin page; the page id is optional for a plugin's first page. */
export const getPluginsCustomPagePath = (pluginId: string, pageId?: string | null) => {
  const basePath = `${PLUGINS_PAGE_PREFIX}${encodeURIComponent(pluginId)}`;
  return pageId ? `${basePath}/${encodeURIComponent(pageId)}` : basePath;
};

const PLUGINS_STANDALONE_PAGE_PREFIX = `${PLUGINS_STANDALONE_TAB_PREFIX}/page/`;

/** Standalone top-bar route for the accounts management view. */
export const getPluginsStandaloneAccountsPath = () =>
  `${PLUGINS_STANDALONE_TAB_PREFIX}/accounts`;

/** Standalone top-bar route for the model routes management view. */
export const getPluginsStandaloneRoutesPath = () =>
  `${PLUGINS_STANDALONE_TAB_PREFIX}/routes`;

/** Standalone top-bar route for the persona management view. */
export const getPluginsStandalonePersonasPath = () =>
  `${PLUGINS_STANDALONE_TAB_PREFIX}/personas`;

/** Standalone top-bar route for the scheduled tasks management view. */
export const getPluginsStandaloneTasksPath = () =>
  `${PLUGINS_STANDALONE_TAB_PREFIX}/tasks`;

/** Standalone top-bar route for one plugin page, optionally its first page. */
export const getPluginsStandalonePagePath = (pluginId: string, pageId?: string | null) => {
  const basePath = `${PLUGINS_STANDALONE_PAGE_PREFIX}${encodeURIComponent(pluginId)}`;
  return pageId ? `${basePath}/${encodeURIComponent(pageId)}` : basePath;
};

const WORKBENCH_PREFIX = '/workbench/';

/** Deep-link to one plugin tab in the full-window workbench. */
export const getPluginsWorkbenchPath = (pluginId: string, tabId: string) =>
  `${WORKBENCH_PREFIX}${encodeURIComponent(pluginId)}/${encodeURIComponent(tabId)}`;

export interface WorkbenchRoute {
  pluginId: string;
  tabId: string;
}

/** Resolve `/workbench/:pluginId/:tabId`, or null for any other path. */
export const resolveWorkbenchRoute = (pathname: string): WorkbenchRoute | null => {
  if (!pathname.startsWith(WORKBENCH_PREFIX)) {
    return null;
  }
  const rest = pathname.slice(WORKBENCH_PREFIX.length).replace(/\/+$/, '');
  const [rawPluginId = '', rawTabId = ''] = rest.split('/');
  if (!rawPluginId || !rawTabId) {
    return null;
  }
  return {
    pluginId: decodePathPart(rawPluginId),
    tabId: decodePathPart(rawTabId),
  };
};

const decodePathPart = (value: string): string => {
  try {
    return decodeURIComponent(value);
  } catch {
    return value;
  }
};

/** Resolve any `/plugins/**` pathname to a management tab or a plugin page. */
export const resolvePluginsRoute = (pathname: string): PluginsRoute => {
  const normalizedPathname = normalizePluginsRoutePathname(pathname);
  if (normalizedPathname.startsWith(PLUGINS_PAGE_PREFIX)) {
    const rest = normalizedPathname.slice(PLUGINS_PAGE_PREFIX.length);
    const [rawPluginId = '', rawPageId = ''] = rest.split('/');
    if (rawPluginId) {
      return {
        kind: 'page',
        pluginId: decodePathPart(rawPluginId),
        pageId: rawPageId ? decodePathPart(rawPageId) : null,
      };
    }
  }
  return { kind: 'tab', tab: resolvePluginsTabFromPath(normalizedPathname) };
};

/**
 * Resolve the registered plugin page a `/plugins/page/...` pathname points at.
 * An omitted page id resolves to the plugin's first registered page.
 */
export const resolveMatchedPluginPage = (
  pathname: string,
  pages: readonly RegisteredPluginPage[],
): RegisteredPluginPage | null => {
  const route = resolvePluginsRoute(stripPathQuery(pathname));
  if (route.kind !== 'page') {
    return null;
  }
  const candidates = pages.filter((page) => page.pluginId === route.pluginId);
  if (route.pageId) {
    return candidates.find((page) => page.pageId === route.pageId) ?? null;
  }
  return candidates[0] ?? null;
};

/**
 * Resolve the top-bar tab key a `/plugins/tab/*` pathname belongs to, or null
 * when the route is not a standalone top-bar candidate. Plugin-center
 * management paths (`/plugins/accounts`, `/plugins/page/...`) always return
 * null: they are owned by the toolbar Plugins button.
 */
export const resolvePluginTopTabKeyForPath = (
  pathname: string,
  pages?: readonly RegisteredPluginPage[],
): string | null => {
  const normalizedPathname = stripPathQuery(pathname);
  if (!isStandalonePluginsTabPath(normalizedPathname)) {
    return null;
  }
  const route = resolvePluginsRoute(normalizedPathname);
  if (route.kind === 'tab') {
    if (route.tab === 'accounts') {
      return PLUGIN_ACCOUNTS_TAB_KEY;
    }
    if (route.tab === 'routes') {
      return PLUGIN_ROUTES_TAB_KEY;
    }
    if (route.tab === 'personas') {
      return PLUGIN_PERSONAS_TAB_KEY;
    }
    if (route.tab === 'tasks') {
      return PLUGIN_TASKS_TAB_KEY;
    }
    return null;
  }
  if (pages) {
    const matchedPage = resolveMatchedPluginPage(normalizedPathname, pages);
    return matchedPage
      ? buildPluginPageTabKey(matchedPage.pluginId, matchedPage.pageId)
      : null;
  }
  if (route.pageId) {
    return buildPluginPageTabKey(route.pluginId, route.pageId);
  }
  return null;
};

export const isPluginsPathPinnedToTopTab = (
  pathname: string,
  visibleTabs: readonly string[],
  pages?: readonly RegisteredPluginPage[],
): boolean => {
  const topTabKey = resolvePluginTopTabKeyForPath(pathname, pages);
  return topTabKey !== null && visibleTabs.includes(topTabKey);
};

/** Management pages that can open a plugin page with a contextual back button. */
export type PluginPageReturnSource = 'tools-search' | 'installed' | 'accounts';

export interface PluginPageReturnState {
  returnTo: string;
  returnSource: PluginPageReturnSource;
}

const PLUGIN_PAGE_RETURN_SOURCES: readonly PluginPageReturnSource[] = [
  'tools-search',
  'installed',
  'accounts',
];

const UNSAFE_RETURN_TARGET_PATTERN = /[\s\u0000-\u001f\u007f\\]/;
const ENCODED_RETURN_TARGET_SEGMENT_PATTERN = /(?:%2f|%5c|%2e)/i;

/** Build the router state a management page hands to a plugin page. */
export const buildPluginPageReturnState = (
  returnTo: string,
  returnSource: PluginPageReturnSource,
): PluginPageReturnState => ({ returnTo, returnSource });

/**
 * Accept only safe internal plugin-center return targets that resolve to a
 * known management tab. Whitespace/control characters, backslashes,
 * protocol-relative or encoded traversal segments, dot segments, plugin-page
 * self-loops and unknown routes all resolve to `null` so no contextual back
 * button is rendered.
 */
export const resolvePluginPageReturnTarget = (
  state: unknown,
): PluginPageReturnState | null => {
  if (!state || typeof state !== 'object' || Array.isArray(state)) {
    return null;
  }
  const { returnTo, returnSource } = state as Record<string, unknown>;
  if (typeof returnTo !== 'string' || typeof returnSource !== 'string') {
    return null;
  }
  if (!PLUGIN_PAGE_RETURN_SOURCES.includes(returnSource as PluginPageReturnSource)) {
    return null;
  }
  if (UNSAFE_RETURN_TARGET_PATTERN.test(returnTo)) {
    return null;
  }
  const pathname = stripPathQuery(returnTo);
  if (
    !returnTo.startsWith('/plugins/')
    || pathname.includes('//')
    || ENCODED_RETURN_TARGET_SEGMENT_PATTERN.test(pathname)
    || pathname.split('/').some((segment) => segment === '.' || segment === '..')
  ) {
    return null;
  }
  const normalizedPathname = normalizePluginsRoutePathname(pathname);
  const matchesKnownTab = PLUGIN_TABS.some(
    (tab) => normalizedPathname === tab.path || normalizedPathname.startsWith(`${tab.path}/`),
  );
  if (!matchesKnownTab) {
    return null;
  }
  return { returnTo, returnSource: returnSource as PluginPageReturnSource };
};
