import React from 'react';
import {
  App,
  Checkbox,
  Dropdown,
  Input,
  Select,
  Spin,
  Switch,
  Tooltip,
  type MenuProps,
} from 'antd';
import {
  ArrowLeftRight,
  CircleAlert,
  KeyRound,
  MoreHorizontal,
  Pencil,
  Play,
  Plug,
  Plus,
  RefreshCw,
  Search,
  Send,
  Settings2,
  SlidersHorizontal,
  Store,
  Tag as TagIcon,
  Trash2,
  TriangleAlert,
} from 'lucide-react';
import { useTranslation } from 'react-i18next';
import { useSearchParams } from 'react-router-dom';
import {
  checkinPluginAccount,
  deleteCustomChannel,
  listCustomChannels,
  listPluginAccounts,
  updateCustomChannel,
  type BulkManageChannelTagsResult,
  type CustomChannelView,
  type InstalledPluginRecord,
  type PluginAccountSummary,
  type PluginCheckinResult,
  type PluginProviderRow,
  type RegisteredPluginAction,
  type RegisteredPluginPanel,
} from '@/services';
import {
  collectAllChannelTags,
  collectChannelTagCounts,
  computeChannelStats,
  countEnabledCustomChannelApiKeys,
  customChannelKeyStrategyShortLabel,
  customChannelToProviderRow,
  filterChannelRows,
  formatCustomChannelKeyPreview,
  getChannelRowTags,
  getCustomChannelOrigin,
  maskCustomChannelApiKey,
  resolveCustomChannelSupportedProtocols,
  resolvePluginProviderSupportedProtocols,
  type ChannelListRow,
  type ChannelSourceFilter,
} from '../utils/customChannelHelpers';
import {
  formatPluginError,
  getPluginPageTitle,
  pluginModelSupportsChat,
} from '../utils/pluginFormatters';
import {
  invalidatePluginProvidersCache,
  loadPluginProvidersShared,
  refreshPluginProvidersShared,
} from '../utils/providerCache';
import AddPluginToCliModal from './AddPluginToCliModal';
import ChannelBulkTagsModal from './ChannelBulkTagsModal';
import CustomChannelEditorModal from './CustomChannelEditorModal';
import CustomChannelEndpointsModal from './CustomChannelEndpointsModal';
import CustomChannelKeysModal from './CustomChannelKeysModal';
import CustomChannelModelsModal from './CustomChannelModelsModal';
import CustomChannelOverrideModal from './CustomChannelOverrideModal';
import CustomChannelTestModal from './CustomChannelTestModal';
import CustomChannelTransformModal from './CustomChannelTransformModal';
import EndpointProtocolBadges from './EndpointProtocolBadges';
import PluginIcon from './PluginIcon';
import PluginProviderDetailDrawer from './PluginProviderDetailDrawer';
import PluginProviderTestModal from './PluginProviderTestModal';
import styles from './PluginAccountsView.module.less';

interface PluginAccountsViewProps {
  active: boolean;
  refreshKey: number;
  installedPlugins: InstalledPluginRecord[];
  /** Only query the Bun host when at least one provider plugin is enabled. */
  hasProviderPlugins: boolean;
  /** Actions available from a plugin channel's header menu. */
  providerActions?: RegisteredPluginAction[];
  onTriggerAction?: (
    action: RegisteredPluginAction,
    provider: { id: string; name: string },
  ) => void;
  /** Inline panels the host exposes for a plugin channel. */
  panels?: RegisteredPluginPanel[];
  onPanelOptionsChanged?: (pluginId: string, options: Record<string, unknown>) => void;
  onOpenInstall?: (packageName: string) => void;
  onDataChanged: () => Promise<void>;
  onBrowseMarket: () => void;
  onOpenRuntime: () => void;
}

const SEARCH_DEBOUNCE_MS = 150;

