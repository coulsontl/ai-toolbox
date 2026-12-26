import React from 'react';
import { Empty, Select } from '@/ui';
import { BarChart3, ChartLine, ChartPie, Layers, TrendingUp } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import {
  Bar,
  BarChart,
  CartesianGrid,
  Cell,
  ComposedChart,
  Legend,
  Line,
  LineChart,
  Pie,
  PieChart,
  ResponsiveContainer,
  Tooltip,
  XAxis,
  YAxis,
} from 'recharts';
import type {
  GatewayModelStats,
  GatewayProjectStats,
  GatewayProviderStats,
  GatewayUsageSummaryByCli,
  GatewayUsageTrendPoint,
} from '@/services';
import { ManagementSegmented } from '../../shared/management';
import {
  buildComposedTrendRows,
  buildDimensionChartRows,
  buildStackedTokenTrendRows,
  type GatewayComposedTrendRow,
  type GatewayDashboardWidgetConfig,
  type GatewayDashboardWidgetKind,
  type GatewayDashboardWidgetMetric,
  type GatewayDashboardWidgetSecondaryMetric,
  type GatewayDimensionChartRow,
  type GatewayDimensionDataSourceData,
  type GatewayStackedTokenTrendRow,
} from '../utils/gatewayDashboard';
import {
  formatCacheHitRate,
  formatCompactInteger,
  formatDuration,
  formatInteger,
} from '../utils/gatewayFormatters';
import {
  buildGatewayTrendBars,
  fillGatewayTrendBuckets,
  formatGatewayCost,
  type GatewayTrendBar,
} from '../utils/gatewayTrends';
import styles from './GatewayCustomChartCard.module.less';

export interface GatewayCustomChartData {
  trends: GatewayUsageTrendPoint[];
  trendStartDate: number;
  trendEndDate: number;
  providerStats: GatewayProviderStats[];
  modelStats: GatewayModelStats[];
  projectStats: GatewayProjectStats[];
  cliStats: GatewayUsageSummaryByCli[];
}

export interface GatewayCustomChartCardProps {
  widget: GatewayDashboardWidgetConfig;
  data: GatewayCustomChartData;
  loading: boolean;
  rangeLabel: string;
  headerActions?: React.ReactNode;
}

type TrendMetric = 'tokens' | 'cost' | 'requests';
type DimensionMetric = GatewayDashboardWidgetMetric;

const TREND_METRICS: readonly TrendMetric[] = ['tokens', 'cost', 'requests'];
const BASE_DIMENSION_METRICS: readonly DimensionMetric[] = [
  'tokens',
  'cost',
  'requests',
  'cache_hit_rate',
  'avg_latency_ms',
  'success_rate',
];
const DIMENSION_METRICS_WITH_SESSIONS: readonly DimensionMetric[] = [
  ...BASE_DIMENSION_METRICS,
  'sessions',
];

const isTrendMetric = (metric: string | null | undefined): metric is TrendMetric =>
  metric === 'tokens' || metric === 'cost' || metric === 'requests';

type DimensionSource = 'providers' | 'models' | 'projects' | 'clis';

const isDimensionSource = (source: string | null | undefined): source is DimensionSource =>
  source === 'providers'
  || source === 'models'
  || source === 'projects'
  || source === 'clis';

const dimensionMetricsForSource = (
  source: string | null | undefined,
): readonly DimensionMetric[] => {
  if (!isDimensionSource(source)) {
    return [];
  }
  return source === 'projects' ? DIMENSION_METRICS_WITH_SESSIONS : BASE_DIMENSION_METRICS;
};

/**
 * Series colors are CSS custom properties declared on `.chartCard` in the
 * module stylesheet, mixing theme tokens so both light and dark surfaces stay
 * readable without hardcoded literals.
 */
