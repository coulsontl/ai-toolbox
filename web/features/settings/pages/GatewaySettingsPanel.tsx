import React from 'react';
import { AutoComplete } from '@/ui';
import { platform } from '@tauri-apps/plugin-os';
import {
  AlertCircle,
  ArrowRightLeft,
  CircleHelp,
  FileText,
  Gauge,
  Info,
  Loader2,
  Network,
  Route,
  ShieldCheck,
  Terminal,
} from 'lucide-react';
import { useNavigate } from 'react-router-dom';
import { useTranslation } from 'react-i18next';
import {
  checkProxyGatewayPortAvailable,
  DEFAULT_RETRYABLE_STATUS_CODES,
  getProxyGatewayCliStatuses,
  getProxyGatewaySettings,
  getProxyGatewayStatus,
  listCustomChannels,
  listPluginModelRoutes,
  listPluginProviders,
  updateProxyGatewaySettings,
  type GatewayCliTakeoverStatus,
  type GatewayCliKey,
  type AppProxyConfig,
  type ProxyGatewaySettings,
  type ProxyGatewayStatus,
} from '@/services';
import { listClaudeProviders } from '@/services/claudeCodeApi';
import InlineNotice from '@/components/common/InlineNotice';
import { AppSwitch } from '@/components/common/AppSwitch';
import GatewayPrivacySettings from '@/features/coding/gateway/components/GatewayPrivacySettings';
import GatewayAggregateSettings from '@/features/coding/gateway/components/GatewayAggregateSettings';
import {
  CLAUDE_SAFEGUARDS_MODEL_MAX_LEN,
  CLAUDE_SAFEGUARDS_TIMEOUT_DEFAULT,
  CLAUDE_SAFEGUARDS_TIMEOUT_MAX,
  CLAUDE_SAFEGUARDS_TIMEOUT_MIN,
  buildClaudeSafeguardsModelGroups,
  parseClaudeSafeguardsTimeout,
  validateClaudeSafeguardsModel,
  type ClaudeSafeguardsModelGroupKey,
  type ClaudeSafeguardsModelSources,
  type ClaudeSafeguardsModelValidationError,
} from '@/features/coding/gateway/utils/claudeAutoModeOptions';
import {
  DEFAULT_SESSION_USAGE_SYNC_INTERVAL_SECS,
  SESSION_USAGE_SYNC_INTERVAL_PRESETS,
  parseSessionSyncIntervalSecs,
} from '@/features/coding/gateway/utils/gatewayLiveRequests';
import SettingsSplitLayout from '@/components/layout/SettingsSplitLayout';
import { useSettingsStore } from '@/stores/settingsStore';
import styles from './GatewaySettingsPanel.module.less';

type BusyAction = 'load' | 'autosave';
type NoticeKind = 'success' | 'error' | 'info';
type GatewaySettingsSection =
  | 'listen'
  | 'resilience'
  | 'cli'
  | 'aggregate'
  | 'logs';
type SupportedGatewayCliKey = Extract<
  GatewayCliKey,
  | 'claude'
  | 'codex'
  | 'grok'
  | 'kimi'
  | 'gemini'
  | 'claude_desktop'
>;

interface NoticeState {
  kind: NoticeKind;
  text: string;
}

interface CliOption {
  key: SupportedGatewayCliKey;
  labelKey: string;
}

// Only the CLIs that can actually be taken over appear here. The per-card
// fields are *overrides* for a CLI whose traffic the gateway serves, so a card
// for a CLI that can never be engaged is a dead control: Antigravity has no
// takeover implementation (`is_supported_cli` excludes it) and always reported
// "暂不支持", while WorkBuddy/CodeBuddy are supported by the backend but have
// no engage entry point in the UI, so they always reported "无可代理渠道"
// (user-directed, 2026-11-01: "不支持写那干啥").
const CLI_OPTIONS: CliOption[] = [
  {
    key: 'claude',
    labelKey: 'settings.gateway.cli.claude',
  },
  {
    key: 'codex',
    labelKey: 'settings.gateway.cli.codex',
  },
  {
    key: 'grok',
    labelKey: 'settings.gateway.cli.grok',
  },
  {
    key: 'kimi',
    labelKey: 'settings.gateway.cli.kimi',
  },
  {
    key: 'gemini',
    labelKey: 'settings.gateway.cli.gemini',
  },
  {
    key: 'claude_desktop',
    labelKey: 'settings.gateway.cli.claude_desktop',
  },
];

/**
 * Literal keys for the scan-interval presets. `i18n:check` can resolve object
 * constants in the same file; concatenated `seconds${value}` keys cannot.
 */
const SESSION_SYNC_INTERVAL_OPTION_LABEL_KEYS: Record<number, string> = {
  15: 'settings.gateway.sessionSyncInterval.options.seconds15',
  30: 'settings.gateway.sessionSyncInterval.options.seconds30',
  60: 'settings.gateway.sessionSyncInterval.options.seconds60',
  120: 'settings.gateway.sessionSyncInterval.options.seconds120',
  300: 'settings.gateway.sessionSyncInterval.options.seconds300',
};

/** Literal keys for the safeguard-model dropdown group headings. */
const CLAUDE_SAFEGUARDS_GROUP_LABEL_KEYS: Record<ClaudeSafeguardsModelGroupKey, string> = {
  modelRoutes: 'settings.gateway.claudeAutoMode.groups.modelRoutes',
  pluginProviders: 'settings.gateway.claudeAutoMode.groups.pluginProviders',
  customChannels: 'settings.gateway.claudeAutoMode.groups.customChannels',
  claudeProviders: 'settings.gateway.claudeAutoMode.groups.claudeProviders',
};

interface ClaudeSafeguardsOptionShape {
  value?: string | number | null;
  label?: React.ReactNode;
  options?: ClaudeSafeguardsOptionShape[];
}

/**
 * Filter grouped AutoComplete options by label or value. Group headings match
 * as a whole (typing a group name shows every option in it); otherwise rc-select
 * filters each group's children with this same function.
 */
const filterClaudeSafeguardsModelOption = (
  inputValue: string,
  option?: ClaudeSafeguardsOptionShape,
) => {
  const needle = inputValue.trim().toLowerCase();
  if (!needle) {
    return true;
  }
  const label = typeof option?.label === 'string' ? option.label.toLowerCase() : '';
  if (option?.options) {
    return label.includes(needle);
  }
  const value = option?.value == null ? '' : String(option.value);
  return label.includes(needle) || value.toLowerCase().includes(needle);
};

const joinClassNames = (...classNames: Array<string | false | null | undefined>) =>
  classNames.filter(Boolean).join(' ');

const MAX_REQUEST_BODY_MB_DEFAULT = 200;
const MAX_REQUEST_BODY_MB_MIN = 1;
const MAX_REQUEST_BODY_MB_MAX = 512;

const cloneGatewaySettings = (settings: ProxyGatewaySettings): ProxyGatewaySettings => ({
  ...settings,
  max_request_body_mb: Number.isFinite(settings.max_request_body_mb)
    ? settings.max_request_body_mb
    : MAX_REQUEST_BODY_MB_DEFAULT,
  enabled_cli_keys: [...settings.enabled_cli_keys],
  app_configs: Object.fromEntries(
    Object.entries(settings.app_configs ?? {}).map(([cliKey, config]) => [
      cliKey,
      { ...config },
    ]),
  ),
});

const toInteger = (value: string, fallback: number, minimum = 0) => {
  const nextValue = Number(value);
  if (!Number.isFinite(nextValue)) {
    return fallback;
  }
  return Math.max(minimum, Math.trunc(nextValue));
};

const formatGatewayError = (error: unknown) =>
  error instanceof Error ? error.message : String(error);

const deriveRequestLogLevel = (settings: ProxyGatewaySettings) => {
  if (!settings.request_log_enabled) {
    return 'off';
  }
  if (settings.store_request_body && settings.store_headers && settings.store_response_body) {
    return 'full';
  }
  if (settings.store_request_body || settings.store_response_body) {
    return 'body';
  }
  if (settings.store_headers) {
    return 'headers';
  }
  return 'summary';
};

