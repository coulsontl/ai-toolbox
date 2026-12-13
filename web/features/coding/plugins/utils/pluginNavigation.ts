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

export const isPluginsPath = (pathname: string) =>
  pathname === '/plugins' || pathname.startsWith('/plugins/');

/** Remember the last concrete `/plugins/...` sub-route visited in this session. */
export const rememberLastPluginsPath = (pathWithSearch: string) => {
  const pathname = pathWithSearch.split(/[?#]/, 1)[0] ?? '';
  if (pathname !== '/plugins' && pathname.startsWith('/plugins/')) {
    lastPluginsPath = pathWithSearch;
  }
};

export const getLastPluginsPath = () => lastPluginsPath;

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
