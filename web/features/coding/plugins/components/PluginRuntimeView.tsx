import React from 'react';
import { App, Input, InputNumber, Select, Switch } from 'antd';
import {
  Activity,
  ArrowDown,
  ArrowUp,
  CircleAlert,
  Cpu,
  Download,
  Link2,
  Loader2,
  Play,
  RefreshCw,
  RotateCcw,
  Save,
  ShieldCheck,
} from 'lucide-react';
import { useTranslation } from 'react-i18next';
import { useKeepAlive } from '@/components/layout/KeepAliveOutlet';
import {
  clearPluginReaderBinding,
  ensurePluginBun,
  getPluginBunStatus,
  getPluginGatewayHookStates,
  getPluginHostStatus,
  getPluginMiddlewareStates,
  getPluginSettings,
  listPluginReaderBindings,
  listPluginReaders,
  probePluginBunPath,
  probePluginReader,
  probePluginReaderRuntimePath,
  reorderPlugins,
  restartPluginHost,
  savePluginSettings,
  setPluginReaderBinding,
  type BunHostStatus,
  type BunPathProbe,
  type BunRuntimeStatus,
  type GatewayHookStateDto,
  type InstalledPluginRecord,
  type MiddlewareStateView,
  type PluginSettings,
  type PluginUpdateSummary,
  type ReaderBindingRecord,
  type ReaderProbeResult,
  type ReaderRuntimePathProbe,
  type RegisteredPluginPanel,
  type RegisteredPluginReader,
} from '@/services';
import { listPluginAgents, type AgentCliInfo } from '@/services/pluginAgentsApi';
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

