import React from 'react';
import { DatePicker, Empty, Select, Switch, Table, Tooltip } from '@/ui';
import { listen } from '@tauri-apps/api/event';
import { platform } from '@tauri-apps/plugin-os';
import dayjs from 'dayjs';
import type { ColumnsType, ColumnType } from '@/ui';
import {
  AlertCircle,
  ArrowLeftRight,
  CalendarDays,
  CircleHelp,
  Clock,
  DollarSign,
  FolderTree,
  Gauge,
  Pencil,
  RefreshCw,
  Server,
  SlidersHorizontal,
  Terminal,
} from 'lucide-react';
import { useTranslation } from 'react-i18next';
import { useRuntimeStore } from '@/stores/runtimeStore';
import { useKeepAlive } from '@/components/layout/KeepAliveOutlet';
import InlineNotice from '@/components/common/InlineNotice';
import {
  computeResizableTableScrollX,
  ResizableTableHeaderCell,
  useResizableColumns,
  type ColumnWidthSpecs,
  type ResizableTableHeaderCellProps,
  type UseResizableColumnsResult,
} from '@/components/common/TableColumnResize';
import { ManagementSegmented } from '../../shared/management';
import {
  getGatewayDashboardLayout,
  getGatewayUsageRange,
  getProxyGatewayModelStats,
  getProxyGatewayProjectStats,
  getProxyGatewayProviderStats,
  getProxyGatewaySettings,
  getProxyGatewayUsageSummary,
  getProxyGatewayUsageSummaryByCli,
  getProxyGatewayUsageTools,
  getProxyGatewayUsageTrends,
  listPluginGatewayWidgets,
  listPluginPanels,
  saveGatewayDashboardLayout,
  saveGatewayUsageRange,
  updateProxyGatewaySettings,
  type GatewayDashboardLayout,
  type GatewayDashboardReplacesSlot,
  type GatewayDashboardWidgetConfig,
  type GatewayDynamicUsageTool,
  type GatewayUsageRangeValue,
  type GatewayUsageSummaryByCli,
  type GatewayUsageTool,
  type GatewayUsageToolFilter,
  GATEWAY_USAGE_TOOLS,
  type GatewayModelStats,
  type GatewayModelStatsGroupBy,
  type GatewayProjectStats,
  type GatewayProviderStats,
  type GatewayUsageSummary,
  type GatewayUsageTrendPoint,
  type ProxyGatewayStatus,
  type RegisteredPluginGatewayWidget,
  type RegisteredPluginPanel,
} from '@/services';
import {
  buildGatewayCliFilterOptions,
  formatCacheHitRate,
  formatCompactInteger,
  formatDuration,
  formatGatewayError,
  formatGatewayUsageToolLabel,
  formatInteger,
  gatewayProjectName,
  formatUsd,
  gatewayUsageRangeKey,
  gatewayUsageRangeToStored,
  getGatewayRequestsPerMinute,
  GATEWAY_USAGE_RANGE_PRESETS,
  isGatewayUsageRangePreset,
  resolveGatewayUsageRange,
  unpricedModelIds,
  type GatewayUsageRangePreset,
  type GatewayUsageRangeSelection,
  type ResolvedGatewayUsageRange,
} from '../utils/gatewayFormatters';
import {
  formatContextTierThreshold,
  resolveEffectiveTierPricing,
} from '../utils/modelPricing';
import ModelPricingModal from './ModelPricingModal';
import GatewayUsageOverview from './GatewayUsageOverview';
import GatewayActivityHeatmap from './GatewayActivityHeatmap';
import GatewayUsageTrendChart from './GatewayUsageTrendChart';
import GatewayCustomChartCard, { type GatewayCustomChartData } from './GatewayCustomChartCard';
import GatewayChannelQuotasCard from './GatewayChannelQuotasCard';
import GatewayPluginWidgetFrame, {
  type GatewayWidgetFilterState,
} from './GatewayPluginWidgetFrame';
import GatewayDashboardCustomizeDrawer from './GatewayDashboardCustomizeDrawer';
import GatewayWidgetEditorModal, {
  type GatewayWidgetEditorMode,
  type GatewayWidgetEditorPreviewData,
} from './GatewayWidgetEditorModal';
import { resolveGatewayHeatmapRange } from '../utils/gatewayHeatmap';
import type { GatewayUsageMetric } from '../utils/gatewayTrends';
import {
  addDashboardWidget,
  createDefaultGatewayDashboardLayout,
  needsChannelQuotasQuery,
  needsCliSummaryQuery,
  needsHeatmapQuery,
  removeDashboardWidget,
  replaceDashboardWidget,
  resolveVisibleWidgets,
} from '../utils/gatewayDashboard';
import { resolveGatewayWidgetDisplayTitle } from '../utils/gatewayDashboardLabels';
import styles from './GatewayStatisticsView.module.less';

const { RangePicker } = DatePicker;

type GatewayCustomRange = [ReturnType<typeof dayjs>, ReturnType<typeof dayjs>];

/**
 * Restore a persisted range into the picker's value type. Relative presets
 * need no bounds; `custom` rebuilds dayjs objects from the stored unix seconds.
 */
const restoreRangeSelection = (stored: GatewayUsageRangeValue): GatewayUsageRangeSelection => {
  const preset: GatewayUsageRangePreset = isGatewayUsageRangePreset(stored.preset)
    ? stored.preset
    : 'today';
  if (preset !== 'custom') {
    return { preset };
  }
  const start = stored.start_date ? dayjs(stored.start_date * 1000) : null;
  const end = stored.end_date ? dayjs(stored.end_date * 1000) : null;
  return {
    preset: 'custom',
    customRange: (start || end ? [start, end] : null) as GatewayCustomRange | null,
  };
};

type GatewayCliFilter = 'all' | GatewayUsageToolFilter;
type StatsTabKey = 'providers' | 'models' | 'projects';

type ProviderStatsColumnKey =
  | 'provider_name'
  | 'request_count'
  | 'total_tokens'
  | 'cache_hit_rate'
  | 'success_rate'
  | 'avg_latency_ms'
  | 'total_cost_usd';

type ModelStatsColumnKey =
  | 'model'
  | 'request_count'
  | 'total_tokens'
  | 'cache_hit_rate'
  | 'success_rate'
  | 'avg_latency_ms'
  | 'total_cost_usd';

type ProjectStatsColumnKey =
  | 'project_path'
  | 'session_count'
  | 'request_count'
  | 'total_tokens'
  | 'top_model'
  | 'last_active'
  | 'total_cost_usd';

const PROVIDER_STATS_COLUMN_WIDTHS_STORAGE_KEY = 'ai-toolbox:gateway-stats-providers:column-widths';
const MODEL_STATS_COLUMN_WIDTHS_STORAGE_KEY = 'ai-toolbox:gateway-stats-models:column-widths';
const PROJECT_STATS_COLUMN_WIDTHS_STORAGE_KEY = 'ai-toolbox:gateway-stats-projects:column-widths';

const PROVIDER_STATS_TABLE_MIN_SCROLL_X = 880;
const MODEL_STATS_TABLE_MIN_SCROLL_X = 880;
const PROJECT_STATS_TABLE_MIN_SCROLL_X = 960;

const PROVIDER_STATS_COLUMN_WIDTH_SPECS: ColumnWidthSpecs<ProviderStatsColumnKey> = {
  provider_name: { minWidth: 96 },
  request_count: { minWidth: 64 },
  total_tokens: { minWidth: 72 },
  cache_hit_rate: { minWidth: 72 },
  success_rate: { minWidth: 68 },
  avg_latency_ms: { minWidth: 68 },
  total_cost_usd: { minWidth: 72 },
};

// Scroll-x estimates before any column is resized (sum 880, equal to the
// table's minimum) and the drag fallback width when a header cell cannot be
// measured. `provider_name` stays flexible until the user drags it.
const PROVIDER_STATS_COLUMN_DEFAULT_WIDTHS: Record<ProviderStatsColumnKey, number> = {
  provider_name: 180,
  request_count: 110,
  total_tokens: 130,
  cache_hit_rate: 120,
  success_rate: 110,
  avg_latency_ms: 110,
  total_cost_usd: 120,
};

const MODEL_STATS_COLUMN_WIDTH_SPECS: ColumnWidthSpecs<ModelStatsColumnKey> = {
  model: { minWidth: 110 },
  request_count: { minWidth: 64 },
  total_tokens: { minWidth: 72 },
  cache_hit_rate: { minWidth: 72 },
  success_rate: { minWidth: 68 },
  avg_latency_ms: { minWidth: 68 },
  total_cost_usd: { minWidth: 72 },
};

// Sum 880, equal to the table's minimum, so the default layout is unchanged.
// `model` stays flexible until the user drags it.
const MODEL_STATS_COLUMN_DEFAULT_WIDTHS: Record<ModelStatsColumnKey, number> = {
  model: 180,
  request_count: 110,
  total_tokens: 130,
  cache_hit_rate: 120,
  success_rate: 110,
  avg_latency_ms: 110,
  total_cost_usd: 120,
};

const PROJECT_STATS_COLUMN_WIDTH_SPECS: ColumnWidthSpecs<ProjectStatsColumnKey> = {
  project_path: { minWidth: 110 },
  session_count: { minWidth: 64 },
  request_count: { minWidth: 64 },
  total_tokens: { minWidth: 72 },
  top_model: { minWidth: 88 },
  last_active: { minWidth: 72 },
  total_cost_usd: { minWidth: 72 },
};

