import React from 'react';
import { listen } from '@tauri-apps/api/event';
import {
  App,
  Checkbox,
  Dropdown,
  Spin,
  Tooltip,
  type MenuProps,
} from '@/ui';
import {
  ArrowDown,
  ArrowDownAZ,
  ArrowLeftRight,
  ArrowUp,
  ArrowUpAZ,
  ArrowUpDown,
  Boxes,
  CalendarCheck,
  Check,
  ChevronDown,
  CircleAlert,
  Gauge,
  GripVertical,
  KeyRound,
  Loader2,
  MoreHorizontal,
  Pencil,
  Play,
  Plug,
  Plus,
  RefreshCw,
  Send,
  Settings2,
  SlidersHorizontal,
  Store,
  Tag as TagIcon,
  Trash2,
  TriangleAlert,
  Wallet,
  X,
} from 'lucide-react';
import { useTranslation } from 'react-i18next';
import { useSearchParams } from 'react-router-dom';
import {
  DndContext,
  closestCenter,
  KeyboardSensor,
  PointerSensor,
  useSensor,
  useSensors,
  type DragEndEvent,
} from '@dnd-kit/core';
import {
  SortableContext,
  sortableKeyboardCoordinates,
  useSortable,
  verticalListSortingStrategy,
} from '@dnd-kit/sortable';
import { restrictToVerticalAxis } from '@dnd-kit/modifiers';
import { CSS } from '@dnd-kit/utilities';
import { useProxyProfiles } from '@/features/settings/hooks/useProxyProfiles';
import { AppSwitch } from '@/components/common/AppSwitch';
import {
  ResizableGridHeaderCell,
  useResizableColumns,
} from '@/components/common/TableColumnResize';
import {
  formatProxyAddress,
  formatProxySelectionBadge,
  type ProxySelectionBadgeLabels,
} from '@/features/settings/utils/proxyPoolHelpers';
import {
  checkinPluginAccount,
  deleteCustomChannel,
  getCheckinSnapshot,
  listChannelRateLimitStatuses,
  listCustomChannels,
  listCustomChannelQuotas,
  listPluginAccounts,
  refreshCustomChannelUsage,
  setPluginChannelSort,
  updateCustomChannel,
  type BulkManageChannelTagsResult,
  type ChannelModelRateLimitRule,
  type ChannelQuotaRecord,
  type ChannelRateLimitConfig,
  type ChannelRateLimitStatus,
  type CheckinAccountSlotView,
  type CheckinChangedEventPayload,
  type CheckinScheduleSnapshot,
  type CustomChannelView,
  type InstalledPluginRecord,
  type PluginAccountSummary,
  type PluginCheckinResult,
  type PluginListSortMode,
  type PluginListSortState,
  type PluginProviderRow,
  type ProxySelection,
  type ModelRateLimitStatus,
  type RegisteredPluginAction,
  type RegisteredPluginPanel,
} from '@/services';
import {
  buildChannelTableGridLayout,
  CHANNEL_TABLE_COLUMN_SPECS,
  collectAllChannelTags,
  collectChannelModelOptions,
  collectChannelStatusCounts,
  collectChannelTagCounts,
  computeChannelStats,
  countEnabledCustomChannelApiKeys,
  customChannelKeyStrategyShortLabel,
  customChannelToProviderRow,
  DEFAULT_CHANNEL_COLUMN_VISIBILITY,
  filterChannelRows,
  formatCustomChannelKeyPreview,
  getChannelRowTags,
  getCustomChannelOrigin,
  maskCustomChannelApiKey,
  normalizeChannelColumnVisibility,
  normalizePluginListSortMode,
  normalizePluginOrderIds,
  reorderIdsByDrag,
  resolveCustomChannelSupportedProtocols,
  resolvePluginProviderSupportedProtocols,
  sortChannelRows,
  summarizeCustomChannelQuota,
  summarizePluginChannelQuota,
  type ChannelColumnVisibility,
  type ChannelListRow,
  type ChannelOptionalColumnKey,
  type ChannelQuotaSummary,
  type ChannelResizableColumnKey,
  type ChannelSourceFilter,
  type ChannelStatusFilterValue,
} from '../utils/customChannelHelpers';
import {
  formatPluginError,
  getPluginPageTitle,
  pluginModelSupportsTest,
} from '../utils/pluginFormatters';
import {
  resolvePlanProviderWindow,
  summarizeCheckinHeaderBadge,
} from '../utils/checkinHelpers';
import {
  formatModelRuleSummaryChips,
  formatRateLimitSummaryChips,
  formatResetCountdown,
  formatSubjectRateLimitChips,
  getRateLimitSeverity,
  hasActiveRateLimit,
  type RateLimitSummaryChip,
} from '../utils/rateLimitHelpers';
import {
  invalidatePluginProvidersCache,
  loadPluginProvidersShared,
  refreshPluginProvidersShared,
} from '../utils/providerCache';
import {
  buildLoadingPluginPlaceholderRows,
  buildProviderPreviewSnapshots,
  loadProviderPreviewSnapshots,
  saveProviderPreviewSnapshots,
  type PluginProviderPreviewSnapshot,
} from '../utils/providerPreviewCache';
import {
  countActivePluginAccounts,
  pruneDisabledPluginProviders,
} from '../utils/pluginProviderSync';
import {
  DEFAULT_PLUGIN_TABLE_PAGE_SIZE,
  normalizePluginTablePageSize,
  paginateItems,
  type PluginTablePageSize,
} from '../utils/tablePagination';
import AddChannelOrAccountModal from './AddChannelOrAccountModal';
import AddPluginToCliModal from './AddPluginToCliModal';
import ChannelBulkTagsModal from './ChannelBulkTagsModal';
import ChannelColumnSettings, {
  type TableColumnSettingItem,
} from './ChannelColumnSettings';
import ChannelFacetedFilter, { type FacetedFilterOption } from './ChannelFacetedFilter';
import facetedStyles from './ChannelFacetedFilter.module.less';
import CheckinOrchestrationModal from './CheckinOrchestrationModal';
import ChannelRateLimitModal from './ChannelRateLimitModal';
import CustomChannelEditorModal from './CustomChannelEditorModal';
import CustomChannelEndpointsModal from './CustomChannelEndpointsModal';
import CustomChannelKeysModal from './CustomChannelKeysModal';
import CustomChannelModelsModal from './CustomChannelModelsModal';
import CustomChannelOverrideModal, {
  type CustomChannelOverrideSaveResult,
  type CustomChannelOverrideTarget,
} from './CustomChannelOverrideModal';
import CustomChannelTestModal from './CustomChannelTestModal';
import CustomChannelTransformModal, {
  type CustomChannelTransformSaveResult,
  type CustomChannelTransformTarget,
} from './CustomChannelTransformModal';
import CustomChannelUsageModal from './CustomChannelUsageModal';
import EndpointProtocolBadges from './EndpointProtocolBadges';
import PluginIcon from './PluginIcon';
import PluginLoginModal from './PluginLoginModal';
import PluginSearchInput from './PluginSearchInput';
import PluginProviderDetailDrawer from './PluginProviderDetailDrawer';
import PluginProviderTestModal from './PluginProviderTestModal';
import PluginTablePagination from './PluginTablePagination';
import styles from './PluginAccountsView.module.less';

interface PluginAccountsViewProps {
  active: boolean;
  refreshKey: number;
  installedPlugins: InstalledPluginRecord[];
  /** True once the parent resolved the installed list at least once. */
  installedPluginsLoaded?: boolean;
  /** Bumped after the parent's debounced provider prefetch warmed the cache. */
  providersPrefetchedSeq?: number;
  /** Report the active plugin account count for the sidebar badge. */
  onActivePluginAccountCountChange?: (count: number | null) => void;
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
  /** Custom-channel-only mutations; must not invalidate plugin provider cache. */
  onCustomChannelsChanged?: () => Promise<void>;
  onBrowseMarket: () => void;
  onOpenRuntime: () => void;
  /** Persisted channel sort mode; defaults to `'default'` when omitted. */
  channelSortMode?: PluginListSortMode;
  /** Persisted custom channel order (channel ids). */
  channelOrder?: string[];
  /** Persisted per-channel tags keyed by provider id for instant placeholders. */
  providerTags?: Readonly<Record<string, string[]>>;
  /** Persisted per-channel proxy selections keyed by provider id. */
  providerProxies?: Readonly<Record<string, ProxySelection>>;
  /** Persisted per-channel rate limit configs keyed by provider id. */
  providerRateLimits?: Readonly<Record<string, ChannelRateLimitConfig>>;
  /** Optimistically sync parent settings after a sort or drag reorder. */
  onChannelSortChange?: (next: PluginListSortState) => void;
}

interface SortableChannelRowProps {
  rowId: string;
  draggable: boolean;
  loading?: boolean;
  dragHandleLabel: string;
  gridStyle: React.CSSProperties;
  onClick: (event: React.MouseEvent<HTMLDivElement>) => void;
  children: (dragHandle: React.ReactNode) => React.ReactNode;
}

/** One draggable channel row; only the 28px handle activates dragging. */
const SortableChannelRow: React.FC<SortableChannelRowProps> = ({
  rowId,
  draggable,
  loading = false,
  dragHandleLabel,
  gridStyle,
  onClick,
  children,
}) => {
  const {
    attributes,
    listeners,
    setNodeRef,
    setActivatorNodeRef,
    transform,
    transition,
    isDragging,
  } = useSortable({
    id: rowId,
    disabled: { draggable: !draggable, droppable: !draggable },
  });

  return (
    <div
      ref={setNodeRef}
      className={`${styles.tableRow}${isDragging ? ` ${styles.tableRowDragging}` : ''}${
        loading ? ` ${styles.tableRowLoading}` : ''
      }`}
      aria-busy={loading ? 'true' : undefined}
      style={{
        ...gridStyle,
        transform: CSS.Transform.toString(transform),
        transition,
      }}
      onClick={onClick}
    >
      {children(
        <button
          ref={setActivatorNodeRef}
          type="button"
          className={styles.rowDragHandle}
          aria-label={dragHandleLabel}
          {...attributes}
          {...listeners}
          disabled={!draggable}
          tabIndex={draggable ? attributes.tabIndex : -1}
          onClick={(event) => event.stopPropagation()}
        >
          <GripVertical size={14} aria-hidden="true" />
        </button>,
      )}
    </div>
  );
};

function renderPluginSortIcon(
  mode: PluginListSortMode,
  size: number,
  className?: string,
): React.ReactNode {
  if (mode === 'name_asc') {
    return <ArrowDownAZ size={size} className={className} aria-hidden="true" />;
  }
  if (mode === 'name_desc') {
    return <ArrowUpAZ size={size} className={className} aria-hidden="true" />;
  }
  return <ArrowUpDown size={size} className={className} aria-hidden="true" />;
}

function renderSortMenuCheck(active: boolean): React.ReactNode {
  return active
    ? <Check size={13} className={styles.sortMenuCheck} aria-hidden="true" />
    : <span className={styles.sortMenuCheckSlot} aria-hidden="true" />;
}

const SEARCH_DEBOUNCE_MS = 150;
const COLUMN_VISIBILITY_STORAGE_KEY = 'ai-toolbox:plugin-accounts:column-visibility';
const COLUMN_WIDTHS_STORAGE_KEY = 'ai-toolbox:plugin-accounts:column-widths';
const PAGE_SIZE_STORAGE_KEY = 'ai-toolbox:plugin-accounts:page-size';

function loadStoredColumnVisibility(): ChannelColumnVisibility {
  try {
    const stored = window.localStorage.getItem(COLUMN_VISIBILITY_STORAGE_KEY);
    if (!stored) {
      return { ...DEFAULT_CHANNEL_COLUMN_VISIBILITY };
    }
    return normalizeChannelColumnVisibility(JSON.parse(stored));
  } catch {
    return { ...DEFAULT_CHANNEL_COLUMN_VISIBILITY };
  }
}

function loadStoredPageSize(): PluginTablePageSize {
  try {
    return normalizePluginTablePageSize(
      window.localStorage.getItem(PAGE_SIZE_STORAGE_KEY),
    );
  } catch {
    return DEFAULT_PLUGIN_TABLE_PAGE_SIZE;
  }
}

function isValidStatusFilterValue(value: string): value is ChannelStatusFilterValue {
  return value === 'active' || value === 'disabled' || value === 'unsigned';
}