const isCliTakeoverActive = (status: GatewayCliTakeoverStatus | undefined) =>
  Boolean(status?.can_restore_direct);

type NumericAppProxyConfigKey =
  | 'streaming_first_byte_timeout_secs'
  | 'streaming_idle_timeout_secs'
  | 'non_streaming_timeout_secs'
  | 'per_provider_retry_count'
  | 'max_retry_count'
  | 'retry_interval_secs';

const appProxyConfigKeys: Array<keyof AppProxyConfig> = [
  'streaming_first_byte_timeout_secs',
  'streaming_idle_timeout_secs',
  'non_streaming_timeout_secs',
  'per_provider_retry_count',
  'max_retry_count',
  'retry_interval_secs',
  'cost_multiplier',
  'pricing_model_source',
];

interface SwitchControlProps {
  checked: boolean;
  disabled?: boolean;
  /** Optional text after the switch; compact grids show the switch alone. */
  label?: string;
  ariaLabel?: string;
  onChange: (checked: boolean) => void;
}

const SwitchControl: React.FC<SwitchControlProps> = ({ checked, disabled, label, ariaLabel, onChange }) => (
  <div className={styles.switchControl}>
    <AppSwitch size="sm" checked={checked} disabled={disabled} ariaLabel={ariaLabel} onChange={onChange} />
    {label ? <span className={styles.switchLabel}>{label}</span> : null}
  </div>
);

interface FieldRowProps {
  label: string;
  description?: string;
  help?: string;
  wide?: boolean;
  /** Label stays compact and the control fills the remaining row space. */
  follow?: boolean;
  children: React.ReactNode;
}

const FieldRow: React.FC<FieldRowProps> = ({ label, description, help, wide, follow, children }) => (
  <div
    className={joinClassNames(
      styles.fieldRow,
      wide && styles.fieldRowWide,
      follow && styles.fieldRowFollow,
    )}
  >
    <div className={styles.fieldMeta}>
      <span className={styles.fieldLabelRow}>
        <span className={styles.fieldLabel}>{label}</span>
        {help ? (
          <span className={styles.fieldHelpButton} tabIndex={0} aria-label={help}>
            <CircleHelp size={12} aria-hidden="true" />
            <span className={styles.fieldHelpBubble} role="tooltip">
              {help}
            </span>
          </span>
        ) : null}
      </span>
      {description ? <span className={styles.fieldDescription}>{description}</span> : null}
    </div>
    <div className={styles.fieldControl}>{children}</div>
  </div>
);

interface SectionProps {
  icon: React.ReactNode;
  title: string;
  children: React.ReactNode;
}

const Section: React.FC<SectionProps> = ({ icon, title, children }) => (
  <section className={styles.section}>
    <div className={styles.sectionHeader}>
      <span className={styles.sectionIcon}>{icon}</span>
      <h3>{title}</h3>
    </div>
    <div className={styles.sectionBody}>{children}</div>
  </section>
);

interface GatewaySettingsPanelProps {
  showTitleBlock?: boolean;
  onStatusChange?: (status: ProxyGatewayStatus) => void;
  onDraftSettingsChange?: (settings: ProxyGatewaySettings | null) => void;
}

