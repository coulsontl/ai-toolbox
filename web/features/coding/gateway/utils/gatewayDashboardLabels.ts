import type {
  GatewayDashboardReplacesSlot,
  GatewayDashboardWidgetConfig,
  GatewayDashboardWidgetKind,
  GatewayDashboardWidgetMetric,
  GatewayDashboardWidgetSecondaryMetric,
  GatewayDashboardWidgetSource,
  GatewayDashboardWidgetSpan,
  RegisteredPluginGatewayWidget,
  RegisteredPluginPanel,
} from '@/services';
import { getPluginPageTitle } from '../../plugins/utils/pluginFormatters';

type Translate = (key: string) => string;

export interface GatewayDashboardLabelLookup {
  language: string;
  pluginWidgets: RegisteredPluginGatewayWidget[];
  pluginPanels: RegisteredPluginPanel[];
}

/** Localized label for one widget kind. Literal keys keep i18n scanning intact. */
export const getGatewayDashboardKindLabel = (
  t: Translate,
  kind: GatewayDashboardWidgetKind | string,
): string => {
  switch (kind) {
    case 'overview':
      return t('gateway.page.statistics.dashboard.kinds.overview');
    case 'trend_bar':
      return t('gateway.page.statistics.dashboard.kinds.trendBar');
    case 'trend_line':
      return t('gateway.page.statistics.dashboard.kinds.trendLine');
    case 'trend_stacked_tokens':
      return t('gateway.page.statistics.dashboard.kinds.stackedTokens');
    case 'trend_composed':
      return t('gateway.page.statistics.dashboard.kinds.composedTrend');
    case 'dimension_donut':
      return t('gateway.page.statistics.dashboard.kinds.dimensionDonut');
    case 'dimension_rank_bar':
      return t('gateway.page.statistics.dashboard.kinds.dimensionRankBar');
    case 'breakdown_table':
      return t('gateway.page.statistics.dashboard.kinds.breakdownTable');
    case 'activity_heatmap':
      return t('gateway.page.statistics.dashboard.kinds.activityHeatmap');
    case 'channel_quotas':
      return t('gateway.page.statistics.dashboard.kinds.channelQuotas');
    case 'plugin_widget':
      return t('gateway.page.statistics.dashboard.kinds.pluginWidget');
    case 'plugin_panel':
      return t('gateway.page.statistics.dashboard.kinds.pluginPanel');
    default:
      return String(kind);
  }
};

/** Localized label for a widget data source; null/unknown yields an empty string. */
export const getGatewayDashboardSourceLabel = (
  t: Translate,
  source: GatewayDashboardWidgetSource | null | undefined,
): string => {
  switch (source) {
    case 'trends':
      return t('gateway.page.statistics.dashboard.sources.trends');
    case 'providers':
      return t('gateway.page.statistics.dashboard.sources.providers');
    case 'models':
      return t('gateway.page.statistics.dashboard.sources.models');
    case 'projects':
      return t('gateway.page.statistics.dashboard.sources.projects');
    case 'clis':
      return t('gateway.page.statistics.dashboard.sources.clis');
    case 'heatmap_365d':
      return t('gateway.page.statistics.dashboard.sources.heatmap365d');
    case 'channel_quotas':
      return t('gateway.page.statistics.dashboard.sources.channelQuotas');
    default:
      return '';
  }
};

/** Localized label for a widget metric, matching GatewayCustomChartCard's fallback. */
export const getGatewayDashboardMetricLabel = (
  t: Translate,
  metric: GatewayDashboardWidgetMetric | null | undefined,
): string => {
  switch (metric) {
    case 'cost':
      return t('gateway.page.statistics.dashboard.metrics.cost');
    case 'requests':
      return t('gateway.page.statistics.dashboard.metrics.requests');
    case 'cache_hit_rate':
      return t('gateway.page.statistics.dashboard.metrics.cacheHitRate');
    case 'avg_latency_ms':
      return t('gateway.page.statistics.dashboard.metrics.avgLatencyMs');
    case 'success_rate':
      return t('gateway.page.statistics.dashboard.metrics.successRate');
    case 'sessions':
      return t('gateway.page.statistics.dashboard.metrics.sessions');
    case 'tokens':
    default:
      return t('gateway.page.statistics.dashboard.metrics.tokens');
  }
};

/** Localized label for the secondary (line) metric of a composed trend widget. */
export const getGatewayDashboardSecondaryMetricLabel = (
  t: Translate,
  metric: GatewayDashboardWidgetSecondaryMetric | null | undefined,
): string => {
  if (metric === 'requests') {
    return t('gateway.page.statistics.dashboard.metrics.requests');
  }
  return t('gateway.page.statistics.dashboard.metrics.cost');
};

/** Localized label for the widget grid span. */
export const getGatewayDashboardSpanLabel = (
  t: Translate,
  span: GatewayDashboardWidgetSpan,
): string => {
  if (span === 'half') {
    return t('gateway.page.statistics.dashboard.span.half');
  }
  return t('gateway.page.statistics.dashboard.span.full');
};

