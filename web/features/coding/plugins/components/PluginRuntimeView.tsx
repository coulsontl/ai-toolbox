import React from 'react';
import { App, Input, InputNumber, Select } from '@/ui';
import {
  Activity,
  ArrowDown,
  ArrowUp,
  CircleAlert,
  Cpu,
  Download,
  Loader2,
  Play,
  RefreshCw,
  RotateCcw,
  Save,
  ShieldCheck,
} from 'lucide-react';
import { useTranslation } from 'react-i18next';
import { useKeepAlive } from '@/components/layout/KeepAliveOutlet';
import { AppSwitch } from '@/components/common/AppSwitch';
import FieldHelp from '@/components/common/FieldHelp';
import {
  computeResizableTableScrollX,
  ResizableTableHeaderCell,
  useResizableColumns,
  type ColumnWidthSpecs,
  type ColumnWidthsMap,
  type UseResizableColumnsResult,
} from '@/components/common/TableColumnResize';
import {
  ensurePluginBun,
  getPluginBunStatus,
  getPluginGatewayHookStates,
  getPluginHostStatus,
  getPluginMiddlewareStates,
  getPluginSettings,
  listPluginReaders,
  probePluginBunPath,
  probePluginReader,
  probePluginReaderRuntimePath,
  reorderPlugins,
  restartPluginHost,
  savePluginSettings,
  type BunHostStatus,
  type BunPathProbe,
  type BunRuntimeStatus,
  type GatewayHookStateDto,
  type InstalledPluginRecord,
  type MiddlewareStateView,
  type PluginSettings,
  type PluginUpdateSummary,
  type ReaderProbeResult,
  type ReaderRuntimePathProbe,
  type ReaderTargetStatus,
  type RegisteredPluginPanel,
  type RegisteredPluginReader,
} from '@/services';
import {
  formatMicroseconds,
  formatPluginError,
  isChinaMirrorRegistry,
  redactPluginLog,
} from '../utils/pluginFormatters';
import { usePluginBridgeTheme } from '../utils/pluginPageTheme';
import PluginPanelSlot from './PluginPanelSlot';
import styles from './PluginRuntimeView.module.less';

type ReorderDirection = 'up' | 'down';

type RuntimeMiddlewareColumnKey =
  | 'order'
  | 'name'
  | 'hooks'
  | 'calls'
  | 'avg'
  | 'failures'
  | 'dropped'
  | 'lastError';

type RuntimeHookColumnKey =
  | 'order'
  | 'name'
  | 'calls'
  | 'failures'
  | 'avg'
  | 'lastOutcome';

type RuntimeReaderColumnKey =
  | 'reader'
  | 'plugin'
  | 'runtime'
  | 'targets'
  | 'actions';

interface RuntimeTableColumn<K extends string> {
  key: K;
  header: React.ReactNode;
  defaultWidth: number;
  className?: string;
  /** Keep the column flexible until the user drags it. */
  flexible?: boolean;
}

const RUNTIME_MIDDLEWARE_COLUMN_WIDTHS_STORAGE_KEY =
  'ai-toolbox:plugin-runtime-middlewares:column-widths';
const RUNTIME_MIDDLEWARE_TABLE_MIN_SCROLL_X = 760;
const RUNTIME_MIDDLEWARE_COLUMN_WIDTH_SPECS: ColumnWidthSpecs<RuntimeMiddlewareColumnKey> = {
  order: { minWidth: 48 },
  name: { minWidth: 100 },
  hooks: { minWidth: 84 },
  calls: { minWidth: 52 },
  avg: { minWidth: 56 },
  failures: { minWidth: 52 },
  dropped: { minWidth: 52 },
  lastError: { minWidth: 96 },
};

const RUNTIME_HOOK_COLUMN_WIDTHS_STORAGE_KEY =
  'ai-toolbox:plugin-runtime-hooks:column-widths';
const RUNTIME_HOOK_TABLE_MIN_SCROLL_X = 640;
const RUNTIME_HOOK_COLUMN_WIDTH_SPECS: ColumnWidthSpecs<RuntimeHookColumnKey> = {
  order: { minWidth: 48 },
  name: { minWidth: 100 },
  calls: { minWidth: 56 },
  failures: { minWidth: 56 },
  avg: { minWidth: 60 },
  lastOutcome: { minWidth: 88 },
};

const RUNTIME_READER_COLUMN_WIDTHS_STORAGE_KEY =
  'ai-toolbox:plugin-runtime-readers:column-widths';
const RUNTIME_READER_TABLE_MIN_SCROLL_X = 680;
const RUNTIME_READER_COLUMN_WIDTH_SPECS: ColumnWidthSpecs<RuntimeReaderColumnKey> = {
  reader: { minWidth: 100 },
  plugin: { minWidth: 80 },
  runtime: { minWidth: 80 },
  targets: { minWidth: 84 },
  actions: { minWidth: 72 },
};

function renderResizableRuntimeTableChrome<K extends string>(
  columns: readonly RuntimeTableColumn<K>[],
  widths: ColumnWidthsMap<K>,
  resizingKey: K | null,
  startResize: UseResizableColumnsResult<K>['startResize'],
  resetColumnWidth: UseResizableColumnsResult<K>['resetColumnWidth'],
) {
  return (
    <>
      <colgroup>
        {columns.map((column) => {
          const customWidth = widths[column.key];
          const colWidth = customWidth ?? (column.flexible ? undefined : column.defaultWidth);
          return (
            <col
              key={column.key}
              style={colWidth ? { width: colWidth } : undefined}
            />
          );
        })}
      </colgroup>
      <thead>
        <tr>
          {columns.map((column) => (
            <ResizableTableHeaderCell
              key={column.key}
              className={column.className}
              resizable
              resizing={resizingKey === column.key}
              onResizeStart={(event) => startResize(column.key, event, column.defaultWidth)}
              onResizeReset={() => resetColumnWidth(column.key)}
            >
              {column.header}
            </ResizableTableHeaderCell>
          ))}
        </tr>
      </thead>
    </>
  );
}

interface PluginRuntimeViewProps {
  active: boolean;
  refreshKey: number;
  pluginSettings: PluginSettings | null;
  chinaMirrorBusy: boolean;
  checkingUpdates: boolean;
  installedPlugins?: InstalledPluginRecord[];
  /** Inline panels the host exposes on the settings surface. */
  panels?: RegisteredPluginPanel[];
  onPanelOptionsChanged?: (pluginId: string, options: Record<string, unknown>) => void;
  onOpenInstall?: (packageName: string) => void;
  onToggleChinaMirror: (enabled: boolean) => void;
  onCheckUpdates: () => Promise<PluginUpdateSummary>;
  onSettingsSaved: (settings: PluginSettings) => void;
  onBunStatusChange: (status: BunRuntimeStatus) => void;
  /** Receives the reordered records so the page's installed list stays in step. */
  onPluginsReordered?: (plugins: InstalledPluginRecord[]) => void;
}

/**
 * Fallbacks for the configurable reader limits. They mirror the Rust defaults
 * and the persisted normalization ranges; `0` is the "unlimited" value for the
 * file-size and job budgets.
 */
const READER_LIMIT_DEFAULTS = {
  maxFileSizeMb: 256,
  jobTimeoutSecs: 1800,
  idleTimeoutSecs: 60,
} as const;

const HOST_IDLE_SLEEP_DEFAULTS = {
  enabled: false,
  minutes: 10,
  minMinutes: 1,
  maxMinutes: 1440,
} as const;

const DEFAULT_PLUGIN_SETTINGS: PluginSettings = {
  bunManualPath: '',
  hostIdleSleepEnabled: HOST_IDLE_SLEEP_DEFAULTS.enabled,
  hostIdleSleepMinutes: HOST_IDLE_SLEEP_DEFAULTS.minutes,
  readerRuntimes: {},
  readerMaxFileSizeMb: READER_LIMIT_DEFAULTS.maxFileSizeMb,
  readerJobTimeoutSecs: READER_LIMIT_DEFAULTS.jobTimeoutSecs,
  readerIdleTimeoutSecs: READER_LIMIT_DEFAULTS.idleTimeoutSecs,
  npmRegistry: 'https://registry.npmjs.org',
  followAppProxy: true,
  providerAutoCheckin: {},
  autoUpdateEnabled: true,
  autoUpdateIntervalHours: 24,
  lastAutoUpdateCheckAt: null,
};

/**
 * A cleared (null) InputNumber falls back to the saved default instead of
 * sending `0` (which means "unlimited" for two of the three fields).
 */
const normalizeReaderLimit = (
  value: number | null | undefined,
  fallback: number,
): number => (
  typeof value === 'number' && Number.isFinite(value) && value >= 0
    ? Math.trunc(value)
    : fallback
);

const readerLimitOrDefault = (
  value: number | undefined,
  fallback: number,
): number => (typeof value === 'number' && Number.isFinite(value) ? value : fallback);

/** Draft display value for the host idle-sleep minutes; cleared input shows the default. */
const hostIdleSleepMinutesOrDefault = (value: number | undefined): number => (
  typeof value === 'number' && Number.isFinite(value)
    ? value
    : HOST_IDLE_SLEEP_DEFAULTS.minutes
);