const PluginAccountsView: React.FC<PluginAccountsViewProps> = ({
  active,
  refreshKey,
  installedPlugins,
  hasProviderPlugins,
  providerActions,
  onTriggerAction,
  panels,
  onPanelOptionsChanged,
  onOpenInstall,
  onDataChanged,
  onBrowseMarket,
  onOpenRuntime,
}) => {
  const { t, i18n } = useTranslation();
  const { message, modal } = App.useApp();
  const [searchParams, setSearchParams] = useSearchParams();

  const [pluginProviders, setPluginProviders] = React.useState<PluginProviderRow[]>([]);
  const [customChannels, setCustomChannels] = React.useState<CustomChannelView[]>([]);
  const [accounts, setAccounts] = React.useState<PluginAccountSummary[]>([]);
  const [loading, setLoading] = React.useState(true);
  const [refreshing, setRefreshing] = React.useState(false);
  const [pluginLoadError, setPluginLoadError] = React.useState<string | null>(null);
  const [customLoadError, setCustomLoadError] = React.useState<string | null>(null);
  const [accountsLoadFailed, setAccountsLoadFailed] = React.useState(false);
  const [searchInput, setSearchInput] = React.useState('');
  const [search, setSearch] = React.useState('');
  const [sourceFilter, setSourceFilter] = React.useState<ChannelSourceFilter>('all');
  const [tagFilter, setTagFilter] = React.useState('');
  const [showEmptyPlugins, setShowEmptyPlugins] = React.useState(false);
  const [bulkMode, setBulkMode] = React.useState(false);
  const [selectedChannelIds, setSelectedChannelIds] = React.useState<Set<string>>(
    () => new Set(),
  );
  const [bulkTagsOpen, setBulkTagsOpen] = React.useState(false);
  const [editorOpen, setEditorOpen] = React.useState(false);
  const [editorChannel, setEditorChannel] = React.useState<CustomChannelView | null>(null);
  const [modelsChannel, setModelsChannel] = React.useState<CustomChannelView | null>(null);
  const [testChannel, setTestChannel] = React.useState<CustomChannelView | null>(null);
  const [testProvider, setTestProvider] = React.useState<PluginProviderRow | null>(null);
  const [overrideChannel, setOverrideChannel] = React.useState<CustomChannelView | null>(null);
  const [transformChannel, setTransformChannel] = React.useState<CustomChannelView | null>(null);
  const [endpointsChannel, setEndpointsChannel] = React.useState<CustomChannelView | null>(null);
  const [keysChannel, setKeysChannel] = React.useState<CustomChannelView | null>(null);
  const [addToCliProvider, setAddToCliProvider] = React.useState<PluginProviderRow | null>(null);
  const [togglingChannelId, setTogglingChannelId] = React.useState<string | null>(null);
  const [modelsRefreshing, setModelsRefreshing] = React.useState(false);
  const [checkinProviderId, setCheckinProviderId] = React.useState<string | null>(null);
  const [usageRefreshNonce, setUsageRefreshNonce] = React.useState(0);

  React.useEffect(() => {
    const timer = window.setTimeout(() => setSearch(searchInput.trim()), SEARCH_DEBOUNCE_MS);
    return () => window.clearTimeout(timer);
  }, [searchInput]);

  const providerMenuActions = React.useMemo(
    () => (providerActions ?? []).filter((action) => action.menu === 'provider'),
    [providerActions],
  );

  const loadAll = React.useCallback(async (manual: boolean) => {
    if (manual) {
      setRefreshing(true);
    } else {
      setLoading(true);
    }
    const [providersResult, customResult, accountsResult] = await Promise.allSettled([
      hasProviderPlugins ? loadPluginProvidersShared() : Promise.resolve<PluginProviderRow[]>([]),
      listCustomChannels(),
      listPluginAccounts(),
    ]);

    let nextPluginError: string | null = null;
    if (providersResult.status === 'fulfilled') {
      setPluginProviders(providersResult.value);
      setPluginLoadError(null);
    } else if (hasProviderPlugins) {
      nextPluginError = formatPluginError(providersResult.reason);
      setPluginLoadError(nextPluginError);
    } else {
      setPluginProviders([]);
      setPluginLoadError(null);
    }

    let nextCustomError: string | null = null;
    if (customResult.status === 'fulfilled') {
      setCustomChannels(customResult.value);
      setCustomLoadError(null);
    } else {
      nextCustomError = formatPluginError(customResult.reason);
      setCustomLoadError(nextCustomError);
    }

    if (accountsResult.status === 'fulfilled') {
      setAccounts(accountsResult.value);
      setAccountsLoadFailed(false);
    } else {
      // Without account data we cannot tell empty plugin channels from
      // signed-in ones, so keep every plugin row visible.
      setAccountsLoadFailed(true);
    }

    if (manual) {
      if (nextPluginError) {
        message.warning(
          t('plugins.accounts.pluginLoadFailed', { error: nextPluginError }),
        );
      } else if (nextCustomError) {
        message.warning(
          t('plugins.accounts.custom.loadFailed', { error: nextCustomError }),
        );
      } else {
        message.success(t('plugins.page.notice.refreshed'));
      }
      setRefreshing(false);
    } else {
      setLoading(false);
    }
  }, [hasProviderPlugins, message, t]);

  React.useEffect(() => {
    if (!active) {
      return;
    }
    void loadAll(false);
  }, [active, loadAll, refreshKey]);

  // Portal modals and the drawer must not float over another tab while this
  // keep-alive stage is hidden.
  React.useEffect(() => {
    if (active) {
      return;
    }
    setEditorOpen(false);
    setEditorChannel(null);
    setModelsChannel(null);
    setTestChannel(null);
    setTestProvider(null);
    setOverrideChannel(null);
    setTransformChannel(null);
    setEndpointsChannel(null);
    setKeysChannel(null);
    setAddToCliProvider(null);
    setBulkMode(false);
    setSelectedChannelIds(new Set());
    setBulkTagsOpen(false);
  }, [active]);

  const reloadAccounts = React.useCallback(async () => {
    try {
      setAccounts(await listPluginAccounts());
    } catch {
      // A failed account refresh keeps the last snapshot; mutations already
      // reported their own error.
    }
  }, []);

  const reloadPluginProviders = React.useCallback(async () => {
    if (!hasProviderPlugins) {
      return;
    }
    try {
      setPluginProviders(await loadPluginProvidersShared(true));
      setPluginLoadError(null);
    } catch (error) {
      setPluginLoadError(formatPluginError(error));
    }
  }, [hasProviderPlugins]);

  const accountCountByProvider = React.useMemo(() => {
    const counts: Record<string, number> = {};
    for (const account of accounts) {
      counts[account.provider] = (counts[account.provider] ?? 0) + 1;
    }
    return counts;
  }, [accounts]);

  const enabledAccountCountByProvider = React.useMemo(() => {
    const counts: Record<string, number> = {};
    for (const account of accounts) {
      if (account.enabled) {
        counts[account.provider] = (counts[account.provider] ?? 0) + 1;
      }
    }
    return counts;
  }, [accounts]);

  const quotaSummaryByProvider = React.useMemo(() => {
    const summaries = new Map<string, string>();
    for (const account of accounts) {
      if (summaries.has(account.provider) || !account.quota) {
        continue;
      }
      const balance = account.quota.balance?.trim();
      if (balance) {
        summaries.set(
          account.provider,
          t('plugins.accounts.walletBalance', { balance }),
        );
        continue;
      }
      const window = account.quota.windows?.find(
        (entry) => typeof entry.used === 'number',
      );
      if (window && typeof window.used === 'number') {
        summaries.set(
          account.provider,
          t('plugins.accounts.usedPercent', {
            percent: `${Math.round(window.used)}%`,
          }),
        );
      }
    }
    return summaries;
  }, [accounts, t]);

  const rows = React.useMemo<ChannelListRow[]>(() => {
    const pluginRows: ChannelListRow[] = pluginProviders.map((provider) => ({
      provider,
      customChannel: null,
      accountCount: accountCountByProvider[provider.id] ?? 0,
    }));
    const customRows: ChannelListRow[] = customChannels.map((channel) => ({
      provider: customChannelToProviderRow(channel),
      customChannel: channel,
      accountCount: 1,
    }));
    return [...pluginRows, ...customRows];
  }, [accountCountByProvider, customChannels, pluginProviders]);

  const stats = React.useMemo(() => computeChannelStats(rows), [rows]);

  const tagCounts = React.useMemo(() => collectChannelTagCounts(rows), [rows]);
  const allTags = React.useMemo(() => collectAllChannelTags(rows), [rows]);

  React.useEffect(() => {
    if (tagFilter && !tagCounts.some((entry) => entry.tag === tagFilter)) {
      setTagFilter('');
    }
  }, [tagCounts, tagFilter]);

  const filteredRows = React.useMemo(() => filterChannelRows(rows, {
    search,
    source: sourceFilter,
    tag: tagFilter || undefined,
    showEmptyPlugins: showEmptyPlugins || accountsLoadFailed,
  }), [accountsLoadFailed, rows, search, showEmptyPlugins, sourceFilter, tagFilter]);

  const filteredStats = React.useMemo(
    () => computeChannelStats(filteredRows),
    [filteredRows],
  );

  const selectedRows = React.useMemo(
    () => rows.filter((row) => selectedChannelIds.has(row.provider.id)),
    [rows, selectedChannelIds],
  );
  const allFilteredSelected = filteredRows.length > 0
    && filteredRows.every((row) => selectedChannelIds.has(row.provider.id));
  const someFilteredSelected = !allFilteredSelected
    && filteredRows.some((row) => selectedChannelIds.has(row.provider.id));

  React.useEffect(() => {
    if (bulkTagsOpen && selectedRows.length === 0) {
      setBulkTagsOpen(false);
    }
  }, [bulkTagsOpen, selectedRows.length]);

  const requestedProviderId = searchParams.get('provider');
  const requestedChannelId = searchParams.get('channel');
  const selectedPluginProvider = React.useMemo(() => {
    if (!requestedProviderId || requestedChannelId) {
      return null;
    }
    return pluginProviders.find((provider) => provider.id === requestedProviderId) ?? null;
  }, [pluginProviders, requestedChannelId, requestedProviderId]);

  // `setSearchParams` and the local modal state can settle in different
  // renders; remember a link that was just dismissed so it cannot reopen the
  // editor for one frame.
  const dismissedChannelLinkRef = React.useRef<string | null>(null);
  React.useEffect(() => {
    if (!requestedChannelId && !requestedProviderId) {
      dismissedChannelLinkRef.current = null;
    }
  }, [requestedChannelId, requestedProviderId]);

  const setDetailProvider = React.useCallback((providerId: string | null) => {
    const next = new URLSearchParams(searchParams);
    if (providerId) {
      next.set('provider', providerId);
    } else {
      next.delete('provider');
    }
    setSearchParams(next, { replace: true });
  }, [searchParams, setSearchParams]);

  const clearCustomChannelParams = React.useCallback((channelId?: string) => {
    const next = new URLSearchParams(searchParams);
    next.delete('channel');
    const providerParam = next.get('provider');
    if (
      providerParam
      && (providerParam.startsWith('custom-') || providerParam === channelId)
    ) {
      next.delete('provider');
    }
    setSearchParams(next, { replace: true });
  }, [searchParams, setSearchParams]);

  const openCreateChannel = () => {
    setEditorChannel(null);
    setEditorOpen(true);
  };

  const openEditChannel = (channel: CustomChannelView) => {
    setEditorChannel(channel);
    setEditorOpen(true);
  };

  const closeEditor = () => {
    dismissedChannelLinkRef.current = requestedChannelId
      ?? requestedProviderId
      ?? editorChannel?.id
      ?? null;
    setEditorOpen(false);
    clearCustomChannelParams(editorChannel?.id);
    setEditorChannel(null);
  };

  // Deep links from the tray, other plugin tabs and older bookmarks:
  // `?provider=` opens a plugin drawer or a custom channel editor, and
  // `?channel=` always targets the custom channel editor.
  React.useEffect(() => {
    if (!active || loading) {
      return;
    }
    const channelParam = requestedChannelId ?? requestedProviderId;
    if (!channelParam) {
      return;
    }
    if (dismissedChannelLinkRef.current === channelParam) {
      return;
    }
    const channel = customChannels.find((entry) => entry.id === channelParam);
    if (!channel) {
      return;
    }
    if (editorOpen && editorChannel?.id === channel.id) {
      return;
    }
    setEditorChannel(channel);
    setEditorOpen(true);
  }, [
    active,
    customChannels,
    editorChannel?.id,
    editorOpen,
    loading,
    requestedChannelId,
    requestedProviderId,
  ]);

  const replaceCustomChannel = (saved: CustomChannelView) => {
    setCustomChannels((current) => {
      if (current.some((channel) => channel.id === saved.id)) {
        return current.map((channel) => (channel.id === saved.id ? saved : channel));
      }
      return [...current, saved];
    });
  };

  const handleEditorSaved = (saved: CustomChannelView) => {
    replaceCustomChannel(saved);
    dismissedChannelLinkRef.current = requestedChannelId
      ?? requestedProviderId
      ?? saved.id;
    setEditorOpen(false);
    setEditorChannel(null);
    clearCustomChannelParams(saved.id);
    message.success(t('plugins.accounts.custom.saved'));
    void onDataChanged();
  };

  const handleModelsSaved = (saved: CustomChannelView) => {
    replaceCustomChannel(saved);
    setModelsChannel(null);
    message.success(t('plugins.accounts.custom.modelsSaved'));
    void onDataChanged();
  };

  // The new channel dialogs stay open across their own mutations, so both the
  // table row and the modal's `channel` prop must follow the returned record.
  const handleCustomChannelModalSaved = (saved: CustomChannelView) => {
    replaceCustomChannel(saved);
    const keepSavedChannel = (current: CustomChannelView | null) => (
      current?.id === saved.id ? saved : current
    );
    setTestChannel(keepSavedChannel);
    setOverrideChannel(keepSavedChannel);
    setTransformChannel(keepSavedChannel);
    setEndpointsChannel(keepSavedChannel);
    setKeysChannel(keepSavedChannel);
    void onDataChanged();
  };

  const handleCustomChannelMenu = (
    channel: CustomChannelView,
    provider: PluginProviderRow,
    key: string,
  ) => {
    switch (key) {
      case 'test':
        setTestChannel(channel);
        break;
      case 'add-to-cli':
        setAddToCliProvider(provider);
        break;
      case 'overrides':
        setOverrideChannel(channel);
        break;
      case 'transform':
        setTransformChannel(channel);
        break;
      case 'endpoints':
        setEndpointsChannel(channel);
        break;
      case 'keys':
        setKeysChannel(channel);
        break;
      case 'delete':
        handleDeleteCustomChannel(channel);
        break;
      default:
        break;
    }
  };

  const customChannelMenuItems = (
    channel: CustomChannelView,
  ): NonNullable<MenuProps['items']> => [
    {
      key: 'test',
      icon: <Play size={14} aria-hidden="true" />,
      label: t('plugins.accounts.custom.menu.test'),
    },
    {
      key: 'add-to-cli',
      icon: <Send size={14} aria-hidden="true" />,
      label: t('plugins.addToCli.button'),
      disabled: !channel.enabled || channel.models.length === 0,
      title: !channel.enabled || channel.models.length === 0
        ? t('plugins.accounts.custom.addToCliHint')
        : undefined,
    },
    { type: 'divider' },
    {
      key: 'overrides',
      icon: <SlidersHorizontal size={14} aria-hidden="true" />,
      label: t('plugins.accounts.custom.menu.overrides'),
    },
    {
      key: 'transform',
      icon: <ArrowLeftRight size={14} aria-hidden="true" />,
      label: t('plugins.accounts.custom.menu.transform'),
    },
    {
      key: 'endpoints',
      icon: <Plug size={14} aria-hidden="true" />,
      label: t('plugins.accounts.custom.menu.endpoints'),
    },
    {
      key: 'keys',
      icon: <KeyRound size={14} aria-hidden="true" />,
      label: t('plugins.accounts.custom.menu.keys'),
    },
    { type: 'divider' },
    {
      key: 'delete',
      icon: <Trash2 size={14} aria-hidden="true" />,
      label: t('plugins.accounts.custom.delete'),
      danger: true,
    },
  ];

  const handleToggleCustomChannel = async (
    channel: CustomChannelView,
    enabled: boolean,
  ) => {
    setTogglingChannelId(channel.id);
    try {
      const saved = await updateCustomChannel({ id: channel.id, enabled });
      replaceCustomChannel(saved);
      message.success(t('plugins.accounts.custom.toggleSuccess'));
      void onDataChanged();
    } catch (error) {
      message.error(
        t('plugins.accounts.custom.toggleFailed', { error: formatPluginError(error) }),
      );
    } finally {
      setTogglingChannelId(null);
    }
  };

  const handleDeleteCustomChannel = (channel: CustomChannelView) => {
    modal.confirm({
      title: t('plugins.accounts.custom.deleteConfirmTitle'),
      content: channel.referencedRouteCount > 0
        ? t('plugins.accounts.custom.deleteConfirmReferenced', {
          name: channel.name,
          count: channel.referencedRouteCount,
        })
        : t('plugins.accounts.custom.deleteConfirmContent', { name: channel.name }),
      okText: t('common.confirm'),
      cancelText: t('common.cancel'),
      okButtonProps: { danger: true },
      onOk: async () => {
        try {
          await deleteCustomChannel(channel.id);
          dismissedChannelLinkRef.current = channel.id;
          setCustomChannels((current) => current.filter(
            (entry) => entry.id !== channel.id,
          ));
          setModelsChannel((current) => (
            current?.id === channel.id ? null : current
          ));
          setTestChannel((current) => (
            current?.id === channel.id ? null : current
          ));
          setOverrideChannel((current) => (
            current?.id === channel.id ? null : current
          ));
          setTransformChannel((current) => (
            current?.id === channel.id ? null : current
          ));
          setEndpointsChannel((current) => (
            current?.id === channel.id ? null : current
          ));
          setKeysChannel((current) => (
            current?.id === channel.id ? null : current
          ));
          setEditorChannel((current) => {
            if (current?.id === channel.id) {
              setEditorOpen(false);
              return null;
            }
            return current;
          });
          clearCustomChannelParams(channel.id);
          message.success(t('plugins.accounts.custom.deleteSuccess'));
          void onDataChanged();
        } catch (error) {
          message.error(
            t('plugins.accounts.custom.deleteFailed', {
              error: formatPluginError(error),
            }),
          );
        }
      },
    });
  };

  const handleToggleChannelSelected = (channelId: string, checked: boolean) => {
    setSelectedChannelIds((current) => {
      const next = new Set(current);
      if (checked) {
        next.add(channelId);
      } else {
        next.delete(channelId);
      }
      return next;
    });
  };

  const handleToggleFilteredSelection = (checked: boolean) => {
    setSelectedChannelIds((current) => {
      const next = new Set(current);
      for (const row of filteredRows) {
        if (checked) {
          next.add(row.provider.id);
        } else {
          next.delete(row.provider.id);
        }
      }
      return next;
    });
  };

  const handleToggleBulkMode = () => {
    if (bulkMode) {
      setBulkMode(false);
      setSelectedChannelIds(new Set());
      setBulkTagsOpen(false);
    } else {
      setBulkMode(true);
    }
  };

  const handleExitBulkMode = () => {
    setBulkMode(false);
    setSelectedChannelIds(new Set());
    setBulkTagsOpen(false);
  };

  const handleBulkTagsApplied = (result: BulkManageChannelTagsResult) => {
    if (result.customChannels.length > 0) {
      const updatedById = new Map(
        result.customChannels.map((channel) => [channel.id, channel]),
      );
      setCustomChannels((current) => current.map(
        (channel) => updatedById.get(channel.id) ?? channel,
      ));
    }
    const providerTagEntries = Object.entries(result.providerTags ?? {});
    if (providerTagEntries.length > 0) {
      const tagsByProvider = new Map(providerTagEntries);
      setPluginProviders((current) => current.map((provider) => (
        tagsByProvider.has(provider.id)
          ? { ...provider, tags: tagsByProvider.get(provider.id) ?? [] }
          : provider
      )));
    }
    invalidatePluginProvidersCache();
    setBulkTagsOpen(false);
    setBulkMode(false);
    setSelectedChannelIds(new Set());
    message.success(
      t('plugins.accounts.tags.bulk.applied', { count: result.updatedCount }),
    );
    void onDataChanged();
  };

  const handleRefreshModels = async () => {
    setModelsRefreshing(true);
    try {
      setPluginProviders(await refreshPluginProvidersShared());
      setPluginLoadError(null);
      message.success(t('plugins.accounts.modelsRefreshed'));
    } catch (error) {
      message.error(
        t('plugins.accounts.modelsRefreshFailed', { error: formatPluginError(error) }),
      );
    } finally {
      setModelsRefreshing(false);
    }
  };

  const handleCheckinProvider = async (provider: PluginProviderRow) => {
    const accountKeys = accounts
      .filter((account) => account.provider === provider.id && account.enabled)
      .map((account) => account.account);
    if (accountKeys.length === 0) {
      message.info(t('plugins.accounts.checkinNoAccounts'));
      return;
    }
    setCheckinProviderId(provider.id);
    const results = await Promise.all(accountKeys.map(async (accountKey) => {
      try {
        return await checkinPluginAccount(provider.id, accountKey);
      } catch (error) {
        return {
          outcome: 'failed',
          credit: 0,
          streak: 0,
          message: formatPluginError(error),
          until: '',
        } satisfies PluginCheckinResult;
      }
    }));
    setCheckinProviderId(null);
    const claimed = results.filter((result) => result.outcome === 'claimed').length;
    const done = results.filter((result) => result.outcome === 'done').length;
    const failed = results.filter((result) =>
      result.outcome === 'failed' || result.outcome === 'captcha',
    ).length;
    message.success(t('plugins.accounts.checkinSummary', { claimed, done, failed }));
  };

  const handleProviderRowMenu = (
    provider: PluginProviderRow,
    key: string,
  ) => {
    if (key === 'test-models') {
      setTestProvider(provider);
      return;
    }
    if (key === 'add-to-cli') {
      setAddToCliProvider(provider);
      return;
    }
    if (key === 'refresh-models') {
      void handleRefreshModels();
      return;
    }
    if (key === 'refresh-usage') {
      setDetailProvider(provider.id);
      setUsageRefreshNonce((current) => current + 1);
      return;
    }
    if (key === 'checkin') {
      void handleCheckinProvider(provider);
      return;
    }
    if (key.startsWith('plugin-action:')) {
      const actionKey = key.slice('plugin-action:'.length);
      const action = providerMenuActions.find(
        (entry) => `${entry.pluginId}:${entry.pageId}:${entry.id}` === actionKey,
      );
      if (action && onTriggerAction) {
        onTriggerAction(action, {
          id: provider.id,
          name: provider.name || provider.id,
        });
      }
    }
  };

  const providerMenuItems = (
    provider: PluginProviderRow,
    accountCount: number,
  ): NonNullable<MenuProps['items']> => {
    const items: NonNullable<MenuProps['items']> = [
      {
        key: 'test-models',
        icon: <Play size={14} aria-hidden="true" />,
        label: t('plugins.accounts.modelTest.action'),
        disabled: !(provider.models ?? []).some(pluginModelSupportsChat),
        title: !(provider.models ?? []).some(pluginModelSupportsChat)
          ? t('plugins.accounts.modelTest.noChatModels')
          : undefined,
      },
      {
        key: 'add-to-cli',
        icon: <Send size={14} aria-hidden="true" />,
        label: t('plugins.addToCli.button'),
        disabled: accountCount === 0,
        title: accountCount === 0 ? t('plugins.addToCli.needAccount') : undefined,
      },
      { type: 'divider' },
      {
        key: 'refresh-models',
        label: t('plugins.accounts.menu.refreshModels'),
        disabled: modelsRefreshing,
      },
      {
        key: 'refresh-usage',
        label: t('plugins.accounts.refreshUsageAll'),
        disabled: !provider.usage || accountCount === 0,
      },
      {
        key: 'checkin',
        label: t('plugins.accounts.checkinAll'),
        disabled: !provider.checkin || accountCount === 0 || checkinProviderId === provider.id,
      },
    ];
    if (providerMenuActions.length > 0 && onTriggerAction) {
      items.push({
        key: 'plugin-actions',
        label: t('plugins.accounts.pluginActions'),
        children: providerMenuActions.map((action) => ({
          key: `plugin-action:${action.pluginId}:${action.pageId}:${action.id}`,
          label: getPluginPageTitle(
            {
              title: action.title || action.pluginName,
              titles: action.titles ?? {},
            },
            i18n.language,
          ),
        })),
      });
    }
    return items;
  };

  const handleRowClick = (
    event: React.MouseEvent<HTMLDivElement>,
    action: () => void,
  ) => {
    const target = event.target as HTMLElement;
    if (
      target.closest(
        'button, a, input, .ant-switch, .ant-dropdown-trigger, .ant-dropdown, .ant-dropdown-menu, .ant-modal-root, .ant-drawer',
      )
    ) {
      return;
    }
    action();
  };

  const renderPluginAccountCell = (provider: PluginProviderRow, accountCount: number) => {
    const enabledCount = enabledAccountCountByProvider[provider.id] ?? 0;
    const quotaSummary = quotaSummaryByProvider.get(provider.id);
    if (accountCount === 0) {
      return (
        <div className={styles.cellStack}>
          <span className={styles.cellMuted}>{t('plugins.accounts.notSignedIn')}</span>
          {provider.listError ? (
            <span className={styles.cellWarning} title={provider.listError}>
              {t('plugins.accounts.pluginListError')}
            </span>
          ) : null}
        </div>
      );
    }
    return (
      <div className={styles.cellStack}>
        <span className={styles.cellPrimary}>
          {t('plugins.accounts.enabledAccountRatio', {
            enabled: enabledCount,
            total: accountCount,
          })}
        </span>
        {quotaSummary ? (
          <span className={styles.cellMeta}>{quotaSummary}</span>
        ) : (
          <span className={styles.cellMuted}>
            {t('plugins.accounts.usageEmpty')}
          </span>
        )}
      </div>
    );
  };

  const renderRow = (row: ChannelListRow) => {
    const { provider, customChannel, accountCount } = row;
    const isCustom = Boolean(customChannel);
    const rowTags = getChannelRowTags(row);
    const sourceLabel = isCustom
      ? t('plugins.accounts.source.custom')
      : t('plugins.accounts.source.plugin');
    const subtitle = customChannel
      ? getCustomChannelOrigin(customChannel.baseUrl)
      : provider.spec || provider.npm;
    const supportedProtocols = customChannel
      ? resolveCustomChannelSupportedProtocols(customChannel)
      : resolvePluginProviderSupportedProtocols(provider);
    const rowLabel = t('plugins.accounts.openRow', {
      name: provider.name || provider.id,
    });
    const disabledKeySet = new Set(customChannel?.disabledApiKeys ?? []);
    const firstEnabledKey = customChannel
      ? (customChannel.apiKeys ?? []).find((key) => !disabledKeySet.has(key)) ?? ''
      : '';
    const customKeyPreview = firstEnabledKey
      ? maskCustomChannelApiKey(firstEnabledKey)
      : customChannel
        ? formatCustomChannelKeyPreview(customChannel)
        : '';
    const enabledKeyCount = customChannel
      ? countEnabledCustomChannelApiKeys(
        customChannel.apiKeys ?? [],
        customChannel.disabledApiKeys ?? [],
      )
      : 0;
    const activateRow = () => {
      if (bulkMode) {
        handleToggleChannelSelected(
          provider.id,
          !selectedChannelIds.has(provider.id),
        );
        return;
      }
      if (customChannel) {
        openEditChannel(customChannel);
      } else {
        setDetailProvider(provider.id);
      }
    };

    return (
      <div
        key={provider.id}
        className={`${styles.tableRow} ${bulkMode ? styles.tableRowBulk : ''}`}
        onClick={(event) => handleRowClick(event, activateRow)}
      >
        {bulkMode ? (
          <div
            className={styles.bulkCheckboxCell}
            onClick={(event) => event.stopPropagation()}
          >
            <Checkbox
              checked={selectedChannelIds.has(provider.id)}
              aria-label={t('plugins.accounts.tags.bulk.selectRow', {
                name: provider.name || provider.id,
              })}
              onChange={(event) =>
                handleToggleChannelSelected(provider.id, event.target.checked)}
            />
          </div>
        ) : null}
        <div className={styles.channelCell}>
          <button
            type="button"
            className={styles.channelOpenButton}
            aria-label={rowLabel}
            onClick={activateRow}
          >
            <PluginIcon
              icon={provider.icon}
              name={provider.name || provider.id}
              size={28}
            />
            <span className={styles.channelText}>
              <span className={styles.channelName} title={provider.name || provider.id}>
                {provider.name || provider.id}
              </span>
              <span className={styles.channelMeta} title={subtitle}>
                <span className={styles.channelMetaText}>{subtitle}</span>
              </span>
            </span>
          </button>
        </div>

        <div className={styles.sourceCell}>
          <span className={`${styles.sourceBadge} ${
            isCustom ? styles.sourceBadgeCustom : ''
          }`}>
            {sourceLabel}
          </span>
        </div>

        <div className={styles.tagsCell}>
          {rowTags.length === 0 ? (
            <span className={styles.cellMuted}>-</span>
          ) : (
            <div className={styles.tagChipList}>
              {rowTags.slice(0, 2).map((tag) => {
                const isActive = tagFilter === tag;
                return (
                  <button
                    key={tag}
                    type="button"
                    className={`${styles.tagChip} ${
                      isActive ? styles.tagChipActive : ''
                    }`}
                    title={tag}
                    aria-pressed={isActive}
                    onClick={(event) => {
                      event.stopPropagation();
                      setTagFilter((current) => (current === tag ? '' : tag));
                    }}
                  >
                    {tag}
                  </button>
                );
              })}
              {rowTags.length > 2 ? (
                <Tooltip title={rowTags.join(' · ')}>
                  <span
                    className={styles.tagChipMore}
                    onClick={(event) => event.stopPropagation()}
                  >
                    +{rowTags.length - 2}
                  </span>
                </Tooltip>
              ) : null}
            </div>
          )}
        </div>

        <div className={styles.endpointCell}>
          <EndpointProtocolBadges
            protocols={supportedProtocols}
            primaryProtocol={customChannel ? customChannel.protocol : undefined}
            overrides={customChannel?.endpoints ?? []}
            onActivate={customChannel
              ? () => setEndpointsChannel(customChannel)
              : undefined}
            activateLabel={customChannel
              ? t('plugins.accounts.custom.endpointsModal.title', {
                name: customChannel.name,
              })
              : undefined}
          />
        </div>

        <div className={styles.accountCell}>
          {customChannel ? (
            <div className={styles.cellStack}>
              <span
                className={styles.keyPreview}
                title={customChannel.apiKeyPreviews.length > 0
                  ? customChannel.apiKeyPreviews.join(', ')
                  : undefined}
              >
                {customKeyPreview
                  || (customChannel.hasApiKey
                    ? t('plugins.accounts.custom.keyPresent')
                    : t('plugins.accounts.noKey'))}
              </span>
              {customChannel.disabledApiKeys.length > 0 ? (
                <span className={styles.cellPrimary}>
                  {t('plugins.accounts.custom.enabledKeyStrategy', {
                    enabled: enabledKeyCount,
                    total: customChannel.keyCount,
                    strategy: customChannelKeyStrategyShortLabel(
                      t,
                      customChannel.keyStrategy,
                    ),
                  })}
                </span>
              ) : customChannel.keyCount > 1 ? (
                <span className={styles.cellMeta}>
                  {t('plugins.accounts.custom.keyCountStrategy', {
                    count: customChannel.keyCount,
                    strategy: customChannelKeyStrategyShortLabel(t, customChannel.keyStrategy),
                  })}
                </span>
              ) : null}
              {customChannel.remark ? (
                <span className={styles.cellMeta} title={customChannel.remark}>
                  {customChannel.remark}
                </span>
              ) : null}
            </div>
          ) : renderPluginAccountCell(provider, accountCount)}
        </div>

        <div className={styles.statusCell}>
          {customChannel ? (
            <Switch
              size="small"
              checked={customChannel.enabled}
              loading={togglingChannelId === customChannel.id}
              aria-label={t('plugins.accounts.custom.enabledToggle', {
                name: customChannel.name,
              })}
              onChange={(checked) => void handleToggleCustomChannel(customChannel, checked)}
            />
          ) : (
            <span className={`${styles.statusPill} ${
              accountCount > 0 ? styles.statusPillOn : ''
            }`}>
              {accountCount > 0
                ? t('plugins.accounts.statusSignedIn')
                : t('plugins.accounts.statusSignedOut')}
            </span>
          )}
        </div>

        <div
          className={styles.actionsCell}
          onClick={(event) => event.stopPropagation()}
        >
          {customChannel ? (
            <>
              <button
                type="button"
                className={styles.rowTextButton}
                onClick={() => setModelsChannel(customChannel)}
              >
                {t('plugins.accounts.custom.manageModels')}
              </button>
              <Tooltip title={t('plugins.accounts.custom.edit')}>
                <button
                  type="button"
                  className={styles.rowIconButton}
                  aria-label={t('plugins.accounts.custom.edit')}
                  onClick={() => openEditChannel(customChannel)}
                >
                  <Pencil size={14} aria-hidden="true" />
                </button>
              </Tooltip>
              <Dropdown
                trigger={['click']}
                menu={{
                  items: customChannelMenuItems(customChannel),
                  onClick: ({ key, domEvent }) => {
                    domEvent.stopPropagation();
                    handleCustomChannelMenu(customChannel, provider, key);
                  },
                }}
              >
                <button
                  type="button"
                  className={styles.rowIconButton}
                  aria-label={t('plugins.accounts.custom.moreActions')}
                >
                  <MoreHorizontal size={15} aria-hidden="true" />
                </button>
              </Dropdown>
            </>
          ) : (
            <>
              <button
                type="button"
                className={styles.rowTextButton}
                onClick={() => setDetailProvider(provider.id)}
              >
                <Settings2 size={13} aria-hidden="true" />
                {t('plugins.accounts.details')}
              </button>
              <Dropdown
                trigger={['click']}
                menu={{
                  items: providerMenuItems(provider, accountCount),
                  onClick: ({ key, domEvent }) => {
                    domEvent.stopPropagation();
                    handleProviderRowMenu(provider, key);
                  },
                }}
              >
                <button
                  type="button"
                  className={styles.rowIconButton}
                  aria-label={t('plugins.accounts.moreActions')}
                >
                  <MoreHorizontal size={15} aria-hidden="true" />
                </button>
              </Dropdown>
            </>
          )}
        </div>
      </div>
    );
  };

  const addToCliAccounts = React.useMemo(() => {
    if (!addToCliProvider) {
      return [];
    }
    return accounts.filter((account) => account.provider === addToCliProvider.id);
  }, [accounts, addToCliProvider]);

  const renderEmpty = () => {
    const bothFailed = Boolean(pluginLoadError && customLoadError);
    return (
      <div className={styles.empty}>
        <span className={styles.emptyIcon}>
          <Store size={22} aria-hidden="true" />
        </span>
        <div className={styles.emptyTitle}>
          {bothFailed
            ? t('plugins.accounts.emptyLoadFailedTitle')
            : t('plugins.accounts.custom.emptyTitle')}
        </div>
        <p className={styles.emptyDesc}>
          {bothFailed
            ? t('plugins.accounts.custom.emptyLoadFailedDesc')
            : t('plugins.accounts.custom.emptyDesc')}
        </p>
        <div className={styles.emptyActions}>
          <button
            type="button"
            className={`${styles.actionButton} ${styles.actionButtonPrimary}`}
            onClick={openCreateChannel}
          >
            <Plus size={15} aria-hidden="true" />
            <span>{t('plugins.accounts.custom.add')}</span>
          </button>
          <button
            type="button"
            className={styles.actionButton}
            onClick={onBrowseMarket}
          >
            <Store size={15} aria-hidden="true" />
            <span>{t('plugins.accounts.browseMarket')}</span>
          </button>
          {pluginLoadError || customLoadError ? (
            <button
              type="button"
              className={styles.actionButton}
              disabled={loading || refreshing}
              onClick={() => void loadAll(true)}
            >
              <RefreshCw
                size={15}
                className={refreshing ? styles.spin : undefined}
                aria-hidden="true"
              />
              <span>{t('common.retry')}</span>
            </button>
          ) : null}
        </div>
        {pluginLoadError ? (
          <button type="button" className={styles.textButton} onClick={onOpenRuntime}>
            {t('plugins.accounts.goRuntime')}
          </button>
        ) : null}
      </div>
    );
  };

  return (
    <div className={styles.view}>
      <div className={styles.pageHeader}>
        <div className={styles.pageHeading}>
          <h2 className={styles.pageTitle}>{t('plugins.accounts.pageTitle')}</h2>
          <p className={styles.pageSubtitle}>{t('plugins.accounts.subtitle')}</p>
        </div>
        <div className={styles.headerActions}>
          <button
            type="button"
            className={`${styles.actionButton} ${styles.actionButtonPrimary}`}
            onClick={openCreateChannel}
          >
            <Plus size={15} aria-hidden="true" />
            <span>{t('plugins.accounts.custom.add')}</span>
          </button>
          <Tooltip title={t('plugins.accounts.refresh')}>
            <button
              type="button"
              className={styles.iconButton}
              aria-label={t('plugins.accounts.refresh')}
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
          placeholder={t('plugins.accounts.searchPlaceholder')}
          aria-label={t('plugins.accounts.searchPlaceholder')}
          className={styles.searchInput}
        />
        <div className={styles.segmented} role="group" aria-label={t('plugins.accounts.sourceFilterLabel')}>
          <button
            type="button"
            className={`${styles.segmentButton} ${
              sourceFilter === 'all' ? styles.segmentButtonActive : ''
            }`}
            aria-pressed={sourceFilter === 'all'}
            onClick={() => setSourceFilter('all')}
          >
            <span>{t('plugins.accounts.source.all')}</span>
            <span className={styles.segmentCount}>{stats.channels}</span>
          </button>
          <button
            type="button"
            className={`${styles.segmentButton} ${
              sourceFilter === 'plugin' ? styles.segmentButtonActive : ''
            }`}
            aria-pressed={sourceFilter === 'plugin'}
            onClick={() => setSourceFilter('plugin')}
          >
            <span>{t('plugins.accounts.source.plugin')}</span>
            <span className={styles.segmentCount}>{stats.pluginChannels}</span>
          </button>
          <button
            type="button"
            className={`${styles.segmentButton} ${
              sourceFilter === 'custom' ? styles.segmentButtonActive : ''
            }`}
            aria-pressed={sourceFilter === 'custom'}
            onClick={() => setSourceFilter('custom')}
          >
            <span>{t('plugins.accounts.source.custom')}</span>
            <span className={styles.segmentCount}>{stats.customChannels}</span>
          </button>
        </div>
        {tagCounts.length > 0 ? (
          <Select<string>
            allowClear
            showSearch={{ optionFilterProp: 'label' }}
            value={tagFilter || undefined}
            className={styles.tagFilterSelect}
            popupMatchSelectWidth={false}
            placeholder={t('plugins.accounts.tags.filterPlaceholder')}
            aria-label={t('plugins.accounts.tags.filterLabel')}
            options={tagCounts.map(({ tag, count }) => ({
              value: tag,
              label: t('plugins.accounts.tags.filterOption', { tag, count }),
            }))}
            onChange={(value) => setTagFilter(value ?? '')}
          />
        ) : null}
        {stats.emptyPluginChannels > 0 && !accountsLoadFailed ? (
          <button
            type="button"
            className={`${styles.emptyToggle} ${
              showEmptyPlugins ? styles.emptyToggleActive : ''
            }`}
            aria-pressed={showEmptyPlugins}
            onClick={() => setShowEmptyPlugins((current) => !current)}
          >
            {showEmptyPlugins
              ? t('plugins.accounts.hideEmptyPlugins')
              : t('plugins.accounts.showEmptyPlugins', {
                count: stats.emptyPluginChannels,
              })}
          </button>
        ) : null}
        <div className={styles.filterActions}>
          <span className={styles.summaryText}>
            {t('plugins.accounts.summary', {
              channels: filteredStats.channels,
              models: filteredStats.models,
            })}
          </span>
          {filteredRows.length > 0 ? (
            <button
              type="button"
              className={`${styles.actionButton} ${styles.bulkTagsButton} ${
                bulkMode ? styles.bulkToggleActive : ''
              }`}
              aria-pressed={bulkMode}
              onClick={handleToggleBulkMode}
            >
              <TagIcon size={14} aria-hidden="true" />
              <span>{t('plugins.accounts.tags.bulk.button')}</span>
            </button>
          ) : null}
        </div>
      </div>

      {bulkMode ? (
        <div
          className={styles.bulkBar}
          role="region"
          aria-label={t('plugins.accounts.tags.bulk.button')}
        >
          <Checkbox
            checked={allFilteredSelected}
            indeterminate={someFilteredSelected}
            onChange={(event) => handleToggleFilteredSelection(event.target.checked)}
          >
            {t('plugins.accounts.tags.bulk.selectAll')}
          </Checkbox>
          <span className={styles.bulkBarCount}>
            {t('plugins.accounts.tags.bulk.selected', { count: selectedRows.length })}
          </span>
          <div className={styles.bulkBarActions}>
            <button
              type="button"
              className={`${styles.actionButton} ${styles.actionButtonPrimary}`}
              disabled={selectedRows.length === 0}
              onClick={() => setBulkTagsOpen(true)}
            >
              <TagIcon size={14} aria-hidden="true" />
              <span>{t('plugins.accounts.tags.bulk.manage')}</span>
            </button>
            <button
              type="button"
              className={styles.actionButton}
              onClick={handleExitBulkMode}
            >
              {t('plugins.accounts.tags.bulk.exit')}
            </button>
          </div>
        </div>
      ) : null}

      {pluginLoadError ? (
        <div className={styles.noticeWarning} role="alert">
          <TriangleAlert size={15} aria-hidden="true" />
          <span className={styles.noticeText}>
            {t('plugins.accounts.pluginLoadFailed', { error: pluginLoadError })}
          </span>
          <button
            type="button"
            className={styles.textButton}
            disabled={refreshing}
            onClick={() => void loadAll(true)}
          >
            {t('common.retry')}
          </button>
        </div>
      ) : null}

      {customLoadError ? (
        <div className={styles.noticeWarning} role="alert">
          <CircleAlert size={15} aria-hidden="true" />
          <span className={styles.noticeText}>
            {t('plugins.accounts.custom.loadFailed', { error: customLoadError })}
          </span>
          <button
            type="button"
            className={styles.textButton}
            disabled={refreshing}
            onClick={() => void loadAll(true)}
          >
            {t('common.retry')}
          </button>
        </div>
      ) : null}

      {loading && rows.length === 0 ? (
        <div className={styles.loading}>
          <Spin size="small" />
          <span>{t('common.loading')}</span>
        </div>
      ) : null}

      {!loading && rows.length === 0 ? renderEmpty() : null}

      {!loading && rows.length > 0 && filteredRows.length === 0 ? (
        <div className={styles.inlineEmpty}>
          {t('plugins.accounts.filteredEmpty')}
        </div>
      ) : null}

      {filteredRows.length > 0 ? (
        <div className={styles.tableScroll} role="region" aria-label={t('plugins.accounts.providersTitle')}>
          <div className={`${styles.tableHeader} ${bulkMode ? styles.tableHeaderBulk : ''}`}>
            {bulkMode ? (
              <span className={styles.bulkCheckboxCell}>
                <Checkbox
                  checked={allFilteredSelected}
                  indeterminate={someFilteredSelected}
                  aria-label={t('plugins.accounts.tags.bulk.selectAll')}
                  onChange={(event) => handleToggleFilteredSelection(event.target.checked)}
                />
              </span>
            ) : null}
            <span>{t('plugins.accounts.table.channel')}</span>
            <span>{t('plugins.accounts.table.source')}</span>
            <span>{t('plugins.accounts.table.tags')}</span>
            <span>{t('plugins.accounts.table.endpoints')}</span>
            <span>{t('plugins.accounts.table.account')}</span>
            <span>{t('plugins.accounts.table.status')}</span>
            <span className={styles.tableHeaderActions}>
              {t('plugins.accounts.table.actions')}
            </span>
          </div>
          {filteredRows.map(renderRow)}
        </div>
      ) : null}

      <PluginProviderDetailDrawer
        open={active && Boolean(selectedPluginProvider)}
        provider={selectedPluginProvider}
        accounts={accounts}
        installedPlugins={installedPlugins}
        allTags={allTags}
        providerActions={providerMenuActions}
        onTriggerAction={onTriggerAction}
        panels={panels}
        onPanelOptionsChanged={onPanelOptionsChanged}
        onOpenInstall={onOpenInstall}
        onDataChanged={onDataChanged}
        onAccountsChanged={reloadAccounts}
        onProvidersChanged={reloadPluginProviders}
        onProviderAutoCheckinChanged={(providerId, enabled) => {
          setPluginProviders((current) => current.map((provider) => (
            provider.id === providerId
              ? { ...provider, autoCheckin: enabled }
              : provider
          )));
        }}
        onProviderAccountStrategyChanged={(providerId, strategy) => {
          setPluginProviders((current) => current.map((provider) => (
            provider.id === providerId
              ? { ...provider, accountStrategy: strategy }
              : provider
          )));
        }}
        onProviderTagsChanged={(providerId, tags) => {
          setPluginProviders((current) => current.map((provider) => (
            provider.id === providerId
              ? { ...provider, tags }
              : provider
          )));
        }}
        onAccountsReordered={(providerId, nextAccounts) => {
          setAccounts((current) => [
            ...current.filter((account) => account.provider !== providerId),
            ...nextAccounts.filter((account) => account.provider === providerId),
          ]);
        }}
        onOpenModelTest={(provider) => setTestProvider(provider)}
        onClose={() => setDetailProvider(null)}
        usageRefreshNonce={usageRefreshNonce}
      />

      <PluginProviderTestModal
        open={active && Boolean(testProvider)}
        provider={testProvider}
        onClose={() => setTestProvider(null)}
      />

      <CustomChannelEditorModal
        open={active && editorOpen}
        channel={editorChannel}
        allTags={allTags}
        onClose={closeEditor}
        onSaved={handleEditorSaved}
      />

      <ChannelBulkTagsModal
        open={active && bulkTagsOpen && selectedRows.length > 0}
        selectedRows={selectedRows}
        allTags={allTags}
        onClose={() => setBulkTagsOpen(false)}
        onApplied={handleBulkTagsApplied}
      />

      <CustomChannelModelsModal
        open={active && Boolean(modelsChannel)}
        channel={modelsChannel}
        onClose={() => setModelsChannel(null)}
        onSaved={handleModelsSaved}
      />

      <CustomChannelTestModal
        open={active && Boolean(testChannel)}
        channel={testChannel}
        onClose={() => setTestChannel(null)}
        onSaved={handleCustomChannelModalSaved}
      />

      <CustomChannelOverrideModal
        open={active && Boolean(overrideChannel)}
        channel={overrideChannel}
        onClose={() => setOverrideChannel(null)}
        onSaved={handleCustomChannelModalSaved}
      />

      <CustomChannelTransformModal
        open={active && Boolean(transformChannel)}
        channel={transformChannel}
        onClose={() => setTransformChannel(null)}
        onSaved={handleCustomChannelModalSaved}
      />

      <CustomChannelEndpointsModal
        open={active && Boolean(endpointsChannel)}
        channel={endpointsChannel}
        onClose={() => setEndpointsChannel(null)}
        onSaved={handleCustomChannelModalSaved}
      />

      <CustomChannelKeysModal
        open={active && Boolean(keysChannel)}
        channel={keysChannel}
        onClose={() => setKeysChannel(null)}
        onSaved={handleCustomChannelModalSaved}
      />

      <AddPluginToCliModal
        open={active && Boolean(addToCliProvider)}
        provider={addToCliProvider}
        accounts={addToCliAccounts}
        onClose={() => setAddToCliProvider(null)}
      />
    </div>
  );
};

export default PluginAccountsView;