const GatewaySettingsPanel: React.FC<GatewaySettingsPanelProps> = ({
  showTitleBlock = true,
  onStatusChange,
  onDraftSettingsChange,
}) => {
  const { t } = useTranslation();
  const navigate = useNavigate();
  const { visibleTabs } = useSettingsStore();
  const isWindows = React.useMemo(() => platform() === 'windows', []);
  const [savedSettings, setSavedSettings] = React.useState<ProxyGatewaySettings | null>(null);
  const [draftSettings, setDraftSettings] = React.useState<ProxyGatewaySettings | null>(null);
  const [status, setStatus] = React.useState<ProxyGatewayStatus | null>(null);
  const [cliStatuses, setCliStatuses] = React.useState<GatewayCliTakeoverStatus[]>([]);
  const [busyAction, setBusyAction] = React.useState<BusyAction | null>('load');
  const [checkingPort, setCheckingPort] = React.useState(false);
  const [notice, setNotice] = React.useState<NoticeState | null>(null);
  const [activeSection, setActiveSection] = React.useState<GatewaySettingsSection>('listen');
  const saveTimerRef = React.useRef<ReturnType<typeof setTimeout> | null>(null);
  const saveSequenceRef = React.useRef(0);
  const pendingSaveRef = React.useRef(false);
  const [sessionSyncIntervalInput, setSessionSyncIntervalInput] = React.useState(
    String(DEFAULT_SESSION_USAGE_SYNC_INTERVAL_SECS),
  );

  const savedSessionSyncIntervalSecs = draftSettings?.session_usage_sync_interval_secs
    ?? DEFAULT_SESSION_USAGE_SYNC_INTERVAL_SECS;

  // The backend clamps the value, so the input follows the saved draft rather
  // than holding a second copy that could disagree after a round-trip.
  React.useEffect(() => {
    setSessionSyncIntervalInput(String(savedSessionSyncIntervalSecs));
  }, [savedSessionSyncIntervalSecs]);

  /**
   * Presets commit immediately; typed values commit on blur / Enter. Invalid
   * input restores the last valid value instead of saving a rejected number.
   */
  const commitSessionSyncInterval = React.useCallback((rawInput: string) => {
    if (!draftSettings) {
      return;
    }
    const currentSecs = draftSettings.session_usage_sync_interval_secs
      ?? DEFAULT_SESSION_USAGE_SYNC_INTERVAL_SECS;
    const nextSecs = parseSessionSyncIntervalSecs(rawInput, currentSecs) ?? currentSecs;
    setSessionSyncIntervalInput(String(nextSecs));
    if (nextSecs === currentSecs) {
      return;
    }
    pendingSaveRef.current = true;
    setDraftSettings((previousSettings) => previousSettings
      ? { ...previousSettings, session_usage_sync_interval_secs: nextSecs }
      : previousSettings);
  }, [draftSettings]);

  const sessionSyncIntervalOptions = SESSION_USAGE_SYNC_INTERVAL_PRESETS.map((seconds) => ({
    value: String(seconds),
    label: t(SESSION_SYNC_INTERVAL_OPTION_LABEL_KEYS[seconds]),
  }));

  const updateDraftSetting = React.useCallback(
    <K extends keyof ProxyGatewaySettings>(key: K, value: ProxyGatewaySettings[K]) => {
      setDraftSettings((previousSettings) =>
        previousSettings ? { ...previousSettings, [key]: value } : previousSettings,
      );
    },
    [],
  );

  const updateDraftAndSave = React.useCallback(
    <K extends keyof ProxyGatewaySettings>(key: K, value: ProxyGatewaySettings[K]) => {
      pendingSaveRef.current = true;
      setDraftSettings((previousSettings) =>
        previousSettings ? { ...previousSettings, [key]: value } : previousSettings,
      );
    },
    [],
  );

  const [claudeSafeguardsSources, setClaudeSafeguardsSources] =
    React.useState<ClaudeSafeguardsModelSources>({});
  const claudeSafeguardsSourcesLoadedRef = React.useRef(false);
  const [claudeSafeguardsModelInput, setClaudeSafeguardsModelInput] = React.useState('');
  const [claudeSafeguardsModelError, setClaudeSafeguardsModelError] =
    React.useState<ClaudeSafeguardsModelValidationError | null>(null);
  const [claudeSafeguardsTimeoutInput, setClaudeSafeguardsTimeoutInput] = React.useState(
    String(CLAUDE_SAFEGUARDS_TIMEOUT_DEFAULT),
  );
  const [claudeSafeguardsTimeoutInvalid, setClaudeSafeguardsTimeoutInvalid] = React.useState(false);

  const savedClaudeSafeguardsModel = draftSettings?.claude_safeguards_classifier_model ?? '';
  const savedClaudeSafeguardsTimeoutSecs = draftSettings?.claude_safeguards_timeout_secs
    ?? CLAUDE_SAFEGUARDS_TIMEOUT_DEFAULT;

  // The backend trims the saved model and clamps the timeout, so the inputs
  // follow the persisted draft instead of keeping a second source of truth.
  React.useEffect(() => {
    setClaudeSafeguardsModelInput(savedClaudeSafeguardsModel);
    setClaudeSafeguardsModelError(null);
  }, [savedClaudeSafeguardsModel]);

  React.useEffect(() => {
    setClaudeSafeguardsTimeoutInput(String(savedClaudeSafeguardsTimeoutSecs));
    setClaudeSafeguardsTimeoutInvalid(false);
  }, [savedClaudeSafeguardsTimeoutSecs]);

  // Load the grouped dropdown sources lazily on the first visit to the
  // resilience section. Each source degrades independently to an empty list;
  // failures never block manual model entry or saving.
  React.useEffect(() => {
    if (activeSection !== 'resilience' || claudeSafeguardsSourcesLoadedRef.current) {
      return;
    }
    claudeSafeguardsSourcesLoadedRef.current = true;
    void Promise.allSettled([
      listPluginModelRoutes(),
      listPluginProviders(),
      listCustomChannels(),
      listClaudeProviders(),
    ]).then(([modelRoutesResult, pluginProvidersResult, customChannelsResult, claudeProvidersResult]) => {
      setClaudeSafeguardsSources({
        modelRoutes: modelRoutesResult.status === 'fulfilled' ? modelRoutesResult.value : [],
        pluginProviders: pluginProvidersResult.status === 'fulfilled' ? pluginProvidersResult.value : [],
        customChannels: customChannelsResult.status === 'fulfilled' ? customChannelsResult.value : [],
        claudeProviders: claudeProvidersResult.status === 'fulfilled' ? claudeProvidersResult.value : [],
      });
    });
  }, [activeSection]);

  const claudeSafeguardsModelGroups = React.useMemo(
    () => buildClaudeSafeguardsModelGroups(claudeSafeguardsSources),
    [claudeSafeguardsSources],
  );

  const claudeSafeguardsModelOptions = React.useMemo(
    () => claudeSafeguardsModelGroups
      .filter((group) => group.options.length > 0)
      .map((group) => ({
        key: group.key,
        label: t(CLAUDE_SAFEGUARDS_GROUP_LABEL_KEYS[group.key]),
        options: group.options.map((option) => ({
          key: `${group.key}:${option.value}`,
          value: option.value,
          label: option.label,
        })),
      })),
    [claudeSafeguardsModelGroups, t],
  );

  const handleClaudeSafeguardsModelChange = (nextValue: string) => {
    setClaudeSafeguardsModelInput(nextValue);
    const validationError = validateClaudeSafeguardsModel(nextValue);
    if (validationError) {
      setClaudeSafeguardsModelError(validationError);
      return;
    }
    setClaudeSafeguardsModelError(null);
    if (!draftSettings || nextValue === draftSettings.claude_safeguards_classifier_model) {
      return;
    }
    pendingSaveRef.current = true;
    updateDraftSetting('claude_safeguards_classifier_model', nextValue);
  };

  const commitClaudeSafeguardsTimeout = (rawInput: string) => {
    if (!draftSettings) {
      return;
    }
    const currentSecs = draftSettings.claude_safeguards_timeout_secs;
    const nextSecs = parseClaudeSafeguardsTimeout(rawInput, currentSecs);
    setClaudeSafeguardsTimeoutInput(String(nextSecs));
    setClaudeSafeguardsTimeoutInvalid(false);
    if (nextSecs === currentSecs) {
      return;
    }
    pendingSaveRef.current = true;
    updateDraftSetting('claude_safeguards_timeout_secs', nextSecs);
  };

  const handleClaudeSafeguardsTimeoutChange = (rawInput: string) => {
    setClaudeSafeguardsTimeoutInput(rawInput);
    if (!draftSettings) {
      return;
    }
    const currentSecs = draftSettings.claude_safeguards_timeout_secs;
    const trimmed = rawInput.trim();
    const parsedSecs = parseClaudeSafeguardsTimeout(rawInput, currentSecs);
    const isValid = /^\d+$/.test(trimmed) && Number(trimmed) === parsedSecs;
    if (!isValid) {
      setClaudeSafeguardsTimeoutInvalid(true);
      return;
    }
    setClaudeSafeguardsTimeoutInvalid(false);
    if (parsedSecs === currentSecs) {
      return;
    }
    pendingSaveRef.current = true;
    updateDraftSetting('claude_safeguards_timeout_secs', parsedSecs);
  };

  React.useEffect(() => {
    let disposed = false;

    const loadGateway = async () => {
      setBusyAction('load');
      try {
        const [nextSettings, nextStatus, nextCliStatuses] = await Promise.all([
          getProxyGatewaySettings(),
          getProxyGatewayStatus(),
          getProxyGatewayCliStatuses(),
        ]);
        if (disposed) {
          return;
        }
        setSavedSettings(nextSettings);
        setDraftSettings(cloneGatewaySettings(nextSettings));
        setStatus(nextStatus);
        onStatusChange?.(nextStatus);
        setCliStatuses(nextCliStatuses);
      } catch (error) {
        if (!disposed) {
          setNotice({
            kind: 'error',
            text: t('settings.gateway.notice.loadFailed', { error: formatGatewayError(error) }),
          });
        }
      } finally {
        if (!disposed) {
          setBusyAction(null);
        }
      }
    };

    void loadGateway();

    return () => {
      disposed = true;
    };
  }, [onStatusChange, t]);

  React.useEffect(() => () => {
    if (saveTimerRef.current) {
      clearTimeout(saveTimerRef.current);
    }
    saveSequenceRef.current += 1;
  }, []);

  React.useEffect(() => {
    onDraftSettingsChange?.(draftSettings ? cloneGatewaySettings(draftSettings) : null);
  }, [draftSettings, onDraftSettingsChange]);

  React.useEffect(
    () => () => {
      onDraftSettingsChange?.(null);
    },
    [onDraftSettingsChange],
  );

  const cliStatusByKey = React.useMemo(() => {
    const entries = cliStatuses.map((cliStatus) => [cliStatus.cli_key, cliStatus] as const);
    return Object.fromEntries(entries) as Partial<Record<SupportedGatewayCliKey, GatewayCliTakeoverStatus>>;
  }, [cliStatuses]);

  /**
   * Aggregate engage/disengage rewrites the same CLI runtime config this panel
   * reports under "接管状态". Re-read it so those tags do not go stale while the
   * user stays on the settings tab. `getProxyGatewayCliStatuses` is the same
   * command this panel already loads on mount, so no extra data source is added.
   */
  const refreshCliStatuses = React.useCallback(() => {
    void getProxyGatewayCliStatuses()
      .then((nextCliStatuses) => {
        setCliStatuses(nextCliStatuses);
      })
      .catch((error) => {
        console.error('Failed to refresh gateway CLI statuses:', error);
      });
  }, []);

  const hasUnsavedDraft = React.useCallback(
    () => Boolean(
      draftSettings
      && savedSettings
      && JSON.stringify(draftSettings) !== JSON.stringify(savedSettings),
    ),
    [draftSettings, savedSettings],
  );

  const runAutoSave = React.useCallback(() => {
    if (!draftSettings || !savedSettings) {
      return;
    }
    if (JSON.stringify(draftSettings) === JSON.stringify(savedSettings)) {
      return;
    }

    const sequence = saveSequenceRef.current + 1;
    saveSequenceRef.current = sequence;
    setBusyAction('autosave');
    void (async () => {
      try {
        const nextSettings = await updateProxyGatewaySettings({
          ...draftSettings,
          enabled_on_startup: status?.running ? true : draftSettings.enabled_on_startup,
        });
        if (saveSequenceRef.current !== sequence) {
          return;
        }
        setSavedSettings(nextSettings);
        setDraftSettings(cloneGatewaySettings(nextSettings));
        setNotice({ kind: 'success', text: t('settings.gateway.notice.autoSaved') });
      } catch (error) {
        if (saveSequenceRef.current !== sequence) {
          return;
        }
        setNotice({
          kind: 'error',
          text: t('settings.gateway.notice.saveFailed', { error: formatGatewayError(error) }),
        });
      } finally {
        if (saveSequenceRef.current === sequence) {
          setBusyAction(null);
        }
      }
    })();
  }, [draftSettings, savedSettings, status?.running, t]);

  const triggerSave = React.useCallback(() => {
    if (!hasUnsavedDraft()) {
      return;
    }

    if (saveTimerRef.current) {
      clearTimeout(saveTimerRef.current);
      saveTimerRef.current = null;
    }

    saveTimerRef.current = setTimeout(() => {
      saveTimerRef.current = null;
      runAutoSave();
    }, 200);
  }, [hasUnsavedDraft, runAutoSave]);

  /**
   * Category navigation is an explicit commit point: a debounced edit must not
   * be dropped just because the input never lost focus before the click.
   */
  const flushSave = React.useCallback(() => {
    if (!hasUnsavedDraft()) {
      return;
    }
    if (saveTimerRef.current) {
      clearTimeout(saveTimerRef.current);
      saveTimerRef.current = null;
    }
    runAutoSave();
  }, [hasUnsavedDraft, runAutoSave]);

  const handleSectionChange = React.useCallback(
    (nextSection: string) => {
      flushSave();
      setActiveSection(nextSection as GatewaySettingsSection);
    },
    [flushSave],
  );

  React.useEffect(() => {
    if (!pendingSaveRef.current) {
      return;
    }
    pendingSaveRef.current = false;
    triggerSave();
  }, [draftSettings, triggerSave]);

  const handleContentBlur = React.useCallback(
    (event: React.FocusEvent<HTMLDivElement>) => {
      if (event.target instanceof HTMLInputElement) {
        triggerSave();
      }
    },
    [triggerSave],
  );

  const handleCheckPort = async () => {
    if (!draftSettings) {
      return;
    }
    setCheckingPort(true);
    try {
      const result = await checkProxyGatewayPortAvailable({
        listen_host: draftSettings.listen_host,
        listen_port: draftSettings.listen_port,
      });
      setNotice({
        kind: result.available ? 'success' : 'error',
        text: result.available
          ? t('settings.gateway.notice.portAvailable', { port: result.listen_port })
          : t('settings.gateway.notice.portOccupied', { port: result.listen_port }),
      });
    } catch (error) {
      setNotice({
        kind: 'error',
        text: t('settings.gateway.notice.portCheckFailed', { error: formatGatewayError(error) }),
      });
    } finally {
      setCheckingPort(false);
    }
  };

  const handleLogPartToggle = (
    key: 'store_request_body' | 'store_headers' | 'store_response_body',
    checked: boolean,
  ) => {
    if (!draftSettings) {
      return;
    }
    pendingSaveRef.current = true;
    const nextSettings = { ...draftSettings, [key]: checked };
    nextSettings.request_log_level = deriveRequestLogLevel(nextSettings);
    setDraftSettings(nextSettings);
  };

  const handleRequestLogEnabledToggle = (checked: boolean) => {
    if (!draftSettings) {
      return;
    }
    pendingSaveRef.current = true;
    const nextSettings = { ...draftSettings, request_log_enabled: checked };
    nextSettings.request_log_level = deriveRequestLogLevel(nextSettings);
    setDraftSettings(nextSettings);
  };

  const updateAppProxyConfig = (
    cliKey: SupportedGatewayCliKey,
    key: NumericAppProxyConfigKey,
    rawValue: string,
    minimum = 0,
  ) => {
    if (!draftSettings) {
      return;
    }
    const trimmedValue = rawValue.trim();
    const currentValue = draftSettings.app_configs?.[cliKey]?.[key];
    const nextValue = trimmedValue === ''
      ? null
      : toInteger(trimmedValue, typeof currentValue === 'number' ? currentValue : 0, minimum);
    const nextConfig = {
      ...(draftSettings.app_configs?.[cliKey] ?? {}),
      [key]: nextValue,
    };
    const emptyConfig = appProxyConfigKeys.every((configKey) => nextConfig[configKey] == null);
    setDraftSettings({
      ...draftSettings,
      app_configs: {
        ...(draftSettings.app_configs ?? {}),
        [cliKey]: emptyConfig ? undefined : nextConfig,
      },
    });
  };

  if (!draftSettings) {
    return (
      <div className={styles.loadingState}>
        <Loader2 size={18} className={styles.spin} aria-hidden="true" />
        <span>{t('settings.gateway.loading')}</span>
      </div>
    );
  }

  const maxRequestBodyEnvOverride =
    typeof status?.max_request_body_mb_env_override === 'number'
      ? status.max_request_body_mb_env_override
      : null;

  const hasBannerContent =
    busyAction === 'autosave' || Boolean(status?.last_error) || Boolean(notice);

  const sectionItems = [
    {
      key: 'listen',
      label: t('settings.gateway.sections.listenPrivacy'),
      icon: <Network size={16} aria-hidden="true" />,
    },
    {
      key: 'resilience',
      label: t('settings.gateway.sections.resilience'),
      icon: <ArrowRightLeft size={16} aria-hidden="true" />,
    },
    {
      key: 'cli',
      label: t('settings.gateway.sections.cli'),
      icon: <Terminal size={16} aria-hidden="true" />,
    },
    {
      key: 'aggregate',
      label: t('gateway.aggregate.title'),
      icon: <Route size={16} aria-hidden="true" />,
    },
    {
      key: 'logs',
      label: t('settings.gateway.sections.logs'),
      icon: <FileText size={16} aria-hidden="true" />,
    },
  ];

  const sectionBanner = hasBannerContent ? (
    <>
      {busyAction === 'autosave' ? (
        <span className={styles.autoSaveText}>
          <Loader2 size={12} className={styles.spin} aria-hidden="true" />
          {t('settings.gateway.notice.autoSaving')}
        </span>
      ) : null}
      {status?.last_error ? (
        <div className={styles.inlineAlert} role="alert">
          <AlertCircle size={14} aria-hidden="true" />
          <span>{status.last_error}</span>
        </div>
      ) : null}
      {notice ? (
        <div
          className={joinClassNames(styles.notice, styles[`notice_${notice.kind}`])}
          role="status"
          aria-live="polite"
        >
          {notice.text}
        </div>
      ) : null}
    </>
  ) : undefined;

  return (
    <div className={styles.panel}>
      {showTitleBlock ? (
        <div className={styles.titleBlock}>
          <span className={styles.titleIcon}>
            <Network size={18} aria-hidden="true" />
          </span>
          <div>
            <h2>{t('settings.gateway.title')}</h2>
            <p>{t('settings.gateway.subtitle')}</p>
          </div>
        </div>
      ) : null}

      <SettingsSplitLayout
        items={sectionItems}
        activeKey={activeSection}
        onChange={handleSectionChange}
        banner={sectionBanner}
        variant="embedded"
        collapsible
        title={t('gateway.page.tabs.settings')}
        ariaLabel={t('settings.gateway.title')}
      >
        <div onBlur={handleContentBlur}>
          {activeSection === 'listen' ? (
          <div className={styles.sectionStack}>
            <Section icon={<Network size={15} aria-hidden="true" />} title={t('settings.gateway.sections.listen')}>
              <div className={styles.fieldStack}>
                <FieldRow label={t('settings.gateway.fields.host')} description={t('settings.gateway.hints.host')}>
                  <input
                    className={styles.textInput}
                    value={draftSettings.listen_host}
                    onChange={(event) => updateDraftSetting('listen_host', event.currentTarget.value)}
                  />
                </FieldRow>
                <FieldRow label={t('settings.gateway.fields.port')} description={t('settings.gateway.hints.port')}>
                  <div className={styles.inputWithAction}>
                    <input
                      className={styles.numberInput}
                      type="number"
                      min={1024}
                      value={draftSettings.listen_port}
                      onChange={(event) =>
                        updateDraftSetting(
                          'listen_port',
                          toInteger(event.currentTarget.value, draftSettings.listen_port, 0),
                        )
                      }
                    />
                    <button
                      type="button"
                      className={styles.inputActionButton}
                      disabled={checkingPort}
                      onClick={() => void handleCheckPort()}
                    >
                      {t('common.check')}
                    </button>
                  </div>
                </FieldRow>
                <FieldRow label={t('settings.gateway.fields.autoSelectPort')} wide>
                  <SwitchControl
                    checked={draftSettings.port_auto_select}
                    label={draftSettings.port_auto_select ? t('common.enabled') : t('common.disabled')}
                    ariaLabel={t('settings.gateway.fields.autoSelectPort')}
                    onChange={(checked) => updateDraftAndSave('port_auto_select', checked)}
                  />
                </FieldRow>
                {isWindows && (
                  <FieldRow label={t('settings.gateway.fields.wslHost')} description={t('settings.gateway.hints.wslHost')}>
                    <input
                      className={styles.textInput}
                      value={draftSettings.wsl_host}
                      placeholder="192.168.x.x"
                      onChange={(event) => updateDraftSetting('wsl_host', event.currentTarget.value)}
                    />
                  </FieldRow>
                )}
              </div>
            </Section>
            <Section icon={<ShieldCheck size={15} aria-hidden="true" />} title={t('gateway.privacy.title')}>
              <GatewayPrivacySettings running={status?.running ?? false} />
            </Section>
          </div>
          ) : null}

          {activeSection === 'resilience' ? (
          <Section icon={<ArrowRightLeft size={15} aria-hidden="true" />} title={t('settings.gateway.sections.resilience')}>
            <div className={styles.fieldStack}>
              <div className={styles.subGroup}>
                <div className={styles.subGroupLabel}>{t('settings.gateway.subGroups.transport')}</div>
                <div className={styles.fieldTripleGrid}>
                  <FieldRow
                    label={t('settings.gateway.fields.codexWebsocket')}
                    description={t('settings.gateway.hints.codexWebsocketDefault')}
                    help={t('settings.gateway.hints.codexWebsocket')}
                  >
                    <SwitchControl
                      checked={draftSettings.codex_websocket_enabled}
                      disabled={busyAction !== null}
                      ariaLabel={t('settings.gateway.fields.codexWebsocket')}
                      onChange={(checked) => updateDraftAndSave('codex_websocket_enabled', checked)}
                    />
                  </FieldRow>
                  <FieldRow
                    label={t('settings.gateway.fields.codexCompactionNativePassthrough')}
                    description={t('settings.gateway.hints.codexCompactionNativePassthroughDefault')}
                    help={t('settings.gateway.hints.codexCompactionNativePassthrough')}
                  >
                    <SwitchControl
                      checked={draftSettings.codex_compaction_native_passthrough_enabled}
                      disabled={busyAction !== null}
                      ariaLabel={t('settings.gateway.fields.codexCompactionNativePassthrough')}
                      onChange={(checked) => updateDraftAndSave('codex_compaction_native_passthrough_enabled', checked)}
                    />
                  </FieldRow>
                </div>
              </div>
              <div className={styles.subGroup}>
                <div className={styles.subGroupLabel}>{t('settings.gateway.subGroups.rectifier')}</div>
                <div className={styles.fieldTripleGrid}>
                  <FieldRow
                    label={t('settings.gateway.fields.thinkingRectifier')}
                    help={t('settings.gateway.hints.thinkingRectifier')}
                  >
                    <SwitchControl
                      checked={draftSettings.thinking_rectifier_enabled}
                      ariaLabel={t('settings.gateway.fields.thinkingRectifier')}
                      onChange={(checked) => updateDraftAndSave('thinking_rectifier_enabled', checked)}
                    />
                  </FieldRow>
                  <FieldRow
                    label={t('settings.gateway.fields.responsesEncryptedContentRectifier')}
                    help={t('settings.gateway.hints.responsesEncryptedContentRectifier')}
                  >
                    <SwitchControl
                      checked={draftSettings.responses_encrypted_content_rectifier_enabled}
                      ariaLabel={t('settings.gateway.fields.responsesEncryptedContentRectifier')}
                      onChange={(checked) => updateDraftAndSave('responses_encrypted_content_rectifier_enabled', checked)}
                    />
                  </FieldRow>
                  <FieldRow
                    label={t('settings.gateway.fields.thinkingBudgetRectifier')}
                    help={t('settings.gateway.hints.thinkingBudgetRectifier')}
                  >
                    <SwitchControl
                      checked={draftSettings.thinking_budget_rectifier_enabled}
                      ariaLabel={t('settings.gateway.fields.thinkingBudgetRectifier')}
                      onChange={(checked) => updateDraftAndSave('thinking_budget_rectifier_enabled', checked)}
                    />
                  </FieldRow>
                  <FieldRow
                    label={t('settings.gateway.fields.lossyRejection')}
                    help={t('settings.gateway.hints.lossyRejection')}
                  >
                    <SwitchControl
                      checked={draftSettings.lossy_rejection_enabled}
                      ariaLabel={t('settings.gateway.fields.lossyRejection')}
                      onChange={(checked) => updateDraftAndSave('lossy_rejection_enabled', checked)}
                    />
                  </FieldRow>
                  <FieldRow
                    label={t('settings.gateway.fields.cacheInjection')}
                    help={t('settings.gateway.hints.cacheInjection')}
                  >
                    <SwitchControl
                      checked={draftSettings.cache_injection_enabled}
                      ariaLabel={t('settings.gateway.fields.cacheInjection')}
                      onChange={(checked) => updateDraftAndSave('cache_injection_enabled', checked)}
                    />
                  </FieldRow>
                </div>
              </div>

              <div className={styles.subGroup}>
                <div className={styles.subGroupLabel}>{t('settings.gateway.subGroups.claudeAutoMode')}</div>
                <div className={styles.fieldPairGrid}>
                  <FieldRow
                    label={t('settings.gateway.fields.claudeAutoModeForceLocalClassifier')}
                    description={t('settings.gateway.hints.claudeAutoModeForceLocalClassifierDefault')}
                    help={t('settings.gateway.hints.claudeAutoModeForceLocalClassifier')}
                  >
                    <SwitchControl
                      checked={draftSettings.claude_auto_mode_force_local_classifier}
                      ariaLabel={t('settings.gateway.fields.claudeAutoModeForceLocalClassifier')}
                      onChange={(checked) =>
                        updateDraftAndSave('claude_auto_mode_force_local_classifier', checked)
                      }
                    />
                  </FieldRow>
                  <FieldRow
                    label={t('settings.gateway.fields.claudeSafeguardsEnabled')}
                    description={t('settings.gateway.hints.claudeSafeguardsEnabledDefault')}
                    help={t('settings.gateway.hints.claudeSafeguardsEnabled')}
                  >
                    <SwitchControl
                      checked={draftSettings.claude_safeguards_enabled}
                      ariaLabel={t('settings.gateway.fields.claudeSafeguardsEnabled')}
                      onChange={(checked) => updateDraftAndSave('claude_safeguards_enabled', checked)}
                    />
                  </FieldRow>
                  <FieldRow
                    label={t('settings.gateway.fields.claudeSafeguardsClassifierModel')}
                    help={t('settings.gateway.hints.claudeSafeguardsClassifierModel')}
                  >
                    <div className={styles.claudeSafeguardsModelControl}>
                      <AutoComplete
                        size="small"
                        className={styles.claudeSafeguardsModelInput}
                        popupMatchSelectWidth={false}
                        allowClear
                        value={claudeSafeguardsModelInput}
                        options={claudeSafeguardsModelOptions}
                        showSearch={{ filterOption: filterClaudeSafeguardsModelOption }}
                        placeholder={t('settings.gateway.claudeAutoMode.modelPlaceholder')}
                        aria-label={t('settings.gateway.fields.claudeSafeguardsClassifierModel')}
                        status={claudeSafeguardsModelError ? 'error' : undefined}
                        onChange={(value) => handleClaudeSafeguardsModelChange(String(value ?? ''))}
                      />
                      {claudeSafeguardsModelError ? (
                        <span className={styles.fieldError} role="alert">
                          {claudeSafeguardsModelError === 'tooLong'
                            ? t('settings.gateway.claudeAutoMode.modelTooLong', {
                                max: CLAUDE_SAFEGUARDS_MODEL_MAX_LEN,
                              })
                            : t('settings.gateway.claudeAutoMode.modelControlChar')}
                        </span>
                      ) : null}
                    </div>
                  </FieldRow>
                  <FieldRow
                    label={t('settings.gateway.fields.claudeSafeguardsTimeout')}
                    help={t('settings.gateway.hints.claudeSafeguardsTimeout')}
                  >
                    <div className={styles.claudeSafeguardsTimeoutControl}>
                      <input
                        className={styles.numberInput}
                        type="number"
                        min={CLAUDE_SAFEGUARDS_TIMEOUT_MIN}
                        max={CLAUDE_SAFEGUARDS_TIMEOUT_MAX}
                        step={1}
                        value={claudeSafeguardsTimeoutInput}
                        aria-label={t('settings.gateway.fields.claudeSafeguardsTimeout')}
                        aria-invalid={claudeSafeguardsTimeoutInvalid || undefined}
                        onChange={(event) =>
                          handleClaudeSafeguardsTimeoutChange(event.currentTarget.value)
                        }
                        onBlur={(event) => commitClaudeSafeguardsTimeout(event.currentTarget.value)}
                        onKeyDown={(event) => {
                          if (event.key === 'Enter') {
                            event.preventDefault();
                            commitClaudeSafeguardsTimeout(event.currentTarget.value);
                          }
                        }}
                      />
                      {claudeSafeguardsTimeoutInvalid ? (
                        <span className={styles.fieldError} role="alert">
                          {t('settings.gateway.claudeAutoMode.timeoutInvalid', {
                            min: CLAUDE_SAFEGUARDS_TIMEOUT_MIN,
                            max: CLAUDE_SAFEGUARDS_TIMEOUT_MAX,
                          })}
                        </span>
                      ) : null}
                    </div>
                  </FieldRow>
                </div>
                {draftSettings.claude_safeguards_enabled
                  && draftSettings.claude_safeguards_classifier_model.trim() === '' ? (
                  <InlineNotice
                    type="warning"
                    className={styles.claudeSafeguardsNotice}
                    title={t('settings.gateway.claudeAutoMode.missingModelTitle')}
                    description={t('settings.gateway.claudeAutoMode.missingModelDescription')}
                  />
                ) : null}
              </div>

              <div className={styles.subGroup}>
                <div className={styles.subGroupLabel}>{t('settings.gateway.subGroups.timeout')}</div>
                <div className={styles.fieldTripleGrid}>
                  <FieldRow
                    label={t('settings.gateway.fields.firstByteTimeout')}
                    help={t('settings.gateway.fieldHelp.firstByteTimeout')}
                  >
                    <input
                      className={styles.numberInput}
                      type="number"
                      min={1}
                      value={draftSettings.streaming_first_byte_timeout_secs}
                      onChange={(event) =>
                        updateDraftSetting(
                          'streaming_first_byte_timeout_secs',
                          toInteger(event.currentTarget.value, draftSettings.streaming_first_byte_timeout_secs, 1),
                        )
                      }
                    />
                  </FieldRow>
                  <FieldRow
                    label={t('settings.gateway.fields.idleTimeout')}
                    help={t('settings.gateway.fieldHelp.idleTimeout')}
                  >
                    <input
                      className={styles.numberInput}
                      type="number"
                      min={1}
                      value={draftSettings.streaming_idle_timeout_secs}
                      onChange={(event) =>
                        updateDraftSetting(
                          'streaming_idle_timeout_secs',
                          toInteger(event.currentTarget.value, draftSettings.streaming_idle_timeout_secs, 1),
                        )
                      }
                    />
                  </FieldRow>
                  <FieldRow
                    label={t('settings.gateway.fields.nonStreamingTimeout')}
                    help={t('settings.gateway.fieldHelp.nonStreamingTimeout')}
                  >
                    <input
                      className={styles.numberInput}
                      type="number"
                      min={1}
                      value={draftSettings.non_streaming_timeout_secs}
                      onChange={(event) =>
                        updateDraftSetting(
                          'non_streaming_timeout_secs',
                          toInteger(event.currentTarget.value, draftSettings.non_streaming_timeout_secs, 1),
                        )
                      }
                    />
                  </FieldRow>
                </div>
                <div className={styles.fieldStack}>
                  <FieldRow
                    label={t('settings.gateway.fields.maxRequestBodyMb')}
                    help={t('settings.gateway.fieldHelp.maxRequestBodyMb')}
                  >
                    <input
                      className={styles.numberInput}
                      type="number"
                      min={MAX_REQUEST_BODY_MB_MIN}
                      max={MAX_REQUEST_BODY_MB_MAX}
                      disabled={maxRequestBodyEnvOverride !== null}
                      value={maxRequestBodyEnvOverride
                        ?? draftSettings.max_request_body_mb}
                      onChange={(event) =>
                        updateDraftSetting(
                          'max_request_body_mb',
                          Math.min(
                            toInteger(
                              event.currentTarget.value,
                              draftSettings.max_request_body_mb,
                              MAX_REQUEST_BODY_MB_MIN,
                            ),
                            MAX_REQUEST_BODY_MB_MAX,
                          ),
                        )
                      }
                    />
                  </FieldRow>
                  {maxRequestBodyEnvOverride !== null ? (
                    <InlineNotice
                      type="info"
                      title={t('settings.gateway.hints.maxRequestBodyEnvOverride', {
                        value: maxRequestBodyEnvOverride,
                      })}
                    />
                  ) : null}
                </div>
              </div>

              <div className={styles.subGroup}>
                <div className={styles.subGroupLabel}>{t('settings.gateway.subGroups.retry')}</div>
                <div className={styles.fieldTripleGrid}>
                  <FieldRow
                    label={t('settings.gateway.fields.perProviderRetry')}
                    help={t('settings.gateway.fieldHelp.perProviderRetry')}
                  >
                    <input
                      className={styles.numberInput}
                      type="number"
                      min={0}
                      value={draftSettings.per_provider_retry_count}
                      onChange={(event) =>
                        updateDraftSetting(
                          'per_provider_retry_count',
                          Math.min(
                            toInteger(event.currentTarget.value, draftSettings.per_provider_retry_count, 0),
                            draftSettings.max_retry_count,
                          ),
                        )
                      }
                    />
                  </FieldRow>
                  <FieldRow
                    label={t('settings.gateway.fields.maxRetry')}
                    help={t('settings.gateway.fieldHelp.maxRetry')}
                  >
                    <input
                      className={styles.numberInput}
                      type="number"
                      min={0}
                      value={draftSettings.max_retry_count}
                      onChange={(event) => {
                        const maxRetryCount = toInteger(event.currentTarget.value, draftSettings.max_retry_count, 0);
                        setDraftSettings((previousSettings) =>
                          previousSettings
                            ? {
                                ...previousSettings,
                                max_retry_count: maxRetryCount,
                                per_provider_retry_count: Math.min(
                                  previousSettings.per_provider_retry_count,
                                  maxRetryCount,
                                ),
                              }
                            : previousSettings,
                        );
                      }}
                    />
                  </FieldRow>
                  <FieldRow
                    label={t('settings.gateway.fields.retryInterval')}
                    help={t('settings.gateway.fieldHelp.retryInterval')}
                  >
                    <input
                      className={styles.numberInput}
                      type="number"
                      min={0}
                      value={draftSettings.retry_interval_secs}
                      onChange={(event) =>
                        updateDraftSetting(
                          'retry_interval_secs',
                          toInteger(event.currentTarget.value, draftSettings.retry_interval_secs, 0),
                        )
                      }
                    />
                  </FieldRow>
                </div>
                <div className={styles.fieldStack}>
                  <FieldRow
                    label={t('settings.gateway.fields.rateLimitRetryBudget')}
                    help={t('settings.gateway.fieldHelp.rateLimitRetryBudget')}
                  >
                    <input
                      className={styles.numberInput}
                      type="number"
                      min={0}
                      max={3600}
                      value={draftSettings.rate_limit_retry_budget_secs}
                      onChange={(event) =>
                        updateDraftSetting(
                          'rate_limit_retry_budget_secs',
                          Math.min(
                            toInteger(
                              event.currentTarget.value,
                              draftSettings.rate_limit_retry_budget_secs,
                              0,
                            ),
                            3600,
                          ),
                        )
                      }
                    />
                  </FieldRow>
                  <FieldRow
                    label={t('settings.gateway.fields.retryableStatusCodes')}
                    help={t('settings.gateway.fieldHelp.retryableStatusCodes')}
                    follow
                  >
                    <div className={styles.inlineControlGroup}>
                      <input
                        className={styles.retryableStatusInput}
                        value={draftSettings.retryable_status_codes ?? DEFAULT_RETRYABLE_STATUS_CODES}
                        placeholder={DEFAULT_RETRYABLE_STATUS_CODES}
                        onChange={(event) =>
                          updateDraftSetting('retryable_status_codes', event.currentTarget.value)
                        }
                      />
                      <button
                        type="button"
                        className={styles.textButton}
                        disabled={
                          (draftSettings.retryable_status_codes ?? '') === DEFAULT_RETRYABLE_STATUS_CODES
                        }
                        onClick={() =>
                          updateDraftAndSave(
                            'retryable_status_codes',
                            DEFAULT_RETRYABLE_STATUS_CODES,
                          )
                        }
                      >
                        {t('settings.gateway.actions.restoreRetryableStatusDefaults')}
                      </button>
                    </div>
                  </FieldRow>
                </div>
              </div>

              <div className={styles.subGroup}>
                <div className={styles.subGroupLabel}>
                  {t('settings.gateway.subGroups.health')}
                  <span
                    style={{
                      marginLeft: 8,
                      fontSize: 10,
                      fontWeight: 400,
                      color: 'var(--color-text-tertiary)',
                    }}
                  >
                    {t('settings.gateway.subGroups.healthHint')}
                  </span>
                </div>
                <div className={styles.fieldTripleGrid}>
                  <FieldRow
                    label={t('settings.gateway.fields.failureThreshold')}
                    help={t('settings.gateway.fieldHelp.failureThreshold')}
                  >
                    <input
                      className={styles.numberInput}
                      type="number"
                      min={1}
                      value={draftSettings.model_failure_score_threshold}
                      onChange={(event) =>
                        updateDraftSetting(
                          'model_failure_score_threshold',
                          toInteger(event.currentTarget.value, draftSettings.model_failure_score_threshold, 1),
                        )
                      }
                    />
                  </FieldRow>
                  <FieldRow
                    label={t('settings.gateway.fields.failureWindow')}
                    help={t('settings.gateway.fieldHelp.failureWindow')}
                  >
                    <input
                      className={styles.numberInput}
                      type="number"
                      min={30}
                      value={draftSettings.model_failure_window_seconds}
                      onChange={(event) =>
                        updateDraftSetting(
                          'model_failure_window_seconds',
                          toInteger(event.currentTarget.value, draftSettings.model_failure_window_seconds, 30),
                        )
                      }
                    />
                  </FieldRow>
                  <FieldRow
                    label={t('settings.gateway.fields.baseCooldown')}
                    help={t('settings.gateway.fieldHelp.baseCooldown')}
                  >
                    <input
                      className={styles.numberInput}
                      type="number"
                      min={30}
                      value={draftSettings.model_base_cooldown_seconds}
                      onChange={(event) =>
                        updateDraftSetting(
                          'model_base_cooldown_seconds',
                          toInteger(event.currentTarget.value, draftSettings.model_base_cooldown_seconds, 30),
                        )
                      }
                    />
                  </FieldRow>
                  <FieldRow
                    label={t('settings.gateway.fields.maxCooldown')}
                    help={t('settings.gateway.fieldHelp.maxCooldown')}
                  >
                    <input
                      className={styles.numberInput}
                      type="number"
                      min={60}
                      value={draftSettings.model_max_cooldown_seconds}
                      onChange={(event) =>
                        updateDraftSetting(
                          'model_max_cooldown_seconds',
                          toInteger(event.currentTarget.value, draftSettings.model_max_cooldown_seconds, 60),
                        )
                      }
                    />
                  </FieldRow>
                  <FieldRow
                    label={t('settings.gateway.fields.probeSuccess')}
                    help={t('settings.gateway.fieldHelp.probeSuccess')}
                  >
                    <input
                      className={styles.numberInput}
                      type="number"
                      min={1}
                      value={draftSettings.half_open_success_required}
                      onChange={(event) =>
                        updateDraftSetting(
                          'half_open_success_required',
                          toInteger(event.currentTarget.value, draftSettings.half_open_success_required, 1),
                        )
                      }
                    />
                  </FieldRow>
                </div>
                <FieldRow
                  label={t('settings.gateway.fields.skipUndeclaredModels')}
                  help={t('settings.gateway.hints.skipUndeclaredModels')}
                  wide
                >
                  <SwitchControl
                    checked={draftSettings.skip_undeclared_models}
                    label={
                      draftSettings.skip_undeclared_models
                        ? t('common.enabled')
                        : t('common.disabled')
                    }
                    onChange={(checked) => updateDraftAndSave('skip_undeclared_models', checked)}
                  />
                </FieldRow>
              </div>
            </div>
          </Section>
          ) : null}

          {/*
            Aggregate mode rewrites the CLI runtime config, but it is controlled
            by its own engage / restore commands instead of the panel's
            auto-saved settings payload.
          */}
          {activeSection === 'aggregate' ? (
          <Section icon={<Route size={15} aria-hidden="true" />} title={t('gateway.aggregate.title')}>
            <div className={styles.aggregateRecommend} role="note">
              <Info className={styles.aggregateRecommendIcon} size={14} aria-hidden="true" />
              <p className={styles.aggregateRecommendText}>
                {t('gateway.aggregate.recommend.body')}
              </p>
              {visibleTabs.includes('plugins') ? (
                <div className={styles.aggregateRecommendActions}>
                  <button
                    type="button"
                    className={styles.aggregateRecommendAction}
                    onClick={() => navigate('/plugins/accounts')}
                  >
                    {t('gateway.aggregate.recommend.openAccounts')}
                  </button>
                  <button
                    type="button"
                    className={styles.aggregateRecommendAction}
                    onClick={() => navigate('/plugins/routes')}
                  >
                    {t('gateway.aggregate.recommend.openRoutes')}
                  </button>
                </div>
              ) : null}
            </div>
            <GatewayAggregateSettings
              running={status?.running ?? false}
              onTakeoverChange={refreshCliStatuses}
            />
          </Section>
          ) : null}

          {activeSection === 'cli' ? (
          <Section icon={<Terminal size={15} aria-hidden="true" />} title={t('settings.gateway.sections.cli')}>
            <p className={styles.perCliHint}>{t('settings.gateway.hints.perCliOverride')}</p>
            <div className={styles.perCliGrid}>
              {CLI_OPTIONS.map((option) => {
                const cliConfig = draftSettings.app_configs?.[option.key] ?? {};
                const cliStatus = cliStatusByKey[option.key];
                const active = isCliTakeoverActive(cliStatus);
                const dot = cliStatus?.dot ?? 'gray';
                return (
                  <div key={option.key} className={styles.perCliBlock}>
                    <div className={styles.perCliTitle} title={cliStatus?.message ?? t('settings.gateway.cliStatus.direct')}>
                      <span>{t(option.labelKey)}</span>
                      <span
                        className={joinClassNames(
                          styles.cliTag,
                          styles[`cliTag_${dot}`],
                          active && styles.cliTagActive,
                        )}
                      >
                        {t(`settings.gateway.cliStatus.${cliStatus?.state ?? 'direct'}`)}
                      </span>
                    </div>
                    <div className={styles.perCliFields}>
                      <label>
                        <span>{t('settings.gateway.perCli.firstByte')}</span>
                        <input
                          className={styles.numberInput}
                          type="number"
                          min={1}
                          placeholder={String(draftSettings.streaming_first_byte_timeout_secs)}
                          value={cliConfig.streaming_first_byte_timeout_secs ?? ''}
                          onChange={(event) =>
                            updateAppProxyConfig(option.key, 'streaming_first_byte_timeout_secs', event.currentTarget.value, 1)
                          }
                        />
                      </label>
                      <label>
                        <span>{t('settings.gateway.perCli.idle')}</span>
                        <input
                          className={styles.numberInput}
                          type="number"
                          min={1}
                          placeholder={String(draftSettings.streaming_idle_timeout_secs)}
                          value={cliConfig.streaming_idle_timeout_secs ?? ''}
                          onChange={(event) =>
                            updateAppProxyConfig(option.key, 'streaming_idle_timeout_secs', event.currentTarget.value, 1)
                          }
                        />
                      </label>
                      <label>
                        <span>{t('settings.gateway.perCli.nonStreaming')}</span>
                        <input
                          className={styles.numberInput}
                          type="number"
                          min={1}
                          placeholder={String(draftSettings.non_streaming_timeout_secs)}
                          value={cliConfig.non_streaming_timeout_secs ?? ''}
                          onChange={(event) =>
                            updateAppProxyConfig(option.key, 'non_streaming_timeout_secs', event.currentTarget.value, 1)
                          }
                        />
                      </label>
                      <label>
                        <span>{t('settings.gateway.perCli.providerRetry')}</span>
                        <input
                          className={styles.numberInput}
                          type="number"
                          min={0}
                          placeholder={String(draftSettings.per_provider_retry_count)}
                          value={cliConfig.per_provider_retry_count ?? ''}
                          onChange={(event) =>
                            updateAppProxyConfig(option.key, 'per_provider_retry_count', event.currentTarget.value, 0)
                          }
                        />
                      </label>
                      <label>
                        <span>{t('settings.gateway.perCli.maxRetry')}</span>
                        <input
                          className={styles.numberInput}
                          type="number"
                          min={0}
                          placeholder={String(draftSettings.max_retry_count)}
                          value={cliConfig.max_retry_count ?? ''}
                          onChange={(event) =>
                            updateAppProxyConfig(option.key, 'max_retry_count', event.currentTarget.value, 0)
                          }
                        />
                      </label>
                      <label>
                        <span>{t('settings.gateway.perCli.retryInterval')}</span>
                        <input
                          className={styles.numberInput}
                          type="number"
                          min={0}
                          placeholder={String(draftSettings.retry_interval_secs)}
                          value={cliConfig.retry_interval_secs ?? ''}
                          onChange={(event) =>
                            updateAppProxyConfig(option.key, 'retry_interval_secs', event.currentTarget.value, 0)
                          }
                        />
                      </label>
                    </div>
                  </div>
                );
              })}
            </div>
          </Section>
          ) : null}

          {activeSection === 'logs' ? (
          <Section icon={<FileText size={15} aria-hidden="true" />} title={t('settings.gateway.sections.logs')}>
            <div className={styles.fieldStack}>
              <FieldRow
                label={t('settings.gateway.fields.requestLog')}
                help={t('settings.gateway.hints.requestLog')}
                wide
              >
                <SwitchControl
                  checked={draftSettings.request_log_enabled}
                  label={draftSettings.request_log_enabled ? t('common.enabled') : t('common.disabled')}
                  onChange={handleRequestLogEnabledToggle}
                />
              </FieldRow>
              <FieldRow
                label={t('settings.gateway.fields.metrics')}
                help={t('settings.gateway.hints.metrics')}
                wide
              >
                <SwitchControl
                  checked={draftSettings.metrics_enabled}
                  label={draftSettings.metrics_enabled ? t('common.enabled') : t('common.disabled')}
                  onChange={(checked) => updateDraftAndSave('metrics_enabled', checked)}
                />
              </FieldRow>
              <FieldRow
                label={t('settings.gateway.fields.sessionUsage')}
                help={t('settings.gateway.hints.sessionUsage')}
                wide
              >
                <SwitchControl
                  checked={draftSettings.session_usage_enabled}
                  label={
                    draftSettings.session_usage_enabled
                      ? t('common.enabled')
                      : t('common.disabled')
                  }
                  onChange={(checked) => updateDraftAndSave('session_usage_enabled', checked)}
                />
              </FieldRow>
              <FieldRow
                label={t('settings.gateway.fields.sessionUsageSyncInterval')}
                help={t('settings.gateway.hints.sessionUsageSyncInterval')}
              >
                <div
                  className={styles.intervalControl}
                  onKeyDown={(event) => {
                    if (event.key === 'Enter') {
                      event.preventDefault();
                      commitSessionSyncInterval(sessionSyncIntervalInput);
                    }
                  }}
                >
                  <AutoComplete
                    size="small"
                    className={styles.intervalInput}
                    popupMatchSelectWidth={false}
                    value={sessionSyncIntervalInput}
                    disabled={!draftSettings.session_usage_enabled}
                    options={sessionSyncIntervalOptions}
                    aria-label={t('settings.gateway.fields.sessionUsageSyncInterval')}
                    onChange={(value) => setSessionSyncIntervalInput(String(value))}
                    onSelect={(value) => commitSessionSyncInterval(String(value))}
                    onBlur={() => commitSessionSyncInterval(sessionSyncIntervalInput)}
                  />
                  <span className={styles.intervalUnit} aria-hidden="true">s</span>
                </div>
              </FieldRow>
              <div className={styles.logParts} aria-label={t('settings.gateway.fields.detailStorage')}>
                <label className={styles.checkItem}>
                  <input
                    type="checkbox"
                    checked={draftSettings.store_headers}
                    disabled={!draftSettings.request_log_enabled}
                    onChange={(event) => handleLogPartToggle('store_headers', event.currentTarget.checked)}
                  />
                  <span>{t('settings.gateway.logParts.headers')}</span>
                </label>
                <label className={styles.checkItem}>
                  <input
                    type="checkbox"
                    checked={draftSettings.store_request_body}
                    disabled={!draftSettings.request_log_enabled}
                    onChange={(event) => handleLogPartToggle('store_request_body', event.currentTarget.checked)}
                  />
                  <span>{t('settings.gateway.logParts.requestBody')}</span>
                </label>
                <label className={styles.checkItem}>
                  <input
                    type="checkbox"
                    checked={draftSettings.store_response_body}
                    disabled={!draftSettings.request_log_enabled}
                    onChange={(event) => handleLogPartToggle('store_response_body', event.currentTarget.checked)}
                  />
                  <span>{t('settings.gateway.logParts.response')}</span>
                </label>
              </div>
              <div className={styles.fieldTripleGrid}>
                <FieldRow label={t('settings.gateway.fields.retentionDays')}>
                  <input
                    className={styles.numberInput}
                    type="number"
                    min={1}
                    value={draftSettings.log_retention_days}
                    onChange={(event) =>
                      updateDraftSetting(
                        'log_retention_days',
                        toInteger(event.currentTarget.value, draftSettings.log_retention_days, 1),
                      )
                    }
                  />
                </FieldRow>
                <FieldRow label={t('settings.gateway.fields.maxDirSize')}>
                  <input
                    className={styles.numberInput}
                    type="number"
                    min={1}
                    value={draftSettings.log_max_dir_size_mb}
                    onChange={(event) =>
                      updateDraftSetting(
                        'log_max_dir_size_mb',
                        toInteger(event.currentTarget.value, draftSettings.log_max_dir_size_mb, 1),
                      )
                    }
                  />
                </FieldRow>
                <FieldRow label={t('settings.gateway.fields.maxBodySize')}>
                  <input
                    className={styles.numberInput}
                    type="number"
                    min={1}
                    value={draftSettings.log_max_body_size_kb}
                    onChange={(event) =>
                      updateDraftSetting(
                        'log_max_body_size_kb',
                        toInteger(event.currentTarget.value, draftSettings.log_max_body_size_kb, 1),
                      )
                    }
                  />
                </FieldRow>
              </div>
            </div>
            <div className={styles.footerMetrics}>
              <div>
                <Gauge size={14} aria-hidden="true" />
                <span>{t('settings.gateway.metrics.logLevel', { level: deriveRequestLogLevel(draftSettings) })}</span>
              </div>
              <div>
                <FileText size={14} aria-hidden="true" />
                <span>{t('settings.gateway.metrics.logStorage')}</span>
              </div>
            </div>
          </Section>
          ) : null}
        </div>
      </SettingsSplitLayout>
    </div>
  );
};

export default GatewaySettingsPanel;