/** Saved payload value for the host idle-sleep minutes: clamp to 1..=1440 integer, default 10. */
const normalizeHostIdleSleepMinutes = (value: number | null | undefined): number => {
  if (typeof value !== 'number' || !Number.isFinite(value)) {
    return HOST_IDLE_SLEEP_DEFAULTS.minutes;
  }
  const minutes = Math.trunc(value);
  return Math.min(
    HOST_IDLE_SLEEP_DEFAULTS.maxMinutes,
    Math.max(HOST_IDLE_SLEEP_DEFAULTS.minMinutes, minutes),
  );
};

/** The presets offered by the interval picker; a custom backend value is added on top. */
const UPDATE_INTERVAL_PRESETS = [6, 12, 24, 72, 168];

/** Files sampled by the runtime page's explicit probe. */
const READER_PROBE_LIMIT = 5;

type ReaderStatusTone = 'ok' | 'warning' | 'error' | 'muted';

interface ReaderProbeView {
  toolKey: string | null;
  sourceKind: string | null;
  readerLabel: string;
  result: ReaderProbeResult;
}

/** Stable key of one registered reader; also scopes its probe result strip. */
const readerOptionKey = (pluginId: string, readerId: string): string =>
  `${pluginId}::${readerId}`;

/** Visual tone of one declared target state. */
const readerTargetTone = (status: ReaderTargetStatus['status']): ReaderStatusTone => {
  if (status === 'active') return 'ok';
  if (status === 'shadowed') return 'warning';
  if (status === 'unsupported') return 'error';
  return 'muted';
};