const PluginAccountsView: React.FC<PluginAccountsViewProps> = ({
  active,
  refreshKey,
  installedPlugins,
  installedPluginsLoaded = false,
  providersPrefetchedSeq,
  onActivePluginAccountCountChange,
  hasProviderPlugins,
  providerActions,
  onTriggerAction,
  panels,
  onPanelOptionsChanged,
  onOpenInstall,
  onDataChanged,
  onCustomChannelsChanged,
  onBrowseMarket,
  onOpenRuntime,
  channelSortMode,
  channelOrder,
  providerTags,
  providerProxies,
  providerRateLimits,
  onChannelSortChange,
}) => {
  const { t, i18n } = useTranslation();
  const { message, modal } = App.useApp();
  const [searchParams, setSearchParams] = useSearchParams();

  const [pluginProviders, setPluginProviders] = React.useState<PluginProviderRow[]>([]);
  const [previewSnapshots, setPreviewSnapshots] = React.useState<PluginProviderPreviewSnapshot[]>(
    () => loadProviderPreviewSnapshots(),
  );
  const [customChannels, setCustomChannels] = React.useState<CustomChannelView[]>([]);
  const [accounts, setAccounts] = React.useState<PluginAccountSummary[]>([]);
  const [loading, setLoading] = React.useState(true);
  const [refreshing, setRefreshing] = React.useState(false);
  const [providersSyncing, setProvidersSyncing] = React.useState(false);
  const [providersLoaded, setProvidersLoaded] = React.useState(false);
  const [pluginLoadError, setPluginLoadError] = React.useState<string | null>(null);
  const [customLoadError, setCustomLoadError] = React.useState<string | null>(null);
  const [accountsLoadFailed, setAccountsLoadFailed] = React.useState(false);
  const [searchInput, setSearchInput] = React.useState('');
  const [search, setSearch] = React.useState('');
  const [sourceFilter, setSourceFilter] = React.useState<ChannelSourceFilter>('all');
  const [statusFilter, setStatusFilter] = React.useState<ChannelStatusFilterValue[]>([]);
  const [tagFilter, setTagFilter] = React.useState('');
  const [modelFilter, setModelFilter] = React.useState('');
  const [columnVisibility, setColumnVisibility] = React.useState<ChannelColumnVisibility>(
    () => loadStoredColumnVisibility(),
  );
  const {
    columnWidths,
    resizingKey,
    startResize,
    resetColumnWidth,
  } = useResizableColumns<ChannelResizableColumnKey>({
    storageKey: COLUMN_WIDTHS_STORAGE_KEY,
    specs: CHANNEL_TABLE_COLUMN_SPECS,
  });
  const [page, setPage] = React.useState(1);
  const [pageSize, setPageSize] = React.useState<PluginTablePageSize>(
    () => loadStoredPageSize(),
  );
  const [showEmptyPlugins, setShowEmptyPlugins] = React.useState(false);
  const [bulkMode, setBulkMode] = React.useState(false);
  const [reorderMode, setReorderMode] = React.useState(false);
  const [selectedChannelIds, setSelectedChannelIds] = React.useState<Set<string>>(
    () => new Set(),
  );
  const [bulkTagsOpen, setBulkTagsOpen] = React.useState(false);
  const [pickerOpen, setPickerOpen] = React.useState(false);
  const [editorOpen, setEditorOpen] = React.useState(false);
  const [editorChannel, setEditorChannel] = React.useState<CustomChannelView | null>(null);
  const [editorInitialPresetId, setEditorInitialPresetId] = React.useState<string | null>(null);
  const [directLoginProvider, setDirectLoginProvider] = React.useState<PluginProviderRow | null>(
    null,
  );
  const [modelsChannel, setModelsChannel] = React.useState<CustomChannelView | null>(null);
  const [testChannel, setTestChannel] = React.useState<CustomChannelView | null>(null);
  const [testProvider, setTestProvider] = React.useState<PluginProviderRow | null>(null);
  const [overrideTarget, setOverrideTarget] = React.useState<CustomChannelOverrideTarget | null>(
    null,
  );
  const [transformTarget, setTransformTarget] = React.useState<CustomChannelTransformTarget | null>(
    null,
  );
  const [endpointsChannel, setEndpointsChannel] = React.useState<CustomChannelView | null>(null);
  const [keysChannel, setKeysChannel] = React.useState<CustomChannelView | null>(null);
  const [usageChannel, setUsageChannel] = React.useState<CustomChannelView | null>(null);
  const [quotaRecordsByChannelId, setQuotaRecordsByChannelId] = React.useState<
    Map<string, ChannelQuotaRecord>
  >(() => new Map());
  const [rateLimitStatuses, setRateLimitStatuses] = React.useState<
    Record<string, ChannelRateLimitStatus>
  >({});
  const [rateLimitTarget, setRateLimitTarget] = React.useState<{
    channelId: string;
    channelName: string;
    credentialLabel: 'account' | 'apiKey';
    kind: 'custom' | 'plugin';
    config: ChannelRateLimitConfig | null;
    availableModels: Array<{ id: string; name?: string; apiId?: string }>;
  } | null>(null);
  const rateLimitStatusSeqRef = React.useRef(0);
  const [refreshingQuotaChannelIds, setRefreshingQuotaChannelIds] = React.useState<Set<string>>(
    () => new Set(),
  );
  const [addToCliProvider, setAddToCliProvider] = React.useState<PluginProviderRow | null>(null);
  const [togglingChannelId, setTogglingChannelId] = React.useState<string | null>(null);
  const [modelsRefreshing, setModelsRefreshing] = React.useState(false);
  const [checkinProviderId, setCheckinProviderId] = React.useState<string | null>(null);
  const [checkinOpen, setCheckinOpen] = React.useState(false);
  const [checkinSnapshot, setCheckinSnapshot] = React.useState<CheckinScheduleSnapshot | null>(
    null,
  );
  const [checkinSnapshotLoading, setCheckinSnapshotLoading] = React.useState(false);
  const [checkinSnapshotError, setCheckinSnapshotError] = React.useState<string | null>(null);
  const [usageRefreshNonce, setUsageRefreshNonce] = React.useState(0);
  const [reorderingChannels, setReorderingChannels] = React.useState(false);
  const [localChannelSort, setLocalChannelSort] = React.useState<PluginListSortState>({
    sortMode: 'default',
    order: [],
  });
  const channelSortRequestSeqRef = React.useRef(0);
  const loadSeqRef = React.useRef(0);
  const providerRequestSeqRef = React.useRef(0);
  const pluginProvidersRef = React.useRef<PluginProviderRow[]>([]);
  const installedPluginsRef = React.useRef<InstalledPluginRecord[]>(installedPlugins);
  const installedPluginsLoadedRef = React.useRef(installedPluginsLoaded);
  const activeRef = React.useRef(active);
  const lastAdoptedPrefetchSeqRef = React.useRef(0);
  const checkinSnapshotRef = React.useRef<CheckinScheduleSnapshot | null>(null);
  const checkinSnapshotSeqRef = React.useRef(0);

  React.useEffect(() => {
    pluginProvidersRef.current = pluginProviders;
  }, [pluginProviders]);

  // Keep the preview cache aligned with real provider rows. Gated on
  // `providersLoaded` so a failed cold-start probe keeps the previous cache
  // available for retry placeholders instead of wiping it with `[]`.
  React.useEffect(() => {
    if (!providersLoaded) {
      return;
    }
    setPreviewSnapshots(buildProviderPreviewSnapshots(pluginProviders));
    saveProviderPreviewSnapshots(pluginProviders);
  }, [pluginProviders, providersLoaded]);

  React.useLayoutEffect(() => {
    installedPluginsRef.current = installedPlugins;
    installedPluginsLoadedRef.current = installedPluginsLoaded;
  }, [installedPlugins, installedPluginsLoaded]);

  React.useLayoutEffect(() => {
    activeRef.current = active;
  }, [active]);

  React.useEffect(() => {
    const timer = window.setTimeout(() => setSearch(searchInput.trim()), SEARCH_DEBOUNCE_MS);
    return () => window.clearTimeout(timer);
  }, [searchInput]);

  const providerMenuActions = React.useMemo(
    () => (providerActions ?? []).filter((action) => action.menu === 'provider'),
    [providerActions],
  );

  const {
    profiles: proxyProfiles,
    loading: proxyProfilesLoading,
    loaded: proxyProfilesLoaded,
    loadFailed: proxyProfilesLoadFailed,
  } = useProxyProfiles(active && columnVisibility.proxy);

  const resolvedChannelSortMode = normalizePluginListSortMode(
    channelSortMode ?? localChannelSort.sortMode,
  );
  const resolvedChannelOrder = React.useMemo(
    () => normalizePluginOrderIds(channelOrder ?? localChannelSort.order),
    [channelOrder, localChannelSort.order],
  );
  const applyChannelSortChange = React.useCallback((next: PluginListSortState) => {
    setLocalChannelSort(next);
    onChannelSortChange?.(next);
  }, [onChannelSortChange]);
  const channelSensors = useSensors(
    useSensor(PointerSensor, { activationConstraint: { distance: 5 } }),
    useSensor(KeyboardSensor, { coordinateGetter: sortableKeyboardCoordinates }),
  );

  const tableProxyBadgeLabels = React.useMemo<ProxySelectionBadgeLabels>(() => ({
    inherit: t('plugins.accounts.proxy.followApp'),
    system: t('plugins.channelProxy.modeSystem'),
    direct: t('plugins.channelProxy.modeDirect'),
    profile: t('plugins.accounts.proxy.badgeProfile'),
    profileDisabled: t('plugins.accounts.proxy.badgeProfileDisabled'),
    profileMissing: t('plugins.accounts.proxy.badgeProfileMissing'),
  }), [t]);

  const rateLimitChipLabels = React.useMemo(() => ({
    concurrency: t('plugins.accounts.rateLimit.dimension.concurrency'),
    modelRules: t('plugins.accounts.rateLimit.modelRulesChip'),
  }), [t]);

  const reloadRateLimitStatuses = React.useCallback(async () => {
    const seq = rateLimitStatusSeqRef.current + 1;
    rateLimitStatusSeqRef.current = seq;
    try {
      const next = await listChannelRateLimitStatuses();
      if (seq !== rateLimitStatusSeqRef.current) {
        return;
      }
      setRateLimitStatuses(next ?? {});
    } catch {
      // Live counters are optional decoration; keep the table working silently.
    }
  }, []);

  const reloadCheckinSnapshot = React.useCallback(async () => {
    const seq = checkinSnapshotSeqRef.current + 1;
    checkinSnapshotSeqRef.current = seq;
    if (!checkinSnapshotRef.current) {
      setCheckinSnapshotLoading(true);
    }
    setCheckinSnapshotError(null);
    try {
      const next = await getCheckinSnapshot();
      if (seq !== checkinSnapshotSeqRef.current) {
        return;
      }
      checkinSnapshotRef.current = next;
      setCheckinSnapshot(next);
      setCheckinSnapshotError(null);
      const enabledProviderIds = new Set<string>();
      for (const overview of next.plans) {
        if (!overview.plan.enabled) {
          continue;
        }
        for (const planProvider of overview.plan.providers) {
          const providerId = planProvider.providerId.trim();
          if (providerId) {
            enabledProviderIds.add(providerId);
          }
        }
      }
      // Plan edits are also reflected back onto provider rows; patch locally so
      // the drawer and table stay in sync without a slow model probe.
      setPluginProviders((current) => {
        let changed = false;
        const updated = current.map((provider) => {
          if (!provider.checkin) {
            return provider;
          }
          const shouldEnable = enabledProviderIds.has(provider.id);
          if (Boolean(provider.autoCheckin) === shouldEnable) {
            return provider;
          }
          changed = true;
          return { ...provider, autoCheckin: shouldEnable };
        });
        return changed ? updated : current;
      });
    } catch (error) {
      if (seq !== checkinSnapshotSeqRef.current) {
        return;
      }
      setCheckinSnapshotError(formatPluginError(error));
    } finally {
      if (seq === checkinSnapshotSeqRef.current) {
        setCheckinSnapshotLoading(false);
      }
    }
  }, []);

  const loadAll = React.useCallback(async (manual: boolean) => {
    const seq = loadSeqRef.current + 1;
    loadSeqRef.current = seq;
    if (manual) {
      setRefreshing(true);
    } else {
      // A newer background load supersedes any in-flight manual refresh, so
      // make sure its spinner cannot get stuck when that stale call bails out.
      setRefreshing(false);
      setLoading(true);
    }

    // Slow lane: one Bun `providers` RPC that runs every plugin's upstream
    // models hook. Start it together with the fast lane, but let it land on
    // its own so local data never waits for the network.
    const providerSeq = providerRequestSeqRef.current + 1;
    providerRequestSeqRef.current = providerSeq;
    void reloadCheckinSnapshot();
    const providersPromise = hasProviderPlugins
      ? loadPluginProvidersShared(manual)
      : Promise.resolve<PluginProviderRow[]>([]);
    setProvidersSyncing(hasProviderPlugins);
    const slowLane = providersPromise.then(
      (rows) => {
        if (providerSeq === providerRequestSeqRef.current) {
          setProvidersSyncing(false);
        }
        if (seq !== loadSeqRef.current || providerSeq !== providerRequestSeqRef.current) {
          return { error: null as string | null };
        }
        setPluginProviders(pruneDisabledPluginProviders(
          rows,
          installedPluginsRef.current,
          installedPluginsLoadedRef.current,
        ));
        setPluginLoadError(null);
        if (hasProviderPlugins) {
          setProvidersLoaded(true);
          // The check-in snapshot may have loaded before this fresh provider
          // listing was cached on the backend. Re-read it once if it still
          // references a plan provider missing from the listing so historical
          // orphans and dynamic plugins converge immediately.
          const snapshot = checkinSnapshotRef.current;
          const fetchedProviderIds = new Set(rows.map((row) => row.id.trim()));
          const hasMissingPlanProvider = snapshot?.plans.some((overview) =>
            overview.plan.providers.some((planProvider) => {
              const providerId = planProvider.providerId.trim();
              return providerId !== '' && !fetchedProviderIds.has(providerId);
            }),
          ) ?? false;
          if (hasMissingPlanProvider) {
            void reloadCheckinSnapshot();
          }
        }
        if (!manual) {
          setLoading(false);
        }
        return { error: null as string | null };
      },
      (error) => {
        if (providerSeq === providerRequestSeqRef.current) {
          setProvidersSyncing(false);
        }
        if (seq !== loadSeqRef.current || providerSeq !== providerRequestSeqRef.current) {
          return { error: null as string | null };
        }
        let nextPluginError: string | null = null;
        if (hasProviderPlugins) {
          nextPluginError = formatPluginError(error);
          setPluginLoadError(nextPluginError);
          // Never keep rows of a disabled or uninstalled plugin on screen just
          // because the slow probe failed.
          setPluginProviders((current) => pruneDisabledPluginProviders(
            current,
            installedPluginsRef.current,
            installedPluginsLoadedRef.current,
          ));
        } else {
          setPluginProviders([]);
          setPluginLoadError(null);
        }
        if (!manual) {
          setLoading(false);
        }
        return { error: nextPluginError };
      },
    );

    // Fast lane: local SQLite queries (~5ms) for custom channels, accounts,
    // quota snapshots and live rate limit counters.
    const [customResult, accountsResult, quotasResult, rateLimitsResult] = await Promise.allSettled([
      listCustomChannels(),
      listPluginAccounts(),
      listCustomChannelQuotas(),
      listChannelRateLimitStatuses(),
    ]);
    if (seq !== loadSeqRef.current) {
      return;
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

    if (quotasResult.status === 'fulfilled') {
      setQuotaRecordsByChannelId(new Map(
        quotasResult.value.map((record) => [record.channelId, record]),
      ));
    }

    if (rateLimitsResult.status === 'fulfilled') {
      setRateLimitStatuses(rateLimitsResult.value ?? {});
    }

    if (!manual) {
      // Reveal the page as soon as local data lands when there is already
      // something to show (custom channels, cached providers, or installed
      // plugin manifests ready to render loading placeholder rows). A cold
      // plugin-only start without manifests keeps the spinner until the slow
      // probe returns so the empty state does not flash.
      const hasCustomChannels =
        customResult.status === 'fulfilled' && customResult.value.length > 0;
      if (
        !hasProviderPlugins
        || hasCustomChannels
        || pluginProvidersRef.current.length > 0
        || (installedPluginsLoadedRef.current && hasProviderPlugins)
      ) {
        setLoading(false);
      }
    }

    const slowResult = await slowLane;
    if (!manual || seq !== loadSeqRef.current) {
      return;
    }
    if (slowResult.error) {
      message.warning(
        t('plugins.accounts.pluginLoadFailed', { error: slowResult.error }),
      );
    } else if (nextCustomError) {
      message.warning(
        t('plugins.accounts.custom.loadFailed', { error: nextCustomError }),
      );
    } else {
      message.success(t('plugins.page.notice.refreshed'));
    }
    setRefreshing(false);
    // A manual refresh may have superseded an in-flight background load whose
    // completion path sets `loading=false`; clear it here too so the page
    // spinner cannot stay stuck.
    setLoading(false);
  }, [hasProviderPlugins, message, reloadCheckinSnapshot, t]);

  React.useEffect(() => {
    if (!active) {
      return;
    }
    void loadAll(false);
  }, [active, loadAll, refreshKey]);

  // Drop plugin channels the moment the installed list says their plugin was
  // disabled or uninstalled, even while this keep-alive stage is hidden.
  React.useEffect(() => {
    if (!installedPluginsLoaded) {
      return;
    }
    setPluginProviders((current) => pruneDisabledPluginProviders(
      current,
      installedPlugins,
      true,
    ));
    if (!hasProviderPlugins) {
      setPluginLoadError(null);
    }
    const isStillActive = (provider: PluginProviderRow | null): boolean => (
      provider === null
      || pruneDisabledPluginProviders([provider], installedPlugins, true).length > 0
    );
    setTestProvider((current) => (isStillActive(current) ? current : null));
    setDirectLoginProvider((current) => (isStillActive(current) ? current : null));
    setAddToCliProvider((current) => (isStillActive(current) ? current : null));
  }, [hasProviderPlugins, installedPlugins, installedPluginsLoaded]);

  // The parent's debounced prefetch warms the shared provider cache while this
  // tab is hidden. Adopt those rows without starting another host probe. Only
  // an actually new prefetch sequence triggers adoption; switching away from
  // the tab must never cancel an in-flight request or start a probe.
  React.useEffect(() => {
    if (!providersPrefetchedSeq) {
      return;
    }
    if (providersPrefetchedSeq === lastAdoptedPrefetchSeqRef.current) {
      return;
    }
    lastAdoptedPrefetchSeqRef.current = providersPrefetchedSeq;
    if (activeRef.current || !hasProviderPlugins) {
      return;
    }
    let disposed = false;
    const providerSeq = providerRequestSeqRef.current + 1;
    providerRequestSeqRef.current = providerSeq;
    void loadPluginProvidersShared(false)
      .then((rows) => {
        if (disposed || providerSeq !== providerRequestSeqRef.current) {
          return;
        }
        setPluginProviders(pruneDisabledPluginProviders(
          rows,
          installedPluginsRef.current,
          installedPluginsLoadedRef.current,
        ));
        setPluginLoadError(null);
        setProvidersLoaded(true);
      })
      .catch(() => undefined);
    return () => {
      disposed = true;
    };
  }, [hasProviderPlugins, providersPrefetchedSeq]);

  React.useEffect(() => {
    if (!onActivePluginAccountCountChange) {
      return;
    }
    if (!hasProviderPlugins) {
      onActivePluginAccountCountChange(0);
      return;
    }
    if (!providersLoaded && pluginProviders.length === 0) {
      return;
    }
    onActivePluginAccountCountChange(
      countActivePluginAccounts(accounts, pluginProviders),
    );
  }, [
    accounts,
    hasProviderPlugins,
    onActivePluginAccountCountChange,
    pluginProviders,
    providersLoaded,
  ]);

  // A provider-plugin transition invalidates the previously reported exact
  // count. When plugins become enabled again, hand the badge back to the
  // parent's installed-manifest fallback until fresh provider rows land.
  const previousHasProviderPluginsRef = React.useRef(hasProviderPlugins);
  React.useEffect(() => {
    const previous = previousHasProviderPluginsRef.current;
    if (previous === hasProviderPlugins) {
      return;
    }
    previousHasProviderPluginsRef.current = hasProviderPlugins;
    setProvidersLoaded(false);
    if (!previous && hasProviderPlugins) {
      onActivePluginAccountCountChange?.(null);
    }
  }, [hasProviderPlugins, onActivePluginAccountCountChange]);

  // Installing, replacing or removing one provider plugin while others remain
  // enabled keeps `hasProviderPlugins` true but changes the provider set, so
  // track the enabled spec fingerprint and fall back to the parent count until
  // the refreshed provider rows arrive.
  const enabledProviderSpecsKey = React.useMemo(() => {
    const specs = new Set<string>();
    for (const plugin of installedPlugins) {
      if (!plugin.enabled || !plugin.hasProviderEntry) {
        continue;
      }
      const spec = plugin.spec?.trim();
      if (spec) {
        specs.add(spec);
      }
    }
    return Array.from(specs).sort().join('\n');
  }, [installedPlugins]);
  const lastEnabledProviderSpecsKeyRef = React.useRef<string | null>(null);
  React.useEffect(() => {
    if (!installedPluginsLoaded) {
      return;
    }
    const previous = lastEnabledProviderSpecsKeyRef.current;
    lastEnabledProviderSpecsKeyRef.current = enabledProviderSpecsKey;
    if (enabledProviderSpecsKey === '' || enabledProviderSpecsKey === previous) {
      return;
    }
    setProvidersLoaded(false);
    if (hasProviderPlugins) {
      onActivePluginAccountCountChange?.(null);
    } else {
      onActivePluginAccountCountChange?.(0);
    }
  }, [
    enabledProviderSpecsKey,
    hasProviderPlugins,
    installedPluginsLoaded,
    onActivePluginAccountCountChange,
  ]);

  React.useEffect(() => {
    if (!active || !checkinOpen) {
      return;
    }
    void reloadCheckinSnapshot();
  }, [active, checkinOpen, reloadCheckinSnapshot]);

  // Portal modals and the drawer must not float over another tab while this
  // keep-alive stage is hidden.
  React.useEffect(() => {
    if (active) {
      return;
    }
    setPickerOpen(false);
    setEditorOpen(false);
    setEditorChannel(null);
    setEditorInitialPresetId(null);
    setDirectLoginProvider(null);
    setModelsChannel(null);
    setTestChannel(null);
    setTestProvider(null);
    setOverrideTarget(null);
    setTransformTarget(null);
    setEndpointsChannel(null);
    setKeysChannel(null);
    setUsageChannel(null);
    setAddToCliProvider(null);
    setBulkMode(false);
    setReorderMode(false);
    setSelectedChannelIds(new Set());
    setBulkTagsOpen(false);
    setCheckinOpen(false);
    setProvidersSyncing(false);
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
      setProvidersSyncing(false);
      return;
    }
    // Bump the provider generation so an older slow `loadAll` response cannot
    // overwrite this fresher probe when it settles later.
    const providerSeq = providerRequestSeqRef.current + 1;
    providerRequestSeqRef.current = providerSeq;
    setProvidersSyncing(true);
    try {
      const rows = await loadPluginProvidersShared(true);
      if (providerSeq !== providerRequestSeqRef.current) {
        return;
      }
      setPluginProviders(pruneDisabledPluginProviders(
        rows,
        installedPluginsRef.current,
        installedPluginsLoadedRef.current,
      ));
      setPluginLoadError(null);
      setProvidersLoaded(true);
    } catch (error) {
      if (providerSeq !== providerRequestSeqRef.current) {
        return;
      }
      setPluginLoadError(formatPluginError(error));
      setPluginProviders((current) => pruneDisabledPluginProviders(
        current,
        installedPluginsRef.current,
        installedPluginsLoadedRef.current,
      ));
    } finally {
      if (providerSeq === providerRequestSeqRef.current) {
        setProvidersSyncing(false);
      }
    }
  }, [hasProviderPlugins]);

  const refreshAfterSignIn = React.useCallback(() => {
    // Trigger parent shared-data reload first so `PluginsPage`'s synchronous
    // `invalidatePluginProvidersCache()` runs before our fresh provider probe.
    void onDataChanged();
    // Fast lane (~5ms): immediately show newly signed-in accounts/channels.
    void reloadAccounts();
    // Slow lane (background): force-refresh providers without blocking or
    // showing a duplicate "refreshed" toast.
    void reloadPluginProviders();
    void reloadCheckinSnapshot();
  }, [onDataChanged, reloadAccounts, reloadCheckinSnapshot, reloadPluginProviders]);

  const notifyCustomChannelsChanged = React.useCallback(() => (
    (onCustomChannelsChanged ?? onDataChanged)()
  ), [onCustomChannelsChanged, onDataChanged]);

  const handleDrawerAccountsChanged = React.useCallback(async () => {
    await reloadAccounts();
    void reloadCheckinSnapshot();
  }, [reloadAccounts, reloadCheckinSnapshot]);

  const reloadCustomChannelQuotas = React.useCallback(async () => {
    try {
      const records = await listCustomChannelQuotas();
      setQuotaRecordsByChannelId(new Map(
        records.map((record) => [record.channelId, record]),
      ));
    } catch {
      // Quota snapshots are best-effort; a failed refresh keeps the last view.
    }
  }, []);

  React.useEffect(() => {
    if (!active) {
      return;
    }
    let disposed = false;
    let unlisten: (() => void) | null = null;
    listen<string>('config-changed', (event) => {
      if (event.payload === 'custom-channel-quotas') {
        void reloadCustomChannelQuotas();
      }
    }).then((stop) => {
      if (disposed) {
        stop();
      } else {
        unlisten = stop;
      }
    }).catch(() => {
      // Event bridge is unavailable in browser previews; manual refresh still works.
    });
    return () => {
      disposed = true;
      if (unlisten) {
        unlisten();
      }
    };
  }, [active, reloadCustomChannelQuotas]);

  React.useEffect(() => {
    if (!active) {
      return;
    }
    let disposed = false;
    let unlisten: (() => void) | null = null;
    listen<CheckinChangedEventPayload>('plugin-checkin-changed', (event) => {
      if (disposed) {
        return;
      }
      void reloadCheckinSnapshot();
      const change = event.payload?.change;
      if (change === 'plan') {
        invalidatePluginProvidersCache();
      }
      if (change === 'run' || change === 'plan-run' || change === 'plan') {
        void reloadAccounts();
      }
    }).then((stop) => {
      if (disposed) {
        stop();
      } else {
        unlisten = stop;
      }
    }).catch(() => {
      // Event bridge is unavailable in browser previews; manual refresh still works.
    });
    return () => {
      disposed = true;
      if (unlisten) {
        unlisten();
      }
    };
  }, [active, reloadAccounts, reloadCheckinSnapshot]);

  const handleChannelQuotaChanged = React.useCallback((record: ChannelQuotaRecord) => {
    setQuotaRecordsByChannelId((current) => {
      const next = new Map(current);
      next.set(record.channelId, record);
      return next;
    });
  }, []);

  const handleRefreshChannelQuota = async (channel: CustomChannelView) => {
    if (refreshingQuotaChannelIds.has(channel.id)) {
      return;
    }
    setRefreshingQuotaChannelIds((current) => {
      const next = new Set(current);
      next.add(channel.id);
      return next;
    });
    try {
      const record = await refreshCustomChannelUsage({ channelId: channel.id });
      handleChannelQuotaChanged(record);
      const failedCount = record.entries.filter((entry) => !entry.ok).length;
      if (failedCount > 0) {
        message.warning(t('plugins.accounts.quota.refreshPartial', {
          count: failedCount,
        }));
      }
    } catch (error) {
      message.error(t('plugins.accounts.quota.refreshFailed', {
        error: formatPluginError(error),
      }));
    } finally {
      setRefreshingQuotaChannelIds((current) => {
        const next = new Set(current);
        next.delete(channel.id);
        return next;
      });
    }
  };

  const accountsByProvider = React.useMemo(() => {
    const grouped = new Map<string, PluginAccountSummary[]>();
    for (const account of accounts) {
      const list = grouped.get(account.provider) ?? [];
      list.push(account);
      grouped.set(account.provider, list);
    }
    return grouped;
  }, [accounts]);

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

  const pluginQuotaSummaryByProvider = React.useMemo(() => {
    const summaries = new Map<string, ChannelQuotaSummary>();
    for (const [providerId, providerAccounts] of accountsByProvider) {
      summaries.set(providerId, summarizePluginChannelQuota(providerAccounts, t));
    }
    return summaries;
  }, [accountsByProvider, t]);

  const showPluginPlaceholders = hasProviderPlugins
    && !providersLoaded
    && (providersSyncing || !pluginLoadError);

  const placeholderPluginRows = React.useMemo<ChannelListRow[]>(() => (
    showPluginPlaceholders
      ? buildLoadingPluginPlaceholderRows({
        installedPlugins,
        installedPluginsLoaded,
        loadedProviders: pluginProviders,
        previewSnapshots,
        accountCountByProvider,
        providerTags,
        providerProxies,
        providerRateLimits,
        rateLimitStatuses,
      })
      : []
  ), [
    accountCountByProvider,
    installedPlugins,
    installedPluginsLoaded,
    pluginProviders,
    previewSnapshots,
    providerRateLimits,
    providerProxies,
    providerTags,
    rateLimitStatuses,
    showPluginPlaceholders,
  ]);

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
    return [...pluginRows, ...placeholderPluginRows, ...customRows];
  }, [accountCountByProvider, customChannels, placeholderPluginRows, pluginProviders]);

  const sortedRows = React.useMemo(
    () => sortChannelRows(
      rows,
      resolvedChannelSortMode,
      resolvedChannelOrder,
      i18n.language,
    ),
    [i18n.language, resolvedChannelOrder, resolvedChannelSortMode, rows],
  );

  const stats = React.useMemo(() => computeChannelStats(rows), [rows]);

  const tagCounts = React.useMemo(() => collectChannelTagCounts(rows), [rows]);
  const allTags = React.useMemo(() => collectAllChannelTags(rows), [rows]);
  const statusCounts = React.useMemo(() => collectChannelStatusCounts(rows), [rows]);

  // Only aggregate models from rows the table can actually show: accountless
  // plugin rows stay hidden unless the user opts in, the unsigned status is
  // selected, or account loading failed (which keeps every plugin row visible).
  const visibleModelScopeRows = React.useMemo(
    () => (
      !showEmptyPlugins && !accountsLoadFailed && !statusFilter.includes('unsigned')
        ? rows.filter((row) => row.customChannel !== null || row.accountCount > 0)
        : rows
    ),
    [accountsLoadFailed, rows, showEmptyPlugins, statusFilter],
  );
  const modelOptions = React.useMemo(
    () => collectChannelModelOptions(visibleModelScopeRows),
    [visibleModelScopeRows],
  );

  React.useEffect(() => {
    if (tagFilter && !tagCounts.some((entry) => entry.tag === tagFilter)) {
      setTagFilter('');
    }
  }, [tagCounts, tagFilter]);

  React.useEffect(() => {
    if (modelFilter && !modelOptions.some((entry) => entry.id === modelFilter)) {
      setModelFilter('');
    }
  }, [modelFilter, modelOptions]);

  const sourceFilterOptions = React.useMemo<FacetedFilterOption[]>(() => [
    {
      value: 'plugin',
      label: t('plugins.accounts.source.plugin'),
      count: stats.pluginChannels,
    },
    {
      value: 'custom',
      label: t('plugins.accounts.source.custom'),
      count: stats.customChannels,
    },
  ], [stats.customChannels, stats.pluginChannels, t]);

  const statusFilterOptions = React.useMemo<FacetedFilterOption[]>(() => [
    {
      value: 'active',
      label: t('plugins.accounts.filters.statusActive'),
      count: statusCounts.active,
    },
    {
      value: 'disabled',
      label: t('plugins.accounts.filters.statusDisabled'),
      count: statusCounts.disabled,
    },
    {
      value: 'unsigned',
      label: t('plugins.accounts.filters.statusUnsigned'),
      count: statusCounts.unsigned,
    },
  ], [statusCounts, t]);

  const tagFilterOptions = React.useMemo<FacetedFilterOption[]>(
    () => tagCounts.map(({ tag, count }) => ({ value: tag, label: tag, count })),
    [tagCounts],
  );

  const modelFilterOptions = React.useMemo<FacetedFilterOption[]>(
    () => modelOptions.map((option) => ({
      value: option.id,
      label: option.label,
      count: option.count,
      searchText: option.searchText,
    })),
    [modelOptions],
  );

  const filteredRows = React.useMemo(() => filterChannelRows(sortedRows, {
    search,
    source: sourceFilter,
    statuses: statusFilter,
    tag: tagFilter || undefined,
    model: modelFilter || undefined,
    showEmptyPlugins: showEmptyPlugins || accountsLoadFailed,
  }), [
    accountsLoadFailed,
    modelFilter,
    search,
    showEmptyPlugins,
    sortedRows,
    sourceFilter,
    statusFilter,
    tagFilter,
  ]);

  const paginated = React.useMemo(
    () => paginateItems(filteredRows, page, pageSize),
    [filteredRows, page, pageSize],
  );

  const showDragColumn = reorderMode && !bulkMode && rows.length > 1;
  const canDragCurrentPage = showDragColumn
    && paginated.pageItems.length > 1
    && !reorderingChannels;

  React.useEffect(() => {
    if (rows.length <= 1) {
      setReorderMode(false);
    }
  }, [rows.length]);

  // Keep the stored page valid when the filtered list shrinks (e.g. deletion).
  React.useEffect(() => {
    if (paginated.page !== page) {
      setPage(paginated.page);
    }
  }, [page, paginated.page]);

  // Filtering narrows the list; jump back to the first page. Declared after the
  // clamp effect so this update wins when both fire in the same commit.
  React.useEffect(() => {
    setPage(1);
  }, [modelFilter, search, showEmptyPlugins, sourceFilter, statusFilter, tagFilter]);

  const filteredStats = React.useMemo(
    () => computeChannelStats(filteredRows),
    [filteredRows],
  );

  const tableGridLayout = React.useMemo(
    () => buildChannelTableGridLayout(
      columnVisibility,
      bulkMode,
      showDragColumn,
      columnWidths,
    ),
    [bulkMode, columnVisibility, columnWidths, showDragColumn],
  );
  const tableGridStyle = React.useMemo<React.CSSProperties>(() => ({
    gridTemplateColumns: tableGridLayout.gridTemplateColumns,
    minWidth: tableGridLayout.minWidth,
  }), [tableGridLayout]);

  const hasActiveFacetFilters = sourceFilter !== 'all'
    || statusFilter.length > 0
    || tagFilter !== ''
    || modelFilter !== ''
    || showEmptyPlugins;

  const handleColumnVisibilityChange = React.useCallback(
    (nextVisibility: ChannelColumnVisibility) => {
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

  const handlePageSizeChange = React.useCallback((nextPageSize: PluginTablePageSize) => {
    setPageSize(nextPageSize);
    setPage(1);
    try {
      window.localStorage.setItem(PAGE_SIZE_STORAGE_KEY, String(nextPageSize));
    } catch {
      // Storage can be unavailable; the page size still updates in memory.
    }
  }, []);

  const channelSortLabel = resolvedChannelSortMode === 'name_asc'
    ? t('plugins.accounts.sort.triggerNameAsc')
    : resolvedChannelSortMode === 'name_desc'
      ? t('plugins.accounts.sort.triggerNameDesc')
      : resolvedChannelSortMode === 'custom'
        ? t('plugins.accounts.sort.triggerCustom')
        : t('plugins.accounts.sort.triggerDefault');

  const channelSortMenuItems: MenuProps['items'] = [
    {
      key: 'default',
      icon: renderSortMenuCheck(resolvedChannelSortMode === 'default'),
      label: t('plugins.accounts.sort.menuDefault'),
    },
    {
      key: 'name_asc',
      icon: renderSortMenuCheck(resolvedChannelSortMode === 'name_asc'),
      label: t('plugins.accounts.sort.menuNameAsc'),
    },
    {
      key: 'name_desc',
      icon: renderSortMenuCheck(resolvedChannelSortMode === 'name_desc'),
      label: t('plugins.accounts.sort.menuNameDesc'),
    },
    {
      key: 'custom',
      icon: renderSortMenuCheck(resolvedChannelSortMode === 'custom'),
      label: t('plugins.accounts.sort.menuCustom'),
    },
    { type: 'divider' },
    {
      key: 'toggle-reorder',
      disabled: rows.length <= 1,
      icon: reorderMode
        ? <Check size={13} className={styles.sortMenuCheck} aria-hidden="true" />
        : <GripVertical size={13} aria-hidden="true" />,
      label: reorderMode ? (
        t('plugins.accounts.sort.toggleReorderDone')
      ) : (
        <span className={styles.sortMenuLabel}>
          <span>{t('plugins.accounts.sort.toggleReorder')}</span>
          <span className={styles.sortMenuHint}>
            {t('plugins.accounts.sort.toggleReorderHint')}
          </span>
        </span>
      ),
    },
  ];

  const handleChannelSortModeChange = React.useCallback(async (
    nextMode: PluginListSortMode,
  ) => {
    const targetMode = normalizePluginListSortMode(nextMode);
    if (targetMode !== 'custom') {
      setReorderMode(false);
    }
    if (targetMode === resolvedChannelSortMode) {
      return;
    }
    const previous: PluginListSortState = {
      sortMode: resolvedChannelSortMode,
      order: resolvedChannelOrder,
    };
    const seq = channelSortRequestSeqRef.current + 1;
    channelSortRequestSeqRef.current = seq;
    applyChannelSortChange({ sortMode: targetMode, order: resolvedChannelOrder });
    try {
      const saved = await setPluginChannelSort({ sortMode: targetMode });
      if (seq !== channelSortRequestSeqRef.current) {
        return;
      }
      applyChannelSortChange({
        sortMode: normalizePluginListSortMode(saved.sortMode),
        order: normalizePluginOrderIds(saved.order),
      });
    } catch (error) {
      if (seq !== channelSortRequestSeqRef.current) {
        return;
      }
      applyChannelSortChange(previous);
      message.error(
        t('plugins.accounts.sort.saveFailed', { error: formatPluginError(error) }),
      );
    }
  }, [
    applyChannelSortChange,
    message,
    resolvedChannelOrder,
    resolvedChannelSortMode,
    t,
  ]);

  const handleChannelHeaderSortClick = React.useCallback(() => {
    const nextMode: PluginListSortMode = resolvedChannelSortMode === 'name_asc'
      ? 'name_desc'
      : resolvedChannelSortMode === 'name_desc'
        ? 'default'
        : 'name_asc';
    void handleChannelSortModeChange(nextMode);
  }, [handleChannelSortModeChange, resolvedChannelSortMode]);

  const handleToggleReorderMode = React.useCallback(() => {
    if (reorderMode) {
      setReorderMode(false);
      return;
    }
    if (rows.length <= 1) {
      return;
    }
    if (bulkMode) {
      setBulkMode(false);
      setSelectedChannelIds(new Set());
      setBulkTagsOpen(false);
    }
    setReorderMode(true);
    if (resolvedChannelSortMode !== 'custom') {
      void handleChannelSortModeChange('custom');
    }
  }, [
    bulkMode,
    handleChannelSortModeChange,
    reorderMode,
    resolvedChannelSortMode,
    rows.length,
  ]);

  const handleChannelDragEnd = React.useCallback(async (event: DragEndEvent) => {
    if (reorderingChannels) {
      return;
    }
    const { active, over } = event;
    if (!over || active.id === over.id) {
      return;
    }
    const activeId = String(active.id);
    const overId = String(over.id);
    const customOrderedIds = sortChannelRows(
      rows,
      'custom',
      resolvedChannelOrder,
      i18n.language,
    ).map((row) => row.provider.id);
    const nextOrder = reorderIdsByDrag(customOrderedIds, activeId, overId);
    if (!nextOrder) {
      return;
    }
    const previous: PluginListSortState = {
      sortMode: resolvedChannelSortMode,
      order: resolvedChannelOrder,
    };
    const seq = channelSortRequestSeqRef.current + 1;
    channelSortRequestSeqRef.current = seq;
    setReorderingChannels(true);
    applyChannelSortChange({ sortMode: 'custom', order: nextOrder });
    try {
      const saved = await setPluginChannelSort({ sortMode: 'custom', order: nextOrder });
      if (seq !== channelSortRequestSeqRef.current) {
        return;
      }
      applyChannelSortChange({
        sortMode: normalizePluginListSortMode(saved.sortMode),
        order: normalizePluginOrderIds(saved.order),
      });
    } catch (error) {
      if (seq !== channelSortRequestSeqRef.current) {
        return;
      }
      applyChannelSortChange(previous);
      message.error(
        t('plugins.accounts.sort.reorderFailed', { error: formatPluginError(error) }),
      );
    } finally {
      setReorderingChannels(false);
    }
  }, [
    applyChannelSortChange,
    i18n.language,
    message,
    reorderingChannels,
    resolvedChannelOrder,
    resolvedChannelSortMode,
    rows,
    t,
  ]);

  const columnSettingItems = React.useMemo<
    TableColumnSettingItem<ChannelOptionalColumnKey>[]
  >(() => [
    {
      key: 'source',
      label: t('plugins.accounts.table.source'),
      visible: columnVisibility.source,
    },
    {
      key: 'tags',
      label: t('plugins.accounts.table.tags'),
      visible: columnVisibility.tags,
    },
    {
      key: 'endpoints',
      label: t('plugins.accounts.table.endpoints'),
      visible: columnVisibility.endpoints,
    },
    {
      key: 'account',
      label: t('plugins.accounts.table.account'),
      visible: columnVisibility.account,
    },
    {
      key: 'quota',
      label: t('plugins.accounts.table.quota'),
      visible: columnVisibility.quota,
    },
    {
      key: 'proxy',
      label: t('plugins.accounts.columns.proxy'),
      visible: columnVisibility.proxy,
    },
    {
      key: 'status',
      label: t('plugins.accounts.table.status'),
      visible: columnVisibility.status,
    },
  ], [columnVisibility, t]);

  const handleToggleColumn = React.useCallback(
    (column: ChannelOptionalColumnKey) => {
      handleColumnVisibilityChange({
        ...columnVisibility,
        [column]: !columnVisibility[column],
      });
    },
    [columnVisibility, handleColumnVisibilityChange],
  );

  const handleResetColumns = React.useCallback(() => {
    handleColumnVisibilityChange({ ...DEFAULT_CHANNEL_COLUMN_VISIBILITY });
  }, [handleColumnVisibilityChange]);

  const handleStatusFilterChange = React.useCallback((nextValues: string[]) => {
    setStatusFilter(nextValues.filter(isValidStatusFilterValue));
  }, []);

  const handleResetFacetFilters = () => {
    setSourceFilter('all');
    setStatusFilter([]);
    setTagFilter('');
    setModelFilter('');
    setShowEmptyPlugins(false);
  };

  const selectedRows = React.useMemo(
    () => rows.filter((row) => (
      !row.loadingPlaceholder && selectedChannelIds.has(row.provider.id)
    )),
    [rows, selectedChannelIds],
  );
  const selectablePageItems = React.useMemo(
    () => paginated.pageItems.filter((row) => !row.loadingPlaceholder),
    [paginated.pageItems],
  );
  const allPageSelected = selectablePageItems.length > 0
    && selectablePageItems.every((row) => selectedChannelIds.has(row.provider.id));
  const somePageSelected = !allPageSelected
    && selectablePageItems.some((row) => selectedChannelIds.has(row.provider.id));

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

  const checkinHeaderBadge = React.useMemo(
    () => summarizeCheckinHeaderBadge(checkinSnapshot),
    [checkinSnapshot],
  );

  const selectedProviderCheckin = React.useMemo<{
    windowLabel: string | null;
    slots: CheckinAccountSlotView[];
  }>(() => {
    if (!selectedPluginProvider || !checkinSnapshot) {
      return { windowLabel: null, slots: [] };
    }
    let windowLabel: string | null = null;
    const slots: CheckinAccountSlotView[] = [];
    for (const overview of checkinSnapshot.plans) {
      const planProvider = overview.plan.providers.find(
        (entry) => entry.providerId.trim() === selectedPluginProvider.id,
      );
      if (!planProvider) {
        continue;
      }
      if (!windowLabel) {
        const window = resolvePlanProviderWindow(
          overview.plan.startTime,
          overview.plan.endTime,
          planProvider.customStartTime,
        );
        windowLabel = `${window.start}–${window.end}`;
      }
      slots.push(
        ...overview.slots.filter((slot) => slot.providerId === selectedPluginProvider.id),
      );
    }
    slots.sort((left, right) => left.scheduledTime.localeCompare(right.scheduledTime));
    return { windowLabel, slots };
  }, [checkinSnapshot, selectedPluginProvider]);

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
    setEditorInitialPresetId(null);
    setEditorOpen(true);
  };

  const openEditChannel = (channel: CustomChannelView) => {
    setEditorInitialPresetId(null);
    setEditorChannel(channel);
    setEditorOpen(true);
  };

  const closeEditor = () => {
    dismissedChannelLinkRef.current = requestedChannelId
      ?? requestedProviderId
      ?? editorChannel?.id
      ?? null;
    setEditorOpen(false);
    setEditorInitialPresetId(null);
    clearCustomChannelParams(editorChannel?.id);
    setEditorChannel(null);
  };

  const handlePickerSelectPlugin = (provider: PluginProviderRow) => {
    setPickerOpen(false);
    setDirectLoginProvider(provider);
  };

  const handlePickerSelectTemplate = (presetId: string) => {
    setPickerOpen(false);
    setEditorChannel(null);
    setEditorInitialPresetId(presetId);
    setEditorOpen(true);
  };

  const handlePickerCreateBlankCustom = () => {
    setPickerOpen(false);
    openCreateChannel();
  };

  const handlePickerSelectCustomChannel = (channel: CustomChannelView) => {
    setPickerOpen(false);
    openEditChannel(channel);
  };

  const handlePickerBrowseMarket = () => {
    setPickerOpen(false);
    onBrowseMarket();
  };

  const handleDirectLoginSignedIn = () => {
    setDirectLoginProvider(null);
    refreshAfterSignIn();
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
    setEditorInitialPresetId(null);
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
    setEditorInitialPresetId(null);
    setEditorChannel(null);
    clearCustomChannelParams(saved.id);
    message.success(t('plugins.accounts.custom.saved'));
    void reloadRateLimitStatuses();
    void notifyCustomChannelsChanged();
  };

  const handleModelsSaved = (saved: CustomChannelView) => {
    replaceCustomChannel(saved);
    setModelsChannel(null);
    message.success(t('plugins.accounts.custom.modelsSaved'));
    void notifyCustomChannelsChanged();
  };

  // The new channel dialogs stay open across their own mutations, so both the
  // table row and the modal's `channel` prop must follow the returned record.
  const handleCustomChannelModalSaved = (saved: CustomChannelView) => {
    replaceCustomChannel(saved);
    const keepSavedChannel = (current: CustomChannelView | null) => (
      current?.id === saved.id ? saved : current
    );
    setTestChannel(keepSavedChannel);
    setEndpointsChannel(keepSavedChannel);
    setKeysChannel(keepSavedChannel);
    setUsageChannel(keepSavedChannel);
    setOverrideTarget((current) => (
      current?.kind === 'custom' && current.id === saved.id
        ? {
          id: saved.id,
          name: saved.name,
          kind: 'custom',
          headerOverrides: saved.headerOverrides,
          bodyOverrides: saved.bodyOverrides,
        }
        : current
    ));
    setTransformTarget((current) => (
      current?.kind === 'custom' && current.id === saved.id
        ? {
          id: saved.id,
          name: saved.name,
          kind: 'custom',
          transformOptions: saved.transformOptions,
        }
        : current
    ));
    void notifyCustomChannelsChanged();
  };

  const handleOverrideSaved = (result: CustomChannelOverrideSaveResult) => {
    if (result.kind === 'custom') {
      handleCustomChannelModalSaved(result.channel);
      return;
    }
    const { providerId, headerOverrides, bodyOverrides } = result;
    setPluginProviders((current) => current.map((provider) => (
      provider.id === providerId
        ? { ...provider, headerOverrides, bodyOverrides }
        : provider
    )));
    setOverrideTarget((current) => (
      current?.kind === 'plugin' && current.id === providerId
        ? { ...current, headerOverrides, bodyOverrides }
        : current
    ));
    invalidatePluginProvidersCache();
  };

  const handleTransformSaved = (result: CustomChannelTransformSaveResult) => {
    if (result.kind === 'custom') {
      handleCustomChannelModalSaved(result.channel);
      return;
    }
    const { providerId, transformOptions } = result;
    setPluginProviders((current) => current.map((provider) => (
      provider.id === providerId
        ? { ...provider, transformOptions }
        : provider
    )));
    setTransformTarget((current) => (
      current?.kind === 'plugin' && current.id === providerId
        ? { ...current, transformOptions }
        : current
    ));
    invalidatePluginProvidersCache();
  };

  const openRateLimitModal = React.useCallback((target: {
    channelId: string;
    channelName: string;
    credentialLabel: 'account' | 'apiKey';
    kind: 'custom' | 'plugin';
    config: ChannelRateLimitConfig | null;
    availableModels: Array<{ id: string; name?: string; apiId?: string }>;
  }) => {
    setRateLimitTarget(target);
  }, []);

  const handleRateLimitSaved = React.useCallback((
    channelId: string,
    config: ChannelRateLimitConfig | null,
    nextStatus: ChannelRateLimitStatus | null,
  ) => {
    setCustomChannels((current) => current.map((channel) => (
      channel.id === channelId ? { ...channel, rateLimit: config } : channel
    )));
    setPluginProviders((current) => current.map((provider) => (
      provider.id === channelId ? { ...provider, rateLimit: config } : provider
    )));
    setRateLimitStatuses((current) => {
      const next = { ...current };
      if (config) {
        if (nextStatus) {
          next[channelId] = nextStatus;
        }
      } else {
        delete next[channelId];
      }
      return next;
    });
    if (config && !nextStatus) {
      void reloadRateLimitStatuses();
    }
    invalidatePluginProvidersCache();
    const isCustom = customChannels.some((channel) => channel.id === channelId);
    if (isCustom) {
      void notifyCustomChannelsChanged();
    }
  }, [customChannels, notifyCustomChannelsChanged, reloadRateLimitStatuses]);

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
      case 'rate-limit':
        openRateLimitModal({
          channelId: channel.id,
          channelName: channel.name,
          credentialLabel: 'apiKey',
          kind: 'custom',
          config: channel.rateLimit ?? null,
          availableModels: channel.models.map((model) => ({
            id: model.id,
            name: model.name,
            apiId: model.apiId,
          })),
        });
        break;
      case 'models':
        setModelsChannel(channel);
        break;
      case 'overrides':
        setOverrideTarget({
          id: channel.id,
          name: channel.name,
          kind: 'custom',
          headerOverrides: channel.headerOverrides,
          bodyOverrides: channel.bodyOverrides,
        });
        break;
      case 'transform':
        setTransformTarget({
          id: channel.id,
          name: channel.name,
          kind: 'custom',
          transformOptions: channel.transformOptions,
        });
        break;
      case 'endpoints':
        setEndpointsChannel(channel);
        break;
      case 'keys':
        setKeysChannel(channel);
        break;
      case 'usage':
        setUsageChannel(channel);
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
      key: 'models',
      icon: <Boxes size={14} aria-hidden="true" />,
      label: t('plugins.accounts.custom.manageModels'),
    },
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
    {
      key: 'usage',
      icon: <Wallet size={14} aria-hidden="true" />,
      label: t('plugins.accounts.custom.menu.usage'),
    },
    {
      key: 'rate-limit',
      icon: <Gauge size={14} aria-hidden="true" />,
      label: t('plugins.accounts.rateLimit.menuItem'),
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
      void notifyCustomChannelsChanged();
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
          setOverrideTarget((current) => (
            current?.kind === 'custom' && current.id === channel.id ? null : current
          ));
          setTransformTarget((current) => (
            current?.kind === 'custom' && current.id === channel.id ? null : current
          ));
          setEndpointsChannel((current) => (
            current?.id === channel.id ? null : current
          ));
          setKeysChannel((current) => (
            current?.id === channel.id ? null : current
          ));
          setUsageChannel((current) => (
            current?.id === channel.id ? null : current
          ));
          setRateLimitTarget((current) => (
            current?.channelId === channel.id ? null : current
          ));
          setQuotaRecordsByChannelId((current) => {
            if (!current.has(channel.id)) {
              return current;
            }
            const next = new Map(current);
            next.delete(channel.id);
            return next;
          });
          setEditorChannel((current) => {
            if (current?.id === channel.id) {
              setEditorOpen(false);
              setEditorInitialPresetId(null);
              return null;
            }
            return current;
          });
          clearCustomChannelParams(channel.id);
          message.success(t('plugins.accounts.custom.deleteSuccess'));
          void notifyCustomChannelsChanged();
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

  const handleTogglePageSelection = (checked: boolean) => {
    setSelectedChannelIds((current) => {
      const next = new Set(current);
      for (const row of paginated.pageItems) {
        if (row.loadingPlaceholder) {
          continue;
        }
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
      setReorderMode(false);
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
    const providerSeq = providerRequestSeqRef.current + 1;
    providerRequestSeqRef.current = providerSeq;
    setModelsRefreshing(true);
    setProvidersSyncing(true);
    try {
      const rows = await refreshPluginProvidersShared();
      if (providerSeq !== providerRequestSeqRef.current) {
        return;
      }
      setPluginProviders(pruneDisabledPluginProviders(
        rows,
        installedPluginsRef.current,
        installedPluginsLoadedRef.current,
      ));
      setPluginLoadError(null);
      setProvidersLoaded(true);
      message.success(t('plugins.accounts.modelsRefreshed'));
    } catch (error) {
      if (providerSeq !== providerRequestSeqRef.current) {
        return;
      }
      message.error(
        t('plugins.accounts.modelsRefreshFailed', { error: formatPluginError(error) }),
      );
    } finally {
      if (providerSeq === providerRequestSeqRef.current) {
        setProvidersSyncing(false);
      }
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
    const actionRequired = results.filter(
      (result) => result.outcome === 'action_required',
    ).length;
    if (actionRequired > 0) {
      message.warning(t('plugins.accounts.checkinSummaryActionRequired', {
        claimed,
        done,
        failed,
        actionRequired,
      }));
    } else {
      message.success(t('plugins.accounts.checkinSummary', { claimed, done, failed }));
    }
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
    if (key === 'rate-limit') {
      openRateLimitModal({
        channelId: provider.id,
        channelName: provider.name || provider.id,
        credentialLabel: 'account',
        kind: 'plugin',
        config: provider.rateLimit ?? null,
        availableModels: (provider.models ?? []).map((model) => ({
          id: model.id,
          name: model.name,
          apiId: model.apiId,
        })),
      });
      return;
    }
    if (key === 'overrides') {
      setOverrideTarget({
        id: provider.id,
        name: provider.name || provider.id,
        kind: 'plugin',
        headerOverrides: provider.headerOverrides,
        bodyOverrides: provider.bodyOverrides,
      });
      return;
    }
    if (key === 'transform') {
      setTransformTarget({
        id: provider.id,
        name: provider.name || provider.id,
        kind: 'plugin',
        transformOptions: provider.transformOptions,
      });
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
        disabled: !(provider.models ?? []).some(pluginModelSupportsTest),
        title: !(provider.models ?? []).some(pluginModelSupportsTest)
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
      {
        key: 'rate-limit',
        icon: <Gauge size={14} aria-hidden="true" />,
        label: t('plugins.accounts.rateLimit.menuItem'),
      },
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
    const quotaSummary = pluginQuotaSummaryByProvider.get(provider.id);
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
        {quotaSummary && quotaSummary.level !== 'empty' && quotaSummary.primaryText ? (
          <span className={styles.cellMeta}>{quotaSummary.primaryText}</span>
        ) : (
          <span className={styles.cellMuted}>
            {t('plugins.accounts.usageEmpty')}
          </span>
        )}
      </div>
    );
  };

  const renderMultilineTooltip = (lines: string[]) => (
    <div>
      {lines.map((line, index) => (
        <div key={`${line}-${index}`}>{line}</div>
      ))}
    </div>
  );

  const buildRateLimitTooltipLines = (
    config: ChannelRateLimitConfig | null,
    status: ChannelRateLimitStatus | null,
    chips: RateLimitSummaryChip[],
  ): string[] => {
    const lines: string[] = [];
    const formatChipLiveText = (chip: RateLimitSummaryChip): string => {
      if (chip.current === null) {
        return chip.text;
      }
      const reset = chip.resetInSecs != null && chip.resetInSecs > 0
        ? ` · ${t('plugins.accounts.rateLimit.resetIn', {
          time: formatResetCountdown(chip.resetInSecs, i18n.language),
        })}`
        : '';
      const waiting = chip.waiting != null && chip.waiting > 0
        ? ` · ${t('plugins.accounts.rateLimit.queueWaiting', { count: chip.waiting })}`
        : '';
      return `${chip.label} ${chip.current}/${chip.limit}${reset}${waiting}`;
    };
    for (const chip of chips) {
      lines.push(formatChipLiveText(chip));
    }
    if (config?.scope === 'per_credential' && status && status.subjects.length > 0) {
      for (const subject of status.subjects.slice(0, 4)) {
        const subjectChips = formatSubjectRateLimitChips(config, subject, rateLimitChipLabels);
        if (subjectChips.length > 0) {
          lines.push(
            `${subject.label || subject.subjectKey}: ${subjectChips.map((chip) => chip.text).join(' · ')}`,
          );
        }
      }
      if (status.subjects.length > 4) {
        lines.push(`+${status.subjects.length - 4}`);
      }
    }
    const modelStatuses = status?.models ?? [];
    if (modelStatuses.length > 0) {
      const modelRules = config?.modelRules ?? [];
      const resolveModelRule = (
        modelStatus: ModelRateLimitStatus,
      ): ChannelModelRateLimitRule => {
        const normalizedModelId = modelStatus.modelId.trim().toLowerCase();
        const matched = modelRules.find((rule) => (
          (rule.modelIds ?? []).some(
            (modelId) => modelId.trim().toLowerCase() === normalizedModelId,
          )
        ));
        if (matched) {
          return matched;
        }
        const subject = modelStatus.overall ?? modelStatus.subjects[0] ?? null;
        return {
          modelIds: [modelStatus.modelId],
          scope: modelStatus.scope,
          windowMode: modelStatus.windowMode,
          rpm: subject?.rpm?.limit ?? null,
          rph: subject?.rph?.limit ?? null,
          rpd: subject?.rpd?.limit ?? null,
          tpm: subject?.tpm?.limit ?? null,
          maxConcurrent: subject?.concurrency?.maxConcurrent ?? null,
        };
      };
      for (const modelStatus of modelStatuses.slice(0, 4)) {
        const rule = resolveModelRule(modelStatus);
        const modelChips = formatModelRuleSummaryChips(
          rule,
          modelStatus,
          rateLimitChipLabels,
        );
        const summary = modelChips.map(formatChipLiveText).join(' · ');
        if (summary) {
          lines.push(`${modelStatus.modelId}: ${summary}`);
        }
        if (modelStatus.scope === 'per_credential') {
          for (const subject of modelStatus.subjects.slice(0, 2)) {
            const subjectChips = formatSubjectRateLimitChips(
              rule,
              subject,
              rateLimitChipLabels,
            );
            if (subjectChips.length > 0) {
              lines.push(
                `${modelStatus.modelId} · ${subject.label || subject.subjectKey}: ${subjectChips.map(formatChipLiveText).join(' · ')}`,
              );
            }
          }
          if (modelStatus.subjects.length > 2) {
            lines.push(`+${modelStatus.subjects.length - 2}`);
          }
        }
      }
      if (modelStatuses.length > 4) {
        lines.push(`+${modelStatuses.length - 4}`);
      }
    }
    lines.push(t('plugins.accounts.rateLimit.clickToConfigure'));
    return lines;
  };

  const renderPluginQuotaCell = (provider: PluginProviderRow) => {
    const summary = pluginQuotaSummaryByProvider.get(provider.id);
    if (!summary || summary.level === 'empty' || !summary.primaryText) {
      return <span className={styles.cellMuted}>—</span>;
    }
    const pillClass = summary.level === 'error'
      ? styles.quotaPillError
      : summary.level === 'warning'
        ? styles.quotaPillWarning
        : '';
    const pill = (
      <span className={`${styles.quotaPill} ${pillClass}`}>
        <span className={styles.quotaPillText}>{summary.primaryText}</span>
      </span>
    );
    return (
      <>
        {summary.tooltipLines.length > 0 ? (
          <Tooltip title={renderMultilineTooltip(summary.tooltipLines)}>{pill}</Tooltip>
        ) : pill}
        {summary.secondaryText ? (
          <span className={styles.quotaSecondaryText}>{summary.secondaryText}</span>
        ) : null}
      </>
    );
  };

  const renderCustomQuotaCell = (channel: CustomChannelView) => {
    const usageEnabled = channel.usageQuery?.enabled === true;
    if (!usageEnabled) {
      return (
        <button
          type="button"
          className={styles.quotaConfigureButton}
          aria-label={t('plugins.accounts.custom.menu.usage')}
          onClick={(event) => {
            event.stopPropagation();
            setUsageChannel(channel);
          }}
        >
          <Settings2 size={12} aria-hidden="true" />
          <span>{t('plugins.accounts.quota.configure')}</span>
        </button>
      );
    }
    const record = quotaRecordsByChannelId.get(channel.id);
    const summary = summarizeCustomChannelQuota(record, t);
    const isRefreshing = refreshingQuotaChannelIds.has(channel.id);
    const hasSnapshot = summary.entryCount > 0 && summary.primaryText !== '';
    if (!hasSnapshot) {
      return (
        <button
          type="button"
          className={styles.quotaActionButton}
          disabled={isRefreshing}
          onClick={(event) => {
            event.stopPropagation();
            void handleRefreshChannelQuota(channel);
          }}
        >
          <RefreshCw
            size={12}
            className={isRefreshing ? styles.spin : undefined}
            aria-hidden="true"
          />
          <span>
            {isRefreshing
              ? t('plugins.accounts.quota.querying')
              : t('plugins.accounts.quota.clickToQuery')}
          </span>
        </button>
      );
    }
    const textClass = summary.level === 'error'
      ? styles.quotaTextError
      : summary.level === 'warning'
        ? styles.quotaTextWarning
        : '';
    const refreshButton = (
      <button
        type="button"
        className={styles.quotaRefreshButton}
        disabled={isRefreshing}
        aria-label={t('plugins.accounts.quota.refreshNamed', { name: channel.name })}
        onClick={(event) => {
          event.stopPropagation();
          void handleRefreshChannelQuota(channel);
        }}
      >
        <span className={styles.quotaTextStack}>
          <span className={`${styles.quotaPrimaryText} ${textClass}`}>
            {summary.primaryText}
          </span>
          {summary.secondaryText ? (
            <span className={styles.quotaSecondaryText}>{summary.secondaryText}</span>
          ) : null}
        </span>
        <span className={styles.quotaRefreshIconSlot} aria-hidden="true">
          <RefreshCw
            size={12}
            className={isRefreshing ? styles.spin : styles.quotaRefreshIcon}
          />
        </span>
      </button>
    );
    return summary.tooltipLines.length > 0 ? (
      <Tooltip title={renderMultilineTooltip(summary.tooltipLines)}>{refreshButton}</Tooltip>
    ) : refreshButton;
  };

  const renderRow = (row: ChannelListRow) => {
    const { provider, customChannel, accountCount } = row;
    const isCustom = Boolean(customChannel);
    const isLoadingPlaceholder = Boolean(row.loadingPlaceholder);
    const rowTags = getChannelRowTags(row);
    const sourceLabel = isCustom
      ? t('plugins.accounts.source.custom')
      : t('plugins.accounts.source.plugin');
    const subtitle = customChannel
      ? getCustomChannelOrigin(customChannel.baseUrl)
      : provider.spec || provider.npm;
    const supportedProtocols = customChannel
      ? resolveCustomChannelSupportedProtocols(customChannel)
      : (row.placeholderProtocols ?? resolvePluginProviderSupportedProtocols(provider));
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
      if (isLoadingPlaceholder) {
        return;
      }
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

    const proxySelection = customChannel?.proxy ?? provider.proxy ?? null;
    const proxyMode = proxySelection?.mode ?? 'inherit';
    const selectedProxyId = proxyMode === 'profile'
      ? proxySelection?.proxyId?.trim() ?? ''
      : '';
    const proxyProfilesPending = proxyProfiles.length === 0
      && !proxyProfilesLoadFailed
      && (!proxyProfilesLoaded || proxyProfilesLoading);
    const proxyProfilesUnavailable = proxyProfilesLoadFailed && proxyProfiles.length === 0;
    const proxyBadgeText = proxyMode === 'profile' && proxyProfilesPending
      ? t('common.loading')
      : proxyMode === 'profile' && proxyProfilesUnavailable
        ? t('plugins.accounts.proxy.profilesUnavailable')
        : formatProxySelectionBadge(
          proxySelection,
          proxyProfiles,
          tableProxyBadgeLabels,
        );
    const selectedProxyProfile = selectedProxyId
      ? proxyProfiles.find((profile) => profile.id === selectedProxyId)
      : undefined;
    const proxyBadgeWarning = proxyMode === 'profile'
      && !proxyProfilesPending
      && !proxyProfilesUnavailable
      && (!selectedProxyProfile || !selectedProxyProfile.enabled);
    const overrideProxyAccounts = customChannel
      ? []
      : (accountsByProvider.get(provider.id) ?? []).filter((account) => {
        const mode = account.proxy?.mode;
        return Boolean(mode && mode !== 'inherit');
      });
    const proxyTooltipLines: string[] = [];
    if (proxyMode === 'profile' && proxyProfilesPending) {
      proxyTooltipLines.push(t('common.loading'));
    } else if (proxyMode === 'profile' && proxyProfilesUnavailable) {
      proxyTooltipLines.push(t('plugins.channelProxy.loadFailed'));
    } else if (proxyMode === 'inherit') {
      proxyTooltipLines.push(t('plugins.accounts.proxy.followAppHint'));
    } else if (proxyMode === 'system') {
      proxyTooltipLines.push(t('plugins.accounts.proxy.systemHint'));
    } else if (proxyMode === 'direct') {
      proxyTooltipLines.push(t('plugins.accounts.proxy.directHint'));
    } else if (proxyMode === 'profile') {
      if (selectedProxyProfile) {
        proxyTooltipLines.push(proxyBadgeText);
        proxyTooltipLines.push(
          `${selectedProxyProfile.protocol.toUpperCase()} · ${formatProxyAddress(selectedProxyProfile)}`,
        );
      } else {
        proxyTooltipLines.push(proxyBadgeText);
        if (selectedProxyId) {
          proxyTooltipLines.push(
            t('plugins.accounts.proxy.missingProfileHint', { id: selectedProxyId }),
          );
        }
      }
    }
    if (!customChannel && overrideProxyAccounts.length > 0) {
      proxyTooltipLines.push(t('plugins.accounts.proxy.overrideAccountsTitle'));
      if (!proxyProfilesPending && !proxyProfilesUnavailable) {
        for (const account of overrideProxyAccounts) {
          const accountLabel = account.displayName?.trim() || account.account;
          const accountBadge = formatProxySelectionBadge(
            account.proxy ?? null,
            proxyProfiles,
            tableProxyBadgeLabels,
          );
          const accountProxyId = account.proxy?.mode === 'profile'
            ? account.proxy.proxyId?.trim() ?? ''
            : '';
          const accountProfile = accountProxyId
            ? proxyProfiles.find((profile) => profile.id === accountProxyId)
            : undefined;
          const accountProxyDetail = accountProfile
            ? ` · ${accountProfile.protocol.toUpperCase()} · ${formatProxyAddress(accountProfile)}`
            : '';
          proxyTooltipLines.push(`${accountLabel}: ${accountBadge}${accountProxyDetail}`);
        }
      } else {
        proxyTooltipLines.push(t('plugins.accounts.proxy.overrideAccounts', {
          count: overrideProxyAccounts.length,
        }));
      }
    }
    const proxyCellContent = (
      <div className={styles.cellStack}>
        {proxyMode === 'inherit' ? (
          <span className={styles.proxyInheritText}>{proxyBadgeText}</span>
        ) : (
          <span
            className={`${styles.proxyPill}${
              proxyBadgeWarning ? ` ${styles.proxyPillWarning}` : ''
            }`}
          >
            <span className={styles.proxyPillText}>{proxyBadgeText}</span>
          </span>
        )}
        {!customChannel && overrideProxyAccounts.length > 0 ? (
          <span className={styles.cellMeta}>
            {t('plugins.accounts.proxy.overrideAccounts', {
              count: overrideProxyAccounts.length,
            })}
          </span>
        ) : null}
      </div>
    );

    const rowRateLimitConfig = customChannel
      ? (customChannel.rateLimit ?? null)
      : (provider.rateLimit ?? null);
    const rowRateLimitStatus = rateLimitStatuses[provider.id] ?? null;
    const rowRateLimitEffectiveConfig = rowRateLimitConfig
      ?? rowRateLimitStatus?.config
      ?? null;
    const rowRateLimitChips = formatRateLimitSummaryChips(
      rowRateLimitEffectiveConfig,
      rowRateLimitStatus,
      rateLimitChipLabels,
    );
    const rowRateLimitSeverity = hasActiveRateLimit(rowRateLimitEffectiveConfig)
      ? getRateLimitSeverity(rowRateLimitStatus ?? {
        channelId: provider.id,
        config: rowRateLimitEffectiveConfig,
        exhausted: false,
        overall: null,
        subjects: [],
      })
      : 'none';
    const rowRateLimitBadge = rowRateLimitChips.length > 0 ? (
      <Tooltip
        title={renderMultilineTooltip(
          buildRateLimitTooltipLines(
            rowRateLimitEffectiveConfig,
            rowRateLimitStatus,
            rowRateLimitChips,
          ),
        )}
      >
        <button
          type="button"
          className={`${styles.rateLimitBadge} ${
            rowRateLimitSeverity === 'exhausted'
              ? styles.rateLimitBadgeExhausted
              : rowRateLimitSeverity === 'warning'
                ? styles.rateLimitBadgeWarning
                : ''
          }`}
          disabled={isLoadingPlaceholder}
          tabIndex={isLoadingPlaceholder ? -1 : undefined}
          aria-label={t('plugins.accounts.rateLimit.badgeAria', {
            name: provider.name || provider.id,
          })}
          onClick={(event) => {
            event.stopPropagation();
            if (isLoadingPlaceholder) {
              return;
            }
            openRateLimitModal({
              channelId: provider.id,
              channelName: provider.name || provider.id,
              credentialLabel: customChannel ? 'apiKey' : 'account',
              kind: customChannel ? 'custom' : 'plugin',
              config: rowRateLimitEffectiveConfig,
              availableModels: (customChannel ? customChannel.models : provider.models ?? [])
                .map((model) => ({
                  id: model.id,
                  name: model.name,
                  apiId: model.apiId,
                })),
            });
          }}
        >
          <Gauge size={11} aria-hidden="true" />
          <span className={styles.rateLimitBadgeText}>
            {rowRateLimitChips[0].text}
            {rowRateLimitChips.length > 1 ? ` +${rowRateLimitChips.length - 1}` : ''}
          </span>
        </button>
      </Tooltip>
    ) : null;

    const cells = (
      <>
        {bulkMode ? (
          <div
            className={styles.bulkCheckboxCell}
            onClick={(event) => event.stopPropagation()}
          >
            <Checkbox
              checked={!isLoadingPlaceholder && selectedChannelIds.has(provider.id)}
              disabled={isLoadingPlaceholder}
              tabIndex={isLoadingPlaceholder ? -1 : undefined}
              aria-label={t('plugins.accounts.tags.bulk.selectRow', {
                name: provider.name || provider.id,
              })}
              onChange={(event) => {
                if (isLoadingPlaceholder) {
                  return;
                }
                handleToggleChannelSelected(provider.id, event.target.checked);
              }}
            />
          </div>
        ) : null}
        <div className={styles.channelCell}>
          <button
            type="button"
            className={styles.channelOpenButton}
            aria-label={rowLabel}
            disabled={isLoadingPlaceholder}
            tabIndex={isLoadingPlaceholder ? -1 : undefined}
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
          {rowRateLimitBadge ? (
            <div className={styles.channelRateLimitRow}>{rowRateLimitBadge}</div>
          ) : null}
        </div>

        {columnVisibility.source ? (
          <div className={styles.sourceCell}>
            <span className={`${styles.sourceBadge} ${
              isCustom ? styles.sourceBadgeCustom : ''
            }`}>
              {sourceLabel}
            </span>
          </div>
        ) : null}

        {columnVisibility.tags ? (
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
                      disabled={isLoadingPlaceholder}
                      tabIndex={isLoadingPlaceholder ? -1 : undefined}
                      onClick={(event) => {
                        event.stopPropagation();
                        if (isLoadingPlaceholder) {
                          return;
                        }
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
        ) : null}

        {columnVisibility.endpoints ? (
          <div
            className={styles.endpointCell}
            inert={isLoadingPlaceholder ? true : undefined}
          >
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
        ) : null}

        {columnVisibility.account ? (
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
        ) : null}

        {columnVisibility.quota ? (
          <div className={styles.quotaCell}>
            {customChannel
              ? renderCustomQuotaCell(customChannel)
              : renderPluginQuotaCell(provider)}
          </div>
        ) : null}

        {columnVisibility.proxy ? (
          <div className={styles.proxyCell}>
            {proxyTooltipLines.length > 0 ? (
              <Tooltip title={renderMultilineTooltip(proxyTooltipLines)}>
                {proxyCellContent}
              </Tooltip>
            ) : proxyCellContent}
          </div>
        ) : null}

        {columnVisibility.status ? (
          <div className={styles.statusCell}>
            {customChannel ? (
              <AppSwitch
                size="sm"
                checked={customChannel.enabled}
                loading={togglingChannelId === customChannel.id}
                ariaLabel={t('plugins.accounts.custom.enabledToggle', {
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
        ) : null}

        <div
          className={styles.actionsCell}
          onClick={(event) => event.stopPropagation()}
        >
          {isLoadingPlaceholder ? (
            <span className={styles.actionsPlaceholder} aria-hidden="true" />
          ) : customChannel ? (
            <>
              <Tooltip title={t('plugins.accounts.custom.manageModels')}>
                <button
                  type="button"
                  className={styles.rowIconButton}
                  aria-label={t('plugins.accounts.custom.manageModels')}
                  onClick={() => setModelsChannel(customChannel)}
                >
                  <Boxes size={14} aria-hidden="true" />
                </button>
              </Tooltip>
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
        {isLoadingPlaceholder ? (
          <div
            className={styles.rowLoadingOverlay}
            onClick={(event) => event.stopPropagation()}
          >
            <span className={styles.rowLoadingBadge}>
              <Loader2 size={12} className={styles.spin} aria-hidden="true" />
              <span>{t('plugins.accounts.pluginRowLoading')}</span>
            </span>
          </div>
        ) : null}
      </>
    );

    const handleRowContainerClick = (event: React.MouseEvent<HTMLDivElement>) => {
      if (isLoadingPlaceholder) {
        return;
      }
      handleRowClick(event, activateRow);
    };

    if (showDragColumn) {
      return (
        <SortableChannelRow
          key={provider.id}
          rowId={provider.id}
          draggable={canDragCurrentPage && !isLoadingPlaceholder}
          loading={isLoadingPlaceholder}
          dragHandleLabel={t('plugins.accounts.sort.dragHandle', {
            name: provider.name || provider.id,
          })}
          gridStyle={tableGridStyle}
          onClick={handleRowContainerClick}
        >
          {(dragHandle) => (
            <>
              <div className={styles.dragHandleCell}>{dragHandle}</div>
              {cells}
            </>
          )}
        </SortableChannelRow>
      );
    }

    return (
      <div
        key={provider.id}
        className={`${styles.tableRow}${
          isLoadingPlaceholder ? ` ${styles.tableRowLoading}` : ''
        }`}
        aria-busy={isLoadingPlaceholder ? 'true' : undefined}
        style={tableGridStyle}
        onClick={handleRowContainerClick}
      >
        {cells}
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
            onClick={() => setPickerOpen(true)}
          >
            <Plus size={15} aria-hidden="true" />
            <span>{t('plugins.accounts.addChannelOrAccount')}</span>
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

  let checkinEntryTooltip: React.ReactNode;
  if (checkinHeaderBadge?.active) {
    checkinEntryTooltip = (
      <div className={styles.checkinTooltip}>
        <div>
          {t('plugins.checkin.entryTooltipProgress', {
            completed: checkinHeaderBadge.todayCompleted,
            total: checkinHeaderBadge.todayTotal,
          })}
        </div>
        {checkinHeaderBadge.todayFailed > 0 ? (
          <div className={styles.checkinTooltipFailed}>
            {t('plugins.checkin.entryTooltipFailed', {
              failed: checkinHeaderBadge.todayFailed,
            })}
          </div>
        ) : null}
        {checkinHeaderBadge.nextRunShort ? (
          <div>
            {t('plugins.checkin.entryTooltipNext', {
              time: checkinHeaderBadge.nextRunShort,
            })}
          </div>
        ) : null}
        <div className={styles.checkinTooltipHint}>
          {t('plugins.checkin.entryOpenHint')}
        </div>
      </div>
    );
  } else if (checkinHeaderBadge?.enabled) {
    checkinEntryTooltip = (
      <div className={styles.checkinTooltip}>
        <div>{t('plugins.checkin.entryTooltipNoAccounts')}</div>
        <div className={styles.checkinTooltipHint}>
          {t('plugins.checkin.entryOpenHint')}
        </div>
      </div>
    );
  } else if (checkinHeaderBadge) {
    checkinEntryTooltip = (
      <div className={styles.checkinTooltip}>
        <div>{t('plugins.checkin.entryTooltipPaused')}</div>
        <div className={styles.checkinTooltipHint}>
          {t('plugins.checkin.entryOpenHint')}
        </div>
      </div>
    );
  } else {
    checkinEntryTooltip = (
      <div className={styles.checkinTooltip}>
        <div>{t('plugins.checkin.entryHint')}</div>
      </div>
    );
  }

  const renderResizableColumnHeader = (
    columnKey: ChannelResizableColumnKey,
    label: React.ReactNode,
  ) => (
    <ResizableGridHeaderCell
      placement="between"
      active={resizingKey === columnKey}
      onResizeStart={(event) => startResize(columnKey, event)}
      onReset={() => resetColumnWidth(columnKey)}
    >
      {label}
    </ResizableGridHeaderCell>
  );

  return (
    <div className={styles.view}>
      <div className={styles.pageHeader}>
        <div className={styles.pageHeading}>
          <h2 className={styles.pageTitle}>{t('plugins.accounts.pageTitle')}</h2>
          <p className={styles.pageSubtitle}>{t('plugins.accounts.subtitle')}</p>
        </div>
        <div className={styles.headerActions}>
          <Tooltip title={checkinEntryTooltip} placement="bottomRight">
            <button
              type="button"
              className={styles.actionButton}
              aria-label={t('plugins.accounts.autoCheckin')}
              onClick={() => setCheckinOpen(true)}
            >
              <CalendarCheck size={15} aria-hidden="true" />
              <span>{t('plugins.accounts.autoCheckin')}</span>
              {checkinHeaderBadge?.active ? (
                <span className={styles.checkinStatusDot} aria-hidden="true" />
              ) : null}
            </button>
          </Tooltip>
          <button
            type="button"
            className={`${styles.actionButton} ${styles.actionButtonPrimary}`}
            onClick={() => setPickerOpen(true)}
          >
            <Plus size={15} aria-hidden="true" />
            <span>{t('plugins.accounts.addChannelOrAccount')}</span>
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
                className={refreshing || providersSyncing ? styles.spin : undefined}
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
          placeholder={t('plugins.accounts.searchPlaceholder')}
        />
        <span className={styles.summaryText}>
          {t('plugins.accounts.summary', {
            channels: filteredStats.channels,
            models: filteredStats.models,
          })}
        </span>
        <div className={styles.filterActions}>
          <ChannelFacetedFilter
            title={t('plugins.accounts.filters.source')}
            options={sourceFilterOptions}
            selectedValues={sourceFilter === 'all' ? [] : [sourceFilter]}
            onChange={(nextValues) =>
              setSourceFilter((nextValues[0] as ChannelSourceFilter) ?? 'all')}
            singleSelect
            searchable={false}
            clearText={t('plugins.accounts.filters.clear')}
          />
          <ChannelFacetedFilter
            title={t('plugins.accounts.filters.status')}
            options={statusFilterOptions}
            selectedValues={statusFilter}
            onChange={handleStatusFilterChange}
            searchable={false}
            clearText={t('plugins.accounts.filters.clear')}
            selectedCountLabel={(count) =>
              t('plugins.accounts.filters.selectedCount', { count })}
            extraActiveBadge={
              showEmptyPlugins && statusFilter.length === 0
                ? t('plugins.accounts.filters.includeEmptyBadge')
                : undefined
            }
            footer={
              stats.emptyPluginChannels > 0 && !accountsLoadFailed ? (
                <button
                  type="button"
                  className={facetedStyles.optionButton}
                  aria-pressed={showEmptyPlugins}
                  onClick={() => setShowEmptyPlugins((current) => !current)}
                >
                  <span
                    className={`${facetedStyles.checkbox}${
                      showEmptyPlugins ? ` ${facetedStyles.checkboxChecked}` : ''
                    }`}
                    aria-hidden="true"
                  >
                    {showEmptyPlugins ? <Check size={11} aria-hidden="true" /> : null}
                  </span>
                  <span className={facetedStyles.optionLabel}>
                    {t('plugins.accounts.filters.includeEmpty')}
                  </span>
                  <span className={facetedStyles.optionCount}>
                    {stats.emptyPluginChannels}
                  </span>
                </button>
              ) : undefined
            }
          />
          <ChannelFacetedFilter
            title={t('plugins.accounts.filters.tags')}
            options={tagFilterOptions}
            selectedValues={tagFilter ? [tagFilter] : []}
            onChange={(nextValues) => setTagFilter(nextValues[0] ?? '')}
            singleSelect
            searchPlaceholder={t('plugins.accounts.filters.searchTags')}
            emptyText={t('plugins.accounts.filters.emptyTags')}
            clearText={t('plugins.accounts.filters.clear')}
            selectedCountLabel={(count) =>
              t('plugins.accounts.filters.selectedCount', { count })}
          />
          <ChannelFacetedFilter
            title={t('plugins.accounts.filters.model')}
            options={modelFilterOptions}
            selectedValues={modelFilter ? [modelFilter] : []}
            onChange={(nextValues) => setModelFilter(nextValues[0] ?? '')}
            singleSelect
            searchPlaceholder={t('plugins.accounts.filters.searchModel')}
            emptyText={t('plugins.accounts.filters.emptyModel')}
            clearText={t('plugins.accounts.filters.clear')}
            selectedCountLabel={(count) =>
              t('plugins.accounts.filters.selectedCount', { count })}
            monospaceOptions
            popoverWidth={280}
          />
          {hasActiveFacetFilters ? (
            <button
              type="button"
              className={styles.resetFilterButton}
              onClick={handleResetFacetFilters}
            >
              <span>{t('plugins.accounts.filters.reset')}</span>
              <X size={13} aria-hidden="true" />
            </button>
          ) : null}
          <Dropdown
            trigger={['click']}
            placement="bottomRight"
            menu={{
              items: channelSortMenuItems,
              onClick: ({ key }) => {
                if (key === 'toggle-reorder') {
                  handleToggleReorderMode();
                  return;
                }
                void handleChannelSortModeChange(normalizePluginListSortMode(key));
              },
            }}
          >
            <button
              type="button"
              className={`${styles.sortTrigger} ${
                reorderMode || resolvedChannelSortMode !== 'default'
                  ? styles.sortTriggerActive
                  : ''
              }`}
              aria-haspopup="menu"
              aria-label={channelSortLabel}
            >
              {renderPluginSortIcon(
                resolvedChannelSortMode,
                13,
                styles.sortTriggerIcon,
              )}
              <span>{channelSortLabel}</span>
              <ChevronDown size={12} className={styles.sortTriggerChevron} aria-hidden="true" />
            </button>
          </Dropdown>
          <ChannelColumnSettings
            columns={columnSettingItems}
            onToggle={handleToggleColumn}
            onReset={handleResetColumns}
          />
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
            checked={allPageSelected}
            indeterminate={somePageSelected}
            onChange={(event) => handleTogglePageSelection(event.target.checked)}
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

      {reorderMode && !bulkMode && rows.length > 1 ? (
        <div
          className={styles.reorderBar}
          role="region"
          aria-label={t('plugins.accounts.sort.toggleReorder')}
        >
          <span className={styles.reorderBarHint}>
            <GripVertical size={14} aria-hidden="true" />
            <span>{t('plugins.accounts.sort.reorderBarHint')}</span>
          </span>
          <div className={styles.bulkBarActions}>
            <button
              type="button"
              className={`${styles.actionButton} ${styles.actionButtonPrimary}`}
              onClick={() => setReorderMode(false)}
            >
              <Check size={14} aria-hidden="true" />
              <span>{t('plugins.accounts.sort.toggleReorderDone')}</span>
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
        <>
          <div className={styles.tableScroll} role="region" aria-label={t('plugins.accounts.providersTitle')}>
            <div className={styles.tableHeader} style={tableGridStyle}>
              {bulkMode ? (
                <span className={styles.bulkCheckboxCell}>
                  <Checkbox
                    checked={allPageSelected}
                    indeterminate={somePageSelected}
                    aria-label={t('plugins.accounts.tags.bulk.selectAll')}
                    onChange={(event) => handleTogglePageSelection(event.target.checked)}
                  />
                </span>
              ) : null}
              {showDragColumn ? (
                <span className={styles.dragHandleCell} aria-hidden="true" />
              ) : null}
              <ResizableGridHeaderCell
                placement="between"
                active={resizingKey === 'channel'}
                onResizeStart={(event) => startResize('channel', event)}
                onReset={() => resetColumnWidth('channel')}
              >
                <Tooltip
                  title={t('plugins.accounts.sort.headerTooltip', {
                    mode: channelSortLabel,
                  })}
                >
                  <button
                    type="button"
                    className={styles.channelSortHeaderButton}
                    aria-label={t('plugins.accounts.sort.headerAria', {
                      mode: channelSortLabel,
                    })}
                    onClick={handleChannelHeaderSortClick}
                  >
                    <span>{t('plugins.accounts.table.channel')}</span>
                    {resolvedChannelSortMode === 'name_asc' ? (
                      <ArrowUp
                        size={12}
                        className={styles.channelSortHeaderIconActive}
                        aria-hidden="true"
                      />
                    ) : resolvedChannelSortMode === 'name_desc' ? (
                      <ArrowDown
                        size={12}
                        className={styles.channelSortHeaderIconActive}
                        aria-hidden="true"
                      />
                    ) : (
                      <ArrowUpDown
                        size={12}
                        className={styles.channelSortHeaderIcon}
                        aria-hidden="true"
                      />
                    )}
                  </button>
                </Tooltip>
              </ResizableGridHeaderCell>
              {columnVisibility.source
                ? renderResizableColumnHeader('source', t('plugins.accounts.table.source'))
                : null}
              {columnVisibility.tags
                ? renderResizableColumnHeader('tags', t('plugins.accounts.table.tags'))
                : null}
              {columnVisibility.endpoints
                ? renderResizableColumnHeader('endpoints', t('plugins.accounts.table.endpoints'))
                : null}
              {columnVisibility.account
                ? renderResizableColumnHeader('account', t('plugins.accounts.table.account'))
                : null}
              {columnVisibility.quota
                ? renderResizableColumnHeader('quota', t('plugins.accounts.table.quota'))
                : null}
              {columnVisibility.proxy
                ? renderResizableColumnHeader('proxy', t('plugins.accounts.table.proxy'))
                : null}
              {columnVisibility.status
                ? renderResizableColumnHeader('status', t('plugins.accounts.table.status'))
                : null}
              <ResizableGridHeaderCell
                placement="edge"
                align="right"
                active={resizingKey === 'actions'}
                onResizeStart={(event) => startResize('actions', event)}
                onReset={() => resetColumnWidth('actions')}
              >
                {t('plugins.accounts.table.actions')}
              </ResizableGridHeaderCell>
            </div>
            {showDragColumn ? (
              <DndContext
                sensors={channelSensors}
                collisionDetection={closestCenter}
                modifiers={[restrictToVerticalAxis]}
                onDragEnd={(event) => void handleChannelDragEnd(event)}
              >
                <SortableContext
                  items={paginated.pageItems.map((row) => row.provider.id)}
                  strategy={verticalListSortingStrategy}
                >
                  {paginated.pageItems.map(renderRow)}
                </SortableContext>
              </DndContext>
            ) : (
              paginated.pageItems.map(renderRow)
            )}
          </div>
          <PluginTablePagination
            page={paginated.page}
            pageCount={paginated.pageCount}
            pageSize={pageSize}
            startIndex={paginated.startIndex}
            endIndex={paginated.endIndex}
            total={paginated.total}
            selectedCount={bulkMode ? selectedRows.length : 0}
            onPageChange={setPage}
            onPageSizeChange={handlePageSizeChange}
          />
        </>
      ) : null}

      <PluginProviderDetailDrawer
        open={Boolean(selectedPluginProvider)}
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
        onAccountsChanged={handleDrawerAccountsChanged}
        onAccountSignedIn={refreshAfterSignIn}
        onProvidersChanged={reloadPluginProviders}
        checkinSlots={selectedProviderCheckin.slots}
        checkinWindowLabel={selectedProviderCheckin.windowLabel}
        onOpenCheckinOrchestration={() => {
          setDetailProvider(null);
          setCheckinOpen(true);
        }}
        onProviderAutoCheckinChanged={(providerId, enabled) => {
          setPluginProviders((current) => current.map((provider) => (
            provider.id === providerId
              ? { ...provider, autoCheckin: enabled }
              : provider
          )));
          void reloadCheckinSnapshot();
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
        onProviderProxyChanged={(providerId, proxy) => {
          setPluginProviders((current) => current.map((provider) => (
            provider.id === providerId
              ? { ...provider, proxy }
              : provider
          )));
        }}
        onAccountProxyChanged={(providerId, accountKey, proxy) => {
          setAccounts((current) => current.map((account) => (
            account.provider === providerId && account.account === accountKey
              ? { ...account, proxy }
              : account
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

      <CheckinOrchestrationModal
        open={active && checkinOpen}
        onClose={() => setCheckinOpen(false)}
        snapshot={checkinSnapshot}
        loading={checkinSnapshotLoading}
        loadError={checkinSnapshotError}
        onRefresh={reloadCheckinSnapshot}
        providers={pluginProviders}
        accounts={accounts}
      />

      <PluginProviderTestModal
        open={active && Boolean(testProvider)}
        provider={testProvider}
        onClose={() => setTestProvider(null)}
      />

      <AddChannelOrAccountModal
        open={active && pickerOpen}
        providers={pluginProviders}
        customChannels={customChannels}
        accountCountByProvider={accountCountByProvider}
        hasProviderPlugins={hasProviderPlugins}
        onClose={() => setPickerOpen(false)}
        onSelectPlugin={handlePickerSelectPlugin}
        onSelectTemplate={handlePickerSelectTemplate}
        onCreateBlankCustom={handlePickerCreateBlankCustom}
        onSelectCustomChannel={handlePickerSelectCustomChannel}
        onBrowseMarket={handlePickerBrowseMarket}
      />

      <PluginLoginModal
        open={active && Boolean(directLoginProvider)}
        provider={directLoginProvider}
        onClose={() => setDirectLoginProvider(null)}
        onSignedIn={handleDirectLoginSignedIn}
      />

      <CustomChannelEditorModal
        open={active && editorOpen}
        channel={editorChannel}
        initialPresetId={editorInitialPresetId}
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
        open={active && Boolean(overrideTarget)}
        target={overrideTarget}
        onClose={() => setOverrideTarget(null)}
        onSaved={handleOverrideSaved}
      />

      <CustomChannelTransformModal
        open={active && Boolean(transformTarget)}
        target={transformTarget}
        onClose={() => setTransformTarget(null)}
        onSaved={handleTransformSaved}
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
        quotaRecord={keysChannel
          ? quotaRecordsByChannelId.get(keysChannel.id) ?? null
          : null}
        usageEnabled={keysChannel?.usageQuery?.enabled === true}
        onQuotaChanged={handleChannelQuotaChanged}
      />

      <CustomChannelUsageModal
        open={active && Boolean(usageChannel)}
        channel={usageChannel}
        onClose={() => setUsageChannel(null)}
        onSaved={handleCustomChannelModalSaved}
      />

      <AddPluginToCliModal
        open={active && Boolean(addToCliProvider)}
        provider={addToCliProvider}
        accounts={addToCliAccounts}
        onClose={() => setAddToCliProvider(null)}
      />

      <ChannelRateLimitModal
        open={active && Boolean(rateLimitTarget)}
        channelId={rateLimitTarget?.channelId ?? null}
        channelName={rateLimitTarget?.channelName ?? ''}
        credentialLabel={rateLimitTarget?.credentialLabel ?? 'account'}
        initialConfig={rateLimitTarget?.config ?? null}
        availableModels={rateLimitTarget?.availableModels ?? []}
        onClose={() => {
          setRateLimitTarget(null);
          // Resets/clears happen inside the modal; refresh the table snapshot
          // so row badges never keep stale counters after closing.
          void reloadRateLimitStatuses();
        }}
        onSaved={handleRateLimitSaved}
      />
    </div>
  );
};

export default PluginAccountsView;
