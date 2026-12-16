import React from 'react';
import { App, Checkbox, Spin, Switch, Tooltip } from 'antd';
import {
  Boxes,
  ChevronDown,
  ChevronRight,
  ChevronsDown,
  ChevronsUp,
  CircleAlert,
  Link2,
  Pencil,
  Plus,
  Power,
  PowerOff,
  RefreshCw,
  Route,
  Send,
  Settings2,
  Trash2,
  TriangleAlert,
  Upload,
  X,
} from 'lucide-react';
import { useTranslation } from 'react-i18next';
import {
  deletePluginModelRoute,
  getPluginModelRouterSettings,
  listCustomChannels,
  listPluginAccounts,
  listPluginModelRoutes,
  MODEL_ROUTER_PLUGIN_SPEC,
  MODEL_ROUTER_PROVIDER_ID,
  setPluginModelRouteEnabled,
  type CustomChannelView,
  type ModelRouteLoadBalancerStrategy,
  type ModelRouteStickyMode,
  type PluginAccountSummary,
  type PluginModelRouteRecord,
  type PluginModelRouterSettings,
  type PluginProviderModel,
  type PluginProviderRow,
} from '@/services';
import { customChannelToProviderRow, isCustomChannelProvider } from '../utils/customChannelHelpers';
import { formatPluginError } from '../utils/pluginFormatters';
import { loadPluginProvidersShared } from '../utils/providerCache';
import {
  buildModelRouteProviderModelIds,
  buildModelRouteTableGridLayout,
  collectModelRouteProviderOptions,
  collectModelRouteTagOptions,
  countRouteChannelAvailability,
  DEFAULT_MODEL_ROUTE_COLUMN_VISIBILITY,
  filterModelRoutes,
  groupModelRoutesByFamily,
  isBuiltinModelRouteDeveloper,
  MODEL_DEVELOPER_BRAND,
  modelRouteDeveloperLabel,
  normalizeModelRouteCard,
  normalizeModelRouteColumnVisibility,
  resolveModelRouteTargetStatus,
  type ModelRouteChannelAvailability,
  type ModelRouteColumnVisibility,
  type ModelRouteOptionalColumnKey,
  type ModelRouteStatusOption,
} from '../utils/modelRouteHelpers';
import AddPluginToCliModal from './AddPluginToCliModal';
import ChannelColumnSettings, {
  type TableColumnSettingItem,
} from './ChannelColumnSettings';
import ChannelFacetedFilter, { type FacetedFilterOption } from './ChannelFacetedFilter';
import ImportChannelModelsModal from './ImportChannelModelsModal';
import ModelRouteAssociationsModal from './ModelRouteAssociationsModal';
import ModelRouteEditorModal from './ModelRouteEditorModal';
import ModelRouterSettingsModal from './ModelRouterSettingsModal';
import PluginIcon from './PluginIcon';
import PluginSearchInput from './PluginSearchInput';
import styles from './PluginModelRoutesView.module.less';

interface PluginModelRoutesViewProps {
  /** The routes tab is the active, visible management stage. */
  active: boolean;
  /** Parent refresh counter; a change re-reads routes and settings. */
  refreshKey: number;
  /** Only query the Bun host for channel lists when a provider plugin is enabled. */
  hasProviderPlugins: boolean;
  /** Signed-in accounts, used to flag channels no one has signed in to. */
  accounts: PluginAccountSummary[];
  onModelRoutesCountChange: (count: number) => void;
}

/** Stable empty list so the add-to-CLI modal's reset effect does not loop. */
const NO_ACCOUNTS: PluginAccountSummary[] = [];

const SEARCH_DEBOUNCE_MS = 150;
const COLUMN_VISIBILITY_STORAGE_KEY = 'ai-toolbox:plugin-model-routes:column-visibility';

function loadStoredColumnVisibility(): ModelRouteColumnVisibility {
  try {
    const stored = window.localStorage.getItem(COLUMN_VISIBILITY_STORAGE_KEY);
    if (!stored) {
      return { ...DEFAULT_MODEL_ROUTE_COLUMN_VISIBILITY };
    }
    return normalizeModelRouteColumnVisibility(JSON.parse(stored));
  } catch {
    return { ...DEFAULT_MODEL_ROUTE_COLUMN_VISIBILITY };
  }
}

function isValidStatusFilterOption(value: string): value is ModelRouteStatusOption {
  return value === 'enabled' || value === 'disabled';
}