/** Localized label for a built-in slot a widget may replace. */
export const getGatewayDashboardSlotLabel = (
  t: Translate,
  slot: GatewayDashboardReplacesSlot,
): string => {
  switch (slot) {
    case 'trend':
      return t('gateway.page.statistics.dashboard.slots.trend');
    case 'breakdown':
      return t('gateway.page.statistics.dashboard.slots.breakdown');
    case 'heatmap':
      return t('gateway.page.statistics.dashboard.slots.heatmap');
    case 'overview':
    default:
      return t('gateway.page.statistics.dashboard.slots.overview');
  }
};

/** Localized title for one quick preset; unknown ids return an empty string. */
export const getGatewayDashboardPresetTitle = (
  t: Translate,
  presetId: string,
): string => {
  switch (presetId) {
    case 'overview':
      return t('gateway.page.statistics.dashboard.presets.overview');
    case 'trend_bar':
      return t('gateway.page.statistics.dashboard.presets.trendBar');
    case 'trend_line':
      return t('gateway.page.statistics.dashboard.presets.trendLine');
    case 'stacked_tokens':
      return t('gateway.page.statistics.dashboard.presets.stackedTokens');
    case 'composed_trend':
      return t('gateway.page.statistics.dashboard.presets.composedTrend');
    case 'model_donut':
      return t('gateway.page.statistics.dashboard.presets.modelDonut');
    case 'provider_donut':
      return t('gateway.page.statistics.dashboard.presets.providerDonut');
    case 'top_n_rank':
      return t('gateway.page.statistics.dashboard.presets.topNRank');
    case 'cli_compare':
      return t('gateway.page.statistics.dashboard.presets.cliCompare');
    case 'breakdown_table':
      return t('gateway.page.statistics.dashboard.presets.breakdownTable');
    case 'activity_heatmap':
      return t('gateway.page.statistics.dashboard.presets.activityHeatmap');
    case 'channel_quotas':
      return t('gateway.page.statistics.dashboard.presets.channelQuotas');
    default:
      return '';
  }
};

const findPluginWidget = (
  widget: GatewayDashboardWidgetConfig,
  pluginWidgets: RegisteredPluginGatewayWidget[],
): RegisteredPluginGatewayWidget | undefined => {
  if (!widget.pluginId || !widget.widgetId) {
    return undefined;
  }
  return pluginWidgets.find(
    (entry) => entry.pluginId === widget.pluginId && entry.widgetId === widget.widgetId,
  );
};

const findPluginPanel = (
  widget: GatewayDashboardWidgetConfig,
  pluginPanels: RegisteredPluginPanel[],
): RegisteredPluginPanel | undefined => {
  if (!widget.widgetId) {
    return undefined;
  }
  return pluginPanels.find(
    (entry) =>
      entry.slot === 'usage'
      && entry.panelId === widget.widgetId
      && (!widget.pluginId || entry.pluginId === widget.pluginId),
  );
};

/**
 * Resolve the visible title of a dashboard widget: user override first, then
 * the plugin-provided localized title, then the built-in title keyed by kind
 * and source. Never fabricates fallback text for an unknown plugin selection.
 */
export const resolveGatewayWidgetDisplayTitle = (
  t: Translate,
  widget: GatewayDashboardWidgetConfig,
  lookup: GatewayDashboardLabelLookup,
): string => {
  const customTitle = widget.title?.trim();
  if (customTitle) {
    return customTitle;
  }

  if (widget.kind === 'plugin_widget') {
    const pluginWidget = findPluginWidget(widget, lookup.pluginWidgets);
    if (pluginWidget) {
      return getPluginPageTitle(
        {
          title: pluginWidget.title || pluginWidget.pluginName,
          titles: pluginWidget.titles,
        },
        lookup.language,
      );
    }
    return widget.widgetId
      || widget.pluginId
      || t('gateway.page.statistics.dashboard.kinds.pluginWidget');
  }

  if (widget.kind === 'plugin_panel') {
    const pluginPanel = findPluginPanel(widget, lookup.pluginPanels);
    if (pluginPanel) {
      return getPluginPageTitle(
        {
          title: pluginPanel.title || pluginPanel.pluginName,
          titles: pluginPanel.titles,
        },
        lookup.language,
      );
    }
    return widget.widgetId
      || widget.pluginId
      || t('gateway.page.statistics.dashboard.kinds.pluginPanel');
  }

  switch (widget.kind) {
    case 'overview':
      return t('gateway.page.statistics.dashboard.titles.overview');
    case 'trend_bar':
      return t('gateway.page.statistics.dashboard.titles.trendBar');
    case 'trend_line':
      return t('gateway.page.statistics.dashboard.titles.trendLine');
    case 'trend_stacked_tokens':
      return t('gateway.page.statistics.dashboard.titles.stackedTokens');
    case 'trend_composed':
      return t('gateway.page.statistics.dashboard.titles.composedTrend');
    case 'dimension_donut':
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
    case 'dimension_rank_bar':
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
    case 'breakdown_table':
      return t('gateway.page.statistics.dashboard.titles.breakdownTable');
    case 'activity_heatmap':
      return t('gateway.page.statistics.dashboard.titles.activityHeatmap');
    case 'channel_quotas':
      return t('gateway.page.statistics.dashboard.channelQuotas.title');
    default:
      return getGatewayDashboardKindLabel(t, widget.kind as GatewayDashboardWidgetKind);
  }
};
