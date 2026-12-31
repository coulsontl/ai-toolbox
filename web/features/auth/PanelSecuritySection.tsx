import React from 'react';
import { useTranslation } from 'react-i18next';
import {
  AppButton,
  AppIconButton,
  AppInput,
  AppSwitch,
  InlineNotice,
  Modal,
  Select,
} from '@/ui';
import { Check, Copy, Plus, RefreshCw, Trash2 } from 'lucide-react';
import { useRuntimeStore } from '@/stores/runtimeStore';
import { copyTextToClipboard } from '@/services/clipboardApi';
import {
  PanelSecurityError,
  addPanelManualIpBan,
  clearPanelSecurityBans,
  getPanelSecurityBans,
  getPanelSecurityConfig,
  savePanelEntry,
  savePanelGatewayBanPolicy,
  savePanelIpWhitelist,
  savePanelLoginBanPolicy,
  unbanPanelSecurityIp,
  type PanelIpBanConfigResponse,
  type PanelIpWhitelistRule,
  type PanelIpWhitelistScope,
  type PanelLoginBanScope,
  type PanelLoginBruteForceConfig,
  type PanelSecurityConfigResponse,
} from '@/services/panelSecurityApi';
import type {
  GatewayBruteForceConfig,
  IpBanEntry,
  IpBanScope,
  IpBanSource,
} from '@/services/pluginsApi';
import {
  DEFAULT_MANUAL_BAN_DURATION_MINUTES,
  GATEWAY_BAN_LIMITS,
  MANUAL_BAN_DURATION_OPTIONS,
  PANEL_LOGIN_BAN_LIMITS,
  formatBanRemainingDuration,
  formatUnixSecondsToLocalDateTime,
  manualBanDurationToPayload,
  parseIntegerInRange,
  validateManualBanIp,
  type ManualBanDurationMinutes,
} from '@/features/coding/plugins/utils/apiKeyAccessHelpers';
import {
  addIpWhitelistRule,
  buildPanelEntryPreviewUrl,
  generateRandomPanelEntryPath,
  normalizePanelEntryPath,
  removeIpWhitelistRule,
  validatePanelEntryPath,
  type PanelEntryValidationError,
} from './panelSecurityHelpers';
import styles from './PanelSecuritySection.module.less';

type FeedbackNotice = { type: 'success' | 'error' | 'warning' | 'info'; message: string };

const formatPanelError = (error: unknown, fallback: string): string => {
  if (error instanceof PanelSecurityError) {
    return error.message || fallback;
  }
  if (error instanceof Error) {
    return error.message || fallback;
  }
  return typeof error === 'string' && error ? error : fallback;
};

/**
 * Settings -> Security "Panel & access security" block, server mode only.
 *
 * Hosts the global IP allowlist and the dedicated panel entry path. Desktop
 * builds never render this section.
 */
