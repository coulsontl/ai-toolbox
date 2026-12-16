import React from 'react';
import { Button, Empty, Input, InputNumber, Modal, Select, Switch, Table } from 'antd';
import type { ColumnsType } from 'antd/es/table';
import { Save } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import InlineNotice from '@/components/common/InlineNotice';
import type {
  GatewayDashboardLayout,
  GatewayDashboardReplacesSlot,
  GatewayDashboardWidgetConfig,
  GatewayDashboardWidgetKind,
  GatewayDashboardWidgetMetric,
  GatewayDashboardWidgetSource,
  GatewayDashboardWidgetSpan,
  GatewayModelStats,
  GatewayProjectStats,
  GatewayProviderStats,
  GatewayUsageSummary,
  GatewayUsageSummaryByCli,
  GatewayUsageTrendPoint,
  RegisteredPluginGatewayWidget,
  RegisteredPluginPanel,
} from '@/services';
import { formatPluginError, getPluginPageTitle } from '../../plugins/utils/pluginFormatters';
import { ManagementSegmented } from '../../shared/management';
import {
  GATEWAY_WIDGET_PRESETS,
  createDashboardWidgetId,
  type GatewayWidgetPreset,
} from '../utils/gatewayDashboard';
import {
  getGatewayDashboardKindLabel,
  getGatewayDashboardMetricLabel,
  getGatewayDashboardPresetTitle,
  getGatewayDashboardSecondaryMetricLabel,
  getGatewayDashboardSourceLabel,
  getGatewayDashboardSpanLabel,
} from '../utils/gatewayDashboardLabels';
import {
  formatCompactInteger,
  formatInteger,
  formatUsd,
  gatewayProjectName,
} from '../utils/gatewayFormatters';
import type { GatewayUsageMetric } from '../utils/gatewayTrends';
import GatewayActivityHeatmap from './GatewayActivityHeatmap';
import GatewayChannelQuotasCard from './GatewayChannelQuotasCard';
import GatewayCustomChartCard, { type GatewayCustomChartData } from './GatewayCustomChartCard';
import GatewayUsageOverview from './GatewayUsageOverview';
import GatewayUsageTrendChart from './GatewayUsageTrendChart';
import styles from './GatewayWidgetEditorModal.module.less';

export type GatewayWidgetEditorMode = 'add' | 'edit' | 'replace';

export interface GatewayWidgetEditorPreviewData {
  trends: GatewayUsageTrendPoint[];
  trendStartDate: number;
  trendEndDate: number;
  providerStats: GatewayProviderStats[];
  modelStats: GatewayModelStats[];
  projectStats: GatewayProjectStats[];
  cliStats: GatewayUsageSummaryByCli[];
  summary: GatewayUsageSummary | null;
  requestsPerMinute: number | null;
  heatmapTrends: GatewayUsageTrendPoint[];
}

export interface GatewayWidgetEditorModalProps {
  open: boolean;
  mode: GatewayWidgetEditorMode;
  initialWidget: GatewayDashboardWidgetConfig | null;
  replaceSlot: GatewayDashboardReplacesSlot | null;
  layout: GatewayDashboardLayout;
  pluginWidgets: RegisteredPluginGatewayWidget[];
  pluginPanels: RegisteredPluginPanel[];
  previewData: GatewayWidgetEditorPreviewData;
  previewLoading: boolean;
  rangeLabel: string;
  onSave: (widget: GatewayDashboardWidgetConfig) => Promise<boolean> | boolean | void;
  onCancel: () => void;
}

type DimensionSource = 'providers' | 'models' | 'projects' | 'clis';
type TrendMetric = 'tokens' | 'cost' | 'requests';

const ALL_DASHBOARD_KINDS: readonly GatewayDashboardWidgetKind[] = [
  'overview',
  'trend_bar',
  'trend_line',
  'trend_stacked_tokens',
  'trend_composed',
  'dimension_donut',
  'dimension_rank_bar',
  'breakdown_table',
  'activity_heatmap',
  'channel_quotas',
  'plugin_widget',
  'plugin_panel',
];

const TREND_WIDGET_KINDS: readonly GatewayDashboardWidgetKind[] = [
  'trend_bar',
  'trend_line',
  'trend_composed',
];

const CUSTOM_CHART_KINDS: readonly GatewayDashboardWidgetKind[] = [
  'trend_line',
  'trend_stacked_tokens',
  'trend_composed',
  'dimension_donut',
  'dimension_rank_bar',
];

const TREND_METRICS: readonly GatewayDashboardWidgetMetric[] = ['tokens', 'cost', 'requests'];

const BASE_DIMENSION_METRICS: readonly GatewayDashboardWidgetMetric[] = [
  'tokens',
  'cost',
  'requests',
  'cache_hit_rate',
  'avg_latency_ms',
  'success_rate',
];

const DIMENSION_METRICS_WITH_SESSIONS: readonly GatewayDashboardWidgetMetric[] = [
  ...BASE_DIMENSION_METRICS,
  'sessions',
];

const DIMENSION_SOURCES: readonly DimensionSource[] = ['providers', 'models', 'projects', 'clis'];

const SECONDARY_METRICS: readonly ('cost' | 'requests')[] = ['cost', 'requests'];

const MAX_TITLE_LENGTH = 80;

const isPluginKind = (kind: GatewayDashboardWidgetKind): boolean =>
  kind === 'plugin_widget' || kind === 'plugin_panel';

const isDimensionKind = (kind: GatewayDashboardWidgetKind): boolean =>
  kind === 'dimension_donut' || kind === 'dimension_rank_bar';

const isTrendMetric = (metric: string | null | undefined): metric is TrendMetric =>
  metric === 'tokens' || metric === 'cost' || metric === 'requests';

const isDimensionSource = (
  source: GatewayDashboardWidgetSource | null | undefined,
): source is DimensionSource =>
  source === 'providers'
  || source === 'models'
  || source === 'projects'
  || source === 'clis';

const dimensionMetricsForSource = (
  source: GatewayDashboardWidgetSource | null | undefined,
): readonly GatewayDashboardWidgetMetric[] => {
  if (!isDimensionSource(source)) {
    return [];
  }
  return source === 'projects' ? DIMENSION_METRICS_WITH_SESSIONS : BASE_DIMENSION_METRICS;
};

const supportsMetricSwitch = (kind: GatewayDashboardWidgetKind): boolean =>
  kind === 'trend_bar'
  || kind === 'trend_line'
  || kind === 'trend_composed'
  || kind === 'dimension_donut'
  || kind === 'dimension_rank_bar'
  || kind === 'activity_heatmap';

