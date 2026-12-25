import React from 'react';
import { App, Input, InputNumber, Modal, Select, Switch, Tooltip } from 'antd';
import { Check, Eraser, Gauge, Plus, Radar, RefreshCw, Trash2, Undo2 } from 'lucide-react';
import type { TFunction } from 'i18next';
import { useTranslation } from 'react-i18next';
import {
  detectCustomChannelUsage,
  listCustomChannelUsageTemplates,
  saveCustomChannelUsageConfig,
  testCustomChannelUsage,
  type BuiltinUsageTemplateMeta,
  type ChannelQuotaItem,
  type CustomChannelUsageConfigPatchInput,
  type CustomChannelUsagePathConfig,
  type CustomChannelUsageTestResult,
  type CustomChannelView,
  type DetectUsageTemplateResult,
} from '@/services';
import InlineNotice from '@/components/common/InlineNotice';
import { SegmentedTabs } from '@/components/common/SegmentedTabs';
import {
  computeChannelKeyRef,
  formatChannelQuotaItemDisplay,
  formatChannelQuotaKeyPreview,
  getChannelQuotaItemPercent,
} from '../utils/customChannelHelpers';
import { formatPluginError } from '../utils/pluginFormatters';
import styles from './CustomChannelModals.module.less';

interface CustomChannelUsageModalProps {
  open: boolean;
  channel: CustomChannelView | null;
  onClose: () => void;
  onSaved: (channel: CustomChannelView) => void;
}

type UsageMode = 'builtin' | 'path';

interface UsageHeaderRow {
  id: number;
  name: string;
  value: string;
}

type BuiltUsagePatch =
  | { ok: true; patch: CustomChannelUsageConfigPatchInput }
  | { ok: false; error: string };

const PATH_METHODS = ['GET', 'POST', 'PUT', 'PATCH', 'DELETE', 'HEAD'] as const;
const AUTO_REFRESH_PRESETS: readonly number[] = [0, 5, 15, 30, 60, 120, 360, 1440];
const TEMPLATE_CATEGORY_ORDER = ['balance', 'plan', 'relay'] as const;

function templateLabel(meta: BuiltinUsageTemplateMeta, preferChinese: boolean): string {
  return preferChinese
    ? (meta.zhLabel || meta.label)
    : (meta.label || meta.zhLabel);
}

function templateDescription(meta: BuiltinUsageTemplateMeta, preferChinese: boolean): string {
  return preferChinese
    ? (meta.zhDescription || meta.description)
    : (meta.description || meta.zhDescription);
}

function categoryLabel(t: TFunction, category: string): string {
  switch (category) {
    case 'balance':
      return t('plugins.accounts.custom.usageModal.category.balance');
    case 'plan':
      return t('plugins.accounts.custom.usageModal.category.plan');
    case 'relay':
      return t('plugins.accounts.custom.usageModal.category.relay');
    default:
      return category;
  }
}

function quotaItemKindLabel(t: TFunction, kind: string): string {
  switch (kind) {
    case 'balance':
      return t('plugins.accounts.custom.usageModal.kind.balance');
    case 'window':
      return t('plugins.accounts.custom.usageModal.kind.window');
    case 'text':
      return t('plugins.accounts.custom.usageModal.kind.text');
    default:
      return kind;
  }
}

function detectReasonText(t: TFunction, reason: string): string {
  switch (reason) {
    case 'official_host':
      return t('plugins.accounts.custom.usageModal.detect.reason.officialHost');
    case 'local_host_skipped':
      return t('plugins.accounts.custom.usageModal.detect.reason.localHostSkipped');
    case 'no_api_key':
      return t('plugins.accounts.custom.usageModal.detect.reason.noApiKey');
    case 'invalid_base_url':
      return t('plugins.accounts.custom.usageModal.detect.reason.invalidBaseUrl');
    case 'probe_sub2api':
    case 'probe_newapi_token':
    case 'probe_newapi':
      return t('plugins.accounts.custom.usageModal.detect.reason.probeMatched');
    case 'not_detected':
      return t('plugins.accounts.custom.usageModal.detect.reason.notDetected');
    case 'client_error':
      return t('plugins.accounts.custom.usageModal.detect.reason.clientError');
    default:
      if (reason.startsWith('probe_')) {
        return t('plugins.accounts.custom.usageModal.detect.reason.probeMatched');
      }
      return reason;
  }
}