const PanelSecuritySection: React.FC = () => {
  const { t } = useTranslation();
  const runtimeMode = useRuntimeStore((state) => state.runtimeMode);

  const [config, setConfig] = React.useState<PanelSecurityConfigResponse | null>(null);
  const [loading, setLoading] = React.useState(false);
  const [loadError, setLoadError] = React.useState<string | null>(null);
  const loadSeqRef = React.useRef(0);

  // IP allowlist draft: explicit save keeps half-finished rules from being
  // persisted and triggering the server's lock-out guard.
  const [whitelistEnabled, setWhitelistEnabled] = React.useState(false);
  const [exemptLoopback, setExemptLoopback] = React.useState(true);
  const [whitelistScope, setWhitelistScope] = React.useState<PanelIpWhitelistScope>('all');
  const [rules, setRules] = React.useState<PanelIpWhitelistRule[]>([]);
  const [ruleCidrInput, setRuleCidrInput] = React.useState('');
  const [ruleRemarkInput, setRuleRemarkInput] = React.useState('');
  const [ruleError, setRuleError] = React.useState<string | null>(null);
  const [whitelistSaving, setWhitelistSaving] = React.useState(false);
  const [whitelistNotice, setWhitelistNotice] = React.useState<FeedbackNotice | null>(null);

  // Panel entry draft.
  const [entryEnabled, setEntryEnabled] = React.useState(false);
  const [entryPathInput, setEntryPathInput] = React.useState('');
  const [entryError, setEntryError] = React.useState<string | null>(null);
  const [entrySaving, setEntrySaving] = React.useState(false);
  const [entryNotice, setEntryNotice] = React.useState<FeedbackNotice | null>(null);
  const [previewCopied, setPreviewCopied] = React.useState(false);
  const copyTimerRef = React.useRef<ReturnType<typeof setTimeout> | null>(null);

  // IP blacklist, brute-force policies and active bans (single endpoint).
  const [banConfig, setBanConfig] = React.useState<PanelIpBanConfigResponse | null>(null);
  const [bansLoading, setBansLoading] = React.useState(false);
  const [bansError, setBansError] = React.useState<string | null>(null);
  const [bansNotice, setBansNotice] = React.useState<FeedbackNotice | null>(null);
  const [unbanningKey, setUnbanningKey] = React.useState<string | null>(null);
  const [clearingBans, setClearingBans] = React.useState(false);
  const bansSeqRef = React.useRef(0);

  // Panel login brute-force policy (numeric fields save explicitly).
  const [panelThresholdInput, setPanelThresholdInput] = React.useState('');
  const [panelBaseBanMinutesInput, setPanelBaseBanMinutesInput] = React.useState('');
  const [panelPolicySaving, setPanelPolicySaving] = React.useState(false);
  const [panelPolicyNotice, setPanelPolicyNotice] = React.useState<FeedbackNotice | null>(null);

  // Gateway API 401 brute-force policy (numeric fields save explicitly).
  const [gatewayThresholdInput, setGatewayThresholdInput] = React.useState('');
  const [gatewayWindowInput, setGatewayWindowInput] = React.useState('');
  const [gatewayBanMinutesInput, setGatewayBanMinutesInput] = React.useState('');
  const [gatewayPolicySaving, setGatewayPolicySaving] = React.useState(false);
  const [gatewayPolicyNotice, setGatewayPolicyNotice] = React.useState<FeedbackNotice | null>(null);

  // Manual IP ban form.
  const [manualIpInput, setManualIpInput] = React.useState('');
  const [manualDurationMinutes, setManualDurationMinutes] = React.useState<ManualBanDurationMinutes>(
    DEFAULT_MANUAL_BAN_DURATION_MINUTES,
  );
  const [manualReasonInput, setManualReasonInput] = React.useState('');
  const [manualBanSaving, setManualBanSaving] = React.useState(false);
  const [manualBanNotice, setManualBanNotice] = React.useState<FeedbackNotice | null>(null);

  const applyConfig = React.useCallback((next: PanelSecurityConfigResponse) => {
    setConfig(next);
    setWhitelistEnabled(next.ipWhitelist.enabled);
    setExemptLoopback(next.ipWhitelist.exemptLoopback);
    setWhitelistScope(next.ipWhitelist.scope);
    setRules([...(next.ipWhitelist.rules ?? [])]);
    setEntryEnabled(next.panelEntry.enabled);
    setEntryPathInput(next.panelEntry.entryPath ?? '');
  }, []);

  const loadConfig = React.useCallback(async () => {
    const seq = ++loadSeqRef.current;
    setLoading(true);
    setLoadError(null);
    try {
      const next = await getPanelSecurityConfig();
      if (loadSeqRef.current !== seq) {
        return;
      }
      applyConfig(next);
    } catch (error) {
      if (loadSeqRef.current !== seq) {
        return;
      }
      setLoadError(formatPanelError(error, ''));
    } finally {
      if (loadSeqRef.current === seq) {
        setLoading(false);
      }
    }
  }, [applyConfig]);

  const applyBanConfig = React.useCallback((next: PanelIpBanConfigResponse) => {
    setBanConfig(next);
    setPanelThresholdInput(String(next.panelLogin.failureThreshold));
    setPanelBaseBanMinutesInput(String(next.panelLogin.baseBanMinutes));
    setGatewayThresholdInput(String(next.gatewayApi.threshold));
    setGatewayWindowInput(String(next.gatewayApi.windowSecs));
    setGatewayBanMinutesInput(String(next.gatewayApi.banMinutes));
  }, []);

  const loadBans = React.useCallback(async () => {
    const seq = ++bansSeqRef.current;
    setBansLoading(true);
    setBansError(null);
    try {
      const response = await getPanelSecurityBans();
      if (bansSeqRef.current !== seq) {
        return;
      }
      applyBanConfig(response);
    } catch (error) {
      if (bansSeqRef.current !== seq) {
        return;
      }
      setBansError(formatPanelError(error, ''));
    } finally {
      if (bansSeqRef.current === seq) {
        setBansLoading(false);
      }
    }
  }, [applyBanConfig]);

  React.useEffect(() => {
    if (runtimeMode !== 'server') {
      return undefined;
    }
    void loadConfig();
    void loadBans();
    return () => {
      loadSeqRef.current += 1;
      bansSeqRef.current += 1;
    };
  }, [runtimeMode, loadConfig, loadBans]);

  React.useEffect(() => () => {
    if (copyTimerRef.current) {
      clearTimeout(copyTimerRef.current);
    }
  }, []);

  if (runtimeMode !== 'server') {
    return null;
  }

  const currentIp = banConfig?.currentIp?.trim() || config?.currentIp?.trim() || '';
  const trustedProxiesConfigured = config?.trustedProxiesConfigured ?? true;
  const bans = banConfig?.items ?? [];
  const normalizedEntryPath = normalizePanelEntryPath(entryPathInput);
  const entryValidationError = validatePanelEntryPath(entryPathInput);
  const entryPreviewUrl = entryValidationError === null
    ? buildPanelEntryPreviewUrl(
        typeof window !== 'undefined' ? window.location.origin : '',
        normalizedEntryPath,
      )
    : '';

  const panelEntryValidationMessage = (error: PanelEntryValidationError): string => {
    switch (error) {
      case 'empty':
        return t('auth.security.panelEntry.emptyPath');
      case 'invalid_format':
        return t('auth.security.panelEntry.invalidFormat');
      case 'reserved':
        return t('auth.security.panelEntry.reservedPath');
    }
  };

  const renderStatusPill = (enabled: boolean, disabledByEnv: boolean) => {
    if (disabledByEnv) {
      return (
        <span className={`${styles.statusPill} ${styles.statusPillWarning}`}>
          {t('auth.security.statusDisabledByEnv')}
        </span>
      );
    }
    if (enabled) {
      return (
        <span className={`${styles.statusPill} ${styles.statusPillEnabled}`}>
          {t('auth.security.statusEnabled')}
        </span>
      );
    }
    return (
      <span className={`${styles.statusPill} ${styles.statusPillOff}`}>
        {t('auth.security.statusDisabled')}
      </span>
    );
  };

  const renderBanStatusPill = () => {
    if (!banConfig) {
      return null;
    }
    if (banConfig.disabledByEnv) {
      return (
        <span className={`${styles.statusPill} ${styles.statusPillWarning}`}>
          {t('auth.security.statusDisabledByEnv')}
        </span>
      );
    }
    if (banConfig.panelLogin.enabled || banConfig.gatewayApi.enabled) {
      return (
        <span className={`${styles.statusPill} ${styles.statusPillEnabled}`}>
          {t('auth.security.ipBans.statusEnabled')}
        </span>
      );
    }
    return (
      <span className={`${styles.statusPill} ${styles.statusPillOff}`}>
        {t('auth.security.statusDisabled')}
      </span>
    );
  };

  const handleAddRule = () => {
    setRuleError(null);
    const trimmedCidr = ruleCidrInput.trim();
    if (!trimmedCidr) {
      setRuleError(t('auth.security.ipWhitelist.ruleCidrRequired'));
      return;
    }
    const nextRules = addIpWhitelistRule(rules, trimmedCidr, ruleRemarkInput);
    if (nextRules.length === rules.length) {
      setRuleError(t('auth.security.ipWhitelist.ruleDuplicate'));
      return;
    }
    setRules(nextRules);
    setRuleCidrInput('');
    setRuleRemarkInput('');
  };

  const handleAddCurrentIp = () => {
    if (!currentIp) {
      return;
    }
    setRuleError(null);
    setRules((previousRules) => addIpWhitelistRule(previousRules, currentIp, ''));
  };

  const handleRemoveRule = (cidr: string) => {
    setRuleError(null);
    setRules((previousRules) => removeIpWhitelistRule(previousRules, cidr));
  };

  const handleSaveWhitelist = async () => {
    setWhitelistNotice(null);
    setRuleError(null);
    setWhitelistSaving(true);
    try {
      const next = await savePanelIpWhitelist({
        enabled: whitelistEnabled,
        exemptLoopback,
        scope: whitelistScope,
        rules,
      });
      applyConfig(next);
      setWhitelistNotice({ type: 'success', message: t('auth.security.ipWhitelist.saved') });
    } catch (error) {
      if (error instanceof PanelSecurityError && error.code === 'would_lock_out_current_ip') {
        setWhitelistNotice({
          type: 'error',
          message: t('auth.security.ipWhitelist.wouldLockOut'),
        });
      } else {
        setWhitelistNotice({
          type: 'error',
          message: formatPanelError(error, t('auth.security.saveFailed')),
        });
      }
    } finally {
      setWhitelistSaving(false);
    }
  };

  const handleGenerateEntry = () => {
    setEntryPathInput(generateRandomPanelEntryPath(16));
    setEntryError(null);
    setEntryNotice(null);
  };

  const handleSaveEntry = async () => {
    setEntryNotice(null);
    const normalized = normalizePanelEntryPath(entryPathInput);
    const validation = validatePanelEntryPath(entryPathInput);
    if (entryEnabled || normalized) {
      if (validation) {
        setEntryError(panelEntryValidationMessage(validation));
        return;
      }
    }
    setEntryError(null);
    setEntrySaving(true);
    try {
      const next = await savePanelEntry({
        enabled: entryEnabled,
        entryPath: normalized,
      });
      applyConfig(next);
      setEntryNotice({ type: 'success', message: t('auth.security.panelEntry.saved') });
    } catch (error) {
      setEntryNotice({
        type: 'error',
        message: formatPanelError(error, t('auth.security.saveFailed')),
      });
    } finally {
      setEntrySaving(false);
    }
  };

  const handleCopyPreview = async () => {
    if (!entryPreviewUrl) {
      return;
    }
    try {
      await copyTextToClipboard(entryPreviewUrl);
      setPreviewCopied(true);
      if (copyTimerRef.current) {
        clearTimeout(copyTimerRef.current);
      }
      copyTimerRef.current = setTimeout(() => setPreviewCopied(false), 2000);
    } catch (error) {
      setEntryNotice({
        type: 'error',
        message: formatPanelError(error, t('auth.security.panelEntry.copyFailed')),
      });
    }
  };

  const savePanelLoginPolicy = async (
    config: PanelLoginBruteForceConfig,
    successMessage: string,
  ) => {
    setPanelPolicyNotice(null);
    setPanelPolicySaving(true);
    try {
      const next = await savePanelLoginBanPolicy(config);
      setBanConfig(next);
      setPanelThresholdInput(String(next.panelLogin.failureThreshold));
      setPanelBaseBanMinutesInput(String(next.panelLogin.baseBanMinutes));
      setPanelPolicyNotice({ type: 'success', message: successMessage });
    } catch (error) {
      setPanelPolicyNotice({
        type: 'error',
        message: t('auth.security.ipBans.actionFailed', {
          error: formatPanelError(error, t('auth.security.saveFailed')),
        }),
      });
    } finally {
      setPanelPolicySaving(false);
    }
  };

  const handleTogglePanelLoginField = (
    field: 'enabled' | 'progressiveEnabled' | 'exemptLoopback',
    checked: boolean,
  ) => {
    if (!banConfig) {
      return;
    }
    void savePanelLoginPolicy(
      { ...banConfig.panelLogin, [field]: checked },
      t('auth.security.ipBans.panelPolicySaved'),
    );
  };

  const handleChangePanelBanScope = (banScope: PanelLoginBanScope) => {
    if (!banConfig) {
      return;
    }
    void savePanelLoginPolicy(
      { ...banConfig.panelLogin, banScope },
      t('auth.security.ipBans.panelPolicySaved'),
    );
  };

  const handleSavePanelThresholds = () => {
    if (!banConfig) {
      return;
    }
    const failureThreshold = parseIntegerInRange(
      panelThresholdInput,
      PANEL_LOGIN_BAN_LIMITS.failureThreshold.min,
      PANEL_LOGIN_BAN_LIMITS.failureThreshold.max,
    );
    const baseBanMinutes = parseIntegerInRange(
      panelBaseBanMinutesInput,
      PANEL_LOGIN_BAN_LIMITS.baseBanMinutes.min,
      PANEL_LOGIN_BAN_LIMITS.baseBanMinutes.max,
    );
    if (failureThreshold === null || baseBanMinutes === null) {
      setPanelPolicyNotice({
        type: 'error',
        message: t('auth.security.ipBans.panelThresholdsInvalid'),
      });
      return;
    }
    void savePanelLoginPolicy(
      { ...banConfig.panelLogin, failureThreshold, baseBanMinutes },
      t('auth.security.ipBans.panelPolicySaved'),
    );
  };

  const saveGatewayPolicy = async (
    config: GatewayBruteForceConfig,
    successMessage: string,
  ) => {
    setGatewayPolicyNotice(null);
    setGatewayPolicySaving(true);
    try {
      const next = await savePanelGatewayBanPolicy(config);
      setBanConfig(next);
      setGatewayThresholdInput(String(next.gatewayApi.threshold));
      setGatewayWindowInput(String(next.gatewayApi.windowSecs));
      setGatewayBanMinutesInput(String(next.gatewayApi.banMinutes));
      setGatewayPolicyNotice({ type: 'success', message: successMessage });
    } catch (error) {
      setGatewayPolicyNotice({
        type: 'error',
        message: t('auth.security.ipBans.actionFailed', {
          error: formatPanelError(error, t('auth.security.saveFailed')),
        }),
      });
    } finally {
      setGatewayPolicySaving(false);
    }
  };

  const handleToggleGatewayEnabled = (enabled: boolean) => {
    if (!banConfig) {
      return;
    }
    void saveGatewayPolicy(
      { ...banConfig.gatewayApi, enabled },
      t('auth.security.ipBans.gatewayPolicySaved'),
    );
  };

  const handleSaveGatewayThresholds = () => {
    if (!banConfig) {
      return;
    }
    const threshold = parseIntegerInRange(
      gatewayThresholdInput,
      GATEWAY_BAN_LIMITS.threshold.min,
      GATEWAY_BAN_LIMITS.threshold.max,
    );
    const windowSecs = parseIntegerInRange(
      gatewayWindowInput,
      GATEWAY_BAN_LIMITS.windowSecs.min,
      GATEWAY_BAN_LIMITS.windowSecs.max,
    );
    const banMinutes = parseIntegerInRange(
      gatewayBanMinutesInput,
      GATEWAY_BAN_LIMITS.banMinutes.min,
      GATEWAY_BAN_LIMITS.banMinutes.max,
    );
    if (threshold === null || windowSecs === null || banMinutes === null) {
      setGatewayPolicyNotice({
        type: 'error',
        message: t('auth.security.ipBans.gatewayThresholdsInvalid'),
      });
      return;
    }
    void saveGatewayPolicy(
      { ...banConfig.gatewayApi, threshold, windowSecs, banMinutes },
      t('auth.security.ipBans.gatewayPolicySaved'),
    );
  };

  const handleManualBan = async () => {
    setManualBanNotice(null);
    const ipValidation = validateManualBanIp(manualIpInput);
    if (ipValidation === 'required') {
      setManualBanNotice({
        type: 'error',
        message: t('auth.security.ipBans.manualIpRequired'),
      });
      return;
    }
    if (ipValidation === 'invalid') {
      setManualBanNotice({
        type: 'error',
        message: t('auth.security.ipBans.manualIpInvalid'),
      });
      return;
    }
    const ip = manualIpInput.trim();
    setManualBanSaving(true);
    try {
      const next = await addPanelManualIpBan({
        ip,
        durationMinutes: manualBanDurationToPayload(manualDurationMinutes),
        reason: manualReasonInput.trim() || null,
      });
      setBanConfig(next);
      setManualIpInput('');
      setManualReasonInput('');
      setManualBanNotice({
        type: 'success',
        message: t('auth.security.ipBans.manualBanSuccess', { ip }),
      });
    } catch (error) {
      if (error instanceof PanelSecurityError && error.code === 'would_lock_out_current_ip') {
        setManualBanNotice({
          type: 'error',
          message: t('auth.security.ipBans.manualWouldLockOut'),
        });
      } else {
        setManualBanNotice({
          type: 'error',
          message: t('auth.security.ipBans.actionFailed', {
            error: formatPanelError(error, t('auth.security.saveFailed')),
          }),
        });
      }
    } finally {
      setManualBanSaving(false);
    }
  };

  const banSourceLabel = (source: IpBanSource): string => {
    switch (source) {
      case 'gateway_api_key':
        return t('auth.security.ipBans.sourceGateway');
      case 'panel_login':
        return t('auth.security.ipBans.sourcePanel');
      case 'manual':
        return t('auth.security.ipBans.sourceManual');
      default:
        return source;
    }
  };

  const banSourceBadgeClass = (source: IpBanSource): string => {
    switch (source) {
      case 'gateway_api_key':
        return styles.banSourceGateway;
      case 'panel_login':
        return styles.banSourcePanel;
      case 'manual':
        return styles.banSourceManual;
      default:
        return styles.banSourceManual;
    }
  };

  const banScopeLabel = (scope: IpBanScope): string => {
    switch (scope) {
      case 'panel':
        return t('auth.security.ipBans.scopePanel');
      case 'gateway':
        return t('auth.security.ipBans.scopeGateway');
      case 'all':
        return t('auth.security.ipBans.scopeAll');
      default:
        return t('auth.security.ipBans.scopeAll');
    }
  };

  const manualDurationLabel = (minutes: number): string => {
    switch (minutes) {
      case 15:
        return t('auth.security.ipBans.duration15m');
      case 60:
        return t('auth.security.ipBans.duration1h');
      case 360:
        return t('auth.security.ipBans.duration6h');
      case 1440:
        return t('auth.security.ipBans.duration24h');
      case 10080:
        return t('auth.security.ipBans.duration7d');
      default:
        return t('auth.security.ipBans.permanent');
    }
  };

  const manualDurationOptions = MANUAL_BAN_DURATION_OPTIONS.map((minutes) => ({
    value: minutes,
    label: manualDurationLabel(minutes),
  }));

  const updateBanItems = (items: IpBanEntry[]) => {
    setBanConfig((previous) => (previous ? { ...previous, items } : previous));
  };

  const handleUnban = async (entry: IpBanEntry) => {
    const key = `${entry.source}:${entry.ip}`;
    setBansNotice(null);
    setUnbanningKey(key);
    try {
      const response = await unbanPanelSecurityIp(entry.ip, entry.source);
      updateBanItems(response.items ?? []);
      if (response.removed > 0) {
        setBansNotice({
          type: 'success',
          message: t('auth.security.ipBans.unbanSuccess', { ip: entry.ip }),
        });
      } else {
        setBansNotice({
          type: 'warning',
          message: t('auth.security.ipBans.unbanMissing'),
        });
      }
    } catch (error) {
      setBansNotice({
        type: 'error',
        message: t('auth.security.ipBans.actionFailed', {
          error: formatPanelError(error, t('auth.security.saveFailed')),
        }),
      });
    } finally {
      setUnbanningKey(null);
    }
  };

  const performClearBans = async () => {
    setBansNotice(null);
    setClearingBans(true);
    try {
      const response = await clearPanelSecurityBans();
      updateBanItems(response.items ?? []);
      if (response.removed > 0) {
        setBansNotice({
          type: 'success',
          message: t('auth.security.ipBans.clearSuccess', { count: response.removed }),
        });
      } else {
        setBansNotice({
          type: 'info',
          message: t('auth.security.ipBans.clearNothing'),
        });
      }
    } catch (error) {
      setBansNotice({
        type: 'error',
        message: t('auth.security.ipBans.actionFailed', {
          error: formatPanelError(error, t('auth.security.saveFailed')),
        }),
      });
    } finally {
      setClearingBans(false);
    }
  };

  const handleClearBans = () => {
    if (clearingBans) {
      return;
    }
    Modal.confirm({
      title: t('auth.security.ipBans.clearAll'),
      content: t('auth.security.ipBans.currentBansTitle', { count: bans.length }),
      okText: t('common.confirm'),
      cancelText: t('common.cancel'),
      okButtonProps: { danger: true },
      onOk: () => performClearBans(),
    });
  };

  const refreshButton = (
    <AppIconButton
      size="sm"
      variant="ghost"
      icon={<RefreshCw size={13} aria-hidden="true" />}
      title={t('auth.security.refresh')}
      loading={loading}
      disabled={loading || whitelistSaving || entrySaving}
      onClick={() => void loadConfig()}
    />
  );

  return (
    <div className={styles.section}>
      <div className={styles.sectionHeader}>
        <div className={styles.sectionHeading}>
          <span className={styles.sectionTitle}>{t('auth.security.title')}</span>
          <span className={styles.sectionSubtitle}>{t('auth.security.subtitle')}</span>
        </div>
      </div>

      {loadError ? (
        <InlineNotice
          type="error"
          title={t('auth.security.loadFailed', { error: loadError })}
          action={(
            <AppButton size="sm" onClick={() => void loadConfig()}>
              {t('auth.security.loadRetry')}
            </AppButton>
          )}
        />
      ) : null}

      {!config ? (
        <div className={styles.loadingState}>
          {loading || !loadError ? t('common.loading') : null}
        </div>
      ) : (
        <>
          <div className={styles.block}>
            <div className={styles.blockHeader}>
              <div className={styles.blockHeading}>
                <span className={styles.blockTitle}>{t('auth.security.ipWhitelist.title')}</span>
                {renderStatusPill(
                  config.ipWhitelist.enabled,
                  config.ipWhitelist.disabledByEnv,
                )}
              </div>
              {refreshButton}
            </div>

            <div className={styles.settingRow}>
              <div className={styles.settingText}>
                <span className={styles.settingLabel}>
                  {t('auth.security.ipWhitelist.enableLabel')}
                </span>
                <span className={styles.hint}>{t('auth.security.ipWhitelist.enableHint')}</span>
              </div>
              <AppSwitch
                checked={whitelistEnabled}
                ariaLabel={t('auth.security.ipWhitelist.enableLabel')}
                disabled={whitelistSaving}
                onChange={setWhitelistEnabled}
              />
            </div>

            <div className={styles.settingRow}>
              <div className={styles.settingText}>
                <span className={styles.settingLabel}>
                  {t('auth.security.ipWhitelist.exemptLoopbackLabel')}
                </span>
                <span className={styles.hint}>
                  {t('auth.security.ipWhitelist.exemptLoopbackHint')}
                </span>
              </div>
              <AppSwitch
                checked={exemptLoopback}
                ariaLabel={t('auth.security.ipWhitelist.exemptLoopbackLabel')}
                disabled={whitelistSaving}
                onChange={setExemptLoopback}
              />
            </div>

            {whitelistEnabled && !trustedProxiesConfigured ? (
              <InlineNotice
                type="warning"
                title={t('auth.security.ipWhitelist.trustedProxiesNotConfigured')}
              />
            ) : null}

            <div className={styles.scopeRow}>
              <span className={styles.settingLabel}>
                {t('auth.security.ipWhitelist.scopeLabel')}
              </span>
              <Select
                className={styles.scopeSelect}
                value={whitelistScope}
                disabled={whitelistSaving}
                aria-label={t('auth.security.ipWhitelist.scopeLabel')}
                onChange={(value: PanelIpWhitelistScope) => setWhitelistScope(value)}
                options={[
                  { value: 'all', label: t('auth.security.ipWhitelist.scopeAll') },
                  { value: 'panel', label: t('auth.security.ipWhitelist.scopePanel') },
                  { value: 'gateway', label: t('auth.security.ipWhitelist.scopeGateway') },
                ]}
              />
            </div>

            <div className={styles.ruleSection}>
              <div className={styles.ruleHeader}>
                <span className={styles.settingLabel}>
                  {t('auth.security.ipWhitelist.rulesTitle')}
                </span>
                <div className={styles.currentIpGroup}>
                  <span>
                    {t('auth.security.ipWhitelist.currentIp')}{' '}
                    <code className={styles.monoCode}>{currentIp || '-'}</code>
                  </span>
                  <AppButton
                    size="sm"
                    variant="default"
                    icon={<Plus size={13} aria-hidden="true" />}
                    disabled={!currentIp || whitelistSaving}
                    onClick={handleAddCurrentIp}
                  >
                    {t('auth.security.ipWhitelist.addCurrentIp')}
                  </AppButton>
                </div>
              </div>
              <div className={styles.ruleInputRow}>
                <AppInput
                  size="md"
                  className={styles.cidrInput}
                  value={ruleCidrInput}
                  placeholder={t('auth.security.ipWhitelist.cidrPlaceholder')}
                  aria-label={t('auth.security.ipWhitelist.cidrPlaceholder')}
                  disabled={whitelistSaving}
                  onChange={(event) => {
                    setRuleCidrInput(event.target.value);
                    if (ruleError) {
                      setRuleError(null);
                    }
                  }}
                  onKeyDown={(event) => {
                    if (event.key === 'Enter') {
                      event.preventDefault();
                      handleAddRule();
                    }
                  }}
                />
                <AppInput
                  size="md"
                  className={styles.remarkInput}
                  value={ruleRemarkInput}
                  placeholder={t('auth.security.ipWhitelist.remarkPlaceholder')}
                  aria-label={t('auth.security.ipWhitelist.remarkPlaceholder')}
                  disabled={whitelistSaving}
                  onChange={(event) => setRuleRemarkInput(event.target.value)}
                  onKeyDown={(event) => {
                    if (event.key === 'Enter') {
                      event.preventDefault();
                      handleAddRule();
                    }
                  }}
                />
                <AppButton
                  size="md"
                  variant="default"
                  icon={<Plus size={13} aria-hidden="true" />}
                  disabled={whitelistSaving}
                  onClick={handleAddRule}
                >
                  {t('auth.security.ipWhitelist.addRule')}
                </AppButton>
              </div>
              {ruleError ? <InlineNotice type="error" title={ruleError} /> : null}
            </div>

            {rules.length > 0 ? (
              <div className={styles.ruleList}>
                {rules.map((rule) => (
                  <div key={rule.cidr} className={styles.ruleRow}>
                    <code className={styles.ruleCidr}>{rule.cidr}</code>
                    {rule.remark ? (
                      <span className={styles.ruleRemark} title={rule.remark}>
                        {rule.remark}
                      </span>
                    ) : (
                      <span className={styles.ruleRemark} />
                    )}
                    <AppIconButton
                      size="sm"
                      variant="ghost"
                      danger
                      icon={<Trash2 size={13} aria-hidden="true" />}
                      title={t('auth.security.ipWhitelist.ruleDelete')}
                      disabled={whitelistSaving}
                      onClick={() => handleRemoveRule(rule.cidr)}
                    />
                  </div>
                ))}
              </div>
            ) : (
              <div className={styles.emptyRules}>{t('auth.security.ipWhitelist.rulesEmpty')}</div>
            )}

            {whitelistEnabled && rules.length === 0 ? (
              <InlineNotice type="warning" title={t('auth.security.ipWhitelist.rulesEmptyWarning')} />
            ) : null}

            {whitelistNotice ? (
              <InlineNotice
                type={whitelistNotice.type}
                title={whitelistNotice.message}
                closable
                onClose={() => setWhitelistNotice(null)}
              />
            ) : null}

            <div className={styles.footerRow}>
              <span className={styles.envHint}>
                {t('auth.security.ipWhitelist.envDisableHint')}
              </span>
              <AppButton
                variant="primary"
                size="md"
                loading={whitelistSaving}
                disabled={loading || whitelistSaving}
                onClick={() => void handleSaveWhitelist()}
              >
                {t('auth.security.ipWhitelist.save')}
              </AppButton>
            </div>
          </div>

          <div className={`${styles.block} ${styles.blockDivider}`}>
            <div className={styles.blockHeader}>
              <div className={styles.blockHeading}>
                <span className={styles.blockTitle}>{t('auth.security.panelEntry.title')}</span>
                {renderStatusPill(config.panelEntry.enabled, config.panelEntry.disabledByEnv)}
              </div>
              {refreshButton}
            </div>

            <div className={styles.settingRow}>
              <div className={styles.settingText}>
                <span className={styles.settingLabel}>
                  {t('auth.security.panelEntry.enableLabel')}
                </span>
                <span className={styles.hint}>{t('auth.security.panelEntry.enableHint')}</span>
              </div>
              <AppSwitch
                checked={entryEnabled}
                ariaLabel={t('auth.security.panelEntry.enableLabel')}
                disabled={entrySaving}
                onChange={setEntryEnabled}
              />
            </div>

            <div className={styles.entryPathRow}>
              <div className={styles.settingText}>
                <span className={styles.settingLabel}>
                  {t('auth.security.panelEntry.pathLabel')}
                </span>
                <span className={styles.hint}>{t('auth.security.panelEntry.pathHint')}</span>
              </div>
              <div className={styles.entryPathControls}>
                <AppInput
                  size="md"
                  prefix="/"
                  className={styles.entryPathInput}
                  value={entryPathInput}
                  placeholder={t('auth.security.panelEntry.pathPlaceholder')}
                  aria-label={t('auth.security.panelEntry.pathLabel')}
                  invalid={Boolean(entryError)}
                  disabled={entrySaving}
                  onChange={(event) => {
                    setEntryPathInput(event.target.value);
                    if (entryError) {
                      setEntryError(null);
                    }
                  }}
                  onKeyDown={(event) => {
                    if (event.key === 'Enter') {
                      event.preventDefault();
                      void handleSaveEntry();
                    }
                  }}
                />
                <AppButton
                  size="md"
                  variant="default"
                  disabled={entrySaving}
                  onClick={handleGenerateEntry}
                >
                  {t('auth.security.panelEntry.generate')}
                </AppButton>
                <AppButton
                  size="md"
                  variant="primary"
                  loading={entrySaving}
                  disabled={loading || entrySaving}
                  onClick={() => void handleSaveEntry()}
                >
                  {t('auth.security.panelEntry.save')}
                </AppButton>
              </div>
            </div>

            {entryError ? <InlineNotice type="error" title={entryError} /> : null}

            {entryPreviewUrl ? (
              <div className={styles.previewBlock}>
                <span className={styles.hint}>
                  {t('auth.security.panelEntry.previewLabel')}
                </span>
                <div className={styles.previewRow}>
                  <code className={styles.previewUrl} title={entryPreviewUrl}>
                    {entryPreviewUrl}
                  </code>
                  <AppButton
                    size="sm"
                    variant="default"
                    icon={previewCopied
                      ? <Check size={13} aria-hidden="true" />
                      : <Copy size={13} aria-hidden="true" />}
                    onClick={() => void handleCopyPreview()}
                  >
                    {previewCopied
                      ? t('auth.security.panelEntry.copied')
                      : t('auth.security.panelEntry.copy')}
                  </AppButton>
                </div>
                <span className={styles.hint}>{t('auth.security.panelEntry.previewHint')}</span>
              </div>
            ) : null}

            {entryNotice ? (
              <InlineNotice
                type={entryNotice.type}
                title={entryNotice.message}
                closable
                onClose={() => setEntryNotice(null)}
              />
            ) : null}

            <div className={styles.footerRow}>
              <span className={styles.envHint}>
                {t('auth.security.panelEntry.envDisableHint')}
              </span>
            </div>
          </div>

          <div className={`${styles.block} ${styles.blockDivider}`}>
            <div className={styles.blockHeader}>
              <div className={styles.blockHeading}>
                <span className={styles.blockTitle}>{t('auth.security.ipBans.title')}</span>
                {renderBanStatusPill()}
              </div>
              <div className={styles.blockActions}>
                <AppButton
                  size="sm"
                  variant="default"
                  icon={<RefreshCw size={13} aria-hidden="true" />}
                  loading={bansLoading}
                  disabled={
                    clearingBans
                    || panelPolicySaving
                    || gatewayPolicySaving
                    || manualBanSaving
                  }
                  onClick={() => void loadBans()}
                >
                  {t('auth.security.ipBans.refresh')}
                </AppButton>
              </div>
            </div>

            {bansError ? (
              <InlineNotice
                type="error"
                title={t('auth.security.ipBans.loadFailed', { error: bansError })}
                action={(
                  <AppButton size="sm" onClick={() => void loadBans()}>
                    {t('auth.security.loadRetry')}
                  </AppButton>
                )}
              />
            ) : null}

            {!banConfig ? (
              <div className={styles.loadingState}>
                {bansLoading || !bansError ? t('common.loading') : null}
              </div>
            ) : (
              <>
                <div className={styles.banGroup}>
                  <span className={styles.banGroupTitle}>
                    {t('auth.security.ipBans.panelLoginTitle')}
                  </span>

                  <div className={styles.settingRow}>
                    <div className={styles.settingText}>
                      <span className={styles.settingLabel}>
                        {t('auth.security.ipBans.panelEnableLabel')}
                      </span>
                      <span className={styles.hint}>
                        {t('auth.security.ipBans.panelEnableHint')}
                      </span>
                    </div>
                    <AppSwitch
                      checked={banConfig.panelLogin.enabled}
                      ariaLabel={t('auth.security.ipBans.panelEnableLabel')}
                      disabled={panelPolicySaving}
                      onChange={(checked) => handleTogglePanelLoginField('enabled', checked)}
                    />
                  </div>

                  <div className={styles.settingRow}>
                    <div className={styles.settingText}>
                      <span className={styles.settingLabel}>
                        {t('auth.security.ipBans.panelProgressiveLabel')}
                      </span>
                      <span className={styles.hint}>
                        {t('auth.security.ipBans.panelProgressiveHint')}
                      </span>
                    </div>
                    <AppSwitch
                      checked={banConfig.panelLogin.progressiveEnabled}
                      ariaLabel={t('auth.security.ipBans.panelProgressiveLabel')}
                      disabled={panelPolicySaving}
                      onChange={(checked) =>
                        handleTogglePanelLoginField('progressiveEnabled', checked)}
                    />
                  </div>

                  <div className={styles.settingRow}>
                    <div className={styles.settingText}>
                      <span className={styles.settingLabel}>
                        {t('auth.security.ipBans.panelExemptLoopbackLabel')}
                      </span>
                      <span className={styles.hint}>
                        {t('auth.security.ipBans.panelExemptLoopbackHint')}
                      </span>
                    </div>
                    <AppSwitch
                      checked={banConfig.panelLogin.exemptLoopback}
                      ariaLabel={t('auth.security.ipBans.panelExemptLoopbackLabel')}
                      disabled={panelPolicySaving}
                      onChange={(checked) =>
                        handleTogglePanelLoginField('exemptLoopback', checked)}
                    />
                  </div>

                  <div className={styles.thresholdRow}>
                    <div className={styles.thresholdField}>
                      <span className={styles.thresholdLabel}>
                        {t('auth.security.ipBans.failureThresholdLabel')}
                      </span>
                      <AppInput
                        size="md"
                        block
                        type="number"
                        inputMode="numeric"
                        min={PANEL_LOGIN_BAN_LIMITS.failureThreshold.min}
                        max={PANEL_LOGIN_BAN_LIMITS.failureThreshold.max}
                        value={panelThresholdInput}
                        aria-label={t('auth.security.ipBans.failureThresholdLabel')}
                        disabled={panelPolicySaving}
                        onChange={(event) => setPanelThresholdInput(event.target.value)}
                      />
                    </div>
                    <div className={styles.thresholdField}>
                      <span className={styles.thresholdLabel}>
                        {t('auth.security.ipBans.baseBanMinutesLabel')}
                      </span>
                      <AppInput
                        size="md"
                        block
                        type="number"
                        inputMode="numeric"
                        min={PANEL_LOGIN_BAN_LIMITS.baseBanMinutes.min}
                        max={PANEL_LOGIN_BAN_LIMITS.baseBanMinutes.max}
                        value={panelBaseBanMinutesInput}
                        aria-label={t('auth.security.ipBans.baseBanMinutesLabel')}
                        disabled={panelPolicySaving}
                        onChange={(event) => setPanelBaseBanMinutesInput(event.target.value)}
                      />
                    </div>
                    <AppButton
                      size="md"
                      variant="default"
                      loading={panelPolicySaving}
                      disabled={panelPolicySaving || bansLoading}
                      onClick={handleSavePanelThresholds}
                    >
                      {t('auth.security.ipBans.saveThresholds')}
                    </AppButton>
                  </div>

                  <div className={styles.scopeRow}>
                    <span className={styles.settingLabel}>
                      {t('auth.security.ipBans.panelScopeLabel')}
                    </span>
                    <Select
                      className={styles.scopeSelect}
                      value={banConfig.panelLogin.banScope}
                      disabled={panelPolicySaving}
                      aria-label={t('auth.security.ipBans.panelScopeLabel')}
                      onChange={handleChangePanelBanScope}
                      options={[
                        {
                          value: 'panel',
                          label: t('auth.security.ipBans.panelScopeOptionPanel'),
                        },
                        {
                          value: 'all',
                          label: t('auth.security.ipBans.panelScopeOptionAll'),
                        },
                      ]}
                    />
                  </div>
                  <span className={styles.hint}>
                    {banConfig.panelLogin.banScope === 'all'
                      ? t('auth.security.ipBans.panelScopeHintAll')
                      : t('auth.security.ipBans.panelScopeHintPanel')}
                  </span>

                  {panelPolicyNotice ? (
                    <InlineNotice
                      type={panelPolicyNotice.type}
                      title={panelPolicyNotice.message}
                      closable
                      onClose={() => setPanelPolicyNotice(null)}
                    />
                  ) : null}
                </div>

                <div className={`${styles.banGroup} ${styles.banGroupDivider}`}>
                  <div className={styles.settingRow}>
                    <div className={styles.settingText}>
                      <span className={styles.settingLabel}>
                        {t('auth.security.ipBans.gatewayEnableLabel')}
                      </span>
                      <span className={styles.hint}>
                        {t('auth.security.ipBans.gatewayEnableHint')}
                      </span>
                    </div>
                    <AppSwitch
                      checked={banConfig.gatewayApi.enabled}
                      ariaLabel={t('auth.security.ipBans.gatewayEnableLabel')}
                      disabled={gatewayPolicySaving}
                      onChange={handleToggleGatewayEnabled}
                    />
                  </div>

                  <div className={`${styles.thresholdRow} ${styles.thresholdRowThree}`}>
                    <div className={styles.thresholdField}>
                      <span className={styles.thresholdLabel}>
                        {t('auth.security.ipBans.gatewayThresholdLabel')}
                      </span>
                      <AppInput
                        size="md"
                        block
                        type="number"
                        inputMode="numeric"
                        min={GATEWAY_BAN_LIMITS.threshold.min}
                        max={GATEWAY_BAN_LIMITS.threshold.max}
                        value={gatewayThresholdInput}
                        aria-label={t('auth.security.ipBans.gatewayThresholdLabel')}
                        disabled={gatewayPolicySaving}
                        onChange={(event) => setGatewayThresholdInput(event.target.value)}
                      />
                    </div>
                    <div className={styles.thresholdField}>
                      <span className={styles.thresholdLabel}>
                        {t('auth.security.ipBans.gatewayWindowLabel')}
                      </span>
                      <AppInput
                        size="md"
                        block
                        type="number"
                        inputMode="numeric"
                        min={GATEWAY_BAN_LIMITS.windowSecs.min}
                        max={GATEWAY_BAN_LIMITS.windowSecs.max}
                        value={gatewayWindowInput}
                        aria-label={t('auth.security.ipBans.gatewayWindowLabel')}
                        disabled={gatewayPolicySaving}
                        onChange={(event) => setGatewayWindowInput(event.target.value)}
                      />
                    </div>
                    <div className={styles.thresholdField}>
                      <span className={styles.thresholdLabel}>
                        {t('auth.security.ipBans.gatewayBanMinutesLabel')}
                      </span>
                      <AppInput
                        size="md"
                        block
                        type="number"
                        inputMode="numeric"
                        min={GATEWAY_BAN_LIMITS.banMinutes.min}
                        max={GATEWAY_BAN_LIMITS.banMinutes.max}
                        value={gatewayBanMinutesInput}
                        aria-label={t('auth.security.ipBans.gatewayBanMinutesLabel')}
                        disabled={gatewayPolicySaving}
                        onChange={(event) => setGatewayBanMinutesInput(event.target.value)}
                      />
                    </div>
                    <AppButton
                      size="md"
                      variant="default"
                      loading={gatewayPolicySaving}
                      disabled={gatewayPolicySaving || bansLoading}
                      onClick={handleSaveGatewayThresholds}
                    >
                      {t('auth.security.ipBans.saveGatewayThresholds')}
                    </AppButton>
                  </div>

                  {gatewayPolicyNotice ? (
                    <InlineNotice
                      type={gatewayPolicyNotice.type}
                      title={gatewayPolicyNotice.message}
                      closable
                      onClose={() => setGatewayPolicyNotice(null)}
                    />
                  ) : null}
                </div>

                <div className={`${styles.banGroup} ${styles.banGroupDivider}`}>
                  <div className={styles.banGroupHeader}>
                    <span className={styles.banGroupTitle}>
                      {t('auth.security.ipBans.manualTitle')}
                    </span>
                    <span className={styles.currentIpText}>
                      {t('auth.security.ipBans.currentIpLabel', { ip: currentIp || '-' })}
                    </span>
                  </div>
                  <div className={styles.ruleInputRow}>
                    <AppInput
                      size="md"
                      className={styles.manualIpInput}
                      value={manualIpInput}
                      placeholder={t('auth.security.ipBans.manualIpPlaceholder')}
                      aria-label={t('auth.security.ipBans.manualIpPlaceholder')}
                      disabled={manualBanSaving}
                      onChange={(event) => {
                        setManualIpInput(event.target.value);
                        if (manualBanNotice) {
                          setManualBanNotice(null);
                        }
                      }}
                      onKeyDown={(event) => {
                        if (event.key === 'Enter') {
                          event.preventDefault();
                          void handleManualBan();
                        }
                      }}
                    />
                    <Select
                      className={styles.manualDurationSelect}
                      value={manualDurationMinutes}
                      disabled={manualBanSaving}
                      aria-label={t('auth.security.ipBans.manualDurationLabel')}
                      onChange={(value: ManualBanDurationMinutes) =>
                        setManualDurationMinutes(value)}
                      options={manualDurationOptions}
                    />
                    <AppInput
                      size="md"
                      className={styles.remarkInput}
                      value={manualReasonInput}
                      placeholder={t('auth.security.ipBans.manualReasonPlaceholder')}
                      aria-label={t('auth.security.ipBans.manualReasonPlaceholder')}
                      disabled={manualBanSaving}
                      onChange={(event) => setManualReasonInput(event.target.value)}
                      onKeyDown={(event) => {
                        if (event.key === 'Enter') {
                          event.preventDefault();
                          void handleManualBan();
                        }
                      }}
                    />
                    <AppButton
                      size="md"
                      variant="primary"
                      loading={manualBanSaving}
                      disabled={manualBanSaving}
                      onClick={() => void handleManualBan()}
                    >
                      {t('auth.security.ipBans.manualBanButton')}
                    </AppButton>
                  </div>
                  {manualBanNotice ? (
                    <InlineNotice
                      type={manualBanNotice.type}
                      title={manualBanNotice.message}
                      closable
                      onClose={() => setManualBanNotice(null)}
                    />
                  ) : null}
                </div>

                <div className={`${styles.banGroup} ${styles.banGroupDivider}`}>
                  <div className={styles.banGroupHeader}>
                    <span className={styles.banGroupTitle}>
                      {t('auth.security.ipBans.currentBansTitle', { count: bans.length })}
                    </span>
                    {bans.length > 0 ? (
                      <AppButton
                        size="sm"
                        variant="danger"
                        loading={clearingBans}
                        disabled={bansLoading || unbanningKey !== null}
                        onClick={handleClearBans}
                      >
                        {t('auth.security.ipBans.clearAll')}
                      </AppButton>
                    ) : null}
                  </div>

                  {bansLoading && bans.length === 0 ? (
                    <div className={styles.emptyRules}>{t('common.loading')}</div>
                  ) : null}

                  {!bansLoading && bans.length === 0 ? (
                    <div className={styles.emptyRules}>{t('auth.security.ipBans.empty')}</div>
                  ) : null}

                  {bans.length > 0 ? (
                    <div className={styles.banList}>
                      {bans.map((entry) => {
                        const key = `${entry.source}:${entry.ip}`;
                        const reason = entry.reason?.trim();
                        const isPermanent = Boolean(entry.permanent)
                          || entry.remainingSecs == null;
                        return (
                          <div key={key} className={styles.banRow}>
                            <code
                              className={styles.banIp}
                              title={t('auth.security.ipBans.bannedAt', {
                                time: formatUnixSecondsToLocalDateTime(entry.bannedAt),
                              })}
                            >
                              {entry.ip}
                            </code>
                            <span
                              className={`${styles.banSourceBadge} ${
                                banSourceBadgeClass(entry.source)
                              }`}
                            >
                              {banSourceLabel(entry.source)}
                            </span>
                            <span className={styles.banScopeBadge}>
                              {banScopeLabel(entry.scope)}
                            </span>
                            <span className={styles.banReason} title={reason || undefined}>
                              {reason
                                ? t('auth.security.ipBans.reasonLabel', { reason })
                                : t('auth.security.ipBans.failureCount', {
                                    count: entry.failureCount,
                                  })}
                            </span>
                            <span className={styles.banMeta}>
                              {isPermanent
                                ? t('auth.security.ipBans.permanent')
                                : t('auth.security.ipBans.remaining', {
                                    duration: formatBanRemainingDuration(
                                      entry.remainingSecs ?? 0,
                                      t,
                                    ),
                                  })}
                            </span>
                            <span className={styles.banSpacer} aria-hidden="true" />
                            <AppButton
                              size="sm"
                              variant="default"
                              loading={unbanningKey === key}
                              disabled={clearingBans || (unbanningKey !== null
                                && unbanningKey !== key)}
                              onClick={() => void handleUnban(entry)}
                            >
                              {t('auth.security.ipBans.unban')}
                            </AppButton>
                          </div>
                        );
                      })}
                    </div>
                  ) : null}

                  {bansNotice ? (
                    <InlineNotice
                      type={bansNotice.type}
                      title={bansNotice.message}
                      closable
                      onClose={() => setBansNotice(null)}
                    />
                  ) : null}
                </div>

                <div className={`${styles.footerRow} ${styles.banGroupDivider}`}>
                  <span className={styles.envHint}>
                    {t('auth.security.ipBans.footerHint')}
                  </span>
                </div>
              </>
            )}
          </div>
        </>
      )}
    </div>
  );
};

export default PanelSecuritySection;
