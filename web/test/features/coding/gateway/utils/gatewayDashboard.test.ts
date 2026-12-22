import assert from 'node:assert/strict';
import test from 'node:test';

import type {
  GatewayModelStats,
  GatewayProjectStats,
  GatewayProviderStats,
  GatewayUsageSummary,
  GatewayUsageSummaryByCli,
  GatewayUsageTrendPoint,
} from '../../../../../services/proxyGatewayApi.ts';
import {
  DEFAULT_GATEWAY_DASHBOARD_LAYOUT,
  GATEWAY_WIDGET_PRESETS,
  addDashboardWidget,
  buildComposedTrendRows,
  buildDimensionChartRows,
  buildStackedTokenTrendRows,
  cloneGatewayDashboardLayout,
  createDashboardWidgetId,
  createDefaultGatewayDashboardLayout,
  findDashboardWidget,
  needsChannelQuotasQuery,
  needsCliSummaryQuery,
  needsHeatmapQuery,
  removeDashboardWidget,
  reorderDashboardWidgets,
  replaceDashboardWidget,
  resolveDashboardDataNeeds,
  resolveVisibleWidgets,
  toggleDashboardWidgetHidden,
  updateDashboardWidget,
  type GatewayDimensionDataSourceData,
  type GatewayDashboardLayout,
  type GatewayDashboardWidgetConfig,
  type GatewayDimensionChartRow,
} from '../../../../../features/coding/gateway/utils/gatewayDashboard.ts';

const assertClose = (actual: number, expected: number, epsilon = 1e-9) => {
  assert.ok(
    Math.abs(actual - expected) <= epsilon,
    `expected ${actual} to be within ${epsilon} of ${expected}`,
  );
};

const makeWidget = (
  overrides: Partial<GatewayDashboardWidgetConfig> & Pick<GatewayDashboardWidgetConfig, 'id' | 'kind'>,
): GatewayDashboardWidgetConfig => ({
  title: null,
  source: null,
  metric: null,
  secondaryMetric: null,
  span: 'full',
  topN: null,
  height: null,
  allowMetricSwitch: true,
  hidden: false,
  replacesSlot: null,
  pluginId: null,
  widgetId: null,
  ...overrides,
});

const layoutWith = (...widgets: GatewayDashboardWidgetConfig[]): GatewayDashboardLayout => ({
  version: 1,
  widgets,
});

const trendPoint = (
  date: string,
  overrides: Partial<GatewayUsageTrendPoint> = {},
): GatewayUsageTrendPoint => ({
  date,
  request_count: 3,
  total_cost_usd: '1.25',
  total_tokens: 1200,
  input_tokens: 800,
  output_tokens: 400,
  cache_read_tokens: 0,
  cache_creation_tokens: 0,
  ...overrides,
});

const providerStat = (overrides: Partial<GatewayProviderStats> = {}): GatewayProviderStats => ({
  cli_key: 'claude',
  provider_id: 'p1',
  provider_name: 'Provider One',
  request_count: 10,
  total_tokens: 1000,
  total_cost_usd: '1.5',
  success_rate: 90,
  avg_latency_ms: 100,
  cache_hit_rate: 0.5,
  ...overrides,
});

const modelStat = (overrides: Partial<GatewayModelStats> = {}): GatewayModelStats => ({
  cli_key: 'claude',
  model: 'model-a',
  request_count: 10,
  total_tokens: 1000,
  total_cost_usd: '1.5',
  success_rate: 90,
  avg_latency_ms: 100,
  cache_hit_rate: 0.5,
  has_pricing: true,
  ...overrides,
});

const projectStat = (overrides: Partial<GatewayProjectStats> = {}): GatewayProjectStats => ({
  project_path: 'D:\\repo\\alpha',
  session_count: 3,
  request_count: 7,
  total_tokens: 500,
  total_cost_usd: '0.5',
  top_model: 'model-a',
  cli_keys: ['claude'],
  last_active: '2026-09-12',
  ...overrides,
});

const usageSummary = (overrides: Partial<GatewayUsageSummary> = {}): GatewayUsageSummary => ({
  total_requests: 4,
  total_cost_usd: '1.2',
  total_input_tokens: 60,
  total_output_tokens: 20,
  total_cache_read_tokens: 30,
  total_cache_creation_tokens: 10,
  success_rate: 75,
  total_tokens: 120,
  ...overrides,
});

const cliSummary = (
  cliKey: GatewayUsageSummaryByCli['cli_key'],
  overrides: Partial<GatewayUsageSummaryByCli> = {},
): GatewayUsageSummaryByCli => ({
  cli_key: cliKey,
  summary: usageSummary(),
  ...overrides,
});

const dimensionData = (
  overrides: Partial<GatewayDimensionDataSourceData> = {},
): GatewayDimensionDataSourceData => ({
  providerStats: [],
  modelStats: [],
  projectStats: [],
  cliStats: [],
  ...overrides,
});

// ---------------------------------------------------------------------------
// Default layout / clone
// ---------------------------------------------------------------------------

test('default layout matches the backend four-block default and serde defaults', () => {
  assert.equal(DEFAULT_GATEWAY_DASHBOARD_LAYOUT.version, 1);
  assert.deepEqual(DEFAULT_GATEWAY_DASHBOARD_LAYOUT.widgets, [
    {
      id: 'overview',
      title: null,
      kind: 'overview',
      source: null,
      metric: null,
      secondaryMetric: null,
      span: 'full',
      topN: null,
      height: null,
      allowMetricSwitch: true,
      hidden: false,
      replacesSlot: 'overview',
      pluginId: null,
      widgetId: null,
    },
    {
      id: 'trend',
      title: null,
      kind: 'trend_bar',
      source: 'trends',
      metric: 'tokens',
      secondaryMetric: null,
      span: 'full',
      topN: null,
      height: null,
      allowMetricSwitch: true,
      hidden: false,
      replacesSlot: 'trend',
      pluginId: null,
      widgetId: null,
    },
    {
      id: 'breakdown',
      title: null,
      kind: 'breakdown_table',
      source: null,
      metric: null,
      secondaryMetric: null,
      span: 'full',
      topN: null,
      height: null,
      allowMetricSwitch: true,
      hidden: false,
      replacesSlot: 'breakdown',
      pluginId: null,
      widgetId: null,
    },
    {
      id: 'heatmap',
      title: null,
      kind: 'activity_heatmap',
      source: 'heatmap_365d',
      metric: 'tokens',
      secondaryMetric: null,
      span: 'full',
      topN: null,
      height: null,
      allowMetricSwitch: true,
      hidden: false,
      replacesSlot: 'heatmap',
      pluginId: null,
      widgetId: null,
    },
  ]);
});