const DEFAULT_PLUGIN_SETTINGS: PluginSettings = {
  bunManualPath: '',
  readerRuntimes: {},
  readerMaxFileSizeMb: READER_LIMIT_DEFAULTS.maxFileSizeMb,
  readerJobTimeoutSecs: READER_LIMIT_DEFAULTS.jobTimeoutSecs,
  readerIdleTimeoutSecs: READER_LIMIT_DEFAULTS.idleTimeoutSecs,
  npmRegistry: 'https://registry.npmjs.org',
  followAppProxy: true,
  providerAutoCheckin: {},
  autoUpdateEnabled: false,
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

/** The presets offered by the interval picker; a custom backend value is added on top. */
const UPDATE_INTERVAL_PRESETS = [6, 12, 24, 72, 168];

/** Stable source kinds a reader binding can target. */
const READER_SOURCE_KINDS = ['transcript', 'dynamic_model_labels'] as const;

type ReaderSourceKind = (typeof READER_SOURCE_KINDS)[number];

/**
 * Tools the host can actually resolve for each source kind. This mirrors
 * `session_import::validate_reader_target`; offering a tool the importer
 * cannot serve would let the UI submit a binding the backend rejects.
 */
const READER_HOST_TARGETS: Record<ReaderSourceKind, readonly string[]> = {
  transcript: ['qodercli', 'qodercli_cn', 'claude', 'gemini'],
  dynamic_model_labels: ['qodercli', 'qodercli_cn'],
};

/** Built-in host targets plus the active plugin agents allowed on each kind. */
type ReaderHostTargets = Record<ReaderSourceKind, readonly string[]>;

/**
 * Whether a reader's manifest covers one host target.
 *
 * Selectors are persisted lower-case; comparing case-insensitively keeps
 * hand-written manifests from silently disappearing from the picker. Dynamic
 * `agent:<id>` targets also accept the `agent:*` and `*` wildcards, matching
 * the backend `PluginReaderManifest::supports_target`.
 */
const readerSupportsTarget = (
  reader: RegisteredPluginReader,
  sourceKind: string,
  toolKey: string,
): boolean => {
  const normalizedSourceKind = sourceKind.trim().toLowerCase();
  const normalizedToolKey = toolKey.trim().toLowerCase();
  const agentTarget = normalizedToolKey.startsWith('agent:');
  return reader.supports.some((support) => {
    if (support.sourceKind.trim().toLowerCase() !== normalizedSourceKind) {
      return false;
    }
    const tools = support.tools ?? [];
    if (!tools.length) {
      return true;
    }
    return tools.some((tool) => {
      const normalized = tool.trim().toLowerCase();
      return normalized === normalizedToolKey
        || (agentTarget && (normalized === '*' || normalized === 'agent:*'));
    });
  });
};

/** Source kinds the selected reader can serve; all host kinds when none is picked. */
const readerSourceKindOptions = (
  reader: RegisteredPluginReader | null,
  hostTargets: ReaderHostTargets,
): ReaderSourceKind[] => {
  if (!reader) {
    return [...READER_SOURCE_KINDS];
  }
  return READER_SOURCE_KINDS.filter((sourceKind) =>
    hostTargets[sourceKind].some((toolKey) =>
      readerSupportsTarget(reader, sourceKind, toolKey),
    ));
};

/** Tools the selected reader can serve for one source kind. */
const readerToolKeyOptions = (
  reader: RegisteredPluginReader | null,
  sourceKind: ReaderSourceKind,
  hostTargets: ReaderHostTargets,
): readonly string[] => {
  const hostTools = hostTargets[sourceKind];
  return reader
    ? hostTools.filter((toolKey) => readerSupportsTarget(reader, sourceKind, toolKey))
    : hostTools;
};

/** Files sampled by the runtime page's explicit probe. */
const READER_PROBE_LIMIT = 5;

/** Busy/target key shared by the binding form's probe button and result strip. */
const READER_FORM_PROBE_KEY = '__reader_form__';

type ReaderStatusTone = 'ok' | 'warning' | 'error' | 'muted';

interface ReaderProbeView {
  targetKey: string;
  toolKey: string | null;
  sourceKind: string | null;
  readerLabel: string;
  result: ReaderProbeResult;
}

const readerOptionKey = (pluginId: string, readerId: string): string =>
  `${pluginId}::${readerId}`;

const readerBindingKey = (binding: ReaderBindingRecord): string =>
  binding.id || `${binding.toolKey}:${binding.sourceKind}`;

const sortReaderBindings = (bindings: ReaderBindingRecord[]): ReaderBindingRecord[] =>
  [...bindings].sort(
    (left, right) =>
      left.toolKey.localeCompare(right.toolKey)
      || left.sourceKind.localeCompare(right.sourceKind),
  );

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
  const [pluginAgents, setPluginAgents] = React.useState<AgentCliInfo[]>([]);
  const [readerBindings, setReaderBindings] = React.useState<ReaderBindingRecord[]>([]);
  const [readersLoading, setReadersLoading] = React.useState(true);
  const [readersError, setReadersError] = React.useState<string | null>(null);
  const [readerToolKey, setReaderToolKey] = React.useState<string>(
    READER_HOST_TARGETS.transcript[0],
  );
  const [readerSourceKind, setReaderSourceKind] = React.useState<ReaderSourceKind>(
    READER_SOURCE_KINDS[0],
  );
  const [readerSelectionKey, setReaderSelectionKey] = React.useState<string | null>(null);
  const [readerBindBusy, setReaderBindBusy] = React.useState(false);
  const [readerClearKey, setReaderClearKey] = React.useState<string | null>(null);
  const [readerProbeBusyKey, setReaderProbeBusyKey] = React.useState<string | null>(null);
  const [readerProbe, setReaderProbe] = React.useState<ReaderProbeView | null>(null);
  const settingsDirtyRef = React.useRef(false);
  // Read by the polling tick, which must not race an in-flight reorder.
  const reorderBusyRef = React.useRef(false);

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
    const [readersResult, bindingsResult, agentsResult] = await Promise.allSettled([
      listPluginReaders(),
      listPluginReaderBindings(),
      listPluginAgents(),
    ]);
    let firstError: string | null = null;
    if (readersResult.status === 'fulfilled') {
      setRegisteredReaders(readersResult.value);
    } else {
      firstError = formatPluginError(readersResult.reason);
    }
    if (bindingsResult.status === 'fulfilled') {
      setReaderBindings(sortReaderBindings(bindingsResult.value));
    } else if (!firstError) {
      firstError = formatPluginError(bindingsResult.reason);
    }
    // Dynamic agent targets only widen the selector. A failure keeps the
    // built-in targets instead of reporting the whole reader section broken.
    setPluginAgents(
      agentsResult.status === 'fulfilled' ? agentsResult.value.agents : [],
    );
    setReadersError(firstError);
    setReadersLoading(false);
  }, []);

  React.useEffect(() => {
    void loadReaders();
  }, [loadReaders, refreshKey]);

  const enabledReaders = React.useMemo(
    () => registeredReaders.filter((reader) => reader.pluginEnabled),
    [registeredReaders],
  );

  // Active agents that declare session roots become extra transcript targets.
  // The backend still checks installation and directory roots when a binding
  // is saved, so this list is a convenience, never the authority.
  const agentReaderTargets = React.useMemo(
    () => pluginAgents
      .filter((agent) => agent.enabled && agent.sessions?.hasRoots)
      .map((agent) => ({
        toolKey: `agent:${agent.id}`,
        label: `${agent.name} (agent:${agent.id})`,
      })),
    [pluginAgents],
  );

  const agentReaderTargetLabels = React.useMemo(
    () => new Map(agentReaderTargets.map((target) => [target.toolKey, target.label])),
    [agentReaderTargets],
  );

  const readerHostTargets = React.useMemo<ReaderHostTargets>(() => ({
    transcript: [
      ...READER_HOST_TARGETS.transcript,
      ...agentReaderTargets.map((target) => target.toolKey),
    ],
    dynamic_model_labels: READER_HOST_TARGETS.dynamic_model_labels,
  }), [agentReaderTargets]);

  React.useEffect(() => {
    setReaderSelectionKey((current) => {
      const stillAvailable = current
        ? enabledReaders.some(
          (reader) => readerOptionKey(reader.pluginId, reader.readerId) === current,
        )
        : false;
      if (stillAvailable) {
        return current;
      }
      const firstReader = enabledReaders[0];
      return firstReader
        ? readerOptionKey(firstReader.pluginId, firstReader.readerId)
        : null;
    });
  }, [enabledReaders]);

  const selectedReader = React.useMemo(
    () => enabledReaders.find(
      (reader) => readerOptionKey(reader.pluginId, reader.readerId) === readerSelectionKey,
    ) ?? null,
    [enabledReaders, readerSelectionKey],
  );

  // The form only offers host-supported targets that the selected reader also
  // declares. Derive the effective values for render/bind, then sync the state
  // so the selects never keep a value the new reader cannot serve.
  const availableReaderSourceKinds = React.useMemo(
    () => readerSourceKindOptions(selectedReader, readerHostTargets),
    [selectedReader, readerHostTargets],
  );
  const effectiveReaderSourceKind = availableReaderSourceKinds.includes(readerSourceKind)
    ? readerSourceKind
    : (availableReaderSourceKinds[0] ?? READER_SOURCE_KINDS[0]);
  const availableReaderToolKeys = React.useMemo(
    () => readerToolKeyOptions(selectedReader, effectiveReaderSourceKind, readerHostTargets),
    [selectedReader, effectiveReaderSourceKind, readerHostTargets],
  );
  const effectiveReaderToolKey = availableReaderToolKeys.includes(readerToolKey)
    ? readerToolKey
    : (availableReaderToolKeys[0] ?? '');

  React.useEffect(() => {
    if (readerSourceKind !== effectiveReaderSourceKind) {
      setReaderSourceKind(effectiveReaderSourceKind);
    }
    if (effectiveReaderToolKey && readerToolKey !== effectiveReaderToolKey) {
      setReaderToolKey(effectiveReaderToolKey);
    }
  }, [
    effectiveReaderSourceKind,
    effectiveReaderToolKey,
    readerSourceKind,
    readerToolKey,
  ]);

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
        const autoUpdateEnabled = pluginSettings.autoUpdateEnabled ?? false;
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
        next.autoUpdateEnabled = pluginSettings.autoUpdateEnabled ?? false;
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
      || (draft.autoUpdateEnabled ?? false) !== (settings.autoUpdateEnabled ?? false)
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

  // Reordering one middleware above or below its neighbour swaps the two
  // plugins inside the full installed order: the host persists a single global
  // order, and these tables only show their own slice of it.
  const getBindingReader = (binding: ReaderBindingRecord): RegisteredPluginReader | null =>
    registeredReaders.find(
      (reader) => reader.pluginId === binding.pluginId && reader.readerId === binding.readerId,
    ) ?? null;

  const readerDisplayName = (reader: RegisteredPluginReader): string =>
    reader.pluginName || reader.packageName || reader.pluginId;

  const readerOptionLabel = (reader: RegisteredPluginReader) => (
    <span className={styles.readerOption}>
      <span className={styles.readerOptionName}>
        {readerDisplayName(reader)} / {reader.readerId} ({reader.runtime})
      </span>
      <span
        className={`${styles.readerOptionState} ${
          reader.runtimeAvailable ? styles.readerOptionReady : styles.readerOptionMissing
        }`}
      >
        <span
          className={`${styles.readerOptionDot} ${
            reader.runtimeAvailable ? '' : styles.readerOptionDotMissing
          }`}
          aria-hidden="true"
        />
        {reader.runtimeAvailable
          ? t('plugins.runtime.readerRuntimeReady')
          : t('plugins.runtime.readerRuntimeMissing')}
      </span>
    </span>
  );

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

  const getReaderBindingState = (
    binding: ReaderBindingRecord,
  ): { label: string; tone: ReaderStatusTone } => {
    if (!binding.enabled) {
      return { label: t('plugins.runtime.readerStatusDisabled'), tone: 'muted' };
    }
    const reader = getBindingReader(binding);
    if (!reader) {
      return { label: t('plugins.runtime.readerStatusMissing'), tone: 'error' };
    }
    if (!reader.pluginEnabled) {
      return { label: t('plugins.runtime.readerStatusPluginDisabled'), tone: 'warning' };
    }
    if (!reader.runtimeAvailable) {
      return { label: t('plugins.runtime.readerStatusRuntimeMissing'), tone: 'warning' };
    }
    if (
      binding.boundPluginVersion
      && reader.pluginVersion !== binding.boundPluginVersion
    ) {
      return { label: t('plugins.runtime.readerStatusStale'), tone: 'warning' };
    }
    return { label: t('plugins.runtime.readerStatusReady'), tone: 'ok' };
  };

  const handleBindReader = async () => {
    if (!selectedReader || !effectiveReaderToolKey) {
      return;
    }
    setReaderBindBusy(true);
    try {
      const binding = await setPluginReaderBinding({
        toolKey: effectiveReaderToolKey,
        sourceKind: effectiveReaderSourceKind,
        pluginId: selectedReader.pluginId,
        readerId: selectedReader.readerId,
        enabled: true,
      });
      setReaderBindings((current) => sortReaderBindings([
        ...current.filter(
          (item) => !(item.toolKey === binding.toolKey && item.sourceKind === binding.sourceKind),
        ),
        binding,
      ]));
      message.success(t('plugins.runtime.readerBindSuccess'));
    } catch (bindError) {
      message.error(
        t('plugins.runtime.readerBindFailed', { error: formatPluginError(bindError) }),
      );
    } finally {
      setReaderBindBusy(false);
    }
  };

  const handleClearReaderBinding = async (binding: ReaderBindingRecord) => {
    const key = readerBindingKey(binding);
    setReaderClearKey(key);
    try {
      await clearPluginReaderBinding(binding.toolKey, binding.sourceKind);
      setReaderBindings((current) => current.filter(
        (item) => !(item.toolKey === binding.toolKey && item.sourceKind === binding.sourceKind),
      ));
      setReaderProbe((current) => (current?.targetKey === key ? null : current));
      message.success(t('plugins.runtime.readerClearSuccess'));
    } catch (clearError) {
      message.error(
        t('plugins.runtime.readerClearFailed', { error: formatPluginError(clearError) }),
      );
    } finally {
      setReaderClearKey(null);
    }
  };

  const handleProbeReader = async (
    reader: RegisteredPluginReader,
    toolKey: string | null,
    sourceKind: string | null,
    targetKey: string,
  ) => {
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
      setReaderProbe({ targetKey, toolKey, sourceKind, readerLabel, result });
    } catch (probeError) {
      setReaderProbe({
        targetKey,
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
            <span>
              {agentReaderTargetLabels.get(readerProbe.toolKey)
                ?? readerProbe.toolKey} / {readerProbe.sourceKind}
            </span>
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
              <span className={styles.settingTitle}>{t('plugins.runtime.chinaMirror')}</span>
              <span className={styles.settingDesc}>
                {t('plugins.runtime.chinaMirrorHint')}
              </span>
            </div>
            <div className={styles.settingControl}>
              <Switch
                size="small"
                checked={isChinaMirrorRegistry(draft.npmRegistry)}
                loading={chinaMirrorBusy}
                disabled={chinaMirrorBusy || !pluginSettings}
                aria-label={t('plugins.runtime.chinaMirror')}
                onChange={onToggleChinaMirror}
              />
            </div>
          </div>

          <div className={styles.settingRow}>
            <div className={styles.settingInfoNarrow}>
              <span className={styles.settingTitle}>{t('plugins.runtime.npmRegistry')}</span>
              <span className={styles.settingDesc}>
                {t('plugins.runtime.npmRegistryHint')}
              </span>
            </div>
            <div className={styles.settingField}>
              <Input
                value={draft.npmRegistry}
                onChange={(event) => updateDraft({ npmRegistry: event.target.value })}
                placeholder="https://registry.npmjs.org"
                className={styles.settingInput}
              />
            </div>
          </div>

          <div className={styles.settingRow}>
            <div className={styles.settingInfo}>
              <span className={styles.settingTitle}>{t('plugins.runtime.autoUpdate')}</span>
              <span className={styles.settingDesc}>{t('plugins.runtime.autoUpdateHint')}</span>
            </div>
            <div className={styles.settingControl}>
              <Switch
                size="small"
                checked={draft.autoUpdateEnabled ?? false}
                aria-label={t('plugins.runtime.autoUpdate')}
                onChange={(checked) => updateDraft({ autoUpdateEnabled: checked })}
              />
            </div>
          </div>

          <div className={styles.settingRow}>
            <div className={styles.settingInfoNarrow}>
              <span className={styles.settingTitle}>{t('plugins.runtime.updateInterval')}</span>
              <span className={styles.settingDesc}>
                {t('plugins.runtime.updateIntervalHint')}
              </span>
            </div>
            <div className={styles.settingField}>
              <Select
                value={draft.autoUpdateIntervalHours ?? 24}
                disabled={!(draft.autoUpdateEnabled ?? false)}
                className={styles.settingSelect}
                aria-label={t('plugins.runtime.updateInterval')}
                options={updateIntervalOptions.map((hours) => ({
                  value: hours,
                  label: t('plugins.runtime.updateIntervalHours', { hours }),
                }))}
                onChange={(hours) => updateDraft({ autoUpdateIntervalHours: hours })}
              />
              <span className={styles.settingNote}>
                {t('plugins.runtime.lastAutoUpdateCheck')}: {lastAutoUpdateCheckLabel}
              </span>
            </div>
          </div>

          <div className={styles.settingRow}>
            <div className={styles.settingInfoNarrow}>
              <span className={styles.settingTitle}>{t('plugins.runtime.bunManualPath')}</span>
              <span className={styles.settingDesc}>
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
            <div className={styles.settingInfoNarrow}>
              <span className={styles.settingTitle}>{t('plugins.runtime.readerNodePath')}</span>
              <span
                className={`${styles.settingDesc} ${styles.settingDescWrap}`}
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
            <div className={styles.settingInfoNarrow}>
              <span className={styles.settingTitle}>{t('plugins.runtime.readerLimitsTitle')}</span>
              <span
                className={`${styles.settingDesc} ${styles.settingDescWrap}`}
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

          <div className={styles.settingRow}>
            <div className={styles.settingInfo}>
              <span className={styles.settingTitle}>
                {t('plugins.runtime.followAppProxy')}
              </span>
              <span className={styles.settingDesc}>
                {t('plugins.runtime.followAppProxyHint')}
              </span>
            </div>
            <div className={styles.settingControl}>
              <Switch
                size="small"
                checked={draft.followAppProxy}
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
            <table className={styles.statsTable}>
              <thead>
                <tr>
                  <th className={styles.orderHeader}>
                    {t('plugins.runtime.columns.order')}
                  </th>
                  <th>{t('plugins.runtime.columns.name')}</th>
                  <th>{t('plugins.runtime.columns.hooks')}</th>
                  <th className={styles.numeric}>{t('plugins.runtime.columns.calls')}</th>
                  <th className={styles.numeric}>{t('plugins.runtime.columns.avg')}</th>
                  <th className={styles.numeric}>{t('plugins.runtime.columns.failures')}</th>
                  <th className={styles.numeric}>{t('plugins.runtime.columns.dropped')}</th>
                  <th>{t('plugins.runtime.columns.lastError')}</th>
                </tr>
              </thead>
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
            <table className={styles.statsTable}>
              <thead>
                <tr>
                  <th className={styles.orderHeader}>
                    {t('plugins.runtime.columns.order')}
                  </th>
                  <th>{t('plugins.runtime.hookColumns.name')}</th>
                  <th className={styles.numeric}>{t('plugins.runtime.hookColumns.calls')}</th>
                  <th className={styles.numeric}>{t('plugins.runtime.hookColumns.failures')}</th>
                  <th className={styles.numeric}>{t('plugins.runtime.hookColumns.avg')}</th>
                  <th>{t('plugins.runtime.hookColumns.lastOutcome')}</th>
                </tr>
              </thead>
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

      <div className={styles.section}>
        <div className={styles.sectionHeader}>
          <h3>{t('plugins.runtime.readersTitle')}</h3>
          <span className={styles.sectionHint}>
            {t('plugins.runtime.readersRegistered', { count: registeredReaders.length })}
          </span>
          <span className={styles.sectionHint}>
            {t('plugins.runtime.readersBound', { count: readerBindings.length })}
          </span>
        </div>

        {readersError ? (
          <div className={styles.readerNotice} role="alert">
            <CircleAlert size={13} aria-hidden="true" />
            <span>{t('plugins.runtime.readersLoadFailed', { error: readersError })}</span>
            <button
              type="button"
              className={styles.readerNoticeButton}
              onClick={() => void loadReaders()}
            >
              {t('common.retry')}
            </button>
          </div>
        ) : null}

        <div className={styles.readerFormCard}>
          <div className={styles.readerForm}>
            <div className={styles.readerField}>
              <span className={styles.readerFieldLabel}>
                {t('plugins.runtime.readerTool')}
              </span>
              <Select
                value={effectiveReaderToolKey || undefined}
                className={styles.readerToolSelect}
                aria-label={t('plugins.runtime.readerTool')}
                popupMatchSelectWidth={false}
                disabled={availableReaderToolKeys.length === 0}
                options={availableReaderToolKeys.map((key) => ({
                  value: key,
                  label: agentReaderTargetLabels.get(key) ?? key,
                }))}
                onChange={(value) => setReaderToolKey(value)}
              />
            </div>
            <div className={styles.readerField}>
              <span className={styles.readerFieldLabel}>
                {t('plugins.runtime.readerSource')}
              </span>
              <Select
                value={effectiveReaderSourceKind}
                className={styles.readerSourceSelect}
                aria-label={t('plugins.runtime.readerSource')}
                popupMatchSelectWidth={false}
                disabled={availableReaderSourceKinds.length === 0}
                options={availableReaderSourceKinds.map((key) => ({ value: key, label: key }))}
                onChange={(value) => setReaderSourceKind(value as ReaderSourceKind)}
              />
            </div>
            <div className={`${styles.readerField} ${styles.readerFieldGrow}`}>
              <span className={styles.readerFieldLabel}>
                {t('plugins.runtime.readerReader')}
              </span>
              <Select
                value={readerSelectionKey ?? undefined}
                className={styles.readerReaderSelect}
                aria-label={t('plugins.runtime.readerReader')}
                placeholder={t('plugins.runtime.readerSelectPlaceholder')}
                popupMatchSelectWidth={false}
                disabled={enabledReaders.length === 0}
                options={enabledReaders.map((reader) => ({
                  value: readerOptionKey(reader.pluginId, reader.readerId),
                  label: readerOptionLabel(reader),
                }))}
                onChange={(value) => setReaderSelectionKey(value ?? null)}
              />
            </div>
            <div className={styles.readerFormActions}>
              <button
                type="button"
                className={styles.actionButton}
                disabled={!selectedReader || !effectiveReaderToolKey || readerBindBusy}
                onClick={() => void handleBindReader()}
              >
                {readerBindBusy ? (
                  <Loader2 size={14} className={styles.spin} aria-hidden="true" />
                ) : (
                  <Link2 size={14} aria-hidden="true" />
                )}
                <span>{t('plugins.runtime.readerBind')}</span>
              </button>
              <button
                type="button"
                className={styles.actionButton}
                disabled={
                  !selectedReader
                  || !effectiveReaderToolKey
                  || readerProbeBusyKey === READER_FORM_PROBE_KEY
                }
                onClick={() => {
                  if (selectedReader && effectiveReaderToolKey) {
                    void handleProbeReader(
                      selectedReader,
                      effectiveReaderToolKey,
                      effectiveReaderSourceKind,
                      READER_FORM_PROBE_KEY,
                    );
                  }
                }}
              >
                {readerProbeBusyKey === READER_FORM_PROBE_KEY ? (
                  <Loader2 size={14} className={styles.spin} aria-hidden="true" />
                ) : (
                  <Play size={14} aria-hidden="true" />
                )}
                <span>{t('plugins.runtime.readerProbe')}</span>
              </button>
            </div>
          </div>
          {enabledReaders.length === 0 && !readersError ? (
            <span className={styles.readerFormHint}>
              {readersLoading
                ? t('common.loading')
                : t('plugins.runtime.readersEmpty')}
            </span>
          ) : null}
        </div>

        {renderReaderProbeResult()}

        {readerBindings.length === 0 ? (
          <div className={styles.middlewareEmptyCard}>
            {t('plugins.runtime.readerBindingsEmpty')}
          </div>
        ) : (
          <div className={styles.tableCard}>
            <table className={styles.statsTable}>
              <thead>
                <tr>
                  <th>{t('plugins.runtime.readerColumns.tool')}</th>
                  <th>{t('plugins.runtime.readerColumns.source')}</th>
                  <th>{t('plugins.runtime.readerColumns.reader')}</th>
                  <th>{t('plugins.runtime.readerColumns.version')}</th>
                  <th>{t('plugins.runtime.readerColumns.actions')}</th>
                </tr>
              </thead>
              <tbody>
                {readerBindings.map((binding) => {
                  const reader = getBindingReader(binding);
                  const state = getReaderBindingState(binding);
                  const key = readerBindingKey(binding);
                  const probing = readerProbeBusyKey === key;
                  const clearing = readerClearKey === key;
                  const staleVersion = Boolean(
                    reader
                    && binding.boundPluginVersion
                    && reader.pluginVersion !== binding.boundPluginVersion,
                  );
                  return (
                    <tr key={key}>
                      <td>
                        <code className={styles.readerCode}>{binding.toolKey}</code>
                      </td>
                      <td>
                        <code className={styles.readerCode}>{binding.sourceKind}</code>
                      </td>
                      <td>
                        <div className={styles.readerIdentity}>
                          <span
                            className={styles.readerIdentityName}
                            title={reader ? readerDisplayName(reader) : binding.pluginId}
                          >
                            {reader
                              ? readerDisplayName(reader)
                              : binding.pluginId}
                          </span>
                          <span className={styles.readerIdentityMeta}>
                            {binding.readerId}
                            {reader ? ` · ${reader.runtime}` : ''}
                          </span>
                        </div>
                      </td>
                      <td>
                        <div className={styles.readerStatusCell}>
                          <span className={styles.readerBindingVersion}>
                            {binding.boundPluginVersion
                              ? `v${binding.boundPluginVersion}`
                              : '—'}
                          </span>
                          <span className={readerStatusClass(state.tone)}>
                            {state.label}
                          </span>
                          {staleVersion && reader ? (
                            <span className={styles.readerIdentityMeta}>
                              {t('plugins.runtime.readerStatusStaleVersion', {
                                version: reader.pluginVersion,
                              })}
                            </span>
                          ) : null}
                        </div>
                      </td>
                      <td>
                        <div className={styles.readerRowActions}>
                          <button
                            type="button"
                            className={styles.actionButton}
                            disabled={!reader || probing}
                            onClick={() => {
                              if (reader) {
                                void handleProbeReader(
                                  reader,
                                  binding.toolKey,
                                  binding.sourceKind,
                                  key,
                                );
                              }
                            }}
                          >
                            {probing ? (
                              <Loader2 size={14} className={styles.spin} aria-hidden="true" />
                            ) : (
                              <Play size={14} aria-hidden="true" />
                            )}
                            <span>{t('plugins.runtime.readerProbe')}</span>
                          </button>
                          <button
                            type="button"
                            className={styles.actionButton}
                            disabled={clearing}
                            onClick={() => void handleClearReaderBinding(binding)}
                          >
                            {clearing ? (
                              <Loader2 size={14} className={styles.spin} aria-hidden="true" />
                            ) : (
                              <RotateCcw size={14} aria-hidden="true" />
                            )}
                            <span>{t('plugins.runtime.readerClear')}</span>
                          </button>
                        </div>
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </div>
        )}
      </div>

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
