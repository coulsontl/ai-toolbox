import React from 'react';
import { App, Checkbox, Input, Spin, Switch, Tooltip } from 'antd';
import {
  Boxes,
  Brain,
  ChevronDown,
  ChevronRight,
  ChevronsDown,
  ChevronsUp,
  CircleAlert,
  Copy,
  Eye,
  Layers,
  Link2,
  Pencil,
  Plus,
  Power,
  PowerOff,
  RefreshCw,
  Route,
  Search,
  Send,
  Settings2,
  Trash2,
  TriangleAlert,
  Upload,
  Wrench,
  X,
} from 'lucide-react';
import { useTranslation } from 'react-i18next';
import {
  deletePluginModelRoute,
  getPluginModelRouterSettings,
  listPluginAccounts,
  listPluginModelRoutes,
  listPluginProviders,
  MODEL_ROUTER_PLUGIN_SPEC,
  MODEL_ROUTER_PROVIDER_ID,
  setPluginModelRouteEnabled,
  type ModelRouteLoadBalancerStrategy,
  type ModelRouteStickyMode,
  type PluginAccountSummary,
  type PluginModelRouteRecord,
  type PluginModelRouterSettings,
  type PluginProviderModel,
  type PluginProviderRow,
} from '@/services';
import { copyTextToClipboard } from '@/services/clipboardApi';
import { formatPluginError } from '../utils/pluginFormatters';
import {
  countAvailableRouteChannels,
  filterModelRoutes,
  groupModelRoutesByFamily,
  isBuiltinModelRouteDeveloper,
  MODEL_DEVELOPER_BRAND,
  modelRouteDeveloperLabel,
  normalizeModelRouteCard,
  resolveModelRouteDeveloper,
  type ModelRouteStatusFilter,
} from '../utils/modelRouteHelpers';
import AddPluginToCliModal from './AddPluginToCliModal';
import ImportChannelModelsModal from './ImportChannelModelsModal';
import ModelRouteAssociationsModal from './ModelRouteAssociationsModal';
import ModelRouteEditorModal from './ModelRouteEditorModal';
import ModelRouterSettingsModal from './ModelRouterSettingsModal';
import PluginIcon from './PluginIcon';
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
  const [accounts, setAccounts] = React.useState<PluginAccountSummary[]>(initialAccounts);
  const [settings, setSettings] = React.useState<PluginModelRouterSettings | null>(null);
  const [loading, setLoading] = React.useState(true);
  const [refreshing, setRefreshing] = React.useState(false);
  const [loadError, setLoadError] = React.useState<string | null>(null);
  const [providersLoadError, setProvidersLoadError] = React.useState<string | null>(null);
  const [providersReloading, setProvidersReloading] = React.useState(false);
  const [searchInput, setSearchInput] = React.useState('');
  const [search, setSearch] = React.useState('');
  const [statusFilter, setStatusFilter] = React.useState<ModelRouteStatusFilter>('all');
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

  const providerIdSet = React.useMemo(
    () => new Set(providers.map((provider) => provider.id)),
    [providers],
  );

  const accountCountByProvider = React.useMemo(() => {
    const counts: Record<string, number> = {};
    for (const account of accounts) {
      counts[account.provider] = (counts[account.provider] ?? 0) + 1;
    }
    return counts;
  }, [accounts]);

  const loadAll = React.useCallback(async (manual: boolean) => {
    if (manual) {
      setRefreshing(true);
    } else {
      setLoading(true);
    }
    const [routesResult, settingsResult, providersResult, accountsResult] = await Promise.allSettled([
      listPluginModelRoutes(),
      getPluginModelRouterSettings(),
      hasProviderPlugins ? listPluginProviders() : Promise.resolve<PluginProviderRow[]>([]),
      listPluginAccounts(),
    ]);

    let routesError: string | null = null;
    if (routesResult.status === 'fulfilled') {
      setRoutes(routesResult.value);
      setLoadError(null);
    } else {
      routesError = formatPluginError(routesResult.reason);
      setLoadError(routesError);
    }
    if (settingsResult.status === 'fulfilled') {
      setSettings(settingsResult.value);
    }
    if (providersResult.status === 'fulfilled') {
      setProviders(providersResult.value);
      setProvidersLoadError(null);
    } else if (hasProviderPlugins) {
      setProvidersLoadError(formatPluginError(providersResult.reason));
    } else {
      setProviders([]);
      setProvidersLoadError(null);
    }
    if (accountsResult.status === 'fulfilled') {
      setAccounts(accountsResult.value);
    }

    if (manual) {
      if (routesError) {
        message.error(t('plugins.routes.loadFailed', { error: routesError }));
      } else if (providersResult.status === 'rejected' && hasProviderPlugins) {
        message.warning(t('plugins.routes.providersLoadFailed', {
          error: formatPluginError(providersResult.reason),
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
    if (!hasProviderPlugins) {
      setProviders([]);
      setProvidersLoadError(null);
      return;
    }
    setProvidersReloading(true);
    try {
      setProviders(await listPluginProviders());
      setProvidersLoadError(null);
    } catch (error) {
      setProvidersLoadError(formatPluginError(error));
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

  const modelTypeLabel = (modelType: PluginModelRouteRecord['modelType']): string => {
    switch (modelType) {
      case 'embedding':
        return t('plugins.routes.modelType.embedding');
      case 'rerank':
        return t('plugins.routes.modelType.rerank');
      case 'image':
        return t('plugins.routes.modelType.image');
      default:
        return t('plugins.routes.modelType.chat');
    }
  };

  const renderDeveloperIcon = (developer: string, size: number) => {
    if (!isBuiltinModelRouteDeveloper(developer)) {
      return <PluginIcon icon="" name={developer} size={size} />;
    }
    if (developer !== 'other') {
      return <PluginIcon icon="" name={MODEL_DEVELOPER_BRAND[developer]} size={size} />;
    }
    return (
      <span className={styles.otherFamilyIcon} style={{ width: size, height: size }}>
        <Boxes size={Math.round(size * 0.56)} aria-hidden="true" />
      </span>
    );
  };

  const filteredRoutes = React.useMemo(() => filterModelRoutes(routes, {
    search,
    status: statusFilter,
    providerNameById,
  }), [providerNameById, routes, search, statusFilter]);

  const groupedRoutes = React.useMemo(
    () => groupModelRoutesByFamily(filteredRoutes),
    [filteredRoutes],
  );

  const enabledRouteCount = routes.filter((route) => route.enabled).length;
  const disabledRouteCount = routes.length - enabledRouteCount;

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

  const availableChannelCountByRoute = React.useMemo(() => {
    const counts = new Map<string, number>();
    for (const route of routes) {
      counts.set(
        route.id,
        countAvailableRouteChannels(route.targets, providerIdSet, accountCountByProvider),
      );
    }
    return counts;
  }, [accountCountByProvider, providerIdSet, routes]);

  const enabledModels = React.useMemo<PluginProviderModel[]>(
    () => routes
      .filter((route) => route.enabled && route.targets.some((target) => target.enabled))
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
    [routes],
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

  const handleToggleEnabled = async (route: PluginModelRouteRecord, enabled: boolean) => {
    setTogglingId(route.id);
    try {
      const updated = await setPluginModelRouteEnabled(route.id, enabled);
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

  const handleCopyModelId = async (modelId: string) => {
    try {
      await copyTextToClipboard(modelId);
      message.success(t('plugins.routes.modelIdCopied'));
    } catch (error) {
      message.error(
        t('plugins.routes.copyFailed', { error: formatPluginError(error) }),
      );
    }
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
  };

  const closeAssociations = () => {
    setAssociationsOpen(false);
    setAssociationsTarget(null);
  };

  const renderCapabilities = (route: PluginModelRouteRecord) => {
    const card = normalizeModelRouteCard(route.modelCard);
    const capabilities: Array<{ key: string; label: string; icon: React.ReactNode }> = [];
    if (card.toolCall) {
      capabilities.push({
        key: 'toolCall',
        label: t('plugins.routes.capabilities.toolCall'),
        icon: <Wrench size={12} aria-hidden="true" />,
      });
    }
    if (card.vision) {
      capabilities.push({
        key: 'vision',
        label: t('plugins.routes.capabilities.vision'),
        icon: <Eye size={12} aria-hidden="true" />,
      });
    }
    if (card.reasoning) {
      capabilities.push({
        key: 'reasoning',
        label: t('plugins.routes.capabilities.reasoning'),
        icon: <Brain size={12} aria-hidden="true" />,
      });
    }
    if (capabilities.length === 0) {
      return <span className={styles.capabilityNone}>—</span>;
    }
    return capabilities.map((capability) => (
      <Tooltip key={capability.key} title={capability.label}>
        <span className={styles.capabilityTag} aria-label={capability.label}>
          {capability.icon}
        </span>
      </Tooltip>
    ));
  };

  const renderRouteRow = (route: PluginModelRouteRecord) => {
    const developer = resolveModelRouteDeveloper(route);
    const { strategy: strategyText, sticky: stickyText } = formatRouteStrategy(route);
    const enabledTargetCount = route.targets.filter((target) => target.enabled).length;
    const availableChannelCount = availableChannelCountByRoute.get(route.id) ?? 0;
    const channelsTooltip = providersLoadError
      ? t('plugins.routes.providersUnavailable')
      : availableChannelCount === 0
        ? t('plugins.routes.links.channelsNone')
        : t('plugins.routes.links.channelsTooltip', { count: availableChannelCount });

    return (
      <div key={route.id} className={styles.routeItem}>
        <div className={styles.routeRow}>
          <div className={styles.selectCell}>
            <Checkbox
              checked={selectedIds.has(route.id)}
              aria-label={t('plugins.routes.selectRow', { model: route.modelId })}
              onChange={(event) => toggleRouteSelected(route.id, event.target.checked)}
            />
          </div>
          <div className={styles.modelCell}>
            <span className={styles.modelBrand}>
              {renderDeveloperIcon(developer, 22)}
            </span>
            <span className={styles.modelText}>
              <code className={styles.modelId} title={route.modelId}>{route.modelId}</code>
              {route.displayName ? (
                <span className={styles.modelName} title={route.displayName}>
                  {route.displayName}
                </span>
              ) : null}
            </span>
          </div>
          <div className={styles.developerCell}>
            <span className={styles.developerPill} title={developer}>
              {developerLabel(developer)}
            </span>
          </div>
          <div className={styles.typeCell}>
            <span className={styles.typePill}>{modelTypeLabel(route.modelType)}</span>
          </div>
          <div className={styles.capabilityCell}>
            {renderCapabilities(route)}
          </div>
          <div className={styles.strategyCell}>
            <span className={styles.strategyName} title={strategyText}>{strategyText}</span>
            <span className={styles.strategyMeta} title={stickyText}>{stickyText}</span>
          </div>
          <div className={styles.linksCell}>
            <Tooltip
              title={t('plugins.routes.channels.countTooltip', {
                enabled: enabledTargetCount,
                total: route.targets.length,
              })}
            >
              <button
                type="button"
                className={styles.linkPill}
                aria-label={`${t('plugins.routes.links.rules')}: ${enabledTargetCount}/${route.targets.length}`}
                onClick={() => openAssociations(route)}
              >
                <Link2 size={12} aria-hidden="true" />
                <span>{enabledTargetCount}/{route.targets.length}</span>
              </button>
            </Tooltip>
            <Tooltip title={channelsTooltip}>
              <button
                type="button"
                className={`${styles.linkPill} ${
                  availableChannelCount === 0 && !providersLoadError
                    ? styles.linkPillWarning
                    : ''
                }`}
                aria-label={`${t('plugins.routes.links.channels')}: ${
                  providersLoadError ? '—' : availableChannelCount
                }`}
                onClick={() => openAssociations(route)}
              >
                <Layers size={12} aria-hidden="true" />
                <span>{providersLoadError ? '—' : availableChannelCount}</span>
              </button>
            </Tooltip>
          </div>
          <div className={styles.enabledCell}>
            <Switch
              size="small"
              checked={route.enabled}
              loading={togglingId === route.id}
              aria-label={route.enabled ? t('plugins.routes.enabled') : t('plugins.routes.disabled')}
              onChange={(checked) => void handleToggleEnabled(route, checked)}
            />
          </div>
          <div className={styles.actionsCell}>
            <Tooltip title={t('plugins.routes.associations.action')}>
              <button
                type="button"
                className={styles.rowIconButton}
                aria-label={t('plugins.routes.associations.action')}
                onClick={() => openAssociations(route)}
              >
                <Link2 size={14} />
              </button>
            </Tooltip>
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
            <Tooltip title={t('plugins.routes.modelIdCopy')}>
              <button
                type="button"
                className={styles.rowIconButton}
                aria-label={t('plugins.routes.modelIdCopy')}
                onClick={() => void handleCopyModelId(route.modelId)}
              >
                <Copy size={14} />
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
        <Input
          allowClear
          value={searchInput}
          onChange={(event) => setSearchInput(event.target.value)}
          prefix={<Search size={14} aria-hidden="true" />}
          placeholder={t('plugins.routes.searchPlaceholder')}
          aria-label={t('plugins.routes.searchPlaceholder')}
          className={styles.searchInput}
        />
        <div className={styles.segmented} role="group" aria-label={t('plugins.routes.filter.label')}>
          <button
            type="button"
            className={`${styles.segmentButton} ${
              statusFilter === 'all' ? styles.segmentButtonActive : ''
            }`}
            aria-pressed={statusFilter === 'all'}
            onClick={() => setStatusFilter('all')}
          >
            <span>{t('plugins.routes.filter.all')}</span>
            <span className={styles.segmentCount}>{routes.length}</span>
          </button>
          <button
            type="button"
            className={`${styles.segmentButton} ${
              statusFilter === 'enabled' ? styles.segmentButtonActive : ''
            }`}
            aria-pressed={statusFilter === 'enabled'}
            onClick={() => setStatusFilter('enabled')}
          >
            <span>{t('plugins.routes.filter.enabled')}</span>
            <span className={styles.segmentCount}>{enabledRouteCount}</span>
          </button>
          <button
            type="button"
            className={`${styles.segmentButton} ${
              statusFilter === 'disabled' ? styles.segmentButtonActive : ''
            }`}
            aria-pressed={statusFilter === 'disabled'}
            onClick={() => setStatusFilter('disabled')}
          >
            <span>{t('plugins.routes.filter.disabled')}</span>
            <span className={styles.segmentCount}>{disabledRouteCount}</span>
          </button>
        </div>
        {routes.length > 0 ? (
          <div className={styles.filterActions}>
            <span className={styles.summaryText}>
              {t('plugins.routes.summary', {
                developers: groupedRoutes.length,
                models: filteredRoutes.length,
              })}
            </span>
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
          </div>
        ) : null}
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
            <div className={styles.routeTableHeader}>
              <span className={styles.selectAllCell}>
                <Checkbox
                  checked={allVisibleSelected}
                  indeterminate={someVisibleSelected}
                  aria-label={t('plugins.routes.selectAll')}
                  onChange={(event) => handleToggleSelectAll(event.target.checked)}
                />
              </span>
              <span>{t('plugins.routes.table.model')}</span>
              <span>{t('plugins.routes.table.developer')}</span>
              <span>{t('plugins.routes.table.type')}</span>
              <span>{t('plugins.routes.table.capabilities')}</span>
              <span>{t('plugins.routes.table.strategy')}</span>
              <span>{t('plugins.routes.table.associations')}</span>
              <span>{t('plugins.routes.table.enabled')}</span>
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
        onSaved={() => {
          closeEditor();
          void loadAll(false);
        }}
      />
      <ModelRouteAssociationsModal
        open={associationsOpen}
        route={associationsTarget}
        providers={providers}
        accountCounts={accountCountByProvider}
        onClose={closeAssociations}
        onSaved={() => {
          closeAssociations();
          void loadAll(false);
        }}
      />
      <ImportChannelModelsModal
        open={importOpen}
        providers={providers}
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