/** Configure and test a custom channel's declarative usage query. */
const CustomChannelUsageModal: React.FC<CustomChannelUsageModalProps> = ({
  open,
  channel,
  onClose,
  onSaved,
}) => {
  const { t, i18n } = useTranslation();
  const { message } = App.useApp();

  const lastInitRef = React.useRef<string | null>(null);
  const headerRowIdRef = React.useRef(0);
  const requestSeqRef = React.useRef(0);

  const [templates, setTemplates] = React.useState<BuiltinUsageTemplateMeta[]>([]);
  const [templatesLoading, setTemplatesLoading] = React.useState(false);
  const [templatesError, setTemplatesError] = React.useState<string | null>(null);

  const [enabled, setEnabled] = React.useState(false);
  const [mode, setMode] = React.useState<UsageMode>('builtin');
  const [templateId, setTemplateId] = React.useState('');
  const [baseUrl, setBaseUrl] = React.useState('');
  const [apiKeyInput, setApiKeyInput] = React.useState('');
  const [apiKeyCleared, setApiKeyCleared] = React.useState(false);
  const [accessTokenInput, setAccessTokenInput] = React.useState('');
  const [accessTokenCleared, setAccessTokenCleared] = React.useState(false);
  const [userId, setUserId] = React.useState('');

  const [pathUrl, setPathUrl] = React.useState('');
  const [pathMethod, setPathMethod] = React.useState<string>('GET');
  const [headerRows, setHeaderRows] = React.useState<UsageHeaderRow[]>([]);
  const [pathBody, setPathBody] = React.useState('');
  const [pathExtractExpr, setPathExtractExpr] = React.useState('');

  const [timeoutSecs, setTimeoutSecs] = React.useState(10);
  const [refreshChoice, setRefreshChoice] = React.useState<string>('0');
  const [customRefreshMinutes, setCustomRefreshMinutes] = React.useState(30);

  const [detecting, setDetecting] = React.useState(false);
  const [detectResult, setDetectResult] = React.useState<DetectUsageTemplateResult | null>(null);
  const [detectError, setDetectError] = React.useState<string | null>(null);

  const [testing, setTesting] = React.useState(false);
  const [testResult, setTestResult] = React.useState<CustomChannelUsageTestResult | null>(null);
  const [testRequestError, setTestRequestError] = React.useState<string | null>(null);

  const [saving, setSaving] = React.useState(false);
  const [formError, setFormError] = React.useState<string | null>(null);

  const [keyRefByKey, setKeyRefByKey] = React.useState<Record<string, string>>({});
  const [testKeyRef, setTestKeyRef] = React.useState('');

  const createHeaderRow = React.useCallback((name = '', value = ''): UsageHeaderRow => {
    headerRowIdRef.current += 1;
    return { id: headerRowIdRef.current, name, value };
  }, []);

  // Sync draft fields from the channel whenever the dialog opens fresh.
  React.useEffect(() => {
    if (!open) {
      lastInitRef.current = null;
      return;
    }
    if (!channel || lastInitRef.current === channel.id) {
      return;
    }
    lastInitRef.current = channel.id;
    requestSeqRef.current += 1;
    const usage = channel.usageQuery ?? null;
    setEnabled(usage?.enabled ?? true);
    setMode(usage?.mode === 'path' ? 'path' : 'builtin');
    setTemplateId(usage?.templateId ?? '');
    setBaseUrl(usage?.baseUrl ?? '');
    setApiKeyInput('');
    setApiKeyCleared(false);
    setAccessTokenInput('');
    setAccessTokenCleared(false);
    setUserId(usage?.userId ?? '');
    setPathUrl(usage?.pathConfig?.url ?? '');
    setPathMethod((usage?.pathConfig?.method || 'GET').toUpperCase());
    const headerEntries = Object.entries(usage?.pathConfig?.headers ?? {});
    setHeaderRows(
      headerEntries.length > 0
        ? headerEntries.map(([name, value]) => createHeaderRow(name, value))
        : [createHeaderRow()],
    );
    setPathBody(usage?.pathConfig?.body ?? '');
    setPathExtractExpr(usage?.pathConfig?.extractExpr ?? '');
    setTimeoutSecs(usage?.timeoutSecs ?? 10);
    const initialRefresh = usage?.autoRefreshMinutes ?? 0;
    const isPreset = AUTO_REFRESH_PRESETS.includes(initialRefresh);
    setRefreshChoice(isPreset ? String(initialRefresh) : 'custom');
    setCustomRefreshMinutes(isPreset ? 30 : initialRefresh);
    setDetecting(false);
    setDetectResult(null);
    setDetectError(null);
    setTesting(false);
    setTestResult(null);
    setTestRequestError(null);
    setSaving(false);
    setFormError(null);
    setTestKeyRef('');
  }, [open, channel, createHeaderRow]);

  // Built-in template metadata is static per host; reload each time the dialog
  // opens so a failed earlier fetch can recover on retry/reopen.
  const reloadTemplates = React.useCallback(() => {
    setTemplatesLoading(true);
    setTemplatesError(null);
    listCustomChannelUsageTemplates()
      .then((list) => {
        setTemplates(list);
      })
      .catch((error) => {
        setTemplatesError(formatPluginError(error));
      })
      .finally(() => {
        setTemplatesLoading(false);
      });
  }, []);

  React.useEffect(() => {
    if (!open) {
      return;
    }
    let cancelled = false;
    setTemplatesLoading(true);
    setTemplatesError(null);
    listCustomChannelUsageTemplates()
      .then((list) => {
        if (!cancelled) {
          setTemplates(list);
        }
      })
      .catch((error) => {
        if (!cancelled) {
          setTemplatesError(formatPluginError(error));
        }
      })
      .finally(() => {
        if (!cancelled) {
          setTemplatesLoading(false);
        }
      });
    return () => {
      cancelled = true;
    };
  }, [open]);

  // WebCrypto hashes let multi-key channels pick the exact snapshot to test
  // without sending the plaintext key anywhere.
  React.useEffect(() => {
    if (!open || !channel) {
      setKeyRefByKey({});
      setTestKeyRef('');
      return;
    }
    let cancelled = false;
    const keys = (channel.apiKeys ?? []).filter((key) => key.trim() !== '');
    void Promise.all(keys.map(async (key) => {
      try {
        const keyRef = await computeChannelKeyRef(key);
        return [key, keyRef] as const;
      } catch {
        return null;
      }
    })).then((results) => {
      if (cancelled) {
        return;
      }
      const next: Record<string, string> = {};
      for (const entry of results) {
        if (entry) {
          next[entry[0]] = entry[1];
        }
      }
      setKeyRefByKey(next);
      setTestKeyRef((current) => {
        if (current && Object.values(next).includes(current)) {
          return current;
        }
        const disabled = new Set(channel.disabledApiKeys ?? []);
        const firstActive = (channel.apiKeys ?? []).find(
          (key) => key.trim() !== '' && !disabled.has(key) && next[key],
        );
        return firstActive ? next[firstActive] : '';
      });
    });
    return () => {
      cancelled = true;
    };
  }, [open, channel]);

  const preferChinese = (i18n.language ?? '').toLowerCase().startsWith('zh');
  const usageView = channel?.usageQuery ?? null;

  const selectedTemplate = React.useMemo(() => {
    const fromList = templates.find((meta) => meta.id === templateId);
    if (fromList) {
      return fromList;
    }
    if (detectResult?.template && detectResult.template.id === templateId) {
      return detectResult.template;
    }
    return null;
  }, [templates, templateId, detectResult]);

  const templateGroups = React.useMemo(() => {
    const grouped = new Map<string, BuiltinUsageTemplateMeta[]>();
    for (const meta of templates) {
      const list = grouped.get(meta.category) ?? [];
      list.push(meta);
      grouped.set(meta.category, list);
    }
    const ordered = [
      ...TEMPLATE_CATEGORY_ORDER.filter((category) => grouped.has(category)),
      ...Array.from(grouped.keys()).filter(
        (category) => !(TEMPLATE_CATEGORY_ORDER as readonly string[]).includes(category),
      ),
    ];
    return ordered.map((category) => ({
      label: categoryLabel(t, category),
      options: (grouped.get(category) ?? []).map((meta) => ({
        value: meta.id,
        label: templateLabel(meta, preferChinese),
      })),
    }));
  }, [templates, preferChinese, t]);

  const autoRefreshOptions = React.useMemo(() => [
    ...AUTO_REFRESH_PRESETS.map((minutes) => ({
      value: String(minutes),
      label: minutes === 0
        ? t('plugins.accounts.custom.usageModal.autoRefreshManual')
        : t('plugins.accounts.custom.usageModal.autoRefreshEvery', { minutes }),
    })),
    {
      value: 'custom',
      label: t('plugins.accounts.custom.usageModal.autoRefreshCustom'),
    },
  ], [t]);

  const hasStoredApiKeyOverride = Boolean(usageView?.hasOverrideApiKey);
  const hasStoredAccessToken = Boolean(usageView?.hasAccessToken);
  const overrideApiKeyActive = apiKeyInput.trim() !== ''
    || (!apiKeyCleared && hasStoredApiKeyOverride);
  const hasEffectiveAccessToken = accessTokenInput.trim() !== ''
    || (!accessTokenCleared && hasStoredAccessToken);

  const accountScopeActive = mode === 'builtin' && (
    templateId === 'newapi_account'
    || (templateId === 'aihubmix' && hasEffectiveAccessToken)
    || Boolean(selectedTemplate?.accountScope)
  );

  const activeApiKeys = React.useMemo(() => {
    const disabled = new Set(channel?.disabledApiKeys ?? []);
    return (channel?.apiKeys ?? []).filter(
      (key) => key.trim() !== '' && !disabled.has(key),
    );
  }, [channel?.apiKeys, channel?.disabledApiKeys]);

  const testKeyOptions = React.useMemo(() => activeApiKeys
    .map((key) => ({ key, keyRef: keyRefByKey[key] }))
    .filter((entry): entry is { key: string; keyRef: string } => Boolean(entry.keyRef))
    .map((entry) => ({
      value: entry.keyRef,
      label: formatChannelQuotaKeyPreview(entry.key),
    })), [activeApiKeys, keyRefByKey]);

  const showTestKeySelect = !accountScopeActive
    && !overrideApiKeyActive
    && testKeyOptions.length > 1;
  const effectiveTestKeyRef = showTestKeySelect
    && testKeyRef
    && testKeyOptions.some((option) => option.value === testKeyRef)
    ? testKeyRef
    : undefined;

  const resolveAutoRefreshMinutes = (): number => {
    const raw = refreshChoice === 'custom'
      ? customRefreshMinutes
      : Number(refreshChoice);
    if (!Number.isFinite(raw)) {
      return 0;
    }
    return Math.min(1440, Math.max(0, Math.round(raw)));
  };

  const clampTimeoutSecs = (): number => {
    if (!Number.isFinite(timeoutSecs)) {
      return 10;
    }
    return Math.min(30, Math.max(2, Math.round(timeoutSecs)));
  };

  const buildConfigPatch = (): BuiltUsagePatch => {
    const patch: CustomChannelUsageConfigPatchInput = {
      enabled,
      mode,
      timeoutSecs: clampTimeoutSecs(),
      autoRefreshMinutes: resolveAutoRefreshMinutes(),
      baseUrl: baseUrl.trim(),
    };
    if (mode === 'builtin') {
      const trimmedTemplateId = templateId.trim();
      if (!trimmedTemplateId) {
        return {
          ok: false,
          error: t('plugins.accounts.custom.usageModal.error.templateRequired'),
        };
      }
      patch.templateId = trimmedTemplateId;
      if (selectedTemplate?.requiresAccessToken) {
        if (accessTokenInput.trim() !== '') {
          patch.accessToken = accessTokenInput.trim();
        } else if (accessTokenCleared) {
          patch.accessToken = '';
        }
      }
      if (selectedTemplate?.requiresUserId) {
        patch.userId = userId.trim();
      }
    } else {
      const url = pathUrl.trim();
      if (!url) {
        return {
          ok: false,
          error: t('plugins.accounts.custom.usageModal.error.urlRequired'),
        };
      }
      const extractExpr = pathExtractExpr.trim();
      if (!extractExpr) {
        return {
          ok: false,
          error: t('plugins.accounts.custom.usageModal.error.extractRequired'),
        };
      }
      const headers: Record<string, string> = {};
      for (const row of headerRows) {
        const name = row.name.trim();
        const value = row.value.trim();
        if (!name && !value) {
          continue;
        }
        if (!name) {
          return {
            ok: false,
            error: t('plugins.accounts.custom.usageModal.error.headerNameRequired'),
          };
        }
        headers[name] = value;
      }
      const pathConfig: CustomChannelUsagePathConfig = {
        url,
        method: pathMethod,
        headers,
        extractExpr,
      };
      if (pathBody.trim() !== '') {
        pathConfig.body = pathBody;
      }
      patch.pathConfig = pathConfig;
    }
    if (apiKeyInput.trim() !== '') {
      patch.apiKey = apiKeyInput.trim();
    } else if (apiKeyCleared) {
      patch.apiKey = '';
    }
    return { ok: true, patch };
  };

  const handleDetect = async () => {
    if (!channel) {
      return;
    }
    const requestSeq = requestSeqRef.current;
    setDetecting(true);
    setDetectError(null);
    setDetectResult(null);
    try {
      const detectApiKey = apiKeyInput.trim() || (apiKeyCleared
        ? activeApiKeys.find((key) => key.trim() !== '')
        : undefined);
      const result = await detectCustomChannelUsage({
        channelId: channel.id,
        baseUrl: baseUrl.trim() || undefined,
        apiKey: detectApiKey,
      });
      if (requestSeqRef.current !== requestSeq) {
        return;
      }
      setDetectResult(result);
      if (result.matched && result.templateId) {
        setMode('builtin');
        setTemplateId(result.templateId);
        const normalizedChannelBase = channel.baseUrl.trim().replace(/\/+$/, '');
        const detectedBase = (result.baseUrl ?? '').trim().replace(/\/+$/, '');
        if (detectedBase && detectedBase !== normalizedChannelBase) {
          setBaseUrl(result.baseUrl ?? '');
        }
      }
    } catch (error) {
      if (requestSeqRef.current === requestSeq) {
        setDetectError(formatPluginError(error));
      }
    } finally {
      if (requestSeqRef.current === requestSeq) {
        setDetecting(false);
      }
    }
  };

  const handleTest = async () => {
    if (!channel) {
      return;
    }
    const built = buildConfigPatch();
    if (!built.ok) {
      setTestResult(null);
      setTestRequestError(built.error);
      return;
    }
    const requestSeq = requestSeqRef.current;
    setTesting(true);
    setFormError(null);
    setTestRequestError(null);
    setTestResult(null);
    try {
      const result = await testCustomChannelUsage({
        channelId: channel.id,
        config: built.patch,
        keyRef: effectiveTestKeyRef,
      });
      if (requestSeqRef.current !== requestSeq) {
        return;
      }
      setTestResult(result);
    } catch (error) {
      if (requestSeqRef.current === requestSeq) {
        setTestRequestError(formatPluginError(error));
      }
    } finally {
      if (requestSeqRef.current === requestSeq) {
        setTesting(false);
      }
    }
  };

  const handleSave = async () => {
    if (!channel) {
      return;
    }
    const built = buildConfigPatch();
    if (!built.ok) {
      setFormError(built.error);
      return;
    }
    setSaving(true);
    setFormError(null);
    try {
      const saved = await saveCustomChannelUsageConfig({
        channelId: channel.id,
        ...built.patch,
      });
      onSaved(saved);
      message.success(t('plugins.accounts.custom.usageModal.saved'));
      onClose();
    } catch (error) {
      setFormError(t('plugins.accounts.custom.usageModal.saveFailed', {
        error: formatPluginError(error),
      }));
    } finally {
      setSaving(false);
    }
  };

  const updateHeaderRow = (id: number, patch: Partial<Pick<UsageHeaderRow, 'name' | 'value'>>) => {
    setHeaderRows((current) => current.map(
      (row) => (row.id === id ? { ...row, ...patch } : row),
    ));
  };

  const removeHeaderRow = (id: number) => {
    setHeaderRows((current) => current.filter((row) => row.id !== id));
  };

  const busy = saving || testing || detecting;

  const renderQuotaItems = (items: ChannelQuotaItem[]) => (
    <div className={styles.usageResultList}>
      {items.map((item, index) => {
        const percent = getChannelQuotaItemPercent(item);
        const invalid = item.isValid === false;
        const label = item.label?.trim() || quotaItemKindLabel(t, item.kind);
        const levelClass = percent !== null && percent >= 90
          ? styles.usageProgressError
          : percent !== null && percent >= 70
            ? styles.usageProgressWarning
            : '';
        return (
          <div
            key={`${item.kind}-${label}-${index}`}
            className={styles.usageResultRow}
          >
            <div className={styles.usageResultMain}>
              <span className={styles.usageResultLabel}>{label}</span>
              <span className={`${styles.usageResultValue} ${
                invalid ? styles.usageResultInvalid : ''
              }`}>
                {formatChannelQuotaItemDisplay(item)}
              </span>
            </div>
            {percent !== null ? (
              <div className={styles.usageProgressTrack}>
                <div
                  className={`${styles.usageProgressFill} ${levelClass}`}
                  style={{ width: `${percent}%` }}
                />
              </div>
            ) : null}
            {item.resetsAt?.trim() ? (
              <span className={styles.usageResultMeta}>
                {t('plugins.accounts.custom.usageModal.resetsAt', {
                  time: item.resetsAt.trim(),
                })}
              </span>
            ) : null}
          </div>
        );
      })}
    </div>
  );

  const selectedTemplateDescription = selectedTemplate
    ? templateDescription(selectedTemplate, preferChinese)
    : '';
  const selectedTemplateHosts = selectedTemplate?.defaultHosts?.join(', ') ?? '';

  const detectMatchedLabel = detectResult?.template
    ? templateLabel(detectResult.template, preferChinese)
    : (detectResult?.templateId ?? templates.find((meta) => meta.id === templateId)?.id ?? '');

  return (
    <Modal
      open={open && Boolean(channel)}
      title={channel
        ? t('plugins.accounts.custom.usageModal.title', { name: channel.name })
        : ''}
      width="min(860px, 94vw)"
      footer={null}
      onCancel={saving ? undefined : onClose}
      mask={{ closable: !saving }}
      rootClassName={styles.modalRoot}
    >
      <div className={styles.content}>
        <div className={styles.sectionCard}>
          <div className={styles.usageTopBar}>
            <div className={styles.usageTopLeft}>
              <Switch
                checked={enabled}
                disabled={saving}
                aria-label={t('plugins.accounts.custom.usageModal.enabledLabel')}
                onChange={setEnabled}
              />
              <div className={styles.usageTopText}>
                <span className={styles.usageTopTitle}>
                  {t('plugins.accounts.custom.usageModal.enabledLabel')}
                </span>
                <span className={styles.sectionHint}>
                  {t('plugins.accounts.custom.usageModal.enabledHint')}
                </span>
              </div>
            </div>
            <button
              type="button"
              className={styles.actionButton}
              disabled={busy || !channel}
              onClick={() => void handleDetect()}
            >
              {detecting
                ? <RefreshCw size={14} className={styles.spinningIcon} aria-hidden="true" />
                : <Radar size={14} aria-hidden="true" />}
              <span>{t('plugins.accounts.custom.usageModal.detect.button')}</span>
            </button>
          </div>

          {detectError ? (
            <InlineNotice
              type="error"
              title={t('plugins.accounts.custom.usageModal.detect.failed')}
              description={detectError}
            />
          ) : null}

          {detectResult && !detectError ? (
            <InlineNotice
              type={detectResult.matched
                ? 'success'
                : detectResult.reason === 'client_error'
                  ? 'error'
                  : 'info'}
              title={detectResult.matched
                ? t('plugins.accounts.custom.usageModal.detect.matched', {
                  template: detectMatchedLabel || '—',
                })
                : detectResult.reason === 'client_error'
                  ? t('plugins.accounts.custom.usageModal.detect.failed')
                  : t('plugins.accounts.custom.usageModal.detect.unmatched')}
              description={detectReasonText(t, detectResult.reason)}
            />
          ) : null}

          {detectResult?.preview ? (
            <div className={styles.usageDetectPreview}>
              {detectResult.preview.plan?.trim() ? (
                <div className={styles.usageResultMetaRow}>
                  <span>
                    {t('plugins.accounts.custom.usageModal.planLabel', {
                      plan: detectResult.preview.plan.trim(),
                    })}
                  </span>
                </div>
              ) : null}
              {!detectResult.preview.ok && detectResult.preview.error ? (
                <InlineNotice
                  type="warning"
                  title={t('plugins.accounts.custom.usageModal.detect.previewFailed')}
                  description={detectResult.preview.error}
                />
              ) : null}
              {detectResult.preview.items.length > 0
                ? renderQuotaItems(detectResult.preview.items)
                : null}
            </div>
          ) : null}
        </div>

        <div className={styles.sectionCard}>
          <div className={styles.sectionHeaderRow}>
            <div className={styles.sectionTitleGroup}>
              <h3 className={styles.modalSectionTitle}>
                {t('plugins.accounts.custom.usageModal.sourceTitle')}
              </h3>
              <span className={styles.sectionHint}>
                {t('plugins.accounts.custom.usageModal.sourceHint')}
              </span>
            </div>
          </div>

          <div className={styles.formFieldRow}>
            <span className={styles.formLabel}>
              {t('plugins.accounts.custom.usageModal.modeLabel')}
            </span>
            <div className={styles.formControl}>
              <SegmentedTabs<UsageMode>
                value={mode}
                ariaLabel={t('plugins.accounts.custom.usageModal.modeLabel')}
                options={[
                  {
                    value: 'builtin',
                    label: t('plugins.accounts.custom.usageModal.mode.builtin'),
                  },
                  {
                    value: 'path',
                    label: t('plugins.accounts.custom.usageModal.mode.path'),
                  },
                ]}
                onChange={(value) => {
                  const nextMode = value === 'path' ? 'path' : 'builtin';
                  if (nextMode !== mode) {
                    setMode(nextMode);
                    setDetectResult(null);
                    setTestResult(null);
                  }
                }}
              />
            </div>
          </div>

          {mode === 'builtin' ? (
            <>
              <div className={styles.formFieldRow}>
                <span className={styles.formLabel}>
                  {t('plugins.accounts.custom.usageModal.templateLabel')}
                </span>
                <div className={styles.formControlStack}>
                  <Select
                    className={styles.selectStrategy}
                    value={templateId || undefined}
                    options={templateGroups}
                    loading={templatesLoading}
                    showSearch={{ optionFilterProp: 'label' }}
                    placeholder={t('plugins.accounts.custom.usageModal.templatePlaceholder')}
                    onChange={(value) => {
                      if (value !== templateId) {
                        setTemplateId(value);
                        setDetectResult(null);
                        setTestResult(null);
                      }
                    }}
                  />
                  {templatesError ? (
                    <InlineNotice
                      type="error"
                      title={t('plugins.accounts.custom.usageModal.templatesFailed')}
                      description={templatesError}
                      action={(
                        <button
                          type="button"
                          className={styles.smallButton}
                          disabled={templatesLoading}
                          onClick={reloadTemplates}
                        >
                          {t('plugins.accounts.custom.usageModal.retry')}
                        </button>
                      )}
                    />
                  ) : null}
                  {selectedTemplate ? (
                    <span className={styles.inlineHint}>
                      {selectedTemplateDescription}
                      {selectedTemplateHosts
                        ? ` · ${t('plugins.accounts.custom.usageModal.defaultHosts', {
                          hosts: selectedTemplateHosts,
                        })}`
                        : ''}
                    </span>
                  ) : null}
                </div>
              </div>

              {selectedTemplate?.requiresAccessToken ? (
                <div className={styles.formFieldRow}>
                  <span className={styles.formLabel}>
                    {t('plugins.accounts.custom.usageModal.accessTokenLabel')}
                  </span>
                  <div className={styles.formControlStack}>
                    <div className={styles.usageSecretRow}>
                      <Input.Password
                        value={accessTokenInput}
                        autoComplete="new-password"
                        disabled={saving}
                        onChange={(event) => {
                          setAccessTokenInput(event.target.value);
                          if (event.target.value.trim() !== '') {
                            setAccessTokenCleared(false);
                          }
                        }}
                        placeholder={accessTokenCleared
                          ? t('plugins.accounts.custom.usageModal.secretWillClear')
                          : hasStoredAccessToken
                            ? t('plugins.accounts.custom.usageModal.secretSavedPlaceholder', {
                              preview: usageView?.accessTokenPreview ?? '',
                            })
                            : t('plugins.accounts.custom.usageModal.accessTokenPlaceholder')}
                      />
                      <span className={styles.usageSecretActions}>
                        {hasStoredAccessToken && !accessTokenCleared ? (
                          <button
                            type="button"
                            className={styles.smallButton}
                            disabled={saving}
                            onClick={() => {
                              setAccessTokenInput('');
                              setAccessTokenCleared(true);
                            }}
                          >
                            <Eraser size={12} aria-hidden="true" />
                            <span>{t('plugins.accounts.custom.usageModal.clearSecret')}</span>
                          </button>
                        ) : null}
                        {accessTokenCleared ? (
                          <button
                            type="button"
                            className={styles.smallButton}
                            disabled={saving}
                            onClick={() => setAccessTokenCleared(false)}
                          >
                            <Undo2 size={12} aria-hidden="true" />
                            <span>{t('plugins.accounts.custom.usageModal.undoClear')}</span>
                          </button>
                        ) : null}
                      </span>
                    </div>
                    <span className={styles.inlineHint}>
                      {t('plugins.accounts.custom.usageModal.accessTokenHint')}
                    </span>
                  </div>
                </div>
              ) : null}

              {selectedTemplate?.requiresUserId ? (
                <div className={styles.formFieldRow}>
                  <span className={styles.formLabel}>
                    {t('plugins.accounts.custom.usageModal.userIdLabel')}
                  </span>
                  <div className={styles.formControlStack}>
                    <Input
                      value={userId}
                      disabled={saving}
                      onChange={(event) => setUserId(event.target.value)}
                      placeholder={t('plugins.accounts.custom.usageModal.userIdPlaceholder')}
                    />
                    <span className={styles.inlineHint}>
                      {t('plugins.accounts.custom.usageModal.userIdHint')}
                    </span>
                  </div>
                </div>
              ) : null}
            </>
          ) : (
            <>
              <div className={styles.formFieldRow}>
                <span className={styles.formLabel}>
                  {t('plugins.accounts.custom.usageModal.path.urlLabel')}
                </span>
                <div className={styles.formControlStack}>
                  <Input
                    className={styles.usageMonoInput}
                    value={pathUrl}
                    disabled={saving}
                    onChange={(event) => setPathUrl(event.target.value)}
                    placeholder="{{baseUrl}}/api/usage"
                  />
                  <span className={styles.inlineHint}>
                    {t('plugins.accounts.custom.usageModal.path.urlHint')}{' '}
                    <code className={styles.usageInlineCode}>{'{{baseUrl}}'}</code>
                    {' / '}
                    <code className={styles.usageInlineCode}>{'{{apiKey}}'}</code>
                  </span>
                </div>
              </div>

              <div className={styles.formFieldRow}>
                <span className={styles.formLabel}>
                  {t('plugins.accounts.custom.usageModal.path.methodLabel')}
                </span>
                <div className={styles.formControl}>
                  <Select
                    className={styles.usageSelect}
                    value={pathMethod}
                    options={PATH_METHODS.map((method) => ({
                      value: method,
                      label: method,
                    }))}
                    onChange={(value) => setPathMethod(value)}
                  />
                </div>
              </div>

              <div className={`${styles.formFieldRow} ${styles.modelsFieldRow}`}>
                <span className={styles.formLabel}>
                  {t('plugins.accounts.custom.usageModal.path.headersLabel')}
                </span>
                <div className={styles.formControlStack}>
                  {headerRows.length > 0 ? (
                    <div className={styles.usageHeaderRows}>
                      {headerRows.map((row) => (
                        <div key={row.id} className={styles.usageHeaderRow}>
                          <Input
                            className={styles.usageHeaderNameInput}
                            value={row.name}
                            disabled={saving}
                            onChange={(event) => updateHeaderRow(row.id, {
                              name: event.target.value,
                            })}
                            placeholder={t('plugins.accounts.custom.usageModal.path.headerNamePlaceholder')}
                          />
                          <Input
                            className={styles.usageHeaderValueInput}
                            value={row.value}
                            disabled={saving}
                            onChange={(event) => updateHeaderRow(row.id, {
                              value: event.target.value,
                            })}
                            placeholder={t('plugins.accounts.custom.usageModal.path.headerValuePlaceholder')}
                          />
                          <Tooltip
                            title={t('plugins.accounts.custom.usageModal.path.removeHeader')}
                          >
                            <button
                              type="button"
                              className={`${styles.rowIconButton} ${styles.rowIconButtonDanger}`}
                              aria-label={t('plugins.accounts.custom.usageModal.path.removeHeader')}
                              disabled={saving}
                              onClick={() => removeHeaderRow(row.id)}
                            >
                              <Trash2 size={14} aria-hidden="true" />
                            </button>
                          </Tooltip>
                        </div>
                      ))}
                    </div>
                  ) : null}
                  <div>
                    <button
                      type="button"
                      className={styles.smallButton}
                      disabled={saving}
                      onClick={() => setHeaderRows((current) => [
                        ...current,
                        createHeaderRow(),
                      ])}
                    >
                      <Plus size={12} aria-hidden="true" />
                      <span>{t('plugins.accounts.custom.usageModal.path.addHeader')}</span>
                    </button>
                  </div>
                </div>
              </div>

              <div className={`${styles.formFieldRow} ${styles.modelsFieldRow}`}>
                <span className={styles.formLabel}>
                  {t('plugins.accounts.custom.usageModal.path.bodyLabel')}
                </span>
                <div className={styles.formControlStack}>
                  <Input.TextArea
                    className={styles.apiKeyTextarea}
                    autoSize={{ minRows: 2, maxRows: 6 }}
                    value={pathBody}
                    disabled={saving}
                    onChange={(event) => setPathBody(event.target.value)}
                    placeholder={'{"key":"{{apiKey}}"}'}
                  />
                  <span className={styles.inlineHint}>
                    {t('plugins.accounts.custom.usageModal.path.bodyHint')}
                  </span>
                </div>
              </div>

              <div className={styles.formFieldRow}>
                <span className={styles.formLabel}>
                  {t('plugins.accounts.custom.usageModal.path.extractLabel')}
                </span>
                <div className={styles.formControlStack}>
                  <Input
                    className={styles.usageMonoInput}
                    value={pathExtractExpr}
                    disabled={saving}
                    onChange={(event) => setPathExtractExpr(event.target.value)}
                    placeholder="$data.quota / 500000; 5h: data.used / data.limit %"
                  />
                  <span className={styles.inlineHint}>
                    {t('plugins.accounts.custom.usageModal.path.extractHint')}
                  </span>
                </div>
              </div>
            </>
          )}

          <div className={styles.usageOverrideDivider}>
            <span className={styles.usageOverrideTitle}>
              {t('plugins.accounts.custom.usageModal.overrideTitle')}
            </span>
          </div>

          <div className={styles.formFieldRow}>
            <span className={styles.formLabel}>
              {t('plugins.accounts.custom.usageModal.baseUrlLabel')}
            </span>
            <div className={styles.formControlStack}>
              <Input
                className={styles.usageMonoInput}
                value={baseUrl}
                disabled={saving}
                onChange={(event) => setBaseUrl(event.target.value)}
                placeholder={channel?.baseUrl || 'https://api.example.com'}
              />
              <span className={styles.inlineHint}>
                {t('plugins.accounts.custom.usageModal.baseUrlHint')}
              </span>
            </div>
          </div>

          <div className={styles.formFieldRow}>
            <span className={styles.formLabel}>
              {t('plugins.accounts.custom.usageModal.apiKeyLabel')}
            </span>
            <div className={styles.formControlStack}>
              <div className={styles.usageSecretRow}>
                <Input.Password
                  value={apiKeyInput}
                  autoComplete="new-password"
                  disabled={saving}
                  onChange={(event) => {
                    setApiKeyInput(event.target.value);
                    if (event.target.value.trim() !== '') {
                      setApiKeyCleared(false);
                    }
                  }}
                  placeholder={apiKeyCleared
                    ? t('plugins.accounts.custom.usageModal.secretWillClear')
                    : hasStoredApiKeyOverride
                      ? t('plugins.accounts.custom.usageModal.secretSavedPlaceholder', {
                        preview: usageView?.overrideApiKeyPreview ?? '',
                      })
                      : t('plugins.accounts.custom.usageModal.apiKeyPlaceholder')}
                />
                <span className={styles.usageSecretActions}>
                  {hasStoredApiKeyOverride && !apiKeyCleared ? (
                    <button
                      type="button"
                      className={styles.smallButton}
                      disabled={saving}
                      onClick={() => {
                        setApiKeyInput('');
                        setApiKeyCleared(true);
                      }}
                    >
                      <Eraser size={12} aria-hidden="true" />
                      <span>{t('plugins.accounts.custom.usageModal.clearSecret')}</span>
                    </button>
                  ) : null}
                  {apiKeyCleared ? (
                    <button
                      type="button"
                      className={styles.smallButton}
                      disabled={saving}
                      onClick={() => setApiKeyCleared(false)}
                    >
                      <Undo2 size={12} aria-hidden="true" />
                      <span>{t('plugins.accounts.custom.usageModal.undoClear')}</span>
                    </button>
                  ) : null}
                </span>
              </div>
              <span className={styles.inlineHint}>
                {t('plugins.accounts.custom.usageModal.apiKeyHint')}
              </span>
            </div>
          </div>
        </div>

        <div className={styles.sectionCard}>
          <div className={styles.sectionHeaderRow}>
            <div className={styles.sectionTitleGroup}>
              <h3 className={styles.modalSectionTitle}>
                {t('plugins.accounts.custom.usageModal.refreshTitle')}
              </h3>
            </div>
          </div>

          <div className={styles.formFieldRow}>
            <span className={styles.formLabel}>
              {t('plugins.accounts.custom.usageModal.timeoutLabel')}
            </span>
            <div className={styles.formControl}>
              <InputNumber
                className={styles.usageNumberInput}
                min={2}
                max={30}
                precision={0}
                value={timeoutSecs}
                disabled={saving}
                onChange={(value) => setTimeoutSecs(
                  typeof value === 'number' ? value : 10,
                )}
              />
              <span className={styles.inlineHint}>
                {t('plugins.accounts.custom.usageModal.timeoutHint')}
              </span>
            </div>
          </div>

          <div className={styles.formFieldRow}>
            <span className={styles.formLabel}>
              {t('plugins.accounts.custom.usageModal.autoRefreshLabel')}
            </span>
            <div className={styles.formControlStack}>
              <Select
                className={styles.usageSelect}
                value={refreshChoice}
                options={autoRefreshOptions}
                disabled={saving}
                onChange={(value) => setRefreshChoice(value)}
              />
              {refreshChoice === 'custom' ? (
                <InputNumber
                  className={styles.usageNumberInput}
                  min={0}
                  max={1440}
                  precision={0}
                  value={customRefreshMinutes}
                  disabled={saving}
                  onChange={(value) => setCustomRefreshMinutes(
                    typeof value === 'number' ? value : 0,
                  )}
                />
              ) : null}
              <span className={styles.inlineHint}>
                {t('plugins.accounts.custom.usageModal.autoRefreshHint')}
              </span>
            </div>
          </div>
        </div>

        {testing || testResult || testRequestError ? (
          <div className={styles.sectionCard}>
            <div className={styles.sectionHeaderRow}>
              <div className={styles.sectionTitleGroup}>
                <h3 className={styles.modalSectionTitle}>
                  {t('plugins.accounts.custom.usageModal.testResult.title')}
                </h3>
              </div>
              {testResult ? (
                <span className={`${styles.testStatusPill} ${
                  testResult.ok ? styles.testStatusSuccess : styles.testStatusError
                }`}>
                  {testResult.ok
                    ? t('plugins.accounts.custom.usageModal.testResult.ok')
                    : t('plugins.accounts.custom.usageModal.testResult.failed')}
                </span>
              ) : null}
            </div>

            {testing ? (
              <div className={styles.inlineLoading}>
                <RefreshCw size={14} className={styles.spinningIcon} aria-hidden="true" />
                <span>{t('plugins.accounts.custom.usageModal.testResult.running')}</span>
              </div>
            ) : null}

            {testRequestError ? (
              <InlineNotice
                type="error"
                title={t('plugins.accounts.custom.usageModal.testResult.failed')}
                description={testRequestError}
              />
            ) : null}

            {testResult ? (
              <>
                <div className={styles.usageResultMetaRow}>
                  {testResult.keyPreview ? (
                    <span>
                      {t('plugins.accounts.custom.usageModal.testResult.keyMeta', {
                        key: testResult.keyPreview,
                      })}
                    </span>
                  ) : null}
                  {testResult.plan?.trim() ? (
                    <span>
                      {t('plugins.accounts.custom.usageModal.planLabel', {
                        plan: testResult.plan.trim(),
                      })}
                    </span>
                  ) : null}
                  {testResult.origin?.trim() ? (
                    <span>{testResult.origin.trim()}</span>
                  ) : null}
                  {typeof testResult.rawStatus === 'number' ? (
                    <span>
                      {t('plugins.accounts.custom.usageModal.testResult.httpStatus', {
                        status: testResult.rawStatus,
                      })}
                    </span>
                  ) : null}
                  <span>
                    {t('plugins.accounts.custom.usageModal.testResult.duration', {
                      ms: testResult.durationMs,
                    })}
                  </span>
                </div>

                {testResult.error ? (
                  <InlineNotice
                    type={testResult.ok ? 'warning' : 'error'}
                    title={t('plugins.accounts.custom.usageModal.testResult.failed')}
                    description={testResult.error}
                  />
                ) : null}

                {testResult.items.length > 0 ? (
                  renderQuotaItems(testResult.items)
                ) : !testResult.error ? (
                  <span className={styles.inlineHint}>
                    {t('plugins.accounts.custom.usageModal.testResult.noItems')}
                  </span>
                ) : null}

                {testResult.rawResponse?.trim() ? (
                  <details className={styles.usageRawDetails}>
                    <summary className={styles.usageRawSummary}>
                      {t('plugins.accounts.custom.usageModal.testResult.rawResponse')}
                    </summary>
                    <pre className={styles.usageRawPre}>{testResult.rawResponse}</pre>
                  </details>
                ) : null}
              </>
            ) : null}
          </div>
        ) : null}

        {formError ? (
          <InlineNotice
            type="error"
            title={t('plugins.accounts.custom.usageModal.formErrorTitle')}
            description={formError}
          />
        ) : null}

        <div className={styles.footerActions}>
          <div className={styles.usageFooterStart}>
            <button
              type="button"
              className={styles.actionButton}
              disabled={busy || saving || !channel}
              onClick={() => void handleTest()}
            >
              {testing
                ? <RefreshCw size={14} className={styles.spinningIcon} aria-hidden="true" />
                : <Gauge size={14} aria-hidden="true" />}
              <span>{t('plugins.accounts.custom.usageModal.testButton')}</span>
            </button>
            {showTestKeySelect ? (
              <Select
                className={styles.usageTestKeySelect}
                size="small"
                value={testKeyRef || undefined}
                options={testKeyOptions}
                disabled={busy || saving}
                aria-label={t('plugins.accounts.custom.usageModal.testKeyLabel')}
                onChange={(value) => setTestKeyRef(value)}
              />
            ) : null}
          </div>
          <span className={styles.toolbarSpacer} />
          <button
            type="button"
            className={styles.actionButton}
            disabled={saving}
            onClick={onClose}
          >
            {t('common.cancel')}
          </button>
          <button
            type="button"
            className={`${styles.actionButton} ${styles.actionButtonPrimary}`}
            disabled={busy || saving || !channel}
            onClick={() => void handleSave()}
          >
            <Check size={14} aria-hidden="true" />
            <span>{t('plugins.accounts.custom.usageModal.saveButton')}</span>
          </button>
        </div>
      </div>
    </Modal>
  );
};

export default CustomChannelUsageModal;