const isValidDimensionTopN = (value: number | null | undefined): value is number =>
  typeof value === 'number' && Number.isFinite(value) && value >= 3 && value <= 20;

const normalizeDimensionTopNForSave = (value: number | null | undefined): number => {
  if (typeof value === 'number' && Number.isFinite(value)) {
    return Math.min(20, Math.max(3, Math.round(value)));
  }
  return 8;
};

interface KindFields {
  source: GatewayDashboardWidgetSource | null;
  metric: GatewayDashboardWidgetMetric | null;
  secondaryMetric: 'cost' | 'requests' | null;
  topN: number | null;
  allowMetricSwitch: boolean;
  pluginId: string | null;
  widgetId: string | null;
  height: number | null;
}

/**
 * Kind-specific field defaults applied when the user switches widget kind.
 * Span, title, hidden, replacesSlot and id stay untouched by the caller.
 */
const resolveKindFields = (
  kind: GatewayDashboardWidgetKind,
  previous: Pick<GatewayDashboardWidgetConfig, 'source' | 'metric' | 'secondaryMetric' | 'topN'>,
): KindFields => {
  switch (kind) {
    case 'overview':
      return {
        source: null,
        metric: null,
        secondaryMetric: null,
        topN: null,
        allowMetricSwitch: true,
        pluginId: null,
        widgetId: null,
        height: null,
      };
    case 'trend_bar':
    case 'trend_line':
      return {
        source: 'trends',
        metric: 'tokens',
        secondaryMetric: null,
        topN: null,
        allowMetricSwitch: true,
        pluginId: null,
        widgetId: null,
        height: null,
      };
    case 'trend_stacked_tokens':
      return {
        source: 'trends',
        metric: 'tokens',
        secondaryMetric: null,
        topN: null,
        allowMetricSwitch: false,
        pluginId: null,
        widgetId: null,
        height: null,
      };
    case 'trend_composed':
      return {
        source: 'trends',
        metric: 'tokens',
        secondaryMetric: 'cost',
        topN: null,
        allowMetricSwitch: true,
        pluginId: null,
        widgetId: null,
        height: null,
      };
    case 'dimension_donut':
    case 'dimension_rank_bar': {
      const source: DimensionSource = isDimensionSource(previous.source) ? previous.source : 'models';
      const allowed = dimensionMetricsForSource(source);
      const metric = previous.metric && allowed.includes(previous.metric) ? previous.metric : 'tokens';
      const topN = isValidDimensionTopN(previous.topN) ? Math.round(previous.topN) : 8;
      return {
        source,
        metric,
        secondaryMetric: null,
        topN,
        allowMetricSwitch: true,
        pluginId: null,
        widgetId: null,
        height: null,
      };
    }
    case 'breakdown_table':
      return {
        source: null,
        metric: null,
        secondaryMetric: null,
        topN: null,
        allowMetricSwitch: false,
        pluginId: null,
        widgetId: null,
        height: null,
      };
    case 'activity_heatmap':
      return {
        source: 'heatmap_365d',
        metric: isTrendMetric(previous.metric) ? previous.metric : 'tokens',
        secondaryMetric: null,
        topN: null,
        allowMetricSwitch: true,
        pluginId: null,
        widgetId: null,
        height: null,
      };
    case 'channel_quotas':
      return {
        source: 'channel_quotas',
        metric: null,
        secondaryMetric: null,
        topN: null,
        allowMetricSwitch: false,
        pluginId: null,
        widgetId: null,
        height: null,
      };
    case 'plugin_widget':
    case 'plugin_panel':
    default:
      return {
        source: null,
        metric: null,
        secondaryMetric: null,
        topN: null,
        allowMetricSwitch: false,
        pluginId: null,
        widgetId: null,
        height: null,
      };
  }
};

const createPresetDraft = (): GatewayDashboardWidgetConfig => {
  const preset = GATEWAY_WIDGET_PRESETS.find((item) => item.id === 'overview') ?? {
    id: 'overview',
    kind: 'overview',
    source: null,
    metric: null,
    secondaryMetric: null,
    span: 'full',
    topN: null,
    allowMetricSwitch: true,
  } satisfies GatewayWidgetPreset;
  return {
    id: '',
    title: null,
    kind: preset.kind,
    source: preset.source,
    metric: preset.metric,
    secondaryMetric: preset.secondaryMetric,
    span: preset.span,
    topN: preset.topN,
    height: null,
    allowMetricSwitch: preset.allowMetricSwitch,
    hidden: false,
    replacesSlot: null,
    pluginId: null,
    widgetId: null,
  };
};

const createInitialDraft = (
  mode: GatewayWidgetEditorMode,
  initialWidget: GatewayDashboardWidgetConfig | null,
  replaceSlot: GatewayDashboardReplacesSlot | null,
): GatewayDashboardWidgetConfig => {
  if (mode !== 'add' && initialWidget) {
    return {
      ...initialWidget,
      id: initialWidget.id,
      title: initialWidget.title ?? null,
      source: initialWidget.source ?? null,
      metric: initialWidget.metric ?? null,
      secondaryMetric: initialWidget.secondaryMetric ?? null,
      span: initialWidget.span === 'half' ? 'half' : 'full',
      topN: initialWidget.topN ?? null,
      height: initialWidget.height ?? null,
      allowMetricSwitch: initialWidget.allowMetricSwitch ?? true,
      hidden: initialWidget.hidden ?? false,
      replacesSlot: mode === 'replace'
        ? (replaceSlot ?? initialWidget.replacesSlot ?? null)
        : (initialWidget.replacesSlot ?? null),
      pluginId: initialWidget.pluginId ?? null,
      widgetId: initialWidget.widgetId ?? null,
    };
  }
  return createPresetDraft();
};

