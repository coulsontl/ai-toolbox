import type {
  GatewayDashboardLayout,
  GatewayDashboardReplacesSlot,
  GatewayDashboardWidgetConfig,
  GatewayDashboardWidgetKind,
  GatewayDashboardWidgetMetric,
  GatewayDashboardWidgetSecondaryMetric,
  GatewayDashboardWidgetSource,
  GatewayDashboardWidgetSpan,
  GatewayModelStats,
  GatewayProjectStats,
  GatewayProviderStats,
  GatewayUsageSummaryByCli,
  GatewayUsageTrendPoint,
} from '@/services';
import { gatewayProjectName } from './gatewayFormatters';
import {
  fillGatewayTrendBuckets,
  formatTrendDateLabel,
  gatewayTrendMetricValue,
  type GatewayTrendBar,
} from './gatewayTrends';

/**
 * Re-export the official dashboard wire contract from `settingsApi` (via the
 * `@/services` barrel) so consumers can keep importing it from this utility
 * without required/optional field mismatches. Type-only imports/exports are
 * erased by the Node TypeScript loader, keeping runtime imports alias-free.
 */
export type {
  GatewayDashboardLayout,
  GatewayDashboardReplacesSlot,
  GatewayDashboardWidgetConfig,
  GatewayDashboardWidgetKind,
  GatewayDashboardWidgetMetric,
  GatewayDashboardWidgetSecondaryMetric,
  GatewayDashboardWidgetSource,
  GatewayDashboardWidgetSpan,
};
export type GatewayDashboardWidgetReplacesSlot = GatewayDashboardReplacesSlot;

const cloneWidget = (widget: GatewayDashboardWidgetConfig): GatewayDashboardWidgetConfig => ({ ...widget });

/**
 * Deep copy of a layout: the widgets array is new and every widget entry is a
 * new object. Unknown/plugin widget fields survive because the copy is a plain
 * object spread.
 */
export const cloneGatewayDashboardLayout = (layout: GatewayDashboardLayout): GatewayDashboardLayout => ({
  ...layout,
  widgets: layout.widgets.map(cloneWidget),
});

const createDefaultWidget = (
  overrides: Pick<GatewayDashboardWidgetConfig, 'id' | 'kind'> & Partial<GatewayDashboardWidgetConfig>,
): GatewayDashboardWidgetConfig => ({
  id: overrides.id,
  title: overrides.title ?? null,
  kind: overrides.kind,
  source: overrides.source ?? null,
  metric: overrides.metric ?? null,
  secondaryMetric: overrides.secondaryMetric ?? null,
  span: overrides.span ?? 'full',
  topN: overrides.topN ?? null,
  height: overrides.height ?? null,
  allowMetricSwitch: overrides.allowMetricSwitch ?? true,
  hidden: overrides.hidden ?? false,
  replacesSlot: overrides.replacesSlot ?? null,
  pluginId: overrides.pluginId ?? null,
  widgetId: overrides.widgetId ?? null,
});

/**
 * Mirror of the backend `default_gateway_dashboard_layout()`: the four built-in
 * blocks in their fixed order, with the backend's serde defaults (span `full`,
 * `allowMetricSwitch: true`, `hidden: false`, nullable fields `null`).
 */
export const DEFAULT_GATEWAY_DASHBOARD_LAYOUT: GatewayDashboardLayout = {
  version: 1,
  widgets: [
    createDefaultWidget({
      id: 'overview',
      kind: 'overview',
      replacesSlot: 'overview',
    }),
    createDefaultWidget({
      id: 'trend',
      kind: 'trend_bar',
      source: 'trends',
      metric: 'tokens',
      replacesSlot: 'trend',
    }),
    createDefaultWidget({
      id: 'breakdown',
      kind: 'breakdown_table',
      replacesSlot: 'breakdown',
    }),
    createDefaultWidget({
      id: 'heatmap',
      kind: 'activity_heatmap',
      source: 'heatmap_365d',
      metric: 'tokens',
      replacesSlot: 'heatmap',
    }),
  ],
};

