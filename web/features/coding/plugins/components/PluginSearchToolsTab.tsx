import React from 'react';
import {
  App,
  Checkbox,
  Drawer,
  Input,
  InputNumber,
  Select,
  Spin,
  Tooltip,
} from '@/ui';
import {
  ArrowDown,
  ArrowRight,
  ArrowUp,
  Copy,
  Download,
  FlaskConical,
  Globe,
  Loader2,
  Play,
  RefreshCw,
  Save,
  Settings2,
  Store,
  Trash2,
  X,
} from 'lucide-react';
import { useTranslation } from 'react-i18next';
import { useLocation, useNavigate } from 'react-router-dom';
import InlineNotice from '@/components/common/InlineNotice';
import { AppSwitch } from '@/components/common/AppSwitch';
import { SegmentedTabs } from '@/components/common/SegmentedTabs';
import {
  ResizableGridHeaderCell,
  useResizableColumns,
} from '@/components/common/TableColumnResize';
import {
  clearPluginSearchCache,
  getPluginSearchConfig,
  installPlugin,
  listPluginSearches,
  runPluginWebFetch,
  runPluginWebSearch,
  savePluginSearchConfig,
  syncPluginToolsMcpServer,
  type InstalledPluginRecord,
  type PluginSearchConfig,
  type PluginSearchListingView,
  type PluginSearchMode,
  type PluginSearchSourceConfig,
  type PluginSearchSourceView,
  type PluginWebFetchResponse,
  type PluginWebSearchResponse,
} from '@/services';
import { copyTextToClipboard } from '@/services/clipboardApi';
import { useRuntimeStore } from '@/stores/runtimeStore';
import { applyPublicUrl } from '@/utils/publicUrl';
import { formatPluginError } from '../utils/pluginFormatters';
import {
  buildPluginPageReturnState,
  getPluginsCustomPagePath,
  getPluginsToolTabPath,
} from '../utils/pluginNavigation';
import {
  BUILTIN_SEARCH_X_CONFIG_PAGE_ID,
  BUILTIN_SEARCH_X_SPEC,
  SEARCH_SOURCES_TABLE_COLUMN_SPECS,
  buildSearchRoutingPreview,
  buildSearchSourcesTableGridLayout,
  filterSourceOptions,
  findInstalledPluginForSource,
  getSourceCapabilities,
  hasInstalledSearchX,
  resolveSourceConfigTarget,
  shouldShowSearchXGuide,
  sourceCanSearch,
  sourceIsKeyless,
  type SearchRoutingSearchSource,
  type SearchSourcesTableColumnKey,
} from '../utils/searchToolsHelpers';
import commonStyles from './PluginToolsCenterView.module.less';
import styles from './PluginSearchToolsTab.module.less';

interface PluginSearchToolsTabProps {
  active: boolean;
  refreshKey: number;
  installedPlugins: InstalledPluginRecord[];
  onEditOptions: (pluginId: string) => void;
  /** Reloads installed records and registered pages after an inline install. */
  onPluginsChanged?: () => Promise<void> | void;
}

interface SourceRow {
  key: string;
  view: PluginSearchSourceView;
  config: PluginSearchSourceConfig;
}

type TestMode = 'search' | 'fetch';

const SEARCH_MODES: readonly PluginSearchMode[] = ['fast', 'balanced', 'full'];
const MODE_OPTIONS = SEARCH_MODES.map((mode) => ({ value: mode, label: mode }));
const DEFAULT_TEST_QUERY = 'AI Toolbox';
const SOURCE_COLUMN_WIDTHS_STORAGE_KEY = 'ai-toolbox:plugin-tools-search-sources:column-widths';

const isSearchMode = (value: string): value is PluginSearchMode =>
  value === 'fast' || value === 'balanced' || value === 'full';

const cloneConfig = (config: PluginSearchConfig): PluginSearchConfig => ({
  ...config,
  fetchOrder: [...(config.fetchOrder ?? [])],
  sources: (config.sources ?? []).map((source) => ({
    ...source,
    modes: (source.modes ?? []).filter(isSearchMode),
  })),
});

const defaultSourceConfig = (view: PluginSearchSourceView): PluginSearchSourceConfig => ({
  sourceKey: view.sourceKey,
  enabled: view.enabled,
  fallbackOnly: view.fallbackOnly,
  order: view.order,
  timeoutSecs: view.timeoutSecs,
  modes: (view.modes ?? []).filter(isSearchMode),
});

const buildSourceRows = (
  views: PluginSearchSourceView[],
  configs: PluginSearchSourceConfig[],
): SourceRow[] => {
  const configByKey = new Map(configs.map((source) => [source.sourceKey, source]));
  return views
    .map((view) => {
      const stored = configByKey.get(view.sourceKey);
      const config = stored
        ? { ...stored, modes: (stored.modes ?? []).filter(isSearchMode) }
        : defaultSourceConfig(view);
      return { key: view.sourceKey, view, config };
    })
    .sort(
      (left, right) =>
        left.config.order - right.config.order
        || left.view.name.localeCompare(right.view.name),
    );
};

const parseLines = (text: string): string[] =>
  text
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter(Boolean);

const toNumber = (value: number | string | null, fallback: number): number =>
  typeof value === 'number' && Number.isFinite(value) ? value : fallback;

const channelLabel = (sourceKey: string, views: PluginSearchSourceView[]): string => {
  const source = views.find((item) => item.sourceKey === sourceKey);
  return source ? source.name : sourceKey;
};