const PluginModelRoutesView: React.FC<PluginModelRoutesViewProps> = ({
  active,
  refreshKey,
  hasProviderPlugins,
  accounts: initialAccounts,
  onModelRoutesCountChange,
}) => {
  const { t } = useTranslation();
  const { message, modal } = App.useApp();

  const [routes, setRoutes] = React.useState<PluginModelRouteRecord[]>([]);
  const [providers, setProviders] = React.useState<PluginProviderRow[]>([]);
  const [customChannels, setCustomChannels] = React.useState<CustomChannelView[]>([]);
  const [accounts, setAccounts] = React.useState<PluginAccountSummary[]>(initialAccounts);
  const [settings, setSettings] = React.useState<PluginModelRouterSettings | null>(null);
  const [loading, setLoading] = React.useState(true);
  const [refreshing, setRefreshing] = React.useState(false);
  // Guards route and channel state against slow earlier loads overwriting newer ones.
  const routesRequestSeqRef = React.useRef(0);
  const providersRequestSeqRef = React.useRef(0);
  const [loadError, setLoadError] = React.useState<string | null>(null);
  const [providersLoadError, setProvidersLoadError] = React.useState<string | null>(null);
  const [providersReloading, setProvidersReloading] = React.useState(false);
  const [searchInput, setSearchInput] = React.useState('');
  const [search, setSearch] = React.useState('');
  const [statusFilters, setStatusFilters] = React.useState<ModelRouteStatusOption[]>([]);
  const [providerFilter, setProviderFilter] = React.useState('');
  const [tagFilter, setTagFilter] = React.useState('');
  const [columnVisibility, setColumnVisibility] = React.useState<ModelRouteColumnVisibility>(
    () => loadStoredColumnVisibility(),
  );
  const [collapsedDevelopers, setCollapsedDevelopers] = React.useState<Set<string>>(
    () => new Set(),
  );
  const [selectedIds, setSelectedIds] = React.useState<Set<string>>(() => new Set());
  const [togglingId, setTogglingId] = React.useState<string | null>(null);
  const [batchBusy, setBatchBusy] = React.useState(false);
  const [editorOpen, setEditorOpen] = React.useState(false);
  const [editorTarget, setEditorTarget] = React.useState<PluginModelRouteRecord | null>(null);
  const [associationsOpen, setAssociationsOpen] = React.useState(false);
  const [associationsTarget, setAssociationsTarget] = React.useState<PluginModelRouteRecord | null>(
    null,
  );
  const [importOpen, setImportOpen] = React.useState(false);
  const [settingsOpen, setSettingsOpen] = React.useState(false);
  const [addToCliOpen, setAddToCliOpen] = React.useState(false);

  React.useEffect(() => {
    setAccounts(initialAccounts);
  }, [initialAccounts]);

  // One source of truth for the sidebar badge: every local mutation and every
  // reload lands in `routes`, so the count never drifts from the visible list.
  React.useEffect(() => {
    // Keep the parent's last known count while the first read is in flight.
    if (loading && routes.length === 0) {
      return;
    }
    onModelRoutesCountChange(routes.length);
  }, [loading, onModelRoutesCountChange, routes]);

  React.useEffect(() => {
    const timer = window.setTimeout(() => setSearch(searchInput.trim()), SEARCH_DEBOUNCE_MS);
    return () => window.clearTimeout(timer);
  }, [searchInput]);

  const providerNameById = React.useMemo(
    () => new Map(providers.map((provider) => [provider.id, provider.name || provider.id])),
    [providers],
  );

  const providerTagsById = React.useMemo(
    () => new Map(providers.map((provider) => [provider.id, provider.tags ?? []])),
    [providers],
  );

  const providerIdSet = React.useMemo(
    () => new Set(providers.map((provider) => provider.id)),
    [providers],
  );

  const providerModelIdsByProvider = React.useMemo(
    () => buildModelRouteProviderModelIds(providers),
    [providers],
  );

  // Only enabled accounts can serve requests; a disabled account must not make
  // an otherwise empty channel look usable in the list or the pickers.
  const accountCountByProvider = React.useMemo(() => {
    const counts: Record<string, number> = {};
    for (const account of accounts) {
      if (!account.enabled) {
        continue;
      }
      counts[account.provider] = (counts[account.provider] ?? 0) + 1;
    }
    return counts;
  }, [accounts]);

  // Total (enabled + disabled) accounts let the import picker hide channels
  // that have accounts but none of them enabled.
  const totalAccountCountByProvider = React.useMemo(() => {
    const counts: Record<string, number> = {};
    for (const account of accounts) {
      counts[account.provider] = (counts[account.provider] ?? 0) + 1;
    }
    return counts;
  }, [accounts]);

  const disabledCustomChannelIds = React.useMemo(
    () => new Set(
      customChannels.filter((channel) => !channel.enabled).map((channel) => channel.id),
    ),
    [customChannels],
  );

  // Custom channels have no sign-in accounts; an enabled channel is usable on
  // its own.
  const enabledCustomChannelIds = React.useMemo(
    () => new Set(
      customChannels.filter((channel) => channel.enabled).map((channel) => channel.id),
    ),
    [customChannels],
  );

  const channelAvailability = React.useMemo<ModelRouteChannelAvailability>(() => ({
    providerIdSet,
    disabledCustomChannelIds,
    enabledCustomChannelIds,
    enabledAccountCountByProvider: accountCountByProvider,
    providerModelIdsByProvider,
  }), [
    accountCountByProvider,
    disabledCustomChannelIds,
    enabledCustomChannelIds,
    providerIdSet,
    providerModelIdsByProvider,
  ]);

  const loadAll = React.useCallback(async (manual: boolean) => {
    if (manual) {
      setRefreshing(true);
    } else {
      setLoading(true);
    }
    const routesSeq = routesRequestSeqRef.current + 1;
    routesRequestSeqRef.current = routesSeq;
    const providersSeq = providersRequestSeqRef.current + 1;
    providersRequestSeqRef.current = providersSeq;
    // Apply routes as soon as SQLite responds so slow provider host queries
    // never delay or hide a freshly saved route list.
    const routesPromise = listPluginModelRoutes().then(
      (value) => {
        if (routesSeq === routesRequestSeqRef.current) {
          setRoutes(value);
          setLoadError(null);
        }
        return value;
      },
      (reason) => {
        if (routesSeq === routesRequestSeqRef.current) {
          setLoadError(formatPluginError(reason));
        }
        throw reason;
      },
    );
    const [
      routesResult,
      settingsResult,
      providersResult,
      customResult,
      accountsResult,
    ] = await Promise.allSettled([
      routesPromise,
      getPluginModelRouterSettings(),
      hasProviderPlugins ? loadPluginProvidersShared(manual) : Promise.resolve<PluginProviderRow[]>([]),
      listCustomChannels(),
      listPluginAccounts(),
    ]);

    const routesError = routesResult.status === 'rejected'
      ? formatPluginError(routesResult.reason)
      : null;
    if (settingsResult.status === 'fulfilled') {
      setSettings(settingsResult.value);
    }

    const providersAreLatest = providersSeq === providersRequestSeqRef.current;
    const mergedProviders: PluginProviderRow[] = [];
    const providerErrors: string[] = [];
    if (providersResult.status === 'fulfilled') {
      mergedProviders.push(...providersResult.value);
    } else if (hasProviderPlugins) {
      providerErrors.push(formatPluginError(providersResult.reason));
    }
    if (customResult.status === 'fulfilled') {
      if (providersAreLatest) {
        setCustomChannels(customResult.value);
      }
      mergedProviders.push(...customResult.value.map(customChannelToProviderRow));
    } else {
      providerErrors.push(formatPluginError(customResult.reason));
    }
    if (providersAreLatest) {
      setProviders(mergedProviders);
      setProvidersLoadError(
        providerErrors.length > 0 ? providerErrors.join(' · ') : null,
      );
    }

    if (accountsResult.status === 'fulfilled') {
      setAccounts(accountsResult.value);
    }

    if (manual) {
      if (routesError) {
        message.error(t('plugins.routes.loadFailed', { error: routesError }));
      } else if (providerErrors.length > 0) {
        message.warning(t('plugins.routes.providersLoadFailed', {
          error: providerErrors.join(' · '),
        }));
      } else {
        message.success(t('plugins.page.notice.refreshed'));
      }
      setRefreshing(false);
    } else {
      setLoading(false);
    }
  }, [hasProviderPlugins, message, t]);

  const reloadProviders = React.useCallback(async () => {
    const providersSeq = providersRequestSeqRef.current + 1;
    providersRequestSeqRef.current = providersSeq;
    setProvidersReloading(true);
    try {
      const [pluginRows, customRows, accountRows] = await Promise.allSettled([
        hasProviderPlugins ? loadPluginProvidersShared() : Promise.resolve<PluginProviderRow[]>([]),
        listCustomChannels(),
        listPluginAccounts(),
      ]);
      if (providersSeq !== providersRequestSeqRef.current) {
        return;
      }
      const mergedProviders: PluginProviderRow[] = [];
      const providerErrors: string[] = [];
      if (pluginRows.status === 'fulfilled') {
        mergedProviders.push(...pluginRows.value);
      } else {
        providerErrors.push(formatPluginError(pluginRows.reason));
      }
      if (customRows.status === 'fulfilled') {
        setCustomChannels(customRows.value);
        mergedProviders.push(...customRows.value.map(customChannelToProviderRow));
      } else {
        providerErrors.push(formatPluginError(customRows.reason));
      }
      if (accountRows.status === 'fulfilled') {
        setAccounts(accountRows.value);
      }
      setProviders(mergedProviders);
      setProvidersLoadError(
        providerErrors.length > 0 ? providerErrors.join(' · ') : null,
      );
    } finally {
      setProvidersReloading(false);
    }
  }, [hasProviderPlugins]);

  React.useEffect(() => {
    if (!active) {
      return;
    }
    void loadAll(false);
  }, [active, loadAll, refreshKey]);

  // Portal modals would stay on screen while this keep-alive stage is hidden.
  React.useEffect(() => {
    if (active) {
      return;
    }
    setEditorOpen(false);
    setAssociationsOpen(false);
    setImportOpen(false);
    setSettingsOpen(false);
    setAddToCliOpen(false);
  }, [active]);

  // A route that disappeared (deleted here or in a plugin update) must not
  // keep a stale selected flag around.
  React.useEffect(() => {
    const knownIds = new Set(routes.map((route) => route.id));
    setSelectedIds((current) => {
      let changed = false;
      const next = new Set<string>();
      for (const id of current) {
        if (knownIds.has(id)) {
          next.add(id);
        } else {
          changed = true;
        }
      }
      return changed ? next : current;
    });
  }, [routes]);

  const strategyLabel = (strategy: ModelRouteLoadBalancerStrategy): string => {
    if (strategy === 'adaptive') {
      return t('plugins.routes.strategy.adaptive');
    }
    if (strategy === 'weighted_round_robin') {
      return t('plugins.routes.strategy.weightedRoundRobin');
    }
    if (strategy === 'failover') {
      return t('plugins.routes.strategy.failover');
    }
    return t('plugins.routes.strategy.default');
  };

  const stickyLabel = (mode: ModelRouteStickyMode): string => {
    if (mode === 'disabled') {
      return t('plugins.routes.sticky.disabled');
    }
    if (mode === 'prefer_previous_channel') {
      return t('plugins.routes.sticky.preferPreviousChannel');
    }
    if (mode === 'prefer_previous_within_priority') {
      return t('plugins.routes.sticky.preferPreviousWithinPriority');
    }
    return t('plugins.routes.sticky.default');
  };

  const formatRouteStrategy = (route: PluginModelRouteRecord): {
    strategy: string;
    sticky: string;
  } => {
    const strategy = route.loadBalancerStrategy === 'default' && settings
      ? strategyLabel(settings.loadBalancerStrategy)
      : strategyLabel(route.loadBalancerStrategy);
    const sticky = route.stickyMode === 'default' && settings
      ? stickyLabel(settings.stickyMode)
      : stickyLabel(route.stickyMode);
    return { strategy, sticky };
  };

  const developerLabel = (developer: string): string =>
    modelRouteDeveloperLabel(developer, t);

  const renderDeveloperIcon = (developer: string, size: number) => {
    if (!isBuiltinModelRouteDeveloper(developer)) {
      return <PluginIcon icon="" name={developer} size={size} monochrome />;
    }
    if (developer !== 'other') {
      return <PluginIcon icon="" name={MODEL_DEVELOPER_BRAND[developer]} size={size} monochrome />;
    }
    return (
      <span className={styles.otherFamilyIcon} style={{ width: size, height: size }}>
        <Boxes size={Math.round(size * 0.56)} aria-hidden="true" />
      </span>
    );
  };

  const providerOptions = React.useMemo(
    () => collectModelRouteProviderOptions(routes, providerNameById),
    [providerNameById, routes],
  );

  const tagOptions = React.useMemo(
    () => collectModelRouteTagOptions(routes, providerTagsById),
    [providerTagsById, routes],
  );

  React.useEffect(() => {
    if (
      providerFilter
      && !providerOptions.some((option) => option.id === providerFilter)
    ) {
      setProviderFilter('');
    }
  }, [providerFilter, providerOptions]);

  React.useEffect(() => {
    if (tagFilter && !tagOptions.some((option) => option.tag === tagFilter)) {
      setTagFilter('');
    }
  }, [tagFilter, tagOptions]);

  const filteredRoutes = React.useMemo(() => filterModelRoutes(routes, {
    search,
    statuses: statusFilters,
    providerId: providerFilter || undefined,
    tag: tagFilter || undefined,
    providerNameById,
    providerTagsById,
  }), [
    providerFilter,
    providerNameById,
    providerTagsById,
    routes,
    search,
    statusFilters,
    tagFilter,
  ]);

  const groupedRoutes = React.useMemo(
    () => groupModelRoutesByFamily(filteredRoutes, providerNameById),
    [filteredRoutes, providerNameById],
  );

  const enabledRouteCount = routes.filter((route) => route.enabled).length;
  const disabledRouteCount = routes.length - enabledRouteCount;

  const statusFilterOptions = React.useMemo<FacetedFilterOption[]>(() => [
    {
      value: 'enabled',
      label: t('plugins.routes.filters.statusEnabled'),
      count: enabledRouteCount,
    },
    {
      value: 'disabled',
      label: t('plugins.routes.filters.statusDisabled'),
      count: disabledRouteCount,
    },
  ], [disabledRouteCount, enabledRouteCount, t]);

  const providerFilterOptions = React.useMemo<FacetedFilterOption[]>(
    () => providerOptions.map((option) => ({
      value: option.id,
      label: option.label,
      count: option.count,
      searchText: option.searchText,
    })),
    [providerOptions],
  );

  const tagFilterOptions = React.useMemo<FacetedFilterOption[]>(
    () => tagOptions.map(({ tag, count }) => ({ value: tag, label: tag, count })),
    [tagOptions],
  );

  const tableGridLayout = React.useMemo(
    () => buildModelRouteTableGridLayout(columnVisibility),
    [columnVisibility],
  );
  const tableGridStyle = React.useMemo<React.CSSProperties>(() => ({
    gridTemplateColumns: tableGridLayout.gridTemplateColumns,
    minWidth: tableGridLayout.minWidth,
  }), [tableGridLayout]);

  const columnSettingItems = React.useMemo<
    TableColumnSettingItem<ModelRouteOptionalColumnKey>[]
  >(() => [
    {
      key: 'modelId',
      label: t('plugins.routes.table.modelId'),
      visible: columnVisibility.modelId,
    },
    {
      key: 'strategy',
      label: t('plugins.routes.table.strategy'),
      visible: columnVisibility.strategy,
    },
    {
      key: 'associatedChannels',
      label: t('plugins.routes.table.associatedChannels'),
      visible: columnVisibility.associatedChannels,
    },
    {
      key: 'enabled',
      label: t('plugins.routes.table.enabled'),
      visible: columnVisibility.enabled,
    },
  ], [columnVisibility, t]);

  const hasActiveFilters = statusFilters.length > 0
    || providerFilter !== ''
    || tagFilter !== '';

  const handleStatusFilterChange = React.useCallback((nextValues: string[]) => {
    setStatusFilters(nextValues.filter(isValidStatusFilterOption));
  }, []);

  const handleResetFilters = () => {
    setStatusFilters([]);
    setProviderFilter('');
    setTagFilter('');
  };

  const handleColumnVisibilityChange = React.useCallback(
    (nextVisibility: ModelRouteColumnVisibility) => {
      setColumnVisibility(nextVisibility);
      try {
        window.localStorage.setItem(
          COLUMN_VISIBILITY_STORAGE_KEY,
          JSON.stringify(nextVisibility),
        );
      } catch {
        // Storage can be unavailable; the visibility still updates in memory.
      }
    },
    [],
  );

  const handleToggleColumn = React.useCallback(
    (column: ModelRouteOptionalColumnKey) => {
      handleColumnVisibilityChange({
        ...columnVisibility,
        [column]: !columnVisibility[column],
      });
    },
    [columnVisibility, handleColumnVisibilityChange],
  );

  const handleResetColumns = React.useCallback(() => {
    handleColumnVisibilityChange({ ...DEFAULT_MODEL_ROUTE_COLUMN_VISIBILITY });
  }, [handleColumnVisibilityChange]);

  const visibleDeveloperKeys = groupedRoutes.map((group) => group.developer);
  const allVisibleDevelopersCollapsed = visibleDeveloperKeys.length > 0
    && visibleDeveloperKeys.every((developer) => collapsedDevelopers.has(developer));

  const filteredRouteIds = React.useMemo(
    () => filteredRoutes.map((route) => route.id),
    [filteredRoutes],
  );
  const selectedFilteredRoutes = React.useMemo(
    () => filteredRoutes.filter((route) => selectedIds.has(route.id)),
    [filteredRoutes, selectedIds],
  );
  const allVisibleSelected = filteredRouteIds.length > 0
    && selectedFilteredRoutes.length === filteredRouteIds.length;
  const someVisibleSelected = selectedFilteredRoutes.length > 0 && !allVisibleSelected;

  const channelCountsByRoute = React.useMemo(() => {
    const counts = new Map<string, ReturnType<typeof countRouteChannelAvailability>>();
    for (const route of routes) {
      counts.set(route.id, countRouteChannelAvailability(route.targets, channelAvailability));
    }
    return counts;
  }, [channelAvailability, routes]);

  const enabledModels = React.useMemo<PluginProviderModel[]>(
    () => routes
      .filter((route) => route.enabled && route.targets.some((target) => (
        target.enabled && (providersLoadError
          ? true
          : resolveModelRouteTargetStatus(target, channelAvailability) === 'available')
      )))
      .map((route) => {
        const card = normalizeModelRouteCard(route.modelCard);
        return {
          id: route.modelId,
          name: route.displayName || route.modelId,
          npm: '@ai-sdk/openai-compatible',
          url: '',
          apiId: route.modelId,
          context: card.contextLimit ?? 0,
          input: 0,
          output: card.maxOutputTokens ?? 0,
          reasoning: card.reasoning,
          image: card.vision,
          imageSaid: true,
          inputs: card.inputModalities,
          inputsSaid: true,
          outputs: card.outputModalities,
          outputsSaid: true,
          temperature: card.temperature,
          released: '',
          variants: [],
          free: false,
          rate: 0,
          rateWas: 0,
          fast: false,
          serviceTiers: [],
          decides: false,
          searches: false,
          also: [],
        };
      }),
    [channelAvailability, providersLoadError, routes],
  );

  const importableProviders = React.useMemo(
    () => providers.filter((provider) => {
      if (disabledCustomChannelIds.has(provider.id)) {
        return false;
      }
      if (isCustomChannelProvider(provider)) {
        return true;
      }
      const totalAccountCount = totalAccountCountByProvider[provider.id] ?? 0;
      const enabledAccountCount = accountCountByProvider[provider.id] ?? 0;
      return !(totalAccountCount > 0 && enabledAccountCount === 0);
    }),
    [
      accountCountByProvider,
      disabledCustomChannelIds,
      providers,
      totalAccountCountByProvider,
    ],
  );

  const virtualProvider = React.useMemo<PluginProviderRow>(() => ({
    id: MODEL_ROUTER_PROVIDER_ID,
    spec: MODEL_ROUTER_PLUGIN_SPEC,
    name: t('plugins.routes.virtualProviderName'),
    npm: '@ai-sdk/openai-compatible',
    api: '',
    methods: [],
    single: false,
    icon: '',
    usage: false,
    checkin: false,
    calls: false,
    renews: false,
    renewLead: 0,
    rotating: false,
    options: [],
    signedIn: false,
    authType: '',
    accountId: '',
    fellBack: false,
    listError: '',
    accounts: [],
    models: enabledModels,
  }), [enabledModels, t]);

  const existingModelIds = React.useMemo(
    () => new Set(routes.map((route) => route.modelId)),
    [routes],
  );

  const toggleDeveloperCollapsed = (developer: string) => {
    setCollapsedDevelopers((current) => {
      const next = new Set(current);
      if (next.has(developer)) {
        next.delete(developer);
      } else {
        next.add(developer);
      }
      return next;
    });
  };

  const toggleAllVisibleDevelopers = () => {
    setCollapsedDevelopers((current) => {
      const next = new Set(current);
      if (allVisibleDevelopersCollapsed) {
        for (const developer of visibleDeveloperKeys) {
          next.delete(developer);
        }
      } else {
        for (const developer of visibleDeveloperKeys) {
          next.add(developer);
        }
      }
      return next;
    });
  };

  const toggleRouteSelected = (routeId: string, selected: boolean) => {
    setSelectedIds((current) => {
      const next = new Set(current);
      if (selected) {
        next.add(routeId);
      } else {
        next.delete(routeId);
      }
      return next;
    });
  };

  const handleToggleSelectAll = (checked: boolean) => {
    setSelectedIds((current) => {
      const next = new Set(current);
      for (const id of filteredRouteIds) {
        if (checked) {
          next.add(id);
        } else {
          next.delete(id);
        }
      }
      return next;
    });
  };

  const applySavedRoute = (saved: PluginModelRouteRecord) => {
    routesRequestSeqRef.current += 1;
    setRoutes((current) => {
      const exists = current.some((item) => item.id === saved.id);
      return exists
        ? current.map((item) => (item.id === saved.id ? saved : item))
        : [...current, saved];
    });
  };

  const handleToggleEnabled = async (route: PluginModelRouteRecord, enabled: boolean) => {
    setTogglingId(route.id);
    try {
      const updated = await setPluginModelRouteEnabled(route.id, enabled);
      routesRequestSeqRef.current += 1;
      setRoutes((current) => current.map((item) => (
        item.id === updated.id ? updated : item
      )));
      message.success(t('plugins.routes.toggleSuccess'));
    } catch (error) {
      message.error(
        t('plugins.routes.toggleFailed', { error: formatPluginError(error) }),
      );
    } finally {
      setTogglingId(null);
    }
  };

  const handleBatchSetEnabled = async (enabled: boolean) => {
    const ids = selectedFilteredRoutes.map((route) => route.id);
    if (ids.length === 0) {
      return;
    }
    setBatchBusy(true);
    const settled = await Promise.allSettled(
      ids.map((id) => setPluginModelRouteEnabled(id, enabled)),
    );
    const updatedById = new Map<string, PluginModelRouteRecord>();
    const failedIds = new Set<string>();
    settled.forEach((result, index) => {
      if (result.status === 'fulfilled') {
        updatedById.set(result.value.id, result.value);
      } else {
        failedIds.add(ids[index]);
      }
    });
    if (updatedById.size > 0) {
      routesRequestSeqRef.current += 1;
      setRoutes((current) => current.map(
        (route) => updatedById.get(route.id) ?? route,
      ));
    }
    setSelectedIds((current) => {
      const next = new Set(current);
      for (const id of ids) {
        next.delete(id);
      }
      for (const id of failedIds) {
        next.add(id);
      }
      return next;
    });
    setBatchBusy(false);
    if (failedIds.size > 0) {
      message.warning(t('plugins.routes.batch.partialFailed', { count: failedIds.size }));
      return;
    }
    message.success(enabled
      ? t('plugins.routes.batch.enableSuccess', { count: updatedById.size })
      : t('plugins.routes.batch.disableSuccess', { count: updatedById.size }));
  };

  const handleBatchDelete = () => {
    const ids = selectedFilteredRoutes.map((route) => route.id);
    if (ids.length === 0) {
      return;
    }
    modal.confirm({
      title: t('plugins.routes.batch.deleteConfirmTitle'),
      content: t('plugins.routes.batch.deleteConfirmContent', { count: ids.length }),
      okText: t('common.confirm'),
      cancelText: t('common.cancel'),
      okButtonProps: { danger: true },
      onOk: async () => {
        setBatchBusy(true);
        const settled = await Promise.allSettled(
          ids.map((id) => deletePluginModelRoute(id)),
        );
        const deletedIds = new Set<string>();
        const failedIds = new Set<string>();
        settled.forEach((result, index) => {
          if (result.status === 'fulfilled') {
            deletedIds.add(ids[index]);
          } else {
            failedIds.add(ids[index]);
          }
        });
        if (deletedIds.size > 0) {
          routesRequestSeqRef.current += 1;
          setRoutes((current) => current.filter((route) => !deletedIds.has(route.id)));
        }
        setSelectedIds((current) => {
          const next = new Set(current);
          for (const id of ids) {
            next.delete(id);
          }
          for (const id of failedIds) {
            next.add(id);
          }
          return next;
        });
        setBatchBusy(false);
        if (failedIds.size > 0) {
          message.warning(t('plugins.routes.batch.partialFailed', { count: failedIds.size }));
          return;
        }
        message.success(t('plugins.routes.batch.deleteSuccess', { count: deletedIds.size }));
      },
    });
  };

  const handleDelete = (route: PluginModelRouteRecord) => {
    modal.confirm({
      title: t('plugins.routes.deleteConfirmTitle'),
      content: t('plugins.routes.deleteConfirmContent', { model: route.modelId }),
      okText: t('common.confirm'),
      cancelText: t('common.cancel'),
      okButtonProps: { danger: true },
      onOk: async () => {
        try {
          await deletePluginModelRoute(route.id);
          routesRequestSeqRef.current += 1;
          setRoutes((current) => current.filter((item) => item.id !== route.id));
          message.success(t('plugins.routes.deleteSuccess'));
        } catch (error) {
          message.error(
            t('plugins.routes.deleteFailed', { error: formatPluginError(error) }),
          );
        }
      },
    });
  };

  const openCreate = () => {
    setEditorTarget(null);
    setEditorOpen(true);
  };

  const openEdit = (route: PluginModelRouteRecord) => {
    setEditorTarget(route);
    setEditorOpen(true);
  };

  const closeEditor = () => {
    setEditorOpen(false);
    setEditorTarget(null);
  };

  const openAssociations = (route: PluginModelRouteRecord) => {
    setAssociationsTarget(route);
    setAssociationsOpen(true);
    // The picker is the first place a newly installed channel must appear.
    // Refresh while it opens so no page-level refresh is required.
    void reloadProviders();
  };

  const closeAssociations = () => {
    setAssociationsOpen(false);
    setAssociationsTarget(null);
  };

  const renderRouteRow = (route: PluginModelRouteRecord) => {
    const displayName = route.displayName.trim() || route.modelId;
    const { strategy: strategyText, sticky: stickyText } = formatRouteStrategy(route);
    const enabledTargetCount = route.targets.filter((target) => target.enabled).length;
    const { availableCount, unavailableChannelCount } = channelCountsByRoute.get(route.id) ?? {
      availableCount: 0,
      unavailableChannelCount: 0,
    };
    let channelsTooltip: string;
    if (providersLoadError) {
      channelsTooltip = t('plugins.routes.providersUnavailable');
    } else if (unavailableChannelCount > 0) {
      channelsTooltip = availableCount > 0
        ? t('plugins.routes.links.channelsTooltipUnavailable', {
          count: availableCount,
          unavailable: unavailableChannelCount,
        })
        : t('plugins.routes.links.channelsNoneUnavailable', {
          unavailable: unavailableChannelCount,
        });
    } else {
      channelsTooltip = availableCount === 0
        ? t('plugins.routes.links.channelsNone')
        : t('plugins.routes.links.channelsTooltip', { count: availableCount });
    }
    const associationTooltip = `${channelsTooltip} · ${
      t('plugins.routes.channels.countTooltip', {
        enabled: enabledTargetCount,
        total: route.targets.length,
      })
    }`;

    return (
      <div key={route.id} className={styles.routeItem}>
        <div className={styles.routeRow} style={tableGridStyle}>
          <div className={styles.selectCell}>
            <Checkbox
              checked={selectedIds.has(route.id)}
              aria-label={t('plugins.routes.selectRow', { model: route.modelId })}
              onChange={(event) => toggleRouteSelected(route.id, event.target.checked)}
            />
          </div>
          <div className={styles.nameCell}>
            <span className={styles.modelName} title={displayName}>
              {displayName}
            </span>
          </div>
          {columnVisibility.modelId ? (
            <div className={styles.modelIdCell}>
              <code className={styles.modelId} title={route.modelId}>{route.modelId}</code>
            </div>
          ) : null}
          {columnVisibility.strategy ? (
            <div className={styles.strategyCell}>
              <span className={styles.strategyName} title={strategyText}>{strategyText}</span>
              <span className={styles.strategyMeta} title={stickyText}>{stickyText}</span>
            </div>
          ) : null}
          {columnVisibility.associatedChannels ? (
            <div className={styles.associatedCell}>
              <Tooltip title={associationTooltip}>
                <button
                  type="button"
                  className={styles.channelPill}
                  aria-label={`${t('plugins.routes.links.channels')}: ${
                    providersLoadError ? '—' : availableCount
                  }`}
                  onClick={() => openAssociations(route)}
                >
                  <Link2 size={13} className={styles.channelPillIcon} aria-hidden="true" />
                  <span>{providersLoadError ? '—' : availableCount}</span>
                </button>
              </Tooltip>
            </div>
          ) : null}
          {columnVisibility.enabled ? (
            <div className={styles.enabledCell}>
              <Switch
                size="small"
                checked={route.enabled}
                loading={togglingId === route.id}
                aria-label={route.enabled ? t('plugins.routes.enabled') : t('plugins.routes.disabled')}
                onChange={(checked) => void handleToggleEnabled(route, checked)}
              />
            </div>
          ) : null}
          <div className={styles.actionsCell}>
            <Tooltip title={t('plugins.routes.edit')}>
              <button
                type="button"
                className={styles.rowIconButton}
                aria-label={t('plugins.routes.edit')}
                onClick={() => openEdit(route)}
              >
                <Pencil size={14} />
              </button>
            </Tooltip>
            <Tooltip title={t('plugins.routes.delete')}>
              <button
                type="button"
                className={`${styles.rowIconButton} ${styles.rowIconButtonDanger}`}
                aria-label={t('plugins.routes.delete')}
                onClick={() => handleDelete(route)}
              >
                <Trash2 size={14} />
              </button>
            </Tooltip>
          </div>
        </div>
      </div>
    );
  };

  return (
    <div className={styles.view}>
      <div className={styles.pageHeader}>
        <div className={styles.pageHeading}>
          <h2 className={styles.pageTitle}>{t('plugins.routes.title')}</h2>
          <p className={styles.pageSubtitle}>{t('plugins.routes.subtitle')}</p>
        </div>
        <div className={styles.headerActions}>
          <Tooltip
            title={enabledModels.length === 0 ? t('plugins.routes.addToCliDisabled') : undefined}
          >
            <span className={styles.tooltipHost}>
              <button
                type="button"
                className={styles.actionButton}
                disabled={enabledModels.length === 0}
                onClick={() => setAddToCliOpen(true)}
              >
                <Send size={15} aria-hidden="true" />
                <span>{t('plugins.routes.addToCli')}</span>
              </button>
            </span>
          </Tooltip>
          <button
            type="button"
            className={styles.actionButton}
            onClick={() => setSettingsOpen(true)}
          >
            <Settings2 size={15} aria-hidden="true" />
            <span>{t('plugins.routes.settingsAction')}</span>
          </button>
          <button
            type="button"
            className={styles.actionButton}
            onClick={() => setImportOpen(true)}
          >
            <Upload size={15} aria-hidden="true" />
            <span>{t('plugins.routes.importAction')}</span>
          </button>
          <button
            type="button"
            className={`${styles.actionButton} ${styles.actionButtonPrimary}`}
            onClick={openCreate}
          >
            <Plus size={15} aria-hidden="true" />
            <span>{t('plugins.routes.add')}</span>
          </button>
          <Tooltip title={t('common.refresh')}>
            <button
              type="button"
              className={styles.iconButton}
              aria-label={t('common.refresh')}
              disabled={refreshing}
              onClick={() => void loadAll(true)}
            >
              <RefreshCw
                size={15}
                className={refreshing ? styles.spin : undefined}
                aria-hidden="true"
              />
            </button>
          </Tooltip>
        </div>
      </div>

      <div className={styles.filterBar}>
        <PluginSearchInput
          value={searchInput}
          onChange={setSearchInput}
          placeholder={t('plugins.routes.searchPlaceholder')}
        />
        {routes.length > 0 ? (
          <span className={styles.summaryText}>
            {t('plugins.routes.summary', {
              developers: groupedRoutes.length,
              models: filteredRoutes.length,
            })}
          </span>
        ) : null}
        <div className={styles.filterActions}>
          <ChannelFacetedFilter
            title={t('plugins.routes.filters.status')}
            options={statusFilterOptions}
            selectedValues={statusFilters}
            onChange={handleStatusFilterChange}
            searchable={false}
            clearText={t('plugins.routes.filters.clear')}
            selectedCountLabel={(count) =>
              t('plugins.routes.filters.selectedCount', { count })}
          />
          <ChannelFacetedFilter
            title={t('plugins.routes.filters.channels')}
            options={providerFilterOptions}
            selectedValues={providerFilter ? [providerFilter] : []}
            onChange={(nextValues) => setProviderFilter(nextValues[0] ?? '')}
            singleSelect
            searchPlaceholder={t('plugins.routes.filters.searchChannels')}
            emptyText={t('plugins.routes.filters.emptyChannels')}
            clearText={t('plugins.routes.filters.clear')}
            selectedCountLabel={(count) =>
              t('plugins.routes.filters.selectedCount', { count })}
            popoverWidth={240}
          />
          <ChannelFacetedFilter
            title={t('plugins.routes.filters.tags')}
            options={tagFilterOptions}
            selectedValues={tagFilter ? [tagFilter] : []}
            onChange={(nextValues) => setTagFilter(nextValues[0] ?? '')}
            singleSelect
            searchPlaceholder={t('plugins.routes.filters.searchTags')}
            emptyText={t('plugins.routes.filters.emptyTags')}
            clearText={t('plugins.routes.filters.clear')}
            selectedCountLabel={(count) =>
              t('plugins.routes.filters.selectedCount', { count })}
          />
          {hasActiveFilters ? (
            <button
              type="button"
              className={styles.resetFilterButton}
              onClick={handleResetFilters}
            >
              <span>{t('plugins.routes.filters.reset')}</span>
              <X size={13} aria-hidden="true" />
            </button>
          ) : null}
          <ChannelColumnSettings
            columns={columnSettingItems}
            onToggle={handleToggleColumn}
            onReset={handleResetColumns}
          />
          {routes.length > 0 ? (
            <button
              type="button"
              className={styles.textButton}
              disabled={groupedRoutes.length === 0}
              onClick={toggleAllVisibleDevelopers}
            >
              {allVisibleDevelopersCollapsed
                ? <ChevronsDown size={14} aria-hidden="true" />
                : <ChevronsUp size={14} aria-hidden="true" />}
              <span>
                {allVisibleDevelopersCollapsed
                  ? t('plugins.routes.expandAll')
                  : t('plugins.routes.collapseAll')}
              </span>
            </button>
          ) : null}
        </div>
      </div>

      {providersLoadError ? (
        <div className={styles.noticeWarning} role="alert">
          <TriangleAlert size={15} aria-hidden="true" />
          <span className={styles.noticeText}>
            {t('plugins.routes.providersLoadFailed', { error: providersLoadError })}
          </span>
          <button
            type="button"
            className={styles.textButton}
            disabled={providersReloading}
            onClick={() => void reloadProviders()}
          >
            {providersReloading ? t('plugins.routes.retrying') : t('common.retry')}
          </button>
        </div>
      ) : null}

      {loadError ? (
        <div className={styles.noticeError} role="alert">
          <CircleAlert size={15} aria-hidden="true" />
          <span className={styles.noticeText}>
            {t('plugins.routes.loadFailed', { error: loadError })}
          </span>
          <button
            type="button"
            className={styles.textButton}
            onClick={() => void loadAll(false)}
          >
            {t('common.retry')}
          </button>
        </div>
      ) : null}

      {loading && routes.length === 0 ? (
        <div className={styles.loading}>
          <Spin size="small" />
          <span>{t('common.loading')}</span>
        </div>
      ) : null}

      {!loading && routes.length === 0 && !loadError ? (
        <div className={styles.empty}>
          <span className={styles.emptyIcon}>
            <Route size={22} aria-hidden="true" />
          </span>
          <div className={styles.emptyTitle}>{t('plugins.routes.emptyTitle')}</div>
          <p className={styles.emptyDesc}>{t('plugins.routes.emptyDesc')}</p>
          <ol className={styles.emptySteps}>
            <li className={styles.stepItem}>
              <span className={styles.stepIndex}>1</span>
              <span className={styles.stepBody}>
                <span className={styles.stepTitle}>{t('plugins.routes.emptyStep1Title')}</span>
                <span className={styles.stepDesc}>{t('plugins.routes.emptyStep1Desc')}</span>
              </span>
            </li>
            <li className={styles.stepItem}>
              <span className={styles.stepIndex}>2</span>
              <span className={styles.stepBody}>
                <span className={styles.stepTitle}>{t('plugins.routes.emptyStep2Title')}</span>
                <span className={styles.stepDesc}>{t('plugins.routes.emptyStep2Desc')}</span>
              </span>
            </li>
            <li className={styles.stepItem}>
              <span className={styles.stepIndex}>3</span>
              <span className={styles.stepBody}>
                <span className={styles.stepTitle}>{t('plugins.routes.emptyStep3Title')}</span>
                <span className={styles.stepDesc}>{t('plugins.routes.emptyStep3Desc')}</span>
              </span>
            </li>
          </ol>
          <div className={styles.emptyActions}>
            <button
              type="button"
              className={styles.actionButton}
              onClick={() => setImportOpen(true)}
            >
              <Upload size={15} aria-hidden="true" />
              <span>{t('plugins.routes.emptyImport')}</span>
            </button>
            <button
              type="button"
              className={`${styles.actionButton} ${styles.actionButtonPrimary}`}
              onClick={openCreate}
            >
              <Plus size={15} aria-hidden="true" />
              <span>{t('plugins.routes.emptyAdd')}</span>
            </button>
          </div>
        </div>
      ) : null}

      {selectedFilteredRoutes.length > 0 ? (
        <div
          className={styles.batchBar}
          role="region"
          aria-label={t('plugins.routes.batch.label')}
        >
          <span className={styles.batchCount}>
            {t('plugins.routes.batch.selected', { count: selectedFilteredRoutes.length })}
          </span>
          <span className={styles.batchDivider} aria-hidden="true" />
          <button
            type="button"
            className={styles.batchButton}
            disabled={batchBusy}
            onClick={() => void handleBatchSetEnabled(true)}
          >
            <Power size={13} aria-hidden="true" />
            <span>{t('plugins.routes.batch.enable')}</span>
          </button>
          <button
            type="button"
            className={styles.batchButton}
            disabled={batchBusy}
            onClick={() => void handleBatchSetEnabled(false)}
          >
            <PowerOff size={13} aria-hidden="true" />
            <span>{t('plugins.routes.batch.disable')}</span>
          </button>
          <button
            type="button"
            className={`${styles.batchButton} ${styles.batchButtonDanger}`}
            disabled={batchBusy}
            onClick={handleBatchDelete}
          >
            <Trash2 size={13} aria-hidden="true" />
            <span>{t('plugins.routes.batch.delete')}</span>
          </button>
          <button
            type="button"
            className={styles.batchClear}
            onClick={() => setSelectedIds(new Set())}
          >
            <X size={13} aria-hidden="true" />
            <span>{t('plugins.routes.batch.clear')}</span>
          </button>
        </div>
      ) : null}

      {routes.length > 0 ? (
        filteredRoutes.length === 0 ? (
          <div className={styles.inlineEmpty}>{t('plugins.routes.filteredEmpty')}</div>
        ) : (
          <div
            className={styles.tableScroll}
            role="region"
            aria-label={t('plugins.routes.title')}
          >
            <div className={styles.routeTableHeader} style={tableGridStyle}>
              <span className={styles.selectAllCell}>
                <Checkbox
                  checked={allVisibleSelected}
                  indeterminate={someVisibleSelected}
                  aria-label={t('plugins.routes.selectAll')}
                  onChange={(event) => handleToggleSelectAll(event.target.checked)}
                />
              </span>
              <span>{t('plugins.routes.table.name')}</span>
              {columnVisibility.modelId ? (
                <span>{t('plugins.routes.table.modelId')}</span>
              ) : null}
              {columnVisibility.strategy ? (
                <span>{t('plugins.routes.table.strategy')}</span>
              ) : null}
              {columnVisibility.associatedChannels ? (
                <span>{t('plugins.routes.table.associatedChannels')}</span>
              ) : null}
              {columnVisibility.enabled ? (
                <span>{t('plugins.routes.table.enabled')}</span>
              ) : null}
              <span className={styles.tableHeaderActions}>
                {t('plugins.routes.table.actions')}
              </span>
            </div>
            {groupedRoutes.map((group) => {
              const collapsed = collapsedDevelopers.has(group.developer);
              return (
                <React.Fragment key={group.developer}>
                  <button
                    type="button"
                    className={styles.familyRow}
                    style={{ minWidth: tableGridLayout.minWidth }}
                    aria-expanded={!collapsed}
                    onClick={() => toggleDeveloperCollapsed(group.developer)}
                  >
                    <span className={styles.familyChevron}>
                      {collapsed
                        ? <ChevronRight size={14} aria-hidden="true" />
                        : <ChevronDown size={14} aria-hidden="true" />}
                    </span>
                    <span className={styles.familyIcon}>
                      {renderDeveloperIcon(group.developer, 20)}
                    </span>
                    <span className={styles.familyName}>{developerLabel(group.developer)}</span>
                    <span className={styles.familyCount}>{group.routes.length}</span>
                  </button>
                  {collapsed ? null : group.routes.map(renderRouteRow)}
                </React.Fragment>
              );
            })}
          </div>
        )
      ) : null}

      <ModelRouteEditorModal
        open={editorOpen}
        route={editorTarget}
        onClose={closeEditor}
        onSaved={(saved) => {
          applySavedRoute(saved);
          closeEditor();
          void loadAll(false);
        }}
      />
      <ModelRouteAssociationsModal
        open={associationsOpen}
        route={associationsTarget}
        providers={providers}
        providersReloading={providersReloading}
        channelAvailability={channelAvailability}
        onClose={closeAssociations}
        onSaved={(saved) => {
          applySavedRoute(saved);
          closeAssociations();
          void loadAll(false);
        }}
      />
      <ImportChannelModelsModal
        open={importOpen}
        providers={importableProviders}
        existingModelIds={existingModelIds}
        onClose={() => setImportOpen(false)}
        onImported={() => {
          void loadAll(false);
        }}
      />
      <ModelRouterSettingsModal
        open={settingsOpen}
        settings={settings}
        onClose={() => setSettingsOpen(false)}
        onSaved={(next) => {
          setSettings(next);
          setSettingsOpen(false);
        }}
      />
      <AddPluginToCliModal
        open={addToCliOpen}
        provider={virtualProvider}
        accounts={NO_ACCOUNTS}
        onClose={() => setAddToCliOpen(false)}
      />
    </div>
  );
};

export default PluginModelRoutesView;