/** Fresh copy of the default layout; callers may mutate it freely. */
export const createDefaultGatewayDashboardLayout = (): GatewayDashboardLayout =>
  cloneGatewayDashboardLayout(DEFAULT_GATEWAY_DASHBOARD_LAYOUT);

export interface GatewayWidgetPreset {
  id: string;
  kind: GatewayDashboardWidgetKind;
  source: GatewayDashboardWidgetSource | null;
  metric: GatewayDashboardWidgetMetric | null;
  secondaryMetric: GatewayDashboardWidgetSecondaryMetric | null;
  span: GatewayDashboardWidgetSpan;
  topN: number | null;
  allowMetricSwitch: boolean;
}

export const GATEWAY_WIDGET_PRESETS: readonly GatewayWidgetPreset[] = [
  {
    id: 'overview',
    kind: 'overview',
    source: null,
    metric: null,
    secondaryMetric: null,
    span: 'full',
    topN: null,
    allowMetricSwitch: true,
  },
  {
    id: 'trend_bar',
    kind: 'trend_bar',
    source: 'trends',
    metric: 'tokens',
    secondaryMetric: null,
    span: 'full',
    topN: null,
    allowMetricSwitch: true,
  },
  {
    id: 'trend_line',
    kind: 'trend_line',
    source: 'trends',
    metric: 'tokens',
    secondaryMetric: null,
    span: 'full',
    topN: null,
    allowMetricSwitch: true,
  },
  {
    id: 'stacked_tokens',
    kind: 'trend_stacked_tokens',
    source: 'trends',
    metric: 'tokens',
    secondaryMetric: null,
    span: 'full',
    topN: null,
    allowMetricSwitch: false,
  },
  {
    id: 'composed_trend',
    kind: 'trend_composed',
    source: 'trends',
    metric: 'tokens',
    secondaryMetric: 'cost',
    span: 'full',
    topN: null,
    allowMetricSwitch: true,
  },
  {
    id: 'model_donut',
    kind: 'dimension_donut',
    source: 'models',
    metric: 'tokens',
    secondaryMetric: null,
    span: 'half',
    topN: 8,
    allowMetricSwitch: true,
  },
  {
    id: 'provider_donut',
    kind: 'dimension_donut',
    source: 'providers',
    metric: 'tokens',
    secondaryMetric: null,
    span: 'half',
    topN: 8,
    allowMetricSwitch: true,
  },
  {
    id: 'top_n_rank',
    kind: 'dimension_rank_bar',
    source: 'models',
    metric: 'tokens',
    secondaryMetric: null,
    span: 'half',
    topN: 8,
    allowMetricSwitch: true,
  },
  {
    id: 'cli_compare',
    kind: 'dimension_rank_bar',
    source: 'clis',
    metric: 'tokens',
    secondaryMetric: null,
    span: 'half',
    topN: 8,
    allowMetricSwitch: true,
  },
  {
    id: 'breakdown_table',
    kind: 'breakdown_table',
    source: null,
    metric: null,
    secondaryMetric: null,
    span: 'full',
    topN: null,
    allowMetricSwitch: true,
  },
  {
    id: 'activity_heatmap',
    kind: 'activity_heatmap',
    source: 'heatmap_365d',
    metric: 'tokens',
    secondaryMetric: null,
    span: 'full',
    topN: null,
    allowMetricSwitch: true,
  },
  {
    id: 'channel_quotas',
    kind: 'channel_quotas',
    source: 'channel_quotas',
    metric: null,
    secondaryMetric: null,
    span: 'full',
    topN: null,
    allowMetricSwitch: false,
  },
];

/** Visible widgets in layout order (entries explicitly hidden are dropped). */
export const resolveVisibleWidgets = (
  layout: GatewayDashboardLayout,
): GatewayDashboardWidgetConfig[] => layout.widgets.filter((widget) => widget.hidden !== true);

export interface GatewayDashboardDataNeeds {
  summary: boolean;
  trends: boolean;
  providerStats: boolean;
  modelStats: boolean;
  projectStats: boolean;
  cliSummary: boolean;
  heatmap365d: boolean;
  channelQuotas: boolean;
}