test('default layout factory and clone return independent deep copies', () => {
  const first = createDefaultGatewayDashboardLayout();
  const second = createDefaultGatewayDashboardLayout();

  assert.deepEqual(first, DEFAULT_GATEWAY_DASHBOARD_LAYOUT);
  assert.notEqual(first, DEFAULT_GATEWAY_DASHBOARD_LAYOUT);
  assert.notEqual(first.widgets, DEFAULT_GATEWAY_DASHBOARD_LAYOUT.widgets);
  assert.notEqual(first.widgets[0], DEFAULT_GATEWAY_DASHBOARD_LAYOUT.widgets[0]);
  assert.notEqual(first, second);

  first.widgets[0].title = 'Mutated';
  first.widgets[0].hidden = true;
  first.widgets.pop();

  assert.equal(second.widgets[0].title, null);
  assert.equal(second.widgets[0].hidden, false);
  assert.equal(second.widgets.length, 4);
  assert.equal(DEFAULT_GATEWAY_DASHBOARD_LAYOUT.widgets[0].title, null);
  assert.equal(DEFAULT_GATEWAY_DASHBOARD_LAYOUT.widgets.length, 4);

  const cloned = cloneGatewayDashboardLayout(first);
  assert.deepEqual(cloned, first);
  assert.notEqual(cloned, first);
  assert.notEqual(cloned.widgets, first.widgets);
  assert.notEqual(cloned.widgets[0], first.widgets[0]);
});

// ---------------------------------------------------------------------------
// Presets
// ---------------------------------------------------------------------------

test('widget presets expose the twelve built-in presets in contract order', () => {
  assert.equal(GATEWAY_WIDGET_PRESETS.length, 12);
  assert.deepEqual(GATEWAY_WIDGET_PRESETS, [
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
  ]);
});

// ---------------------------------------------------------------------------
// Visibility / data needs
// ---------------------------------------------------------------------------

test('visible widgets keep layout order and drop hidden entries', () => {
  const layout = layoutWith(
    makeWidget({ id: 'a', kind: 'overview' }),
    makeWidget({ id: 'b', kind: 'trend_bar', hidden: true }),
    makeWidget({ id: 'c', kind: 'plugin_widget', hidden: false }),
  );

  assert.deepEqual(resolveVisibleWidgets(layout).map((widget) => widget.id), ['a', 'c']);
});

test('data needs for the default layout follow visible widgets only', () => {
  assert.deepEqual(resolveDashboardDataNeeds(DEFAULT_GATEWAY_DASHBOARD_LAYOUT), {
    summary: true,
    trends: true,
    providerStats: true,
    modelStats: true,
    projectStats: true,
    cliSummary: false,
    heatmap365d: true,
    channelQuotas: false,
  });
  assert.equal(needsHeatmapQuery(DEFAULT_GATEWAY_DASHBOARD_LAYOUT), true);
  assert.equal(needsCliSummaryQuery(DEFAULT_GATEWAY_DASHBOARD_LAYOUT), false);
  assert.equal(needsChannelQuotasQuery(DEFAULT_GATEWAY_DASHBOARD_LAYOUT), false);

  // Hiding the breakdown table drops its three stats; overview still needs models.
  let layout = toggleDashboardWidgetHidden(DEFAULT_GATEWAY_DASHBOARD_LAYOUT, 'breakdown', true);
  assert.deepEqual(resolveDashboardDataNeeds(layout), {
    summary: true,
    trends: true,
    providerStats: false,
    modelStats: true,
    projectStats: false,
    cliSummary: false,
    heatmap365d: true,
    channelQuotas: false,
  });

  // Hiding the overview as well removes the last model/summary requirement.
  layout = toggleDashboardWidgetHidden(layout, 'overview', true);
  const needs = resolveDashboardDataNeeds(layout);
  assert.equal(needs.summary, false);
  assert.equal(needs.modelStats, false);

  // Hiding the heatmap removes the 365-day query.
  layout = toggleDashboardWidgetHidden(layout, 'heatmap', true);
  assert.equal(needsHeatmapQuery(layout), false);
});

test('dimension widgets request only their own source data', () => {
  const cases: Array<{
    widget: GatewayDashboardWidgetConfig;
    expected: Partial<ReturnType<typeof resolveDashboardDataNeeds>>;
  }> = [
    {
      widget: makeWidget({ id: 'd1', kind: 'dimension_donut', source: 'providers', metric: 'tokens' }),
      expected: { providerStats: true },
    },
    {
      widget: makeWidget({ id: 'd2', kind: 'dimension_donut', source: 'models', metric: 'tokens' }),
      expected: { modelStats: true },
    },
    {
      widget: makeWidget({ id: 'd3', kind: 'dimension_rank_bar', source: 'projects', metric: 'tokens' }),
      expected: { projectStats: true },
    },
    {
      widget: makeWidget({ id: 'd4', kind: 'dimension_rank_bar', source: 'clis', metric: 'tokens' }),
      expected: { cliSummary: true },
    },
  ];

  for (const { widget, expected } of cases) {
    const layout = layoutWith(widget);
    assert.deepEqual(resolveDashboardDataNeeds(layout), {
      summary: false,
      trends: false,
      providerStats: false,
      modelStats: false,
      projectStats: false,
      cliSummary: false,
      heatmap365d: false,
      channelQuotas: false,
      ...expected,
    });
  }

  assert.equal(needsCliSummaryQuery(layoutWith(cases[3].widget)), true);
  assert.equal(needsCliSummaryQuery(layoutWith(cases[0].widget)), false);
});

test('trend, heatmap and channel quota widgets drive their own queries', () => {
  const trendKinds = ['trend_bar', 'trend_line', 'trend_stacked_tokens', 'trend_composed'] as const;
  for (const kind of trendKinds) {
    const layout = layoutWith(makeWidget({ id: kind, kind, source: 'trends', metric: 'tokens' }));
    assert.equal(resolveDashboardDataNeeds(layout).trends, true, kind);
  }

  const heatmapLayout = layoutWith(makeWidget({ id: 'h', kind: 'activity_heatmap', source: 'heatmap_365d' }));
  assert.equal(needsHeatmapQuery(heatmapLayout), true);
  assert.equal(needsHeatmapQuery(layoutWith(makeWidget({ id: 'h2', kind: 'activity_heatmap', hidden: true }))), false);

  const quotaLayout = layoutWith(makeWidget({ id: 'q', kind: 'channel_quotas', source: 'channel_quotas' }));
  assert.equal(needsChannelQuotasQuery(quotaLayout), true);
  assert.equal(resolveDashboardDataNeeds(quotaLayout).channelQuotas, true);
  assert.equal(
    needsChannelQuotasQuery(layoutWith(makeWidget({ id: 'q2', kind: 'channel_quotas', hidden: true }))),
    false,
  );
});

test('hidden-only dimension widgets trigger no data needs and unknown plugin widgets are ignored', () => {
  const hiddenOnly = layoutWith(
    makeWidget({ id: 'd', kind: 'dimension_donut', source: 'clis', hidden: true }),
    makeWidget({ id: 'p', kind: 'plugin_widget', pluginId: 'plug', widgetId: 'w1' }),
  );
  assert.deepEqual(resolveDashboardDataNeeds(hiddenOnly), {
    summary: false,
    trends: false,
    providerStats: false,
    modelStats: false,
    projectStats: false,
    cliSummary: false,
    heatmap365d: false,
    channelQuotas: false,
  });
  assert.equal(resolveVisibleWidgets(hiddenOnly).length, 1);
});

// ---------------------------------------------------------------------------
// Stacked trend rows
// ---------------------------------------------------------------------------