const PluginSearchToolsTab: React.FC<PluginSearchToolsTabProps> = ({
  active,
  refreshKey,
  installedPlugins,
  onEditOptions,
  onPluginsChanged,
}) => {
  const { t } = useTranslation();
  const { message } = App.useApp();
  const navigate = useNavigate();
  const location = useLocation();
  const publicUrl = useRuntimeStore((state) => state.capabilities.publicUrl);

  const [listing, setListing] = React.useState<PluginSearchListingView | null>(null);
  const [savedConfig, setSavedConfig] = React.useState<PluginSearchConfig | null>(null);
  const [draft, setDraft] = React.useState<PluginSearchConfig | null>(null);
  const [loading, setLoading] = React.useState(true);
  const [refreshing, setRefreshing] = React.useState(false);
  const [error, setError] = React.useState<string | null>(null);
  const [saving, setSaving] = React.useState(false);
  const [syncing, setSyncing] = React.useState(false);
  const [clearingCache, setClearingCache] = React.useState(false);
  const [installingSearchX, setInstallingSearchX] = React.useState(false);

  const [testOpen, setTestOpen] = React.useState(false);
  const [testMode, setTestMode] = React.useState<TestMode>('search');
  const [testQueries, setTestQueries] = React.useState(DEFAULT_TEST_QUERY);
  const [testUrls, setTestUrls] = React.useState('');
  const [testModeValue, setTestModeValue] = React.useState<PluginSearchMode | undefined>(undefined);
  const [testChannels, setTestChannels] = React.useState<string[]>([]);
  const [testLimit, setTestLimit] = React.useState<number | null>(null);
  const [testNoCache, setTestNoCache] = React.useState(false);
  const [testRunning, setTestRunning] = React.useState(false);
  const [testError, setTestError] = React.useState<string | null>(null);
  const [searchResponse, setSearchResponse] = React.useState<PluginWebSearchResponse | null>(null);
  const [fetchResponse, setFetchResponse] = React.useState<PluginWebFetchResponse | null>(null);
  const {
    columnWidths: sourceColumnWidths,
    resizingKey: resizingSourceColumn,
    startResize: startSourceResize,
    resetColumnWidth: resetSourceColumnWidth,
  } = useResizableColumns<SearchSourcesTableColumnKey>({
    storageKey: SOURCE_COLUMN_WIDTHS_STORAGE_KEY,
    specs: SEARCH_SOURCES_TABLE_COLUMN_SPECS,
  });
  const sourceTableGridLayout = React.useMemo(
    () => buildSearchSourcesTableGridLayout(sourceColumnWidths),
    [sourceColumnWidths],
  );
  const sourceTableGridStyle: React.CSSProperties = {
    gridTemplateColumns: sourceTableGridLayout.gridTemplateColumns,
    minWidth: sourceTableGridLayout.minWidth,
  };

  const load = React.useCallback(async (manual: boolean): Promise<boolean> => {
    if (manual) {
      setRefreshing(true);
    }
    const [listingResult, configResult] = await Promise.allSettled([
      listPluginSearches(),
      getPluginSearchConfig(),
    ]);
    let failure: unknown = null;
    if (listingResult.status === 'fulfilled') {
      setListing(listingResult.value);
    } else {
      failure = listingResult.reason;
    }
    if (configResult.status === 'fulfilled') {
      const next = cloneConfig(configResult.value);
      setSavedConfig(next);
      setDraft(cloneConfig(configResult.value));
    } else if (failure === null) {
      failure = configResult.reason;
    }
    setError(
      failure === null
        ? null
        : t('plugins.tools.search.loadFailed', { error: formatPluginError(failure) }),
    );
    setLoading(false);
    setRefreshing(false);
    return failure === null;
  }, [t]);

  React.useEffect(() => {
    void load(false);
  }, [load, refreshKey]);

  // Re-read when the tab becomes visible again; the parent also bumps
  // refreshKey on plugins-changed/plugins-updated.
  const wasActiveRef = React.useRef(active);
  React.useEffect(() => {
    if (active && !wasActiveRef.current) {
      void load(false);
    }
    wasActiveRef.current = active;
  }, [active, load]);

  const refreshListing = React.useCallback(async () => {
    try {
      setListing(await listPluginSearches());
    } catch {
      // Keep the previous snapshot; the next explicit refresh will retry.
    }
  }, []);

  const searchXInstalled = React.useMemo(
    () => hasInstalledSearchX(installedPlugins),
    [installedPlugins],
  );

  const sourceRows = React.useMemo(
    () => (listing && draft ? buildSourceRows(listing.sources, draft.sources) : []),
    [draft, listing],
  );

  const routingPreview = React.useMemo(
    () => (draft ? buildSearchRoutingPreview(sourceRows, draft) : null),
    [draft, sourceRows],
  );

  const allChannelKeys = React.useMemo(() => {
    const keys = new Set<string>();
    for (const source of listing?.sources ?? []) {
      keys.add(source.sourceKey);
    }
    for (const source of draft?.sources ?? []) {
      keys.add(source.sourceKey);
    }
    return [...keys];
  }, [draft, listing]);

  const searchChannelOptions = React.useMemo(
    () => filterSourceOptions(listing?.sources ?? [], 'search'),
    [listing],
  );

  const fetchChannelOptions = React.useMemo(
    () => filterSourceOptions(listing?.sources ?? [], 'fetch'),
    [listing],
  );

  const showSearchXGuide = Boolean(
    listing && shouldShowSearchXGuide(installedPlugins, listing.sources),
  );

  const isToolsCenterPath =
    location.pathname === '/plugins/tools'
    || location.pathname.startsWith('/plugins/tools/')
    || location.pathname === '/plugins/tab/tools'
    || location.pathname.startsWith('/plugins/tab/tools/');
  const currentToolsSearchPath = isToolsCenterPath
    ? `${location.pathname}${location.search}`
    : getPluginsToolTabPath('search');

  const openSearchXConfig = React.useCallback(() => {
    navigate(
      getPluginsCustomPagePath(BUILTIN_SEARCH_X_SPEC, BUILTIN_SEARCH_X_CONFIG_PAGE_ID),
      { state: buildPluginPageReturnState(currentToolsSearchPath, 'tools-search') },
    );
  }, [currentToolsSearchPath, navigate]);

  const resolvedEndpoint = applyPublicUrl(listing?.endpointUrl ?? '', publicUrl);
  const dirty = React.useMemo(
    () =>
      Boolean(
        draft
        && savedConfig
        && JSON.stringify(draft) !== JSON.stringify(savedConfig),
      ),
    [draft, savedConfig],
  );

  const patchDraft = (patch: Partial<PluginSearchConfig>) => {
    setDraft((current) => (current ? { ...current, ...patch } : current));
  };

  const updateSourceConfig = (
    sourceKey: string,
    patch: Partial<PluginSearchSourceConfig>,
  ) => {
    setDraft((current) => {
      if (!current) return current;
      const view = listing?.sources.find((source) => source.sourceKey === sourceKey);
      const existing = current.sources.find((source) => source.sourceKey === sourceKey)
        ?? (view ? defaultSourceConfig(view) : null);
      if (!existing) return current;
      const next = { ...existing, ...patch };
      const rest = current.sources.filter((source) => source.sourceKey !== sourceKey);
      return { ...current, sources: [...rest, next] };
    });
  };

  const toggleSourceMode = (row: SourceRow, mode: PluginSearchMode) => {
    const nextModes = row.config.modes.includes(mode)
      ? row.config.modes.filter((item) => item !== mode)
      : [...row.config.modes, mode];
    updateSourceConfig(row.key, {
      modes: SEARCH_MODES.filter((item) => nextModes.includes(item)),
    });
  };

  const handleMoveSource = (sourceKey: string, direction: -1 | 1) => {
    if (!draft || !listing) return;
    const rows = buildSourceRows(listing.sources, draft.sources);
    const index = rows.findIndex((row) => row.key === sourceKey);
    const target = index + direction;
    if (index < 0 || target < 0 || target >= rows.length) return;
    const ordered = [...rows];
    [ordered[index], ordered[target]] = [ordered[target], ordered[index]];
    const nextSources = ordered.map((row, position) => ({
      ...row.config,
      order: position,
      modes: [...row.config.modes],
    }));
    const knownKeys = new Set(nextSources.map((source) => source.sourceKey));
    const extras = draft.sources.filter((source) => !knownKeys.has(source.sourceKey));
    setDraft({ ...draft, sources: [...nextSources, ...extras] });
  };

  const handleAddFetchChannel = (channel: string | null | undefined) => {
    if (!channel || !draft || draft.fetchOrder.includes(channel)) return;
    patchDraft({ fetchOrder: [...draft.fetchOrder, channel] });
  };

  const handleMoveFetchChannel = (index: number, direction: -1 | 1) => {
    if (!draft) return;
    const target = index + direction;
    if (target < 0 || target >= draft.fetchOrder.length) return;
    const next = [...draft.fetchOrder];
    [next[index], next[target]] = [next[target], next[index]];
    patchDraft({ fetchOrder: next });
  };

  const handleRemoveFetchChannel = (channel: string) => {
    if (!draft) return;
    patchDraft({ fetchOrder: draft.fetchOrder.filter((item) => item !== channel) });
  };

  const handleDiscard = () => {
    if (!savedConfig) return;
    setDraft(cloneConfig(savedConfig));
  };

  const handleSave = async () => {
    if (!draft || saving) return;
    setSaving(true);
    try {
      const rows = buildSourceRows(listing?.sources ?? [], draft.sources);
      const knownKeys = new Set(rows.map((row) => row.key));
      const extras = draft.sources.filter((source) => !knownKeys.has(source.sourceKey));
      const payload: PluginSearchConfig = {
        ...draft,
        sources: [
          ...rows.map((row, index) => ({
            ...row.config,
            order: index,
            modes: [...row.config.modes],
          })),
          ...extras,
        ],
      };
      const saved = await savePluginSearchConfig(payload);
      const normalized = cloneConfig(saved);
      setSavedConfig(normalized);
      setDraft(cloneConfig(saved));
      message.success(t('plugins.tools.search.saved'));
      await refreshListing();
    } catch (saveError) {
      message.error(
        t('plugins.tools.search.saveFailed', { error: formatPluginError(saveError) }),
      );
    } finally {
      setSaving(false);
    }
  };

  const handleRefresh = async () => {
    const succeeded = await load(true);
    if (succeeded) {
      message.success(t('plugins.tools.search.refreshed'));
    }
  };

  const handleCopyEndpoint = async () => {
    if (!listing?.endpointUrl) return;
    try {
      await copyTextToClipboard(applyPublicUrl(
        listing.endpointUrl,
        useRuntimeStore.getState().capabilities.publicUrl,
      ));
      message.success(t('plugins.tools.search.copySuccess'));
    } catch (copyError) {
      message.error(
        t('plugins.tools.search.copyFailed', { error: formatPluginError(copyError) }),
      );
    }
  };

  const handleSyncMcp = async () => {
    if (syncing) return;
    setSyncing(true);
    try {
      await syncPluginToolsMcpServer();
      message.success(t('plugins.tools.search.syncSuccess'));
      await refreshListing();
    } catch (syncError) {
      message.error(
        t('plugins.tools.search.syncFailed', { error: formatPluginError(syncError) }),
      );
    } finally {
      setSyncing(false);
    }
  };

  const handleClearCache = async () => {
    if (clearingCache) return;
    setClearingCache(true);
    try {
      const result = await clearPluginSearchCache();
      message.success(t('plugins.tools.search.cacheCleared', { count: result.cleared }));
      await refreshListing();
    } catch (clearError) {
      message.error(
        t('plugins.tools.search.clearCacheFailed', { error: formatPluginError(clearError) }),
      );
    } finally {
      setClearingCache(false);
    }
  };

  const executeWebSearch = async (overrides?: {
    queries?: string[];
    mode?: PluginSearchMode | null;
    channels?: string[] | null;
    limit?: number | null;
    noCache?: boolean | null;
  }) => {
    const queries = overrides?.queries ?? parseLines(testQueries);
    if (queries.length === 0) {
      setTestError(t('plugins.tools.search.drawer.queryRequired'));
      return;
    }
    const mode = overrides && 'mode' in overrides
      ? (overrides.mode ?? null)
      : (testModeValue ?? null);
    const channels = overrides && 'channels' in overrides
      ? (overrides.channels ?? null)
      : (testChannels.length > 0 ? testChannels : null);
    const limit = overrides && 'limit' in overrides ? (overrides.limit ?? null) : testLimit;
    const noCache = overrides && 'noCache' in overrides
      ? (overrides.noCache ?? null)
      : testNoCache;
    setTestRunning(true);
    setTestError(null);
    setFetchResponse(null);
    try {
      setSearchResponse(await runPluginWebSearch({
        queries,
        mode,
        channels,
        limit,
        noCache,
      }));
    } catch (searchError) {
      setSearchResponse(null);
      setTestError(formatPluginError(searchError));
    } finally {
      setTestRunning(false);
    }
  };

  const executeWebFetch = async (overrides?: {
    urls?: string[];
    channels?: string[] | null;
  }) => {
    const urls = overrides?.urls ?? parseLines(testUrls);
    if (urls.length === 0) {
      setTestError(t('plugins.tools.search.drawer.urlRequired'));
      return;
    }
    const channels = overrides && 'channels' in overrides
      ? (overrides.channels ?? null)
      : (testChannels.length > 0 ? testChannels : null);
    setTestRunning(true);
    setTestError(null);
    setSearchResponse(null);
    try {
      setFetchResponse(await runPluginWebFetch({ urls, channels }));
    } catch (fetchError) {
      setFetchResponse(null);
      setTestError(formatPluginError(fetchError));
    } finally {
      setTestRunning(false);
    }
  };

  const switchTestMode = (nextMode: TestMode) => {
    setTestMode(nextMode);
    setTestError(null);
    const allowedKeys = new Set(
      (nextMode === 'search' ? searchChannelOptions : fetchChannelOptions).map(
        (option) => option.value,
      ),
    );
    setTestChannels((current) => {
      const nextChannels = current.filter((key) => allowedKeys.has(key));
      return nextChannels.length === current.length ? current : nextChannels;
    });
  };

  const handleInstallSearchX = async () => {
    if (installingSearchX) {
      return;
    }
    setInstallingSearchX(true);
    try {
      await installPlugin(BUILTIN_SEARCH_X_SPEC, null);
      // Refresh installed records and registered pages before navigating so
      // the config page route resolves immediately.
      await onPluginsChanged?.();
      message.success(t('plugins.tools.search.installSearchXSuccess'));
      openSearchXConfig();
    } catch (installError) {
      message.error(
        t('plugins.tools.search.installSearchXFailed', {
          error: formatPluginError(installError),
        }),
      );
    } finally {
      setInstallingSearchX(false);
    }
  };

  const handleOpenSourceConfig = (row: SourceRow) => {
    const record = findInstalledPluginForSource(row.view.pluginId, installedPlugins);
    const target = resolveSourceConfigTarget(record);
    if (target.kind === 'page') {
      navigate(
        getPluginsCustomPagePath(target.pluginId, target.pageId),
        { state: buildPluginPageReturnState(currentToolsSearchPath, 'tools-search') },
      );
      return;
    }
    if (target.kind === 'options') {
      onEditOptions(target.pluginId);
    }
  };

  const handleOpenTestDrawer = () => {
    setTestError(null);
    setTestOpen(true);
  };

  const handleTestSource = (row: SourceRow) => {
    setTestError(null);
    setTestModeValue(undefined);
    setTestChannels([row.key]);
    setTestLimit(null);
    setTestNoCache(true);
    if (!sourceCanSearch(row.view)) {
      // Read-only sources (for example GitHub's issue/PR/release reader) never
      // take part in web_search; open the fetch tab with the channel selected.
      setTestMode('fetch');
      setSearchResponse(null);
      setFetchResponse(null);
      setTestOpen(true);
      return;
    }
    setTestMode('search');
    setTestQueries(DEFAULT_TEST_QUERY);
    setTestOpen(true);
    void executeWebSearch({
      queries: [DEFAULT_TEST_QUERY],
      mode: null,
      channels: [row.key],
      limit: null,
      noCache: true,
    });
  };

  const handleRunDrawer = () => {
    if (testMode === 'search') {
      void executeWebSearch();
    } else {
      void executeWebFetch();
    }
  };

  const numberField = (
    label: string,
    value: number,
    onChange: (next: number) => void,
    bounds: { min?: number; max?: number; step?: number } = {},
  ) => (
    <div className={styles.fieldRow}>
      <span className={styles.fieldLabel}>{label}</span>
      <div className={styles.fieldControl}>
        <InputNumber
          aria-label={label}
          value={value}
          min={bounds.min ?? 1}
          max={bounds.max}
          step={bounds.step ?? 1}
          precision={0}
          onChange={(next) => onChange(toNumber(next, value))}
        />
      </div>
    </div>
  );

  const addableChannels = allChannelKeys.filter(
    (channel) => !(draft?.fetchOrder ?? []).includes(channel),
  );

  const renderSearchChain = (
    items: SearchRoutingSearchSource[],
    serial: boolean,
    showTimeout: boolean,
  ) => (
    <div className={styles.routingChain}>
      {items.map((item, index) => {
        const label = showTimeout
          ? t('plugins.tools.search.routingPreview.channelTimeout', {
              name: item.name,
              secs: item.effectiveTimeoutSecs,
            })
          : item.name;
        return (
          <React.Fragment key={item.sourceKey}>
            {index > 0 ? (
              serial ? (
                <ArrowRight
                  size={12}
                  className={styles.routingChainSeparator}
                  aria-hidden="true"
                />
              ) : (
                <span className={styles.routingChainSeparator} aria-hidden="true">
                  +
                </span>
              )
            ) : null}
            <span className={styles.routingChip} title={label}>
              <span className={styles.routingChipText}>{label}</span>
            </span>
          </React.Fragment>
        );
      })}
    </div>
  );

  const sourceTableHeader = (
    <div
      className={`${commonStyles.tableGrid} ${commonStyles.tableHeader}`}
      style={sourceTableGridStyle}
    >
      <ResizableGridHeaderCell
        onResizeStart={(event) => startSourceResize('source', event)}
        onReset={() => resetSourceColumnWidth('source')}
        active={resizingSourceColumn === 'source'}
        gap={10}
      >
        {t('plugins.tools.search.columnSource')}
      </ResizableGridHeaderCell>
      <ResizableGridHeaderCell
        onResizeStart={(event) => startSourceResize('capabilities', event)}
        onReset={() => resetSourceColumnWidth('capabilities')}
        active={resizingSourceColumn === 'capabilities'}
        gap={10}
      >
        {t('plugins.tools.search.columnCapabilities')}
      </ResizableGridHeaderCell>
      <ResizableGridHeaderCell
        onResizeStart={(event) => startSourceResize('modes', event)}
        onReset={() => resetSourceColumnWidth('modes')}
        active={resizingSourceColumn === 'modes'}
        gap={10}
      >
        <Tooltip title={t('plugins.tools.search.columnModesTooltip')}>
          <span className={styles.headerHelpTrigger} tabIndex={0}>
            {t('plugins.tools.search.columnModes')}
          </span>
        </Tooltip>
      </ResizableGridHeaderCell>
      <ResizableGridHeaderCell
        onResizeStart={(event) => startSourceResize('fallbackOnly', event)}
        onReset={() => resetSourceColumnWidth('fallbackOnly')}
        active={resizingSourceColumn === 'fallbackOnly'}
        gap={10}
      >
        <Tooltip title={t('plugins.tools.search.columnFallbackOnlyTooltip')}>
          <span className={styles.headerHelpTrigger} tabIndex={0}>
            {t('plugins.tools.search.columnFallbackOnly')}
          </span>
        </Tooltip>
      </ResizableGridHeaderCell>
      <ResizableGridHeaderCell
        onResizeStart={(event) => startSourceResize('order', event)}
        onReset={() => resetSourceColumnWidth('order')}
        active={resizingSourceColumn === 'order'}
        gap={10}
      >
        <Tooltip title={t('plugins.tools.search.columnOrderTooltip')}>
          <span className={styles.headerHelpTrigger} tabIndex={0}>
            {t('plugins.tools.search.columnOrder')}
          </span>
        </Tooltip>
      </ResizableGridHeaderCell>
      <ResizableGridHeaderCell
        onResizeStart={(event) => startSourceResize('timeout', event)}
        onReset={() => resetSourceColumnWidth('timeout')}
        active={resizingSourceColumn === 'timeout'}
        gap={10}
      >
        {t('plugins.tools.search.columnTimeout')}
      </ResizableGridHeaderCell>
      <ResizableGridHeaderCell
        onResizeStart={(event) => startSourceResize('enabled', event)}
        onReset={() => resetSourceColumnWidth('enabled')}
        active={resizingSourceColumn === 'enabled'}
        gap={10}
      >
        {t('plugins.tools.search.columnEnabled')}
      </ResizableGridHeaderCell>
      <ResizableGridHeaderCell
        onResizeStart={(event) => startSourceResize('actions', event)}
        onReset={() => resetSourceColumnWidth('actions')}
        active={resizingSourceColumn === 'actions'}
        placement="edge"
      >
        {t('plugins.tools.search.columnActions')}
      </ResizableGridHeaderCell>
    </div>
  );

  const searchResultPanel = searchResponse ? (
    <div className={styles.resultBlock}>
      <div className={styles.resultSummary}>
        <span>
          {t('plugins.tools.search.result.modeValue', { mode: searchResponse.mode })}
        </span>
        <span>
          {t('plugins.tools.search.result.elapsed', {
            ms: Math.round(searchResponse.elapsedMs),
          })}
        </span>
      </div>
      {searchResponse.queries.length === 0 ? (
        <div className={commonStyles.mutedText}>
          {t('plugins.tools.search.result.empty')}
        </div>
      ) : null}
      {searchResponse.queries.map((queryResult, queryIndex) => (
        <div
          key={`${queryResult.query}-${queryIndex}`}
          className={styles.queryResult}
        >
          <div className={styles.queryHeader}>
            <span className={styles.queryText}>{queryResult.query}</span>
            {queryResult.cached ? (
              <span className={`${commonStyles.tagChip} ${commonStyles.tagChipSuccess}`}>
                {t('plugins.tools.search.result.cached')}
              </span>
            ) : null}
            {queryResult.truncated ? (
              <span className={commonStyles.tagChip}>
                {t('plugins.tools.search.result.truncated', {
                  count: queryResult.omittedResults,
                })}
              </span>
            ) : null}
          </div>
          <div className={styles.queryMeta}>
            <span>
              {t('plugins.tools.search.result.channelsUsed', {
                channels: queryResult.channels.join(', ') || '—',
              })}
            </span>
            <span>
              {t('plugins.tools.search.result.elapsed', {
                ms: Math.round(queryResult.elapsedMs),
              })}
            </span>
            {Object.entries(queryResult.channelElapsedMs).map(([channel, elapsed]) => (
              <span key={channel} className={styles.channelChip}>
                {channel} · {Math.round(elapsed)}ms
              </span>
            ))}
          </div>
          {queryResult.errors.length > 0 ? (
            <InlineNotice
              type="warning"
              title={t('plugins.tools.search.result.channelErrors')}
              description={(
                <ul className={styles.errorList}>
                  {queryResult.errors.map((channelError) => (
                    <li key={channelError.channel}>
                      <code>{channelError.channel}</code>: {channelError.error}
                    </li>
                  ))}
                </ul>
              )}
            />
          ) : null}
          {queryResult.results.length === 0 ? (
            <div className={commonStyles.mutedText}>
              {t('plugins.tools.search.result.noResults')}
            </div>
          ) : (
            <ol className={styles.resultList}>
              {queryResult.results.map((item, itemIndex) => (
                <li key={`${item.url}-${itemIndex}`} className={styles.resultItem}>
                  <div className={styles.resultTitle}>{item.title || item.url}</div>
                  <div className={styles.resultUrl}>{item.url}</div>
                  {item.sources.length > 0 ? (
                    <div className={styles.resultChips}>
                      {item.sources.map((source, sourceIndex) => (
                        <span
                          key={`${source}-${sourceIndex}`}
                          className={commonStyles.tagChip}
                        >
                          {source}
                        </span>
                      ))}
                    </div>
                  ) : null}
                  {item.content ? (
                    <p className={styles.resultContent}>{item.content}</p>
                  ) : null}
                  {item.publishedAt ? (
                    <div className={styles.resultMeta}>{item.publishedAt}</div>
                  ) : null}
                </li>
              ))}
            </ol>
          )}
        </div>
      ))}
    </div>
  ) : null;

  const fetchResultPanel = fetchResponse ? (
    <div className={styles.resultBlock}>
      <div className={styles.resultSummary}>
        <span>
          {t('plugins.tools.search.result.elapsed', {
            ms: Math.round(fetchResponse.elapsedMs),
          })}
        </span>
        {fetchResponse.truncated ? (
          <span className={commonStyles.tagChip}>
            {t('plugins.tools.search.result.truncatedPages', {
              count: fetchResponse.omittedPages,
            })}
          </span>
        ) : null}
      </div>
      {fetchResponse.pages.length === 0 ? (
        <div className={commonStyles.mutedText}>
          {t('plugins.tools.search.result.noPages')}
        </div>
      ) : null}
      {fetchResponse.pages.map((page, pageIndex) => (
        <div key={`${page.url}-${pageIndex}`} className={styles.queryResult}>
          <div className={styles.queryHeader}>
            <span className={styles.queryText}>{page.title || page.url}</span>
            {page.channel ? (
              <span className={styles.channelChip}>{page.channel}</span>
            ) : null}
            {page.truncated ? (
              <span className={commonStyles.tagChip}>
                {t('plugins.tools.search.result.pageTruncated')}
              </span>
            ) : null}
          </div>
          <div className={styles.queryMeta}>
            <span className={styles.resultUrl}>{page.url}</span>
            <span>{Math.round(page.elapsedMs)}ms</span>
          </div>
          {page.error ? (
            <InlineNotice type="error" title={page.error} />
          ) : (
            <pre className={styles.pageContent}>{page.content}</pre>
          )}
        </div>
      ))}
    </div>
  ) : null;

  return (
    <div className={commonStyles.tabRoot}>
      {error ? <InlineNotice type="error" title={error} /> : null}

      {loading && !listing && !draft ? (
        <div className={commonStyles.loadingState}>
          <Spin size="small" />
          <span>{t('common.loading')}</span>
        </div>
      ) : (
        <>
          <div className={commonStyles.statusBar}>
            <div className={commonStyles.statusMain}>
              <span
                className={`${commonStyles.statusDot} ${
                  listing?.gatewayRunning
                    ? commonStyles.statusDotOk
                    : commonStyles.statusDotOff
                }`}
                aria-hidden="true"
              />
              <span className={commonStyles.statusLabel}>
                {listing?.gatewayRunning
                  ? t('plugins.tools.search.gatewayRunning')
                  : t('plugins.tools.search.gatewayStopped')}
              </span>
              {listing?.mcpSynced ? (
                <span className={commonStyles.syncedTag}>
                  {t('plugins.tools.search.mcpSynced')}
                </span>
              ) : null}
              {resolvedEndpoint ? (
                <span className={commonStyles.endpointGroup}>
                  <code className={commonStyles.endpointCode} title={resolvedEndpoint}>
                    {resolvedEndpoint}
                  </code>
                  <Tooltip title={t('plugins.tools.search.copyEndpoint')}>
                    <button
                      type="button"
                      className={commonStyles.iconButton}
                      aria-label={t('plugins.tools.search.copyEndpoint')}
                      onClick={() => void handleCopyEndpoint()}
                    >
                      <Copy size={14} aria-hidden="true" />
                    </button>
                  </Tooltip>
                </span>
              ) : null}
              <span className={commonStyles.statusCount}>
                {t('plugins.tools.search.cacheEntries', {
                  count: listing?.cacheEntries ?? 0,
                })}
              </span>
            </div>
            <div className={commonStyles.statusActions}>
              <button
                type="button"
                className={commonStyles.actionButton}
                disabled={syncing}
                onClick={() => void handleSyncMcp()}
              >
                {syncing ? (
                  <Loader2 size={14} className={commonStyles.spin} aria-hidden="true" />
                ) : (
                  <RefreshCw size={14} aria-hidden="true" />
                )}
                <span>
                  {syncing
                    ? t('plugins.tools.search.syncing')
                    : t('plugins.tools.search.syncMcp')}
                </span>
              </button>
              <button
                type="button"
                className={commonStyles.actionButton}
                onClick={handleOpenTestDrawer}
              >
                <FlaskConical size={14} aria-hidden="true" />
                <span>{t('plugins.tools.search.test')}</span>
              </button>
              <button
                type="button"
                className={commonStyles.actionButton}
                disabled={clearingCache}
                onClick={() => void handleClearCache()}
              >
                {clearingCache ? (
                  <Loader2 size={14} className={commonStyles.spin} aria-hidden="true" />
                ) : (
                  <Trash2 size={14} aria-hidden="true" />
                )}
                <span>{t('plugins.tools.search.clearCache')}</span>
              </button>
              <Tooltip title={t('common.refresh')}>
                <button
                  type="button"
                  className={commonStyles.iconButton}
                  aria-label={t('common.refresh')}
                  disabled={refreshing}
                  onClick={() => void handleRefresh()}
                >
                  <RefreshCw
                    size={15}
                    className={refreshing ? commonStyles.spin : undefined}
                    aria-hidden="true"
                  />
                </button>
              </Tooltip>
            </div>
          </div>

          {showSearchXGuide ? (
            <InlineNotice
              type="info"
              title={t('plugins.tools.search.searchXGuide')}
              action={(
                <button
                  type="button"
                  className={styles.noticeActionButton}
                  onClick={openSearchXConfig}
                >
                  <Settings2 size={13} aria-hidden="true" />
                  <span>{t('plugins.tools.search.configureSearchX')}</span>
                </button>
              )}
            />
          ) : null}

          {draft ? (
            <div className={commonStyles.sectionCard}>
              <div className={commonStyles.sectionHeader}>
                <h3 className={commonStyles.sectionTitle}>
                  {t('plugins.tools.search.sourcesTitle')}
                </h3>
                <span className={commonStyles.sectionHint}>
                  {t('plugins.tools.search.sourcesHint', { count: sourceRows.length })}
                </span>
              </div>
              {sourceRows.length === 0 ? (
                <div className={commonStyles.emptyState}>
                  <span className={commonStyles.emptyIcon}>
                    <Globe size={18} aria-hidden="true" />
                  </span>
                  <div className={commonStyles.emptyTitle}>
                    {searchXInstalled
                      ? t('plugins.tools.search.sourcesEmptyTitleInstalled')
                      : t('plugins.tools.search.sourcesEmptyTitle')}
                  </div>
                  <p className={commonStyles.emptyDesc}>
                    {searchXInstalled
                      ? t('plugins.tools.search.sourcesEmptyDescInstalled')
                      : t('plugins.tools.search.sourcesEmptyDesc')}
                  </p>
                  <div className={styles.emptyActions}>
                    {!searchXInstalled ? (
                      <button
                        type="button"
                        className={`${commonStyles.actionButton} ${commonStyles.actionButtonPrimary}`}
                        disabled={installingSearchX}
                        onClick={() => void handleInstallSearchX()}
                      >
                        {installingSearchX ? (
                          <Loader2
                            size={14}
                            className={commonStyles.spin}
                            aria-hidden="true"
                          />
                        ) : (
                          <Download size={14} aria-hidden="true" />
                        )}
                        <span>
                          {installingSearchX
                            ? t('plugins.tools.search.installingSearchX')
                            : t('plugins.tools.search.installSearchX')}
                        </span>
                      </button>
                    ) : null}
                    <button
                      type="button"
                      className={commonStyles.actionButton}
                      onClick={() => navigate('/plugins/market')}
                    >
                      <Store size={14} aria-hidden="true" />
                      <span>{t('plugins.tools.search.browseMarket')}</span>
                    </button>
                  </div>
                </div>
              ) : (
                <div className={commonStyles.tableScroll}>
                  {sourceTableHeader}
                  {sourceRows.map((row, index) => {
                    const sourceCanSearchFlag = sourceCanSearch(row.view);
                    const configRecord = findInstalledPluginForSource(
                      row.view.pluginId,
                      installedPlugins,
                    );
                    const configTarget = resolveSourceConfigTarget(configRecord);
                    const configAvailable = configTarget.kind !== 'unavailable';
                    const configTooltip = configTarget.kind === 'page'
                      ? t('plugins.tools.search.openPluginPage')
                      : configAvailable
                        ? t('plugins.tools.search.openPluginOptions')
                        : t('plugins.tools.search.openPluginOptionsUnavailable');
                    const capabilities = getSourceCapabilities(row.view);
                    return (
                      <div
                        key={row.key}
                        className={`${commonStyles.tableGrid} ${commonStyles.tableRow}`}
                        style={sourceTableGridStyle}
                      >
                        <div className={commonStyles.cellMain}>
                          <span
                            className={commonStyles.cellTitle}
                            title={row.view.name}
                          >
                            {row.view.name}
                          </span>
                          {row.view.description ? (
                            <span
                              className={commonStyles.cellSub}
                              title={row.view.description}
                            >
                              {row.view.description}
                            </span>
                          ) : null}
                          <div className={styles.sourceMetaRow}>
                            <span
                              className={`${commonStyles.cellSub} ${styles.pluginMeta}`}
                              title={`${row.view.pluginName} · ${row.view.sourceKey}`}
                            >
                              {t('plugins.tools.search.sourcePlugin', {
                                plugin: row.view.pluginName,
                              })}
                              {' · '}
                              <code>{row.view.sourceKey}</code>
                            </span>
                            {sourceIsKeyless(row.view) ? (
                              <Tooltip title={t('plugins.tools.search.noKeyHint')}>
                                <span className={styles.keylessBadge}>
                                  {t('plugins.tools.search.noKeyBadge')}
                                </span>
                              </Tooltip>
                            ) : null}
                          </div>
                        </div>
                        <div className={styles.capabilityList}>
                          {capabilities.includes('search') ? (
                            <span
                              className={`${commonStyles.tagChip} ${commonStyles.tagChipAccent}`}
                            >
                              {t('plugins.tools.search.capabilitySearch')}
                            </span>
                          ) : null}
                          {capabilities.includes('read') ? (
                            <span className={commonStyles.tagChip}>
                              {t('plugins.tools.search.capabilityRead')}
                            </span>
                          ) : null}
                          {capabilities.includes('readPriority') ? (
                            <span className={commonStyles.tagChip}>
                              {t('plugins.tools.search.capabilityReadPriority')}
                            </span>
                          ) : null}
                        </div>
                        {sourceCanSearchFlag ? (
                          <div className={styles.modeGroup}>
                            {SEARCH_MODES.map((mode) => {
                              const selected = row.config.modes.includes(mode);
                              return (
                                <button
                                  key={mode}
                                  type="button"
                                  className={`${styles.modeButton} ${
                                    selected ? styles.modeButtonActive : ''
                                  }`}
                                  aria-pressed={selected}
                                  onClick={() => toggleSourceMode(row, mode)}
                                >
                                  {mode}
                                </button>
                              );
                            })}
                          </div>
                        ) : (
                          <span className={styles.cellMuted}>
                            {t('plugins.tools.search.fetchOnlyHint')}
                          </span>
                        )}
                        {sourceCanSearchFlag ? (
                          <div className={styles.switchCell}>
                            <AppSwitch
                              size="md"
                              checked={row.config.fallbackOnly}
                              ariaLabel={t('plugins.tools.search.columnFallbackOnly')}
                              onChange={(checked) =>
                                updateSourceConfig(row.key, { fallbackOnly: checked })}
                            />
                          </div>
                        ) : (
                          <span className={styles.cellMuted}>—</span>
                        )}
                        <div className={styles.orderButtons}>
                          <Tooltip title={t('plugins.tools.search.moveUp')}>
                            <span className={styles.tooltipHost}>
                              <button
                                type="button"
                                className={styles.miniIconButton}
                                disabled={index === 0}
                                aria-label={t('plugins.tools.search.moveUp')}
                                onClick={() => handleMoveSource(row.key, -1)}
                              >
                                <ArrowUp size={14} aria-hidden="true" />
                              </button>
                            </span>
                          </Tooltip>
                          <Tooltip title={t('plugins.tools.search.moveDown')}>
                            <span className={styles.tooltipHost}>
                              <button
                                type="button"
                                className={styles.miniIconButton}
                                disabled={index === sourceRows.length - 1}
                                aria-label={t('plugins.tools.search.moveDown')}
                                onClick={() => handleMoveSource(row.key, 1)}
                              >
                                <ArrowDown size={14} aria-hidden="true" />
                              </button>
                            </span>
                          </Tooltip>
                        </div>
                        <div className={styles.timeoutInput}>
                          <InputNumber
                            aria-label={t('plugins.tools.search.columnTimeout')}
                            min={1}
                            max={300}
                            precision={0}
                            value={row.config.timeoutSecs}
                            onChange={(value) =>
                              updateSourceConfig(row.key, {
                                timeoutSecs: Math.max(
                                  1,
                                  toNumber(value, row.config.timeoutSecs),
                                ),
                              })}
                          />
                        </div>
                        <div className={styles.switchCell}>
                          <AppSwitch
                            size="md"
                            checked={row.config.enabled}
                            ariaLabel={t('plugins.tools.search.columnEnabled')}
                            onChange={(checked) =>
                              updateSourceConfig(row.key, { enabled: checked })}
                          />
                        </div>
                        <div className={styles.rowActions}>
                          <Tooltip title={configTooltip}>
                            <span className={styles.tooltipHost}>
                              <button
                                type="button"
                                className={styles.miniIconButton}
                                disabled={!configAvailable}
                                aria-label={configTooltip}
                                onClick={() => handleOpenSourceConfig(row)}
                              >
                                <Settings2 size={14} aria-hidden="true" />
                              </button>
                            </span>
                          </Tooltip>
                          <Tooltip title={t('plugins.tools.search.testSource')}>
                            <span className={styles.tooltipHost}>
                              <button
                                type="button"
                                className={styles.miniIconButton}
                                disabled={testRunning}
                                aria-label={t('plugins.tools.search.testSource')}
                                onClick={() => handleTestSource(row)}
                              >
                                <FlaskConical size={14} aria-hidden="true" />
                              </button>
                            </span>
                          </Tooltip>
                        </div>
                      </div>
                    );
                  })}
                </div>
              )}
              {sourceRows.length > 0 && routingPreview ? (
                <div className={styles.routingPreview}>
                  <div className={styles.routingPreviewHeader}>
                    <span className={styles.routingPreviewTitle}>
                      {t('plugins.tools.search.routingPreview.title')}
                    </span>
                    <span className={styles.routingPreviewHint}>
                      {t('plugins.tools.search.routingPreview.hint')}
                    </span>
                  </div>

                  <div className={styles.routingGroup}>
                    <div className={styles.routingGroupTitle}>
                      {t('plugins.tools.search.routingPreview.searchGroup')}
                    </div>
                    {routingPreview.searchModes.map((modePreview) => {
                      const hasPrimary = modePreview.primary.length > 0;
                      const hasFallback = modePreview.fallback.length > 0;
                      const isFast = modePreview.mode === 'fast';
                      return (
                        <div key={modePreview.mode} className={styles.routingRow}>
                          <span className={styles.routingModeBadge}>
                            {modePreview.mode}
                          </span>
                          {modePreview.isDefault ? (
                            <span className={styles.routingDefaultTag}>
                              {t('plugins.tools.search.routingPreview.defaultTag')}
                            </span>
                          ) : null}
                          <span className={styles.routingStrategy}>
                            {isFast
                              ? t('plugins.tools.search.routingPreview.strategyFast', {
                                  secs: modePreview.timeoutCapSecs ?? 1,
                                })
                              : t('plugins.tools.search.routingPreview.strategyParallel')}
                          </span>
                          <div className={styles.routingChainArea}>
                            {!hasPrimary && !hasFallback ? (
                              <span className={styles.routingEmpty}>
                                {t('plugins.tools.search.routingPreview.noSearchSource')}
                              </span>
                            ) : null}
                            {hasPrimary
                              ? renderSearchChain(modePreview.primary, isFast, isFast)
                              : null}
                            {!hasPrimary && hasFallback ? (
                              <span className={styles.routingFallbackInline}>
                                <span className={styles.routingFallbackLabel}>
                                  {t(
                                    'plugins.tools.search.routingPreview.fallbackOnlyPrefix',
                                  )}
                                </span>
                                {renderSearchChain(modePreview.fallback, true, isFast)}
                              </span>
                            ) : null}
                            {hasPrimary && hasFallback ? (
                              <span className={styles.routingFallback}>
                                <span className={styles.routingFallbackLabel}>
                                  {t('plugins.tools.search.routingPreview.fallbackLabel')}
                                </span>
                                {renderSearchChain(modePreview.fallback, true, isFast)}
                              </span>
                            ) : null}
                          </div>
                        </div>
                      );
                    })}
                  </div>

                  <div className={styles.routingGroup}>
                    <div className={styles.routingGroupTitle}>
                      {t('plugins.tools.search.routingPreview.fetchGroup')}
                    </div>
                    <div className={styles.routingRow}>
                      <span className={styles.routingModeBadge}>fetch</span>
                      <span className={styles.routingStrategy}>
                        {t('plugins.tools.search.routingPreview.strategyFetch')}
                      </span>
                      <div className={styles.routingChainArea}>
                        {routingPreview.fetch.length === 0 ? (
                          <span className={styles.routingEmpty}>
                            {t('plugins.tools.search.routingPreview.noFetchSource')}
                          </span>
                        ) : (
                          <div className={styles.routingChain}>
                            {routingPreview.fetch.map((item, index) => (
                              <React.Fragment key={item.sourceKey}>
                                {index > 0 ? (
                                  <ArrowRight
                                    size={12}
                                    className={styles.routingChainSeparator}
                                    aria-hidden="true"
                                  />
                                ) : null}
                                <span className={styles.routingChip} title={item.name}>
                                  <span className={styles.routingChipText}>{item.name}</span>
                                  {item.readPriority ? (
                                    <Tooltip
                                      title={t(
                                        'plugins.tools.search.routingPreview.readPriorityTooltip',
                                      )}
                                    >
                                      <span
                                        className={styles.routingPriorityTag}
                                        tabIndex={0}
                                      >
                                        {t(
                                          'plugins.tools.search.routingPreview.readPriorityTag',
                                        )}
                                      </span>
                                    </Tooltip>
                                  ) : null}
                                </span>
                              </React.Fragment>
                            ))}
                          </div>
                        )}
                      </div>
                    </div>
                  </div>
                </div>
              ) : null}
            </div>
          ) : null}

          {draft ? (
            <div className={commonStyles.sectionCard}>
              <div className={commonStyles.sectionHeader}>
                <h3 className={commonStyles.sectionTitle}>
                  {t('plugins.tools.search.settingsTitle')}
                </h3>
                <span className={commonStyles.sectionHint}>
                  {t('plugins.tools.search.settingsHint')}
                </span>
              </div>
              <div className={styles.settingsGrid}>
                <div className={styles.settingGroup}>
                  <div className={styles.groupTitle}>
                    {t('plugins.tools.search.groupRouting')}
                  </div>
                  <div className={styles.fieldRow}>
                    <span className={styles.fieldLabel}>
                      {t('plugins.tools.search.defaultMode')}
                    </span>
                    <div className={styles.fieldControl}>
                      <Select
                        aria-label={t('plugins.tools.search.defaultMode')}
                        value={draft.defaultMode}
                        options={MODE_OPTIONS}
                        onChange={(value) => {
                          if (isSearchMode(value)) {
                            patchDraft({ defaultMode: value });
                          }
                        }}
                      />
                    </div>
                  </div>
                  {numberField(
                    t('plugins.tools.search.defaultLimit'),
                    draft.defaultLimit,
                    (next) => patchDraft({ defaultLimit: Math.max(1, next) }),
                    { min: 1, max: 50 },
                  )}
                  {numberField(
                    t('plugins.tools.search.fastLimit'),
                    draft.fastLimit,
                    (next) => patchDraft({ fastLimit: Math.max(1, next) }),
                    { min: 1, max: 50 },
                  )}
                  {numberField(
                    t('plugins.tools.search.fastTimeout'),
                    draft.fastTimeoutSecs,
                    (next) => patchDraft({ fastTimeoutSecs: Math.max(1, next) }),
                    { min: 1, max: 300 },
                  )}
                </div>

                <div className={styles.settingGroup}>
                  <div className={styles.groupTitle}>
                    {t('plugins.tools.search.groupCache')}
                  </div>
                  <div className={styles.fieldRow}>
                    <span className={styles.fieldLabel}>
                      {t('plugins.tools.search.cacheEnabled')}
                    </span>
                    <div className={styles.fieldControl}>
                      <AppSwitch
                        size="md"
                        ariaLabel={t('plugins.tools.search.cacheEnabled')}
                        checked={draft.cacheEnabled}
                        onChange={(checked) => patchDraft({ cacheEnabled: checked })}
                      />
                    </div>
                  </div>
                  {numberField(
                    t('plugins.tools.search.cacheTtl'),
                    draft.cacheTtlSecs,
                    (next) => patchDraft({ cacheTtlSecs: Math.max(0, next) }),
                    { min: 0, max: 86400 },
                  )}
                  {numberField(
                    t('plugins.tools.search.cacheMaxEntries'),
                    draft.cacheMaxEntries,
                    (next) => patchDraft({ cacheMaxEntries: Math.max(1, next) }),
                    { min: 1, max: 100000 },
                  )}
                </div>

                <div className={styles.settingGroup}>
                  <div className={styles.groupTitle}>
                    {t('plugins.tools.search.groupBudget')}
                  </div>
                  {numberField(
                    t('plugins.tools.search.mcpMaxResponseChars'),
                    draft.mcpMaxResponseChars,
                    (next) => patchDraft({ mcpMaxResponseChars: Math.max(100, next) }),
                    { min: 100, step: 1000 },
                  )}
                  {numberField(
                    t('plugins.tools.search.mcpMaxContentChars'),
                    draft.mcpMaxContentChars,
                    (next) => patchDraft({ mcpMaxContentChars: Math.max(100, next) }),
                    { min: 100, step: 100 },
                  )}
                  {numberField(
                    t('plugins.tools.search.mcpMaxFetchContentChars'),
                    draft.mcpMaxFetchContentChars,
                    (next) => patchDraft({ mcpMaxFetchContentChars: Math.max(100, next) }),
                    { min: 100, step: 100 },
                  )}
                  {numberField(
                    t('plugins.tools.search.mcpMaxQueries'),
                    draft.mcpMaxQueries,
                    (next) => patchDraft({ mcpMaxQueries: Math.max(1, next) }),
                    { min: 1, max: 20 },
                  )}
                  {numberField(
                    t('plugins.tools.search.mcpDefaultLimit'),
                    draft.mcpDefaultLimit,
                    (next) => patchDraft({ mcpDefaultLimit: Math.max(1, next) }),
                    { min: 1, max: 50 },
                  )}
                </div>

                <div className={`${styles.settingGroup} ${styles.settingGroupWide}`}>
                  <div className={styles.groupTitle}>
                    {t('plugins.tools.search.groupFetchOrder')}
                  </div>
                  <div className={styles.fetchOrderEditor}>
                    {draft.fetchOrder.length === 0 ? (
                      <span className={commonStyles.mutedText}>
                        {t('plugins.tools.search.fetchOrderEmpty')}
                      </span>
                    ) : null}
                    {draft.fetchOrder.map((channel, index) => (
                      <span key={channel} className={styles.orderChip}>
                        <span className={styles.orderIndex}>{index + 1}</span>
                        <span
                          className={styles.orderChipLabel}
                          title={channel}
                        >
                          {channelLabel(channel, listing?.sources ?? [])}
                        </span>
                        <button
                          type="button"
                          className={styles.orderChipButton}
                          disabled={index === 0}
                          aria-label={t('plugins.tools.search.moveUp')}
                          onClick={() => handleMoveFetchChannel(index, -1)}
                        >
                          <ArrowUp size={12} aria-hidden="true" />
                        </button>
                        <button
                          type="button"
                          className={styles.orderChipButton}
                          disabled={index === draft.fetchOrder.length - 1}
                          aria-label={t('plugins.tools.search.moveDown')}
                          onClick={() => handleMoveFetchChannel(index, 1)}
                        >
                          <ArrowDown size={12} aria-hidden="true" />
                        </button>
                        <button
                          type="button"
                          className={styles.orderChipButton}
                          aria-label={t('plugins.tools.search.fetchOrderRemove')}
                          onClick={() => handleRemoveFetchChannel(channel)}
                        >
                          <X size={12} aria-hidden="true" />
                        </button>
                      </span>
                    ))}
                    {addableChannels.length > 0 ? (
                      <Select
                        className={styles.addChannelSelect}
                        aria-label={t('plugins.tools.search.addFetchChannel')}
                        value={null}
                        placeholder={t('plugins.tools.search.addFetchChannel')}
                        options={addableChannels.map((channel) => ({
                          value: channel,
                          label: channelLabel(channel, listing?.sources ?? []),
                        }))}
                        onChange={(value) => handleAddFetchChannel(value)}
                      />
                    ) : null}
                  </div>
                </div>
              </div>
              <div className={styles.settingsFooter}>
                {dirty ? (
                  <span className={styles.dirtyHint}>
                    {t('plugins.tools.search.dirtyHint')}
                  </span>
                ) : null}
                <button
                  type="button"
                  className={commonStyles.actionButton}
                  disabled={!dirty || saving}
                  onClick={handleDiscard}
                >
                  {t('plugins.tools.search.discard')}
                </button>
                <button
                  type="button"
                  className={`${commonStyles.actionButton} ${commonStyles.actionButtonPrimary}`}
                  disabled={!dirty || saving}
                  onClick={() => void handleSave()}
                >
                  {saving ? (
                    <Loader2 size={14} className={commonStyles.spin} aria-hidden="true" />
                  ) : (
                    <Save size={14} aria-hidden="true" />
                  )}
                  <span>
                    {saving
                      ? t('plugins.tools.search.saving')
                      : t('plugins.tools.search.save')}
                  </span>
                </button>
              </div>
            </div>
          ) : null}

          <Drawer
            open={testOpen}
            size={580}
            onClose={() => setTestOpen(false)}
            rootClassName={styles.drawerRoot}
            title={t('plugins.tools.search.drawer.title')}
          >
            <div className={styles.drawerBody}>
              <SegmentedTabs
                value={testMode}
                role="tablist"
                ariaLabel={t('plugins.tools.search.test')}
                options={[
                  { value: 'search', label: t('plugins.tools.search.drawer.tabSearch') },
                  { value: 'fetch', label: t('plugins.tools.search.drawer.tabFetch') },
                ]}
                disabled={testRunning}
                style={{ alignSelf: 'flex-start' }}
                onChange={switchTestMode}
              />

              {testMode === 'search' ? (
                <>
                  <div className={styles.drawerField}>
                    <label
                      className={styles.drawerLabel}
                      htmlFor="plugin-search-test-queries"
                    >
                      {t('plugins.tools.search.drawer.queries')}
                    </label>
                    <Input.TextArea
                      id="plugin-search-test-queries"
                      value={testQueries}
                      onChange={(event) => setTestQueries(event.target.value)}
                      autoSize={{ minRows: 2, maxRows: 5 }}
                      placeholder={t('plugins.tools.search.drawer.queriesPlaceholder')}
                    />
                  </div>
                  <div className={styles.drawerRow}>
                    <div className={styles.drawerField}>
                      <span className={styles.drawerLabel}>
                        {t('plugins.tools.search.drawer.mode')}
                      </span>
                      <Select
                        allowClear
                        aria-label={t('plugins.tools.search.drawer.mode')}
                        value={testModeValue}
                        placeholder={t('plugins.tools.search.drawer.modeDefault')}
                        options={MODE_OPTIONS}
                        onChange={(value) => {
                          if (value === undefined || value === null) {
                            setTestModeValue(undefined);
                            return;
                          }
                          if (isSearchMode(value)) {
                            setTestModeValue(value);
                          }
                        }}
                      />
                    </div>
                    <div className={styles.drawerField}>
                      <span className={styles.drawerLabel}>
                        {t('plugins.tools.search.drawer.limit')}
                      </span>
                      <InputNumber
                        aria-label={t('plugins.tools.search.drawer.limit')}
                        min={1}
                        max={50}
                        precision={0}
                        value={testLimit}
                        style={{ width: '100%' }}
                        onChange={(value) =>
                          setTestLimit(
                            typeof value === 'number' && Number.isFinite(value)
                              ? value
                              : null,
                          )}
                      />
                    </div>
                  </div>
                  <div className={styles.drawerField}>
                    <span className={styles.drawerLabel}>
                      {t('plugins.tools.search.drawer.channels')}
                    </span>
                    <Select
                      mode="multiple"
                      allowClear
                      aria-label={t('plugins.tools.search.drawer.channels')}
                      value={testChannels}
                      options={searchChannelOptions}
                      showSearch={{ optionFilterProp: 'label' }}
                      maxTagCount="responsive"
                      placeholder={t('plugins.tools.search.drawer.channelsPlaceholder')}
                      onChange={(values) => setTestChannels(values)}
                    />
                  </div>
                  <div className={styles.drawerActions}>
                    <label className={styles.checkboxInline}>
                      <Checkbox
                        checked={testNoCache}
                        onChange={(event) => setTestNoCache(event.target.checked)}
                      />
                      <span>{t('plugins.tools.search.drawer.noCache')}</span>
                    </label>
                    <button
                      type="button"
                      className={`${commonStyles.actionButton} ${commonStyles.actionButtonPrimary}`}
                      disabled={testRunning}
                      onClick={handleRunDrawer}
                    >
                      {testRunning ? (
                        <Loader2
                          size={14}
                          className={commonStyles.spin}
                          aria-hidden="true"
                        />
                      ) : (
                        <Play size={14} aria-hidden="true" />
                      )}
                      <span>
                        {testRunning
                          ? t('plugins.tools.search.drawer.running')
                          : t('plugins.tools.search.drawer.runSearch')}
                      </span>
                    </button>
                  </div>
                </>
              ) : (
                <>
                  <div className={styles.drawerField}>
                    <label
                      className={styles.drawerLabel}
                      htmlFor="plugin-search-test-urls"
                    >
                      {t('plugins.tools.search.drawer.urls')}
                    </label>
                    <Input.TextArea
                      id="plugin-search-test-urls"
                      value={testUrls}
                      onChange={(event) => setTestUrls(event.target.value)}
                      autoSize={{ minRows: 2, maxRows: 5 }}
                      placeholder={t('plugins.tools.search.drawer.urlsPlaceholder')}
                    />
                  </div>
                  <div className={styles.drawerField}>
                    <span className={styles.drawerLabel}>
                      {t('plugins.tools.search.drawer.channels')}
                    </span>
                    <Select
                      mode="multiple"
                      allowClear
                      aria-label={t('plugins.tools.search.drawer.channels')}
                      value={testChannels}
                      options={fetchChannelOptions}
                      showSearch={{ optionFilterProp: 'label' }}
                      maxTagCount="responsive"
                      placeholder={t('plugins.tools.search.drawer.channelsPlaceholder')}
                      onChange={(values) => setTestChannels(values)}
                    />
                  </div>
                  <div className={styles.drawerActions}>
                    <button
                      type="button"
                      className={`${commonStyles.actionButton} ${commonStyles.actionButtonPrimary}`}
                      disabled={testRunning}
                      onClick={handleRunDrawer}
                    >
                      {testRunning ? (
                        <Loader2
                          size={14}
                          className={commonStyles.spin}
                          aria-hidden="true"
                        />
                      ) : (
                        <Play size={14} aria-hidden="true" />
                      )}
                      <span>
                        {testRunning
                          ? t('plugins.tools.search.drawer.running')
                          : t('plugins.tools.search.drawer.runFetch')}
                      </span>
                    </button>
                  </div>
                </>
              )}

              {testError ? <InlineNotice type="error" title={testError} /> : null}
              {testMode === 'search' ? searchResultPanel : fetchResultPanel}
            </div>
          </Drawer>
        </>
      )}
    </div>
  );
};

export default PluginSearchToolsTab;