const TREND_WIDGET_KINDS: ReadonlySet<GatewayDashboardWidgetKind> = new Set([
  'trend_bar',
  'trend_line',
  'trend_stacked_tokens',
  'trend_composed',
]);

const DIMENSION_WIDGET_KINDS: ReadonlySet<GatewayDashboardWidgetKind> = new Set([
  'dimension_donut',
  'dimension_rank_bar',
]);

/**
 * Derive which backend queries the visible dashboard actually needs. Hidden
 * widgets request nothing; each requirement comes from real data the widget
 * renders, never from a filter setting.
 */
export const resolveDashboardDataNeeds = (
  layout: GatewayDashboardLayout,
): GatewayDashboardDataNeeds => {
  const needs: GatewayDashboardDataNeeds = {
    summary: false,
    trends: false,
    providerStats: false,
    modelStats: false,
    projectStats: false,
    cliSummary: false,
    heatmap365d: false,
    channelQuotas: false,
  };

  for (const widget of resolveVisibleWidgets(layout)) {
    const isDimensionWidget = DIMENSION_WIDGET_KINDS.has(widget.kind);
    if (widget.kind === 'overview') {
      needs.summary = true;
      needs.modelStats = true;
    }
    if (TREND_WIDGET_KINDS.has(widget.kind)) {
      needs.trends = true;
    }
    if (widget.kind === 'breakdown_table') {
      needs.providerStats = true;
      needs.modelStats = true;
      needs.projectStats = true;
    }
    if (isDimensionWidget) {
      if (widget.source === 'providers') {
        needs.providerStats = true;
      } else if (widget.source === 'models') {
        needs.modelStats = true;
      } else if (widget.source === 'projects') {
        needs.projectStats = true;
      } else if (widget.source === 'clis') {
        needs.cliSummary = true;
      }
    }
    if (widget.kind === 'activity_heatmap') {
      needs.heatmap365d = true;
    }
    if (widget.kind === 'channel_quotas') {
      needs.channelQuotas = true;
    }
  }

  return needs;
};

export const needsHeatmapQuery = (layout: GatewayDashboardLayout): boolean =>
  resolveDashboardDataNeeds(layout).heatmap365d;

export const needsCliSummaryQuery = (layout: GatewayDashboardLayout): boolean =>
  resolveDashboardDataNeeds(layout).cliSummary;

export const needsChannelQuotasQuery = (layout: GatewayDashboardLayout): boolean =>
  resolveDashboardDataNeeds(layout).channelQuotas;

/** Coerce unknown/number-like values into a finite number (0 otherwise). */
const toFiniteNumber = (value: unknown): number =>
  typeof value === 'number' && Number.isFinite(value) ? value : 0;

const toNullableFiniteNumber = (value: unknown): number | null =>
  typeof value === 'number' && Number.isFinite(value) ? value : null;

const parseCostValue = (value: string | number | null | undefined): number => {
  const parsed = typeof value === 'number' ? value : Number.parseFloat(value ?? '');
  return Number.isFinite(parsed) ? parsed : 0;
};

/**
 * Fill multi-field trend rows on the same bucket grid as
 * `fillGatewayTrendBuckets`. An invalid range keeps the input rows untouched
 * (matching the bar chart's fill behavior); valid ranges receive zero-filled
 * hourly or daily buckets with the same local labels.
 */
const fillTrendRows = <TRow extends { key: string }>(
  rows: TRow[],
  startDate: number,
  endDate: number,
  createEmptyRow: (key: string, label: string) => TRow,
): TRow[] => {
  if (!(startDate > 0) || !(endDate >= startDate)) {
    return rows;
  }
  const rowsByKey = new Map(rows.map((row) => [row.key, row]));
  const skeleton: GatewayTrendBar[] = rows.map((row) => ({ key: row.key, label: '', value: 0 }));
  const filledBuckets = fillGatewayTrendBuckets(skeleton, startDate, endDate);
  return filledBuckets.map(
    (bucket) => rowsByKey.get(bucket.key) ?? createEmptyRow(bucket.key, bucket.label),
  );
};