test('stacked token rows fill hourly buckets and map the four token kinds', () => {
  const trends = [
    trendPoint('2026-09-12T08:00:00', {
      input_tokens: 10,
      output_tokens: 20,
      cache_read_tokens: 30,
      cache_creation_tokens: 40,
    }),
    trendPoint('2026-09-12T10:00:00', {
      input_tokens: 1,
      output_tokens: 2,
      cache_read_tokens: 3,
      cache_creation_tokens: 4,
    }),
  ];
  const startDate = new Date(2026, 8, 12, 8, 0).getTime() / 1000;
  const endDate = new Date(2026, 8, 12, 11, 59, 59).getTime() / 1000;
  const rows = buildStackedTokenTrendRows(trends, startDate, endDate);

  assert.deepEqual(rows.map((row) => row.label), [
    '09/12 08:00', '09/12 09:00', '09/12 10:00', '09/12 11:00',
  ]);
  assert.deepEqual(rows[0], {
    key: '2026-09-12T08:00:00',
    label: '09/12 08:00',
    input: 10,
    output: 20,
    cacheRead: 30,
    cacheCreation: 40,
  });
  assert.deepEqual(rows[1], {
    key: '2026-09-12T09:00:00',
    label: '09/12 09:00',
    input: 0,
    output: 0,
    cacheRead: 0,
    cacheCreation: 0,
  });
  assert.equal(rows[2].input, 1);
  assert.equal(rows[3].input, 0);
});

test('stacked token rows fill daily buckets and keep invalid ranges untouched', () => {
  const trends = [
    trendPoint('2026-09-13', {
      input_tokens: 10,
      output_tokens: 20,
      cache_read_tokens: 30,
      cache_creation_tokens: 40,
    }),
  ];
  const startDate = new Date(2026, 8, 11).getTime() / 1000;
  const endDate = new Date(2026, 8, 15, 18, 30).getTime() / 1000;
  const rows = buildStackedTokenTrendRows(trends, startDate, endDate);

  assert.deepEqual(rows.map((row) => row.label), ['09/11', '09/12', '09/13', '09/14', '09/15']);
  assert.deepEqual(rows.map((row) => row.input), [0, 0, 10, 0, 0]);
  assert.deepEqual(rows.map((row) => row.cacheCreation), [0, 0, 40, 0, 0]);

  const untouched = buildStackedTokenTrendRows(trends, 0, 0);
  assert.deepEqual(untouched, [{
    key: '2026-09-13',
    label: '09/13',
    input: 10,
    output: 20,
    cacheRead: 30,
    cacheCreation: 40,
  }]);
  // endDate before startDate is also an invalid range for the shared fill helper.
  assert.deepEqual(buildStackedTokenTrendRows(trends, endDate, startDate), untouched);
});

test('stacked token rows fill zero buckets for an empty trend list and sanitize non-finite token fields', () => {
  const startDate = new Date(2026, 8, 12, 8, 0).getTime() / 1000;
  const endDate = new Date(2026, 8, 12, 10, 0).getTime() / 1000;
  const emptyRows = buildStackedTokenTrendRows([], startDate, endDate);
  assert.equal(emptyRows.length, 3);
  assert.ok(emptyRows.every((row) => row.input === 0 && row.output === 0 && row.cacheRead === 0 && row.cacheCreation === 0));

  const sanitized = buildStackedTokenTrendRows(
    [trendPoint('2026-09-12T09:00:00', {
      input_tokens: Number.NaN,
      output_tokens: 5,
      cache_read_tokens: Number.POSITIVE_INFINITY,
      cache_creation_tokens: 2,
    })],
    startDate,
    endDate,
  );
  assert.equal(sanitized[1].key, '2026-09-12T09:00:00');
  assert.equal(sanitized[1].input, 0);
  assert.equal(sanitized[1].output, 5);
  assert.equal(sanitized[1].cacheRead, 0);
  assert.equal(sanitized[1].cacheCreation, 2);
});

// ---------------------------------------------------------------------------
// Composed trend rows
// ---------------------------------------------------------------------------

test('composed trend rows map tokens/cost/requests and default the secondary metric to cost', () => {
  const trends = [
    trendPoint('2026-09-12', { request_count: 4, total_cost_usd: '1.25', total_tokens: 500 }),
    trendPoint('2026-09-14', { request_count: 2, total_cost_usd: 'not-a-number', total_tokens: 300 }),
  ];
  const startDate = new Date(2026, 8, 11).getTime() / 1000;
  const endDate = new Date(2026, 8, 14, 12, 0).getTime() / 1000;

  const costSecondary = buildComposedTrendRows(trends, 'cost', startDate, endDate);
  assert.deepEqual(costSecondary.map((row) => row.label), ['09/11', '09/12', '09/13', '09/14']);
  assert.deepEqual(costSecondary[0], {
    key: '2026-09-11',
    label: '09/11',
    tokens: 0,
    cost: 0,
    requests: 0,
    secondary: 0,
  });
  assert.deepEqual(costSecondary[1], {
    key: '2026-09-12',
    label: '09/12',
    tokens: 500,
    cost: 1.25,
    requests: 4,
    secondary: 1.25,
  });
  assert.equal(costSecondary[2].tokens, 0);
  assert.equal(costSecondary[3].tokens, 300);
  assert.equal(costSecondary[3].cost, 0);
  assert.equal(costSecondary[3].requests, 2);
  assert.equal(costSecondary[3].secondary, 0);

  // Missing/unknown secondary metric falls back to cost; 'requests' selects requests.
  const defaultSecondary = buildComposedTrendRows(trends, undefined, startDate, endDate);
  assert.deepEqual(defaultSecondary[1], costSecondary[1]);
  const requestSecondary = buildComposedTrendRows(trends, 'requests', startDate, endDate);
  assert.equal(requestSecondary[1].secondary, 4);
  assert.equal(requestSecondary[3].secondary, 2);
  assert.equal(requestSecondary[1].tokens, 500);
  assert.equal(requestSecondary[1].cost, 1.25);
});

test('composed trend rows keep the original rows for an invalid range and sanitize requests', () => {
  const trends = [
    trendPoint('2026-09-12', { request_count: Number.NaN, total_cost_usd: '0.5', total_tokens: 100 }),
  ];
  const rows = buildComposedTrendRows(trends, 'cost', 0, 0);

  assert.deepEqual(rows, [{
    key: '2026-09-12',
    label: '09/12',
    tokens: 100,
    cost: 0.5,
    requests: 0,
    secondary: 0.5,
  }]);
});

// ---------------------------------------------------------------------------
// Dimension rows
// ---------------------------------------------------------------------------

test('provider rows aggregate duplicate provider ids with weighted rates and latencies', () => {
  const data = dimensionData({
    providerStats: [
      providerStat({
        cli_key: 'claude',
        provider_id: 'p1',
        provider_name: 'Shared',
        request_count: 10,
        total_tokens: 1000,
        total_cost_usd: '1.5',
        success_rate: 90,
        avg_latency_ms: 100,
        cache_hit_rate: 0.5,
      }),
      providerStat({
        cli_key: 'codex',
        provider_id: 'p1',
        provider_name: 'Shared',
        request_count: 30,
        total_tokens: 3000,
        total_cost_usd: '2.5',
        success_rate: 70,
        avg_latency_ms: 200,
        cache_hit_rate: 0.25,
      }),
    ],
  });

  const rows = buildDimensionChartRows('providers', 'tokens', data, 8, 'Other', { mode: 'donut' });
  assert.equal(rows.length, 1);
  assert.deepEqual(rows[0], {
    key: 'p1',
    label: 'Shared',
    value: 4000,
    share: 1,
    tokens: 4000,
    cost: 4,
    requests: 40,
    sessions: 0,
    cacheHitRate: 0.3125,
    avgLatencyMs: 175,
    successRate: 75,
  });
});