const PluginRuntimeView: React.FC<PluginRuntimeViewProps> = ({
  active,
  refreshKey,
  pluginSettings,
  chinaMirrorBusy,
  checkingUpdates,
  installedPlugins,
  panels,
  onPanelOptionsChanged,
  onOpenInstall,
  onToggleChinaMirror,
  onCheckUpdates,
  onSettingsSaved,
  onBunStatusChange,
  onPluginsReordered,
}) => {
  const { t, i18n } = useTranslation();
  const { message } = App.useApp();
  const { isActive } = useKeepAlive();
  const bridgeTheme = usePluginBridgeTheme();

  const [bunStatus, setBunStatus] = React.useState<BunRuntimeStatus | null>(null);
  const [hostStatus, setHostStatus] = React.useState<BunHostStatus | null>(null);
  const [settings, setSettings] = React.useState<PluginSettings | null>(null);
  const [draft, setDraft] = React.useState<PluginSettings>(DEFAULT_PLUGIN_SETTINGS);
  const [middlewareStates, setMiddlewareStates] = React.useState<MiddlewareStateView[]>([]);
  const [gatewayHookStates, setGatewayHookStates] = React.useState<GatewayHookStateDto[]>([]);
  const [loading, setLoading] = React.useState(true);
  const [refreshingAll, setRefreshingAll] = React.useState(false);
  const [error, setError] = React.useState<string | null>(null);
  const [ensureBusy, setEnsureBusy] = React.useState(false);
  const [probeBusy, setProbeBusy] = React.useState(false);
  const [probeResult, setProbeResult] = React.useState<BunPathProbe | null>(null);
  const [nodeProbeBusy, setNodeProbeBusy] = React.useState(false);
  const [nodeProbeResult, setNodeProbeResult] = React.useState<ReaderRuntimePathProbe | null>(null);
  const [saving, setSaving] = React.useState(false);
  const [hostBusy, setHostBusy] = React.useState(false);
  const [reorderBusy, setReorderBusy] = React.useState(false);
  const [registeredReaders, setRegisteredReaders] = React.useState<RegisteredPluginReader[]>([]);
  const [readersLoading, setReadersLoading] = React.useState(true);
  const [readersError, setReadersError] = React.useState<string | null>(null);
  const [readerProbeBusyKey, setReaderProbeBusyKey] = React.useState<string | null>(null);
  const [readerProbe, setReaderProbe] = React.useState<ReaderProbeView | null>(null);
  const settingsDirtyRef = React.useRef(false);
  // Read by the polling tick, which must not race an in-flight reorder.
  const reorderBusyRef = React.useRef(false);
  const {
    columnWidths: middlewareColumnWidths,
    resizingKey: middlewareResizingKey,
    startResize: startMiddlewareResize,
    resetColumnWidth: resetMiddlewareColumnWidth,
  } = useResizableColumns<RuntimeMiddlewareColumnKey>({
    storageKey: RUNTIME_MIDDLEWARE_COLUMN_WIDTHS_STORAGE_KEY,
    specs: RUNTIME_MIDDLEWARE_COLUMN_WIDTH_SPECS,
  });
  const {
    columnWidths: hookColumnWidths,
    resizingKey: hookResizingKey,
    startResize: startHookResize,
    resetColumnWidth: resetHookColumnWidth,
  } = useResizableColumns<RuntimeHookColumnKey>({
    storageKey: RUNTIME_HOOK_COLUMN_WIDTHS_STORAGE_KEY,
    specs: RUNTIME_HOOK_COLUMN_WIDTH_SPECS,
  });
  const {
    columnWidths: readerColumnWidths,
    resizingKey: readerResizingKey,
    startResize: startReaderResize,
    resetColumnWidth: resetReaderColumnWidth,
  } = useResizableColumns<RuntimeReaderColumnKey>({
    storageKey: RUNTIME_READER_COLUMN_WIDTHS_STORAGE_KEY,
    specs: RUNTIME_READER_COLUMN_WIDTH_SPECS,
  });

  const loadAll = React.useCallback(async (): Promise<boolean> => {
    setLoading(true);
    const [bunResult, hostResult, settingsResult, middlewareResult, hooksResult] =
      await Promise.allSettled([
        getPluginBunStatus(),
        getPluginHostStatus(),
        getPluginSettings(),
        getPluginMiddlewareStates(),
        getPluginGatewayHookStates(),
      ]);
    let firstError: string | null = null;

    if (bunResult.status === 'fulfilled') {
      setBunStatus(bunResult.value);
      onBunStatusChange(bunResult.value);
    } else {
      firstError = formatPluginError(bunResult.reason);
    }
    if (hostResult.status === 'fulfilled') {
      setHostStatus(hostResult.value);
    } else if (!firstError) {
      firstError = formatPluginError(hostResult.reason);
    }
    if (settingsResult.status === 'fulfilled') {
      setSettings(settingsResult.value);
      if (!settingsDirtyRef.current) {
        setDraft(settingsResult.value);
        // The draft was reset to the saved settings, so any Node probe verdict
        // belongs to a path that is no longer on screen.
        setNodeProbeResult(null);
      }
    } else if (!firstError) {
      firstError = formatPluginError(settingsResult.reason);
    }
    if (middlewareResult.status === 'fulfilled') {
      setMiddlewareStates(middlewareResult.value);
    } else if (!firstError) {
      firstError = formatPluginError(middlewareResult.reason);
    }
    // Async hooks are an optional diagnostic: a backend without the command
    // simply shows no hook section instead of failing the whole runtime page.
    setGatewayHookStates(hooksResult.status === 'fulfilled' ? hooksResult.value : []);
    setError(firstError);
    setLoading(false);
    return firstError === null;
  }, [onBunStatusChange]);

  React.useEffect(() => {
    void loadAll();
  }, [loadAll, refreshKey]);

  // Readers are an optional section: a failing command only shows an inline
  // notice and never blocks the runtime card or middleware tables.
  const loadReaders = React.useCallback(async () => {
    setReadersLoading(true);
    try {
      const readers = await listPluginReaders();
      setRegisteredReaders(readers);
      setReadersError(null);
    } catch (readersFailure) {
      setReadersError(formatPluginError(readersFailure));
    } finally {
      setReadersLoading(false);
    }
  }, []);

  React.useEffect(() => {
    void loadReaders();
  }, [loadReaders, refreshKey]);

  // Reader settings (Node path, limits) and the whole reader section only
  // matter once a plugin actually registers a reader. An error keeps the
  // section visible so the failure itself can be retried from the page.
  const showReaderSection = registeredReaders.length > 0 || readersError !== null;

  // The page-level mirror switch and update checks write settings immediately;
  // keep this page in step without overwriting fields the reader is editing.
  React.useEffect(() => {
    if (!pluginSettings) {
      return;
    }
    setDraft((current) => {
      const next = { ...current };
      let changed = false;
      if (current.npmRegistry !== pluginSettings.npmRegistry) {
        next.npmRegistry = pluginSettings.npmRegistry;
        changed = true;
      }
      if (!settingsDirtyRef.current) {
        const hostIdleSleepEnabled = pluginSettings.hostIdleSleepEnabled
          ?? HOST_IDLE_SLEEP_DEFAULTS.enabled;
        const hostIdleSleepMinutes = hostIdleSleepMinutesOrDefault(
          pluginSettings.hostIdleSleepMinutes,
        );
        if (current.hostIdleSleepEnabled !== hostIdleSleepEnabled) {
          next.hostIdleSleepEnabled = hostIdleSleepEnabled;
          changed = true;
        }
        if (current.hostIdleSleepMinutes !== hostIdleSleepMinutes) {
          next.hostIdleSleepMinutes = hostIdleSleepMinutes;
          changed = true;
        }
        const autoUpdateEnabled = pluginSettings.autoUpdateEnabled ?? true;
        const autoUpdateIntervalHours = pluginSettings.autoUpdateIntervalHours ?? 24;
        if (current.autoUpdateEnabled !== autoUpdateEnabled) {
          next.autoUpdateEnabled = autoUpdateEnabled;
          changed = true;
        }
        if (current.autoUpdateIntervalHours !== autoUpdateIntervalHours) {
          next.autoUpdateIntervalHours = autoUpdateIntervalHours;
          changed = true;
        }
        const readerNodePath = pluginSettings.readerRuntimes?.node ?? '';
        if ((current.readerRuntimes?.node ?? '') !== readerNodePath) {
          next.readerRuntimes = {
            ...(current.readerRuntimes ?? {}),
            node: readerNodePath,
          };
          changed = true;
        }
        const readerMaxFileSizeMb = readerLimitOrDefault(
          pluginSettings.readerMaxFileSizeMb,
          READER_LIMIT_DEFAULTS.maxFileSizeMb,
        );
        if (
          readerLimitOrDefault(current.readerMaxFileSizeMb, READER_LIMIT_DEFAULTS.maxFileSizeMb)
            !== readerMaxFileSizeMb
        ) {
          next.readerMaxFileSizeMb = readerMaxFileSizeMb;
          changed = true;
        }
        const readerJobTimeoutSecs = readerLimitOrDefault(
          pluginSettings.readerJobTimeoutSecs,
          READER_LIMIT_DEFAULTS.jobTimeoutSecs,
        );
        if (
          readerLimitOrDefault(current.readerJobTimeoutSecs, READER_LIMIT_DEFAULTS.jobTimeoutSecs)
            !== readerJobTimeoutSecs
        ) {
          next.readerJobTimeoutSecs = readerJobTimeoutSecs;
          changed = true;
        }
        const readerIdleTimeoutSecs = readerLimitOrDefault(
          pluginSettings.readerIdleTimeoutSecs,
          READER_LIMIT_DEFAULTS.idleTimeoutSecs,
        );
        if (
          readerLimitOrDefault(current.readerIdleTimeoutSecs, READER_LIMIT_DEFAULTS.idleTimeoutSecs)
            !== readerIdleTimeoutSecs
        ) {
          next.readerIdleTimeoutSecs = readerIdleTimeoutSecs;
          changed = true;
        }
      }
      return changed ? next : current;
    });
    setSettings((current) => {
      if (!current) {
        return current;
      }
      const next = {
        ...current,
        npmRegistry: pluginSettings.npmRegistry,
        lastAutoUpdateCheckAt: pluginSettings.lastAutoUpdateCheckAt,
      };
      if (!settingsDirtyRef.current) {
        next.hostIdleSleepEnabled = pluginSettings.hostIdleSleepEnabled
          ?? HOST_IDLE_SLEEP_DEFAULTS.enabled;
        next.hostIdleSleepMinutes = hostIdleSleepMinutesOrDefault(
          pluginSettings.hostIdleSleepMinutes,
        );
        next.autoUpdateEnabled = pluginSettings.autoUpdateEnabled ?? true;
        next.autoUpdateIntervalHours = pluginSettings.autoUpdateIntervalHours ?? 24;
        next.readerRuntimes = { ...(pluginSettings.readerRuntimes ?? {}) };
        next.readerMaxFileSizeMb = readerLimitOrDefault(
          pluginSettings.readerMaxFileSizeMb,
          READER_LIMIT_DEFAULTS.maxFileSizeMb,
        );
        next.readerJobTimeoutSecs = readerLimitOrDefault(
          pluginSettings.readerJobTimeoutSecs,
          READER_LIMIT_DEFAULTS.jobTimeoutSecs,
        );
        next.readerIdleTimeoutSecs = readerLimitOrDefault(
          pluginSettings.readerIdleTimeoutSecs,
          READER_LIMIT_DEFAULTS.idleTimeoutSecs,
        );
      }
      return next;
    });
  }, [pluginSettings]);

  React.useEffect(() => {
    if (!isActive || !active) {
      return undefined;
    }
    let disposed = false;
    const tick = async () => {
      if (document.visibilityState === 'hidden' || reorderBusyRef.current) return;
      const [hostResult, bunResult, middlewareResult, hooksResult] =
        await Promise.allSettled([
          getPluginHostStatus(),
          getPluginBunStatus(),
          getPluginMiddlewareStates(),
          getPluginGatewayHookStates(),
        ]);
      if (disposed) return;
      if (hostResult.status === 'fulfilled') setHostStatus(hostResult.value);
      if (bunResult.status === 'fulfilled') {
        setBunStatus(bunResult.value);
        onBunStatusChange(bunResult.value);
      }
      // Middleware counters and hook stats move while the page is open; a
      // failed poll keeps the last good snapshot.
      if (middlewareResult.status === 'fulfilled') {
        setMiddlewareStates(middlewareResult.value);
      }
      if (hooksResult.status === 'fulfilled') {
        setGatewayHookStates(hooksResult.value);
      }
    };
    const timer = window.setInterval(() => void tick(), 5000);
    return () => {
      disposed = true;
      window.clearInterval(timer);
    };
  }, [active, isActive, onBunStatusChange]);

  const settingsDirty = Boolean(
    settings
    && (
      draft.bunManualPath !== settings.bunManualPath
      || draft.npmRegistry !== settings.npmRegistry
      || draft.followAppProxy !== settings.followAppProxy
      || (draft.hostIdleSleepEnabled ?? HOST_IDLE_SLEEP_DEFAULTS.enabled)
        !== (settings.hostIdleSleepEnabled ?? HOST_IDLE_SLEEP_DEFAULTS.enabled)
      || hostIdleSleepMinutesOrDefault(draft.hostIdleSleepMinutes)
        !== hostIdleSleepMinutesOrDefault(settings.hostIdleSleepMinutes)
      || (draft.autoUpdateEnabled ?? true) !== (settings.autoUpdateEnabled ?? true)
      || (draft.autoUpdateIntervalHours ?? 24) !== (settings.autoUpdateIntervalHours ?? 24)
      || (draft.readerRuntimes?.node ?? '').trim()
        !== (settings.readerRuntimes?.node ?? '').trim()
      || readerLimitOrDefault(draft.readerMaxFileSizeMb, READER_LIMIT_DEFAULTS.maxFileSizeMb)
        !== readerLimitOrDefault(settings.readerMaxFileSizeMb, READER_LIMIT_DEFAULTS.maxFileSizeMb)
      || readerLimitOrDefault(draft.readerJobTimeoutSecs, READER_LIMIT_DEFAULTS.jobTimeoutSecs)
        !== readerLimitOrDefault(settings.readerJobTimeoutSecs, READER_LIMIT_DEFAULTS.jobTimeoutSecs)
      || readerLimitOrDefault(draft.readerIdleTimeoutSecs, READER_LIMIT_DEFAULTS.idleTimeoutSecs)
        !== readerLimitOrDefault(settings.readerIdleTimeoutSecs, READER_LIMIT_DEFAULTS.idleTimeoutSecs)
    ),
  );
  settingsDirtyRef.current = settingsDirty;

  const handleRefreshAll = async () => {
    setRefreshingAll(true);
    try {
      const [succeeded] = await Promise.all([loadAll(), loadReaders()]);
      if (succeeded) {
        message.success(t('plugins.page.notice.refreshed'));
      }
    } finally {
      setRefreshingAll(false);
    }
  };

  const updateDraft = (patch: Partial<PluginSettings>) => {
    setDraft((current) => ({ ...current, ...patch }));
  };

  const handleBunPathChange = (value: string) => {
    updateDraft({ bunManualPath: value });
    // The probe verdict belongs to the previous path; never show it for new input.
    setProbeResult(null);
  };

  const handleReaderNodePathChange = (value: string) => {
    setDraft((current) => ({
      ...current,
      readerRuntimes: { ...(current.readerRuntimes ?? {}), node: value },
    }));
    // The verdict belongs to the previous path; never show it for new input.
    setNodeProbeResult(null);
  };

  const handleProbeReaderNodePath = async () => {
    const path = (draft.readerRuntimes?.node ?? '').trim();
    setNodeProbeBusy(true);
    setNodeProbeResult(null);
    try {
      const probe = await probePluginReaderRuntimePath('node', path);
      setNodeProbeResult(probe);
    } catch (probeError) {
      setNodeProbeResult({
        ok: false,
        version: null,
        resolvedPath: null,
        source: null,
        error: formatPluginError(probeError),
      });
    } finally {
      setNodeProbeBusy(false);
    }
  };

  const handleEnsureBun = async () => {
    setEnsureBusy(true);
    try {
      const nextStatus = await ensurePluginBun();
      setBunStatus(nextStatus);
      onBunStatusChange(nextStatus);
      if (nextStatus.available) {
        message.success(
          t('plugins.runtime.ensureSuccess', {
            version: nextStatus.version ?? nextStatus.expectedVersion,
          }),
        );
      } else {
        message.error(
          t('plugins.runtime.ensureFailed', {
            error: nextStatus.lastError ?? t('common.unknown'),
          }),
        );
      }
    } catch (ensureError) {
      message.error(
        t('plugins.runtime.ensureFailed', { error: formatPluginError(ensureError) }),
      );
    } finally {
      setEnsureBusy(false);
    }
  };

  const handleRecheckBun = async () => {
    try {
      const nextStatus = await getPluginBunStatus();
      setBunStatus(nextStatus);
      onBunStatusChange(nextStatus);
    } catch (checkError) {
      message.error(formatPluginError(checkError));
    }
  };

  const handleProbePath = async () => {
    const path = draft.bunManualPath.trim();
    if (!path) {
      setProbeResult({ ok: false, version: null, error: t('plugins.runtime.pathRequired') });
      return;
    }
    setProbeBusy(true);
    setProbeResult(null);
    try {
      const probe = await probePluginBunPath(path);
      setProbeResult(probe);
    } catch (probeError) {
      setProbeResult({ ok: false, version: null, error: formatPluginError(probeError) });
    } finally {
      setProbeBusy(false);
    }
  };

  const handleSaveSettings = async () => {
    setSaving(true);
    try {
      // An InputNumber cleared mid-edit yields `undefined` in the draft; send
      // the documented default instead of an accidental 0 ("unlimited").
      const payload: PluginSettings = {
        ...draft,
        hostIdleSleepEnabled: draft.hostIdleSleepEnabled ?? HOST_IDLE_SLEEP_DEFAULTS.enabled,
        hostIdleSleepMinutes: normalizeHostIdleSleepMinutes(draft.hostIdleSleepMinutes),
        readerMaxFileSizeMb: normalizeReaderLimit(
          draft.readerMaxFileSizeMb,
          READER_LIMIT_DEFAULTS.maxFileSizeMb,
        ),
        readerJobTimeoutSecs: normalizeReaderLimit(
          draft.readerJobTimeoutSecs,
          READER_LIMIT_DEFAULTS.jobTimeoutSecs,
        ),
        readerIdleTimeoutSecs: normalizeReaderLimit(
          draft.readerIdleTimeoutSecs,
          READER_LIMIT_DEFAULTS.idleTimeoutSecs,
        ),
      };
      const saved = await savePluginSettings(payload);
      setSettings(saved);
      setDraft(saved);
      onSettingsSaved(saved);
      message.success(t('plugins.runtime.settingsSaved'));
      // The Node.js override changes reader runtime readiness, so refresh both
      // the Bun status and the registered-reader list after saving.
      const [nextBunStatus] = await Promise.all([
        getPluginBunStatus(),
        loadReaders(),
      ]);
      setBunStatus(nextBunStatus);
      onBunStatusChange(nextBunStatus);
    } catch (saveError) {
      message.error(
        t('plugins.runtime.settingsSaveFailed', {
          error: formatPluginError(saveError),
        }),
      );
    } finally {
      setSaving(false);
    }
  };

  const handleCheckUpdates = async () => {
    try {
      const summary = await onCheckUpdates();
      const firstFailure = summary.items.find((item) => item.status === 'failed');
      if (summary.availableCount > 0 && summary.failedCount > 0) {
        message.warning(
          t('plugins.runtime.notice.checkUpdatesPartial', {
            available: summary.availableCount,
            failed: summary.failedCount,
          }),
        );
      } else if (summary.availableCount > 0) {
        message.info(
          t('plugins.runtime.notice.checkUpdatesAvailable', {
            count: summary.availableCount,
          }),
        );
      } else if (summary.failedCount > 0) {
        message.error(
          t('plugins.runtime.notice.checkUpdatesFailed', {
            error: firstFailure?.message || t('common.unknown'),
          }),
        );
      } else {
        message.success(t('plugins.runtime.notice.checkUpdatesUpToDate'));
      }
    } catch (checkError) {
      message.error(
        t('plugins.runtime.notice.checkUpdatesFailed', {
          error: formatPluginError(checkError),
        }),
      );
    }
  };

  const handleRestartHost = async () => {
    setHostBusy(true);
    try {
      const nextStatus = await restartPluginHost();
      setHostStatus(nextStatus);
      message.success(t('plugins.runtime.hostRestartSuccess'));
    } catch (restartError) {
      message.error(
        t('plugins.runtime.hostRestartFailed', {
          error: formatPluginError(restartError),
        }),
      );
    } finally {
      setHostBusy(false);
    }
  };

  const readerDisplayName = (reader: RegisteredPluginReader): string =>
    reader.pluginName || reader.packageName || reader.pluginId;

  const readerStatusClass = (tone: ReaderStatusTone): string => {
    if (tone === 'ok') {
      return `${styles.readerStatus} ${styles.readerStatusOk}`;
    }
    if (tone === 'warning') {
      return `${styles.readerStatus} ${styles.readerStatusWarning}`;
    }
    if (tone === 'error') {
      return `${styles.readerStatus} ${styles.readerStatusError}`;
    }
    return `${styles.readerStatus} ${styles.readerStatusMuted}`;
  };

  const readerTargetLabel = (target: ReaderTargetStatus): string => {
    if (target.status === 'active') {
      return t('plugins.runtime.readerTargetActive');
    }
    if (target.status === 'shadowed') {
      return t('plugins.runtime.readerTargetShadowed', {
        pluginId: target.shadowedByPluginId ?? '—',
      });
    }
    if (target.status === 'unsupported') {
      return t('plugins.runtime.readerTargetUnsupported');
    }
    return t('plugins.runtime.readerTargetDisabled');
  };

  /** First target a probe can sample: an effective one, else any supported one. */
  const readerProbeTarget = (
    reader: RegisteredPluginReader,
  ): { toolKey: string | null; sourceKind: string | null } => {
    const target = reader.activeTargets.find((item) => item.status === 'active')
      ?? reader.activeTargets.find((item) => item.status !== 'unsupported');
    return target
      ? { toolKey: target.toolKey, sourceKind: target.sourceKind }
      : { toolKey: null, sourceKind: null };
  };

  const handleProbeReader = async (reader: RegisteredPluginReader) => {
    const targetKey = readerOptionKey(reader.pluginId, reader.readerId);
    const { toolKey, sourceKind } = readerProbeTarget(reader);
    setReaderProbeBusyKey(targetKey);
    setReaderProbe(null);
    const readerLabel = `${readerDisplayName(reader)} / ${reader.readerId}`;
    try {
      const result = await probePluginReader({
        pluginId: reader.pluginId,
        readerId: reader.readerId,
        toolKey,
        sourceKind,
        limit: READER_PROBE_LIMIT,
      });
      setReaderProbe({ toolKey, sourceKind, readerLabel, result });
    } catch (probeError) {
      setReaderProbe({
        toolKey,
        sourceKind,
        readerLabel,
        result: {
          ok: false,
          stage: 'invoke',
          errorCode: null,
          errorMessage: formatPluginError(probeError),
          durationMs: 0,
          protocolVersion: null,
          capabilities: [],
          runtimePath: null,
          rootPaths: [],
          discoveredCount: 0,
          sampleEntries: [],
        },
      });
    } finally {
      setReaderProbeBusyKey(null);
    }
  };

  const renderReaderProbeResult = () => {
    if (!readerProbe) {
      return null;
    }
    const { result } = readerProbe;
    const errorMessage = result.errorMessage
      ? redactPluginLog(result.errorMessage)
      : '';
    return (
      <div
        className={`${styles.readerProbeResult} ${
          result.ok ? styles.readerProbeOk : styles.readerProbeError
        }`}
        role="status"
      >
        <div className={styles.readerProbeHeader}>
          {result.ok ? (
            <ShieldCheck size={14} aria-hidden="true" />
          ) : (
            <CircleAlert size={14} aria-hidden="true" />
          )}
          <span className={styles.readerProbeTitle}>
            {result.ok
              ? t('plugins.runtime.readerProbeOk')
              : t('plugins.runtime.readerProbeFailed')}
          </span>
          <span className={styles.readerProbeMeta}>
            {t('plugins.runtime.readerProbeStage', { stage: result.stage || '—' })}
          </span>
          <span className={styles.readerProbeMeta}>
            {t('plugins.runtime.readerProbeDuration', { ms: result.durationMs })}
          </span>
          <span className={styles.readerProbeMeta}>
            {t('plugins.runtime.readerProbeDiscovered', { count: result.discoveredCount })}
          </span>
          <span className={styles.readerProbeTarget}>{readerProbe.readerLabel}</span>
        </div>
        <div className={styles.readerProbeDetails}>
          {readerProbe.toolKey ? (
            <span>{readerProbe.toolKey} / {readerProbe.sourceKind}</span>
          ) : null}
          {result.runtimePath ? (
            <span>
              {t('plugins.runtime.readerProbeRuntime', { path: result.runtimePath })}
            </span>
          ) : null}
          {result.capabilities.length > 0 ? (
            <span>
              {t('plugins.runtime.readerProbeCapabilities', {
                capabilities: result.capabilities.join(' · '),
              })}
            </span>
          ) : null}
        </div>
        {!result.ok && (result.errorCode || errorMessage) ? (
          <div className={styles.readerProbeErrorLine}>
            {result.errorCode ? (
              <code className={styles.readerProbeErrorCode}>
                {t('plugins.runtime.readerProbeErrorCode', { code: result.errorCode })}
              </code>
            ) : null}
            {errorMessage ? <span>{errorMessage}</span> : null}
          </div>
        ) : null}
      </div>
    );
  };

  const handleReorder = async (
    orderedPluginIds: string[],
    index: number,
    direction: ReorderDirection,
  ) => {
    if (reorderBusyRef.current) return;
    const targetIndex = direction === 'up' ? index - 1 : index + 1;
    if (targetIndex < 0 || targetIndex >= orderedPluginIds.length) return;
    const currentId = orderedPluginIds[index];
    const targetId = orderedPluginIds[targetIndex];
    if (!currentId || !targetId || currentId === targetId) return;

    // Built-in agent rows are virtual plugin-center entries with no install
    // record; they never take part in the persisted order.
    const builtinPlugins = installedPlugins?.filter(
      (plugin) => plugin.sourceType === 'builtin',
    ) ?? [];
    const order = installedPlugins?.length
      ? installedPlugins
        .filter((plugin) => plugin.sourceType !== 'builtin')
        .map((plugin) => plugin.id)
      : [...orderedPluginIds];
    // A table can briefly name a plugin the installed list has not loaded yet.
    for (const pluginId of orderedPluginIds) {
      if (!order.includes(pluginId)) order.push(pluginId);
    }
    const currentPosition = order.indexOf(currentId);
    const targetPosition = order.indexOf(targetId);
    if (currentPosition < 0 || targetPosition < 0) return;
    order[currentPosition] = targetId;
    order[targetPosition] = currentId;

    reorderBusyRef.current = true;
    setReorderBusy(true);
    try {
      const updated = await reorderPlugins(order);
      // The backend only knows real install records; keep virtual built-ins in
      // front so the installed view does not lose them after a reorder.
      onPluginsReordered?.([...builtinPlugins, ...updated]);
      // Counters and the visible order come from the host, so re-read them
      // rather than guessing where the two rows landed.
      const [middlewareResult, hooksResult] = await Promise.allSettled([
        getPluginMiddlewareStates(),
        getPluginGatewayHookStates(),
      ]);
      if (middlewareResult.status === 'fulfilled') {
        setMiddlewareStates(middlewareResult.value);
      }
      if (hooksResult.status === 'fulfilled') {
        setGatewayHookStates(hooksResult.value);
      }
      message.success(t('plugins.runtime.reorderSuccess'));
    } catch (reorderError) {
      message.error(
        t('plugins.runtime.reorderFailed', { error: formatPluginError(reorderError) }),
      );
    } finally {
      reorderBusyRef.current = false;
      setReorderBusy(false);
    }
  };

  const bunSourceLabel = (source: string | null | undefined) => {
    if (source === 'manual') return t('plugins.runtime.bunSourceManual');
    if (source === 'managed') return t('plugins.runtime.bunSourceManaged');
    if (source === 'system') return t('plugins.runtime.bunSourceSystem');
    return t('plugins.runtime.bunSourceNone');
  };

  const updateIntervalOptions = React.useMemo(() => {
    const current = draft.autoUpdateIntervalHours ?? 24;
    return [...new Set([...UPDATE_INTERVAL_PRESETS, current])].sort((left, right) => left - right);
  }, [draft.autoUpdateIntervalHours]);

  const lastAutoUpdateCheckLabel = React.useMemo(() => {
    const value = settings?.lastAutoUpdateCheckAt;
    if (!value) {
      return t('plugins.runtime.lastAutoUpdateNever');
    }
    const date = new Date(value);
    if (Number.isNaN(date.getTime())) {
      return value;
    }
    return new Intl.DateTimeFormat(i18n.language, {
      dateStyle: 'medium',
      timeStyle: 'short',
    }).format(date);
  }, [i18n.language, settings?.lastAutoUpdateCheckAt, t]);

  const eventsLabel = (state: MiddlewareStateView) => {
    if (state.events == null) {
      return t('plugins.runtime.eventsAll');
    }
    return t('plugins.runtime.eventsCount', { count: state.events.length });
  };

  const formatHookMillis = (value: number) => {
    if (!Number.isFinite(value) || value <= 0) {
      return '0';
    }
    return value >= 10 ? value.toFixed(0) : value.toFixed(1);
  };

  const middlewarePluginOrder = React.useMemo(
    () => middlewareStates.map((state) => state.pluginId),
    [middlewareStates],
  );
  const hookPluginOrder = React.useMemo(
    () => gatewayHookStates.map((state) => state.pluginId),
    [gatewayHookStates],
  );

  /**
   * One compact order cell shared by both runtime tables: `#n` plus the two
   * arrows. Arrows only appear when the table has more than one row, and the
   * first/last row disables the arrow that would leave the table.
   */
  const renderOrderCell = (orderedPluginIds: string[], index: number) => (
    <td className={styles.orderCell}>
      <div className={styles.orderInner}>
        <span className={styles.orderIndex}>#{index + 1}</span>
        {orderedPluginIds.length > 1 ? (
          <span className={styles.orderActions}>
            <button
              type="button"
              className={styles.orderButton}
              title={t('plugins.runtime.moveUp')}
              aria-label={t('plugins.runtime.moveUp')}
              disabled={reorderBusy || index === 0}
              onClick={() => void handleReorder(orderedPluginIds, index, 'up')}
            >
              <ArrowUp size={13} aria-hidden="true" />
            </button>
            <button
              type="button"
              className={styles.orderButton}
              title={t('plugins.runtime.moveDown')}
              aria-label={t('plugins.runtime.moveDown')}
              disabled={reorderBusy || index === orderedPluginIds.length - 1}
              onClick={() => void handleReorder(orderedPluginIds, index, 'down')}
            >
              <ArrowDown size={13} aria-hidden="true" />
            </button>
          </span>
        ) : null}
      </div>
    </td>
  );

  const middlewareColumns: readonly RuntimeTableColumn<RuntimeMiddlewareColumnKey>[] = [
    {
      key: 'order',
      header: t('plugins.runtime.columns.order'),
      defaultWidth: 76,
      className: styles.orderCell,
    },
    {
      key: 'name',
      header: t('plugins.runtime.columns.name'),
      defaultWidth: 200,
      flexible: true,
    },
    {
      key: 'hooks',
      header: t('plugins.runtime.columns.hooks'),
      defaultWidth: 180,
    },
    {
      key: 'calls',
      header: t('plugins.runtime.columns.calls'),
      defaultWidth: 80,
      className: styles.numeric,
    },
    {
      key: 'avg',
      header: t('plugins.runtime.columns.avg'),
      defaultWidth: 92,
      className: styles.numeric,
    },
    {
      key: 'failures',
      header: t('plugins.runtime.columns.failures'),
      defaultWidth: 80,
      className: styles.numeric,
    },
    {
      key: 'dropped',
      header: t('plugins.runtime.columns.dropped'),
      defaultWidth: 80,
      className: styles.numeric,
    },
    {
      key: 'lastError',
      header: t('plugins.runtime.columns.lastError'),
      defaultWidth: 180,
      flexible: true,
    },
  ];

  const hookColumns: readonly RuntimeTableColumn<RuntimeHookColumnKey>[] = [
    {
      key: 'order',
      header: t('plugins.runtime.columns.order'),
      defaultWidth: 76,
      className: styles.orderCell,
    },
    {
      key: 'name',
      header: t('plugins.runtime.hookColumns.name'),
      defaultWidth: 220,
      flexible: true,
    },
    {
      key: 'calls',
      header: t('plugins.runtime.hookColumns.calls'),
      defaultWidth: 90,
      className: styles.numeric,
    },
    {
      key: 'failures',
      header: t('plugins.runtime.hookColumns.failures'),
      defaultWidth: 90,
      className: styles.numeric,
    },
    {
      key: 'avg',
      header: t('plugins.runtime.hookColumns.avg'),
      defaultWidth: 100,
      className: styles.numeric,
    },
    {
      key: 'lastOutcome',
      header: t('plugins.runtime.hookColumns.lastOutcome'),
      defaultWidth: 160,
    },
  ];

  const readerColumns: readonly RuntimeTableColumn<RuntimeReaderColumnKey>[] = [
    {
      key: 'reader',
      header: t('plugins.runtime.readerColumns.reader'),
      defaultWidth: 200,
      flexible: true,
    },
    {
      key: 'plugin',
      header: t('plugins.runtime.readerColumns.plugin'),
      defaultWidth: 140,
    },
    {
      key: 'runtime',
      header: t('plugins.runtime.readerColumns.runtime'),
      defaultWidth: 140,
    },
    {
      key: 'targets',
      header: t('plugins.runtime.readerColumns.targets'),
      defaultWidth: 160,
    },
    {
      key: 'actions',
      header: t('plugins.runtime.readerColumns.actions'),
      defaultWidth: 120,
      className: styles.numeric,
    },
  ];

  const middlewareScrollX = computeResizableTableScrollX<RuntimeMiddlewareColumnKey>(
    middlewareColumns,
    middlewareColumnWidths,
    RUNTIME_MIDDLEWARE_COLUMN_WIDTH_SPECS,
    RUNTIME_MIDDLEWARE_TABLE_MIN_SCROLL_X,
  );
  const hookScrollX = computeResizableTableScrollX<RuntimeHookColumnKey>(
    hookColumns,
    hookColumnWidths,
    RUNTIME_HOOK_COLUMN_WIDTH_SPECS,
    RUNTIME_HOOK_TABLE_MIN_SCROLL_X,
  );
  const readerScrollX = computeResizableTableScrollX<RuntimeReaderColumnKey>(
    readerColumns,
    readerColumnWidths,
    RUNTIME_READER_COLUMN_WIDTH_SPECS,
    RUNTIME_READER_TABLE_MIN_SCROLL_X,
  );

  if (loading && !bunStatus && !hostStatus) {
    return (
      <div className={styles.loading}>
        <Loader2 size={16} className={styles.spin} aria-hidden="true" />
        <span>{t('common.loading')}</span>
      </div>
    );
  }

  return (
    <div className={styles.view}>
      {error ? (
        <div className={styles.errorNotice} role="alert">{error}</div>
      ) : null}

      <div className={styles.runtimeCard}>
        <div className={styles.runtimeTop}>
          <span className={styles.runtimeIcon}>
            <Cpu size={18} aria-hidden="true" />
          </span>
          <div className={styles.runtimeInfo}>
            <span className={styles.runtimeTitle}>{t('plugins.runtime.bunTitle')}</span>
            <span
              className={styles.runtimePath}
              title={bunStatus?.path || bunStatus?.managedPath || undefined}
            >
              {bunStatus?.path || bunStatus?.managedPath || t('plugins.runtime.bunMissing')}
            </span>
            <div className={styles.runtimeMeta}>
              <span>
                {t('plugins.runtime.bunSource')}: {bunSourceLabel(bunStatus?.source)}
              </span>
              {bunStatus?.version ? (
                <span>{t('plugins.runtime.bunVersion')}: {bunStatus.version}</span>
              ) : null}
              <span>
                {t('plugins.runtime.bunExpected')}: {bunStatus?.expectedVersion ?? '—'}
              </span>
              {bunStatus?.downloading ? (
                <span className={styles.runtimeWarning}>
                  {t('plugins.runtime.bunDownloading')}
                </span>
              ) : null}
            </div>
          </div>
          <div className={styles.runtimeActions}>
            <button
              type="button"
              className={styles.actionButton}
              disabled={refreshingAll || loading}
              onClick={() => void handleRefreshAll()}
            >
              <RefreshCw
                size={14}
                className={refreshingAll || loading ? styles.spin : undefined}
                aria-hidden="true"
              />
              <span>{t('plugins.runtime.refreshAll')}</span>
            </button>
            <button
              type="button"
              className={styles.actionButton}
              onClick={() => void handleRecheckBun()}
            >
              <ShieldCheck size={14} aria-hidden="true" />
              <span>{t('plugins.runtime.recheck')}</span>
            </button>
            {bunStatus?.available ? null : (
              <button
                type="button"
                className={`${styles.actionButton} ${styles.actionButtonPrimary}`}
                disabled={ensureBusy || bunStatus?.downloading}
                onClick={() => void handleEnsureBun()}
              >
                {ensureBusy || bunStatus?.downloading ? (
                  <Loader2 size={14} className={styles.spin} aria-hidden="true" />
                ) : (
                  <Download size={14} aria-hidden="true" />
                )}
                <span>{t('plugins.runtime.download')}</span>
              </button>
            )}
          </div>
        </div>

        {bunStatus?.lastError ? (
          <div className={styles.inlineError}>{bunStatus.lastError}</div>
        ) : null}

        <div className={styles.divider} />

        <div className={styles.hostRow}>
          <span
            className={`${styles.statusDot} ${hostStatus?.running ? styles.statusOk : styles.statusMuted}`}
            aria-hidden="true"
          />
          <span className={styles.hostName}>{t('plugins.runtime.hostTitle')}</span>
          <span>{hostStatus?.running ? t('plugins.runtime.hostRunning') : t('plugins.runtime.hostStopped')}</span>
          {hostStatus?.running && hostStatus.pid != null ? (
            <span className={styles.hostMeta}>
              {t('plugins.runtime.hostPid', { pid: hostStatus.pid })}
            </span>
          ) : null}
          {hostStatus ? (
            <>
              <span className={styles.hostMeta}>
                {t('plugins.runtime.hostPending', { count: hostStatus.pendingRequests })}
              </span>
              <span className={styles.hostMeta}>
                {t('plugins.runtime.hostCrashes', { count: hostStatus.crashes })}
              </span>
            </>
          ) : null}
          {hostStatus?.circuitOpen ? (
            <span className={styles.runtimeError}>{t('plugins.runtime.hostCircuit')}</span>
          ) : null}
          {hostStatus && hostStatus.retryInMillis > 0 ? (
            <span className={styles.runtimeWarning}>
              {t('plugins.runtime.hostRetry', { ms: hostStatus.retryInMillis })}
            </span>
          ) : null}
          <button
            type="button"
            className={styles.hostRestartButton}
            disabled={hostBusy}
            onClick={() => void handleRestartHost()}
          >
            {hostBusy ? (
              <Loader2 size={14} className={styles.spin} aria-hidden="true" />
            ) : (
              <RotateCcw size={14} aria-hidden="true" />
            )}
            <span>{t('plugins.runtime.hostRestart')}</span>
          </button>
        </div>

        {hostStatus?.lastError ? (
          <div className={styles.inlineError}>{hostStatus.lastError}</div>
        ) : null}
      </div>

      <div className={styles.settingsCard}>
        <div className={styles.settingsHeader}>
          <h3>{t('plugins.runtime.settingsTitle')}</h3>
          <span className={styles.settingsHint}>{t('plugins.runtime.settingsHint')}</span>
        </div>

        <div className={styles.settingRows}>
          <div className={styles.settingRow}>
            <div className={styles.settingInfo}>
              <span className={styles.settingTitle}>{t('plugins.runtime.npmRegistry')}</span>
              <span
                className={styles.settingDesc}
                title={t('plugins.runtime.npmRegistryHint')}
              >
                {t('plugins.runtime.npmRegistryHint')}
              </span>
            </div>
            <div className={styles.settingControlRow}>
              <Input
                value={draft.npmRegistry}
                onChange={(event) => updateDraft({ npmRegistry: event.target.value })}
                placeholder="https://registry.npmjs.org"
                className={styles.settingInput}
              />
              <span className={styles.settingInlineGroup}>
                <span className={styles.settingInlineLabel}>
                  {t('plugins.runtime.chinaMirror')}
                </span>
                <AppSwitch
                  size="sm"
                  checked={isChinaMirrorRegistry(draft.npmRegistry)}
                  loading={chinaMirrorBusy}
                  disabled={chinaMirrorBusy || !pluginSettings}
                  ariaLabel={t('plugins.runtime.chinaMirror')}
                  onChange={onToggleChinaMirror}
                />
                <FieldHelp text={t('plugins.runtime.chinaMirrorHint')} />
              </span>
            </div>
          </div>

          <div className={styles.settingRow}>
            <div className={styles.settingInfo}>
              <span className={styles.settingTitle}>
                {t('plugins.runtime.autoUpdate')}
                <FieldHelp text={t('plugins.runtime.autoUpdateHint')} />
              </span>
              <span
                className={styles.settingDesc}
                title={t('plugins.runtime.updateIntervalHint')}
              >
                {t('plugins.runtime.updateIntervalHint')}
              </span>
            </div>
            <div className={styles.settingControlRow}>
              <AppSwitch
                size="sm"
                checked={draft.autoUpdateEnabled ?? true}
                ariaLabel={t('plugins.runtime.autoUpdate')}
                onChange={(checked) => updateDraft({ autoUpdateEnabled: checked })}
              />
              <Select
                value={draft.autoUpdateIntervalHours ?? 24}
                disabled={!(draft.autoUpdateEnabled ?? true)}
                className={styles.settingSelect}
                aria-label={t('plugins.runtime.updateInterval')}
                options={updateIntervalOptions.map((hours) => ({
                  value: hours,
                  label: t('plugins.runtime.updateIntervalHours', { hours }),
                }))}
                onChange={(hours) => updateDraft({ autoUpdateIntervalHours: hours })}
              />
              <span className={styles.settingInlineNote}>
                {t('plugins.runtime.lastAutoUpdateCheck')}: {lastAutoUpdateCheckLabel}
              </span>
            </div>
          </div>

          <div className={styles.settingRow}>
            <div className={styles.settingInfo}>
              <span className={styles.settingTitle}>{t('plugins.runtime.bunManualPath')}</span>
              <span
                className={styles.settingDesc}
                title={t('plugins.runtime.bunManualHint')}
              >
                {t('plugins.runtime.bunManualHint')}
              </span>
            </div>
            <div className={styles.settingField}>
              <div className={styles.settingFieldRow}>
                <Input
                  value={draft.bunManualPath}
                  onChange={(event) => handleBunPathChange(event.target.value)}
                  placeholder={t('plugins.runtime.bunManualPlaceholder')}
                  className={styles.settingInput}
                />
                <button
                  type="button"
                  className={styles.actionButton}
                  disabled={probeBusy}
                  onClick={() => void handleProbePath()}
                >
                  {probeBusy ? (
                    <Loader2 size={14} className={styles.spin} aria-hidden="true" />
                  ) : (
                    <ShieldCheck size={14} aria-hidden="true" />
                  )}
                  <span>{t('plugins.runtime.probe')}</span>
                </button>
              </div>
              {probeResult ? (
                <div
                  className={`${styles.probeResult} ${probeResult.ok ? styles.probeOk : styles.probeError}`}
                >
                  {probeResult.ok
                    ? t('plugins.runtime.probeOk', {
                      runtime: 'Bun',
                      version: probeResult.version ?? '',
                    })
                    : t('plugins.runtime.probeFailed', {
                      error: probeResult.error ?? t('common.unknown'),
                    })}
                </div>
              ) : null}
            </div>
          </div>

          <div className={styles.settingRow}>
            <div className={styles.settingInfo}>
              <span className={styles.settingTitle}>
                {t('plugins.runtime.hostIdleSleep')}
                <FieldHelp text={t('plugins.runtime.hostIdleSleepHint')} />
              </span>
              <span
                className={styles.settingDesc}
                title={t('plugins.runtime.hostIdleSleepMinutes')}
              >
                {t('plugins.runtime.hostIdleSleepMinutes')}
              </span>
            </div>
            <div className={styles.settingControlRow}>
              <AppSwitch
                size="sm"
                checked={draft.hostIdleSleepEnabled ?? HOST_IDLE_SLEEP_DEFAULTS.enabled}
                ariaLabel={t('plugins.runtime.hostIdleSleep')}
                onChange={(checked) => updateDraft({ hostIdleSleepEnabled: checked })}
              />
              <InputNumber
                min={HOST_IDLE_SLEEP_DEFAULTS.minMinutes}
                max={HOST_IDLE_SLEEP_DEFAULTS.maxMinutes}
                step={5}
                precision={0}
                disabled={!(draft.hostIdleSleepEnabled ?? HOST_IDLE_SLEEP_DEFAULTS.enabled)}
                value={hostIdleSleepMinutesOrDefault(draft.hostIdleSleepMinutes)}
                onChange={(value) => updateDraft({
                  hostIdleSleepMinutes: typeof value === 'number' ? value : undefined,
                })}
                className={styles.settingNumberInput}
                aria-label={t('plugins.runtime.hostIdleSleepMinutes')}
              />
              <span className={styles.settingInlineNote}>
                {t('plugins.runtime.hostIdleSleepMinutesRange')}
              </span>
            </div>
          </div>

          {showReaderSection ? (
            <>
          <div className={styles.settingRow}>
            <div className={styles.settingInfo}>
              <span className={styles.settingTitle}>{t('plugins.runtime.readerNodePath')}</span>
              <span
                className={styles.settingDesc}
                title={t('plugins.runtime.readerNodeHint')}
              >
                {t('plugins.runtime.readerNodeHint')}
              </span>
            </div>
            <div className={styles.settingField}>
              <div className={styles.settingFieldRow}>
                <Input
                  value={draft.readerRuntimes?.node ?? ''}
                  onChange={(event) => handleReaderNodePathChange(event.target.value)}
                  placeholder={t('plugins.runtime.readerNodePlaceholder')}
                  className={styles.settingInput}
                />
                <button
                  type="button"
                  className={styles.actionButton}
                  disabled={nodeProbeBusy}
                  onClick={() => void handleProbeReaderNodePath()}
                >
                  {nodeProbeBusy ? (
                    <Loader2 size={14} className={styles.spin} aria-hidden="true" />
                  ) : (
                    <ShieldCheck size={14} aria-hidden="true" />
                  )}
                  <span>{t('plugins.runtime.probe')}</span>
                </button>
              </div>
              {nodeProbeResult ? (
                <div
                  className={`${styles.probeResult} ${nodeProbeResult.ok ? styles.probeOk : styles.probeError}`}
                >
                  {nodeProbeResult.ok
                    ? nodeProbeResult.source === 'system'
                      ? t('plugins.runtime.readerNodeProbeSystem', {
                        version: nodeProbeResult.version ?? '',
                        path: nodeProbeResult.resolvedPath ?? '',
                      })
                      : t('plugins.runtime.probeOk', {
                        runtime: 'Node.js',
                        version: nodeProbeResult.version ?? '',
                      })
                    : t('plugins.runtime.probeFailed', {
                      error: nodeProbeResult.error ?? t('common.unknown'),
                    })}
                </div>
              ) : null}
            </div>
          </div>

          <div className={styles.settingRow}>
            <div className={`${styles.settingInfo} ${styles.settingInfoFlush}`}>
              <span className={styles.settingTitle}>{t('plugins.runtime.readerLimitsTitle')}</span>
              <span
                className={styles.settingDesc}
                title={t('plugins.runtime.readerLimitsHint')}
              >
                {t('plugins.runtime.readerLimitsHint')}
              </span>
            </div>
            <div className={styles.settingField}>
              <div className={styles.readerLimitGrid}>
                <label className={styles.readerLimitField}>
                  <span className={styles.readerLimitLabel}>
                    {t('plugins.runtime.readerMaxFileSize')}
                  </span>
                  <InputNumber
                    min={0}
                    max={4096}
                    step={64}
                    precision={0}
                    value={readerLimitOrDefault(
                      draft.readerMaxFileSizeMb,
                      READER_LIMIT_DEFAULTS.maxFileSizeMb,
                    )}
                    onChange={(value) => updateDraft({
                      readerMaxFileSizeMb: typeof value === 'number' ? value : undefined,
                    })}
                    className={styles.readerLimitInput}
                    aria-label={t('plugins.runtime.readerMaxFileSize')}
                  />
                  <span className={styles.settingNote}>
                    {t('plugins.runtime.readerMaxFileSizeHint')}
                  </span>
                </label>
                <label className={styles.readerLimitField}>
                  <span className={styles.readerLimitLabel}>
                    {t('plugins.runtime.readerJobTimeout')}
                  </span>
                  <InputNumber
                    min={0}
                    max={7200}
                    step={60}
                    precision={0}
                    value={readerLimitOrDefault(
                      draft.readerJobTimeoutSecs,
                      READER_LIMIT_DEFAULTS.jobTimeoutSecs,
                    )}
                    onChange={(value) => updateDraft({
                      readerJobTimeoutSecs: typeof value === 'number' ? value : undefined,
                    })}
                    className={styles.readerLimitInput}
                    aria-label={t('plugins.runtime.readerJobTimeout')}
                  />
                  <span className={styles.settingNote}>
                    {t('plugins.runtime.readerJobTimeoutHint')}
                  </span>
                </label>
                <label className={styles.readerLimitField}>
                  <span className={styles.readerLimitLabel}>
                    {t('plugins.runtime.readerIdleTimeout')}
                  </span>
                  <InputNumber
                    min={10}
                    max={600}
                    step={10}
                    precision={0}
                    value={readerLimitOrDefault(
                      draft.readerIdleTimeoutSecs,
                      READER_LIMIT_DEFAULTS.idleTimeoutSecs,
                    )}
                    onChange={(value) => updateDraft({
                      readerIdleTimeoutSecs: typeof value === 'number' ? value : undefined,
                    })}
                    className={styles.readerLimitInput}
                    aria-label={t('plugins.runtime.readerIdleTimeout')}
                  />
                  <span className={styles.settingNote}>
                    {t('plugins.runtime.readerIdleTimeoutHint')}
                  </span>
                </label>
              </div>
            </div>
          </div>
            </>
          ) : null}

          <div className={styles.settingRow}>
            <div className={styles.settingInfo}>
              <span className={styles.settingTitle}>
                {t('plugins.runtime.followAppProxy')}
              </span>
              <span
                className={styles.settingDesc}
                title={t('plugins.runtime.followAppProxyHint')}
              >
                {t('plugins.runtime.followAppProxyHint')}
              </span>
            </div>
            <div className={styles.settingControlRow}>
              <AppSwitch
                size="sm"
                checked={draft.followAppProxy}
                ariaLabel={t('plugins.runtime.followAppProxy')}
                onChange={(checked) => updateDraft({ followAppProxy: checked })}
              />
            </div>
          </div>
        </div>

        <div className={styles.formActions}>
          <button
            type="button"
            className={styles.actionButton}
            disabled={checkingUpdates || saving}
            onClick={() => void handleCheckUpdates()}
          >
            <RefreshCw
              size={14}
              className={checkingUpdates ? styles.spin : undefined}
              aria-hidden="true"
            />
            <span>{t('plugins.runtime.checkUpdatesNow')}</span>
          </button>
          <button
            type="button"
            className={`${styles.actionButton} ${styles.actionButtonPrimary}`}
            disabled={!settingsDirty || saving || checkingUpdates}
            onClick={() => void handleSaveSettings()}
          >
            {saving ? (
              <Loader2 size={14} className={styles.spin} aria-hidden="true" />
            ) : (
              <Save size={14} aria-hidden="true" />
            )}
            <span>{t('plugins.runtime.saveSettings')}</span>
          </button>
        </div>
      </div>

      <div className={styles.section}>
        <div className={styles.sectionHeader}>
          <h3>{t('plugins.runtime.middlewareTitle')}</h3>
          <span className={styles.sectionHint}>
            {t('plugins.runtime.middlewareCount', { count: middlewareStates.length })}
          </span>
          <span className={styles.sectionHint}>
            {t('plugins.runtime.middlewareOrderHint')}
          </span>
        </div>

        {middlewareStates.length === 0 ? (
          <div className={styles.middlewareEmptyCard}>
            {t('plugins.runtime.middlewareEmpty')}
          </div>
        ) : (
          <div className={styles.tableCard}>
            <table
              className={styles.statsTable}
              style={{ minWidth: middlewareScrollX }}
            >
              {renderResizableRuntimeTableChrome(
                middlewareColumns,
                middlewareColumnWidths,
                middlewareResizingKey,
                startMiddlewareResize,
                resetMiddlewareColumnWidth,
              )}
              <tbody>
                {middlewareStates.map((state, index) => {
                  const lastError = state.lastError || state.loadError || '';
                  return (
                    <tr key={state.pluginId}>
                      {renderOrderCell(middlewarePluginOrder, index)}
                      <td>
                        <div className={styles.identity}>
                          <span className={styles.identityName} title={state.name || state.spec}>
                            {state.name || state.spec}
                          </span>
                          <span className={styles.identityMeta}>
                            {state.spec}
                            {' · '}
                            {eventsLabel(state)}
                          </span>
                        </div>
                      </td>
                      <td>
                        {state.hooks.length > 0 ? (
                          <div className={styles.hookList}>
                            {state.hooks.map((hook) => (
                              <span key={hook} className={styles.hook}>{hook}</span>
                            ))}
                          </div>
                        ) : (
                          <span className={styles.muted}>{t('plugins.runtime.hooksEmpty')}</span>
                        )}
                      </td>
                      <td className={styles.numeric}>{state.calls}</td>
                      <td className={styles.numeric}>{formatMicroseconds(state.avgMicros)}</td>
                      <td className={styles.numeric}>{state.failures}</td>
                      <td className={styles.numeric}>{state.usageDropped}</td>
                      <td>
                        <span className={styles.errorCell} title={lastError}>
                          {lastError || '—'}
                        </span>
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </div>
        )}
      </div>

      {gatewayHookStates.length > 0 ? (
        <div className={styles.section}>
          <div className={styles.sectionHeader}>
            <h3>{t('plugins.runtime.hooksTitle')}</h3>
            <span className={styles.sectionHint}>
              {t('plugins.runtime.hooksCount', { count: gatewayHookStates.length })}
            </span>
            <span className={styles.sectionHint}>
              {t('plugins.runtime.gatewayHookOrderHint')}
            </span>
          </div>
          <div className={styles.tableCard}>
            <table
              className={styles.statsTable}
              style={{ minWidth: hookScrollX }}
            >
              {renderResizableRuntimeTableChrome(
                hookColumns,
                hookColumnWidths,
                hookResizingKey,
                startHookResize,
                resetHookColumnWidth,
              )}
              <tbody>
                {gatewayHookStates.map((state, index) => (
                  <tr key={`${state.pluginId}:${state.pluginSpec}`}>
                    {renderOrderCell(hookPluginOrder, index)}
                    <td>
                      <div className={styles.identity}>
                        <span
                          className={styles.identityName}
                          title={state.pluginName || state.pluginSpec}
                        >
                          {state.pluginName || state.pluginSpec}
                        </span>
                        <span className={styles.identityMeta}>{state.pluginSpec}</span>
                      </div>
                    </td>
                    <td className={styles.numeric}>{state.calls}</td>
                    <td className={styles.numeric}>{state.failures}</td>
                    <td className={styles.numeric}>{formatHookMillis(state.avgMillis)}</td>
                    <td>
                      <span className={styles.hook}>{state.lastOutcome || '—'}</span>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        </div>
      ) : null}

      {showReaderSection ? (
        <div className={styles.section}>
          <div className={styles.sectionHeader}>
            <h3>{t('plugins.runtime.readersTitle')}</h3>
            <span className={styles.sectionHint}>
              {t('plugins.runtime.readersRegistered', { count: registeredReaders.length })}
            </span>
            <span className={styles.sectionHint}>
              {t('plugins.runtime.readersSwitchHint')}
            </span>
          </div>

          {readersError ? (
            <div className={styles.readerNotice} role="alert">
              <CircleAlert size={13} aria-hidden="true" />
              <span>{t('plugins.runtime.readersLoadFailed', { error: readersError })}</span>
              <button
                type="button"
                className={styles.readerNoticeButton}
                disabled={readersLoading}
                onClick={() => void loadReaders()}
              >
                {t('common.retry')}
              </button>
            </div>
          ) : null}

          {registeredReaders.length > 0 ? (
            <div className={styles.tableCard}>
              <table
                className={styles.statsTable}
                style={{ minWidth: readerScrollX }}
              >
                {renderResizableRuntimeTableChrome(
                  readerColumns,
                  readerColumnWidths,
                  readerResizingKey,
                  startReaderResize,
                  resetReaderColumnWidth,
                )}
                <tbody>
                  {registeredReaders.map((reader) => {
                    const key = readerOptionKey(reader.pluginId, reader.readerId);
                    const probing = readerProbeBusyKey === key;
                    return (
                      <tr key={key}>
                        <td>
                          <div className={styles.readerIdentity}>
                            <span
                              className={styles.readerIdentityName}
                              title={readerDisplayName(reader)}
                            >
                              {readerDisplayName(reader)}
                            </span>
                            <span className={styles.readerIdentityMeta}>
                              <code className={styles.readerCode}>{reader.readerId}</code>
                              {' · '}
                              {reader.entry}
                            </span>
                          </div>
                        </td>
                        <td>
                          <div className={styles.readerStatusCell}>
                            <span className={readerStatusClass(
                              reader.pluginEnabled ? 'ok' : 'muted',
                            )}>
                              {reader.pluginEnabled
                                ? t('plugins.runtime.readerPluginEnabled')
                                : t('plugins.runtime.readerPluginDisabled')}
                            </span>
                            <span className={styles.readerIdentityMeta}>
                              {t('plugins.runtime.readerPluginSwitchHint')}
                            </span>
                          </div>
                        </td>
                        <td>
                          <div className={styles.readerStatusCell}>
                            <span className={readerStatusClass(
                              reader.runtimeAvailable ? 'ok' : 'warning',
                            )}>
                              {reader.runtimeAvailable
                                ? t('plugins.runtime.readerRuntimeReady')
                                : t('plugins.runtime.readerRuntimeMissing')}
                            </span>
                            <span className={styles.readerIdentityMeta}>{reader.runtime}</span>
                          </div>
                        </td>
                        <td>
                          {reader.activeTargets.length > 0 ? (
                            <div className={styles.readerTargetList}>
                              {reader.activeTargets.map((target) => (
                                <span
                                  key={`${target.toolKey}:${target.sourceKind}`}
                                  className={`${styles.readerTargetItem} ${
                                    readerStatusClass(readerTargetTone(target.status))
                                  }`}
                                  title={readerTargetLabel(target)}
                                >
                                  <code className={styles.readerCode}>
                                    {target.toolKey}/{target.sourceKind}
                                  </code>
                                  <span>{readerTargetLabel(target)}</span>
                                </span>
                              ))}
                            </div>
                          ) : (
                            <span className={styles.muted}>
                              {t('plugins.runtime.readerTargetsEmpty')}
                            </span>
                          )}
                        </td>
                        <td className={styles.numeric}>
                          <button
                            type="button"
                            className={styles.actionButton}
                            disabled={probing}
                            onClick={() => void handleProbeReader(reader)}
                          >
                            {probing ? (
                              <Loader2 size={14} className={styles.spin} aria-hidden="true" />
                            ) : (
                              <Play size={14} aria-hidden="true" />
                            )}
                            <span>{t('plugins.runtime.readerProbe')}</span>
                          </button>
                        </td>
                      </tr>
                    );
                  })}
                </tbody>
              </table>
            </div>
          ) : null}

          {renderReaderProbeResult()}
        </div>
      ) : null}

      <PluginPanelSlot
        slot="settings"
        panels={panels ?? []}
        active={active}
        theme={bridgeTheme}
        installedPlugins={installedPlugins ?? []}
        onOptionsChanged={onPanelOptionsChanged}
        onOpenInstall={onOpenInstall}
      />

      <div className={styles.runtimeFooter}>
        <Activity size={13} aria-hidden="true" />
        <span>{t('plugins.runtime.autoRefreshHint')}</span>
      </div>
    </div>
  );
};

export default PluginRuntimeView;
