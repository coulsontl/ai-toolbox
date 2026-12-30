import React from 'react';
import { Spin } from '@/ui';
import { PanelsTopLeft } from 'lucide-react';
import { listen } from '@tauri-apps/api/event';
import { useTranslation } from 'react-i18next';
import { useLocation, useNavigate } from 'react-router-dom';
import { KeepAliveScope, useKeepAlive } from '@/components/layout/KeepAliveOutlet';
import {
  closePluginTab,
  destroyPluginExtensionWebviewsForPlugin,
  listInstalledPlugins,
  listPluginTabs,
  openPluginTab,
  type InstalledPluginRecord,
  type PluginPageSession,
  type RegisteredPluginTab,
} from '@/services';
import ExtensionTabFrame from '../components/ExtensionTabFrame';
import { formatPluginError } from '../utils/pluginFormatters';
import {
  getPluginsPathForTab,
  resolveWorkbenchRoute,
} from '../utils/pluginNavigation';
import { usePluginBridgeTheme } from '../utils/pluginPageTheme';
import styles from './PluginWorkbenchPage.module.less';

const TAB_RECYCLE_MS = 10 * 60 * 1000;

interface MountedTabEntry {
  key: string;
  tab: RegisteredPluginTab;
  session: PluginPageSession | null;
  loading: boolean;
  error: string | null;
}

const getTabKey = (tab: Pick<RegisteredPluginTab, 'pluginId' | 'tabId'>) =>
  `${tab.pluginId}:${tab.tabId}`;

const isRecord = (value: unknown): value is Record<string, unknown> =>
  Boolean(value) && typeof value === 'object' && !Array.isArray(value);

/**
 * Full-window host for plugin custom tabs. One KeepAlive shell (`/workbench`)
 * serves every `pluginId:tabId`; the pool below keeps visited tabs alive and
 * lets a hidden tab keep running only while its package asks for it.
 */