test('provider rows support all metrics, the id label fallback and null rates', () => {
  const data = dimensionData({
    providerStats: [
      providerStat({
        provider_id: 'alpha', provider_name: 'Alpha', request_count: 5, total_tokens: 100,
        total_cost_usd: '2', cache_hit_rate: 0.5, avg_latency_ms: 100, success_rate: 90,
      }),
      providerStat({
        provider_id: 'beta', provider_name: 'Beta', request_count: 15, total_tokens: 300,
        total_cost_usd: '6', cache_hit_rate: 0.25, avg_latency_ms: 300, success_rate: 70,
      }),
      providerStat({
        provider_id: 'gamma-id', provider_name: null, request_count: 1, total_tokens: 10,
        total_cost_usd: '1', cache_hit_rate: null, avg_latency_ms: null, success_rate: 0,
      }),
    ],
  });

  const tokensRows = buildDimensionChartRows('providers', 'tokens', data, 8, 'Other', { mode: 'rank' });
  assert.deepEqual(tokensRows.map((row) => row.key), ['beta', 'alpha', 'gamma-id']);
  assert.deepEqual(tokensRows.map((row) => row.label), ['Beta', 'Alpha', 'gamma-id']);
  assert.deepEqual(tokensRows.map((row) => row.value), [300, 100, 10]);
  assertClose(tokensRows[0].share, 300 / 410);
  assertClose(tokensRows[1].share, 100 / 410);
  assertClose(tokensRows[2].share, 10 / 410);

  const costRows = buildDimensionChartRows('providers', 'cost', data, 8, 'Other', { mode: 'rank' });
  assert.deepEqual(costRows.map((row) => row.value), [6, 2, 1]);

  const requestRows = buildDimensionChartRows('providers', 'requests', data, 8, 'Other', { mode: 'rank' });
  assert.deepEqual(requestRows.map((row) => row.value), [15, 5, 1]);

  const cacheRows = buildDimensionChartRows('providers', 'cache_hit_rate', data, 8, 'Other', { mode: 'rank' });
  assert.deepEqual(cacheRows.map((row) => row.key), ['alpha', 'beta']);
  assert.deepEqual(cacheRows.map((row) => row.value), [0.5, 0.25]);
  assertClose(cacheRows[0].share, 0.5 / 0.75);
  assertClose(cacheRows[1].share, 0.25 / 0.75);

  const latencyRows = buildDimensionChartRows('providers', 'avg_latency_ms', data, 8, 'Other', { mode: 'rank' });
  assert.deepEqual(latencyRows.map((row) => row.value), [300, 100]);

  const successRows = buildDimensionChartRows('providers', 'success_rate', data, 8, 'Other', { mode: 'rank' });
  assert.deepEqual(successRows.map((row) => row.key), ['alpha', 'beta']);
  assert.deepEqual(successRows.map((row) => row.value), [90, 70]);

  assert.deepEqual(
    buildDimensionChartRows('providers', 'sessions', data, 8, 'Other', { mode: 'rank' }),
    [],
  );
});

test('model rows aggregate the same model across CLIs and keep percent success rates', () => {
  const data = dimensionData({
    modelStats: [
      modelStat({
        cli_key: 'claude', model: 'shared-model', request_count: 10, total_tokens: 1000,
        total_cost_usd: '1', success_rate: 80, avg_latency_ms: 100, cache_hit_rate: 0.4,
      }),
      modelStat({
        cli_key: 'codex', model: 'shared-model', request_count: 30, total_tokens: 3000,
        total_cost_usd: '3', success_rate: 100, avg_latency_ms: 300, cache_hit_rate: 0.8,
      }),
      modelStat({
        cli_key: 'codex', model: 'session-only', request_count: 2, total_tokens: 200,
        total_cost_usd: '0', success_rate: null, avg_latency_ms: null, cache_hit_rate: null,
        has_pricing: false,
      }),
    ],
  });

  const rows = buildDimensionChartRows('models', 'tokens', data, 8, 'Other', { mode: 'rank' });
  assert.deepEqual(rows.map((row) => row.key), ['shared-model', 'session-only']);
  const shared = rows[0];
  assert.equal(shared.tokens, 4000);
  assert.equal(shared.cost, 4);
  assert.equal(shared.requests, 40);
  assert.equal(shared.sessions, 0);
  assertClose(shared.cacheHitRate ?? Number.NaN, (0.4 * 1000 + 0.8 * 3000) / 4000);
  assert.equal(shared.avgLatencyMs, 250);
  assert.equal(shared.successRate, 95);
  assert.equal(rows[1].successRate, null);
  assert.equal(rows[1].cacheHitRate, null);

  const successRows = buildDimensionChartRows('models', 'success_rate', data, 8, 'Other', { mode: 'rank' });
  assert.deepEqual(successRows.map((row) => row.key), ['shared-model']);
  assert.equal(successRows[0].value, 95);
  assert.equal(successRows[0].share, 1);

  assert.deepEqual(
    buildDimensionChartRows('models', 'sessions', data, 8, 'Other', { mode: 'rank' }),
    [],
  );
});

test('model rows use model_display_name as the chart label and keep aliases across duplicate keys', () => {
  const data = dimensionData({
    modelStats: [
      modelStat({
        cli_key: 'claude',
        model: 'assistant-1',
        model_display_name: 'Assistant-1-1214',
        request_count: 2,
        total_tokens: 200,
      }),
      // A later row for the same model without an alias must not clear the alias.
      modelStat({
        cli_key: 'codex',
        model: 'assistant-1',
        model_display_name: null,
        request_count: 3,
        total_tokens: 300,
      }),
      // An alias arriving on a later row still replaces the raw-id label.
      modelStat({
        cli_key: 'claude',
        model: 'late-alias',
        model_display_name: null,
        request_count: 1,
        total_tokens: 20,
      }),
      modelStat({
        cli_key: 'codex',
        model: 'late-alias',
        model_display_name: 'Late Alias',
        request_count: 1,
        total_tokens: 30,
      }),
      modelStat({
        cli_key: 'claude',
        model: 'glm-5-turbo',
        model_display_name: 'GLM-5 Turbo',
        request_count: 1,
        total_tokens: 100,
      }),
    ],
  });

  const rows = buildDimensionChartRows('models', 'tokens', data, 8, 'Other', { mode: 'rank' });
  const assistantRow = rows.find((row) => row.key === 'assistant-1');
  assert.ok(assistantRow);
  assert.equal(assistantRow.label, 'Assistant-1-1214');
  assert.equal(assistantRow.tokens, 500);
  const lateAliasRow = rows.find((row) => row.key === 'late-alias');
  assert.ok(lateAliasRow);
  assert.equal(lateAliasRow.label, 'Late Alias');
  assert.equal(lateAliasRow.tokens, 50);
  const glmRow = rows.find((row) => row.key === 'glm-5-turbo');
  assert.ok(glmRow);
  assert.equal(glmRow.label, 'GLM-5 Turbo');
});