export interface GatewayStackedTokenTrendRow {
  key: string;
  label: string;
  input: number;
  output: number;
  cacheRead: number;
  cacheCreation: number;
}

export const buildStackedTokenTrendRows = (
  trends: GatewayUsageTrendPoint[],
  startDate: number,
  endDate: number,
): GatewayStackedTokenTrendRow[] => {
  const rows: GatewayStackedTokenTrendRow[] = trends.map((point) => ({
    key: point.date,
    label: formatTrendDateLabel(point.date),
    input: toFiniteNumber(point.input_tokens),
    output: toFiniteNumber(point.output_tokens),
    cacheRead: toFiniteNumber(point.cache_read_tokens),
    cacheCreation: toFiniteNumber(point.cache_creation_tokens),
  }));
  return fillTrendRows(rows, startDate, endDate, (key, label) => ({
    key,
    label,
    input: 0,
    output: 0,
    cacheRead: 0,
    cacheCreation: 0,
  }));
};

export interface GatewayComposedTrendRow {
  key: string;
  label: string;
  tokens: number;
  cost: number;
  requests: number;
  secondary: number;
}

export const buildComposedTrendRows = (
  trends: GatewayUsageTrendPoint[],
  secondaryMetric: GatewayDashboardWidgetSecondaryMetric | null | undefined,
  startDate: number,
  endDate: number,
): GatewayComposedTrendRow[] => {
  const rows: GatewayComposedTrendRow[] = trends.map((point) => {
    const tokens = toFiniteNumber(gatewayTrendMetricValue(point, 'tokens'));
    const cost = toFiniteNumber(gatewayTrendMetricValue(point, 'cost'));
    const requests = toFiniteNumber(point.request_count);
    const secondary = secondaryMetric === 'requests' ? requests : cost;
    return {
      key: point.date,
      label: formatTrendDateLabel(point.date),
      tokens,
      cost,
      requests,
      secondary,
    };
  });
  return fillTrendRows(rows, startDate, endDate, (key, label) => ({
    key,
    label,
    tokens: 0,
    cost: 0,
    requests: 0,
    secondary: 0,
  }));
};

export interface GatewayDimensionDataSourceData {
  providerStats: GatewayProviderStats[];
  modelStats: GatewayModelStats[];
  projectStats: GatewayProjectStats[];
  cliStats: GatewayUsageSummaryByCli[];
}

export interface GatewayDimensionChartRow {
  key: string;
  label: string;
  value: number;
  /** Full-set share (0..1) of this row's `value` over the sum of all positive values. */
  share: number;
  tokens: number;
  cost: number;
  requests: number;
  sessions: number;
  /** Token-weighted cache read ratio as a fraction in 0..1 (backend unit), null when no input. */
  cacheHitRate: number | null;
  /** Weighted average latency in milliseconds, rounded like the backend u64, null when no sample. */
  avgLatencyMs: number | null;
  /**
   * Success rate in percent (0..100), matching the backend `success_rate` field
   * and the statistics tables' `value.toFixed(1)%` display, null when unknown.
   */
  successRate: number | null;
  isOther?: boolean;
}

type DimensionSource = 'providers' | 'models' | 'projects' | 'clis';

const isDimensionSource = (source: GatewayDashboardWidgetSource): source is DimensionSource =>
  source === 'providers'
  || source === 'models'
  || source === 'projects'
  || source === 'clis';

interface WeightedMetric {
  sum: number;
  weight: number;
  hasValue: boolean;
}

const createWeightedMetric = (): WeightedMetric => ({ sum: 0, weight: 0, hasValue: false });

const addWeightedValue = (
  state: WeightedMetric,
  value: number | null | undefined,
  weight: number,
) => {
  const finiteValue = toNullableFiniteNumber(value);
  if (finiteValue === null) {
    return;
  }
  const safeWeight = Number.isFinite(weight) && weight > 0 ? weight : 1;
  state.sum += finiteValue * safeWeight;
  state.weight += safeWeight;
  state.hasValue = true;
};

