import React from 'react';
import { App, Spin } from '@/ui';
import { listen } from '@tauri-apps/api/event';
import { useTranslation } from 'react-i18next';
import { useLocation, useNavigate } from 'react-router-dom';
import { KeepAliveScope, useKeepAlive } from '@/components/layout/KeepAliveOutlet';
import { useSettingsStore } from '@/stores';
import { buildPluginPageTabKey } from '@/utils/codingTabOrder';
import {
  checkPluginUpdates,
  closePluginPage,
  ensurePluginBun,
  getPluginBunStatus,
  getPluginMiddlewareStates,
  getPluginSettings,
  listCustomChannels,
  listInstalledPlugins,
  listPluginAccounts,
  listPluginActions,
  listPluginApiKeys,
  listPluginModelRoutes,
  listPluginSearches,
  listPluginTasks,
  listPluginTools,
  listPersonas,
  listPluginPages,
  listPluginPanels,
  openPluginPage,
  savePluginSettings,
  setPluginPageSort,
  type BunRuntimeStatus,
  type InstalledPluginRecord,
  type MiddlewareStateView,
  type PluginAccountSummary,
  type PluginListSortMode,
  type PluginListSortState,
  type PluginPageSession,
  type PluginSettings,
  type PluginUpdateItem,
  type PluginUpdateSummary,
  type RegisteredPluginAction,
  type RegisteredPluginPage,
  type RegisteredPluginPanel,
} from '@/services';
import InstalledPluginsView from '../components/InstalledPluginsView';
import PluginAccountsView from '../components/PluginAccountsView';
import PluginApiKeysView from '../components/PluginApiKeysView';
import PluginInstallModal from '../components/PluginInstallModal';
import PluginLogsView from '../components/PluginLogsView';
import PluginMarketView from '../components/PluginMarketView';
import PluginModelRoutesView from '../components/PluginModelRoutesView';
import PluginOptionsModal from '../components/PluginOptionsModal';
import PluginPersonasView from '../components/PluginPersonasView';
import PluginPageFrame, {
  type PluginPagePendingAction,
} from '../components/PluginPageFrame';
import PluginRuntimeView from '../components/PluginRuntimeView';
import PluginSidebar from '../components/PluginSidebar';
import PluginTasksView from '../components/PluginTasksView';
import PluginToolsCenterView from '../components/PluginToolsCenterView';
import {
  formatPluginError,
  NPM_REGISTRY_CHINA,
  NPM_REGISTRY_OFFICIAL,
} from '../utils/pluginFormatters';
import { invalidatePluginProvidersCache, loadPluginProvidersShared } from '../utils/providerCache';
import { invalidatePluginMarketListingsCache } from '../utils/marketCache';
import {
  countFallbackPluginAccountsFromInstalled,
  createCoalescedAsyncRunner,
} from '../utils/pluginProviderSync';
import {
  normalizePluginListSortMode,
  normalizePluginOrderIds,
} from '../utils/listSortHelpers';
import type { PendingNewPluginTask } from '../utils/taskHelpers';
import { usePluginBridgeTheme } from '../utils/pluginPageTheme';
import {
  buildPluginPageReturnState,
  DEFAULT_PLUGINS_PATH,
  getPluginsAccountsPath,
  getPluginsCustomPagePath,
  getPluginsPathForTab,
  getPluginsWorkbenchPath,
  isPluginsPath,
  isStandalonePluginsTabPath,
  rememberLastPluginsPath,
  resolvePluginPageReturnTarget,
  resolvePluginsRoute,
  resolvePluginToolTabFromPath,
  type PluginsPageTab,
} from '../utils/pluginNavigation';
import styles from './PluginsPage.module.less';

const SIDEBAR_COLLAPSED_KEY = 'ai-toolbox:plugins-sidebar-collapsed';
const NARROW_BREAKPOINT = 860;
const PAGE_RECYCLE_MS = 10 * 60 * 1000;
// Let the plugin mutation settle before warming the provider listing cache for
// keep-alive tabs the reader has already visited.
const PROVIDER_PREFETCH_DEBOUNCE_MS = 250;

interface SharedRefreshOptions {
  silent: boolean;
  bumpRefreshKey: boolean;
  prefetchProviders: boolean;
  invalidateProviders: boolean;
}

function mergeSharedRefreshOptions(
  pending: SharedRefreshOptions,
  incoming: SharedRefreshOptions,
): SharedRefreshOptions {
  return {
    silent: pending.silent && incoming.silent,
    bumpRefreshKey: pending.bumpRefreshKey || incoming.bumpRefreshKey,
    prefetchProviders: pending.prefetchProviders || incoming.prefetchProviders,
    invalidateProviders: pending.invalidateProviders || incoming.invalidateProviders,
  };
}

interface MountedPageEntry {
  key: string;
  page: RegisteredPluginPage;
  session: PluginPageSession | null;
  loading: boolean;
  error: string | null;
}

const getPageKey = (page: Pick<RegisteredPluginPage, 'pluginId' | 'pageId'>) =>
  `${page.pluginId}:${page.pageId}`;

const isRecord = (value: unknown): value is Record<string, unknown> =>
  Boolean(value) && typeof value === 'object' && !Array.isArray(value);