// Sum 960, equal to the table's minimum, so the default layout is unchanged.
// `project_path` stays flexible until the user drags it.
const PROJECT_STATS_COLUMN_DEFAULT_WIDTHS: Record<ProjectStatsColumnKey, number> = {
  project_path: 200,
  session_count: 110,
  request_count: 110,
  total_tokens: 130,
  top_model: 170,
  last_active: 120,
  total_cost_usd: 120,
};

const buildColumnScrollEstimates = <K extends string>(
  defaultWidths: Record<K, number>,
): readonly { key: K; defaultWidth: number }[] =>
  (Object.keys(defaultWidths) as K[]).map((key) => ({
    key,
    defaultWidth: defaultWidths[key],
  }));

const PROVIDER_STATS_COLUMN_SCROLL_ESTIMATES =
  buildColumnScrollEstimates(PROVIDER_STATS_COLUMN_DEFAULT_WIDTHS);
const MODEL_STATS_COLUMN_SCROLL_ESTIMATES =
  buildColumnScrollEstimates(MODEL_STATS_COLUMN_DEFAULT_WIDTHS);
const PROJECT_STATS_COLUMN_SCROLL_ESTIMATES =
  buildColumnScrollEstimates(PROJECT_STATS_COLUMN_DEFAULT_WIDTHS);

/**
 * Builds the AntD `width` / `onHeaderCell` pair for one resizable column.
 * Flexible columns keep AntD's automatic width until the user drags them, so
 * an untouched table renders exactly as it did before resize support.
 */
const buildResizableAntdColumnProps = <RowType, K extends string>(
  resizer: UseResizableColumnsResult<K>,
  columnKey: K,
  defaultWidths: Record<K, number>,
  options: { flexible?: boolean } = {},
): Pick<ColumnType<RowType>, 'width' | 'onHeaderCell'> => ({
  width: resizer.columnWidths[columnKey]
    ?? (options.flexible ? undefined : defaultWidths[columnKey]),
  onHeaderCell: () => ({
    resizable: true,
    resizing: resizer.resizingKey === columnKey,
    onResizeStart: (event: React.PointerEvent<HTMLSpanElement>) =>
      resizer.startResize(columnKey, event, defaultWidths[columnKey]),
    onResizeReset: () => resizer.resetColumnWidth(columnKey),
  } as ResizableTableHeaderCellProps),
});

interface GatewayStatisticsViewProps {
  refreshKey?: number;
  gatewayStatus?: ProxyGatewayStatus | null;
}

interface StatisticsState {
  summary: GatewayUsageSummary | null;
  trends: GatewayUsageTrendPoint[];
  // The range the displayed trends were queried with. The chart pads empty
  // buckets up to these bounds, so it must be the range that produced the
  // data, not one re-resolved from the preset at render time.
  trendRange: ResolvedGatewayUsageRange | null;
  // Range-selection key (`gatewayUsageRangeKey`) the displayed data was
  // queried for. The filter push compares it against the current selection so
  // a render before the clear effect cannot pair a new preset with old bounds.
  trendRangeKey: string | null;
  providerStats: GatewayProviderStats[];
  modelStats: GatewayModelStats[];
  projectStats: GatewayProjectStats[];
}

interface WidgetMetricSelection {
  baseMetric: GatewayUsageMetric;
  metric: GatewayUsageMetric;
}

interface DashboardEditorState {
  mode: GatewayWidgetEditorMode;
  widget: GatewayDashboardWidgetConfig | null;
  replaceSlot: GatewayDashboardReplacesSlot | null;
}

const emptyState: StatisticsState = {
  summary: null,
  trends: [],
  trendRange: null,
  trendRangeKey: null,
  providerStats: [],
  modelStats: [],
  projectStats: [],
};

/** Model ids are named inline in a 10px hint line; past a few the count suffices. */
const UNPRICED_MODEL_NAME_LIMIT = 3;

/** Built-in default widgets keep their slot even when an older layout omits it. */
const BUILT_IN_SLOT_BY_WIDGET_ID: Record<string, GatewayDashboardReplacesSlot> = {
  overview: 'overview',
  trend: 'trend',
  breakdown: 'breakdown',
  heatmap: 'heatmap',
};

const resolveWidgetReplaceSlot = (
  widget: GatewayDashboardWidgetConfig,
): GatewayDashboardReplacesSlot | null => {
  if (widget.replacesSlot) {
    return widget.replacesSlot;
  }
  return BUILT_IN_SLOT_BY_WIDGET_ID[widget.id] ?? null;
};

const isGatewayUsageMetric = (metric: string | null | undefined): metric is GatewayUsageMetric =>
  metric === 'tokens' || metric === 'cost' || metric === 'requests';

const resolveWidgetBaseMetric = (metric: string | null | undefined): GatewayUsageMetric =>
  isGatewayUsageMetric(metric) ? metric : 'tokens';

const toCliKey = (value: GatewayCliFilter): GatewayUsageToolFilter | undefined =>
  value === 'all' ? undefined : value;

const statusColor = (rate: number) => {
  if (rate >= 95) {
    return 'var(--color-status-success)';
  }
  if (rate >= 80) {
    return 'var(--color-status-warning)';
  }
  return 'var(--color-status-error)';
};

const providerDisplayName = (
  t: ReturnType<typeof useTranslation>['t'],
  providerId: string,
  providerName: string | null,
) => {
  if (providerName) {
    return providerName;
  }
  if (providerId === 'session') {
    return t('gateway.page.requests.localSession');
  }
  if (providerId === 'unknown') {
    return t('gateway.page.statistics.providerUnselected');
  }
  return providerId;
};

const providerDisplayMeta = (
  t: ReturnType<typeof useTranslation>['t'],
  language: string,
  cliKey: GatewayUsageTool,
  appType: string | null | undefined,
  dynamicToolsByKey: ReadonlyMap<string, GatewayDynamicUsageTool> | null,
) => formatGatewayUsageToolLabel(t, language, cliKey, appType, dynamicToolsByKey);

const providerDisplayTitle = (displayName: string, providerId?: string | null) => {
  const id = providerId?.trim();
  if (!id || id === 'session' || id === 'unknown' || id === displayName) {
    return displayName;
  }
  return `${displayName} (${id})`;
};