test('project rows use the last path segment, aggregate sessions and expose only project metrics', () => {
  const data = dimensionData({
    projectStats: [
      projectStat({ project_path: 'D:\\repo\\alpha', session_count: 3, request_count: 7, total_tokens: 500, total_cost_usd: '0.5' }),
      projectStat({ project_path: 'D:\\repo\\alpha', session_count: 2, request_count: 1, total_tokens: 100, total_cost_usd: '0.25' }),
      projectStat({ project_path: '/home/user/beta/', session_count: 4, request_count: 2, total_tokens: 200, total_cost_usd: '0.25' }),
    ],
  });

  const tokenRows = buildDimensionChartRows('projects', 'tokens', data, 8, 'Other', { mode: 'rank' });
  assert.deepEqual(tokenRows.map((row) => row.label), ['alpha', 'beta']);
  assert.deepEqual(tokenRows.map((row) => row.key), ['D:\\repo\\alpha', '/home/user/beta/']);
  assert.deepEqual(tokenRows.map((row) => row.tokens), [600, 200]);
  assert.deepEqual(tokenRows.map((row) => row.sessions), [5, 4]);
  assert.deepEqual(tokenRows.map((row) => row.requests), [8, 2]);
  assert.deepEqual(tokenRows.map((row) => row.cost), [0.75, 0.25]);
  assert.equal(tokenRows[0].cacheHitRate, null);
  assert.equal(tokenRows[0].avgLatencyMs, null);
  assert.equal(tokenRows[0].successRate, null);

  const sessionRows = buildDimensionChartRows('projects', 'sessions', data, 8, 'Other', { mode: 'rank' });
  assert.deepEqual(sessionRows.map((row) => row.label), ['alpha', 'beta']);
  assert.deepEqual(sessionRows.map((row) => row.value), [5, 4]);
  assertClose(sessionRows[0].share, 5 / 9);
  assertClose(sessionRows[1].share, 4 / 9);

  assert.deepEqual(
    buildDimensionChartRows('projects', 'cache_hit_rate', data, 8, 'Other', { mode: 'rank' }),
    [],
  );
  assert.deepEqual(
    buildDimensionChartRows('projects', 'avg_latency_ms', data, 8, 'Other', { mode: 'rank' }),
    [],
  );
  assert.deepEqual(
    buildDimensionChartRows('projects', 'success_rate', data, 8, 'Other', { mode: 'rank' }),
    [],
  );

  const unknownProject = buildDimensionChartRows(
    'projects',
    'tokens',
    dimensionData({ projectStats: [projectStat({ project_path: '', session_count: 1, request_count: 1, total_tokens: 10 })] }),
    8,
    'Other',
    { mode: 'rank' },
  );
  assert.equal(unknownProject[0].key, '__unknown__');
  assert.equal(unknownProject[0].label, 'unknown');
});

test('CLI rows use readable labels, compute cache hit rate from summary tokens and expose success rate', () => {
  const data = dimensionData({
    cliStats: [
      cliSummary('claude', { app_type: 'claude' }),
      cliSummary('agent', {
        app_type: 'agent:mybot',
        summary: usageSummary({
          total_requests: 2,
          total_cost_usd: '0.8',
          total_input_tokens: 40,
          total_output_tokens: 10,
          total_cache_read_tokens: 50,
          total_cache_creation_tokens: 10,
          success_rate: 100,
          total_tokens: 110,
        }),
      }),
    ],
  });

  const tokenRows = buildDimensionChartRows('clis', 'tokens', data, 8, 'Other', { mode: 'rank' });
  assert.deepEqual(tokenRows.map((row) => row.key), ['claude', 'agent:mybot']);
  assert.deepEqual(tokenRows.map((row) => row.label), ['claude', 'mybot']);
  assert.deepEqual(tokenRows.map((row) => row.value), [120, 110]);
  assertClose(tokenRows[0].cacheHitRate ?? Number.NaN, 0.3);
  assertClose(tokenRows[1].cacheHitRate ?? Number.NaN, 0.5);
  assert.equal(tokenRows[0].avgLatencyMs, null);
  assert.equal(tokenRows[0].sessions, 0);

  const cacheRows = buildDimensionChartRows('clis', 'cache_hit_rate', data, 8, 'Other', { mode: 'rank' });
  assert.deepEqual(cacheRows.map((row) => row.key), ['agent:mybot', 'claude']);
  assert.deepEqual(cacheRows.map((row) => row.value), [0.5, 0.3]);

  const successRows = buildDimensionChartRows('clis', 'success_rate', data, 8, 'Other', { mode: 'rank' });
  assert.deepEqual(successRows.map((row) => row.key), ['agent:mybot', 'claude']);
  assert.deepEqual(successRows.map((row) => row.value), [100, 75]);

  const costRows = buildDimensionChartRows('clis', 'cost', data, 8, 'Other', { mode: 'rank' });
  assert.deepEqual(costRows.map((row) => row.value), [1.2, 0.8]);

  const requestRows = buildDimensionChartRows('clis', 'requests', data, 8, 'Other', { mode: 'rank' });
  assert.deepEqual(requestRows.map((row) => row.value), [4, 2]);

  assert.deepEqual(buildDimensionChartRows('clis', 'sessions', data, 8, 'Other', { mode: 'rank' }), []);
  assert.deepEqual(buildDimensionChartRows('clis', 'avg_latency_ms', data, 8, 'Other', { mode: 'rank' }), []);
});

test('unsupported dimension sources return an empty array', () => {
  const data = dimensionData({ providerStats: [providerStat()] });
  assert.deepEqual(buildDimensionChartRows('trends', 'tokens', data, 8, 'Other'), []);
  assert.deepEqual(buildDimensionChartRows('heatmap_365d', 'tokens', data, 8, 'Other'), []);
  assert.deepEqual(buildDimensionChartRows('channel_quotas', 'tokens', data, 8, 'Other'), []);
});

test('dimension rows drop non-positive values, sort ties deterministically and compute full-set shares', () => {
  const data = dimensionData({
    providerStats: [
      providerStat({ provider_id: 'negative', provider_name: 'Negative', total_tokens: -10 }),
      providerStat({ provider_id: 'zero', provider_name: 'Zero', total_tokens: 0 }),
      providerStat({ provider_id: 'nan', provider_name: 'NaN', total_tokens: Number.NaN }),
      providerStat({ provider_id: 'tie-b', provider_name: 'Tie B', total_tokens: 50 }),
      providerStat({ provider_id: 'tie-a', provider_name: 'Tie A', total_tokens: 50 }),
    ],
  });

  const rows = buildDimensionChartRows('providers', 'tokens', data, 8, 'Other', { mode: 'rank' });
  assert.deepEqual(rows.map((row) => row.key), ['tie-a', 'tie-b']);
  assert.deepEqual(rows.map((row) => row.value), [50, 50]);
  assert.deepEqual(rows.map((row) => row.share), [0.5, 0.5]);

  assert.deepEqual(
    buildDimensionChartRows('providers', 'tokens', dimensionData({ providerStats: [] }), 8, 'Other'),
    [],
  );
});

