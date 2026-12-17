import type { RegisteredPluginPage } from '../../../../services/pluginsApi';
import { buildPluginPageTabKey } from '../../../../utils/codingTabOrder.ts';

export const PLUGIN_ACCOUNTS_TAB_KEY = 'pluginAccounts';
export const PLUGIN_ROUTES_TAB_KEY = 'pluginRoutes';

export type PluginsPageTab =
  | 'installed'
  | 'accounts'
  | 'routes'
  | 'api-keys'
  | 'personas'
  | 'tasks'
  | 'market'
  | 'runtime'
  | 'logs';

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
let lastUnpinnedPluginsPath = DEFAULT_PLUGINS_PATH;

const stripPathQuery = (pathWithSearch: string): string =>
  pathWithSearch.split(/[?#]/, 1)[0] ?? '';

export const isPluginsPath = (pathname: string) =>
  pathname === '/plugins' || pathname.startsWith('/plugins/');

/**
 * Remember the last concrete `/plugins/...` sub-route visited in this session.
 *
 * `isPinnedToTopTab` lets the caller say whether a route is currently pinned
 * to the top tab bar. Routes that are not accounts/routes/plugin-page
 * candidates are always remembered as unpinned; candidates are remembered as
 * unpinned when the predicate says they are not pinned, so the top-bar Plugins
 * button can still return to them after they become a pinned top tab.
 */
export const rememberLastPluginsPath = (
  pathWithSearch: string,
  isPinnedToTopTab?: (pathname: string) => boolean,
) => {
  const pathname = stripPathQuery(pathWithSearch);
  if (pathname === '/plugins' || !pathname.startsWith('/plugins/')) {
    return;
  }
  lastPluginsPath = pathWithSearch;
  const isPinned = isPinnedToTopTab
    ? isPinnedToTopTab(pathname)
    : resolvePluginTopTabKeyForPath(pathname) !== null;
  if (!isPinned) {
    lastUnpinnedPluginsPath = pathWithSearch;
  }
};

export const getLastPluginsPath = () => lastPluginsPath;

/**
 * Where the toolbar Plugins button should navigate. A route currently pinned
 * to the top tab bar owns the Plugins highlight, so the button falls back to
 * the last unpinned plugin route, then to the default installed tab.
 */
export const getPluginsButtonTargetPath = (
  visibleTabs: readonly string[],
  pages?: readonly RegisteredPluginPage[],
): string => {
  if (!isStoredPluginsPathPinned(lastPluginsPath, visibleTabs, pages)) {
    return lastPluginsPath;
  }
  if (!isStoredPluginsPathPinned(lastUnpinnedPluginsPath, visibleTabs, pages)) {
    return lastUnpinnedPluginsPath;
  }
  return DEFAULT_PLUGINS_PATH;
};

const isStoredPluginsPathPinned = (
  pathWithSearch: string,
  visibleTabs: readonly string[],
  pages?: readonly RegisteredPluginPage[],
): boolean => isPluginsPathPinnedToTopTab(stripPathQuery(pathWithSearch), visibleTabs, pages);

export const resetPluginsNavigationHistoryForTest = () => {
  lastPluginsPath = DEFAULT_PLUGINS_PATH;
  lastUnpinnedPluginsPath = DEFAULT_PLUGINS_PATH;
};

export const resolvePluginsTabFromPath = (pathname: string): PluginsPageTab => {
  const matchedTab = PLUGIN_TABS.find(
    (tab) => pathname === tab.path || pathname.startsWith(`${tab.path}/`),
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
  if (pathname.startsWith(PLUGINS_PAGE_PREFIX)) {
    const rest = pathname.slice(PLUGINS_PAGE_PREFIX.length);
    const [rawPluginId = '', rawPageId = ''] = rest.split('/');
    if (rawPluginId) {
      return {
        kind: 'page',
        pluginId: decodePathPart(rawPluginId),
        pageId: rawPageId ? decodePathPart(rawPageId) : null,
      };
    }
  }
  return { kind: 'tab', tab: resolvePluginsTabFromPath(pathname) };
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
 * Resolve the top-bar tab key a `/plugins/*` pathname belongs to, or null when
 * the route is not one of the opt-in top-bar candidates.
 */
export const resolvePluginTopTabKeyForPath = (
  pathname: string,
  pages?: readonly RegisteredPluginPage[],
): string | null => {
  const normalizedPathname = stripPathQuery(pathname);
  const route = resolvePluginsRoute(normalizedPathname);
  if (route.kind === 'tab') {
    if (route.tab === 'accounts') {
      return PLUGIN_ACCOUNTS_TAB_KEY;
    }
    if (route.tab === 'routes') {
      return PLUGIN_ROUTES_TAB_KEY;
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