const buildSavedWidget = (
  draft: GatewayDashboardWidgetConfig,
  mode: GatewayWidgetEditorMode,
  layout: GatewayDashboardLayout,
  initialWidget: GatewayDashboardWidgetConfig | null,
  replaceSlot: GatewayDashboardReplacesSlot | null,
): GatewayDashboardWidgetConfig => {
  const trimmedTitle = (draft.title ?? '').trim();
  const id = mode === 'add'
    ? createDashboardWidgetId('widget', layout)
    : (draft.id || initialWidget?.id || createDashboardWidgetId('widget', layout));
  const base: Pick<
    GatewayDashboardWidgetConfig,
    'id' | 'title' | 'span' | 'hidden' | 'replacesSlot'
  > = {
    id,
    title: trimmedTitle || null,
    span: draft.span === 'half' ? 'half' : 'full',
    hidden: draft.hidden ?? false,
    replacesSlot: mode === 'replace'
      ? (replaceSlot ?? initialWidget?.replacesSlot ?? null)
      : mode === 'edit'
        ? (initialWidget?.replacesSlot ?? null)
        : null,
  };

  switch (draft.kind) {
    case 'overview':
      return {
        ...base,
        kind: 'overview',
        source: null,
        metric: null,
        secondaryMetric: null,
        topN: null,
        height: null,
        allowMetricSwitch: true,
        pluginId: null,
        widgetId: null,
      };
    case 'trend_bar':
    case 'trend_line':
      return {
        ...base,
        kind: draft.kind,
        source: 'trends',
        metric: isTrendMetric(draft.metric) ? draft.metric : 'tokens',
        secondaryMetric: null,
        topN: null,
        height: null,
        allowMetricSwitch: Boolean(draft.allowMetricSwitch),
        pluginId: null,
        widgetId: null,
      };
    case 'trend_stacked_tokens':
      return {
        ...base,
        kind: 'trend_stacked_tokens',
        source: 'trends',
        metric: isTrendMetric(draft.metric) ? draft.metric : 'tokens',
        secondaryMetric: null,
        topN: null,
        height: null,
        allowMetricSwitch: false,
        pluginId: null,
        widgetId: null,
      };
    case 'trend_composed':
      return {
        ...base,
        kind: 'trend_composed',
        source: 'trends',
        metric: isTrendMetric(draft.metric) ? draft.metric : 'tokens',
        secondaryMetric: draft.secondaryMetric === 'requests' ? 'requests' : 'cost',
        topN: null,
        height: null,
        allowMetricSwitch: Boolean(draft.allowMetricSwitch),
        pluginId: null,
        widgetId: null,
      };
    case 'dimension_donut':
    case 'dimension_rank_bar': {
      const source: DimensionSource = isDimensionSource(draft.source) ? draft.source : 'models';
      const allowed = dimensionMetricsForSource(source);
      const metric = draft.metric && allowed.includes(draft.metric) ? draft.metric : 'tokens';
      return {
        ...base,
        kind: draft.kind,
        source,
        metric,
        secondaryMetric: null,
        topN: normalizeDimensionTopNForSave(draft.topN),
        height: null,
        allowMetricSwitch: Boolean(draft.allowMetricSwitch),
        pluginId: null,
        widgetId: null,
      };
    }
    case 'breakdown_table':
      return {
        ...base,
        kind: 'breakdown_table',
        source: null,
        metric: null,
        secondaryMetric: null,
        topN: null,
        height: null,
        allowMetricSwitch: false,
        pluginId: null,
        widgetId: null,
      };
    case 'activity_heatmap':
      return {
        ...base,
        kind: 'activity_heatmap',
        source: 'heatmap_365d',
        metric: isTrendMetric(draft.metric) ? draft.metric : 'tokens',
        secondaryMetric: null,
        topN: null,
        height: null,
        allowMetricSwitch: Boolean(draft.allowMetricSwitch),
        pluginId: null,
        widgetId: null,
      };
    case 'channel_quotas':
      return {
        ...base,
        kind: 'channel_quotas',
        source: 'channel_quotas',
        metric: null,
        secondaryMetric: null,
        topN: null,
        height: null,
        allowMetricSwitch: false,
        pluginId: null,
        widgetId: null,
      };
    case 'plugin_widget':
    case 'plugin_panel': {
      const keepsInitialPluginHeight = Boolean(
        initialWidget
        && initialWidget.kind === draft.kind
        && initialWidget.pluginId === draft.pluginId
        && initialWidget.widgetId === draft.widgetId,
      );
      return {
        ...base,
        kind: draft.kind,
        source: null,
        metric: null,
        secondaryMetric: null,
        topN: null,
        height: keepsInitialPluginHeight ? (initialWidget?.height ?? draft.height ?? null) : null,
        allowMetricSwitch: false,
        pluginId: draft.pluginId ?? null,
        widgetId: draft.widgetId ?? null,
      };
    }
    default: {
      const fallback = resolveKindFields('overview', draft);
      return {
        ...base,
        kind: 'overview',
        ...fallback,
      };
    }
  }
};

const pluginOptionLabel = (title: string, pluginName: string): string => {
  if (!pluginName || pluginName === title) {
    return title;
  }
  return `${title} (${pluginName})`;
};

const localizedPluginWidgetTitle = (
  pluginWidget: RegisteredPluginGatewayWidget,
  language: string,
): string => getPluginPageTitle(
  {
    title: pluginWidget.title || pluginWidget.pluginName,
    titles: pluginWidget.titles,
  },
  language,
);

const localizedPluginPanelTitle = (
  panel: RegisteredPluginPanel,
  language: string,
): string => getPluginPageTitle(
  {
    title: panel.title || panel.pluginName,
    titles: panel.titles,
  },
  language,
);

interface BreakdownPreviewRow {
  key: string;
  name: string;
  requests: number;
  tokens: number;
  cost: string;
}

interface BreakdownPreviewData {
  source: GatewayDashboardWidgetSource | null;
  rows: BreakdownPreviewRow[];
}