const TREND_PRIMARY_COLOR = 'var(--ant-color-primary)';
const TREND_SECONDARY_COLOR = 'var(--gw-chart-secondary)';
const STACKED_SERIES_COLORS = {
  input: 'var(--gw-stacked-input)',
  output: 'var(--gw-stacked-output)',
  cacheRead: 'var(--gw-stacked-cache-read)',
  cacheCreation: 'var(--gw-stacked-cache-creation)',
} as const;
const DIMENSION_COLORS = [
  'var(--gw-dim-1)',
  'var(--gw-dim-2)',
  'var(--gw-dim-3)',
  'var(--gw-dim-4)',
  'var(--gw-dim-5)',
  'var(--gw-dim-6)',
  'var(--gw-dim-7)',
  'var(--gw-dim-8)',
] as const;
const DIMENSION_OTHER_COLOR = 'var(--gw-dim-other)';
const TOOLTIP_WRAPPER_STYLE: React.CSSProperties = {
  background: 'transparent',
  border: 'none',
  padding: 0,
  boxShadow: 'none',
};

const dimensionColor = (index: number, isOther?: boolean): string => {
  if (isOther) {
    return DIMENSION_OTHER_COLOR;
  }
  return DIMENSION_COLORS[index % DIMENSION_COLORS.length];
};

/**
 * Literal `t(...)` branches keep every dashboard label visible to
 * `scripts/i18n-keys.mjs` (same constraint as `gatewayMetricLabel`).
 */
const dashboardMetricLabel = (
  t: (key: string) => string,
  metric: GatewayDashboardWidgetMetric,
): string => {
  if (metric === 'cost') {
    return t('gateway.page.statistics.dashboard.metrics.cost');
  }
  if (metric === 'requests') {
    return t('gateway.page.statistics.dashboard.metrics.requests');
  }
  if (metric === 'cache_hit_rate') {
    return t('gateway.page.statistics.dashboard.metrics.cacheHitRate');
  }
  if (metric === 'avg_latency_ms') {
    return t('gateway.page.statistics.dashboard.metrics.avgLatencyMs');
  }
  if (metric === 'success_rate') {
    return t('gateway.page.statistics.dashboard.metrics.successRate');
  }
  if (metric === 'sessions') {
    return t('gateway.page.statistics.dashboard.metrics.sessions');
  }
  return t('gateway.page.statistics.dashboard.metrics.tokens');
};

const resolveWidgetTitle = (
  t: (key: string) => string,
  widget: Pick<GatewayDashboardWidgetConfig, 'title' | 'kind' | 'source'>,
): string => {
  const customTitle = widget.title?.trim();
  if (customTitle) {
    return customTitle;
  }
  if (widget.kind === 'trend_line') {
    return t('gateway.page.statistics.dashboard.titles.trendLine');
  }
  if (widget.kind === 'trend_stacked_tokens') {
    return t('gateway.page.statistics.dashboard.titles.stackedTokens');
  }
  if (widget.kind === 'trend_composed') {
    return t('gateway.page.statistics.dashboard.titles.composedTrend');
  }
  if (widget.kind === 'dimension_donut') {
    if (widget.source === 'providers') {
      return t('gateway.page.statistics.dashboard.titles.providerDonut');
    }
    if (widget.source === 'models') {
      return t('gateway.page.statistics.dashboard.titles.modelDonut');
    }
    if (widget.source === 'projects') {
      return t('gateway.page.statistics.dashboard.titles.projectDonut');
    }
    if (widget.source === 'clis') {
      return t('gateway.page.statistics.dashboard.titles.cliDonut');
    }
    return t('gateway.page.statistics.dashboard.titles.dimensionDonut');
  }
  if (widget.kind === 'dimension_rank_bar') {
    if (widget.source === 'providers') {
      return t('gateway.page.statistics.dashboard.titles.providerRank');
    }
    if (widget.source === 'models') {
      return t('gateway.page.statistics.dashboard.titles.modelRank');
    }
    if (widget.source === 'projects') {
      return t('gateway.page.statistics.dashboard.titles.projectRank');
    }
    if (widget.source === 'clis') {
      return t('gateway.page.statistics.dashboard.titles.cliCompare');
    }
    return t('gateway.page.statistics.dashboard.titles.dimensionRank');
  }
  return '';
};

const resolveInitialMetric = (
  widget: Pick<GatewayDashboardWidgetConfig, 'kind' | 'source' | 'metric'>,
): GatewayDashboardWidgetMetric => {
  if (widget.kind === 'dimension_donut' || widget.kind === 'dimension_rank_bar') {
    const allowed = dimensionMetricsForSource(widget.source);
    if (widget.metric && allowed.includes(widget.metric)) {
      return widget.metric;
    }
    return 'tokens';
  }
  if (isTrendMetric(widget.metric)) {
    return widget.metric;
  }
  return 'tokens';
};

