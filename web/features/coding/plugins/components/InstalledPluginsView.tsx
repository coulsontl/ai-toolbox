import React from 'react';
import { App, Checkbox, Dropdown, Modal, Spin, Tooltip } from '@/ui';
import {
  ArrowDownAZ,
  ArrowUpAZ,
  Bot,
  CalendarPlus,
  CircleAlert,
  Combine,
  Copy,
  Download,
  FolderLock,
  Layers,
  ListChecks,
  Loader2,
  PackageCheck,
  PanelsTopLeft,
  PlugZap,
  Puzzle,
  Power,
  PowerOff,
  RefreshCw,
  Search,
  Settings2,
  ShieldCheck,
  SquareArrowOutUpRight,
  Store,
  Trash2,
  Users,
  Wrench,
  X,
} from 'lucide-react';
import { useTranslation } from 'react-i18next';
import { useRuntimeStore } from '@/stores/runtimeStore';
import { applyPublicUrl } from '@/utils/publicUrl';
import {
  listPluginMarkets,
  listPluginTools,
  reloadPlugin,
  setPluginEnabled,
  syncPluginToolsMcpServer,
  uninstallPlugin,
  updatePlugins,
  type BunRuntimeStatus,
  type InstalledPluginRecord,
  type MarketPluginListing,
  type MarketSourceRecord,
  type MiddlewareStateView,
  type PluginAccountSummary,
  type PluginKind,
  type PluginToolDto,
  type PluginToolsSummaryDto,
  type PluginUpdateItem,
  type PluginUpdateSummary,
} from '@/services';
import { copyTextToClipboard } from '@/services/clipboardApi';
import {
  setPluginAgentEnabled,
  uninstallPluginAgent,
} from '@/services/pluginAgentsApi';
import {
  formatMicroseconds,
  formatPluginError,
  getPluginKindCategory,
  getPluginPageTitle,
  getPluginSummary,
  getPluginTabTitle,
  hasExtensionCapabilities,
  hasPluginFsAccess,
  hasPluginPagePolicy,
  isAgentPluginKind,
  isExtensionPluginKind,
  isMiddlewarePluginKind,
  isPagePluginKind,
  isProviderPluginKind,
} from '../utils/pluginFormatters';
import {
  resolveInstalledPluginListing,
  resolveInstalledPluginName,
} from '../utils/installedPluginMarket';
import { GITHUB_DISCOVER_MARKET_ID, isBuiltinMarketListing } from '../utils/marketHelpers';
import { loadPluginMarketListingsShared } from '../utils/marketCache';
import { resolveManifestTaskTitle } from '../utils/taskHelpers';
import ChannelFacetedFilter, {
  type FacetedFilterOption,
} from './ChannelFacetedFilter';
import ExtensionGrantsModal from './ExtensionGrantsModal';
import PluginIcon from './PluginIcon';
import PluginMarketDetailModal from './PluginMarketDetailModal';
import PluginSearchInput from './PluginSearchInput';
import styles from './InstalledPluginsView.module.less';

type PluginFilter = 'all' | 'provider' | 'middleware' | 'page' | 'agent' | 'extension';
type SortDirection = 'asc' | 'desc';

interface InstalledPluginsViewProps {
  plugins: InstalledPluginRecord[];
  accounts: PluginAccountSummary[];
  middlewareStates: MiddlewareStateView[];
  bunStatus: BunRuntimeStatus | null;
  /** Latest known available update per plugin id, shared with the runtime view. */
  updateItems: Record<string, PluginUpdateItem>;
  checkingUpdates: boolean;
  loading: boolean;
  refreshing?: boolean;
  /** Bumped by the page refresh; re-reads the optional market index. */
  refreshKey: number;
  /** Bumped when market sources refresh (manual refresh or backend event). */
  marketRefreshKey?: number;
  onRefresh?: () => void;
  onCheckUpdates: () => Promise<PluginUpdateSummary>;
  onUpdateSummary: (summary: PluginUpdateSummary) => void;
  onDataChanged: () => Promise<void>;
  onOpenInstall: () => void;
  onBrowseMarket: () => void;
  onOpenRuntime: () => void;
  onManageAccounts: (providerId?: string) => void;
  onEditOptions: (plugin: InstalledPluginRecord) => void;
  onOpenPage: (pluginId: string, pageId?: string) => void;
  /** Opens one custom tab in the full-window workbench. */
  onOpenTab: (pluginId: string, tabId: string) => void;
  /** Opens the task config drawer for one manifest task of an enabled plugin. */
  onCreateTask?: (pluginId: string, taskId: string) => void;
}