const weightedAverage = (state: WeightedMetric): number | null =>
  state.hasValue && state.weight > 0 ? state.sum / state.weight : null;

interface DimensionAccumulator {
  key: string;
  label: string;
  tokens: number;
  cost: number;
  requests: number;
  sessions: number;
  cacheHitRate: WeightedMetric;
  avgLatencyMs: WeightedMetric;
  successRate: WeightedMetric;
}

const createDimensionAccumulator = (key: string, label: string): DimensionAccumulator => ({
  key,
  label,
  tokens: 0,
  cost: 0,
  requests: 0,
  sessions: 0,
  cacheHitRate: createWeightedMetric(),
  avgLatencyMs: createWeightedMetric(),
  successRate: createWeightedMetric(),
});

const getOrCreateAccumulator = (
  accumulators: Map<string, DimensionAccumulator>,
  key: string,
  label: string,
): DimensionAccumulator => {
  const existing = accumulators.get(key);
  if (existing) {
    return existing;
  }
  const created = createDimensionAccumulator(key, label);
  accumulators.set(key, created);
  return created;
};

const accumulateProviderRows = (
  rows: GatewayProviderStats[],
  accumulators: Map<string, DimensionAccumulator>,
) => {
  for (const row of rows) {
    const providerId = row.provider_id?.trim() ?? '';
    const providerName = row.provider_name?.trim() ?? '';
    const key = providerId || providerName || 'unknown';
    const label = providerName || providerId || 'unknown';
    const accumulator = getOrCreateAccumulator(accumulators, key, label);
    const tokens = toFiniteNumber(row.total_tokens);
    const requests = toFiniteNumber(row.request_count);
    accumulator.tokens += tokens;
    accumulator.cost += parseCostValue(row.total_cost_usd);
    accumulator.requests += requests;
    // Only token totals are available per row; weight token-ratio metrics by
    // them and request-derived metrics by requests (same weighting basis as
    // the backend's own aggregates).
    addWeightedValue(accumulator.cacheHitRate, row.cache_hit_rate, tokens);
    addWeightedValue(accumulator.avgLatencyMs, row.avg_latency_ms, requests);
    addWeightedValue(accumulator.successRate, row.success_rate, requests);
  }
};

const accumulateModelRows = (
  rows: GatewayModelStats[],
  accumulators: Map<string, DimensionAccumulator>,
) => {
  for (const row of rows) {
    const model = row.model?.trim() || 'unknown';
    const displayName = row.model_display_name?.trim() || '';
    const accumulator = getOrCreateAccumulator(accumulators, model, model);
    // A later row without an alias must not blank out an alias already picked
    // for the same model key; keep the first non-empty display name.
    if (displayName && (accumulator.label === model || !accumulator.label)) {
      accumulator.label = displayName;
    }
    const tokens = toFiniteNumber(row.total_tokens);
    const requests = toFiniteNumber(row.request_count);
    accumulator.tokens += tokens;
    accumulator.cost += parseCostValue(row.total_cost_usd);
    accumulator.requests += requests;
    addWeightedValue(accumulator.cacheHitRate, row.cache_hit_rate, tokens);
    addWeightedValue(accumulator.avgLatencyMs, row.avg_latency_ms, requests);
    addWeightedValue(accumulator.successRate, row.success_rate, requests);
  }
};

const accumulateProjectRows = (
  rows: GatewayProjectStats[],
  accumulators: Map<string, DimensionAccumulator>,
) => {
  for (const row of rows) {
    const projectPath = row.project_path ?? '';
    const key = projectPath.trim() ? projectPath : '__unknown__';
    const label = gatewayProjectName(projectPath) ?? (projectPath.trim() || 'unknown');
    const accumulator = getOrCreateAccumulator(accumulators, key, label);
    accumulator.tokens += toFiniteNumber(row.total_tokens);
    accumulator.cost += parseCostValue(row.total_cost_usd);
    accumulator.requests += toFiniteNumber(row.request_count);
    accumulator.sessions += toFiniteNumber(row.session_count);
    // Project stats carry no cache hit rate, latency or success rate.
  }
};