/** Truncate long axis labels by visual width (CJK glyphs count double). */
const truncateAxisLabel = (label: string, maxUnits = 20): string => {
  let units = 0;
  for (let index = 0; index < label.length; index += 1) {
    const code = label.charCodeAt(index);
    const charUnits = code >= 0x2e80 ? 2 : 1;
    if (units + charUnits > maxUnits) {
      return `${label.slice(0, index)}…`;
    }
    units += charUnits;
  }
  return label;
};

const renderWidgetIcon = (kind: GatewayDashboardWidgetKind) => {
  if (kind === 'trend_line') {
    return <ChartLine className={styles.panelIcon} size={14} aria-hidden="true" />;
  }
  if (kind === 'trend_stacked_tokens') {
    return <Layers className={styles.panelIcon} size={14} aria-hidden="true" />;
  }
  if (kind === 'trend_composed') {
    return <TrendingUp className={styles.panelIcon} size={14} aria-hidden="true" />;
  }
  if (kind === 'dimension_donut') {
    return <ChartPie className={styles.panelIcon} size={14} aria-hidden="true" />;
  }
  if (kind === 'dimension_rank_bar') {
    return <BarChart3 className={styles.panelIcon} size={14} aria-hidden="true" />;
  }
  return null;
};

interface ChartTooltipRow {
  key: string;
  name: string;
  value: string;
  share?: string;
  colorVar?: string;
}

const ChartTooltipCard: React.FC<{
  title: string;
  rows: ChartTooltipRow[];
}> = ({ title, rows }) => (
  <div className={styles.tooltipCard}>
    <p className={styles.tooltipTitle}>{title}</p>
    <div className={styles.tooltipRows}>
      {rows.map((row) => (
        <div className={styles.tooltipRow} key={row.key}>
          {row.colorVar ? (
            <span className={styles.tooltipDot} style={{ backgroundColor: row.colorVar }} />
          ) : null}
          <span className={styles.tooltipName}>{row.name}</span>
          <span className={styles.tooltipValue}>{row.value}</span>
          {row.share ? <span className={styles.tooltipShare}>{row.share}</span> : null}
        </div>
      ))}
    </div>
  </div>
);

