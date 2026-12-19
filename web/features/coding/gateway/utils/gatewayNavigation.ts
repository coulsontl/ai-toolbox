export type GatewayPageTab = 'statistics' | 'requests' | 'settings';

export interface GatewayTabConfig {
  key: GatewayPageTab;
  labelKey: string;
  path: string;
}

export const GATEWAY_TABS: GatewayTabConfig[] = [
  {
    key: 'statistics',
    labelKey: 'gateway.page.tabs.statistics',
    path: '/gateway/statistics',
  },
  {
    key: 'requests',
    labelKey: 'gateway.page.tabs.requests',
    path: '/gateway/requests',
  },
  {
    key: 'settings',
    labelKey: 'gateway.page.tabs.settings',
    path: '/gateway/settings',
  },
];

export const DEFAULT_GATEWAY_PATH = GATEWAY_TABS[0].path;

export const GATEWAY_STATISTICS_TAB_KEY = 'gatewayStatistics';
export const GATEWAY_REQUESTS_TAB_KEY = 'gatewayRequests';

/**
 * Prefix of routes rendered as full standalone top-bar tabs (no gateway
 * header or management controls). The management routes stay under
 * `/gateway/*`.
 */
export const GATEWAY_STANDALONE_TAB_PREFIX = '/gateway/tab';

/** Standalone top-bar route for the usage statistics view. */
export const getGatewayStandaloneStatisticsPath = () =>
  `${GATEWAY_STANDALONE_TAB_PREFIX}/statistics`;

/** Standalone top-bar route for the request logs view. */
export const getGatewayStandaloneRequestsPath = () =>
  `${GATEWAY_STANDALONE_TAB_PREFIX}/requests`;

let lastGatewayPath = DEFAULT_GATEWAY_PATH;

const stripPathQuery = (pathWithSearch: string): string =>
  pathWithSearch.split(/[?#]/, 1)[0] ?? '';

export const isGatewayPath = (pathname: string) =>
  pathname === '/gateway' || pathname.startsWith('/gateway/');

export const isStandaloneGatewayTabPath = (pathname: string): boolean =>
  pathname === GATEWAY_STANDALONE_TAB_PREFIX
  || pathname.startsWith(`${GATEWAY_STANDALONE_TAB_PREFIX}/`);

/** Strip the `/tab` segment so standalone routes reuse the tab parser. */
const normalizeGatewayRoutePathname = (pathname: string): string => {
  const normalizedPathname = stripPathQuery(pathname);
  if (!isStandaloneGatewayTabPath(normalizedPathname)) {
    return normalizedPathname;
  }
  const rest = normalizedPathname.slice(GATEWAY_STANDALONE_TAB_PREFIX.length);
  return rest ? `/gateway${rest}` : '/gateway';
};

/**
 * Remember the last concrete gateway management sub-route visited in this
 * session. Standalone top-bar routes (`/gateway/tab/*`) are ignored so the
 * toolbar Gateway button always returns to the management workspace.
 */
export const rememberLastGatewayPath = (pathWithSearch: string) => {
  const pathname = stripPathQuery(pathWithSearch);
  if (
    pathname === '/gateway'
    || !pathname.startsWith('/gateway/')
    || isStandaloneGatewayTabPath(pathname)
  ) {
    return;
  }
  lastGatewayPath = pathWithSearch;
};

export const getLastGatewayPath = () => lastGatewayPath;

/** Where the toolbar Gateway button navigates: the last gateway sub-route. */
export const getGatewayButtonTargetPath = () => getLastGatewayPath();

export const resetGatewayNavigationHistoryForTest = () => {
  lastGatewayPath = DEFAULT_GATEWAY_PATH;
};

export const resolveGatewayTabFromPath = (pathname: string): GatewayPageTab => {
  const normalizedPathname = normalizeGatewayRoutePathname(pathname);
  const matchedTab = GATEWAY_TABS.find(
    (tab) => normalizedPathname === tab.path || normalizedPathname.startsWith(`${tab.path}/`),
  );
  return matchedTab?.key ?? 'statistics';
};

export const getGatewayPathForTab = (tabKey: GatewayPageTab) =>
  GATEWAY_TABS.find((tab) => tab.key === tabKey)?.path ?? DEFAULT_GATEWAY_PATH;

/**
 * Resolve the top-bar tab key a `/gateway/tab/*` pathname belongs to, or null
 * when the route is not a standalone top-bar candidate. Gateway management
 * paths (`/gateway/statistics`, `/gateway/requests`, `/gateway/settings`) always
 * return null: they are owned by the toolbar Gateway button.
 */
export const resolveGatewayTopTabKeyForPath = (pathname: string): string | null => {
  const normalizedPathname = stripPathQuery(pathname);
  if (!isStandaloneGatewayTabPath(normalizedPathname)) {
    return null;
  }
  const rest = normalizedPathname.slice(GATEWAY_STANDALONE_TAB_PREFIX.length);
  const [segment = ''] = rest.replace(/^\/+/, '').split('/');
  if (segment === 'statistics') {
    return GATEWAY_STATISTICS_TAB_KEY;
  }
  if (segment === 'requests') {
    return GATEWAY_REQUESTS_TAB_KEY;
  }
  return null;
};

export const isGatewayPathPinnedToTopTab = (
  pathname: string,
  visibleTabs: readonly string[],
): boolean => {
  const topTabKey = resolveGatewayTopTabKeyForPath(pathname);
  return topTabKey !== null && visibleTabs.includes(topTabKey);
};