const accumulateCliRows = (
  rows: GatewayUsageSummaryByCli[],
  accumulators: Map<string, DimensionAccumulator>,
) => {
  for (const row of rows) {
    const appType = row.app_type?.trim() ?? '';
    const cliKey = row.cli_key;
    const key = appType || cliKey || 'unknown';
    const label = appType.startsWith('agent:')
      ? (appType.slice('agent:'.length) || cliKey)
      : cliKey;
    const accumulator = getOrCreateAccumulator(accumulators, key, label);
    const summary = row.summary;
    const tokens = toFiniteNumber(summary.total_tokens);
    const requests = toFiniteNumber(summary.total_requests);
    const cacheReadTokens = toFiniteNumber(summary.total_cache_read_tokens);
    const totalInputTokens = toFiniteNumber(summary.total_input_tokens)
      + cacheReadTokens
      + toFiniteNumber(summary.total_cache_creation_tokens);
    accumulator.tokens += tokens;
    accumulator.cost += parseCostValue(summary.total_cost_usd);
    accumulator.requests += requests;
    if (totalInputTokens > 0) {
      addWeightedValue(accumulator.cacheHitRate, cacheReadTokens / totalInputTokens, totalInputTokens);
    }
    addWeightedValue(accumulator.successRate, summary.success_rate, requests);
    // CLI summaries carry no latency average.
  }
};

type DimensionMetrics = Pick<
  GatewayDimensionChartRow,
  | 'key'
  | 'label'
  | 'tokens'
  | 'cost'
  | 'requests'
  | 'sessions'
  | 'cacheHitRate'
  | 'avgLatencyMs'
  | 'successRate'
>;

const finalizeAccumulator = (accumulator: DimensionAccumulator): DimensionMetrics => {
  const latency = weightedAverage(accumulator.avgLatencyMs);
  return {
    key: accumulator.key,
    label: accumulator.label,
    tokens: accumulator.tokens,
    cost: accumulator.cost,
    requests: accumulator.requests,
    sessions: accumulator.sessions,
    cacheHitRate: weightedAverage(accumulator.cacheHitRate),
    avgLatencyMs: latency === null ? null : Math.round(latency),
    successRate: weightedAverage(accumulator.successRate),
  };
};

const dimensionMetricValue = (
  row: DimensionMetrics,
  metric: GatewayDashboardWidgetMetric,
): number => {
  let value: number | null;
  switch (metric) {
    case 'cost':
      value = row.cost;
      break;
    case 'requests':
      value = row.requests;
      break;
    case 'cache_hit_rate':
      value = row.cacheHitRate;
      break;
    case 'avg_latency_ms':
      value = row.avgLatencyMs;
      break;
    case 'success_rate':
      value = row.successRate;
      break;
    case 'sessions':
      value = row.sessions;
      break;
    case 'tokens':
    default:
      value = row.tokens;
      break;
  }
  return value === null || !Number.isFinite(value) ? 0 : value;
};

const DEFAULT_DIMENSION_TOP_N = 8;
const DEFAULT_DIMENSION_MIN_SHARE = 0.02;

const normalizeTopN = (topN: number | null | undefined): number => {
  if (typeof topN === 'number' && Number.isFinite(topN) && topN >= 1) {
    return Math.floor(topN);
  }
  return DEFAULT_DIMENSION_TOP_N;
};

const normalizeMinShare = (minShare: number | null | undefined): number => {
  if (typeof minShare === 'number' && Number.isFinite(minShare) && minShare >= 0) {
    return minShare;
  }
  return DEFAULT_DIMENSION_MIN_SHARE;
};

const compareText = (left: string, right: string): number => {
  if (left < right) {
    return -1;
  }
  if (left > right) {
    return 1;
  }
  return 0;
};

const compareDimensionRows = (left: GatewayDimensionChartRow, right: GatewayDimensionChartRow): number => {
  if (right.value !== left.value) {
    return right.value - left.value;
  }
  const keyCompare = compareText(left.key, right.key);
  if (keyCompare !== 0) {
    return keyCompare;
  }
  return compareText(left.label, right.label);
};