const PluginsPage: React.FC = () => {
  const { t } = useTranslation();
  const { message } = App.useApp();
  const navigate = useNavigate();
  const location = useLocation();
  const { isActive: keepAliveActive } = useKeepAlive();
  const { visibleTabs, setVisibleTabs } = useSettingsStore();
  const route = resolvePluginsRoute(location.pathname);
  const activeTab = route.kind === 'tab' ? route.tab : null;
  const routeKind = route.kind;
  const routePluginId = route.kind === 'page' ? route.pluginId : null;
  const routePageId = route.kind === 'page' ? route.pageId : null;
  const isPageRoute = route.kind === 'page';
  // `/plugins/tab/*` routes render as full standalone top-bar tabs: no plugin
  // center sidebar, and plugin pages also hide the page top bar.
  const isStandaloneTab = isStandalonePluginsTabPath(location.pathname);
  const bridgeTheme = usePluginBridgeTheme();

  const [installedPlugins, setInstalledPlugins] = React.useState<InstalledPluginRecord[]>([]);
  const [accounts, setAccounts] = React.useState<PluginAccountSummary[]>([]);
  const [enabledCustomChannelCount, setEnabledCustomChannelCount] = React.useState(0);
  const [modelRoutesCount, setModelRoutesCount] = React.useState(0);
  const [apiKeysCount, setApiKeysCount] = React.useState(0);
  const [personasCount, setPersonasCount] = React.useState(0);
  const [tasksCount, setTasksCount] = React.useState(0);
  const [tasksRefreshKey, setTasksRefreshKey] = React.useState(0);
  const [searchSourceCount, setSearchSourceCount] = React.useState(0);
  const [mcpToolCount, setMcpToolCount] = React.useState(0);
  const [middlewareStates, setMiddlewareStates] = React.useState<MiddlewareStateView[]>([]);
  const [bunStatus, setBunStatus] = React.useState<BunRuntimeStatus | null>(null);
  const [pluginSettings, setPluginSettings] = React.useState<PluginSettings | null>(null);
  const [chinaMirrorBusy, setChinaMirrorBusy] = React.useState(false);
  const [marketCount, setMarketCount] = React.useState<number | null>(null);
  const [registeredPages, setRegisteredPages] = React.useState<RegisteredPluginPage[]>([]);
  const [pluginActions, setPluginActions] = React.useState<RegisteredPluginAction[]>([]);
  const [pluginPanels, setPluginPanels] = React.useState<RegisteredPluginPanel[]>([]);
  const [pendingActions, setPendingActions] = React.useState<
    Record<string, PluginPagePendingAction>
  >({});
  const [pendingNewTask, setPendingNewTask] = React.useState<PendingNewPluginTask | null>(null);
  const [pagesLoaded, setPagesLoaded] = React.useState(false);
  const [pagesError, setPagesError] = React.useState<string | null>(null);
  const [mountedPages, setMountedPages] = React.useState<MountedPageEntry[]>([]);
  const [busyPageKeys, setBusyPageKeys] = React.useState<Set<string>>(() => new Set());
  const [loading, setLoading] = React.useState(true);
  const [refreshing, setRefreshing] = React.useState(false);
  const [installedRefreshing, setInstalledRefreshing] = React.useState(false);
  // Shared by the runtime and installed views so both show the same versions.
  const [updateItems, setUpdateItems] = React.useState<Record<string, PluginUpdateItem>>({});
  const [checkingUpdates, setCheckingUpdates] = React.useState(false);
  const [bunBusy, setBunBusy] = React.useState(false);
  const [loadError, setLoadError] = React.useState<string | null>(null);
  const [refreshKey, setRefreshKey] = React.useState(0);
  // Installed view re-reads the market index when a manual market refresh
  // completes or the backend reports a background market refresh.
  const [marketRefreshKey, setMarketRefreshKey] = React.useState(0);
  // Market view only reloads on backend events; its own manual refresh already
  // reloads markets and listings, so feeding its callback back here would
  // double-fetch.
  const [marketEventRefreshKey, setMarketEventRefreshKey] = React.useState(0);
  const [installedPluginsLoaded, setInstalledPluginsLoaded] = React.useState(false);
  const [activePluginAccountCount, setActivePluginAccountCount] = React.useState<number | null>(
    null,
  );
  const [providersPrefetchedSeq, setProvidersPrefetchedSeq] = React.useState(0);
  const [installOpen, setInstallOpen] = React.useState(false);
  const [installPrefill, setInstallPrefill] = React.useState('');
  const [optionsTarget, setOptionsTarget] = React.useState<InstalledPluginRecord | null>(null);
  const [visitedTabs, setVisitedTabs] = React.useState<Set<PluginsPageTab>>(
    () => new Set(activeTab ? [activeTab] : []),
  );

  const [sidebarCollapsed, setSidebarCollapsed] = React.useState(
    () => window.localStorage.getItem(SIDEBAR_COLLAPSED_KEY) === '1',
  );
  const [narrow, setNarrow] = React.useState(
    () => window.matchMedia(`(max-width: ${NARROW_BREAKPOINT}px)`).matches,
  );
  const [narrowOpen, setNarrowOpen] = React.useState(false);
  const effectiveCollapsed = narrow ? !narrowOpen : sidebarCollapsed;
  const sidebarOverlay = narrow && narrowOpen;

  const mountedKeysRef = React.useRef(new Set<string>());
  const recycleTimersRef = React.useRef(new Map<string, number>());
  const actionSeqRef = React.useRef(0);
  const pendingNewTaskSeqRef = React.useRef(0);
  const pageSortRequestSeqRef = React.useRef(0);
  const toolBadgeSeqRef = React.useRef(0);
  const slotRefreshSeqRef = React.useRef(0);
  const prefetchTimerRef = React.useRef<number | null>(null);
  const providerMutationGenRef = React.useRef(0);
  const visitedTabsRef = React.useRef<Set<PluginsPageTab>>(visitedTabs);
  // Event listeners outlive a render; they read mounted pages through this ref
  // so a `plugins-changed` callback never sees a stale list.
  const mountedPagesRef = React.useRef<MountedPageEntry[]>(mountedPages);
  React.useLayoutEffect(() => {
    mountedPagesRef.current = mountedPages;
  }, [mountedPages]);
  React.useLayoutEffect(() => {
    visitedTabsRef.current = visitedTabs;
  }, [visitedTabs]);

  React.useEffect(() => {
    window.localStorage.setItem(SIDEBAR_COLLAPSED_KEY, sidebarCollapsed ? '1' : '0');
  }, [sidebarCollapsed]);

  React.useEffect(() => {
    const media = window.matchMedia(`(max-width: ${NARROW_BREAKPOINT}px)`);
    const syncNarrow = () => {
      setNarrow(media.matches);
      if (!media.matches) {
        setNarrowOpen(false);
      }
    };
    syncNarrow();
    media.addEventListener('change', syncNarrow);
    return () => media.removeEventListener('change', syncNarrow);
  }, []);

  const clearProviderPrefetchTimer = React.useCallback(() => {
    if (prefetchTimerRef.current !== null) {
      window.clearTimeout(prefetchTimerRef.current);
      prefetchTimerRef.current = null;
    }
  }, []);

  // Tool Center counts live behind `listPluginSearches` / `listPluginTools`,
  // which may start the Bun host. They are deliberately detached from the main
  // shared refresh so a slow host never blocks the installed list, provider
  // cache invalidation or `refreshKey`.
  const refreshToolBadgeCounts = React.useCallback(async (
    pluginsSnapshot: InstalledPluginRecord[],
  ): Promise<void> => {
    const seq = toolBadgeSeqRef.current + 1;
    toolBadgeSeqRef.current = seq;
    const hasEnabledHostPlugin = pluginsSnapshot.some((plugin) => (
      plugin.enabled
      && (
        plugin.hasProviderEntry
        || Boolean(plugin.contributions?.hasHooks)
        || (plugin.tasks ?? []).some((task) => task.runner === 'host')
      )
    ));
    if (!hasEnabledHostPlugin) {
      setSearchSourceCount(0);
      setMcpToolCount(0);
      return;
    }
    const [searchesResult, toolsResult] = await Promise.allSettled([
      listPluginSearches(),
      listPluginTools(),
    ]);
    if (seq !== toolBadgeSeqRef.current) {
      return;
    }
    setSearchSourceCount(
      searchesResult.status === 'fulfilled' ? searchesResult.value.sources.length : 0,
    );
    setMcpToolCount(
      toolsResult.status === 'fulfilled' ? toolsResult.value.tools.length : 0,
    );
  }, []);

  // Actions, panels and the sidebar counts are a separate, silent group: a
  // backend that does not answer those commands yet must not raise the
  // page-level load error. They run in the background so the core installed
  // list never waits on slower slot commands (for example `listPluginApiKeys`).
  const refreshSidebarSlots = React.useCallback(async (
    options: Pick<SharedRefreshOptions, 'silent'>,
  ): Promise<void> => {
    const seq = slotRefreshSeqRef.current + 1;
    slotRefreshSeqRef.current = seq;
    const slotResults = await Promise.allSettled([
      listPluginActions(),
      listPluginPanels(),
      listPluginModelRoutes(),
      listCustomChannels(),
      listPersonas(),
      listPluginTasks(),
      listPluginApiKeys(),
    ]);
    if (seq !== slotRefreshSeqRef.current) {
      return;
    }
    if (slotResults[0].status === 'fulfilled') {
      setPluginActions(slotResults[0].value);
    }
    if (slotResults[1].status === 'fulfilled') {
      setPluginPanels(slotResults[1].value);
    }
    // The routes and custom-channel commands may not exist on an older
    // backend; a failure only clears the sidebar badge instead of raising the
    // page-level error. Silent refreshes keep the last known count on failure.
    if (slotResults[2].status === 'fulfilled') {
      setModelRoutesCount(slotResults[2].value.length);
    } else if (!options.silent) {
      setModelRoutesCount(0);
    }
    if (slotResults[3].status === 'fulfilled') {
      setEnabledCustomChannelCount(
        slotResults[3].value.filter((channel) => channel.enabled).length,
      );
    } else if (!options.silent) {
      setEnabledCustomChannelCount(0);
    }
    // Personas also live behind a newer command; a missing backend only
    // clears the sidebar badge.
    if (slotResults[4].status === 'fulfilled') {
      setPersonasCount(slotResults[4].value.length);
    } else if (!options.silent) {
      setPersonasCount(0);
    }
    // Scheduled tasks live behind a newer command group too; the sidebar badge
    // shows the total task instance count, matching the in-page "instances" total.
    if (slotResults[5].status === 'fulfilled') {
      setTasksCount(slotResults[5].value.length);
    } else if (!options.silent) {
      setTasksCount(0);
    }
    // API keys live behind a newer command group too; the sidebar badge shows
    // the total key count and a missing backend only clears it.
    if (slotResults[6].status === 'fulfilled') {
      setApiKeysCount(slotResults[6].value.items.length);
    } else if (!options.silent) {
      setApiKeysCount(0);
    }
  }, []);

  const scheduleProviderPrefetch = React.useCallback((pluginsSnapshot: InstalledPluginRecord[]) => {
    clearProviderPrefetchTimer();
    const hasProviderPlugins = pluginsSnapshot.some(
      (plugin) => plugin.enabled && plugin.hasProviderEntry,
    );
    if (!hasProviderPlugins) {
      return;
    }
    const visited = visitedTabsRef.current;
    if (!visited.has('accounts') && !visited.has('routes') && !visited.has('api-keys')) {
      return;
    }
    const mutationGeneration = providerMutationGenRef.current;
    const timer = window.setTimeout(() => {
      prefetchTimerRef.current = null;
      // Reuse an in-flight probe when an active tab already started one, or
      // prime the 30s cache for keep-alive tabs so the next activation is
      // instant. Never bump `refreshKey` here: that would re-trigger active
      // consumer loads and could oscillate with this timer.
      void loadPluginProvidersShared(false)
        .then(() => {
          if (providerMutationGenRef.current !== mutationGeneration) {
            return;
          }
          setProvidersPrefetchedSeq((current) => current + 1);
        })
        .catch(() => undefined);
    }, PROVIDER_PREFETCH_DEBOUNCE_MS);
    prefetchTimerRef.current = timer;
  }, [clearProviderPrefetchTimer]);

  const executeSharedRefresh = React.useCallback(async (options: SharedRefreshOptions): Promise<boolean> => {
    // Cache invalidation happens synchronously at `refreshSharedData` entry so
    // queued trailing runs never clear a fresh provider cache written by a
    // caller such as `refreshAfterSignIn()` in the meantime.
    // Actions, panels and the sidebar counts are a separate, silent group: a
    // backend that does not answer those commands yet must not raise the
    // page-level load error. Provider rows stay lazy inside the accounts and
    // model-routes views so opening the installed tab never starts Bun.
    const results = await Promise.allSettled([
      listInstalledPlugins(),
      listPluginAccounts(),
      getPluginMiddlewareStates(),
      getPluginBunStatus(),
      getPluginSettings(),
      listPluginPages(),
    ]);
    const [
      installedResult,
      accountsResult,
      middlewareResult,
      bunResult,
      settingsResult,
      pagesResult,
    ] = results;

    let nextInstalledPlugins: InstalledPluginRecord[] | null = null;
    if (installedResult.status === 'fulfilled') {
      nextInstalledPlugins = installedResult.value;
      setInstalledPlugins(nextInstalledPlugins);
      setInstalledPluginsLoaded(true);
    }
    if (accountsResult.status === 'fulfilled') {
      setAccounts(accountsResult.value);
    }
    if (middlewareResult.status === 'fulfilled') {
      setMiddlewareStates(middlewareResult.value);
    }
    if (bunResult.status === 'fulfilled') {
      setBunStatus(bunResult.value);
    }
    if (settingsResult.status === 'fulfilled') {
      setPluginSettings(settingsResult.value);
    }
    if (pagesResult.status === 'fulfilled') {
      setRegisteredPages(pagesResult.value);
      setPagesError(null);
    } else if (!options.silent) {
      // Keep the last known pages so a transient failure doesn't tear down
      // frames the reader still has open.
      setPagesError(formatPluginError(pagesResult.reason));
    }
    if (!options.silent) {
      const firstFailure = results.find(
        (result): result is PromiseRejectedResult => result.status === 'rejected',
      );
      setLoadError(firstFailure ? formatPluginError(firstFailure.reason) : null);
    }
    setPagesLoaded(true);
    if (nextInstalledPlugins) {
      void refreshToolBadgeCounts(nextInstalledPlugins);
    }
    // Fire the slower slot group only after the six core commands settle, so
    // it never takes the first wave of browser connections or SQLite locks
    // away from `listInstalledPlugins()` and friends.
    void refreshSidebarSlots(options);
    if (options.bumpRefreshKey) {
      // Keep-alive views reload from this counter when they become visible.
      // Without it a provider installed or enabled elsewhere stays missing
      // from the channel and model-route tabs until a manual refresh.
      // Plugin/settings changes also stale the shared market listing cache;
      // refreshKey consumers refetch the full listing once and share it.
      invalidatePluginMarketListingsCache();
      setRefreshKey((current) => current + 1);
    }
    if (options.prefetchProviders && nextInstalledPlugins) {
      scheduleProviderPrefetch(nextInstalledPlugins);
    }
    return !results.some((result) => result.status === 'rejected');
  }, [refreshSidebarSlots, refreshToolBadgeCounts, scheduleProviderPrefetch]);

  const runSharedRefresh = React.useMemo(
    () => createCoalescedAsyncRunner<SharedRefreshOptions, boolean>(
      executeSharedRefresh,
      mergeSharedRefreshOptions,
    ),
    [executeSharedRefresh],
  );

  const refreshSharedData = React.useCallback((
    options?: Partial<SharedRefreshOptions>,
  ): Promise<boolean> => {
    const resolved: SharedRefreshOptions = {
      silent: options?.silent ?? false,
      bumpRefreshKey: options?.bumpRefreshKey ?? true,
      prefetchProviders: options?.prefetchProviders ?? false,
      invalidateProviders: options?.invalidateProviders ?? false,
    };
    // Invalidate synchronously before entering the serialized runner so a
    // caller such as `refreshAfterSignIn()` can immediately start its own
    // forced provider probe without hitting a stale cache entry.
    if (resolved.invalidateProviders) {
      providerMutationGenRef.current += 1;
      invalidatePluginProvidersCache();
    }
    return runSharedRefresh(resolved);
  }, [runSharedRefresh]);

  // Child views only need completion semantics when they reload shared data
  // after their own mutations, so hide the success flag they would ignore.
  // Their local reload already updated their own state; bumping refreshKey here
  // would immediately re-trigger a full loadAll and cancel in-flight reloads.
  const reloadSharedData = React.useCallback(async (): Promise<void> => {
    await refreshSharedData({
      silent: false,
      bumpRefreshKey: false,
      prefetchProviders: false,
      invalidateProviders: true,
    });
  }, [refreshSharedData]);

  // Installed-list and market mutations change the plugin set itself, so they
  // also warm the provider cache for the keep-alive consumer tabs.
  const reloadSharedDataAfterPluginChange = React.useCallback(async (): Promise<void> => {
    await refreshSharedData({
      silent: false,
      bumpRefreshKey: true,
      prefetchProviders: true,
      invalidateProviders: true,
    });
  }, [refreshSharedData]);

  const refreshAfterPluginUpdate = React.useCallback(async (): Promise<void> => {
    await refreshSharedData({
      silent: true,
      bumpRefreshKey: true,
      prefetchProviders: true,
      invalidateProviders: true,
    });
  }, [refreshSharedData]);

  // Custom-channel-only mutations update shared counts/rows without touching
  // the plugin provider cache or forcing consumer tabs to fully reload.
  const handleCustomChannelsChanged = React.useCallback(async (): Promise<void> => {
    await refreshSharedData({
      silent: true,
      bumpRefreshKey: false,
      prefetchProviders: false,
      invalidateProviders: false,
    });
  }, [refreshSharedData]);

  React.useEffect(() => {
    let disposed = false;
    void refreshSharedData({
      silent: false,
      bumpRefreshKey: false,
      prefetchProviders: false,
      invalidateProviders: true,
    }).finally(() => {
      if (!disposed) {
        setLoading(false);
      }
    });
    return () => {
      disposed = true;
    };
  }, [refreshSharedData]);

  React.useEffect(() => {
    if (location.pathname === '/plugins') {
      navigate(DEFAULT_PLUGINS_PATH, { replace: true });
      return;
    }
    if (isPluginsPath(location.pathname)) {
      rememberLastPluginsPath(`${location.pathname}${location.search}`);
    }
  }, [location.pathname, location.search, navigate]);

  React.useEffect(() => {
    if (!activeTab) {
      return;
    }
    setVisitedTabs((current) => {
      if (current.has(activeTab)) {
        return current;
      }
      const next = new Set(current);
      next.add(activeTab);
      return next;
    });
  }, [activeTab]);

  const routePage = React.useMemo(() => {
    if (routeKind !== 'page' || !routePluginId) {
      return null;
    }
    const candidates = registeredPages.filter((page) => page.pluginId === routePluginId);
    if (routePageId) {
      return candidates.find((page) => page.pageId === routePageId) ?? null;
    }
    return candidates[0] ?? null;
  }, [registeredPages, routeKind, routePageId, routePluginId]);

  const activePageKey = routePage ? getPageKey(routePage) : null;

  // A plugin page opened from a management view carries its return target in
  // router state; only that page shows the contextual back button.
  const pageReturnTarget = resolvePluginPageReturnTarget(location.state);
  const pageReturnLabel = pageReturnTarget
    ? pageReturnTarget.returnSource === 'tools-search'
      ? t('plugins.pageHost.backToSearchTools')
      : pageReturnTarget.returnSource === 'installed'
        ? t('plugins.pageHost.backToInstalled')
        : t('plugins.pageHost.backToAccounts')
    : null;

  React.useEffect(() => {
    if (
      routeKind === 'page'
      && pagesLoaded
      && !pagesError
      && !routePage
    ) {
      // When the plugin center entry is hidden, a standalone tab whose page
      // disappeared is evicted by MainLayout's route guard instead.
      if (isStandaloneTab && !visibleTabs.includes('plugins')) {
        return;
      }
      navigate(DEFAULT_PLUGINS_PATH, { replace: true });
    }
  }, [isStandaloneTab, navigate, pagesError, pagesLoaded, routeKind, routePage, visibleTabs]);

  const clearRecycleTimer = React.useCallback((key: string) => {
    const timer = recycleTimersRef.current.get(key);
    if (timer !== undefined) {
      window.clearTimeout(timer);
      recycleTimersRef.current.delete(key);
    }
  }, []);

  const handlePageBusyChange = React.useCallback((key: string, busy: boolean) => {
    setBusyPageKeys((current) => {
      if (current.has(key) === busy) {
        return current;
      }
      const next = new Set(current);
      if (busy) {
        next.add(key);
      } else {
        next.delete(key);
      }
      return next;
    });
  }, []);

  const openPageSession = React.useCallback(async (page: RegisteredPluginPage) => {
    const key = getPageKey(page);
    setMountedPages((current) => current.map((entry) => (
      entry.key === key ? { ...entry, loading: true, error: null } : entry
    )));
    try {
      const session = await openPluginPage(page.pluginId, page.pageId);
      setMountedPages((current) => current.map((entry) => (
        entry.key === key ? { ...entry, session, loading: false, error: null } : entry
      )));
    } catch (error) {
      setMountedPages((current) => current.map((entry) => (
        entry.key === key
          ? { ...entry, session: null, loading: false, error: formatPluginError(error) }
          : entry
      )));
    }
  }, []);

  // Options such as `page.service.option` (the loopback port) make the backend
  // revoke the old page tokens and restart the host. Mounted service frames
  // must open a fresh session or they keep loading a dead URL.
  const refreshServicePageSessions = React.useCallback((pluginId: string) => {
    for (const entry of mountedPagesRef.current) {
      if (entry.page.pluginId !== pluginId) continue;
      if (!entry.page.servicePort && !entry.page.serviceOption) continue;
      void openPageSession(entry.page);
    }
  }, [openPageSession]);

  // Mount the page the route names, and refresh its metadata when the
  // installed record changes. A page recycled after being hidden remounts
  // here because the reader is back on its route.
  React.useEffect(() => {
    if (!routePage) {
      return;
    }
    const key = getPageKey(routePage);
    if (!mountedKeysRef.current.has(key)) {
      mountedKeysRef.current.add(key);
      setMountedPages((current) => [
        ...current,
        { key, page: routePage, session: null, loading: true, error: null },
      ]);
      void openPageSession(routePage);
      return;
    }
    setMountedPages((current) => {
      let changed = false;
      const next = current.map((entry) => {
        if (entry.key !== key || entry.page === routePage) {
          return entry;
        }
        changed = true;
        return { ...entry, page: routePage };
      });
      return changed ? next : current;
    });
  }, [mountedPages, openPageSession, routePage]);

  // A disabled or uninstalled plugin disappears from `plugins_list_pages`;
  // its frames must go with it.
  React.useEffect(() => {
    if (!pagesLoaded || pagesError) {
      return;
    }
    const knownKeys = new Set(registeredPages.map((page) => getPageKey(page)));
    const staleEntries = mountedPages.filter((entry) => !knownKeys.has(entry.key));
    if (staleEntries.length === 0) {
      return;
    }
    for (const entry of staleEntries) {
      mountedKeysRef.current.delete(entry.key);
      clearRecycleTimer(entry.key);
      void closePluginPage(entry.page.pluginId, entry.page.pageId).catch(() => undefined);
    }
    setMountedPages((current) => current.filter((entry) => knownKeys.has(entry.key)));
    setBusyPageKeys((current) => {
      if (!staleEntries.some((entry) => current.has(entry.key))) {
        return current;
      }
      const next = new Set(current);
      for (const entry of staleEntries) {
        next.delete(entry.key);
      }
      return next;
    });
  }, [clearRecycleTimer, mountedPages, pagesError, pagesLoaded, registeredPages]);

  // Hidden pages keep running only while their package asks for it; the rest
  // are let go after ten minutes. Leaving `/plugins` for another main module
  // also counts as hiding, even though the page route itself did not change.
  const visiblePageKey = isPageRoute && keepAliveActive ? activePageKey : null;

  React.useEffect(() => {
    for (const entry of mountedPages) {
      if (
        entry.key === visiblePageKey
        || entry.page.keepAlive
        || busyPageKeys.has(entry.key)
      ) {
        clearRecycleTimer(entry.key);
        continue;
      }
      if (recycleTimersRef.current.has(entry.key)) {
        continue;
      }
      const timer = window.setTimeout(() => {
        recycleTimersRef.current.delete(entry.key);
        mountedKeysRef.current.delete(entry.key);
        setMountedPages((current) => current.filter((item) => item.key !== entry.key));
        void closePluginPage(entry.page.pluginId, entry.page.pageId).catch(() => undefined);
      }, PAGE_RECYCLE_MS);
      recycleTimersRef.current.set(entry.key, timer);
    }
  }, [busyPageKeys, clearRecycleTimer, mountedPages, visiblePageKey]);

  React.useEffect(() => () => {
    for (const timer of recycleTimersRef.current.values()) {
      window.clearTimeout(timer);
    }
    recycleTimersRef.current.clear();
    clearProviderPrefetchTimer();
  }, [clearProviderPrefetchTimer]);

  const handleRefresh = async () => {
    setRefreshing(true);
    try {
      const succeeded = await refreshSharedData({
        silent: false,
        bumpRefreshKey: true,
        prefetchProviders: true,
        invalidateProviders: true,
      });
      if (succeeded) {
        message.success(t('plugins.page.notice.refreshed'));
      }
    } finally {
      setRefreshing(false);
    }
  };

  // Keep local settings in sync with the accounts view's optimistic sort
  // updates so switching tabs never flashes an older order.
  const handleChannelSortChange = React.useCallback((next: PluginListSortState) => {
    setPluginSettings((current) => (current
      ? {
        ...current,
        channelSortMode: normalizePluginListSortMode(next.sortMode),
        channelOrder: normalizePluginOrderIds(next.order),
      }
      : current));
  }, []);

  const handlePageSortModeChange = React.useCallback(async (
    nextMode: PluginListSortMode,
  ) => {
    const normalizedNext = normalizePluginListSortMode(nextMode);
    const previousSortMode = normalizePluginListSortMode(pluginSettings?.pageSortMode);
    const previousOrder = normalizePluginOrderIds(pluginSettings?.pageOrder);
    if (normalizedNext === previousSortMode) {
      return;
    }
    const seq = pageSortRequestSeqRef.current + 1;
    pageSortRequestSeqRef.current = seq;
    setPluginSettings((current) => (current
      ? { ...current, pageSortMode: normalizedNext }
      : current));
    try {
      const saved = await setPluginPageSort({ sortMode: normalizedNext });
      if (seq !== pageSortRequestSeqRef.current) {
        return;
      }
      setPluginSettings((current) => (current
        ? {
          ...current,
          pageSortMode: normalizePluginListSortMode(saved.sortMode),
          pageOrder: normalizePluginOrderIds(saved.order),
        }
        : current));
    } catch (error) {
      if (seq !== pageSortRequestSeqRef.current) {
        return;
      }
      setPluginSettings((current) => (current
        ? { ...current, pageSortMode: previousSortMode, pageOrder: previousOrder }
        : current));
      message.error(
        t('plugins.sidebar.sort.saveFailed', { error: formatPluginError(error) }),
      );
    }
  }, [message, pluginSettings?.pageOrder, pluginSettings?.pageSortMode, t]);

  const handlePageOrderChange = React.useCallback(async (nextOrder: string[]) => {
    const normalizedOrder = normalizePluginOrderIds(nextOrder);
    const previousSortMode = normalizePluginListSortMode(pluginSettings?.pageSortMode);
    const previousOrder = normalizePluginOrderIds(pluginSettings?.pageOrder);
    const seq = pageSortRequestSeqRef.current + 1;
    pageSortRequestSeqRef.current = seq;
    setPluginSettings((current) => (current
      ? { ...current, pageSortMode: 'custom', pageOrder: normalizedOrder }
      : current));
    try {
      const saved = await setPluginPageSort({
        sortMode: 'custom',
        order: normalizedOrder,
      });
      if (seq !== pageSortRequestSeqRef.current) {
        return;
      }
      setPluginSettings((current) => (current
        ? {
          ...current,
          pageSortMode: normalizePluginListSortMode(saved.sortMode),
          pageOrder: normalizePluginOrderIds(saved.order),
        }
        : current));
    } catch (error) {
      if (seq !== pageSortRequestSeqRef.current) {
        return;
      }
      setPluginSettings((current) => (current
        ? { ...current, pageSortMode: previousSortMode, pageOrder: previousOrder }
        : current));
      message.error(
        t('plugins.sidebar.sort.reorderFailed', { error: formatPluginError(error) }),
      );
    }
  }, [message, pluginSettings?.pageOrder, pluginSettings?.pageSortMode, t]);

  // One switch shared by the installed list, market and runtime settings; it
  // only rewrites `npmRegistry`, so the other settings are carried through.
  const handleToggleChinaMirror = async (enabled: boolean) => {
    if (!pluginSettings || chinaMirrorBusy) {
      return;
    }
    const previous = pluginSettings;
    const next: PluginSettings = {
      ...pluginSettings,
      npmRegistry: enabled ? NPM_REGISTRY_CHINA : NPM_REGISTRY_OFFICIAL,
    };
    setPluginSettings(next);
    setChinaMirrorBusy(true);
    try {
      const saved = await savePluginSettings(next);
      setPluginSettings(saved);
      if (enabled) {
        message.success(t('plugins.page.notice.mirrorOn'));
      } else {
        message.success(t('plugins.page.notice.mirrorOff'));
      }
    } catch (error) {
      setPluginSettings(previous);
      message.error(
        t('plugins.page.notice.mirrorFailed', { error: formatPluginError(error) }),
      );
    } finally {
      setChinaMirrorBusy(false);
    }
  };

  const handleRefreshInstalled = async () => {
    setInstalledRefreshing(true);
    try {
      const succeeded = await refreshSharedData({
        silent: false,
        bumpRefreshKey: true,
        prefetchProviders: true,
        invalidateProviders: true,
      });
      if (succeeded) {
        // `refreshKey` also re-reads the installed view's market index, so
        // names and detail cards pick up a just-refreshed source.
        message.success(t('plugins.page.notice.refreshed'));
      }
    } finally {
      setInstalledRefreshing(false);
    }
  };

  // A full desktop check records the timestamp on the backend; mirror the
  // returned value so the runtime view updates without a settings reload.
  const handleCheckUpdates = async (): Promise<PluginUpdateSummary> => {
    setCheckingUpdates(true);
    try {
      const summary = await checkPluginUpdates();
      setUpdateItems(
        Object.fromEntries(
          summary.items
            .filter((item) => item.status === 'available')
            .map((item) => [item.pluginId, item]),
        ),
      );
      setPluginSettings((current) =>
        current ? { ...current, lastAutoUpdateCheckAt: summary.checkedAt } : current,
      );
      return summary;
    } finally {
      setCheckingUpdates(false);
    }
  };

  // Failed items keep their badge so the reader can retry them.
  const handleUpdateSummary = (summary: PluginUpdateSummary) => {
    const settledIds = new Set(
      summary.items
        .filter((item) => item.status !== 'failed' && item.status !== 'available')
        .map((item) => item.pluginId),
    );
    setUpdateItems((current) => {
      const next: Record<string, PluginUpdateItem> = {};
      for (const [pluginId, item] of Object.entries(current)) {
        if (!settledIds.has(pluginId)) {
          next[pluginId] = item;
        }
      }
      return next;
    });
  };

  // Task runs and edits emit `plugin-tasks-changed` very often; refresh only
  // the badge and the tasks view's local signal, never the whole workspace.
  const refreshTaskCount = React.useCallback(async () => {
    try {
      const tasks = await listPluginTasks();
      setTasksCount(tasks.length);
    } catch {
      setTasksCount(0);
    }
  }, []);

  // Key changes emit their own event; refresh only the badge, then bump the
  // shared counter so a keep-alive API keys view re-reads when it is active.
  const refreshApiKeysCount = React.useCallback(async () => {
    try {
      const response = await listPluginApiKeys();
      setApiKeysCount(response.items.length);
    } catch {
      setApiKeysCount(0);
    }
  }, []);

  React.useEffect(() => {
    let disposed = false;
    const stops: Array<() => void> = [];
    const subscribe = (promise: Promise<() => void>) => {
      void promise.then((stop) => {
        if (disposed) {
          stop();
          return;
        }
        stops.push(stop);
      }).catch(() => {
        // Updates still refresh through the manual buttons when the event
        // bridge is unavailable (for example in a browser preview).
      });
    };

    subscribe(listen<{ updatedIds?: string[] }>('plugins-updated', (event) => {
      const updatedIds = event.payload?.updatedIds ?? [];
      if (updatedIds.length > 0) {
        setUpdateItems((current) => {
          const next = { ...current };
          for (const pluginId of updatedIds) {
            delete next[pluginId];
          }
          return next;
        });
      }
      void refreshAfterPluginUpdate();
    }));
    // Install / enable / disable / uninstall from the desktop or Control API.
    subscribe(listen<{ id?: string | null }>('plugins-changed', (event) => {
      const pluginId = event.payload?.id;
      if (typeof pluginId === 'string' && pluginId) {
        // Control API option writes also revoke service page tokens.
        refreshServicePageSessions(pluginId);
      }
      void refreshAfterPluginUpdate();
    }));
    // Scheduled-task mutations carry scriptId/taskId/status; the task page is
    // the only consumer that needs an immediate reload.
    subscribe(listen<{
      taskId?: string | null;
      pluginId?: string | null;
      status?: string | null;
      change?: string;
    }>('plugin-tasks-changed', () => {
      void refreshTaskCount();
      setTasksRefreshKey((current) => current + 1);
    }));
    // Creation, rotation, enable/disable and the global auth switch all emit
    // this event; only the badge and the keep-alive keys view need a refresh.
    subscribe(listen<{ id?: string | null; authEnabled?: boolean }>(
      'plugins-api-keys-changed',
      () => {
        void refreshApiKeysCount();
        setRefreshKey((current) => current + 1);
      },
    ));
    // The backend finishes a background market refresh; only the market-fed
    // views need to re-read their caches. Skip the shared refresh so installed
    // plugins are not re-probed (Bun host included).
    subscribe(listen('plugin-markets-updated', () => {
      invalidatePluginMarketListingsCache();
      setMarketRefreshKey((current) => current + 1);
      setMarketEventRefreshKey((current) => current + 1);
    }));
    // Persona changes also land as `config-changed`; keep the sidebar badge and
    // shared settings in sync without raising page-level errors.
    subscribe(listen<string>('config-changed', (event) => {
      if (event.payload === 'plugins') {
        void refreshAfterPluginUpdate();
      } else if (event.payload === 'custom-channels') {
        // Channel metadata changed without an installed-plugin change; the
        // model-route picker and API keys view still need to re-read, but the
        // plugin provider cache stays valid.
        void refreshSharedData({
          silent: true,
          bumpRefreshKey: true,
          prefetchProviders: false,
          invalidateProviders: false,
        });
      }
    }));
    return () => {
      disposed = true;
      for (const stop of stops) {
        stop();
      }
    };
  }, [
    refreshAfterPluginUpdate,
    refreshApiKeysCount,
    refreshServicePageSessions,
    refreshSharedData,
    refreshTaskCount,
  ]);

  const handleBunClick = async () => {
    if (bunStatus?.available || bunStatus?.downloading) {
      navigate(getPluginsPathForTab('runtime'));
      return;
    }
    setBunBusy(true);
    try {
      const nextStatus = await ensurePluginBun();
      setBunStatus(nextStatus);
      if (nextStatus.available) {
        message.success(
          t('plugins.page.bun.initSuccess', {
            version: nextStatus.version ?? nextStatus.expectedVersion,
          }),
        );
      } else {
        message.error(
          t('plugins.page.bun.initFailed', {
            error: nextStatus.lastError ?? t('common.unknown'),
          }),
        );
      }
    } catch (error) {
      message.error(
        t('plugins.page.bun.initFailed', { error: formatPluginError(error) }),
      );
    } finally {
      setBunBusy(false);
    }
  };

  const openInstallModal = (spec = '') => {
    setInstallPrefill(spec);
    setInstallOpen(true);
  };

  const handleInstalled = async (record: InstalledPluginRecord) => {
    setInstallOpen(false);
    setInstallPrefill('');
    await refreshSharedData({
      silent: false,
      bumpRefreshKey: true,
      prefetchProviders: true,
      invalidateProviders: true,
    });
    navigate(getPluginsPathForTab('installed'));
    message.success(
      t('plugins.installModal.success', {
        name: record.displayName || record.packageName || record.spec,
      }),
    );
  };

  const handleOptionsSaved = (record: InstalledPluginRecord) => {
    setInstalledPlugins((current) =>
      current.map((plugin) => (plugin.id === record.id ? record : plugin)),
    );
    setOptionsTarget(null);
    refreshServicePageSessions(record.id);
  };

  const handlePageOptionsChanged = (
    pluginId: string,
    nextOptions: Record<string, unknown>,
  ) => {
    setInstalledPlugins((current) =>
      current.map((plugin) => (
        plugin.id === pluginId ? { ...plugin, options: nextOptions } : plugin
      )),
    );
    refreshServicePageSessions(pluginId);
  };

  const providerActions = React.useMemo(
    () => pluginActions.filter((action) => action.menu === 'provider'),
    [pluginActions],
  );

  // Queue one action for its page, then open that page. The frame dispatches
  // the action only after its bridge handshake, so a cold page still sees it.
  const handleTriggerPluginAction = React.useCallback((
    action: RegisteredPluginAction,
    payload: { provider?: { id: string; name: string } },
  ) => {
    const seq = actionSeqRef.current + 1;
    actionSeqRef.current = seq;
    const pageKey = getPageKey(action);
    setPendingActions((current) => ({
      ...current,
      [pageKey]: {
        seq,
        id: action.id,
        ...(payload.provider ? { provider: payload.provider } : {}),
      },
    }));
    const isPluginPageLocation =
      isPageRoute
      || location.pathname === '/plugins/page'
      || location.pathname === '/plugins/tab/page';
    const navigateOptions = isPluginPageLocation
      ? undefined
      : {
        state: buildPluginPageReturnState(
          `${location.pathname}${location.search}`,
          'accounts',
        ),
      };
    navigate(getPluginsCustomPagePath(action.pluginId, action.pageId), navigateOptions);
  }, [isPageRoute, location.pathname, location.search, navigate]);

  const handleActionDelivered = React.useCallback((pageKey: string, seq: number) => {
    setPendingActions((current) => {
      const pending = current[pageKey];
      if (!pending || pending.seq !== seq) {
        return current;
      }
      const next = { ...current };
      delete next[pageKey];
      return next;
    });
  }, []);

  const pluginRecordById = React.useMemo(
    () => new Map(installedPlugins.map((plugin) => [plugin.id, plugin])),
    [installedPlugins],
  );

  const handleOpenPageOptions = (pluginId: string) => {
    const record = pluginRecordById.get(pluginId);
    if (record) {
      setOptionsTarget(record);
    }
  };

  const optionsForPage = (entry: MountedPageEntry): Record<string, unknown> | null => {
    const record = pluginRecordById.get(entry.page.pluginId);
    const rawOptions = record?.options ?? entry.session?.options ?? null;
    return isRecord(rawOptions) ? rawOptions : null;
  };

  const hasProviderPlugins = React.useMemo(
    () => installedPlugins.some((plugin) => plugin.enabled && plugin.hasProviderEntry),
    [installedPlugins],
  );
  // With no enabled provider plugin, accounts left in plugin-auth.json by
  // disabled or uninstalled plugins must not inflate the sidebar badge. Before
  // the accounts view reports its exact provider rows, fall back to the
  // installed manifests to exclude accounts known to belong to disabled plugins.
  const pluginAccountCount = hasProviderPlugins
    ? (activePluginAccountCount ?? countFallbackPluginAccountsFromInstalled(
      accounts,
      installedPlugins,
      installedPluginsLoaded,
    ))
    : 0;

  const tabCounts: Partial<Record<PluginsPageTab, number>> = {
    installed: installedPlugins.length,
    // Active plugin accounts plus enabled custom channels, matching the
    // channel table's "usable now" reading.
    accounts: pluginAccountCount + enabledCustomChannelCount,
    routes: modelRoutesCount,
    tools: searchSourceCount + mcpToolCount,
    'api-keys': apiKeysCount,
    personas: personasCount,
    tasks: tasksCount,
    // The market count comes from the merged listing the market view actually
    // loads; before that tab is opened there is no number to show.
    market: marketCount ?? undefined,
    runtime: middlewareStates.length,
  };

  const handleSelectTab = (tab: PluginsPageTab) => {
    setNarrowOpen(false);
    navigate(getPluginsPathForTab(tab));
  };

  const handleCreatePluginTask = React.useCallback((pluginId: string, taskId: string) => {
    pendingNewTaskSeqRef.current += 1;
    setPendingNewTask({ pluginId, taskId, seq: pendingNewTaskSeqRef.current });
    navigate(getPluginsPathForTab('tasks'));
  }, [navigate]);

  const handlePendingNewTaskConsumed = React.useCallback(() => {
    setPendingNewTask(null);
  }, []);

  const handleSelectPage = (page: RegisteredPluginPage) => {
    setNarrowOpen(false);
    navigate(getPluginsCustomPagePath(page.pluginId, page.pageId));
  };

  const handleTogglePagePin = React.useCallback(
    (page: RegisteredPluginPage, checked: boolean) => {
      const pageTabKey = buildPluginPageTabKey(page.pluginId, page.pageId);
      if (checked) {
        if (visibleTabs.includes(pageTabKey)) {
          return;
        }
        void setVisibleTabs([...visibleTabs, pageTabKey]);
        return;
      }
      if (!visibleTabs.includes(pageTabKey)) {
        return;
      }
      void setVisibleTabs(visibleTabs.filter((key) => key !== pageTabKey));
    },
    [setVisibleTabs, visibleTabs],
  );

  const pageClassName = [
    styles.pluginsPage,
    isStandaloneTab
      ? (isPageRoute ? styles.pluginsPageStandalonePage : styles.pluginsPageStandaloneManage)
      : '',
  ].filter(Boolean).join(' ');

  return (
    <div
      className={pageClassName}
      style={{ ['--plugins-header-height' as string]: '0px' }}
    >
      <div className={styles.workspace}>
        {isStandaloneTab ? null : (
          <>
            <PluginSidebar
              collapsed={effectiveCollapsed}
              overlay={sidebarOverlay}
              onToggleCollapsed={() => {
                if (narrow) {
                  setNarrowOpen((current) => !current);
                  return;
                }
                setSidebarCollapsed((current) => !current);
              }}
              activeTab={activeTab}
              activePageKey={activePageKey}
              counts={tabCounts}
              pages={registeredPages}
              onSelectTab={handleSelectTab}
              onSelectPage={handleSelectPage}
              onInstall={() => openInstallModal()}
              onRefresh={() => void handleRefresh()}
              refreshing={refreshing}
              bunStatus={bunStatus}
              bunBusy={bunBusy}
              onBunClick={() => void handleBunClick()}
              pageSortMode={pluginSettings?.pageSortMode}
              pageOrder={pluginSettings?.pageOrder}
              onPageSortModeChange={handlePageSortModeChange}
              onPageOrderChange={handlePageOrderChange}
            />
            {sidebarOverlay ? (
              <button
                type="button"
                className={styles.scrim}
                aria-label={t('plugins.sidebar.closeMenu')}
                onClick={() => setNarrowOpen(false)}
              />
            ) : null}
          </>
        )}

        <div
          className={`${styles.stage} ${styles.stagePage}`}
          style={{ display: isPageRoute ? undefined : 'none' }}
        >
          <div className={styles.pageStage}>
            {pagesError ? (
              <div className={`${styles.notice} ${styles.noticeError}`} role="alert">
                {t('plugins.page.notice.loadFailed', { error: pagesError })}
              </div>
            ) : null}
            {!pagesError && mountedPages.length === 0 ? (
              <div className={styles.stagePlaceholder}>
                <Spin size="small" />
                <span>{t('plugins.pageHost.loading')}</span>
              </div>
            ) : null}
            {mountedPages.length > 0 ? (
              <div className={styles.pageFrames}>
                {mountedPages.map((entry) => {
                  const pageVisible =
                    isPageRoute && keepAliveActive && entry.key === activePageKey;
                  const pageTabKey = buildPluginPageTabKey(
                    entry.page.pluginId,
                    entry.page.pageId,
                  );
                  return (
                    <PluginPageFrame
                      key={entry.key}
                      page={entry.page}
                      session={entry.session}
                      sessionLoading={entry.loading}
                      sessionError={entry.error}
                      visible={pageVisible}
                      theme={bridgeTheme}
                      options={optionsForPage(entry)}
                      pinnedToTop={visibleTabs.includes(pageTabKey)}
                      onTogglePinToTop={(checked) => handleTogglePagePin(entry.page, checked)}
                      standalone={isStandaloneTab}
                      backAction={
                        pageVisible && pageReturnTarget && pageReturnLabel
                          ? {
                            label: pageReturnLabel,
                            onBack: () => navigate(pageReturnTarget.returnTo),
                          }
                          : null
                      }
                      pendingAction={pendingActions[entry.key] ?? null}
                      onRetrySession={() => void openPageSession(entry.page)}
                      onOptionsChanged={handlePageOptionsChanged}
                      onOpenOptions={handleOpenPageOptions}
                      onOpenInstall={(packageName) => openInstallModal(packageName)}
                      onActionDelivered={(seq) => handleActionDelivered(entry.key, seq)}
                      onBusyChange={(busy) => handlePageBusyChange(entry.key, busy)}
                    />
                  );
                })}
              </div>
            ) : null}
          </div>
        </div>

        <div
          className={`${styles.stage} ${styles.stageManage}`}
          style={{ display: isPageRoute ? 'none' : undefined }}
        >
          {loadError ? (
            <div className={`${styles.notice} ${styles.noticeError}`} role="alert">
              {t('plugins.page.notice.loadFailed', { error: loadError })}
            </div>
          ) : null}

          {visitedTabs.has('installed') ? (
            <div style={{ display: activeTab === 'installed' ? undefined : 'none' }}>
              <KeepAliveScope active={!isPageRoute && activeTab === 'installed'}>
                <InstalledPluginsView
                  plugins={installedPlugins}
                  accounts={accounts}
                  middlewareStates={middlewareStates}
                  bunStatus={bunStatus}
                  updateItems={updateItems}
                  checkingUpdates={checkingUpdates}
                  loading={loading}
                  refreshing={installedRefreshing}
                  refreshKey={refreshKey}
                  marketRefreshKey={marketRefreshKey}
                  onRefresh={() => void handleRefreshInstalled()}
                  onCheckUpdates={handleCheckUpdates}
                  onUpdateSummary={handleUpdateSummary}
                  onDataChanged={reloadSharedDataAfterPluginChange}
                  onOpenInstall={() => openInstallModal()}
                  onBrowseMarket={() => handleSelectTab('market')}
                  onOpenRuntime={() => handleSelectTab('runtime')}
                  onManageAccounts={(providerId) => navigate(getPluginsAccountsPath(providerId))}
                  onEditOptions={setOptionsTarget}
                  onOpenPage={(pluginId, pageId) => navigate(
                    getPluginsCustomPagePath(pluginId, pageId),
                    {
                      state: buildPluginPageReturnState(
                        getPluginsPathForTab('installed'),
                        'installed',
                      ),
                    },
                  )}
                  onOpenTab={(pluginId, tabId) => navigate(getPluginsWorkbenchPath(pluginId, tabId))}
                  onCreateTask={handleCreatePluginTask}
                />
              </KeepAliveScope>
            </div>
          ) : null}
          {visitedTabs.has('accounts') ? (
            <div style={{ display: activeTab === 'accounts' ? undefined : 'none' }}>
              <KeepAliveScope active={!isPageRoute && activeTab === 'accounts'}>
                <PluginAccountsView
                  active={keepAliveActive && !isPageRoute && activeTab === 'accounts'}
                  refreshKey={refreshKey}
                  installedPlugins={installedPlugins}
                  installedPluginsLoaded={installedPluginsLoaded}
                  providersPrefetchedSeq={providersPrefetchedSeq}
                  onActivePluginAccountCountChange={setActivePluginAccountCount}
                  hasProviderPlugins={hasProviderPlugins}
                  providerActions={providerActions}
                  onTriggerAction={(action, provider) =>
                    handleTriggerPluginAction(action, { provider })}
                  panels={pluginPanels}
                  onPanelOptionsChanged={handlePageOptionsChanged}
                  onOpenInstall={(packageName) => openInstallModal(packageName)}
                  onDataChanged={reloadSharedData}
                  onCustomChannelsChanged={handleCustomChannelsChanged}
                  onBrowseMarket={() => handleSelectTab('market')}
                  onOpenRuntime={() => handleSelectTab('runtime')}
                  channelSortMode={pluginSettings?.channelSortMode}
                  channelOrder={pluginSettings?.channelOrder}
                  providerTags={pluginSettings?.providerTags}
                  providerProxies={pluginSettings?.providerProxies}
                  providerRateLimits={pluginSettings?.providerRateLimits}
                  onChannelSortChange={handleChannelSortChange}
                />
              </KeepAliveScope>
            </div>
          ) : null}
          {visitedTabs.has('routes') ? (
            <div style={{ display: activeTab === 'routes' ? undefined : 'none' }}>
              <KeepAliveScope active={!isPageRoute && activeTab === 'routes'}>
                <PluginModelRoutesView
                  active={keepAliveActive && !isPageRoute && activeTab === 'routes'}
                  refreshKey={refreshKey}
                  hasProviderPlugins={hasProviderPlugins}
                  installedPlugins={installedPlugins}
                  installedPluginsLoaded={installedPluginsLoaded}
                  providersPrefetchedSeq={providersPrefetchedSeq}
                  accounts={accounts}
                  onModelRoutesCountChange={setModelRoutesCount}
                />
              </KeepAliveScope>
            </div>
          ) : null}
          {visitedTabs.has('tools') ? (
            <div style={{ display: activeTab === 'tools' ? undefined : 'none' }}>
              <KeepAliveScope active={!isPageRoute && activeTab === 'tools'}>
                <PluginToolsCenterView
                  active={keepAliveActive && !isPageRoute && activeTab === 'tools'}
                  toolTab={resolvePluginToolTabFromPath(location.pathname)}
                  refreshKey={refreshKey}
                  installedPlugins={installedPlugins}
                  onEditOptions={handleOpenPageOptions}
                  onPluginsChanged={refreshAfterPluginUpdate}
                />
              </KeepAliveScope>
            </div>
          ) : null}
          {visitedTabs.has('api-keys') ? (
            <div style={{ display: activeTab === 'api-keys' ? undefined : 'none' }}>
              <KeepAliveScope active={!isPageRoute && activeTab === 'api-keys'}>
                <PluginApiKeysView
                  active={keepAliveActive && !isPageRoute && activeTab === 'api-keys'}
                  refreshKey={refreshKey}
                  hasProviderPlugins={hasProviderPlugins}
                  installedPlugins={installedPlugins}
                  installedPluginsLoaded={installedPluginsLoaded}
                  onApiKeysCountChange={setApiKeysCount}
                />
              </KeepAliveScope>
            </div>
          ) : null}
          {visitedTabs.has('personas') ? (
            <div style={{ display: activeTab === 'personas' ? undefined : 'none' }}>
              <KeepAliveScope active={!isPageRoute && activeTab === 'personas'}>
                <PluginPersonasView
                  active={keepAliveActive && !isPageRoute && activeTab === 'personas'}
                  refreshKey={refreshKey}
                  onPersonasCountChange={setPersonasCount}
                />
              </KeepAliveScope>
            </div>
          ) : null}
          {visitedTabs.has('tasks') ? (
            <div style={{ display: activeTab === 'tasks' ? undefined : 'none' }}>
              <KeepAliveScope active={!isPageRoute && activeTab === 'tasks'}>
                <PluginTasksView
                  active={keepAliveActive && !isPageRoute && activeTab === 'tasks'}
                  installedPlugins={installedPlugins}
                  refreshKey={refreshKey + tasksRefreshKey}
                  onCountChange={setTasksCount}
                  pendingNewTask={pendingNewTask}
                  onPendingNewTaskConsumed={handlePendingNewTaskConsumed}
                />
              </KeepAliveScope>
            </div>
          ) : null}
          {visitedTabs.has('market') ? (
            <div style={{ display: activeTab === 'market' ? undefined : 'none' }}>
              <KeepAliveScope active={!isPageRoute && activeTab === 'market'}>
                <PluginMarketView
                  refreshKey={refreshKey}
                  marketRefreshKey={marketEventRefreshKey}
                  pluginSettings={pluginSettings}
                  chinaMirrorBusy={chinaMirrorBusy}
                  onToggleChinaMirror={(enabled) => void handleToggleChinaMirror(enabled)}
                  onDataChanged={reloadSharedDataAfterPluginChange}
                  onListingCountChange={setMarketCount}
                  onMarketsRefreshed={() => setMarketRefreshKey((current) => current + 1)}
                />
              </KeepAliveScope>
            </div>
          ) : null}
          {visitedTabs.has('runtime') ? (
            <div style={{ display: activeTab === 'runtime' ? undefined : 'none' }}>
              <KeepAliveScope active={!isPageRoute && activeTab === 'runtime'}>
                <PluginRuntimeView
                  active={keepAliveActive && !isPageRoute && activeTab === 'runtime'}
                  refreshKey={refreshKey}
                  pluginSettings={pluginSettings}
                  chinaMirrorBusy={chinaMirrorBusy}
                  checkingUpdates={checkingUpdates}
                  installedPlugins={installedPlugins}
                  panels={pluginPanels}
                  onPanelOptionsChanged={handlePageOptionsChanged}
                  onOpenInstall={(packageName) => openInstallModal(packageName)}
                  onToggleChinaMirror={(enabled) => void handleToggleChinaMirror(enabled)}
                  onCheckUpdates={handleCheckUpdates}
                  onSettingsSaved={setPluginSettings}
                  onBunStatusChange={setBunStatus}
                  onPluginsReordered={setInstalledPlugins}
                />
              </KeepAliveScope>
            </div>
          ) : null}
          {visitedTabs.has('logs') ? (
            <div
              className={styles.stageTabFill}
              style={{ display: activeTab === 'logs' ? undefined : 'none' }}
            >
              <KeepAliveScope active={!isPageRoute && activeTab === 'logs'}>
                <PluginLogsView
                  active={keepAliveActive && !isPageRoute && activeTab === 'logs'}
                  refreshKey={refreshKey}
                />
              </KeepAliveScope>
            </div>
          ) : null}
        </div>
      </div>

      <PluginInstallModal
        open={installOpen}
        initialSpec={installPrefill}
        onClose={() => {
          setInstallOpen(false);
          setInstallPrefill('');
        }}
        onInstalled={(record) => void handleInstalled(record)}
      />
      <PluginOptionsModal
        open={Boolean(optionsTarget)}
        plugin={optionsTarget}
        onClose={() => setOptionsTarget(null)}
        onSaved={handleOptionsSaved}
      />
    </div>
  );
};

export default PluginsPage;