const InstalledPluginsView: React.FC<InstalledPluginsViewProps> = ({
  plugins,
  accounts,
  middlewareStates,
  bunStatus,
  updateItems,
  checkingUpdates,
  loading,
  refreshing = false,
  refreshKey,
  marketRefreshKey = 0,
  onRefresh,
  onCheckUpdates,
  onUpdateSummary,
  onDataChanged,
  onOpenInstall,
  onBrowseMarket,
  onOpenRuntime,
  onManageAccounts,
  onEditOptions,
  onOpenPage,
  onOpenTab,
  onCreateTask,
}) => {
  const { t, i18n } = useTranslation();
  const publicUrl = useRuntimeStore((state) => state.capabilities.publicUrl);
  const { message } = App.useApp();
  const [filter, setFilter] = React.useState<PluginFilter>('all');
  const [search, setSearch] = React.useState('');
  const [sortDirection, setSortDirection] = React.useState<SortDirection>('asc');
  const [busyId, setBusyId] = React.useState<string | null>(null);
  const [updatingAll, setUpdatingAll] = React.useState(false);
  const [updatingIds, setUpdatingIds] = React.useState<Set<string>>(() => new Set());
  const [reloadingIds, setReloadingIds] = React.useState<Set<string>>(() => new Set());
  // Built-in agents are virtual rows with no package to update; keep them out
  // of the "update all" target list even if a host reports one.
  const availableUpdateItems = React.useMemo(() => {
    const builtinIds = new Set(
      plugins
        .filter((plugin) => plugin.sourceType === 'builtin')
        .map((plugin) => plugin.id),
    );
    return Object.values(updateItems).filter((item) => !builtinIds.has(item.pluginId));
  }, [plugins, updateItems]);
  const [uninstallTarget, setUninstallTarget] = React.useState<InstalledPluginRecord | null>(null);
  const [purgeData, setPurgeData] = React.useState(false);
  const [uninstallBusy, setUninstallBusy] = React.useState(false);
  const [grantsTarget, setGrantsTarget] = React.useState<InstalledPluginRecord | null>(null);
  const [toolsSummary, setToolsSummary] = React.useState<PluginToolsSummaryDto | null>(null);
  const resolvedToolsEndpoint = applyPublicUrl(toolsSummary?.endpointUrl, publicUrl);
  const [syncingTools, setSyncingTools] = React.useState(false);
  const [marketListings, setMarketListings] = React.useState<MarketPluginListing[]>([]);
  const [markets, setMarkets] = React.useState<MarketSourceRecord[]>([]);
  const [detail, setDetail] = React.useState<{
    listing: MarketPluginListing;
    marketName: string;
  } | null>(null);

  // The market index supplies the human-facing names and the detail card. It
  // is optional decoration: a failed load only degrades those extras and never
  // blocks the installed list. The page refresh bumps `refreshKey`, and market
  // refreshes bump `marketRefreshKey`, so a refreshed market source also
  // updates installed names without triggering a full provider re-probe.
  React.useEffect(() => {
    let cancelled = false;
    void (async () => {
      const [listingsResult, marketsResult] = await Promise.allSettled([
        loadPluginMarketListingsShared(),
        listPluginMarkets(),
      ]);
      if (cancelled) {
        return;
      }
      if (listingsResult.status === 'fulfilled') {
        setMarketListings(listingsResult.value);
      }
      if (marketsResult.status === 'fulfilled') {
        setMarkets(marketsResult.value);
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [refreshKey, marketRefreshKey]);

  // Built-in agents are listed with `package = "builtin:<id>"` while the
  // installed record carries the bare `<id>` as its package name, so index
  // both keys. GitHub-discovered listings carry a `github:` install spec that
  // matches the installed record's `spec`, so index that key too.
  const marketListingByKey = React.useMemo(() => {
    const byKey = new Map<string, MarketPluginListing>();
    for (const listing of marketListings) {
      const installSpec = listing.installSpec?.trim();
      if (installSpec) {
        byKey.set(installSpec, listing);
      }
      if (listing.package) {
        byKey.set(listing.package, listing);
      }
      if (listing.builtinAgentId) {
        byKey.set(listing.builtinAgentId, listing);
      }
    }
    return byKey;
  }, [marketListings]);

  const marketListingFor = React.useCallback(
    (plugin: InstalledPluginRecord) => {
      const spec = plugin.spec?.trim();
      if (spec) {
        const bySpec = marketListingByKey.get(spec);
        if (bySpec) {
          return bySpec;
        }
      }
      return plugin.packageName
        ? marketListingByKey.get(plugin.packageName)
        : undefined;
    },
    [marketListingByKey],
  );

  // Row titles, toggle/uninstall toasts and the uninstall dialog all use the
  // same resolved name so they never fall back to a bare package name.
  const installedDisplayName = React.useCallback(
    (plugin: InstalledPluginRecord) =>
      resolveInstalledPluginName(plugin, marketListingFor(plugin))
      || plugin.displayName
      || plugin.packageName
      || plugin.spec
      || '',
    [marketListingFor],
  );

  // Tools are optional decoration for this page: a failing backend command
  // (older build, host not ready) hides the strip instead of blocking the list.
  const fetchToolsSummary = React.useCallback(async (): Promise<PluginToolsSummaryDto | null> => {
    try {
      return await listPluginTools();
    } catch {
      return null;
    }
  }, []);

  // `listPluginTools` may start the Bun host, so an installed list without any
  // enabled host plugin (provider entry, hooks or host-runner tasks) skips it.
  const hasEnabledHostPlugin = React.useMemo(
    () => plugins.some((plugin) => (
      plugin.enabled
      && (
        plugin.hasProviderEntry
        || Boolean(plugin.contributions?.hasHooks)
        || (plugin.tasks ?? []).some((task) => task.runner === 'host')
      )
    )),
    [plugins],
  );

  // Every installed-list refresh — first load, manual refresh, enable/disable,
  // uninstall, update, `plugins-updated` — hands down a new `plugins` array, so
  // it doubles as the silent trigger for the tools summary.
  React.useEffect(() => {
    if (loading) {
      return;
    }
    if (!hasEnabledHostPlugin) {
      setToolsSummary(null);
      return;
    }
    let cancelled = false;
    void fetchToolsSummary().then((summary) => {
      if (!cancelled) {
        setToolsSummary(summary);
      }
    });
    return () => {
      cancelled = true;
    };
  }, [fetchToolsSummary, hasEnabledHostPlugin, loading, plugins]);

  const toolsByPlugin = React.useMemo(() => {
    const grouped = new Map<string, PluginToolDto[]>();
    for (const tool of toolsSummary?.tools ?? []) {
      for (const key of [tool.pluginId, tool.pluginSpec]) {
        if (!key) {
          continue;
        }
        const existing = grouped.get(key);
        if (existing) {
          existing.push(tool);
        } else {
          grouped.set(key, [tool]);
        }
      }
    }
    return grouped;
  }, [toolsSummary]);

  const counts = React.useMemo(() => {
    const next = {
      all: plugins.length,
      provider: 0,
      middleware: 0,
      page: 0,
      agent: 0,
      extension: 0,
    };
    for (const plugin of plugins) {
      const category = getPluginKindCategory(plugin.kind);
      if (isProviderPluginKind(category)) next.provider += 1;
      if (isMiddlewarePluginKind(category)) next.middleware += 1;
      if (isPagePluginKind(category)) next.page += 1;
      if (isAgentPluginKind(category)) next.agent += 1;
      if (hasExtensionCapabilities(plugin)) next.extension += 1;
    }
    return next;
  }, [plugins]);

  // Literal t() calls per option: the i18n scanner only sees static keys.
  const typeFilterOptions = React.useMemo<FacetedFilterOption[]>(
    () => [
      {
        value: 'provider',
        label: t('plugins.installed.filter.provider'),
        count: counts.provider,
      },
      {
        value: 'middleware',
        label: t('plugins.installed.filter.middleware'),
        count: counts.middleware,
      },
      {
        value: 'page',
        label: t('plugins.installed.filter.page'),
        count: counts.page,
      },
      {
        value: 'agent',
        label: t('plugins.installed.filter.agent'),
        count: counts.agent,
      },
      {
        value: 'extension',
        label: t('plugins.installed.filter.extension'),
        count: counts.extension,
      },
    ],
    [counts, t],
  );

  // Extensions run inside the webview / Node reader path, so an install made
  // only of them must not be told that Bun is missing.
  const needsBunRuntime = plugins.some(
    (plugin) => !isExtensionPluginKind(getPluginKindCategory(plugin.kind)),
  );

  const filteredPlugins = React.useMemo(() => {
    const needle = search.trim().toLowerCase();
    const matched = plugins.filter((plugin) => {
      const category = getPluginKindCategory(plugin.kind);
      if (filter === 'provider' && !isProviderPluginKind(category)) {
        return false;
      }
      if (filter === 'middleware' && !isMiddlewarePluginKind(category)) {
        return false;
      }
      if (filter === 'page' && !isPagePluginKind(category)) {
        return false;
      }
      if (filter === 'agent' && !isAgentPluginKind(category)) {
        return false;
      }
      if (filter === 'extension' && !hasExtensionCapabilities(plugin)) {
        return false;
      }
      if (!needle) {
        return true;
      }
      const haystack = [
        resolveInstalledPluginName(plugin, marketListingFor(plugin)),
        plugin.displayName,
        plugin.packageName,
        plugin.spec,
        ...Object.values(plugin.summary ?? {}),
      ].join(' ').toLowerCase();
      return haystack.includes(needle);
    });
    return [...matched].sort((left, right) => {
      // Disabled plugins always sink below enabled ones; name ordering applies
      // within each group so the sort-direction toggle keeps working.
      if (left.enabled !== right.enabled) {
        return left.enabled ? -1 : 1;
      }
      const leftName = resolveInstalledPluginName(left, marketListingFor(left));
      const rightName = resolveInstalledPluginName(right, marketListingFor(right));
      const order = leftName.localeCompare(rightName, i18n.language, { sensitivity: 'base' });
      return sortDirection === 'asc' ? order : -order;
    });
  }, [filter, i18n.language, marketListingFor, plugins, search, sortDirection]);

  const getMiddlewareState = (plugin: InstalledPluginRecord) =>
    middlewareStates.find((state) => state.pluginId === plugin.id);

  const getPluginTools = (plugin: InstalledPluginRecord): PluginToolDto[] =>
    toolsByPlugin.get(plugin.id) ?? toolsByPlugin.get(plugin.spec) ?? [];

  const handleCopyToolsEndpoint = async () => {
    if (!toolsSummary) {
      return;
    }
    try {
      await copyTextToClipboard(applyPublicUrl(toolsSummary.endpointUrl, useRuntimeStore.getState().capabilities.publicUrl));
      message.success(t('plugins.installed.tools.copySuccess'));
    } catch (error) {
      message.error(
        t('plugins.installed.tools.copyFailed', { error: formatPluginError(error) }),
      );
    }
  };

  const handleSyncTools = async () => {
    setSyncingTools(true);
    try {
      await syncPluginToolsMcpServer();
      message.success(t('plugins.installed.tools.syncSuccess'));
      setToolsSummary(await fetchToolsSummary());
    } catch (error) {
      message.error(
        t('plugins.installed.tools.syncFailed', { error: formatPluginError(error) }),
      );
    } finally {
      setSyncingTools(false);
    }
  };

  // Tooltip content portals to document.body, outside the --pl-* scope, so it
  // leans on the tooltip's inherited chrome rather than plugin tokens.
  const renderToolsTooltip = (tools: PluginToolDto[]) => {
    const visibleTools = tools.slice(0, 8);
    return (
      <div className={styles.toolsTooltip}>
        <ul className={styles.toolsTooltipList}>
          {visibleTools.map((tool, index) => (
            <li key={`${tool.mcpName}-${index}`} className={styles.toolsTooltipItem}>
              <code className={styles.toolsTooltipName}>{tool.mcpName}</code>
              {tool.description ? (
                <span className={styles.toolsTooltipDesc}>{tool.description}</span>
              ) : null}
            </li>
          ))}
        </ul>
        {tools.length > visibleTools.length ? (
          <span className={styles.toolsTooltipMore}>
            {t('plugins.installed.tools.moreTools', {
              count: tools.length - visibleTools.length,
            })}
          </span>
        ) : null}
      </div>
    );
  };

  const handleToggle = async (plugin: InstalledPluginRecord, enabled: boolean) => {
    setBusyId(plugin.id);
    try {
      // Built-in agents have no install row; their switch lives in the agent
      // enablement map under the bare manifest id.
      if (plugin.sourceType === 'builtin' && plugin.kind === 'agent') {
        await setPluginAgentEnabled(plugin.id.replace(/^agent:/, ''), enabled);
      } else {
        await setPluginEnabled(plugin.id, enabled);
      }
      await onDataChanged();
      message.success(
        t('plugins.installed.toggleSuccess', {
          name: installedDisplayName(plugin),
        }),
      );
    } catch (error) {
      message.error(
        t('plugins.installed.actionFailed', { error: formatPluginError(error) }),
      );
    } finally {
      setBusyId(null);
    }
  };

  const handleReload = async (plugin: InstalledPluginRecord) => {
    setReloadingIds((current) => new Set(current).add(plugin.id));
    try {
      await reloadPlugin(plugin.id);
      await onDataChanged();
      message.success(
        t('plugins.installed.reloadSuccess', {
          name: installedDisplayName(plugin),
        }),
      );
    } catch (error) {
      message.error(
        t('plugins.installed.actionFailed', { error: formatPluginError(error) }),
      );
    } finally {
      setReloadingIds((current) => {
        const next = new Set(current);
        next.delete(plugin.id);
        return next;
      });
    }
  };

  const reportCheckSummary = (summary: PluginUpdateSummary) => {
    const firstFailure = summary.items.find((item) => item.status === 'failed');
    if (summary.availableCount > 0 && summary.failedCount > 0) {
      message.warning(
        t('plugins.installed.notice.checkUpdatesPartial', {
          available: summary.availableCount,
          failed: summary.failedCount,
        }),
      );
      return;
    }
    if (summary.availableCount > 0) {
      message.info(
        t('plugins.installed.notice.updatesAvailable', { count: summary.availableCount }),
      );
      return;
    }
    if (summary.failedCount > 0) {
      message.error(
        t('plugins.installed.notice.checkUpdatesFailed', {
          error: firstFailure?.message || t('common.unknown'),
        }),
      );
      return;
    }
    message.success(t('plugins.installed.notice.upToDate'));
  };

  const reportUpdateSummary = (summary: PluginUpdateSummary, all: boolean) => {
    const firstFailure = summary.items.find((item) => item.status === 'failed');
    if (summary.updatedCount > 0 && summary.failedCount > 0) {
      message.warning(
        t('plugins.installed.notice.updatePartial', {
          updated: summary.updatedCount,
          failed: summary.failedCount,
        }),
      );
      return;
    }
    if (summary.updatedCount > 0) {
      message.success(
        t(
          all
            ? 'plugins.installed.notice.updateAllSuccess'
            : 'plugins.installed.notice.updateSuccess',
          { count: summary.updatedCount },
        ),
      );
      return;
    }
    if (summary.failedCount > 0) {
      message.error(
        t('plugins.installed.notice.updateFailed', {
          error: firstFailure?.message || t('common.unknown'),
        }),
      );
      return;
    }
    message.success(t('plugins.installed.notice.upToDate'));
  };

  const handleCheckUpdates = async () => {
    try {
      const summary = await onCheckUpdates();
      reportCheckSummary(summary);
    } catch (error) {
      message.error(
        t('plugins.installed.notice.checkUpdatesFailed', {
          error: formatPluginError(error),
        }),
      );
    }
  };

  const handleUpdate = async (plugin?: InstalledPluginRecord) => {
    const all = !plugin;
    if (all) {
      setUpdatingAll(true);
    } else {
      setUpdatingIds((current) => new Set(current).add(plugin.id));
    }
    try {
      const summary = await updatePlugins(plugin?.id);
      onUpdateSummary(summary);
      await onDataChanged();
      reportUpdateSummary(summary, all);
    } catch (error) {
      message.error(
        t('plugins.installed.notice.updateFailed', {
          error: formatPluginError(error),
        }),
      );
    } finally {
      if (all) {
        setUpdatingAll(false);
      } else {
        setUpdatingIds((current) => {
          const next = new Set(current);
          next.delete(plugin.id);
          return next;
        });
      }
    }
  };

  const openUninstallConfirm = (plugin: InstalledPluginRecord) => {
    setUninstallTarget(plugin);
    setPurgeData(false);
  };

  const closeUninstallConfirm = () => {
    if (uninstallBusy) {
      return;
    }
    setUninstallTarget(null);
    setPurgeData(false);
  };

  const handleUninstall = async () => {
    if (!uninstallTarget) {
      return;
    }
    const target = uninstallTarget;
    setUninstallBusy(true);
    try {
      // Built-in agents have no install row; uninstalling only flips their
      // installed flag, and their providers and accounts stay on disk.
      if (target.sourceType === 'builtin' && target.kind === 'agent') {
        await uninstallPluginAgent(target.id.replace(/^agent:/, ''));
      } else {
        await uninstallPlugin(target.id, { purgeData });
      }
      await onDataChanged();
      message.success(
        t('plugins.installed.uninstallSuccess', {
          name: installedDisplayName(target),
        }),
      );
      setUninstallTarget(null);
      setPurgeData(false);
    } catch (error) {
      message.error(
        t('plugins.installed.actionFailed', { error: formatPluginError(error) }),
      );
    } finally {
      setUninstallBusy(false);
    }
  };

  const kindLabel = (category: PluginKind) => {
    if (category === 'middleware') {
      return t('plugins.kind.middleware');
    }
    if (category === 'both') {
      return t('plugins.kind.both');
    }
    if (category === 'page') {
      return t('plugins.kind.page');
    }
    if (category === 'agent') {
      return t('plugins.kind.agent');
    }
    if (isExtensionPluginKind(category)) {
      return t('plugins.kind.extension');
    }
    if (category === 'unknown') {
      return t('plugins.kind.unknown');
    }
    return t('plugins.kind.provider');
  };

  const kindIcon = (category: PluginKind) => {
    if (category === 'middleware') {
      return <Layers size={12} aria-hidden="true" />;
    }
    if (category === 'both') {
      return <Combine size={12} aria-hidden="true" />;
    }
    if (category === 'page') {
      return <PanelsTopLeft size={12} aria-hidden="true" />;
    }
    if (category === 'agent') {
      return <Bot size={12} aria-hidden="true" />;
    }
    if (isExtensionPluginKind(category)) {
      return <Puzzle size={12} aria-hidden="true" />;
    }
    if (category === 'unknown') {
      return <PackageCheck size={12} aria-hidden="true" />;
    }
    return <PlugZap size={12} aria-hidden="true" />;
  };

  const sourceLabel = (sourceType: string) => {
    if (sourceType === 'builtin') return t('plugins.source.builtin');
    if (sourceType === 'github') return t('plugins.source.github');
    if (sourceType === 'git') return t('plugins.source.git');
    if (sourceType === 'local') return t('plugins.source.local');
    return t('plugins.source.npm');
  };

  // Same source resolution the market page uses: built-in agents first, then
  // the first known market name, then the community / unknown fallbacks.
  const marketNameForListing = (listing: MarketPluginListing) => {
    if (isBuiltinMarketListing(listing)) {
      return t('plugins.market.detail.builtinSource');
    }
    const marketName = listing.marketIds
      .map((marketId) => {
        if (marketId === GITHUB_DISCOVER_MARKET_ID) {
          return t('plugins.market.githubDiscoverSource');
        }
        return markets.find((market) => market.id === marketId)?.name;
      })
      .find(Boolean);
    if (marketName) {
      return marketName;
    }
    return listing.community
      ? t('plugins.market.communitySource')
      : t('plugins.market.detail.unknownSource');
  };

  // Literal t() calls per known capability: the i18n scanner only sees static
  // keys, so a template-built key would be reported as missing.
  const unsupportedCapabilityLabel = (feature: string) => {
    if (feature === 'hooks') return t('plugins.installed.capabilities.hooks');
    if (feature === 'panels') return t('plugins.installed.capabilities.panels');
    if (feature === 'actions') return t('plugins.installed.capabilities.actions');
    if (feature === 'replaces') return t('plugins.installed.capabilities.replaces');
    if (feature === 'agent') return t('plugins.installed.capabilities.agent');
    if (feature === 'privacyModels') {
      return t('plugins.installed.capabilities.privacyModels');
    }
    if (feature === 'search') return t('plugins.installed.capabilities.search');
    return feature;
  };

  const uninstallBuiltinAgent =
    uninstallTarget?.sourceType === 'builtin' && uninstallTarget?.kind === 'agent';

  if (loading && plugins.length === 0) {
    return (
      <div className={styles.loading}>
        <Spin size="small" />
        <span>{t('common.loading')}</span>
      </div>
    );
  }

  if (plugins.length === 0) {
    return (
      <div className={styles.empty}>
        <span className={styles.emptyIcon}>
          <PackageCheck size={20} aria-hidden="true" />
        </span>
        <div className={styles.emptyTitle}>{t('plugins.installed.emptyTitle')}</div>
        <p className={styles.emptyDesc}>{t('plugins.installed.emptyDesc')}</p>
        <div className={styles.emptyActions}>
          <button
            type="button"
            className={`${styles.actionButton} ${styles.actionButtonPrimary}`}
            onClick={onBrowseMarket}
          >
            <Store size={15} aria-hidden="true" />
            <span>{t('plugins.installed.browseMarket')}</span>
          </button>
          <button type="button" className={styles.actionButton} onClick={onOpenInstall}>
            <PackageCheck size={15} aria-hidden="true" />
            <span>{t('plugins.installed.manualInstall')}</span>
          </button>
          {onRefresh ? (
            <button
              type="button"
              className={styles.actionButton}
              disabled={refreshing}
              onClick={onRefresh}
            >
              <RefreshCw
                size={14}
                className={refreshing ? styles.spin : undefined}
                aria-hidden="true"
              />
              <span>{t('common.refresh')}</span>
            </button>
          ) : null}
        </div>
      </div>
    );
  }

  return (
    <div className={styles.view}>
      <div className={styles.toolbar}>
        <PluginSearchInput
          value={search}
          onChange={setSearch}
          placeholder={t('plugins.installed.searchPlaceholder')}
        />
        <div className={styles.toolbarActions}>
          <ChannelFacetedFilter
            title={t('plugins.installed.filter.type')}
            options={typeFilterOptions}
            selectedValues={filter === 'all' ? [] : [filter]}
            onChange={(nextValues) => setFilter((nextValues[0] as PluginFilter) ?? 'all')}
            singleSelect
            searchable={false}
            clearText={t('plugins.installed.clearFilters')}
          />
          {filter !== 'all' ? (
            <button
              type="button"
              className={styles.resetFilterButton}
              onClick={() => setFilter('all')}
            >
              <span>{t('common.reset')}</span>
              <X size={13} aria-hidden="true" />
            </button>
          ) : null}
          <Tooltip
            title={
              sortDirection === 'asc'
                ? t('plugins.installed.sortDesc')
                : t('plugins.installed.sortAsc')
            }
          >
            <button
              type="button"
              className={styles.iconButton}
              aria-label={
                sortDirection === 'asc'
                  ? t('plugins.installed.sortDesc')
                  : t('plugins.installed.sortAsc')
              }
              onClick={() =>
                setSortDirection((current) => (current === 'asc' ? 'desc' : 'asc'))}
            >
              {sortDirection === 'asc' ? (
                <ArrowDownAZ size={15} aria-hidden="true" />
              ) : (
                <ArrowUpAZ size={15} aria-hidden="true" />
              )}
            </button>
          </Tooltip>
          <Tooltip title={t('plugins.installed.refresh')}>
            <button
              type="button"
              className={styles.iconButton}
              aria-label={t('plugins.installed.refresh')}
              disabled={refreshing}
              onClick={onRefresh}
            >
              <RefreshCw
                size={15}
                className={refreshing ? styles.spin : undefined}
                aria-hidden="true"
              />
            </button>
          </Tooltip>
          <button
            type="button"
            className={styles.actionButton}
            disabled={checkingUpdates || refreshing || updatingAll}
            onClick={() => void handleCheckUpdates()}
          >
            <RefreshCw
              size={14}
              className={checkingUpdates ? styles.spin : undefined}
              aria-hidden="true"
            />
            <span>{t('plugins.installed.checkUpdates')}</span>
          </button>
          {availableUpdateItems.length > 1 ? (
            <button
              type="button"
              className={styles.actionButton}
              disabled={checkingUpdates || updatingAll || updatingIds.size > 0}
              onClick={() => void handleUpdate()}
            >
              {updatingAll ? (
                <Loader2 size={14} className={styles.spin} aria-hidden="true" />
              ) : (
                <Download size={14} aria-hidden="true" />
              )}
              <span>
                {t('plugins.installed.updateAll', { count: availableUpdateItems.length })}
              </span>
            </button>
          ) : null}
        </div>
      </div>

      {toolsSummary && toolsSummary.tools.length > 0 ? (
        <div className={styles.toolsBar}>
          <div className={styles.toolsBarMain}>
            <span className={styles.toolsBarTitle}>
              <Wrench size={14} aria-hidden="true" />
              <span>
                {t('plugins.installed.tools.title', { count: toolsSummary.tools.length })}
              </span>
            </span>
            {toolsSummary.mcpServerId ? (
              <span className={styles.toolsSyncedTag}>
                {t('plugins.installed.tools.synced')}
              </span>
            ) : null}
            <code className={styles.toolsEndpoint} title={resolvedToolsEndpoint}>
              {resolvedToolsEndpoint}
            </code>
            {toolsSummary.gatewayRunning ? null : (
              <span className={styles.toolsGatewayHint}>
                <CircleAlert size={11} aria-hidden="true" />
                <span>{t('plugins.installed.tools.gatewayStopped')}</span>
              </span>
            )}
          </div>
          <div className={styles.toolsBarActions}>
            <button
              type="button"
              className={styles.actionButton}
              onClick={() => void handleCopyToolsEndpoint()}
            >
              <Copy size={14} aria-hidden="true" />
              <span>{t('plugins.installed.tools.copyEndpoint')}</span>
            </button>
            <button
              type="button"
              className={styles.actionButton}
              disabled={syncingTools}
              onClick={() => void handleSyncTools()}
            >
              <RefreshCw
                size={14}
                className={syncingTools ? styles.spin : undefined}
                aria-hidden="true"
              />
              <span>
                {toolsSummary.mcpServerId
                  ? t('plugins.installed.tools.resync')
                  : t('plugins.installed.tools.sync')}
              </span>
            </button>
          </div>
        </div>
      ) : null}

      {filteredPlugins.length === 0 ? (
        <div className={styles.empty}>
          <span className={styles.emptyIcon}>
            <Search size={20} aria-hidden="true" />
          </span>
          <div className={styles.emptyTitle}>{t('plugins.installed.filteredEmpty')}</div>
          <p className={styles.emptyDesc}>{t('plugins.installed.filteredEmptyDesc')}</p>
          <div className={styles.emptyActions}>
            <button
              type="button"
              className={styles.actionButton}
              onClick={() => {
                setFilter('all');
                setSearch('');
              }}
            >
              {t('plugins.installed.clearFilters')}
            </button>
          </div>
        </div>
      ) : (
        <div className={styles.list}>
          {filteredPlugins.map((plugin) => {
            const category = getPluginKindCategory(plugin.kind);
            const middlewareState = getMiddlewareState(plugin);
            const canManageAccounts = isProviderPluginKind(category) && plugin.hasProviderEntry;
            const busy = busyId === plugin.id;
            const isBuiltin = plugin.sourceType === 'builtin';
            const isBuiltinAgent = isBuiltin && category === 'agent';
            const updateItem = isBuiltin ? undefined : updateItems[plugin.id];
            const updating = updatingIds.has(plugin.id);
            const reloading = reloadingIds.has(plugin.id);
            const openablePages = plugin.enabled ? plugin.pages ?? [] : [];
            const declaredTabs = plugin.tabs ?? [];
            const openableTabs = plugin.enabled ? declaredTabs : [];
            const creatableTasks = plugin.enabled && Array.isArray(plugin.tasks)
              ? plugin.tasks
              : [];
            const extensionCapable = hasExtensionCapabilities(plugin);
            const hasFsAccess = hasPluginFsAccess(plugin);
            const hasPagePolicy = hasPluginPagePolicy(plugin);
            const hasPermissionEntry = hasFsAccess || hasPagePolicy;
            const providerStatuses = plugin.providers.map((provider) => ({
              provider,
              signedIn: accounts.some((account) => account.provider === provider),
            }));
            const unsupportedFeatures = plugin.contributions?.unsupportedFeatures ?? [];
            const pluginTools = getPluginTools(plugin);
            const readerCount = plugin.readers?.length ?? 0;
            const hasReaderSummary = readerCount > 0;
            const trayItemCount = plugin.tray?.items?.length ?? 0;
            const showSourceTag =
              plugin.sourceType === 'builtin'
              || plugin.sourceType === 'github'
              || plugin.sourceType === 'git'
              || plugin.sourceType === 'local';
            const providerList = plugin.providers.join(
              i18n.language.startsWith('zh') ? '、' : ', ',
            );
            // Middleware and page kinds always render a status item; provider
            // kinds only do when the package declares channels. Everything else
            // falls back to the package summary so the second line is never an
            // empty div.
            const hasKindStatus =
              isMiddlewarePluginKind(category)
              || isPagePluginKind(category)
              || extensionCapable;
            const summaryFallback = providerStatuses.length > 0 || hasKindStatus
              ? ''
              : getPluginSummary(plugin.summary, i18n.language);
            const hasStatusRow =
              pluginTools.length > 0
              || providerStatuses.length > 0
              || hasKindStatus
              || hasReaderSummary
              || Boolean(summaryFallback);
            const rowCompact = !hasStatusRow && !plugin.lastError;
            // The installed record's `displayName` is often empty; the market
            // index is the authoritative source of the human-facing name.
            const marketListing = marketListingFor(plugin);
            const displayName = resolveInstalledPluginName(plugin, marketListing);
            const detailMarketName = marketListing
              ? marketNameForListing(marketListing)
              : sourceLabel(plugin.sourceType);
            const openDetail = () => {
              setDetail({
                listing: resolveInstalledPluginListing(plugin, marketListing, {
                  description: getPluginSummary(plugin.summary, i18n.language),
                  latestVersion: updateItem?.latestVersion ?? null,
                }),
                marketName: detailMarketName,
              });
            };

            return (
              <article
                key={plugin.id}
                className={`${styles.row} ${plugin.enabled ? '' : styles.rowDisabled} ${
                  rowCompact ? styles.rowCompact : ''
                }`}
                role="button"
                tabIndex={0}
                aria-label={displayName}
                onClick={openDetail}
                onKeyDown={(event) => {
                  if (event.target !== event.currentTarget) {
                    return;
                  }
                  if (event.key === 'Enter' || event.key === ' ') {
                    event.preventDefault();
                    openDetail();
                  }
                }}
              >
                <span className={styles.rowIcon}>
                  <PluginIcon icon={plugin.icon} name={displayName} />
                </span>
                <div className={styles.rowMain}>
                  <div className={styles.rowHeading}>
                    <span
                      className={`${styles.rowName} ${plugin.enabled ? '' : styles.rowNameDisabled}`}
                      title={displayName}
                    >
                      {displayName}
                    </span>
                    <span className={styles.rowVersion}>v{plugin.version || '—'}</span>
                    {plugin.enabled ? null : (
                      <span className={styles.rowDisabledTag}>
                        <PowerOff size={11} aria-hidden="true" />
                        <span>{t('plugins.installed.disabledTag')}</span>
                      </span>
                    )}
                    {unsupportedFeatures.length > 0 ? (
                      <Tooltip
                        title={(
                          <div className={styles.unsupportedTooltip}>
                            <span>{t('plugins.installed.unsupportedTooltip')}</span>
                            <ul className={styles.unsupportedFeatureList}>
                              {unsupportedFeatures.map((feature, index) => (
                                <li key={`${feature}-${index}`}>
                                  {unsupportedCapabilityLabel(feature)}
                                </li>
                              ))}
                            </ul>
                          </div>
                        )}
                      >
                        <span className={styles.unsupportedTag} tabIndex={0}>
                          <CircleAlert size={11} aria-hidden="true" />
                          <span>{t('plugins.installed.unsupportedTag')}</span>
                        </span>
                      </Tooltip>
                    ) : null}
                    {updateItem ? (
                      <span className={styles.updateBadge}>
                        {t('plugins.installed.updateAvailable', {
                          version: updateItem.latestVersion,
                        })}
                      </span>
                    ) : null}
                    {showSourceTag ? (
                      <span className={styles.rowSourceTag}>
                        {sourceLabel(plugin.sourceType)}
                      </span>
                    ) : null}
                    <span className={styles.rowKind}>
                      {kindIcon(category)}
                      <span>{kindLabel(category)}</span>
                    </span>
                    <div
                      className={styles.rowActions}
                      onClick={(event) => event.stopPropagation()}
                    >
                      {updateItem ? (
                        <button
                          type="button"
                          className={`${styles.textButton} ${styles.textButtonAccent}`}
                          disabled={updating || updatingAll}
                          onClick={() => void handleUpdate(plugin)}
                        >
                          {updating ? (
                            <Loader2 size={14} className={styles.spin} aria-hidden="true" />
                          ) : (
                            <Download size={14} aria-hidden="true" />
                          )}
                          <span>{t('plugins.installed.actions.update')}</span>
                        </button>
                      ) : plugin.sourceType === 'git' ? (
                        <button
                          type="button"
                          className={styles.textButton}
                          disabled={updating || updatingAll}
                          onClick={() => void handleUpdate(plugin)}
                        >
                          {updating ? (
                            <Loader2 size={14} className={styles.spin} aria-hidden="true" />
                          ) : (
                            <RefreshCw size={14} aria-hidden="true" />
                          )}
                          <span>{t('plugins.installed.actions.refreshSource')}</span>
                        </button>
                      ) : null}
                      {canManageAccounts ? (
                        <button
                          type="button"
                          className={styles.textButton}
                          onClick={() => onManageAccounts(
                            plugin.providers.length === 1 ? plugin.providers[0] : undefined,
                          )}
                        >
                          <Users size={14} aria-hidden="true" />
                          <span>{t('plugins.installed.actions.manageAccounts')}</span>
                        </button>
                      ) : null}
                      {openablePages.length === 1 ? (
                        <button
                          type="button"
                          className={styles.textButton}
                          onClick={() => onOpenPage(plugin.id, openablePages[0].id)}
                        >
                          <SquareArrowOutUpRight size={14} aria-hidden="true" />
                          <span>{t('plugins.installed.actions.openPage')}</span>
                        </button>
                      ) : openablePages.length > 1 ? (
                        <Dropdown
                          trigger={['click']}
                          menu={{
                            items: openablePages.map((page) => ({
                              key: page.id,
                              label: getPluginPageTitle(page, i18n.language),
                            })),
                            onClick: ({ key }) => onOpenPage(plugin.id, key),
                          }}
                        >
                          <button type="button" className={styles.textButton}>
                            <SquareArrowOutUpRight size={14} aria-hidden="true" />
                            <span>{t('plugins.installed.actions.openPage')}</span>
                          </button>
                        </Dropdown>
                      ) : null}
                      {openableTabs.length === 1 ? (
                        <button
                          type="button"
                          className={styles.textButton}
                          onClick={() => onOpenTab(plugin.id, openableTabs[0].id)}
                        >
                          <PanelsTopLeft size={14} aria-hidden="true" />
                          <span>{t('plugins.installed.actions.openWorkbench')}</span>
                        </button>
                      ) : openableTabs.length > 1 ? (
                        <Dropdown
                          trigger={['click']}
                          menu={{
                            items: openableTabs.map((tab) => ({
                              key: tab.id,
                              label: getPluginTabTitle(tab, i18n.language),
                            })),
                            onClick: ({ key }) => onOpenTab(plugin.id, key),
                          }}
                        >
                          <button type="button" className={styles.textButton}>
                            <PanelsTopLeft size={14} aria-hidden="true" />
                            <span>{t('plugins.installed.actions.openWorkbench')}</span>
                          </button>
                        </Dropdown>
                      ) : null}
                      {onCreateTask ? (
                        creatableTasks.length === 1 ? (
                          <button
                            type="button"
                            className={styles.textButton}
                            onClick={() => onCreateTask(plugin.id, creatableTasks[0].id)}
                          >
                            <CalendarPlus size={14} aria-hidden="true" />
                            <span>{t('plugins.installed.actions.newTask')}</span>
                          </button>
                        ) : creatableTasks.length > 1 ? (
                          <Dropdown
                            trigger={['click']}
                            menu={{
                              items: creatableTasks.map((task) => ({
                                key: task.id,
                                label: resolveManifestTaskTitle(task, i18n.language),
                              })),
                              onClick: ({ key }) => onCreateTask(plugin.id, key),
                            }}
                          >
                            <button type="button" className={styles.textButton}>
                              <CalendarPlus size={14} aria-hidden="true" />
                              <span>{t('plugins.installed.actions.newTask')}</span>
                            </button>
                          </Dropdown>
                        ) : null
                      ) : null}
                      {hasPermissionEntry ? (
                        <button
                          type="button"
                          className={styles.textButton}
                          onClick={() => setGrantsTarget(plugin)}
                        >
                          {hasPagePolicy ? (
                            <ShieldCheck size={14} aria-hidden="true" />
                          ) : (
                            <FolderLock size={14} aria-hidden="true" />
                          )}
                          <span>
                            {hasPagePolicy
                              ? t('plugins.installed.actions.permissions')
                              : t('plugins.installed.actions.grants')}
                          </span>
                        </button>
                      ) : null}
                      {isBuiltinAgent ? null : (
                        <button
                          type="button"
                          className={styles.textButton}
                          onClick={() => onEditOptions(plugin)}
                        >
                          <Settings2 size={14} aria-hidden="true" />
                          <span>{t('plugins.installed.actions.options')}</span>
                        </button>
                      )}
                      {isBuiltinAgent ? null : (
                        <button
                          type="button"
                          className={styles.textButton}
                          disabled={busy || reloading}
                          onClick={() => void handleReload(plugin)}
                        >
                          {reloading ? (
                            <Loader2 size={14} className={styles.spin} aria-hidden="true" />
                          ) : (
                            <RefreshCw size={14} aria-hidden="true" />
                          )}
                          <span>{t('plugins.installed.actions.reload')}</span>
                        </button>
                      )}
                      <button
                        type="button"
                        className={`${styles.textButton} ${
                          plugin.enabled ? '' : styles.textButtonAccent
                        }`}
                        disabled={busy || reloading}
                        onClick={() => void handleToggle(plugin, !plugin.enabled)}
                      >
                        {busy ? (
                          <Loader2 size={14} className={styles.spin} aria-hidden="true" />
                        ) : plugin.enabled ? (
                          <PowerOff size={14} aria-hidden="true" />
                        ) : (
                          <Power size={14} aria-hidden="true" />
                        )}
                        <span>
                          {plugin.enabled
                            ? t('plugins.installed.actions.disable')
                            : t('plugins.installed.actions.enable')}
                        </span>
                      </button>
                      <button
                        type="button"
                        className={`${styles.textButton} ${styles.textButtonDanger}`}
                        disabled={busy || reloading}
                        onClick={() => openUninstallConfirm(plugin)}
                      >
                        <Trash2 size={14} aria-hidden="true" />
                        <span>{t('plugins.installed.actions.uninstall')}</span>
                      </button>
                    </div>
                  </div>
                  {hasStatusRow ? (
                    <div className={styles.rowStatus}>
                      {pluginTools.length > 0 ? (
                        <Tooltip title={renderToolsTooltip(pluginTools)}>
                          <span className={styles.toolCountTag} tabIndex={0}>
                            {t('plugins.installed.tools.pluginCount', {
                              count: pluginTools.length,
                            })}
                          </span>
                        </Tooltip>
                      ) : null}
                      {providerStatuses.length > 0 ? (
                        <>
                          <span className={styles.rowCarries}>
                            <span className={styles.rowCarriesDot} aria-hidden="true" />
                            {t('plugins.installed.providersCarried', { providers: providerList })}
                          </span>
                          {/* Provider statuses form one flex item so the whole cluster
                              wraps to a new line instead of splitting mid-list. */}
                          <span className={styles.statusGroup}>
                            {providerStatuses.map((status) => (
                              <span key={status.provider} className={styles.statusItem}>
                                <span
                                  className={`${styles.statusDot} ${
                                    status.signedIn ? styles.statusDotOn : ''
                                  }`}
                                  aria-hidden="true"
                                />
                                <span className={styles.statusProvider}>{status.provider}</span>
                                <span className={styles.statusText}>
                                  {status.signedIn
                                    ? t('plugins.installed.providerSignedIn')
                                    : t('plugins.installed.providerSignedOut')}
                                </span>
                              </span>
                            ))}
                          </span>
                        </>
                      ) : null}
                      {isMiddlewarePluginKind(category) ? (
                        middlewareState ? (
                          <span className={styles.statusItem}>
                            {t('plugins.installed.middlewareSummary', {
                              hooks: middlewareState.hooks.length > 0
                                ? middlewareState.hooks.join(' · ')
                                : t('plugins.runtime.hooksEmpty'),
                              calls: middlewareState.calls,
                              avg: formatMicroseconds(middlewareState.avgMicros),
                            })}
                          </span>
                        ) : (
                          <span className={styles.statusItem}>
                            {t('plugins.installed.metrics.notLoaded')}
                          </span>
                        )
                      ) : null}
                      {isPagePluginKind(category) ? (
                        <span className={styles.statusItem}>
                          {t('plugins.installed.pageSummary', {
                            pages: plugin.pages?.length ?? 0,
                            permissions: plugin.permissions?.length ?? 0,
                          })}
                        </span>
                      ) : null}
                      {declaredTabs.length > 0 ? (
                        <span className={styles.statusItem}>
                          <PanelsTopLeft size={12} aria-hidden="true" />
                          {t('plugins.installed.tabsSummary', {
                            count: declaredTabs.length,
                          })}
                        </span>
                      ) : null}
                      {trayItemCount > 0 ? (
                        <span className={styles.statusItem}>
                          <ListChecks size={12} aria-hidden="true" />
                          {t('plugins.installed.traySummary', {
                            count: trayItemCount,
                          })}
                        </span>
                      ) : null}
                      {hasReaderSummary ? (
                        <span className={styles.statusItem}>
                          {t('plugins.installed.readerSummary', { count: readerCount })}
                        </span>
                      ) : null}
                      {isExtensionPluginKind(category)
                        && declaredTabs.length === 0
                        && readerCount === 0
                        && trayItemCount === 0 ? (
                          <span className={styles.statusItem}>
                            {t('plugins.installed.extensionSummary')}
                          </span>
                        ) : null}
                      {summaryFallback ? (
                        <span className={styles.statusSummary} title={summaryFallback}>
                          {summaryFallback}
                        </span>
                      ) : null}
                    </div>
                  ) : null}
                  {plugin.lastError ? (
                    <details
                      className={styles.errorDetails}
                      onClick={(event) => event.stopPropagation()}
                    >
                      <summary>{t('plugins.installed.viewError')}</summary>
                      <p>{plugin.lastError}</p>
                    </details>
                  ) : null}
                </div>
              </article>
            );
          })}
        </div>
      )}

      <div className={styles.statusBar}>
        <span className={styles.statusBarText}>
          {needsBunRuntime
            ? bunStatus?.available
              ? t('plugins.installed.bunReady', {
                version: bunStatus.version ?? bunStatus.expectedVersion,
              })
              : t('plugins.installed.bunMissing')
            : t('plugins.installed.extensionBunNotRequired')}
        </span>
        <span className={styles.statusBarActions}>
          <button type="button" className={styles.statusBarButton} onClick={onOpenRuntime}>
            {t('plugins.installed.viewRuntime')}
          </button>
          <button
            type="button"
            className={styles.statusBarButton}
            disabled={refreshing}
            onClick={onRefresh}
          >
            {t('plugins.installed.refresh')}
          </button>
        </span>
      </div>

      <Modal
        open={Boolean(uninstallTarget)}
        title={t('plugins.installed.confirmUninstallTitle')}
        width={480}
        okText={t('plugins.installed.actions.uninstall')}
        cancelText={t('common.cancel')}
        confirmLoading={uninstallBusy}
        okButtonProps={{ danger: true, disabled: uninstallBusy }}
        mask={{ closable: !uninstallBusy }}
        onOk={() => void handleUninstall()}
        onCancel={closeUninstallConfirm}
      >
        <div className={styles.uninstallBody}>
          {uninstallBuiltinAgent ? (
            <p className={styles.uninstallText}>
              {t('plugins.installed.confirmUninstallBuiltinContent', {
                name: uninstallTarget ? installedDisplayName(uninstallTarget) : '',
              })}
            </p>
          ) : (
            <p className={styles.uninstallText}>
              {t('plugins.installed.confirmUninstallContent', {
                name: uninstallTarget ? installedDisplayName(uninstallTarget) : '',
              })}
            </p>
          )}
          {uninstallBuiltinAgent ? null : (
            <Checkbox
              checked={purgeData}
              disabled={uninstallBusy}
              onChange={(event) => setPurgeData(event.target.checked)}
            >
              <span className={styles.purgeLabel}>
                {t('plugins.installed.purgeData')}
              </span>
            </Checkbox>
          )}
        </div>
      </Modal>

      <ExtensionGrantsModal
        open={Boolean(grantsTarget)}
        plugin={grantsTarget}
        onClose={() => setGrantsTarget(null)}
      />

      <PluginMarketDetailModal
        open={detail !== null}
        listing={detail?.listing ?? null}
        marketName={detail?.marketName ?? ''}
        installing={false}
        onInstall={() => {}}
        onClose={() => setDetail(null)}
      />
    </div>
  );
};

export default InstalledPluginsView;