const mergeOtherRows = (
  rows: GatewayDimensionChartRow[],
  otherLabel: string,
  totalValue: number,
): GatewayDimensionChartRow => {
  let value = 0;
  let tokens = 0;
  let cost = 0;
  let requests = 0;
  let sessions = 0;
  const cacheHitRate = createWeightedMetric();
  const avgLatencyMs = createWeightedMetric();
  const successRate = createWeightedMetric();

  for (const row of rows) {
    value += row.value;
    tokens += row.tokens;
    cost += row.cost;
    requests += row.requests;
    sessions += row.sessions;
    addWeightedValue(cacheHitRate, row.cacheHitRate, row.tokens);
    addWeightedValue(avgLatencyMs, row.avgLatencyMs, row.requests);
    addWeightedValue(successRate, row.successRate, row.requests);
  }

  const latency = weightedAverage(avgLatencyMs);
  return {
    key: '__other__',
    label: otherLabel,
    value,
    share: totalValue > 0 ? value / totalValue : 0,
    tokens,
    cost,
    requests,
    sessions,
    cacheHitRate: weightedAverage(cacheHitRate),
    avgLatencyMs: latency === null ? null : Math.round(latency),
    successRate: weightedAverage(successRate),
    isOther: true,
  };
};

/**
 * Build sorted dimension rows from real backend statistics.
 *
 * Units follow the wire format:
 * - `cacheHitRate` is a 0..1 fraction (backend `cache_hit_rate`).
 * - `successRate` is a 0..100 percentage (backend `success_rate`).
 * - `avgLatencyMs` is milliseconds, rounded after request-weighted averaging.
 *
 * Rows with a non-positive/non-finite selected value are dropped. `share` is
 * always computed against the sum of all positive values, before any topN or
 * 2% thresholding. In `donut` mode rows past `topN` and rows below `minShare`
 * collapse into one trailing `__other__` entry; in `rank` mode only the topN
 * slice is returned with no threshold and no Other row.
 */
export const buildDimensionChartRows = (
  source: GatewayDashboardWidgetSource,
  metric: GatewayDashboardWidgetMetric,
  data: GatewayDimensionDataSourceData,
  topN: number | null | undefined,
  otherLabel: string,
  options?: { mode?: 'donut' | 'rank'; minShare?: number },
): GatewayDimensionChartRow[] => {
  if (!isDimensionSource(source)) {
    return [];
  }

  const accumulators = new Map<string, DimensionAccumulator>();
  if (source === 'providers') {
    accumulateProviderRows(data.providerStats, accumulators);
  } else if (source === 'models') {
    accumulateModelRows(data.modelStats, accumulators);
  } else if (source === 'projects') {
    accumulateProjectRows(data.projectStats, accumulators);
  } else {
    accumulateCliRows(data.cliStats, accumulators);
  }

  const rows: GatewayDimensionChartRow[] = [];
  for (const accumulator of accumulators.values()) {
    const metrics = finalizeAccumulator(accumulator);
    const value = dimensionMetricValue(metrics, metric);
    if (!(value > 0)) {
      continue;
    }
    rows.push({ ...metrics, value, share: 0 });
  }

  const totalValue = rows.reduce((sum, row) => sum + row.value, 0);
  if (!(totalValue > 0)) {
    return [];
  }
  for (const row of rows) {
    row.share = row.value / totalValue;
  }
  rows.sort(compareDimensionRows);

  const limit = normalizeTopN(topN);
  if (options?.mode === 'rank') {
    return rows.slice(0, limit);
  }

  const minShare = normalizeMinShare(options?.minShare);
  const topRows = rows.slice(0, limit);
  const kept = topRows.filter((row) => row.share >= minShare);
  const merged = [
    ...topRows.filter((row) => row.share < minShare),
    ...rows.slice(limit),
  ];
  if (merged.length === 0) {
    return kept;
  }
  return [...kept, mergeOtherRows(merged, otherLabel, totalValue)];
};

/**
 * Layout mutation helpers. Every helper returns a new layout (new widgets
 * array and new widget objects) and leaves the input untouched. Unknown or
 * plugin widget entries are preserved verbatim.
 */