const GatewayWidgetEditorModal: React.FC<GatewayWidgetEditorModalProps> = ({
  open,
  mode,
  initialWidget,
  replaceSlot,
  layout,
  pluginWidgets,
  pluginPanels,
  previewData,
  previewLoading,
  rangeLabel,
  onSave,
  onCancel,
}) => {
  const { t, i18n } = useTranslation();
  const [draft, setDraft] = React.useState<GatewayDashboardWidgetConfig>(
    () => createInitialDraft(mode, initialWidget, replaceSlot),
  );
  const [saving, setSaving] = React.useState(false);
  const [saveError, setSaveError] = React.useState<string | null>(null);

  React.useEffect(() => {
    if (!open) {
      return;
    }
    setDraft(createInitialDraft(mode, initialWidget, replaceSlot));
    setSaving(false);
    setSaveError(null);
  }, [open, mode, initialWidget, replaceSlot]);

  const updateDraft = React.useCallback(
    (updater: (previous: GatewayDashboardWidgetConfig) => GatewayDashboardWidgetConfig) => {
      setDraft(updater);
      setSaveError(null);
    },
    [],
  );

  const usagePanels = React.useMemo(
    () => pluginPanels.filter((panel) => panel.slot === 'usage'),
    [pluginPanels],
  );

  const orderedPluginWidgets = React.useMemo(() => {
    if (!replaceSlot) {
      return pluginWidgets;
    }
    const recommended = pluginWidgets.filter((widget) => widget.replaces.includes(replaceSlot));
    const rest = pluginWidgets.filter((widget) => !widget.replaces.includes(replaceSlot));
    return [...recommended, ...rest];
  }, [pluginWidgets, replaceSlot]);

  const selectedPluginWidget = React.useMemo(() => {
    if (draft.kind !== 'plugin_widget' || !draft.pluginId || !draft.widgetId) {
      return undefined;
    }
    return pluginWidgets.find(
      (widget) => widget.pluginId === draft.pluginId && widget.widgetId === draft.widgetId,
    );
  }, [draft.kind, draft.pluginId, draft.widgetId, pluginWidgets]);

  const selectedPluginPanel = React.useMemo(() => {
    if (draft.kind !== 'plugin_panel' || !draft.widgetId) {
      return undefined;
    }
    return usagePanels.find(
      (panel) =>
        panel.panelId === draft.widgetId
        && (!draft.pluginId || panel.pluginId === draft.pluginId),
    );
  }, [draft.kind, draft.pluginId, draft.widgetId, usagePanels]);

  const pluginKindActive = isPluginKind(draft.kind);
  const pluginSelectionValid = !pluginKindActive || Boolean(selectedPluginWidget || selectedPluginPanel);
  const hasPluginReference = Boolean(draft.pluginId || draft.widgetId);

  const initialPluginMissing = React.useMemo(() => {
    if (!initialWidget || !isPluginKind(initialWidget.kind)) {
      return false;
    }
    if (initialWidget.kind === 'plugin_widget') {
      if (!initialWidget.pluginId || !initialWidget.widgetId) {
        return true;
      }
      return !pluginWidgets.some(
        (widget) =>
          widget.pluginId === initialWidget.pluginId
          && widget.widgetId === initialWidget.widgetId,
      );
    }
    if (!initialWidget.widgetId) {
      return true;
    }
    return !usagePanels.some(
      (panel) =>
        panel.panelId === initialWidget.widgetId
        && (!initialWidget.pluginId || panel.pluginId === initialWidget.pluginId),
    );
  }, [initialWidget, pluginWidgets, usagePanels]);

  const showPluginUnavailable = pluginKindActive
    && !pluginSelectionValid
    && (hasPluginReference || (initialPluginMissing && draft.kind === initialWidget?.kind));
  const showPluginRequired = pluginKindActive && !pluginSelectionValid && !showPluginUnavailable;

  const trimmedTitle = (draft.title ?? '').trim();
  const titleTooLong = trimmedTitle.length > MAX_TITLE_LENGTH;
  const canSave = pluginSelectionValid && !titleTooLong;

  const modalTitle = mode === 'add'
    ? t('gateway.page.statistics.dashboard.editor.addTitle')
    : mode === 'edit'
      ? t('gateway.page.statistics.dashboard.editor.editTitle')
      : t('gateway.page.statistics.dashboard.editor.replaceTitle');

  const selectedPresetId = React.useMemo(() => {
    if (draft.pluginId || draft.widgetId) {
      return null;
    }
    const matched = GATEWAY_WIDGET_PRESETS.find((preset) =>
      draft.kind === preset.kind
      && (draft.source ?? null) === preset.source
      && (draft.metric ?? null) === preset.metric
      && (draft.secondaryMetric ?? null) === preset.secondaryMetric
      && draft.span === preset.span
      && (draft.topN ?? null) === preset.topN
      && draft.allowMetricSwitch === preset.allowMetricSwitch,
    );
    return matched?.id ?? null;
  }, [draft]);

  const handleKindChange = React.useCallback((kind: GatewayDashboardWidgetKind) => {
    updateDraft((previous) => ({
      ...previous,
      kind,
      ...resolveKindFields(kind, previous),
    }));
  }, [updateDraft]);

  const applyPreset = React.useCallback((preset: GatewayWidgetPreset) => {
    updateDraft((previous) => ({
      ...previous,
      kind: preset.kind,
      source: preset.source,
      metric: preset.metric,
      secondaryMetric: preset.secondaryMetric,
      span: preset.span,
      topN: preset.topN,
      allowMetricSwitch: preset.allowMetricSwitch,
      pluginId: null,
      widgetId: null,
      height: null,
    }));
  }, [updateDraft]);

  const applyPluginWidget = React.useCallback((pluginWidget: RegisteredPluginGatewayWidget) => {
    updateDraft((previous) => {
      const sameSelection = previous.kind === 'plugin_widget'
        && previous.pluginId === pluginWidget.pluginId
        && previous.widgetId === pluginWidget.widgetId;
      return {
        ...previous,
        kind: 'plugin_widget',
        pluginId: pluginWidget.pluginId,
        widgetId: pluginWidget.widgetId,
        source: null,
        metric: null,
        secondaryMetric: null,
        topN: null,
        allowMetricSwitch: false,
        span: sameSelection
          ? previous.span
          : (pluginWidget.defaultSpan === 'half' ? 'half' : 'full'),
        height: sameSelection ? (previous.height ?? null) : null,
      };
    });
  }, [updateDraft]);

  const applyPluginPanel = React.useCallback((panel: RegisteredPluginPanel) => {
    updateDraft((previous) => {
      const sameSelection = previous.kind === 'plugin_panel'
        && previous.pluginId === panel.pluginId
        && previous.widgetId === panel.panelId;
      return {
        ...previous,
        kind: 'plugin_panel',
        pluginId: panel.pluginId,
        widgetId: panel.panelId,
        source: null,
        metric: null,
        secondaryMetric: null,
        topN: null,
        allowMetricSwitch: false,
        span: sameSelection ? previous.span : 'full',
        height: sameSelection ? (previous.height ?? null) : null,
      };
    });
  }, [updateDraft]);

  const handlePluginWidgetSelect = React.useCallback((value: string | undefined) => {
    if (!value) {
      updateDraft((previous) => ({
        ...previous,
        pluginId: null,
        widgetId: null,
        height: null,
      }));
      return;
    }
    const found = pluginWidgets.find(
      (widget) => `${widget.pluginId}:${widget.widgetId}` === value,
    );
    if (found) {
      applyPluginWidget(found);
    }
  }, [applyPluginWidget, pluginWidgets, updateDraft]);

  const handlePluginPanelSelect = React.useCallback((value: string | undefined) => {
    if (!value) {
      updateDraft((previous) => ({
        ...previous,
        pluginId: null,
        widgetId: null,
        height: null,
      }));
      return;
    }
    const found = usagePanels.find(
      (panel) => `${panel.pluginId}:${panel.panelId}` === value,
    );
    if (found) {
      applyPluginPanel(found);
    }
  }, [applyPluginPanel, updateDraft, usagePanels]);

  const effectiveDimensionSource: DimensionSource = isDimensionSource(draft.source)
    ? draft.source
    : 'models';

  const handleDimensionSourceChange = React.useCallback((source: DimensionSource) => {
    updateDraft((previous) => {
      const allowed = dimensionMetricsForSource(source);
      const metric = previous.metric && allowed.includes(previous.metric)
        ? previous.metric
        : 'tokens';
      return { ...previous, source, metric };
    });
  }, [updateDraft]);

  const metricOptions = React.useMemo<readonly GatewayDashboardWidgetMetric[]>(() => {
    if (TREND_WIDGET_KINDS.includes(draft.kind)) {
      return TREND_METRICS;
    }
    if (draft.kind === 'activity_heatmap') {
      return TREND_METRICS;
    }
    if (isDimensionKind(draft.kind)) {
      return dimensionMetricsForSource(effectiveDimensionSource);
    }
    return [];
  }, [draft.kind, effectiveDimensionSource]);

  const effectiveMetric: GatewayDashboardWidgetMetric = draft.metric && metricOptions.includes(draft.metric)
    ? draft.metric
    : 'tokens';

  const effectiveSecondaryMetric: 'cost' | 'requests' = draft.secondaryMetric === 'requests'
    ? 'requests'
    : 'cost';

  const effectiveTopN = typeof draft.topN === 'number' && Number.isFinite(draft.topN)
    ? draft.topN
    : 8;

  const effectiveSpan: GatewayDashboardWidgetSpan = draft.span === 'half' ? 'half' : 'full';

  const customChartData = React.useMemo<GatewayCustomChartData>(() => ({
    trends: previewData.trends,
    trendStartDate: previewData.trendStartDate,
    trendEndDate: previewData.trendEndDate,
    providerStats: previewData.providerStats,
    modelStats: previewData.modelStats,
    projectStats: previewData.projectStats,
    cliStats: previewData.cliStats,
  }), [
    previewData.trends,
    previewData.trendStartDate,
    previewData.trendEndDate,
    previewData.providerStats,
    previewData.modelStats,
    previewData.projectStats,
    previewData.cliStats,
  ]);

  const breakdownPreview = React.useMemo<BreakdownPreviewData>(() => {
    if (previewData.providerStats.length > 0) {
      return {
        source: 'providers',
        rows: previewData.providerStats.map((row, index) => ({
          key: `${row.app_type ?? row.cli_key}:${row.provider_id}:${index}`,
          name: row.provider_name?.trim() || row.provider_id || t('gateway.page.statistics.columns.provider'),
          requests: row.request_count,
          tokens: row.total_tokens,
          cost: row.total_cost_usd,
        })),
      };
    }
    if (previewData.modelStats.length > 0) {
      return {
        source: 'models',
        rows: previewData.modelStats.map((row, index) => ({
          key: `${row.app_type ?? row.cli_key}:${row.model}:${index}`,
          name: row.model === 'unknown'
            ? t('gateway.page.statistics.modelUnavailable')
            : row.model,
          requests: row.request_count,
          tokens: row.total_tokens,
          cost: row.total_cost_usd,
        })),
      };
    }
    if (previewData.projectStats.length > 0) {
      return {
        source: 'projects',
        rows: previewData.projectStats.map((row, index) => ({
          key: `${row.project_path}:${index}`,
          name: gatewayProjectName(row.project_path) ?? t('gateway.page.statistics.unknownProject'),
          requests: row.request_count,
          tokens: row.total_tokens,
          cost: row.total_cost_usd,
        })),
      };
    }
    return { source: null, rows: [] };
  }, [
    previewData.modelStats,
    previewData.projectStats,
    previewData.providerStats,
    t,
  ]);

  const breakdownColumns = React.useMemo<ColumnsType<BreakdownPreviewRow>>(() => [
    {
      title: breakdownPreview.source
        ? getGatewayDashboardSourceLabel(t, breakdownPreview.source)
        : t('gateway.page.statistics.columns.provider'),
      dataIndex: 'name',
      ellipsis: true,
      render: (value: string) => (
        <span className={styles.breakdownName} title={value}>{value}</span>
      ),
    },
    {
      title: t('gateway.page.statistics.columns.requests'),
      dataIndex: 'requests',
      width: 96,
      align: 'right',
      render: (value: number) => formatInteger(value),
    },
    {
      title: t('gateway.page.statistics.columns.tokens'),
      dataIndex: 'tokens',
      width: 110,
      align: 'right',
      render: (value: number) => formatCompactInteger(value, i18n.language),
    },
    {
      title: t('gateway.page.statistics.columns.cost'),
      dataIndex: 'cost',
      width: 110,
      align: 'right',
      render: (value: string) => formatUsd(value, 6),
    },
  ], [breakdownPreview.source, i18n.language, t]);

  const effectiveTrendMetric: GatewayUsageMetric = isTrendMetric(draft.metric)
    ? draft.metric
    : 'tokens';

  const handleSave = React.useCallback(async () => {
    if (saving || !canSave) {
      return;
    }
    const nextWidget = buildSavedWidget(draft, mode, layout, initialWidget, replaceSlot);
    setSaving(true);
    setSaveError(null);
    try {
      const outcome = await onSave(nextWidget);
      if (outcome === false) {
        setSaveError('');
      }
    } catch (error) {
      setSaveError(formatPluginError(error).trim());
    } finally {
      setSaving(false);
    }
  }, [canSave, draft, initialWidget, layout, mode, onSave, replaceSlot, saving]);

  const renderPreview = (): React.ReactNode => {
    if (draft.kind === 'overview') {
      return (
        <GatewayUsageOverview
          summary={previewData.summary}
          requestsPerMinute={previewData.requestsPerMinute}
        />
      );
    }
    if (draft.kind === 'trend_bar') {
      return (
        <GatewayUsageTrendChart
          trends={previewData.trends}
          startDate={previewData.trendStartDate}
          endDate={previewData.trendEndDate}
          loading={previewLoading}
          metric={effectiveTrendMetric}
          onMetricChange={(metric) => updateDraft((previous) => ({ ...previous, metric }))}
          rangeLabel={rangeLabel}
        />
      );
    }
    if (CUSTOM_CHART_KINDS.includes(draft.kind)) {
      return (
        <GatewayCustomChartCard
          widget={{ ...draft, id: 'preview' }}
          data={customChartData}
          loading={previewLoading}
          rangeLabel={rangeLabel}
        />
      );
    }
    if (draft.kind === 'activity_heatmap') {
      return (
        <GatewayActivityHeatmap
          trends={previewData.heatmapTrends}
          loading={previewLoading}
          metric={effectiveTrendMetric}
          onMetricChange={(metric) => updateDraft((previous) => ({ ...previous, metric }))}
        />
      );
    }
    if (draft.kind === 'breakdown_table') {
      return (
        <div className={styles.breakdownPreview}>
          <p className={styles.previewHint}>
            {t('gateway.page.statistics.dashboard.editor.breakdownPreviewHint')}
          </p>
          {breakdownPreview.rows.length === 0 ? (
            <div className={styles.previewEmpty}>
              <Empty
                image={Empty.PRESENTED_IMAGE_SIMPLE}
                description={previewLoading
                  ? t('common.loading')
                  : t('gateway.page.statistics.empty')}
              />
            </div>
          ) : (
            <Table<BreakdownPreviewRow>
              className={styles.previewTable}
              size="small"
              pagination={false}
              rowKey="key"
              columns={breakdownColumns}
              dataSource={breakdownPreview.rows}
              scroll={{ x: 'max-content' }}
            />
          )}
        </div>
      );
    }
    if (draft.kind === 'channel_quotas') {
      return (
        <GatewayChannelQuotasCard
          widget={{ ...draft, id: 'preview' }}
          active={open && draft.kind === 'channel_quotas'}
        />
      );
    }
    if (draft.kind === 'plugin_widget') {
      if (!selectedPluginWidget) {
        return (
          <div className={styles.previewEmpty}>
            <Empty
              image={Empty.PRESENTED_IMAGE_SIMPLE}
              description={showPluginUnavailable
                ? t('gateway.page.statistics.dashboard.editor.pluginUnavailable')
                : t('gateway.page.statistics.dashboard.editor.pluginRequired')}
            />
          </div>
        );
      }
      return (
        <div className={styles.pluginPreview}>
          <div className={styles.pluginPreviewHeader}>
            <span className={styles.pluginPreviewTitle}>
              {localizedPluginWidgetTitle(selectedPluginWidget, i18n.language)}
            </span>
            <span className={styles.pluginPreviewName}>{selectedPluginWidget.pluginName}</span>
          </div>
          <dl className={styles.pluginMetaList}>
            <div className={styles.pluginMetaRow}>
              <dt>widgetId</dt>
              <dd>{selectedPluginWidget.widgetId}</dd>
            </div>
            <div className={styles.pluginMetaRow}>
              <dt>defaultSpan</dt>
              <dd>
                {getGatewayDashboardSpanLabel(
                  t,
                  selectedPluginWidget.defaultSpan === 'half' ? 'half' : 'full',
                )}
              </dd>
            </div>
            <div className={styles.pluginMetaRow}>
              <dt>defaultHeight</dt>
              <dd>{selectedPluginWidget.defaultHeight}</dd>
            </div>
            {selectedPluginWidget.permissions.length > 0 ? (
              <div className={styles.pluginMetaRow}>
                <dt>permissions</dt>
                <dd>{selectedPluginWidget.permissions.join(', ')}</dd>
              </div>
            ) : null}
          </dl>
          <p className={styles.previewHint}>
            {t('gateway.page.statistics.dashboard.editor.pluginPreviewHint')}
          </p>
        </div>
      );
    }
    if (draft.kind === 'plugin_panel') {
      if (!selectedPluginPanel) {
        return (
          <div className={styles.previewEmpty}>
            <Empty
              image={Empty.PRESENTED_IMAGE_SIMPLE}
              description={showPluginUnavailable
                ? t('gateway.page.statistics.dashboard.editor.pluginUnavailable')
                : t('gateway.page.statistics.dashboard.editor.pluginRequired')}
            />
          </div>
        );
      }
      return (
        <div className={styles.pluginPreview}>
          <div className={styles.pluginPreviewHeader}>
            <span className={styles.pluginPreviewTitle}>
              {localizedPluginPanelTitle(selectedPluginPanel, i18n.language)}
            </span>
            <span className={styles.pluginPreviewName}>{selectedPluginPanel.pluginName}</span>
          </div>
          <dl className={styles.pluginMetaList}>
            <div className={styles.pluginMetaRow}>
              <dt>panelId</dt>
              <dd>{selectedPluginPanel.panelId}</dd>
            </div>
            <div className={styles.pluginMetaRow}>
              <dt>slot</dt>
              <dd>{selectedPluginPanel.slot}</dd>
            </div>
            {selectedPluginPanel.permissions.length > 0 ? (
              <div className={styles.pluginMetaRow}>
                <dt>permissions</dt>
                <dd>{selectedPluginPanel.permissions.join(', ')}</dd>
              </div>
            ) : null}
          </dl>
          <p className={styles.previewHint}>
            {t('gateway.page.statistics.dashboard.editor.pluginPreviewHint')}
          </p>
        </div>
      );
    }
    return null;
  };

  return (
    <Modal
      open={open}
      title={modalTitle}
      width={860}
      onCancel={onCancel}
      mask={{ closable: !saving }}
      closable={!saving}
      keyboard={!saving}
      footer={[
        <Button
          key="cancel"
          onClick={onCancel}
          disabled={saving}
        >
          {t('gateway.page.statistics.dashboard.editor.cancel')}
        </Button>,
        <Button
          key="save"
          type="primary"
          icon={<Save size={14} aria-hidden="true" />}
          loading={saving}
          disabled={!canSave || saving}
          onClick={() => void handleSave()}
        >
          {t('gateway.page.statistics.dashboard.editor.save')}
        </Button>,
      ]}
    >
      <div className={styles.editorBody}>
        {showPluginUnavailable ? (
          <div className={styles.notices}>
            <InlineNotice
              type="warning"
              title={t('gateway.page.statistics.dashboard.editor.pluginUnavailable')}
            />
          </div>
        ) : null}
        {saveError !== null ? (
          <div className={styles.notices}>
            <InlineNotice
              type="error"
              title={t('gateway.page.statistics.dashboard.editor.saveFailed')}
              description={saveError || undefined}
            />
          </div>
        ) : null}

        <section className={styles.sectionCard}>
          <h3 className={styles.sectionTitle}>
            {t('gateway.page.statistics.dashboard.editor.presets')}
          </h3>
          <div className={styles.presetGrid}>
            {GATEWAY_WIDGET_PRESETS.map((preset) => {
              const selected = selectedPresetId === preset.id;
              return (
                <button
                  key={preset.id}
                  type="button"
                  className={[
                    styles.presetCard,
                    selected ? styles.presetCardActive : '',
                  ].filter(Boolean).join(' ')}
                  aria-pressed={selected}
                  disabled={saving}
                  onClick={() => applyPreset(preset)}
                >
                  <span className={styles.presetCardTitle}>
                    {getGatewayDashboardPresetTitle(t, preset.id)}
                  </span>
                  <span className={styles.presetCardKind}>
                    {getGatewayDashboardKindLabel(t, preset.kind)}
                  </span>
                </button>
              );
            })}
          </div>
        </section>

        <section className={styles.sectionCard}>
          <h3 className={styles.sectionTitle}>
            {t('gateway.page.statistics.dashboard.editor.customSection')}
          </h3>
          <div className={styles.formFields}>
            <div className={styles.fieldRow}>
              <span className={styles.fieldLabel}>
                {t('gateway.page.statistics.dashboard.editor.kindLabel')}
              </span>
              <div className={styles.fieldControl}>
                <Select<GatewayDashboardWidgetKind>
                  className={styles.selectControl}
                  value={draft.kind}
                  options={ALL_DASHBOARD_KINDS.map((kind) => ({
                    value: kind,
                    label: getGatewayDashboardKindLabel(t, kind),
                  }))}
                  onChange={handleKindChange}
                  disabled={saving}
                  aria-label={t('gateway.page.statistics.dashboard.editor.kindLabel')}
                  popupMatchSelectWidth={false}
                />
              </div>
            </div>

            {draft.kind === 'plugin_widget' ? (
              <div className={styles.fieldRow}>
                <span className={styles.fieldLabel}>
                  {t('gateway.page.statistics.dashboard.editor.pluginWidgetLabel')}
                </span>
                <div className={styles.fieldControl}>
                  <Select<string>
                    className={styles.selectControl}
                    allowClear
                    value={selectedPluginWidget
                      ? `${selectedPluginWidget.pluginId}:${selectedPluginWidget.widgetId}`
                      : undefined}
                    placeholder={t('gateway.page.statistics.dashboard.editor.pluginPlaceholder')}
                    options={pluginWidgets.map((widget) => ({
                      value: `${widget.pluginId}:${widget.widgetId}`,
                      label: pluginOptionLabel(
                        localizedPluginWidgetTitle(widget, i18n.language),
                        widget.pluginName,
                      ),
                    }))}
                    onChange={handlePluginWidgetSelect}
                    disabled={saving}
                    aria-label={t('gateway.page.statistics.dashboard.editor.pluginWidgetLabel')}
                    popupMatchSelectWidth={false}
                  />
                </div>
              </div>
            ) : null}

            {draft.kind === 'plugin_panel' ? (
              <div className={styles.fieldRow}>
                <span className={styles.fieldLabel}>
                  {t('gateway.page.statistics.dashboard.editor.pluginPanelLabel')}
                </span>
                <div className={styles.fieldControl}>
                  <Select<string>
                    className={styles.selectControl}
                    allowClear
                    value={selectedPluginPanel
                      ? `${selectedPluginPanel.pluginId}:${selectedPluginPanel.panelId}`
                      : undefined}
                    placeholder={t('gateway.page.statistics.dashboard.editor.pluginPlaceholder')}
                    options={usagePanels.map((panel) => ({
                      value: `${panel.pluginId}:${panel.panelId}`,
                      label: pluginOptionLabel(
                        localizedPluginPanelTitle(panel, i18n.language),
                        panel.pluginName,
                      ),
                    }))}
                    onChange={handlePluginPanelSelect}
                    disabled={saving}
                    aria-label={t('gateway.page.statistics.dashboard.editor.pluginPanelLabel')}
                    popupMatchSelectWidth={false}
                  />
                </div>
              </div>
            ) : null}

            <div className={styles.fieldRow}>
              <span className={styles.fieldLabel}>
                {t('gateway.page.statistics.dashboard.editor.spanLabel')}
              </span>
              <div className={styles.fieldControl}>
                <ManagementSegmented<GatewayDashboardWidgetSpan>
                  value={effectiveSpan}
                  options={[
                    { value: 'full', label: getGatewayDashboardSpanLabel(t, 'full') },
                    { value: 'half', label: getGatewayDashboardSpanLabel(t, 'half') },
                  ]}
                  onChange={(span) => updateDraft((previous) => ({ ...previous, span }))}
                  ariaLabel={t('gateway.page.statistics.dashboard.editor.spanLabel')}
                  disabled={saving}
                />
              </div>
            </div>

            {isDimensionKind(draft.kind) ? (
              <div className={styles.fieldRow}>
                <span className={styles.fieldLabel}>
                  {t('gateway.page.statistics.dashboard.editor.sourceLabel')}
                </span>
                <div className={styles.fieldControl}>
                  <Select<DimensionSource>
                    className={styles.selectControl}
                    value={effectiveDimensionSource}
                    options={DIMENSION_SOURCES.map((source) => ({
                      value: source,
                      label: getGatewayDashboardSourceLabel(t, source),
                    }))}
                    onChange={handleDimensionSourceChange}
                    disabled={saving}
                    aria-label={t('gateway.page.statistics.dashboard.editor.sourceLabel')}
                    popupMatchSelectWidth={false}
                  />
                </div>
              </div>
            ) : null}

            {metricOptions.length > 0 ? (
              <div className={styles.fieldRow}>
                <span className={styles.fieldLabel}>
                  {t('gateway.page.statistics.dashboard.editor.metricLabel')}
                </span>
                <div className={styles.fieldControl}>
                  <Select<GatewayDashboardWidgetMetric>
                    className={styles.selectControl}
                    value={effectiveMetric}
                    options={metricOptions.map((metric) => ({
                      value: metric,
                      label: getGatewayDashboardMetricLabel(t, metric),
                    }))}
                    onChange={(metric) => updateDraft((previous) => ({ ...previous, metric }))}
                    disabled={saving}
                    aria-label={t('gateway.page.statistics.dashboard.editor.metricLabel')}
                    popupMatchSelectWidth={false}
                  />
                </div>
              </div>
            ) : null}

            {draft.kind === 'trend_composed' ? (
              <div className={styles.fieldRow}>
                <span className={styles.fieldLabel}>
                  {t('gateway.page.statistics.dashboard.editor.secondaryMetricLabel')}
                </span>
                <div className={styles.fieldControl}>
                  <Select<'cost' | 'requests'>
                    className={styles.selectControl}
                    value={effectiveSecondaryMetric}
                    options={SECONDARY_METRICS.map((metric) => ({
                      value: metric,
                      label: getGatewayDashboardSecondaryMetricLabel(t, metric),
                    }))}
                    onChange={(secondaryMetric) =>
                      updateDraft((previous) => ({ ...previous, secondaryMetric }))}
                    disabled={saving}
                    aria-label={t('gateway.page.statistics.dashboard.editor.secondaryMetricLabel')}
                    popupMatchSelectWidth={false}
                  />
                </div>
              </div>
            ) : null}

            {isDimensionKind(draft.kind) ? (
              <div className={styles.fieldRow}>
                <span className={styles.fieldLabel}>
                  {t('gateway.page.statistics.dashboard.editor.topNLabel')}
                </span>
                <div className={styles.fieldControl}>
                  <InputNumber
                    className={styles.numberInput}
                    min={3}
                    max={20}
                    step={1}
                    precision={0}
                    value={effectiveTopN}
                    onChange={(value) => updateDraft((previous) => ({
                      ...previous,
                      topN: typeof value === 'number' && Number.isFinite(value) ? value : null,
                    }))}
                    disabled={saving}
                    aria-label={t('gateway.page.statistics.dashboard.editor.topNLabel')}
                  />
                </div>
              </div>
            ) : null}

            {supportsMetricSwitch(draft.kind) ? (
              <div className={styles.fieldRow}>
                <span className={styles.fieldLabel}>
                  {t('gateway.page.statistics.dashboard.editor.allowMetricSwitchLabel')}
                </span>
                <div className={styles.fieldControl}>
                  <Switch
                    checked={Boolean(draft.allowMetricSwitch)}
                    onChange={(checked) => updateDraft((previous) => ({
                      ...previous,
                      allowMetricSwitch: checked,
                    }))}
                    disabled={saving}
                    aria-label={t('gateway.page.statistics.dashboard.editor.allowMetricSwitchLabel')}
                  />
                </div>
              </div>
            ) : null}

            <div className={styles.fieldRow}>
              <span className={styles.fieldLabel}>
                {t('gateway.page.statistics.dashboard.editor.titleLabel')}
              </span>
              <div className={styles.fieldControl}>
                <Input
                  className={styles.textInput}
                  value={draft.title ?? ''}
                  maxLength={MAX_TITLE_LENGTH}
                  placeholder={t('gateway.page.statistics.dashboard.editor.titlePlaceholder')}
                  onChange={(event) => updateDraft((previous) => ({
                    ...previous,
                    title: event.target.value,
                  }))}
                  disabled={saving}
                  aria-label={t('gateway.page.statistics.dashboard.editor.titleLabel')}
                />
              </div>
            </div>

            {showPluginRequired ? (
              <div className={styles.notices}>
                <InlineNotice
                  type="warning"
                  title={t('gateway.page.statistics.dashboard.editor.pluginRequired')}
                />
              </div>
            ) : null}
          </div>
        </section>

        <section className={styles.sectionCard}>
          <h3 className={styles.sectionTitle}>
            {t('gateway.page.statistics.dashboard.editor.pluginSectionTitle')}
          </h3>
          {orderedPluginWidgets.length === 0 && usagePanels.length === 0 ? (
            <InlineNotice
              type="info"
              title={t('gateway.page.statistics.dashboard.editor.pluginEmpty')}
            />
          ) : (
            <div className={styles.pluginCardGrid}>
              {orderedPluginWidgets.map((pluginWidget) => {
                const selected = draft.kind === 'plugin_widget'
                  && draft.pluginId === pluginWidget.pluginId
                  && draft.widgetId === pluginWidget.widgetId;
                const recommended = replaceSlot != null
                  && pluginWidget.replaces.includes(replaceSlot);
                const title = localizedPluginWidgetTitle(pluginWidget, i18n.language);
                return (
                  <button
                    key={`widget:${pluginWidget.pluginId}:${pluginWidget.widgetId}`}
                    type="button"
                    className={[
                      styles.pluginCard,
                      selected ? styles.pluginCardSelected : '',
                    ].filter(Boolean).join(' ')}
                    aria-pressed={selected}
                    disabled={saving}
                    onClick={() => applyPluginWidget(pluginWidget)}
                  >
                    <span className={styles.pluginCardHeader}>
                      <span className={styles.pluginCardTitle} title={title}>{title}</span>
                      {recommended ? (
                        <span className={styles.pluginBadge}>
                          {t('gateway.page.statistics.dashboard.editor.pluginRecommended')}
                        </span>
                      ) : null}
                    </span>
                    <span className={styles.pluginCardMeta}>{pluginWidget.pluginName}</span>
                  </button>
                );
              })}
              {usagePanels.map((panel) => {
                const selected = draft.kind === 'plugin_panel'
                  && draft.pluginId === panel.pluginId
                  && draft.widgetId === panel.panelId;
                const title = localizedPluginPanelTitle(panel, i18n.language);
                return (
                  <button
                    key={`panel:${panel.pluginId}:${panel.panelId}`}
                    type="button"
                    className={[
                      styles.pluginCard,
                      selected ? styles.pluginCardSelected : '',
                    ].filter(Boolean).join(' ')}
                    aria-pressed={selected}
                    disabled={saving}
                    onClick={() => applyPluginPanel(panel)}
                  >
                    <span className={styles.pluginCardHeader}>
                      <span className={styles.pluginCardTitle} title={title}>{title}</span>
                      <span className={styles.pluginBadge}>
                        {t('gateway.page.statistics.dashboard.editor.panelBadge')}
                      </span>
                    </span>
                    <span className={styles.pluginCardMeta}>{panel.pluginName}</span>
                  </button>
                );
              })}
            </div>
          )}
        </section>

        <section className={styles.sectionCard}>
          <h3 className={styles.sectionTitle}>
            {t('gateway.page.statistics.dashboard.editor.previewTitle')}
          </h3>
          <div className={styles.previewScroll}>
            {renderPreview()}
          </div>
        </section>
      </div>
    </Modal>
  );
};

export default GatewayWidgetEditorModal;