test('donut mode collapses rows beyond topN and below 2% into one trailing Other row', () => {
  const data = dimensionData({
    providerStats: [
      providerStat({ provider_id: 'p1', provider_name: 'P1', total_tokens: 50 }),
      providerStat({ provider_id: 'p2', provider_name: 'P2', total_tokens: 20 }),
      providerStat({ provider_id: 'p3', provider_name: 'P3', total_tokens: 15 }),
      providerStat({ provider_id: 'p4', provider_name: 'P4', total_tokens: 10 }),
      providerStat({ provider_id: 'p5', provider_name: 'P5', total_tokens: 5 }),
    ],
  });

  const rows = buildDimensionChartRows('providers', 'tokens', data, 3, '其他', { mode: 'donut' });
  assert.deepEqual(rows.map((row) => row.key), ['p1', 'p2', 'p3', '__other__']);
  assert.deepEqual(rows.map((row) => row.value), [50, 20, 15, 15]);
  assert.deepEqual(rows.map((row) => row.share), [0.5, 0.2, 0.15, 0.15]);
  assert.equal(rows[3].label, '其他');
  assert.equal(rows[3].isOther, true);
  assert.equal(rows[3].tokens, 15);
  assert.equal(rows[0].isOther, undefined);
});

test('donut mode applies the 2% threshold and custom minShare, and omits Other when nothing is merged', () => {
  const data = dimensionData({
    providerStats: [
      providerStat({ provider_id: 'a', provider_name: 'A', total_tokens: 500 }),
      providerStat({ provider_id: 'b', provider_name: 'B', total_tokens: 300 }),
      providerStat({ provider_id: 'c', provider_name: 'C', total_tokens: 195 }),
      providerStat({ provider_id: 'd', provider_name: 'D', total_tokens: 5 }),
    ],
  });

  const defaultThreshold = buildDimensionChartRows('providers', 'tokens', data, 8, 'Other', { mode: 'donut' });
  assert.deepEqual(defaultThreshold.map((row) => row.key), ['a', 'b', 'c', '__other__']);
  assert.deepEqual(defaultThreshold.map((row) => row.value), [500, 300, 195, 5]);
  assertClose(defaultThreshold[3].share, 0.005);

  const zeroThreshold = buildDimensionChartRows('providers', 'tokens', data, 8, 'Other', {
    mode: 'donut',
    minShare: 0,
  });
  assert.deepEqual(zeroThreshold.map((row) => row.key), ['a', 'b', 'c', 'd']);
  assert.equal(zeroThreshold.some((row) => row.isOther), false);

  const highThreshold = buildDimensionChartRows('providers', 'tokens', data, 8, 'Other', {
    mode: 'donut',
    minShare: 0.2,
  });
  assert.deepEqual(highThreshold.map((row) => row.key), ['a', 'b', '__other__']);
  assert.deepEqual(highThreshold.map((row) => row.value), [500, 300, 200]);
  assertClose(highThreshold[2].share, 0.2);

  const noTail = buildDimensionChartRows(
    'providers',
    'tokens',
    dimensionData({
      providerStats: [
        providerStat({ provider_id: 'x', provider_name: 'X', total_tokens: 50 }),
        providerStat({ provider_id: 'y', provider_name: 'Y', total_tokens: 30 }),
        providerStat({ provider_id: 'z', provider_name: 'Z', total_tokens: 20 }),
      ],
    }),
    8,
    'Other',
    { mode: 'donut' },
  );
  assert.deepEqual(noTail.map((row) => row.key), ['x', 'y', 'z']);
  assert.equal(noTail.every((row) => row.isOther === undefined), true);
});

test('donut mode returns only Other when every topN row is below the threshold', () => {
  const providerStats = Array.from({ length: 60 }, (_, index) => providerStat({
    provider_id: `p${String(index).padStart(2, '0')}`,
    provider_name: `P${index}`,
    total_tokens: 10,
  }));
  const rows = buildDimensionChartRows(
    'providers',
    'tokens',
    dimensionData({ providerStats }),
    8,
    'Other',
    { mode: 'donut' },
  );

  assert.equal(rows.length, 1);
  assert.deepEqual(rows[0], {
    key: '__other__',
    label: 'Other',
    value: 600,
    share: 1,
    tokens: 600,
    cost: 90,
    requests: 600,
    sessions: 0,
    cacheHitRate: 0.5,
    avgLatencyMs: 100,
    successRate: 90,
    isOther: true,
  });
});

test('invalid or non-positive topN falls back to the default of 8', () => {
  const providerStats = Array.from({ length: 10 }, (_, index) => providerStat({
    provider_id: `p${String(index + 1).padStart(2, '0')}`,
    provider_name: `P${index + 1}`,
    total_tokens: 10,
  }));
  const data = dimensionData({ providerStats });

  const expected = buildDimensionChartRows('providers', 'tokens', data, 8, 'Other', { mode: 'donut' });
  for (const topN of [0, -3, Number.NaN]) {
    const rows = buildDimensionChartRows('providers', 'tokens', data, topN, 'Other', { mode: 'donut' });
    assert.deepEqual(rows, expected, `topN=${String(topN)}`);
  }
  const fallbackRows = buildDimensionChartRows('providers', 'tokens', data, undefined, 'Other', { mode: 'donut' });
  assert.deepEqual(fallbackRows, expected);
  assert.equal(expected.length, 9);
  assert.equal(expected[8].key, '__other__');
  assert.equal(expected[8].value, 20);
  assertClose(expected[8].share, 0.2);
});

test('rank mode takes topN without thresholding or Other while keeping full-set shares', () => {
  const data = dimensionData({
    providerStats: [
      providerStat({ provider_id: 'a', provider_name: 'A', total_tokens: 500 }),
      providerStat({ provider_id: 'b', provider_name: 'B', total_tokens: 300 }),
      providerStat({ provider_id: 'c', provider_name: 'C', total_tokens: 195 }),
      providerStat({ provider_id: 'd', provider_name: 'D', total_tokens: 5 }),
    ],
  });

  const top3 = buildDimensionChartRows('providers', 'tokens', data, 3, 'Other', { mode: 'rank' });
  assert.deepEqual(top3.map((row) => row.key), ['a', 'b', 'c']);
  assert.deepEqual(top3.map((row) => row.value), [500, 300, 195]);
  assertClose(top3[0].share, 0.5);
  assertClose(top3[1].share, 0.3);
  assertClose(top3[2].share, 0.195);
  assert.equal(top3.some((row) => row.isOther), false);

  // A tiny row is kept in rank mode; the 2% minShare option is ignored.
  const all = buildDimensionChartRows('providers', 'tokens', data, 8, 'Other', {
    mode: 'rank',
    minShare: 0.9,
  });
  assert.deepEqual(all.map((row) => row.key), ['a', 'b', 'c', 'd']);
  assertClose(all[3].share, 0.005);
  assert.equal(all.some((row) => row.isOther), false);
});