const GatewayStatisticsView: React.FC<GatewayStatisticsViewProps> = ({ refreshKey = 0, gatewayStatus }) => {
  const { t, i18n } = useTranslation();
  const { isActive } = useKeepAlive();
  // The status bar usage toggle only exists on platforms with a supported
  // status bar; Windows skips the control and its settings read entirely.
  const { capabilities } = useRuntimeStore();
  const currentPlatform = React.useMemo(() => platform(), []);
  const isLinux = currentPlatform === 'linux';
  const supportsStatusBarUsage = capabilities.supportsTray && (currentPlatform === 'macos' || currentPlatform === 'linux');
  const [cliFilter, setCliFilter] = React.useState<GatewayCliFilter>('all');
  const [range, setRange] = React.useState<GatewayUsageRangeSelection>({ preset: 'today' });
  // The saved range is restored before the first query so the page never
  // briefly loads "today" and then jumps to the user's actual window (and the
  // tray never sees that intermediate range written back).
  const [rangeRestored, setRangeRestored] = React.useState(false);
  const lastSavedRangeKeyRef = React.useRef<string | null>(null);
  const [activeStatsTab, setActiveStatsTab] = React.useState<StatsTabKey>('providers');
  const [modelGroupBy, setModelGroupBy] = React.useState<GatewayModelStatsGroupBy>('upstream');
  const modelGroupByRef = React.useRef<GatewayModelStatsGroupBy>('upstream');
  const [refreshIntervalMs, setRefreshIntervalMs] = React.useState(30_000);
  const [showPricingModal, setShowPricingModal] = React.useState(false);
  const [state, setState] = React.useState<StatisticsState>(emptyState);
  const [dynamicTools, setDynamicTools] = React.useState<GatewayDynamicUsageTool[]>([]);
  const [heatmapTrends, setHeatmapTrends] = React.useState<GatewayUsageTrendPoint[]>([]);
  const [loading, setLoading] = React.useState(false);
  const [modelStatsLoading, setModelStatsLoading] = React.useState(false);
  const [error, setError] = React.useState<string | null>(null);
  const [statusBarUsageEnabled, setStatusBarUsageEnabled] = React.useState(false);
  const [statusBarUsageLoaded, setStatusBarUsageLoaded] = React.useState(false);
  const [statusBarUsageSaving, setStatusBarUsageSaving] = React.useState(false);
  const statusBarUsageSavingRef = React.useRef(false);
  const [layout, setLayout] = React.useState<GatewayDashboardLayout>(
    () => createDefaultGatewayDashboardLayout(),
  );
  const [layoutLoaded, setLayoutLoaded] = React.useState(false);
  const [layoutError, setLayoutError] = React.useState<string | null>(null);
  const [pluginGatewayWidgets, setPluginGatewayWidgets] = React.useState<RegisteredPluginGatewayWidget[]>([]);
  const [pluginPanels, setPluginPanels] = React.useState<RegisteredPluginPanel[]>([]);
  const [pluginWidgetsLoaded, setPluginWidgetsLoaded] = React.useState(false);
  const [pluginPanelsLoaded, setPluginPanelsLoaded] = React.useState(false);
  const [customizeOpen, setCustomizeOpen] = React.useState(false);
  const [editorState, setEditorState] = React.useState<DashboardEditorState | null>(null);
  const [cliStats, setCliStats] = React.useState<GatewayUsageSummaryByCli[]>([]);
  const [cliLoading, setCliLoading] = React.useState(false);
  const [heatmapLoading, setHeatmapLoading] = React.useState(false);
  const [refreshSeq, setRefreshSeq] = React.useState(0);
  const [widgetMetricSelections, setWidgetMetricSelections] = React.useState<
    Record<string, WidgetMetricSelection>
  >({});
  const statisticsRequestIdRef = React.useRef(0);
  const modelStatsRequestIdRef = React.useRef(0);
  const heatmapRequestIdRef = React.useRef(0);
  const cliSummaryRequestIdRef = React.useRef(0);
  const pluginContributionsRequestIdRef = React.useRef(0);
  const providerColumnsResizer = useResizableColumns({
    storageKey: PROVIDER_STATS_COLUMN_WIDTHS_STORAGE_KEY,
    specs: PROVIDER_STATS_COLUMN_WIDTH_SPECS,
  });
  const modelColumnsResizer = useResizableColumns({
    storageKey: MODEL_STATS_COLUMN_WIDTHS_STORAGE_KEY,
    specs: MODEL_STATS_COLUMN_WIDTH_SPECS,
  });
  const projectColumnsResizer = useResizableColumns({
    storageKey: PROJECT_STATS_COLUMN_WIDTHS_STORAGE_KEY,
    specs: PROJECT_STATS_COLUMN_WIDTH_SPECS,
  });
  const tableComponents = React.useMemo(
    () => ({ header: { cell: ResizableTableHeaderCell } }),
    [],
  );

  const effectiveCliKey = toCliKey(cliFilter);
  const editorOpen = editorState !== null;
  const visibleWidgets = React.useMemo(() => resolveVisibleWidgets(layout), [layout]);
  const heatmapNeeded = needsHeatmapQuery(layout) || editorOpen;
  const cliSummaryNeeded = needsCliSummaryQuery(layout) || editorOpen;
  const channelQuotasNeeded = needsChannelQuotasQuery(layout);
  const dynamicToolsByKey = React.useMemo(
    () => new Map(dynamicTools.map((tool) => [tool.key, tool])),
    [dynamicTools],
  );
  const cliOptions = React.useMemo(
    () => buildGatewayCliFilterOptions(t, i18n.language, dynamicTools, GATEWAY_USAGE_TOOLS),
    [t, i18n.language, dynamicTools],
  );
  const unpricedModels = React.useMemo(
    () => unpricedModelIds(state.modelStats),
    [state.modelStats],
  );
  const requestRate = getGatewayRequestsPerMinute(gatewayStatus, effectiveCliKey);
  const rangeLabel = range.preset === 'custom'
    ? t('gateway.page.statistics.range.custom')
    : t(`gateway.page.statistics.range.${range.preset}`);
  const fallbackRange = React.useMemo(() => resolveGatewayUsageRange(range), [range]);
  const currentRangeKey = gatewayUsageRangeKey(range);
  const activeRangeForFilter = state.trendRange && state.trendRangeKey === currentRangeKey
    ? state.trendRange
    : fallbackRange;
  const gatewayFilter = React.useMemo<GatewayWidgetFilterState>(() => ({
    cliKey: effectiveCliKey ?? null,
    preset: range.preset,
    startDate: activeRangeForFilter.startDate,
    endDate: activeRangeForFilter.endDate,
    refreshSeq,
  }), [
    effectiveCliKey,
    range.preset,
    state.trendRangeKey,
    currentRangeKey,
    activeRangeForFilter.startDate,
    activeRangeForFilter.endDate,
    refreshSeq,
  ]);
  const customChartData = React.useMemo<GatewayCustomChartData>(() => ({
    trends: state.trends,
    trendStartDate: state.trendRange?.startDate ?? 0,
    trendEndDate: state.trendRange?.endDate ?? 0,
    providerStats: state.providerStats,
    modelStats: state.modelStats,
    projectStats: state.projectStats,
    cliStats,
  }), [state, cliStats]);
  const editorPreviewData = React.useMemo<GatewayWidgetEditorPreviewData>(() => ({
    trends: state.trends,
    trendStartDate: state.trendRange?.startDate ?? 0,
    trendEndDate: state.trendRange?.endDate ?? 0,
    providerStats: state.providerStats,
    modelStats: state.modelStats,
    projectStats: state.projectStats,
    cliStats,
    summary: state.summary,
    requestsPerMinute: requestRate,
    heatmapTrends,
  }), [state, cliStats, requestRate, heatmapTrends]);

  // Plugin CLIs come from the usage store, not the static tool list. A failed
  // read degrades to built-in tools only; it must not break the statistics
  // page or surface an error banner of its own.
  React.useEffect(() => {
    let disposed = false;
    void getProxyGatewayUsageTools()
      .then((tools) => {
        if (!disposed) setDynamicTools(tools);
      })
      .catch(() => {
        if (!disposed) setDynamicTools([]);
      });
    return () => {
      disposed = true;
    };
  }, [refreshKey]);

  // The status bar toggle is a secondary control: a failed read leaves it
  // disabled instead of surfacing an error banner over the statistics page.
  // It also never re-reads while a save is in flight, so a slow read cannot
  // overwrite the optimistic switch state.
  React.useEffect(() => {
    if (!supportsStatusBarUsage || statusBarUsageSavingRef.current) {
      return undefined;
    }
    let disposed = false;
    void getProxyGatewaySettings()
      .then((settings) => {
        if (disposed || statusBarUsageSavingRef.current) return;
        setStatusBarUsageEnabled(Boolean(settings.show_usage_in_status_bar));
        setStatusBarUsageLoaded(true);
      })
      .catch(() => {
        // Silent degradation: without a loaded value the switch stays disabled.
      });
    return () => {
      disposed = true;
    };
  }, [supportsStatusBarUsage, refreshKey]);

  // Plugin contributions are read-only metadata: refresh them silently from
  // Tauri plugin events without touching the dashboard layout or any open
  // editor draft. Only the initial load clears failed reads and sets the
  // loaded flags so plugin widgets are never misreported as uninstalled.
  const loadPluginContributions = React.useCallback(async (silent: boolean) => {
    const requestId = ++pluginContributionsRequestIdRef.current;
    const [widgetsResult, panelsResult] = await Promise.allSettled([
      listPluginGatewayWidgets(),
      listPluginPanels(),
    ]);
    if (requestId !== pluginContributionsRequestIdRef.current) {
      return;
    }
    if (widgetsResult.status === 'fulfilled') {
      setPluginGatewayWidgets(widgetsResult.value);
      setPluginWidgetsLoaded(true);
    } else if (!silent) {
      setPluginGatewayWidgets([]);
    }
    if (panelsResult.status === 'fulfilled') {
      setPluginPanels(panelsResult.value);
      setPluginPanelsLoaded(true);
    } else if (!silent) {
      setPluginPanels([]);
    }
  }, []);

  // Load the persisted dashboard layout and plugin contributions in parallel.
  // Failures degrade independently: a missing layout falls back to the
  // default four blocks, and a failed plugin read keeps the loaded flags false
  // so plugin widgets are never misreported as uninstalled.
  React.useEffect(() => {
    let disposed = false;
    void getGatewayDashboardLayout()
      .then((loadedLayout) => {
        if (!disposed) {
          setLayout(loadedLayout);
        }
      })
      .catch(() => {
        if (!disposed) {
          setLayout(createDefaultGatewayDashboardLayout());
        }
      })
      .finally(() => {
        if (!disposed) {
          setLayoutLoaded(true);
        }
      });
    void loadPluginContributions(false);
    return () => {
      disposed = true;
      pluginContributionsRequestIdRef.current += 1;
    };
  }, [loadPluginContributions]);

  React.useEffect(() => {
    let disposed = false;
    const unlisteners: Array<() => void> = [];
    const refreshPluginContributions = () => {
      void loadPluginContributions(true);
    };
    for (const eventName of ['plugins-changed', 'plugins-updated'] as const) {
      void listen(eventName, refreshPluginContributions).then((dispose) => {
        if (disposed) {
          dispose();
          return;
        }
        unlisteners.push(dispose);
      });
    }
    return () => {
      disposed = true;
      for (const dispose of unlisteners) {
        dispose();
      }
    };
  }, [loadPluginContributions]);

  // Switching the model grouping mode only refreshes the model table, so the
  // unrelated overview/trend/provider/project panels keep their rows and do
  // not flash through a full-page loading state.
  const loadModelStats = React.useCallback(async (groupBy: GatewayModelStatsGroupBy) => {
    const requestId = ++modelStatsRequestIdRef.current;
    setModelStatsLoading(true);
    try {
      const resolvedRange = resolveGatewayUsageRange(range);
      const stats = await getProxyGatewayModelStats(
        resolvedRange.startDate,
        resolvedRange.endDate,
        effectiveCliKey,
        groupBy,
      );
      if (requestId === modelStatsRequestIdRef.current) {
        setState((current) => ({ ...current, modelStats: stats }));
      }
    } catch (loadError) {
      if (requestId === modelStatsRequestIdRef.current) {
        setError(t('gateway.page.statistics.loadFailed', { error: formatGatewayError(loadError) }));
      }
    } finally {
      if (requestId === modelStatsRequestIdRef.current) {
        setModelStatsLoading(false);
      }
    }
  }, [effectiveCliKey, range, t]);

  const handleModelGroupByChange = React.useCallback(
    (nextGroupBy: GatewayModelStatsGroupBy) => {
      if (nextGroupBy === modelGroupByRef.current) {
        return;
      }
      modelGroupByRef.current = nextGroupBy;
      setModelGroupBy(nextGroupBy);
      if (rangeRestored && layoutLoaded) {
        void loadModelStats(nextGroupBy);
      }
    },
    [layoutLoaded, loadModelStats, rangeRestored],
  );

  const loadStatistics = React.useCallback(async () => {
    const requestId = ++statisticsRequestIdRef.current;
    const modelRequestId = ++modelStatsRequestIdRef.current;
    setRefreshSeq((seq) => seq + 1);
    setLoading(true);
    setModelStatsLoading(false);
    setError(null);
    try {
      const resolvedRange = resolveGatewayUsageRange(range);
      const resolvedRangeKey = gatewayUsageRangeKey(range);
      const [summary, trends, providerStats, modelStats, projectStats] = await Promise.all([
        getProxyGatewayUsageSummary(
          resolvedRange.startDate,
          resolvedRange.endDate,
          effectiveCliKey,
        ),
        getProxyGatewayUsageTrends(
          resolvedRange.startDate,
          resolvedRange.endDate,
          effectiveCliKey,
        ),
        getProxyGatewayProviderStats(
          resolvedRange.startDate,
          resolvedRange.endDate,
          effectiveCliKey,
        ),
        getProxyGatewayModelStats(
          resolvedRange.startDate,
          resolvedRange.endDate,
          effectiveCliKey,
          modelGroupByRef.current,
        ),
        getProxyGatewayProjectStats(
          resolvedRange.startDate,
          resolvedRange.endDate,
          effectiveCliKey,
        ),
      ]);
      if (requestId === statisticsRequestIdRef.current) {
        const modelStatsIsLatest = modelRequestId === modelStatsRequestIdRef.current;
        setState((current) => ({
          summary,
          trends,
          trendRange: resolvedRange,
          trendRangeKey: resolvedRangeKey,
          providerStats,
          modelStats: modelStatsIsLatest ? modelStats : current.modelStats,
          projectStats,
        }));
      }
    } catch (loadError) {
      if (requestId === statisticsRequestIdRef.current) {
        setError(t('gateway.page.statistics.loadFailed', { error: formatGatewayError(loadError) }));
      }
    } finally {
      if (requestId === statisticsRequestIdRef.current) {
        setLoading(false);
      }
    }
  }, [effectiveCliKey, range, t]);

  // The heatmap window is fixed at 365 days and independent of the range
  // filter, so it only follows the CLI filter, the refresh triggers and
  // whether the visible layout (or an open editor preview) needs it.
  const loadHeatmap = React.useCallback(async () => {
    if (!heatmapNeeded) {
      return;
    }
    const requestId = ++heatmapRequestIdRef.current;
    const heatmapRange = resolveGatewayHeatmapRange();
    setHeatmapLoading(true);
    try {
      const trends = await getProxyGatewayUsageTrends(
        heatmapRange.startDate,
        heatmapRange.endDate,
        effectiveCliKey,
      );
      if (requestId === heatmapRequestIdRef.current) {
        setHeatmapTrends(trends);
      }
    } catch {
      // A failed refresh keeps the previous calendar instead of blanking the
      // panel, and stays out of the statistics error banner: the heatmap is a
      // secondary view whose own range is not part of the main filter.
    } finally {
      if (requestId === heatmapRequestIdRef.current) {
        setHeatmapLoading(false);
      }
    }
  }, [effectiveCliKey, heatmapNeeded]);

  // Per-CLI totals are only queried when a widget (or the editor preview)
  // reads the `clis` dimension; the range is re-resolved on every call so
  // relative presets never freeze.
  const loadCliSummary = React.useCallback(async () => {
    if (!cliSummaryNeeded) {
      return;
    }
    const requestId = ++cliSummaryRequestIdRef.current;
    const resolvedRange = resolveGatewayUsageRange(range);
    setCliLoading(true);
    try {
      const stats = await getProxyGatewayUsageSummaryByCli(
        resolvedRange.startDate,
        resolvedRange.endDate,
      );
      if (requestId === cliSummaryRequestIdRef.current) {
        setCliStats(stats);
      }
    } catch {
      // Keep the previous totals silently; the main error banner belongs to
      // the five primary statistics queries only.
    } finally {
      if (requestId === cliSummaryRequestIdRef.current) {
        setCliLoading(false);
      }
    }
  }, [cliSummaryNeeded, range]);

  const handleToggleStatusBarUsage = async (checked: boolean) => {
    if (statusBarUsageSavingRef.current) return;
    const previousValue = statusBarUsageEnabled;
    statusBarUsageSavingRef.current = true;
    setStatusBarUsageSaving(true);
    setStatusBarUsageEnabled(checked);
    try {
      // Read the latest settings right before writing: saving a stale snapshot
      // would silently revert settings changed elsewhere (settings tab, tray).
      const latestSettings = await getProxyGatewaySettings();
      const savedSettings = await updateProxyGatewaySettings({
        ...latestSettings,
        show_usage_in_status_bar: checked,
      });
      setStatusBarUsageEnabled(Boolean(savedSettings.show_usage_in_status_bar));
    } catch (saveError) {
      setStatusBarUsageEnabled(previousValue);
      setError(
        t('settings.gateway.notice.saveFailed', { error: formatGatewayError(saveError) }),
      );
    } finally {
      statusBarUsageSavingRef.current = false;
      setStatusBarUsageSaving(false);
    }
  };

  const openAddEditor = React.useCallback(() => {
    setEditorState({ mode: 'add', widget: null, replaceSlot: null });
  }, []);

  const openEditEditor = React.useCallback((widget: GatewayDashboardWidgetConfig) => {
    setEditorState({
      mode: 'edit',
      widget,
      replaceSlot: resolveWidgetReplaceSlot(widget),
    });
  }, []);

  const openReplaceEditor = React.useCallback((widget: GatewayDashboardWidgetConfig) => {
    setEditorState({
      mode: 'replace',
      widget,
      replaceSlot: resolveWidgetReplaceSlot(widget),
    });
  }, []);

  const handleEditorSave = React.useCallback(async (
    nextWidget: GatewayDashboardWidgetConfig,
  ): Promise<boolean> => {
    if (!editorState) {
      return false;
    }
    let nextLayout: GatewayDashboardLayout;
    if (editorState.mode === 'add') {
      nextLayout = addDashboardWidget(layout, nextWidget);
    } else if (editorState.widget) {
      nextLayout = replaceDashboardWidget(layout, editorState.widget.id, {
        ...nextWidget,
        id: editorState.widget.id,
      });
    } else {
      return false;
    }
    try {
      const saved = await saveGatewayDashboardLayout(nextLayout);
      setLayout(saved);
      setLayoutError(null);
      setEditorState(null);
      return true;
    } catch (saveError) {
      console.error('Failed to save gateway dashboard layout:', saveError);
      return false;
    }
  }, [editorState, layout]);

  const handleRemoveWidget = React.useCallback(async (widgetId: string) => {
    const nextLayout = removeDashboardWidget(layout, widgetId);
    try {
      const saved = await saveGatewayDashboardLayout(nextLayout);
      setLayout(saved);
      setLayoutError(null);
    } catch (removeError) {
      setLayoutError(formatGatewayError(removeError));
    }
  }, [layout]);

  // Restore the persisted range once, before the first statistics query. The
  // effect below only saves ranges the user actually picked, so this read-back
  // can never echo a default value over the stored one.
  React.useEffect(() => {
    let disposed = false;
    void (async () => {
      try {
        const stored = await getGatewayUsageRange();
        if (disposed) return;
        const restored = restoreRangeSelection(stored);
        lastSavedRangeKeyRef.current = gatewayUsageRangeKey(restored);
        setRange(restored);
      } catch {
        // Keeping the page default (`today`) is safe: the tray already falls
        // back to "today" for a missing field, so both stay consistent. Treat
        // it as already saved so this failed read alone never writes a row.
        if (!disposed) {
          lastSavedRangeKeyRef.current = gatewayUsageRangeKey({ preset: 'today' });
        }
      } finally {
        if (!disposed) setRangeRestored(true);
      }
    })();
    return () => {
      disposed = true;
    };
  }, []);

  // Mirror the user's range into settings so the tray usage block follows it.
  // The tray rebuild is triggered by the backend command.
  React.useEffect(() => {
    if (!rangeRestored) return;
    const key = gatewayUsageRangeKey(range);
    if (key === lastSavedRangeKeyRef.current) return;
    lastSavedRangeKeyRef.current = key;
    void saveGatewayUsageRange(gatewayUsageRangeToStored(range)).catch((saveError) => {
      console.error('Failed to save gateway usage range:', saveError);
    });
  }, [range, rangeRestored]);

  React.useEffect(() => {
    // A new filter must not display the previous filter's totals while loading.
    setState(emptyState);
  }, [effectiveCliKey, range]);

  React.useEffect(() => {
    setHeatmapTrends([]);
  }, [effectiveCliKey]);

  React.useEffect(() => {
    // A new range must not keep the previous window's per-CLI totals.
    setCliStats([]);
  }, [range]);

  React.useEffect(() => {
    // Wait for the restore and layout load so the first query already uses the
    // saved window and does not fire based on the default layout's needs.
    if (!rangeRestored || !layoutLoaded) return undefined;
    void loadStatistics();
    return () => {
      statisticsRequestIdRef.current += 1;
      modelStatsRequestIdRef.current += 1;
    };
  }, [loadStatistics, refreshKey, rangeRestored, layoutLoaded]);

  React.useEffect(() => {
    if (!rangeRestored || !layoutLoaded) return undefined;
    if (!heatmapNeeded) {
      setHeatmapLoading(false);
      return undefined;
    }
    void loadHeatmap();
    return () => {
      heatmapRequestIdRef.current += 1;
    };
  }, [loadHeatmap, refreshKey, rangeRestored, layoutLoaded, heatmapNeeded]);

  React.useEffect(() => {
    if (!rangeRestored || !layoutLoaded) return undefined;
    if (!cliSummaryNeeded) {
      setCliLoading(false);
      return undefined;
    }
    void loadCliSummary();
    return () => {
      cliSummaryRequestIdRef.current += 1;
    };
  }, [loadCliSummary, refreshKey, rangeRestored, layoutLoaded, cliSummaryNeeded]);

  React.useEffect(() => {
    if (refreshIntervalMs <= 0 || !rangeRestored || !layoutLoaded) {
      return undefined;
    }
    const timer = window.setInterval(() => {
      void loadStatistics();
      void loadHeatmap();
      void loadCliSummary();
    }, refreshIntervalMs);
    return () => window.clearInterval(timer);
  }, [
    loadStatistics,
    loadHeatmap,
    loadCliSummary,
    refreshIntervalMs,
    rangeRestored,
    layoutLoaded,
  ]);

  const providerColumnProps = (
    columnKey: ProviderStatsColumnKey,
    options?: { flexible?: boolean },
  ) => buildResizableAntdColumnProps<GatewayProviderStats, ProviderStatsColumnKey>(
    providerColumnsResizer,
    columnKey,
    PROVIDER_STATS_COLUMN_DEFAULT_WIDTHS,
    options,
  );

  const modelColumnProps = (
    columnKey: ModelStatsColumnKey,
    options?: { flexible?: boolean },
  ) => buildResizableAntdColumnProps<GatewayModelStats, ModelStatsColumnKey>(
    modelColumnsResizer,
    columnKey,
    MODEL_STATS_COLUMN_DEFAULT_WIDTHS,
    options,
  );

  const projectColumnProps = (
    columnKey: ProjectStatsColumnKey,
    options?: { flexible?: boolean },
  ) => buildResizableAntdColumnProps<GatewayProjectStats, ProjectStatsColumnKey>(
    projectColumnsResizer,
    columnKey,
    PROJECT_STATS_COLUMN_DEFAULT_WIDTHS,
    options,
  );

  const providerScrollX = computeResizableTableScrollX(
    PROVIDER_STATS_COLUMN_SCROLL_ESTIMATES,
    providerColumnsResizer.columnWidths,
    PROVIDER_STATS_COLUMN_WIDTH_SPECS,
    PROVIDER_STATS_TABLE_MIN_SCROLL_X,
  );
  const modelScrollX = computeResizableTableScrollX(
    MODEL_STATS_COLUMN_SCROLL_ESTIMATES,
    modelColumnsResizer.columnWidths,
    MODEL_STATS_COLUMN_WIDTH_SPECS,
    MODEL_STATS_TABLE_MIN_SCROLL_X,
  );
  const projectScrollX = computeResizableTableScrollX(
    PROJECT_STATS_COLUMN_SCROLL_ESTIMATES,
    projectColumnsResizer.columnWidths,
    PROJECT_STATS_COLUMN_WIDTH_SPECS,
    PROJECT_STATS_TABLE_MIN_SCROLL_X,
  );

  const providerColumns: ColumnsType<GatewayProviderStats> = [
    {
      title: t('gateway.page.statistics.columns.provider'),
      dataIndex: 'provider_name',
      ...providerColumnProps('provider_name', { flexible: true }),
      render: (_, record) => {
        const displayName = providerDisplayName(t, record.provider_id, record.provider_name);
        return (
          <div className={styles.tableMainCell}>
            <strong title={providerDisplayTitle(displayName, record.provider_id)}>{displayName}</strong>
            <small className={styles.clientMeta}>
              <Terminal size={11} aria-hidden="true" />
              <span>{providerDisplayMeta(t, i18n.language, record.cli_key, record.app_type, dynamicToolsByKey)}</span>
            </small>
          </div>
        );
      },
    },
    {
      title: t('gateway.page.statistics.columns.requests'),
      dataIndex: 'request_count',
      ...providerColumnProps('request_count'),
      align: 'right',
      render: (value: number) => formatInteger(value),
    },
    {
      title: t('gateway.page.statistics.columns.tokens'),
      dataIndex: 'total_tokens',
      ...providerColumnProps('total_tokens'),
      align: 'right',
      render: (value: number) => formatCompactInteger(value),
    },
    {
      title: <span title={t('gateway.page.statistics.cacheHitRateHint')}>{t('gateway.page.statistics.columns.cacheHitRate')}</span>,
      dataIndex: 'cache_hit_rate',
      ...providerColumnProps('cache_hit_rate'),
      align: 'right',
      render: (value: number | null) => formatCacheHitRate(value),
    },
    {
      title: t('gateway.page.statistics.columns.successRate'),
      dataIndex: 'success_rate',
      ...providerColumnProps('success_rate'),
      align: 'right',
      render: (value: number, record) => record.provider_id === 'session' ? '-' : (
        <span style={{ color: statusColor(value) }}>{value.toFixed(1)}%</span>
      ),
    },
    {
      title: <span title={t('gateway.page.statistics.avgLatencyHint')}>{t('gateway.page.statistics.columns.latency')}</span>,
      dataIndex: 'avg_latency_ms',
      ...providerColumnProps('avg_latency_ms'),
      align: 'right',
      render: (value: number | null) => value == null ? '-' : formatDuration(value),
    },
    {
      title: t('gateway.page.statistics.columns.cost'),
      dataIndex: 'total_cost_usd',
      ...providerColumnProps('total_cost_usd'),
      align: 'right',
      render: (value: string) => formatUsd(value, 6),
    },
  ];

  const modelColumns: ColumnsType<GatewayModelStats> = [
    {
      title: t('gateway.page.statistics.columns.model'),
      dataIndex: 'model',
      ...modelColumnProps('model', { flexible: true }),
      render: (value: string, record) => {
        const modelUnavailable = value === 'unknown';
        const displayAlias = record.model_display_name?.trim() || '';
        const displayName = displayAlias || value;
        const logicalDisplay = modelUnavailable
          ? t('gateway.page.statistics.modelUnavailable')
          : displayName;
        const modelTitle = modelUnavailable
          ? undefined
          : displayAlias && displayAlias !== value
            ? `${displayAlias} (${value})`
            : value;
        const clientLabel = formatGatewayUsageToolLabel(
          t,
          i18n.language,
          record.cli_key,
          record.app_type,
          dynamicToolsByKey,
        );
        const breakdown = record.upstream_breakdown ?? [];
        const upstreamModeRawId = modelGroupBy === 'upstream'
          && !modelUnavailable
          && displayAlias
          && displayAlias !== value
          ? value
          : null;
        let requestedMetaText: string | null = null;
        let requestedMetaTitle: string | undefined;
        if (!modelUnavailable && modelGroupBy === 'requested' && breakdown.length > 0) {
          const formatBreakdownRoute = (item: (typeof breakdown)[number]) => {
            const providerLabel = providerDisplayName(t, item.provider_id, item.provider_name ?? null);
            const upstreamRawId = item.upstream_model_id?.trim() ?? '';
            const upstreamAlias = item.upstream_model_name?.trim() ?? '';
            const upstreamLabel = upstreamAlias || upstreamRawId || '-';
            return {
              providerLabel,
              upstreamRawId,
              upstreamAlias,
              upstreamLabel,
              routeText: `${providerLabel} / ${
                upstreamAlias && upstreamRawId && upstreamAlias !== upstreamRawId
                  ? `${upstreamAlias} (${upstreamRawId})`
                  : upstreamLabel
              }`,
            };
          };
          if (breakdown.length > 1) {
            requestedMetaText = t('gateway.page.statistics.modelUpstreamCount', {
              count: breakdown.length,
            });
            requestedMetaTitle = breakdown
              .map((item) => formatBreakdownRoute(item).routeText)
              .join('\n');
          } else {
            const route = formatBreakdownRoute(breakdown[0]);
            const routeDiffers = route.upstreamRawId !== value
              || route.upstreamLabel !== logicalDisplay;
            if (route.upstreamLabel && routeDiffers) {
              requestedMetaText = `→ ${route.providerLabel} / ${route.upstreamLabel}`;
              requestedMetaTitle = route.routeText;
            }
          }
        }
        return (
          <div className={styles.tableMainCell}>
            <strong title={modelTitle}>
              {modelUnavailable ? t('gateway.page.statistics.modelUnavailable') : displayName}
            </strong>
            <div className={styles.modelSubline}>
              <small className={styles.clientMeta}>
                <Terminal size={11} aria-hidden="true" />
                <span>{clientLabel}</span>
              </small>
              {upstreamModeRawId ? (
                <code className={styles.modelRawId} title={upstreamModeRawId}>
                  {upstreamModeRawId}
                </code>
              ) : null}
              {!upstreamModeRawId && requestedMetaText ? (
                <small className={styles.modelUpstreamMeta} title={requestedMetaTitle}>
                  {requestedMetaText}
                </small>
              ) : null}
            </div>
            {record.has_pricing === false && value !== 'unknown' ? (
              <small className={styles.unpricedTag}>
                {t('gateway.page.statistics.unpricedModelTag')}
              </small>
            ) : null}
          </div>
        );
      },
    },
    {
      title: t('gateway.page.statistics.columns.requests'),
      dataIndex: 'request_count',
      ...modelColumnProps('request_count'),
      align: 'right',
      render: (value: number) => formatInteger(value),
    },
    {
      title: t('gateway.page.statistics.columns.tokens'),
      dataIndex: 'total_tokens',
      ...modelColumnProps('total_tokens'),
      align: 'right',
      render: (value: number) => formatCompactInteger(value),
    },
    {
      title: <span title={t('gateway.page.statistics.cacheHitRateHint')}>{t('gateway.page.statistics.columns.cacheHitRate')}</span>,
      dataIndex: 'cache_hit_rate',
      ...modelColumnProps('cache_hit_rate'),
      align: 'right',
      render: (value: number | null) => formatCacheHitRate(value),
    },
    {
      title: t('gateway.page.statistics.columns.successRate'),
      dataIndex: 'success_rate',
      ...modelColumnProps('success_rate'),
      align: 'right',
      render: (value: number | null) => value == null ? '-' : (
        <span style={{ color: statusColor(value) }}>{value.toFixed(1)}%</span>
      ),
    },
    {
      title: <span title={t('gateway.page.statistics.avgLatencyHint')}>{t('gateway.page.statistics.columns.latency')}</span>,
      dataIndex: 'avg_latency_ms',
      ...modelColumnProps('avg_latency_ms'),
      align: 'right',
      render: (value: number | null) => value == null ? '-' : formatDuration(value),
    },
    {
      title: t('gateway.page.statistics.columns.cost'),
      dataIndex: 'total_cost_usd',
      ...modelColumnProps('total_cost_usd'),
      align: 'right',
      render: (value: string) => formatUsd(value, 6),
    },
  ];

  const projectColumns: ColumnsType<GatewayProjectStats> = [
    {
      title: t('gateway.page.statistics.columns.project'),
      dataIndex: 'project_path',
      ...projectColumnProps('project_path', { flexible: true }),
      render: (value: string, record) => {
        const name = gatewayProjectName(value);
        // `app_types` (built-in as_str or `agent:<id>`) replaces the older
        // `cli_keys` list, but only when the backend actually sent it.
        const appTypes = record.app_types?.length ? record.app_types : null;
        const cliLabels = appTypes
          ? appTypes.map((appType) => (
              appType.startsWith('agent:')
                ? formatGatewayUsageToolLabel(t, i18n.language, 'agent', appType, dynamicToolsByKey)
                : formatGatewayUsageToolLabel(t, i18n.language, appType as GatewayUsageTool, null, dynamicToolsByKey)
            ))
          : (record.cli_keys ?? []).map((key) => (
              formatGatewayUsageToolLabel(t, i18n.language, key, null, dynamicToolsByKey)
            ));
        const cliLabelText = cliLabels.join(' · ');
        return (
          <div className={styles.tableMainCell}>
            <strong title={name ? value : undefined}>
              {name ?? t('gateway.page.statistics.unknownProject')}
            </strong>
            <small title={cliLabelText}>
              {cliLabelText || t('gateway.page.statistics.unknownProjectHint')}
            </small>
            {name ? <small>{value}</small> : null}
          </div>
        );
      },
    },
    {
      title: t('gateway.page.statistics.columns.sessions'),
      dataIndex: 'session_count',
      ...projectColumnProps('session_count'),
      align: 'right',
      render: (value: number) => formatInteger(value),
    },
    {
      title: t('gateway.page.statistics.columns.requests'),
      dataIndex: 'request_count',
      ...projectColumnProps('request_count'),
      align: 'right',
      render: (value: number) => formatInteger(value),
    },
    {
      title: t('gateway.page.statistics.columns.tokens'),
      dataIndex: 'total_tokens',
      ...projectColumnProps('total_tokens'),
      align: 'right',
      render: (value: number) => formatCompactInteger(value),
    },
    {
      title: t('gateway.page.statistics.columns.topModel'),
      dataIndex: 'top_model',
      ...projectColumnProps('top_model'),
      render: (value: string | null) => value ?? '-',
    },
    {
      title: t('gateway.page.statistics.columns.lastActive'),
      dataIndex: 'last_active',
      ...projectColumnProps('last_active'),
      align: 'right',
      render: (value: string | null) => value ?? '-',
    },
    {
      title: t('gateway.page.statistics.columns.cost'),
      dataIndex: 'total_cost_usd',
      ...projectColumnProps('total_cost_usd'),
      align: 'right',
      render: (value: string) => formatUsd(value, 6),
    },
  ];

  const resolveWidgetMetric = (widget: GatewayDashboardWidgetConfig): GatewayUsageMetric => {
    const baseMetric = resolveWidgetBaseMetric(widget.metric);
    if (widget.allowMetricSwitch === false) {
      return baseMetric;
    }
    const selection = widgetMetricSelections[widget.id];
    if (selection && selection.baseMetric === baseMetric) {
      return selection.metric;
    }
    return baseMetric;
  };

  const handleWidgetMetricChange = (
    widget: GatewayDashboardWidgetConfig,
    metric: GatewayUsageMetric,
  ) => {
    const baseMetric = resolveWidgetBaseMetric(widget.metric);
    setWidgetMetricSelections((current) => ({
      ...current,
      [widget.id]: { baseMetric, metric },
    }));
  };

  const renderWidgetActions = (widget: GatewayDashboardWidgetConfig) => {
    const editLabel = t('gateway.page.statistics.dashboard.editWidget');
    const replaceLabel = t('gateway.page.statistics.dashboard.replaceWidget');
    return (
      <div className={styles.widgetActions}>
        <Tooltip title={editLabel}>
          <button
            type="button"
            className={styles.widgetActionButton}
            aria-label={editLabel}
            onClick={() => openEditEditor(widget)}
          >
            <Pencil size={14} aria-hidden="true" />
          </button>
        </Tooltip>
        <Tooltip title={replaceLabel}>
          <button
            type="button"
            className={styles.widgetActionButton}
            aria-label={replaceLabel}
            onClick={() => openReplaceEditor(widget)}
          >
            <ArrowLeftRight size={14} aria-hidden="true" />
          </button>
        </Tooltip>
      </div>
    );
  };

  const renderBreakdownPanel = (
    widget: GatewayDashboardWidgetConfig,
    headerActions: React.ReactNode,
  ) => (
    <section className={styles.dataPanel}>
      <div className={styles.panelHeader}>
        <span>
          {activeStatsTab === 'providers' ? (
            <Server className={styles.panelIcon} size={14} aria-hidden="true" />
          ) : activeStatsTab === 'models' ? (
            <Gauge className={styles.panelIcon} size={14} aria-hidden="true" />
          ) : (
            <FolderTree className={styles.panelIcon} size={14} aria-hidden="true" />
          )}
          {widget.title?.trim() || t('gateway.page.statistics.breakdown')}
        </span>
        <div className={styles.panelHeaderEnd}>
          <ManagementSegmented<StatsTabKey>
            value={activeStatsTab}
            options={[
              { value: 'providers', label: t('gateway.page.statistics.providerStats') },
              { value: 'models', label: t('gateway.page.statistics.modelStats') },
              { value: 'projects', label: t('gateway.page.statistics.projectStats') },
            ]}
            onChange={setActiveStatsTab}
            ariaLabel={t('gateway.page.statistics.breakdown')}
          />
          {headerActions}
        </div>
      </div>
      {activeStatsTab === 'providers' ? (
        <Table
          rowKey={(record) => `${record.app_type ?? record.cli_key}:${record.provider_id}`}
          size="small"
          tableLayout="fixed"
          components={tableComponents}
          columns={providerColumns}
          dataSource={state.providerStats}
          loading={loading}
          pagination={false}
          scroll={{ x: providerScrollX }}
        />
      ) : activeStatsTab === 'models' ? (
        <>
          <div className={styles.modelGroupToolbar}>
            <ManagementSegmented<GatewayModelStatsGroupBy>
              value={modelGroupBy}
              options={[
                { value: 'requested', label: t('gateway.page.statistics.modelGroupBy.requested') },
                { value: 'upstream', label: t('gateway.page.statistics.modelGroupBy.upstream') },
              ]}
              onChange={handleModelGroupByChange}
              ariaLabel={t('gateway.page.statistics.modelGroupBy.label')}
            />
            <span className={styles.modelGroupHint}>
              {modelGroupBy === 'requested'
                ? t('gateway.page.statistics.modelGroupBy.requestedHint')
                : t('gateway.page.statistics.modelGroupBy.upstreamHint')}
            </span>
          </div>
          <Table
            rowKey={(record) => `${record.app_type ?? record.cli_key}:${record.model}`}
            size="small"
            tableLayout="fixed"
            components={tableComponents}
            columns={modelColumns}
            dataSource={state.modelStats}
            loading={loading || modelStatsLoading}
            pagination={false}
            scroll={{ x: modelScrollX }}
            expandable={{
            // The prices are the ones the backend actually billed, so the
            // expanded row never disagrees with the amount beside it.
            expandedRowRender: (record) => {
              const pricing = record.pricing;
              const contextTiers = pricing
                ? [...(pricing.context_tiers ?? [])].sort(
                    (leftTier, rightTier) => leftTier.over_tokens - rightTier.over_tokens,
                  )
                : [];
              const upstreamBreakdown = modelGroupBy === 'requested'
                ? (record.upstream_breakdown ?? [])
                : [];
              return (
                <div className={styles.pricingDetailStack}>
                  {upstreamBreakdown.length > 0 ? (
                    <div className={styles.upstreamBreakdown}>
                      <span className={styles.upstreamBreakdownTitle}>
                        {t('gateway.page.statistics.upstreamBreakdownTitle')}
                      </span>
                      {upstreamBreakdown.map((item, index) => {
                        const providerLabel = providerDisplayName(
                          t,
                          item.provider_id,
                          item.provider_name ?? null,
                        );
                        const providerTitle = providerDisplayTitle(providerLabel, item.provider_id);
                        const rawUpstreamModelId = item.upstream_model_id?.trim() ?? '';
                        const upstreamModelAlias = item.upstream_model_name?.trim() ?? '';
                        const upstreamModelLabel = upstreamModelAlias || rawUpstreamModelId || '-';
                        const hasDistinctAlias = Boolean(
                          upstreamModelAlias
                          && rawUpstreamModelId
                          && upstreamModelAlias !== rawUpstreamModelId,
                        );
                        const routeTitle = `${providerTitle} / ${
                          hasDistinctAlias
                            ? `${upstreamModelAlias} (${rawUpstreamModelId})`
                            : upstreamModelLabel
                        }`;
                        return (
                          <div
                            key={`${item.provider_id}-${item.upstream_model_id}-${index}`}
                            className={styles.upstreamBreakdownRow}
                          >
                            <span
                              className={styles.upstreamBreakdownModel}
                              title={routeTitle}
                            >
                              <span className={styles.upstreamBreakdownProvider}>
                                {providerLabel}
                              </span>
                              <span className={styles.upstreamBreakdownSeparator} aria-hidden="true">
                                /
                              </span>
                              <span className={styles.upstreamBreakdownAlias}>
                                {upstreamModelLabel}
                              </span>
                              {hasDistinctAlias ? (
                                <code
                                  className={styles.upstreamBreakdownRawId}
                                  title={rawUpstreamModelId}
                                >
                                  {rawUpstreamModelId}
                                </code>
                              ) : null}
                            </span>
                            <span className={styles.upstreamBreakdownMetrics}>
                              <span className={styles.upstreamBreakdownMetric}>
                                <span className={styles.upstreamBreakdownMetricLabel}>
                                  {t('gateway.page.statistics.columns.requests')}
                                </span>
                                {formatInteger(item.request_count)}
                              </span>
                              <span className={styles.upstreamBreakdownMetric}>
                                <span className={styles.upstreamBreakdownMetricLabel}>
                                  {t('gateway.page.statistics.columns.tokens')}
                                </span>
                                {formatCompactInteger(item.total_tokens)}
                              </span>
                              <span className={styles.upstreamBreakdownMetric}>
                                <span className={styles.upstreamBreakdownMetricLabel}>
                                  {t('gateway.page.statistics.columns.cost')}
                                </span>
                                {formatUsd(item.total_cost_usd, 6)}
                              </span>
                            </span>
                          </div>
                        );
                      })}
                    </div>
                  ) : null}
                  <div className={styles.pricingDetail}>
                    {pricing ? (
                      <>
                        <span className={styles.pricingDetailLabel}>
                          {t('gateway.page.statistics.pricingUnit')}
                        </span>
                        <span>
                          {t('gateway.page.statistics.pricingInput', {
                            value: formatUsd(pricing.input_cost_per_million, 4),
                          })}
                        </span>
                        <span>
                          {t('gateway.page.statistics.pricingOutput', {
                            value: formatUsd(pricing.output_cost_per_million, 4),
                          })}
                        </span>
                        <span>
                          {t('gateway.page.statistics.pricingCacheRead', {
                            value: formatUsd(pricing.cache_read_cost_per_million, 4),
                          })}
                        </span>
                        <span>
                          {t('gateway.page.statistics.pricingCacheCreation', {
                            value: formatUsd(pricing.cache_creation_cost_per_million, 4),
                          })}
                        </span>
                      </>
                    ) : (
                      <span>{t('gateway.page.statistics.pricingUnavailable')}</span>
                    )}
                  </div>
                  {pricing && contextTiers.length > 0
                    ? contextTiers.map((tier) => {
                        const effectivePricing = resolveEffectiveTierPricing(record.pricing ?? pricing, tier);
                        return (
                          <div key={tier.over_tokens} className={styles.pricingDetail}>
                            <span className={styles.pricingDetailLabel}>
                              {formatContextTierThreshold(tier.over_tokens)}
                            </span>
                            <span>
                              {t('gateway.page.statistics.pricingInput', {
                                value: formatUsd(effectivePricing.input.value, 4),
                              })}
                            </span>
                            <span>
                              {t('gateway.page.statistics.pricingOutput', {
                                value: formatUsd(effectivePricing.output.value, 4),
                              })}
                            </span>
                            <span>
                              {t('gateway.page.statistics.pricingCacheRead', {
                                value: formatUsd(effectivePricing.cacheRead.value, 4),
                              })}
                            </span>
                            <span>
                              {t('gateway.page.statistics.pricingCacheCreation', {
                                value: formatUsd(effectivePricing.cacheCreation.value, 4),
                              })}
                            </span>
                          </div>
                        );
                      })
                    : null}
                </div>
              );
            },
          }}
          />
        </>
      ) : (
        <Table
          rowKey={(record) => record.project_path}
          size="small"
          tableLayout="fixed"
          components={tableComponents}
          columns={projectColumns}
          dataSource={state.projectStats}
          loading={loading}
          pagination={false}
          scroll={{ x: projectScrollX }}
          locale={{
            emptyText: (
              <Empty
                image={Empty.PRESENTED_IMAGE_SIMPLE}
                description={
                  loading
                    ? t('common.loading')
                    : t('gateway.page.statistics.projectEmpty')
                }
              />
            ),
          }}
        />
      )}
    </section>
  );

  const resolvePluginWidgetTitle = (widget: GatewayDashboardWidgetConfig): string =>
    resolveGatewayWidgetDisplayTitle(t, widget, {
      language: i18n.language,
      pluginWidgets: pluginGatewayWidgets,
      pluginPanels,
    });

  const renderWidget = (widget: GatewayDashboardWidgetConfig): React.ReactNode => {
    const headerActions = renderWidgetActions(widget);
    switch (widget.kind) {
      case 'overview':
        return (
          <div className={styles.overviewWidget}>
            <GatewayUsageOverview
              summary={state.summary}
              requestsPerMinute={requestRate}
              title={widget.title}
              headerActions={headerActions}
            />
            <div className={styles.hintGroup}>
              <p className={styles.usageNote}>{t('gateway.page.requests.nativeUsage.overviewHint')}</p>
              {unpricedModels.length > 0 ? (
                <>
                  <p className={styles.usageNote}>
                    {t('gateway.page.statistics.unpricedModelsHint', { count: unpricedModels.length })}
                    {' '}
                    {unpricedModels.slice(0, UNPRICED_MODEL_NAME_LIMIT).map((model) => (
                      <code key={model} className={styles.unpricedModelName}>
                        {model}
                      </code>
                    ))}
                    {unpricedModels.length > UNPRICED_MODEL_NAME_LIMIT
                      ? t('gateway.page.statistics.unpricedModelsMore', {
                          count: unpricedModels.length - UNPRICED_MODEL_NAME_LIMIT,
                        })
                      : ''}
                  </p>
                  <button
                    type="button"
                    className={styles.hintAction}
                    onClick={() => setShowPricingModal(true)}
                  >
                    {t('gateway.page.statistics.unpricedModelsAction')}
                  </button>
                </>
              ) : null}
            </div>
          </div>
        );
      case 'trend_bar':
        return (
          <GatewayUsageTrendChart
            trends={state.trends}
            startDate={state.trendRange?.startDate ?? 0}
            endDate={state.trendRange?.endDate ?? 0}
            loading={loading}
            metric={resolveWidgetMetric(widget)}
            onMetricChange={(metric) => handleWidgetMetricChange(widget, metric)}
            rangeLabel={rangeLabel}
            title={widget.title}
            allowMetricSwitch={widget.allowMetricSwitch !== false}
            headerActions={headerActions}
          />
        );
      case 'trend_line':
      case 'trend_stacked_tokens':
      case 'trend_composed':
      case 'dimension_donut':
      case 'dimension_rank_bar':
        return (
          <GatewayCustomChartCard
            widget={widget}
            data={customChartData}
            loading={loading || (widget.source === 'clis' && cliLoading)}
            rangeLabel={rangeLabel}
            headerActions={headerActions}
          />
        );
      case 'breakdown_table':
        return renderBreakdownPanel(widget, headerActions);
      case 'activity_heatmap':
        return (
          <GatewayActivityHeatmap
            trends={heatmapTrends}
            loading={loading || heatmapLoading}
            metric={resolveWidgetMetric(widget)}
            onMetricChange={(metric) => handleWidgetMetricChange(widget, metric)}
            title={widget.title}
            allowMetricSwitch={widget.allowMetricSwitch !== false}
            headerActions={headerActions}
          />
        );
      case 'channel_quotas':
        return (
          <GatewayChannelQuotasCard
            widget={widget}
            active={isActive && channelQuotasNeeded}
            refreshKey={refreshKey}
            loading={loading}
            headerActions={headerActions}
          />
        );
      case 'plugin_widget': {
        const registry = widget.pluginId && widget.widgetId
          ? pluginGatewayWidgets.find(
              (entry) =>
                entry.pluginId === widget.pluginId && entry.widgetId === widget.widgetId,
            )
          : undefined;
        return (
          <GatewayPluginWidgetFrame
            key={`${widget.id}:${widget.pluginId ?? ''}:${widget.widgetId ?? ''}`}
            kind="plugin_widget"
            pluginId={widget.pluginId ?? ''}
            widgetId={widget.widgetId ?? ''}
            title={resolvePluginWidgetTitle(widget)}
            pluginName={registry?.pluginName}
            defaultHeight={registry?.defaultHeight}
            height={widget.height ?? null}
            active={isActive}
            gatewayFilter={gatewayFilter}
            headerActions={headerActions}
            unavailable={pluginWidgetsLoaded && !registry}
            onReplace={() => openReplaceEditor(widget)}
            onRemove={() => void handleRemoveWidget(widget.id)}
          />
        );
      }
      case 'plugin_panel': {
        const panel = widget.widgetId
          ? pluginPanels.find(
              (entry) =>
                entry.slot === 'usage'
                && entry.panelId === widget.widgetId
                && (!widget.pluginId || entry.pluginId === widget.pluginId),
            )
          : undefined;
        return (
          <GatewayPluginWidgetFrame
            key={`${widget.id}:${widget.pluginId ?? ''}:${widget.widgetId ?? ''}`}
            kind="plugin_panel"
            pluginId={widget.pluginId ?? panel?.pluginId ?? ''}
            widgetId={widget.widgetId ?? ''}
            title={resolvePluginWidgetTitle(widget)}
            pluginName={panel?.pluginName}
            defaultHeight={220}
            height={widget.height ?? null}
            active={isActive}
            gatewayFilter={gatewayFilter}
            headerActions={headerActions}
            unavailable={pluginPanelsLoaded && !panel}
            onReplace={() => openReplaceEditor(widget)}
            onRemove={() => void handleRemoveWidget(widget.id)}
          />
        );
      }
      default:
        return (
          <InlineNotice
            type="warning"
            title={t('gateway.page.statistics.dashboard.unsupportedWidget')}
            action={headerActions}
          />
        );
    }
  };

  return (
    <div className={styles.viewStack} aria-busy={loading}>
      {error ? (
        <div className={styles.inlineAlert} role="alert">
          <AlertCircle size={14} aria-hidden="true" />
          <span>{error}</span>
        </div>
      ) : null}

      {layoutError ? (
        <InlineNotice
          type="error"
          title={t('gateway.page.statistics.dashboard.saveFailed')}
          description={layoutError}
          closable
          onClose={() => setLayoutError(null)}
        />
      ) : null}

      <div className={styles.filterBar}>
        <div className={styles.filterSection}>
          <Terminal className={styles.filterIcon} size={14} aria-hidden="true" />
          <Select
            variant="borderless"
            size="small"
            className={styles.filterSelect}
            popupMatchSelectWidth={false}
            value={cliFilter}
            options={cliOptions}
            onChange={(value) => setCliFilter(value as GatewayCliFilter)}
          />
        </div>

        <span className={styles.filterDivider} aria-hidden="true" />

        <div className={styles.filterSection}>
          <CalendarDays className={styles.filterIcon} size={14} aria-hidden="true" />
          <Select
            variant="borderless"
            size="small"
            className={styles.filterSelect}
            popupMatchSelectWidth={false}
            value={range.preset}
            options={GATEWAY_USAGE_RANGE_PRESETS.map((option) => ({
              value: option,
              label: t(`gateway.page.statistics.range.${option}`),
            }))}
            onChange={(value) =>
              setRange((currentRange) => ({
                preset: value as GatewayUsageRangePreset,
                customRange: value === 'custom' ? currentRange.customRange : undefined,
              }))
            }
          />
          {range.preset === 'custom' ? (
            <RangePicker
              showTime
              variant="borderless"
              size="small"
              className={styles.customRangePicker}
              value={range.customRange as never}
              onChange={(dates) =>
                setRange({ preset: 'custom', customRange: dates as GatewayCustomRange | null })
              }
            />
          ) : null}
        </div>

        <div className={styles.filterActions}>
          <div className={styles.filterSection}>
            <Clock className={styles.filterIcon} size={14} aria-hidden="true" />
            <Select
              variant="borderless"
              size="small"
              className={styles.refreshSelect}
              popupMatchSelectWidth={false}
              value={refreshIntervalMs}
              options={[
                { value: 0, label: t('gateway.page.statistics.refresh.off') },
                { value: 5_000, label: '5s' },
                { value: 10_000, label: '10s' },
                { value: 30_000, label: '30s' },
                { value: 60_000, label: '60s' },
              ]}
              onChange={(value) => setRefreshIntervalMs(Number(value))}
            />
          </div>
          <button
            type="button"
            className={styles.refreshButton}
            onClick={() => {
              void loadStatistics();
              void loadHeatmap();
              void loadCliSummary();
            }}
            disabled={loading}
            aria-label={t('common.refresh')}
            title={t('common.refresh')}
          >
            <RefreshCw size={14} className={loading ? styles.spin : undefined} aria-hidden="true" />
          </button>
          <button
            type="button"
            className={styles.refreshButton}
            onClick={() => setShowPricingModal(true)}
            aria-label={t('gateway.page.pricing.open')}
            title={t('gateway.page.pricing.open')}
          >
            <DollarSign size={14} aria-hidden="true" />
          </button>
          <Tooltip title={t('gateway.page.statistics.dashboard.customize')}>
            <button
              type="button"
              className={styles.refreshButton}
              onClick={() => setCustomizeOpen(true)}
              aria-label={t('gateway.page.statistics.dashboard.customize')}
            >
              <SlidersHorizontal size={14} aria-hidden="true" />
            </button>
          </Tooltip>
        </div>
      </div>

      <div className={styles.canvasGrid}>
        {visibleWidgets.length === 0 ? (
          <div className={styles.canvasEmpty}>
            <Empty
              image={Empty.PRESENTED_IMAGE_SIMPLE}
              description={(
                <div className={styles.canvasEmptyText}>
                  <span className={styles.canvasEmptyTitle}>
                    {t('gateway.page.statistics.dashboard.emptyCanvas')}
                  </span>
                  <span>{t('gateway.page.statistics.dashboard.emptyCanvasHint')}</span>
                </div>
              )}
            />
            <button
              type="button"
              className={styles.canvasEmptyAction}
              onClick={() => setCustomizeOpen(true)}
            >
              {t('gateway.page.statistics.dashboard.customize')}
            </button>
          </div>
        ) : visibleWidgets.map((widget) => (
          <div
            key={widget.id}
            className={widget.span === 'half' ? styles.canvasItemHalf : styles.canvasItemFull}
          >
            {renderWidget(widget)}
          </div>
        ))}
      </div>

      {supportsStatusBarUsage ? (
        <section className={styles.statusBarSettingPanel}>
          <div className={styles.statusBarSettingMeta}>
            <span className={styles.statusBarSettingTitleRow}>
              <span className={styles.statusBarSettingTitle}>
                {t('settings.gateway.fields.showUsageInStatusBar')}
              </span>
              {isLinux ? (
                <Tooltip title={t('settings.gateway.hints.showUsageInStatusBarLinuxNote')}>
                  <button
                    type="button"
                    className={styles.statusBarHelpIcon}
                    aria-label={t('settings.gateway.hints.showUsageInStatusBarLinuxNote')}
                  >
                    <CircleHelp size={13} aria-hidden="true" />
                  </button>
                </Tooltip>
              ) : null}
            </span>
            <span className={styles.statusBarSettingDesc}>
              {t('settings.gateway.hints.showUsageInStatusBar')}
            </span>
          </div>
          <Switch
            size="small"
            checked={statusBarUsageEnabled}
            loading={statusBarUsageSaving}
            disabled={!statusBarUsageLoaded || statusBarUsageSaving}
            aria-label={t('settings.gateway.fields.showUsageInStatusBar')}
            onChange={(checked) => void handleToggleStatusBarUsage(checked)}
          />
        </section>
      ) : null}

      <ModelPricingModal
        open={showPricingModal}
        onClose={() => setShowPricingModal(false)}
      />

      <GatewayDashboardCustomizeDrawer
        open={customizeOpen}
        layout={layout}
        pluginWidgets={pluginGatewayWidgets}
        pluginPanels={pluginPanels}
        onClose={() => setCustomizeOpen(false)}
        onLayoutChange={(nextLayout) => {
          setLayout(nextLayout);
          setLayoutError(null);
        }}
        onAddWidget={openAddEditor}
        onEditWidget={(widget) => openEditEditor(widget)}
      />

      <GatewayWidgetEditorModal
        open={editorOpen}
        mode={editorState?.mode ?? 'add'}
        initialWidget={editorState?.widget ?? null}
        replaceSlot={editorState?.replaceSlot ?? null}
        layout={layout}
        pluginWidgets={pluginGatewayWidgets}
        pluginPanels={pluginPanels}
        previewData={editorPreviewData}
        previewLoading={loading || heatmapLoading || cliLoading}
        rangeLabel={rangeLabel}
        onSave={handleEditorSave}
        onCancel={() => setEditorState(null)}
      />
    </div>
  );
};

export default GatewayStatisticsView;