const GatewayCustomChartCard: React.FC<GatewayCustomChartCardProps> = ({
  widget,
  data,
  loading,
  rangeLabel,
  headerActions,
}) => {
  const { t, i18n } = useTranslation();
  const initialMetric = React.useMemo(
    () => resolveInitialMetric(widget),
    [widget.kind, widget.source, widget.metric],
  );
  const [selectedMetric, setSelectedMetric] = React.useState<GatewayDashboardWidgetMetric>(initialMetric);

  React.useEffect(() => {
    setSelectedMetric(initialMetric);
  }, [initialMetric, widget.id]);

  const isDimensionWidget = widget.kind === 'dimension_donut' || widget.kind === 'dimension_rank_bar';
  const allowedDimensionMetrics = isDimensionWidget
    ? dimensionMetricsForSource(widget.source)
    : [];
  const fallbackTrendMetric: TrendMetric = isTrendMetric(widget.metric) ? widget.metric : 'tokens';
  // While `allowMetricSwitch` is off the card follows the widget config; while
  // on, the local header control changes only this card's view.
  const effectiveTrendMetric: TrendMetric = widget.allowMetricSwitch && isTrendMetric(selectedMetric)
    ? selectedMetric
    : fallbackTrendMetric;
  const effectiveDimensionMetric: DimensionMetric = widget.allowMetricSwitch
    && allowedDimensionMetrics.includes(selectedMetric)
    ? selectedMetric
    : (widget.metric != null && allowedDimensionMetrics.includes(widget.metric)
      ? widget.metric
      : 'tokens');
  const secondaryMetric: GatewayDashboardWidgetSecondaryMetric = widget.secondaryMetric === 'requests'
    ? 'requests'
    : 'cost';

  const dimensionData = React.useMemo<GatewayDimensionDataSourceData>(() => ({
    providerStats: data.providerStats,
    modelStats: data.modelStats,
    projectStats: data.projectStats,
    cliStats: data.cliStats,
  }), [data.providerStats, data.modelStats, data.projectStats, data.cliStats]);

  const trendLineRows = React.useMemo(() => {
    if (widget.kind !== 'trend_line') {
      return [];
    }
    return fillGatewayTrendBuckets(
      buildGatewayTrendBars(data.trends, effectiveTrendMetric),
      data.trendStartDate,
      data.trendEndDate,
    );
  }, [widget.kind, data.trends, data.trendStartDate, data.trendEndDate, effectiveTrendMetric]);

  const stackedRows = React.useMemo(() => {
    if (widget.kind !== 'trend_stacked_tokens') {
      return [];
    }
    return buildStackedTokenTrendRows(data.trends, data.trendStartDate, data.trendEndDate);
  }, [widget.kind, data.trends, data.trendStartDate, data.trendEndDate]);

  const composedRows = React.useMemo(() => {
    if (widget.kind !== 'trend_composed') {
      return [];
    }
    return buildComposedTrendRows(
      data.trends,
      secondaryMetric,
      data.trendStartDate,
      data.trendEndDate,
    );
  }, [widget.kind, data.trends, data.trendStartDate, data.trendEndDate, secondaryMetric]);

  const dimensionRows = React.useMemo(() => {
    if (widget.kind !== 'dimension_donut' && widget.kind !== 'dimension_rank_bar') {
      return [];
    }
    if (!widget.source) {
      return [];
    }
    const rows = buildDimensionChartRows(
      widget.source,
      effectiveDimensionMetric,
      dimensionData,
      widget.topN,
      t('gateway.page.statistics.dashboard.other'),
      { mode: widget.kind === 'dimension_donut' ? 'donut' : 'rank' },
    );
    // Localize the backend placeholder buckets the same way the statistics
    // tables do, without teaching the pure builder about i18n.
    if (widget.source === 'projects') {
      return rows.map((row) => (
        !row.isOther && row.key === '__unknown__'
          ? { ...row, label: t('gateway.page.statistics.unknownProject') }
          : row
      ));
    }
    if (widget.source === 'models') {
      return rows.map((row) => (
        !row.isOther && row.key === 'unknown'
          ? { ...row, label: t('gateway.page.statistics.modelUnavailable') }
          : row
      ));
    }
    return rows;
  }, [
    widget.kind,
    widget.source,
    widget.topN,
    effectiveDimensionMetric,
    dimensionData,
    t,
  ]);

  const trendLabelByKey = React.useMemo(() => {
    if (widget.kind === 'trend_line') {
      return new Map(trendLineRows.map((row) => [row.key, row.label]));
    }
    if (widget.kind === 'trend_stacked_tokens') {
      return new Map(stackedRows.map((row) => [row.key, row.label]));
    }
    if (widget.kind === 'trend_composed') {
      return new Map(composedRows.map((row) => [row.key, row.label]));
    }
    return new Map<string, string>();
  }, [widget.kind, trendLineRows, stackedRows, composedRows]);

  const supportedKind = widget.kind === 'trend_line'
    || widget.kind === 'trend_stacked_tokens'
    || widget.kind === 'trend_composed'
    || widget.kind === 'dimension_donut'
    || widget.kind === 'dimension_rank_bar';
  if (!supportedKind) {
    return null;
  }

  const formatMetricCompact = (metric: GatewayDashboardWidgetMetric, value: number): string => {
    if (metric === 'cost') {
      return formatGatewayCost(value);
    }
    if (metric === 'cache_hit_rate') {
      return formatCacheHitRate(value);
    }
    if (metric === 'avg_latency_ms') {
      return formatDuration(value);
    }
    if (metric === 'success_rate') {
      return `${value.toFixed(1)}%`;
    }
    return formatCompactInteger(value, i18n.language);
  };

  const formatMetricTooltip = (metric: GatewayDashboardWidgetMetric, value: number): string => {
    if (metric === 'cost') {
      return formatGatewayCost(value);
    }
    if (metric === 'requests' || metric === 'sessions') {
      return formatInteger(value);
    }
    if (metric === 'cache_hit_rate') {
      return formatCacheHitRate(value);
    }
    if (metric === 'avg_latency_ms') {
      return formatDuration(value);
    }
    if (metric === 'success_rate') {
      return `${value.toFixed(1)}%`;
    }
    return t('gateway.page.statistics.metrics.tokenValue', {
      exact: formatInteger(value),
      compact: formatCompactInteger(value, i18n.language),
    });
  };

  const title = resolveWidgetTitle(t, widget);
  const emptyDescription = loading
    ? t('common.loading')
    : t('gateway.page.statistics.empty');
  const renderEmpty = () => (
    <Empty image={Empty.PRESENTED_IMAGE_SIMPLE} description={emptyDescription} />
  );

  const trendAxisTickFormatter = (value: unknown): string =>
    trendLabelByKey.get(String(value)) ?? String(value);
  const xAxis = (
    <XAxis
      dataKey="key"
      axisLine={false}
      tickLine={false}
      tick={{ fill: 'var(--color-text-tertiary)', fontSize: 11 }}
      tickMargin={6}
      minTickGap={12}
      tickFormatter={trendAxisTickFormatter}
    />
  );
  const trendTooltipWrapperStyle = TOOLTIP_WRAPPER_STYLE;

  let body: React.ReactNode = null;
  let chartBodyStyle: React.CSSProperties | undefined;

  if (widget.kind === 'trend_line') {
    if (!data.trends.length || !trendLineRows.length) {
      body = renderEmpty();
    } else {
      body = (
        <ResponsiveContainer width="100%" height="100%">
          <LineChart data={trendLineRows} margin={{ top: 6, right: 8, left: 0, bottom: 0 }}>
            <CartesianGrid stroke="var(--color-border)" strokeDasharray="4 4" vertical={false} />
            {xAxis}
            <YAxis
              width={52}
              axisLine={false}
              tickLine={false}
              tick={{ fill: 'var(--color-text-tertiary)', fontSize: 11 }}
              tickCount={3}
              tickFormatter={(value) => formatMetricCompact(effectiveTrendMetric, Number(value))}
            />
            <Tooltip
              contentStyle={trendTooltipWrapperStyle}
              cursor={{ stroke: 'var(--color-border-secondary)' }}
              content={(props) => {
                if (!props.active || !props.payload?.length) {
                  return null;
                }
                const row = props.payload[0]?.payload as GatewayTrendBar | undefined;
                if (!row) {
                  return null;
                }
                return (
                  <ChartTooltipCard
                    title={row.label}
                    rows={[{
                      key: 'value',
                      name: dashboardMetricLabel(t, effectiveTrendMetric),
                      value: formatMetricTooltip(effectiveTrendMetric, row.value),
                      colorVar: TREND_PRIMARY_COLOR,
                    }]}
                  />
                );
              }}
            />
            <Line
              type="monotone"
              dataKey="value"
              name={dashboardMetricLabel(t, effectiveTrendMetric)}
              stroke={TREND_PRIMARY_COLOR}
              strokeWidth={2}
              dot={false}
              activeDot={{
                r: 4,
                fill: TREND_PRIMARY_COLOR,
                stroke: 'var(--color-bg-container)',
                strokeWidth: 2,
              }}
              isAnimationActive={false}
            />
          </LineChart>
        </ResponsiveContainer>
      );
    }
  } else if (widget.kind === 'trend_stacked_tokens') {
    if (!data.trends.length || !stackedRows.length) {
      body = renderEmpty();
    } else {
      body = (
        <ResponsiveContainer width="100%" height="100%">
          <BarChart data={stackedRows} margin={{ top: 6, right: 8, left: 0, bottom: 0 }}>
            <CartesianGrid stroke="var(--color-border)" strokeDasharray="4 4" vertical={false} />
            {xAxis}
            <YAxis
              width={52}
              axisLine={false}
              tickLine={false}
              tick={{ fill: 'var(--color-text-tertiary)', fontSize: 11 }}
              tickCount={3}
              tickFormatter={(value) => formatCompactInteger(Number(value), i18n.language)}
            />
            <Tooltip
              contentStyle={trendTooltipWrapperStyle}
              cursor={{ fill: 'var(--color-bg-hover)' }}
              content={(props) => {
                if (!props.active || !props.payload?.length) {
                  return null;
                }
                const row = props.payload[0]?.payload as GatewayStackedTokenTrendRow | undefined;
                if (!row) {
                  return null;
                }
                return (
                  <ChartTooltipCard
                    title={row.label}
                    rows={[
                      {
                        key: 'input',
                        name: t('gateway.page.statistics.dashboard.series.input'),
                        value: formatMetricTooltip('tokens', row.input),
                        colorVar: STACKED_SERIES_COLORS.input,
                      },
                      {
                        key: 'output',
                        name: t('gateway.page.statistics.dashboard.series.output'),
                        value: formatMetricTooltip('tokens', row.output),
                        colorVar: STACKED_SERIES_COLORS.output,
                      },
                      {
                        key: 'cacheRead',
                        name: t('gateway.page.statistics.dashboard.series.cacheRead'),
                        value: formatMetricTooltip('tokens', row.cacheRead),
                        colorVar: STACKED_SERIES_COLORS.cacheRead,
                      },
                      {
                        key: 'cacheCreation',
                        name: t('gateway.page.statistics.dashboard.series.cacheCreation'),
                        value: formatMetricTooltip('tokens', row.cacheCreation),
                        colorVar: STACKED_SERIES_COLORS.cacheCreation,
                      },
                    ]}
                  />
                );
              }}
            />
            <Legend
              wrapperStyle={{ color: 'var(--color-text-secondary)', fontSize: 11 }}
              iconType="square"
              iconSize={8}
              formatter={(value) => <span className={styles.chartLegendText}>{value}</span>}
            />
            <Bar
              dataKey="input"
              stackId="tokens"
              name={t('gateway.page.statistics.dashboard.series.input')}
              fill={STACKED_SERIES_COLORS.input}
              maxBarSize={36}
              isAnimationActive={false}
            />
            <Bar
              dataKey="output"
              stackId="tokens"
              name={t('gateway.page.statistics.dashboard.series.output')}
              fill={STACKED_SERIES_COLORS.output}
              maxBarSize={36}
              isAnimationActive={false}
            />
            <Bar
              dataKey="cacheRead"
              stackId="tokens"
              name={t('gateway.page.statistics.dashboard.series.cacheRead')}
              fill={STACKED_SERIES_COLORS.cacheRead}
              maxBarSize={36}
              isAnimationActive={false}
            />
            <Bar
              dataKey="cacheCreation"
              stackId="tokens"
              name={t('gateway.page.statistics.dashboard.series.cacheCreation')}
              fill={STACKED_SERIES_COLORS.cacheCreation}
              radius={[3, 3, 0, 0]}
              maxBarSize={36}
              isAnimationActive={false}
            />
          </BarChart>
        </ResponsiveContainer>
      );
    }
  } else if (widget.kind === 'trend_composed') {
    if (!data.trends.length || !composedRows.length) {
      body = renderEmpty();
    } else {
      body = (
        <ResponsiveContainer width="100%" height="100%">
          <ComposedChart data={composedRows} margin={{ top: 6, right: 4, left: 0, bottom: 0 }}>
            <CartesianGrid stroke="var(--color-border)" strokeDasharray="4 4" vertical={false} />
            {xAxis}
            <YAxis
              yAxisId="primary"
              width={48}
              axisLine={false}
              tickLine={false}
              tick={{ fill: 'var(--color-text-tertiary)', fontSize: 11 }}
              tickCount={3}
              tickFormatter={(value) => formatMetricCompact(effectiveTrendMetric, Number(value))}
            />
            <YAxis
              yAxisId="secondary"
              orientation="right"
              width={48}
              axisLine={false}
              tickLine={false}
              tick={{ fill: 'var(--color-text-tertiary)', fontSize: 11 }}
              tickCount={3}
              tickFormatter={(value) => formatMetricCompact(secondaryMetric, Number(value))}
            />
            <Tooltip
              contentStyle={trendTooltipWrapperStyle}
              cursor={{ fill: 'var(--color-bg-hover)' }}
              content={(props) => {
                if (!props.active || !props.payload?.length) {
                  return null;
                }
                const row = props.payload[0]?.payload as GatewayComposedTrendRow | undefined;
                if (!row) {
                  return null;
                }
                const primaryValue = effectiveTrendMetric === 'tokens'
                  ? row.tokens
                  : effectiveTrendMetric === 'cost'
                    ? row.cost
                    : row.requests;
                const secondaryValue = secondaryMetric === 'cost' ? row.cost : row.requests;
                return (
                  <ChartTooltipCard
                    title={row.label}
                    rows={[
                      {
                        key: 'primary',
                        name: dashboardMetricLabel(t, effectiveTrendMetric),
                        value: formatMetricTooltip(effectiveTrendMetric, primaryValue),
                        colorVar: TREND_PRIMARY_COLOR,
                      },
                      {
                        key: 'secondary',
                        name: dashboardMetricLabel(t, secondaryMetric),
                        value: formatMetricTooltip(secondaryMetric, secondaryValue),
                        colorVar: TREND_SECONDARY_COLOR,
                      },
                    ]}
                  />
                );
              }}
            />
            <Legend
              wrapperStyle={{ color: 'var(--color-text-secondary)', fontSize: 11 }}
              iconType="circle"
              iconSize={8}
              formatter={(value) => <span className={styles.chartLegendText}>{value}</span>}
            />
            <Bar
              yAxisId="primary"
              dataKey={effectiveTrendMetric}
              name={dashboardMetricLabel(t, effectiveTrendMetric)}
              fill={TREND_PRIMARY_COLOR}
              radius={[3, 3, 0, 0]}
              maxBarSize={32}
              isAnimationActive={false}
            />
            <Line
              yAxisId="secondary"
              type="monotone"
              dataKey="secondary"
              name={dashboardMetricLabel(t, secondaryMetric)}
              stroke={TREND_SECONDARY_COLOR}
              strokeWidth={2}
              dot={false}
              activeDot={{
                r: 4,
                fill: TREND_SECONDARY_COLOR,
                stroke: 'var(--color-bg-container)',
                strokeWidth: 2,
              }}
              isAnimationActive={false}
            />
          </ComposedChart>
        </ResponsiveContainer>
      );
    }
  } else if (widget.kind === 'dimension_donut') {
    if (!dimensionRows.length) {
      body = renderEmpty();
    } else {
      body = (
        <div className={styles.donutLayout}>
          <div className={styles.donutChart}>
            <ResponsiveContainer width="100%" height="100%">
              <PieChart>
                <Pie
                  data={dimensionRows}
                  dataKey="value"
                  nameKey="label"
                  innerRadius="58%"
                  outerRadius="82%"
                  paddingAngle={2}
                  stroke="var(--color-bg-container)"
                  strokeWidth={1}
                  isAnimationActive={false}
                >
                  {dimensionRows.map((row, index) => (
                    <Cell key={row.key} fill={dimensionColor(index, row.isOther)} />
                  ))}
                </Pie>
                <Tooltip
                  contentStyle={trendTooltipWrapperStyle}
                  content={(props) => {
                    if (!props.active || !props.payload?.length) {
                      return null;
                    }
                    const row = props.payload[0]?.payload as GatewayDimensionChartRow | undefined;
                    if (!row) {
                      return null;
                    }
                    return (
                      <ChartTooltipCard
                        title={row.label}
                        rows={[{
                          key: 'value',
                          name: dashboardMetricLabel(t, effectiveDimensionMetric),
                          value: formatMetricTooltip(effectiveDimensionMetric, row.value),
                          share: `${(row.share * 100).toFixed(1)}%`,
                        }]}
                      />
                    );
                  }}
                />
              </PieChart>
            </ResponsiveContainer>
          </div>
          <div className={styles.donutLegend}>
            {dimensionRows.map((row, index) => (
              <div className={styles.legendItem} key={row.key}>
                <span
                  className={styles.legendDot}
                  style={{ backgroundColor: dimensionColor(index, row.isOther) }}
                />
                <span className={styles.legendLabel} title={row.label}>{row.label}</span>
                <span className={styles.legendValue}>
                  {formatMetricCompact(effectiveDimensionMetric, row.value)}
                </span>
              </div>
            ))}
          </div>
        </div>
      );
    }
  } else if (widget.kind === 'dimension_rank_bar') {
    if (!dimensionRows.length) {
      body = renderEmpty();
    } else {
      const rankChartHeight = Math.min(480, Math.max(220, dimensionRows.length * 32 + 48));
      chartBodyStyle = { height: `${rankChartHeight}px` };
      body = (
        <ResponsiveContainer width="100%" height="100%">
          <BarChart
            layout="vertical"
            data={dimensionRows}
            margin={{ top: 4, right: 16, left: 0, bottom: 0 }}
          >
            <CartesianGrid stroke="var(--color-border)" strokeDasharray="4 4" horizontal={false} />
            <XAxis
              type="number"
              axisLine={false}
              tickLine={false}
              tick={{ fill: 'var(--color-text-tertiary)', fontSize: 11 }}
              tickCount={4}
              tickFormatter={(value) => formatMetricCompact(effectiveDimensionMetric, Number(value))}
            />
            <YAxis
              type="category"
              dataKey="label"
              width={148}
              axisLine={false}
              tickLine={false}
              tickMargin={8}
              tick={{ fill: 'var(--color-text-secondary)', fontSize: 11 }}
              tickFormatter={(value) => truncateAxisLabel(String(value), 16)}
            />
            <Tooltip
              contentStyle={trendTooltipWrapperStyle}
              cursor={{ fill: 'var(--color-bg-hover)' }}
              content={(props) => {
                if (!props.active || !props.payload?.length) {
                  return null;
                }
                const row = props.payload[0]?.payload as GatewayDimensionChartRow | undefined;
                if (!row) {
                  return null;
                }
                return (
                  <ChartTooltipCard
                    title={row.label}
                    rows={[{
                      key: 'value',
                      name: dashboardMetricLabel(t, effectiveDimensionMetric),
                      value: formatMetricTooltip(effectiveDimensionMetric, row.value),
                      share: `${(row.share * 100).toFixed(1)}%`,
                    }]}
                  />
                );
              }}
            />
            <Bar
              dataKey="value"
              fill={TREND_PRIMARY_COLOR}
              radius={[0, 3, 3, 0]}
              maxBarSize={22}
              isAnimationActive={false}
            />
          </BarChart>
        </ResponsiveContainer>
      );
    }
  }

  const showTrendSwitch = widget.allowMetricSwitch
    && (widget.kind === 'trend_line' || widget.kind === 'trend_composed');
  const showDimensionSwitch = widget.allowMetricSwitch && allowedDimensionMetrics.length > 0;

  return (
    <section className={styles.chartCard}>
      <div className={styles.panelHeader}>
        <div className={styles.panelHeading}>
          {renderWidgetIcon(widget.kind)}
          <span className={styles.panelTitleText} title={title}>{title}</span>
          {rangeLabel ? <span className={styles.panelSubtitle}>{rangeLabel}</span> : null}
        </div>
        <div className={styles.panelControls}>
          {showTrendSwitch ? (
            <ManagementSegmented<GatewayDashboardWidgetMetric>
              value={effectiveTrendMetric}
              options={TREND_METRICS.map((value) => ({
                value,
                label: dashboardMetricLabel(t, value),
              }))}
              onChange={setSelectedMetric}
              ariaLabel={t('gateway.page.statistics.metrics.trendLabel')}
            />
          ) : null}
          {showDimensionSwitch ? (
            <Select<GatewayDashboardWidgetMetric>
              size="small"
              className={styles.metricSelect}
              popupMatchSelectWidth={false}
              value={effectiveDimensionMetric}
              options={allowedDimensionMetrics.map((value) => ({
                value,
                label: dashboardMetricLabel(t, value),
              }))}
              onChange={setSelectedMetric}
              aria-label={t('gateway.page.statistics.metrics.label')}
            />
          ) : null}
          {headerActions ? <div className={styles.headerActions}>{headerActions}</div> : null}
        </div>
      </div>
      <div className={styles.chartBody} style={chartBodyStyle}>
        {body}
      </div>
    </section>
  );
};

export default GatewayCustomChartCard;