test('Other row aggregates additive fields and weighted rates from the merged rows', () => {
  const data = dimensionData({
    providerStats: [
      providerStat({
        provider_id: 'pA', provider_name: 'A', total_tokens: 100, total_cost_usd: '2',
        request_count: 10, cache_hit_rate: 0.5, avg_latency_ms: 100, success_rate: 90,
      }),
      providerStat({
        provider_id: 'pB', provider_name: 'B', total_tokens: 20, total_cost_usd: '1',
        request_count: 5, cache_hit_rate: 0.2, avg_latency_ms: 300, success_rate: 60,
      }),
      providerStat({
        provider_id: 'pC', provider_name: 'C', total_tokens: 5, total_cost_usd: '0.5',
        request_count: 1, cache_hit_rate: null, avg_latency_ms: null, success_rate: undefined,
      }),
    ],
  });

  const rows = buildDimensionChartRows('providers', 'tokens', data, 1, 'Other', { mode: 'donut' });
  assert.deepEqual(rows.map((row) => row.key), ['pA', '__other__']);
  const other = rows[1];
  assert.equal(other.label, 'Other');
  assert.equal(other.isOther, true);
  assert.equal(other.value, 25);
  assertClose(other.share, 0.2);
  assert.equal(other.tokens, 25);
  assert.equal(other.cost, 1.5);
  assert.equal(other.requests, 6);
  assert.equal(other.sessions, 0);
  assertClose(other.cacheHitRate ?? Number.NaN, 0.2);
  assert.equal(other.avgLatencyMs, 300);
  assert.equal(other.successRate, 60);
});

test('dimension builders never mutate their input arrays or rows', () => {
  const data = dimensionData({
    providerStats: [
      providerStat({ provider_id: 'b', provider_name: 'B', total_tokens: 20 }),
      providerStat({ provider_id: 'a', provider_name: 'A', total_tokens: 10 }),
    ],
  });
  const before = JSON.stringify(data);
  const rows: GatewayDimensionChartRow[] = buildDimensionChartRows('providers', 'tokens', data, 1, 'Other');
  assert.equal(JSON.stringify(data), before);
  assert.deepEqual(rows.map((row) => row.key), ['b', '__other__']);
  assert.notEqual(rows[0], data.providerStats[0]);
});

// ---------------------------------------------------------------------------
// Layout mutations
// ---------------------------------------------------------------------------

test('replaceDashboardWidget replaces in place and keeps order; missing ids return a clone', () => {
  const before = JSON.stringify(DEFAULT_GATEWAY_DASHBOARD_LAYOUT);
  const replacement = makeWidget({
    id: 'trend',
    kind: 'trend_line',
    source: 'trends',
    metric: 'cost',
    title: 'Line',
  });
  const replaced = replaceDashboardWidget(DEFAULT_GATEWAY_DASHBOARD_LAYOUT, 'trend', replacement);

  assert.deepEqual(replaced.widgets.map((widget) => widget.id), ['overview', 'trend', 'breakdown', 'heatmap']);
  assert.deepEqual(replaced.widgets[1], replacement);
  assert.notEqual(replaced, DEFAULT_GATEWAY_DASHBOARD_LAYOUT);
  assert.notEqual(replaced.widgets, DEFAULT_GATEWAY_DASHBOARD_LAYOUT.widgets);
  assert.notEqual(replaced.widgets[0], DEFAULT_GATEWAY_DASHBOARD_LAYOUT.widgets[0]);
  assert.notEqual(replaced.widgets[1], replacement);
  assert.equal(JSON.stringify(DEFAULT_GATEWAY_DASHBOARD_LAYOUT), before);

  const missing = replaceDashboardWidget(DEFAULT_GATEWAY_DASHBOARD_LAYOUT, 'missing', replacement);
  assert.deepEqual(missing, DEFAULT_GATEWAY_DASHBOARD_LAYOUT);
  assert.notEqual(missing, DEFAULT_GATEWAY_DASHBOARD_LAYOUT);
  assert.notEqual(missing.widgets[0], DEFAULT_GATEWAY_DASHBOARD_LAYOUT.widgets[0]);
});

test('addDashboardWidget appends, inserts at clamped indexes and clones the added widget', () => {
  const extra = makeWidget({ id: 'extra', kind: 'trend_line', source: 'trends', metric: 'tokens' });
  const before = JSON.stringify(DEFAULT_GATEWAY_DASHBOARD_LAYOUT);

  const appended = addDashboardWidget(DEFAULT_GATEWAY_DASHBOARD_LAYOUT, extra);
  assert.deepEqual(appended.widgets.map((widget) => widget.id), ['overview', 'trend', 'breakdown', 'heatmap', 'extra']);
  assert.deepEqual(appended.widgets[4], extra);
  assert.notEqual(appended.widgets[4], extra);

  const inserted = addDashboardWidget(DEFAULT_GATEWAY_DASHBOARD_LAYOUT, extra, 1);
  assert.deepEqual(inserted.widgets.map((widget) => widget.id), ['overview', 'extra', 'trend', 'breakdown', 'heatmap']);

  const negative = addDashboardWidget(DEFAULT_GATEWAY_DASHBOARD_LAYOUT, extra, -5);
  assert.deepEqual(negative.widgets.map((widget) => widget.id), ['extra', 'overview', 'trend', 'breakdown', 'heatmap']);

  const beyond = addDashboardWidget(DEFAULT_GATEWAY_DASHBOARD_LAYOUT, extra, 99);
  assert.deepEqual(beyond.widgets.map((widget) => widget.id), ['overview', 'trend', 'breakdown', 'heatmap', 'extra']);

  extra.title = 'Changed later';
  assert.equal(appended.widgets[4].title, null);
  assert.equal(JSON.stringify(DEFAULT_GATEWAY_DASHBOARD_LAYOUT), before);
});

test('removeDashboardWidget drops the target and leaves the input untouched', () => {
  const before = JSON.stringify(DEFAULT_GATEWAY_DASHBOARD_LAYOUT);
  const removed = removeDashboardWidget(DEFAULT_GATEWAY_DASHBOARD_LAYOUT, 'trend');
  assert.deepEqual(removed.widgets.map((widget) => widget.id), ['overview', 'breakdown', 'heatmap']);
  assert.notEqual(removed.widgets[0], DEFAULT_GATEWAY_DASHBOARD_LAYOUT.widgets[0]);
  assert.equal(JSON.stringify(DEFAULT_GATEWAY_DASHBOARD_LAYOUT), before);

  const missing = removeDashboardWidget(DEFAULT_GATEWAY_DASHBOARD_LAYOUT, 'missing');
  assert.deepEqual(missing, DEFAULT_GATEWAY_DASHBOARD_LAYOUT);
  assert.notEqual(missing, DEFAULT_GATEWAY_DASHBOARD_LAYOUT);
  assert.notEqual(missing.widgets[0], DEFAULT_GATEWAY_DASHBOARD_LAYOUT.widgets[0]);
});