export const findDashboardWidget = (
  layout: GatewayDashboardLayout,
  widgetId: string,
): GatewayDashboardWidgetConfig | undefined =>
  layout.widgets.find((widget) => widget.id === widgetId);

export const replaceDashboardWidget = (
  layout: GatewayDashboardLayout,
  widgetId: string,
  replacement: GatewayDashboardWidgetConfig,
): GatewayDashboardLayout => {
  const targetIndex = layout.widgets.findIndex((widget) => widget.id === widgetId);
  if (targetIndex === -1) {
    return cloneGatewayDashboardLayout(layout);
  }
  return {
    ...layout,
    widgets: layout.widgets.map((widget, index) => (
      index === targetIndex ? cloneWidget(replacement) : cloneWidget(widget)
    )),
  };
};

export const addDashboardWidget = (
  layout: GatewayDashboardLayout,
  widget: GatewayDashboardWidgetConfig,
  index?: number,
): GatewayDashboardLayout => {
  const widgets = layout.widgets.map(cloneWidget);
  let insertIndex = widgets.length;
  if (typeof index === 'number' && Number.isFinite(index)) {
    insertIndex = Math.min(Math.max(Math.trunc(index), 0), widgets.length);
  }
  widgets.splice(insertIndex, 0, cloneWidget(widget));
  return { ...layout, widgets };
};

export const removeDashboardWidget = (
  layout: GatewayDashboardLayout,
  widgetId: string,
): GatewayDashboardLayout => ({
  ...layout,
  widgets: layout.widgets.filter((widget) => widget.id !== widgetId).map(cloneWidget),
});

export const toggleDashboardWidgetHidden = (
  layout: GatewayDashboardLayout,
  widgetId: string,
  hidden?: boolean,
): GatewayDashboardLayout => ({
  ...layout,
  widgets: layout.widgets.map((widget) => {
    const cloned = cloneWidget(widget);
    if (cloned.id === widgetId) {
      cloned.hidden = hidden === undefined ? !cloned.hidden : hidden;
    }
    return cloned;
  }),
});

export const updateDashboardWidget = (
  layout: GatewayDashboardLayout,
  widgetId: string,
  patch: Partial<GatewayDashboardWidgetConfig>,
): GatewayDashboardLayout => ({
  ...layout,
  widgets: layout.widgets.map((widget) => (
    widget.id === widgetId ? { ...cloneWidget(widget), ...patch } : cloneWidget(widget)
  )),
});

export const reorderDashboardWidgets = (
  layout: GatewayDashboardLayout,
  activeId: string,
  overId: string,
): GatewayDashboardLayout => {
  if (activeId === overId) {
    return cloneGatewayDashboardLayout(layout);
  }
  const activeIndex = layout.widgets.findIndex((widget) => widget.id === activeId);
  const overIndex = layout.widgets.findIndex((widget) => widget.id === overId);
  if (activeIndex === -1 || overIndex === -1) {
    return cloneGatewayDashboardLayout(layout);
  }
  const widgets = layout.widgets.map(cloneWidget);
  const [activeWidget] = widgets.splice(activeIndex, 1);
  widgets.splice(overIndex, 0, activeWidget);
  return { ...layout, widgets };
};

const isDashboardLayout = (
  value: readonly GatewayDashboardWidgetConfig[] | GatewayDashboardLayout,
): value is GatewayDashboardLayout => !Array.isArray(value);

export const createDashboardWidgetId = (
  prefix: string,
  existingWidgetsOrLayout: readonly GatewayDashboardWidgetConfig[] | GatewayDashboardLayout,
): string => {
  const widgets = isDashboardLayout(existingWidgetsOrLayout)
    ? existingWidgetsOrLayout.widgets
    : existingWidgetsOrLayout;
  const usedIds = new Set(widgets.map((widget) => widget.id));
  const base = prefix.trim() || 'widget';
  let suffix = 1;
  while (usedIds.has(`${base}-${suffix}`)) {
    suffix += 1;
  }
  return `${base}-${suffix}`;
};