const PluginWorkbenchPage: React.FC = () => {
  const { t } = useTranslation();
  const navigate = useNavigate();
  const location = useLocation();
  const { isActive: keepAliveActive } = useKeepAlive();
  const bridgeTheme = usePluginBridgeTheme();
  const route = React.useMemo(
    () => resolveWorkbenchRoute(location.pathname),
    [location.pathname],
  );

  const [registeredTabs, setRegisteredTabs] = React.useState<RegisteredPluginTab[]>([]);
  const [installedPlugins, setInstalledPlugins] = React.useState<InstalledPluginRecord[]>([]);
  const [mountedTabs, setMountedTabs] = React.useState<MountedTabEntry[]>([]);
  const [ready, setReady] = React.useState(false);
  const [tabsLoading, setTabsLoading] = React.useState(true);
  const [tabsError, setTabsError] = React.useState<string | null>(null);

  const mountedKeysRef = React.useRef(new Set<string>());
  const recycleTimersRef = React.useRef(new Map<string, number>());
  const mountedTabsRef = React.useRef<MountedTabEntry[]>([]);
  mountedTabsRef.current = mountedTabs;

  const loadTabs = React.useCallback(async (silent = false) => {
    if (!silent) {
      setTabsLoading(true);
    }
    const [tabsResult, installedResult] = await Promise.allSettled([
      listPluginTabs(),
      listInstalledPlugins(),
    ]);
    if (tabsResult.status === 'fulfilled') {
      setRegisteredTabs(tabsResult.value);
      setTabsError(null);
    } else {
      setTabsError(formatPluginError(tabsResult.reason));
    }
    if (installedResult.status === 'fulfilled') {
      setInstalledPlugins(installedResult.value);
    }
    setReady(true);
    setTabsLoading(false);
  }, []);

  React.useEffect(() => {
    let disposed = false;
    void loadTabs();
    const stops: Array<() => void> = [];
    const subscribe = (eventName: string) => {
      void listen(eventName, () => {
        void loadTabs(true);
      }).then((stop) => {
        if (disposed) {
          stop();
          return;
        }
        stops.push(stop);
      }).catch(() => {
        // The event bridge is unavailable in a browser preview.
      });
    };
    for (const eventName of ['plugins-changed', 'plugins-updated']) {
      subscribe(eventName);
    }
    return () => {
      disposed = true;
      for (const stop of stops) {
        stop();
      }
    };
  }, [loadTabs]);

  const activeTab = React.useMemo(() => {
    if (!route) {
      return null;
    }
    return registeredTabs.find(
      (tab) => tab.pluginId === route.pluginId && tab.tabId === route.tabId,
    ) ?? null;
  }, [registeredTabs, route]);
  const activeTabKey = activeTab ? getTabKey(activeTab) : null;

  const clearRecycleTimer = React.useCallback((key: string) => {
    const timer = recycleTimersRef.current.get(key);
    if (timer !== undefined) {
      window.clearTimeout(timer);
      recycleTimersRef.current.delete(key);
    }
  }, []);

  const openTabSession = React.useCallback(async (tab: RegisteredPluginTab) => {
    const key = getTabKey(tab);
    setMountedTabs((current) => current.map((entry) => (
      entry.key === key ? { ...entry, loading: true, error: null } : entry
    )));
    try {
      const session = await openPluginTab(tab.pluginId, tab.tabId);
      setMountedTabs((current) => current.map((entry) => (
        entry.key === key ? { ...entry, session, loading: false, error: null } : entry
      )));
    } catch (error) {
      setMountedTabs((current) => current.map((entry) => (
        entry.key === key
          ? { ...entry, session: null, loading: false, error: formatPluginError(error) }
          : entry
      )));
    }
  }, []);

  // Mount the routed tab and keep its metadata in step with a reinstalled or
  // updated package. A recycled tab remounts when the reader returns to it.
  React.useEffect(() => {
    if (!activeTab) {
      return;
    }
    const key = getTabKey(activeTab);
    if (!mountedKeysRef.current.has(key)) {
      mountedKeysRef.current.add(key);
      setMountedTabs((current) => [
        ...current,
        { key, tab: activeTab, session: null, loading: true, error: null },
      ]);
      void openTabSession(activeTab);
      return;
    }
    setMountedTabs((current) => {
      let changed = false;
      const next = current.map((entry) => {
        if (entry.key !== key || entry.tab === activeTab) {
          return entry;
        }
        changed = true;
        return { ...entry, tab: activeTab };
      });
      return changed ? next : current;
    });
  }, [activeTab, mountedTabs, openTabSession]);

  // A disabled or uninstalled plugin drops out of `plugins_list_tabs`; its
  // frames and native webviews must go with it immediately.
  React.useEffect(() => {
    if (!ready) {
      return;
    }
    const knownKeys = new Set(registeredTabs.map(getTabKey));
    const staleEntries = mountedTabs.filter((entry) => !knownKeys.has(entry.key));
    if (staleEntries.length === 0) {
      return;
    }
    const affectedPlugins = new Set<string>();
    for (const entry of staleEntries) {
      mountedKeysRef.current.delete(entry.key);
      clearRecycleTimer(entry.key);
      affectedPlugins.add(entry.tab.pluginId);
      void closePluginTab(entry.tab.pluginId, entry.tab.tabId).catch(() => undefined);
    }
    for (const pluginId of affectedPlugins) {
      void destroyPluginExtensionWebviewsForPlugin(pluginId).catch(() => undefined);
    }
    setMountedTabs((current) => current.filter((entry) => knownKeys.has(entry.key)));
  }, [clearRecycleTimer, mountedTabs, ready, registeredTabs]);

  // Leaving the workbench (another route or another main module) hides every
  // frame through `KeepAlive`; a tab not asking for keep-alive is released
  // after ten minutes and lets the frame destroy its own native webviews.
  const visibleTabKey = route && keepAliveActive && activeTabKey
    ? activeTabKey
    : null;

  React.useEffect(() => {
    for (const entry of mountedTabs) {
      if (entry.key === visibleTabKey || entry.tab.keepAlive) {
        clearRecycleTimer(entry.key);
        continue;
      }
      if (recycleTimersRef.current.has(entry.key)) {
        continue;
      }
      const timer = window.setTimeout(() => {
        recycleTimersRef.current.delete(entry.key);
        mountedKeysRef.current.delete(entry.key);
        setMountedTabs((current) => current.filter((item) => item.key !== entry.key));
        void closePluginTab(entry.tab.pluginId, entry.tab.tabId).catch(() => undefined);
      }, TAB_RECYCLE_MS);
      recycleTimersRef.current.set(entry.key, timer);
    }
  }, [clearRecycleTimer, mountedTabs, visibleTabKey]);

  React.useEffect(() => () => {
    for (const timer of recycleTimersRef.current.values()) {
      window.clearTimeout(timer);
    }
    recycleTimersRef.current.clear();
    const pluginIds = new Set(mountedTabsRef.current.map((entry) => entry.tab.pluginId));
    for (const entry of mountedTabsRef.current) {
      void closePluginTab(entry.tab.pluginId, entry.tab.tabId).catch(() => undefined);
    }
    for (const pluginId of pluginIds) {
      void destroyPluginExtensionWebviewsForPlugin(pluginId).catch(() => undefined);
    }
  }, []);

  const handleOptionsChanged = (pluginId: string, nextOptions: Record<string, unknown>) => {
    setInstalledPlugins((current) => current.map((plugin) => (
      plugin.id === pluginId ? { ...plugin, options: nextOptions } : plugin
    )));
  };

  const pluginRecordById = React.useMemo(
    () => new Map(installedPlugins.map((plugin) => [plugin.id, plugin])),
    [installedPlugins],
  );

  const optionsForTab = (entry: MountedTabEntry): Record<string, unknown> | null => {
    const record = pluginRecordById.get(entry.tab.pluginId);
    const rawOptions = record?.options ?? entry.session?.options ?? null;
    return isRecord(rawOptions) ? rawOptions : null;
  };

  const showEmpty = ready && !activeTab;
  const showLoading = !ready || (tabsLoading && registeredTabs.length === 0);

  return (
    <div className={styles.workbench}>
      {tabsError && registeredTabs.length === 0 ? (
        <div className={styles.notice} role="alert">
          {t('plugins.workbench.loadFailed', { error: tabsError })}
        </div>
      ) : null}

      <div className={styles.frames} style={{ display: activeTab ? 'flex' : 'none' }}>
        {mountedTabs.map((entry) => {
          const tabVisible = Boolean(
            route
            && keepAliveActive
            && entry.key === activeTabKey,
          );
          return (
            <KeepAliveScope key={entry.key} active={tabVisible}>
              <ExtensionTabFrame
                tab={entry.tab}
                session={entry.session}
                sessionLoading={entry.loading}
                sessionError={entry.error}
                visible={tabVisible}
                theme={bridgeTheme}
                options={optionsForTab(entry)}
                onRetrySession={() => void openTabSession(entry.tab)}
                onOptionsChanged={handleOptionsChanged}
              />
            </KeepAliveScope>
          );
        })}
      </div>

      {showLoading ? (
        <div className={styles.placeholder}>
          <Spin size="small" />
          <span>{t('plugins.pageHost.loading')}</span>
        </div>
      ) : null}

      {showEmpty && !showLoading ? (
        <div className={styles.empty}>
          <span className={styles.emptyIcon}>
            <PanelsTopLeft size={20} aria-hidden="true" />
          </span>
          <div className={styles.emptyTitle}>{t('plugins.workbench.emptyTitle')}</div>
          <p className={styles.emptyDesc}>{t('plugins.workbench.emptyDesc')}</p>
          <button
            type="button"
            className={styles.emptyButton}
            onClick={() => navigate(getPluginsPathForTab('installed'))}
          >
            {t('plugins.workbench.openPlugins')}
          </button>
        </div>
      ) : null}
    </div>
  );
};

export default PluginWorkbenchPage;