test('toggleDashboardWidgetHidden toggles or sets an explicit hidden flag', () => {
  const before = JSON.stringify(DEFAULT_GATEWAY_DASHBOARD_LAYOUT);

  const toggled = toggleDashboardWidgetHidden(DEFAULT_GATEWAY_DASHBOARD_LAYOUT, 'trend');
  assert.equal(toggled.widgets[1].hidden, true);
  assert.equal(toggled.widgets[0].hidden, false);
  assert.equal(DEFAULT_GATEWAY_DASHBOARD_LAYOUT.widgets[1].hidden, false);

  const toggledBack = toggleDashboardWidgetHidden(toggled, 'trend');
  assert.equal(toggledBack.widgets[1].hidden, false);

  const explicitTrue = toggleDashboardWidgetHidden(DEFAULT_GATEWAY_DASHBOARD_LAYOUT, 'heatmap', true);
  assert.equal(explicitTrue.widgets[3].hidden, true);
  const explicitFalse = toggleDashboardWidgetHidden(explicitTrue, 'heatmap', false);
  assert.equal(explicitFalse.widgets[3].hidden, false);

  const missing = toggleDashboardWidgetHidden(DEFAULT_GATEWAY_DASHBOARD_LAYOUT, 'missing', true);
  assert.deepEqual(missing, DEFAULT_GATEWAY_DASHBOARD_LAYOUT);
  assert.notEqual(missing, DEFAULT_GATEWAY_DASHBOARD_LAYOUT);
  assert.equal(JSON.stringify(DEFAULT_GATEWAY_DASHBOARD_LAYOUT), before);
});

test('updateDashboardWidget applies a partial patch only to the target widget', () => {
  const before = JSON.stringify(DEFAULT_GATEWAY_DASHBOARD_LAYOUT);
  const updated = updateDashboardWidget(DEFAULT_GATEWAY_DASHBOARD_LAYOUT, 'breakdown', {
    title: 'My breakdown',
    topN: 5,
  });
  assert.equal(updated.widgets[2].title, 'My breakdown');
  assert.equal(updated.widgets[2].topN, 5);
  assert.equal(updated.widgets[2].kind, 'breakdown_table');
  assert.equal(updated.widgets[0].title, null);
  assert.notEqual(updated.widgets[2], DEFAULT_GATEWAY_DASHBOARD_LAYOUT.widgets[2]);
  assert.equal(JSON.stringify(DEFAULT_GATEWAY_DASHBOARD_LAYOUT), before);

  const missing = updateDashboardWidget(DEFAULT_GATEWAY_DASHBOARD_LAYOUT, 'missing', { title: 'x' });
  assert.deepEqual(missing, DEFAULT_GATEWAY_DASHBOARD_LAYOUT);
  assert.notEqual(missing, DEFAULT_GATEWAY_DASHBOARD_LAYOUT);
});

test('findDashboardWidget locates by id and returns undefined when missing', () => {
  assert.equal(findDashboardWidget(DEFAULT_GATEWAY_DASHBOARD_LAYOUT, 'heatmap'), DEFAULT_GATEWAY_DASHBOARD_LAYOUT.widgets[3]);
  assert.equal(findDashboardWidget(DEFAULT_GATEWAY_DASHBOARD_LAYOUT, 'missing'), undefined);
});

test('reorderDashboardWidgets moves active to the over position for both directions', () => {
  const before = JSON.stringify(DEFAULT_GATEWAY_DASHBOARD_LAYOUT);

  const movedUp = reorderDashboardWidgets(DEFAULT_GATEWAY_DASHBOARD_LAYOUT, 'heatmap', 'overview');
  assert.deepEqual(movedUp.widgets.map((widget) => widget.id), ['heatmap', 'overview', 'trend', 'breakdown']);

  const movedDown = reorderDashboardWidgets(DEFAULT_GATEWAY_DASHBOARD_LAYOUT, 'trend', 'heatmap');
  assert.deepEqual(movedDown.widgets.map((widget) => widget.id), ['overview', 'breakdown', 'heatmap', 'trend']);

  const same = reorderDashboardWidgets(DEFAULT_GATEWAY_DASHBOARD_LAYOUT, 'trend', 'trend');
  assert.deepEqual(same, DEFAULT_GATEWAY_DASHBOARD_LAYOUT);
  assert.notEqual(same, DEFAULT_GATEWAY_DASHBOARD_LAYOUT);
  assert.notEqual(same.widgets[0], DEFAULT_GATEWAY_DASHBOARD_LAYOUT.widgets[0]);

  const missingActive = reorderDashboardWidgets(DEFAULT_GATEWAY_DASHBOARD_LAYOUT, 'missing', 'trend');
  assert.deepEqual(missingActive, DEFAULT_GATEWAY_DASHBOARD_LAYOUT);
  assert.notEqual(missingActive, DEFAULT_GATEWAY_DASHBOARD_LAYOUT);
  const missingOver = reorderDashboardWidgets(DEFAULT_GATEWAY_DASHBOARD_LAYOUT, 'trend', 'missing');
  assert.deepEqual(missingOver, DEFAULT_GATEWAY_DASHBOARD_LAYOUT);
  assert.equal(JSON.stringify(DEFAULT_GATEWAY_DASHBOARD_LAYOUT), before);
});

test('unknown and plugin widgets are preserved across layout mutations and cloning', () => {
  const pluginWidget = makeWidget({
    id: 'plugin-widget-1',
    kind: 'plugin_widget',
    title: 'Plugin widget',
    pluginId: 'acme',
    widgetId: 'usage-card',
    span: 'half',
  });
  const layout = layoutWith(
    ...DEFAULT_GATEWAY_DASHBOARD_LAYOUT.widgets,
    pluginWidget,
  );
  const clone = cloneGatewayDashboardLayout(layout);
  assert.deepEqual(clone.widgets[4], pluginWidget);
  assert.notEqual(clone.widgets[4], pluginWidget);

  const replaced = replaceDashboardWidget(layout, 'trend', makeWidget({
    id: 'trend',
    kind: 'trend_line',
    source: 'trends',
    metric: 'tokens',
  }));
  assert.deepEqual(replaced.widgets[4], pluginWidget);

  const removed = removeDashboardWidget(layout, 'overview');
  assert.deepEqual(removed.widgets[3], pluginWidget);

  const reordered = reorderDashboardWidgets(layout, 'plugin-widget-1', 'overview');
  assert.equal(reordered.widgets[0].id, 'plugin-widget-1');
  assert.deepEqual(reordered.widgets[0], pluginWidget);

  const visible = resolveVisibleWidgets(layout);
  assert.equal(visible.some((widget) => widget.id === 'plugin-widget-1'), true);
});

test('createDashboardWidgetId avoids every existing id for layouts and widget arrays', () => {
  assert.equal(createDashboardWidgetId('widget', []), 'widget-1');
  assert.equal(createDashboardWidgetId('widget', DEFAULT_GATEWAY_DASHBOARD_LAYOUT), 'widget-1');
  assert.equal(createDashboardWidgetId('  ', []), 'widget-1');
  assert.equal(createDashboardWidgetId('chart', []), 'chart-1');

  const existing = [
    makeWidget({ id: 'widget-1', kind: 'trend_line' }),
    makeWidget({ id: 'widget-2', kind: 'trend_line' }),
  ];
  assert.equal(createDashboardWidgetId('widget', existing), 'widget-3');
  assert.equal(createDashboardWidgetId('widget', layoutWith(...existing)), 'widget-3');
  assert.equal(
    createDashboardWidgetId('widget', layoutWith(makeWidget({ id: 'widget-2', kind: 'trend_line' }))),
    'widget-1',
  );
});
