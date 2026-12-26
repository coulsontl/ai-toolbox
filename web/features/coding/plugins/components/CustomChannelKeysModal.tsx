import React from 'react';
import { App, Checkbox, Input, Modal, Switch, Tooltip } from '@/ui';
import {
  Copy,
  Eraser,
  Eye,
  EyeOff,
  Play,
  Plus,
  RefreshCw,
  Trash2,
  Wallet,
} from 'lucide-react';
import { useTranslation } from 'react-i18next';
import {
  refreshCustomChannelUsage,
  testCustomChannelModel,
  updateCustomChannel,
  type ChannelQuotaRecord,
  type CustomChannelView,
} from '@/services';
import { copyTextToClipboard } from '@/services/clipboardApi';
import ImeSafeAutoComplete from '@/components/common/ImeSafeAutoComplete';
import {
  appendCustomChannelApiKeys,
  canDeleteCustomChannelApiKeys,
  canDisableCustomChannelApiKey,
  computeChannelKeyRef,
  countEnabledCustomChannelApiKeys,
  maskCustomChannelApiKey,
  matchChannelQuotaEntryForKey,
  parseCustomChannelApiKeys,
  summarizeChannelQuotaSnapshot,
  summarizeCustomChannelQuota,
  type ChannelQuotaLevel,
} from '../utils/customChannelHelpers';
import { formatPluginError } from '../utils/pluginFormatters';
import styles from './CustomChannelModals.module.less';

interface CustomChannelKeysModalProps {
  open: boolean;
  channel: CustomChannelView | null;
  onClose: () => void;
  onSaved: (channel: CustomChannelView) => void;
  quotaRecord?: ChannelQuotaRecord | null;
  usageEnabled?: boolean;
  onQuotaChanged?: (record: ChannelQuotaRecord) => void;
}

interface KeyTestState {
  status: 'testing' | 'success' | 'error';
  latencyMs?: number;
  error?: string;
}

/** Plaintext key management with per-key testing and enable/disable states. */
const CustomChannelKeysModal: React.FC<CustomChannelKeysModalProps> = ({
  open,
  channel,
  onClose,
  onSaved,
  quotaRecord = null,
  usageEnabled = false,
  onQuotaChanged,
}) => {
  const { t } = useTranslation();
  const { message } = App.useApp();

  const lastInitRef = React.useRef<string | null>(null);
  const [apiKeys, setApiKeys] = React.useState<string[]>([]);
  const [disabledApiKeys, setDisabledApiKeys] = React.useState<string[]>([]);
  const [selected, setSelected] = React.useState<Set<string>>(new Set());
  const [revealed, setRevealed] = React.useState<Set<string>>(new Set());
  const [testModelId, setTestModelId] = React.useState('');
  const [testStates, setTestStates] = React.useState<Record<string, KeyTestState>>({});
  const [importOpen, setImportOpen] = React.useState(false);
  const [importText, setImportText] = React.useState('');
  const [importError, setImportError] = React.useState<string | null>(null);
  const [busy, setBusy] = React.useState(false);
  const [quotaState, setQuotaState] = React.useState<ChannelQuotaRecord | null>(quotaRecord);
  const [keyRefByKey, setKeyRefByKey] = React.useState<Record<string, string>>({});
  const [refreshingQuotaKeys, setRefreshingQuotaKeys] = React.useState<Set<string>>(new Set());
  const [refreshingAllQuota, setRefreshingAllQuota] = React.useState(false);

  React.useEffect(() => {
    if (!open) {
      lastInitRef.current = null;
      return;
    }
    if (!channel || lastInitRef.current === channel.id) {
      return;
    }
    lastInitRef.current = channel.id;
    setApiKeys((channel.apiKeys ?? []).filter((key) => key.trim() !== ''));
    setDisabledApiKeys(channel.disabledApiKeys ?? []);
    setSelected(new Set());
    setRevealed(new Set());
    setTestModelId(channel.models[0]?.id ?? '');
    setTestStates({});
    setImportOpen(false);
    setImportText('');
    setImportError(null);
    setBusy(false);
    setQuotaState(quotaRecord);
    setRefreshingQuotaKeys(new Set());
    setRefreshingAllQuota(false);
  }, [channel, open, quotaRecord]);

  React.useEffect(() => {
    setQuotaState(quotaRecord ?? null);
  }, [quotaRecord]);

  React.useEffect(() => {
    if (!open || !channel) {
      setKeyRefByKey({});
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
    });
    return () => {
      cancelled = true;
    };
  }, [open, channel]);

  const modelOptions = (channel?.models ?? []).map((model) => ({ value: model.id }));
  const enabledKeyCount = countEnabledCustomChannelApiKeys(apiKeys, disabledApiKeys);
  const selectedKeys = apiKeys.filter((key) => selected.has(key));
  const allSelected = apiKeys.length > 0 && selectedKeys.length === apiKeys.length;
  const someSelected = selectedKeys.length > 0;
  const hasTestModel = testModelId.trim() !== '';
  const resolvedApiId = channel?.models.find(
    (model) => model.id === testModelId.trim(),
  )?.apiId || testModelId.trim();

  const isAccountScope = quotaState?.accountScope === true
    || channel?.usageQuery?.templateId === 'newapi_account'
    || (channel?.usageQuery?.templateId === 'aihubmix'
      && Boolean(channel?.usageQuery?.hasAccessToken));
  const hasOverrideApiKey = Boolean(channel?.usageQuery?.hasOverrideApiKey);
  const canRefreshPerKey = usageEnabled && !isAccountScope && !hasOverrideApiKey;
  const accountQuotaSummary = isAccountScope && quotaState
    ? summarizeCustomChannelQuota(quotaState, t)
    : null;
  const keyRefLookup = React.useMemo(
    () => new Map(Object.entries(keyRefByKey)),
    [keyRefByKey],
  );
  const quotaLevelClass = (level: ChannelQuotaLevel): string => {
    if (level === 'error') {
      return styles.keyQuotaError;
    }
    if (level === 'warning') {
      return styles.keyQuotaWarning;
    }
    return '';
  };
  const renderQuotaTooltip = (lines: string[]) => (
    <div>
      {lines.map((line, index) => (
        <div key={`${line}-${index}`}>{line}</div>
      ))}
    </div>
  );

  const applyQuotaRecord = (record: ChannelQuotaRecord) => {
    setQuotaState(record);
    onQuotaChanged?.(record);
  };

  const handleRefreshAllQuota = async () => {
    if (!channel || refreshingAllQuota) {
      return;
    }
    setRefreshingAllQuota(true);
    try {
      const record = await refreshCustomChannelUsage({ channelId: channel.id });
      applyQuotaRecord(record);
      const failedCount = record.entries.filter((entry) => !entry.ok).length;
      if (failedCount > 0) {
        message.warning(t('plugins.accounts.custom.keysModal.quotaRefreshPartial', {
          count: failedCount,
        }));
      } else {
        message.success(t('plugins.accounts.custom.keysModal.quotaRefreshSuccess'));
      }
    } catch (error) {
      message.error(t('plugins.accounts.custom.keysModal.quotaRefreshFailed', {
        error: formatPluginError(error),
      }));
    } finally {
      setRefreshingAllQuota(false);
    }
  };

  const handleRefreshKeyQuota = async (keyRef: string) => {
    if (!channel || !keyRef || refreshingQuotaKeys.has(keyRef)) {
      return;
    }
    setRefreshingQuotaKeys((current) => {
      const next = new Set(current);
      next.add(keyRef);
      return next;
    });
    try {
      const record = await refreshCustomChannelUsage({
        channelId: channel.id,
        keyRef,
      });
      applyQuotaRecord(record);
      const entry = record.entries.find((item) => item.keyRef === keyRef);
      if (entry && !entry.ok && entry.error) {
        message.error(t('plugins.accounts.custom.keysModal.keyQuotaRefreshFailed', {
          error: entry.error,
        }));
      } else if (entry?.stale) {
        message.warning(t('plugins.accounts.custom.keysModal.keyQuotaRefreshStale'));
      } else {
        message.success(t('plugins.accounts.custom.keysModal.keyQuotaRefreshSuccess'));
      }
    } catch (error) {
      message.error(t('plugins.accounts.custom.keysModal.keyQuotaRefreshFailed', {
        error: formatPluginError(error),
      }));
    } finally {
      setRefreshingQuotaKeys((current) => {
        const next = new Set(current);
        next.delete(keyRef);
        return next;
      });
    }
  };

  const persistKeys = async (
    nextKeys: string[],
    nextDisabled: string[],
  ): Promise<boolean> => {
    if (!channel) {
      return false;
    }
    setBusy(true);
    try {
      const saved = await updateCustomChannel({
        id: channel.id,
        apiKeys: nextKeys,
        disabledApiKeys: nextDisabled,
      });
      const savedKeys = saved.apiKeys ?? nextKeys;
      const savedDisabled = saved.disabledApiKeys ?? nextDisabled;
      setApiKeys(savedKeys);
      setDisabledApiKeys(savedDisabled);
      setSelected((current) => new Set(
        [...current].filter((key) => savedKeys.includes(key)),
      ));
      setRevealed((current) => new Set(
        [...current].filter((key) => savedKeys.includes(key)),
      ));
      setTestStates((current) => Object.fromEntries(
        Object.entries(current).filter(([key]) => savedKeys.includes(key)),
      ));
      onSaved(saved);
      return true;
    } catch (error) {
      message.error(t('plugins.accounts.custom.keysModal.saveFailed', {
        error: formatPluginError(error),
      }));
      return false;
    } finally {
      setBusy(false);
    }
  };

  const toggleKeySelection = (key: string, checked: boolean) => {
    setSelected((current) => {
      const next = new Set(current);
      if (checked) {
        next.add(key);
      } else {
        next.delete(key);
      }
      return next;
    });
  };

  const toggleAllKeys = (checked: boolean) => {
    setSelected(checked ? new Set(apiKeys) : new Set());
  };

  const toggleRevealed = (key: string) => {
    setRevealed((current) => {
      const next = new Set(current);
      if (next.has(key)) {
        next.delete(key);
      } else {
        next.add(key);
      }
      return next;
    });
  };

  const handleImport = async () => {
    const parsed = parseCustomChannelApiKeys(importText);
    if (parsed.length === 0) {
      setImportError(t('plugins.accounts.custom.keysModal.importEmpty'));
      return;
    }
    const nextKeys = appendCustomChannelApiKeys(apiKeys, parsed);
    const addedCount = nextKeys.length - apiKeys.length;
    if (addedCount === 0) {
      setImportError(t('plugins.accounts.custom.keysModal.importEmpty'));
      return;
    }
    if (await persistKeys(nextKeys, disabledApiKeys)) {
      setImportOpen(false);
      setImportText('');
      setImportError(null);
      message.success(t('plugins.accounts.custom.keysModal.importSuccess', {
        count: addedCount,
      }));
    }
  };

  const handleClearDisabled = async () => {
    if (disabledApiKeys.length === 0) {
      return;
    }
    const removedCount = disabledApiKeys.length;
    if (await persistKeys(apiKeys, [])) {
      message.success(t('plugins.accounts.custom.keysModal.clearDisabledSuccess', {
        count: removedCount,
      }));
    }
  };

  const handleDeleteKeys = async (keysToDelete: string[]) => {
    if (keysToDelete.length === 0) {
      return;
    }
    if (!canDeleteCustomChannelApiKeys(apiKeys, disabledApiKeys, keysToDelete)) {
      message.warning(t('plugins.accounts.custom.keysModal.lastEnabledDelete'));
      return;
    }
    const deleting = new Set(keysToDelete);
    const nextKeys = apiKeys.filter((key) => !deleting.has(key));
    const nextDisabled = disabledApiKeys.filter((key) => !deleting.has(key));
    if (await persistKeys(nextKeys, nextDisabled)) {
      setSelected((current) => new Set(
        [...current].filter((key) => !deleting.has(key)),
      ));
      message.success(t('plugins.accounts.custom.keysModal.deleteSuccess', {
        count: keysToDelete.length,
      }));
    }
  };

  const handleToggleKey = async (key: string) => {
    const isDisabled = disabledApiKeys.includes(key);
    if (
      !isDisabled
      && !canDisableCustomChannelApiKey(apiKeys, disabledApiKeys, key)
    ) {
      message.warning(t('plugins.accounts.custom.keysModal.lastEnabledDisable'));
      return;
    }
    const nextDisabled = isDisabled
      ? disabledApiKeys.filter((entry) => entry !== key)
      : [...disabledApiKeys, key];
    if (await persistKeys(apiKeys, nextDisabled)) {
      message.success(isDisabled
        ? t('plugins.accounts.custom.keysModal.enableSuccess')
        : t('plugins.accounts.custom.keysModal.disableSuccess'));
    }
  };

  const runTests = async (targets: string[]) => {
    if (!channel || targets.length === 0) {
      return;
    }
    if (!hasTestModel) {
      message.info(t('plugins.accounts.custom.keysModal.noModelHint'));
      return;
    }
    setTestStates((current) => {
      const next = { ...current };
      for (const key of targets) {
        next[key] = { status: 'testing' };
      }
      return next;
    });
    await Promise.all(targets.map(async (key) => {
      try {
        const result = await testCustomChannelModel({
          id: channel.id,
          modelId: testModelId.trim(),
          apiId: resolvedApiId || undefined,
          apiKey: key,
        });
        setTestStates((current) => ({
          ...current,
          [key]: result.success
            ? { status: 'success', latencyMs: result.latencyMs }
            : {
              status: 'error',
              error: result.error || t('plugins.accounts.custom.keysModal.statusFailed'),
            },
        }));
      } catch (error) {
        setTestStates((current) => ({
          ...current,
          [key]: { status: 'error', error: formatPluginError(error) },
        }));
      }
    }));
  };

  const handleCopyKey = async (key: string) => {
    try {
      await copyTextToClipboard(key);
      message.success(t('plugins.accounts.custom.keysModal.copySuccess'));
    } catch (error) {
      message.error(t('plugins.accounts.custom.keysModal.copyFailed', {
        error: formatPluginError(error),
      }));
    }
  };

  const renderStatus = (key: string) => {
    const disabled = disabledApiKeys.includes(key);
    const state = testStates[key];
    return (
      <span className={styles.keyStatusStack}>
        <span className={`${styles.testStatusPill} ${
          disabled ? styles.testStatusDisabled : styles.testStatusSuccess
        }`}>
          {disabled
            ? t('plugins.accounts.custom.keysModal.statusDisabled')
            : t('plugins.accounts.custom.keysModal.statusEnabled')}
        </span>
        {state?.status === 'testing' ? (
          <span className={styles.testPending}>
            {t('plugins.accounts.custom.keysModal.statusTesting')}
          </span>
        ) : state?.status === 'success' ? (
          <span className={styles.testSuccess}>
            {typeof state.latencyMs === 'number'
              ? t('plugins.accounts.custom.keysModal.statusPassed', {
                ms: state.latencyMs,
              })
              : t('plugins.accounts.custom.modelsEditor.testOk')}
          </span>
        ) : state?.status === 'error' ? (
          <Tooltip title={state.error}>
            <span className={styles.testError}>
              {t('plugins.accounts.custom.keysModal.statusFailed')}
            </span>
          </Tooltip>
        ) : null}
      </span>
    );
  };

  return (
    <Modal
      open={open && Boolean(channel)}
      title={channel
        ? t('plugins.accounts.custom.keysModal.title', { name: channel.name })
        : ''}
      width="min(960px, 92vw)"
      footer={null}
      onCancel={busy ? undefined : onClose}
      mask={{ closable: !busy }}
      rootClassName={styles.modalRoot}
    >
      <div className={styles.content}>
        <div className={styles.modalToolbar}>
          <label className={styles.keysModelField}>
            <span className={styles.formLabel}>
              {t('plugins.accounts.custom.keysModal.testModel')}
            </span>
            <ImeSafeAutoComplete
              value={testModelId}
              options={modelOptions}
              onChange={(value) => setTestModelId(value)}
              placeholder={t('plugins.accounts.custom.keysModal.testModelPlaceholder')}
              aria-label={t('plugins.accounts.custom.keysModal.testModel')}
              className={styles.keysModelSelect}
            />
          </label>
          <span className={styles.toolbarSpacer} />
          {usageEnabled && !isAccountScope ? (
            <button
              type="button"
              className={styles.actionButton}
              disabled={busy || refreshingAllQuota}
              onClick={() => void handleRefreshAllQuota()}
            >
              <RefreshCw
                size={14}
                className={refreshingAllQuota ? styles.spinningIcon : undefined}
                aria-hidden="true"
              />
              <span>{t('plugins.accounts.custom.keysModal.refreshAllQuota')}</span>
            </button>
          ) : null}
          {someSelected ? (
            <button
              type="button"
              className={`${styles.actionButton} ${styles.actionButtonPrimary}`}
              disabled={busy || !hasTestModel}
              onClick={() => void runTests(selectedKeys)}
            >
              <Play size={14} aria-hidden="true" />
              <span>
                {t('plugins.accounts.custom.keysModal.runSelected', {
                  count: selectedKeys.length,
                })}
              </span>
            </button>
          ) : null}
          <button
            type="button"
            className={styles.actionButton}
            disabled={busy}
            onClick={() => {
              setImportOpen((current) => !current);
              setImportError(null);
            }}
          >
            <Plus size={14} aria-hidden="true" />
            <span>{t('plugins.accounts.custom.keysModal.import')}</span>
          </button>
          {disabledApiKeys.length > 0 ? (
            <button
              type="button"
              className={styles.actionButton}
              disabled={busy}
              onClick={() => void handleClearDisabled()}
            >
              <Eraser size={14} aria-hidden="true" />
              <span>
                {t('plugins.accounts.custom.keysModal.clearDisabled', {
                  count: disabledApiKeys.length,
                })}
              </span>
            </button>
          ) : null}
          {someSelected ? (
            <button
              type="button"
              className={`${styles.actionButton} ${styles.actionButtonDangerOutline}`}
              disabled={busy}
              onClick={() => void handleDeleteKeys(selectedKeys)}
            >
              <Trash2 size={14} aria-hidden="true" />
              <span>
                {t('plugins.accounts.custom.keysModal.deleteSelected', {
                  count: selectedKeys.length,
                })}
              </span>
            </button>
          ) : null}
        </div>

        <div className={styles.keysHintGroup}>
          <span className={styles.sectionHint}>
            {t('plugins.accounts.custom.keysModal.summary', {
              enabled: enabledKeyCount,
              total: apiKeys.length,
            })}
            {hasTestModel ? '' : ` ${t('plugins.accounts.custom.keysModal.noModelHint')}`}
          </span>
          {isAccountScope && usageEnabled ? (
            <span className={styles.keysAccountQuota}>
              <Wallet size={12} aria-hidden="true" />
              <span className={styles.keyQuotaLabel}>
                {t('plugins.accounts.custom.keysModal.accountQuotaLabel')}
              </span>
              {accountQuotaSummary ? (
                <>
                  <Tooltip title={renderQuotaTooltip(accountQuotaSummary.tooltipLines)}>
                    <span className={`${styles.keyQuotaValue} ${
                      quotaLevelClass(accountQuotaSummary.level)
                    }`}>
                      {accountQuotaSummary.primaryText}
                    </span>
                  </Tooltip>
                  {accountQuotaSummary.secondaryText ? (
                    <span className={styles.keyQuotaMeta}>
                      {accountQuotaSummary.secondaryText}
                    </span>
                  ) : null}
                </>
              ) : (
                <span className={styles.keyQuotaMuted}>
                  {t('plugins.accounts.custom.keysModal.quotaNotQueried')}
                </span>
              )}
            </span>
          ) : null}
        </div>

        {importOpen ? (
          <div className={styles.inlinePanel}>
            <div className={styles.inlinePanelHeader}>
              <span className={styles.inlinePanelTitle}>
                {t('plugins.accounts.custom.keysModal.importTitle')}
              </span>
            </div>
            <span className={styles.inlineHint}>
              {t('plugins.accounts.custom.keysModal.importHint')}
            </span>
            <Input.TextArea
              className={styles.batchTextarea}
              autoSize={{ minRows: 3, maxRows: 6 }}
              value={importText}
              onChange={(event) => {
                setImportText(event.target.value);
                setImportError(null);
              }}
              placeholder={t('plugins.accounts.custom.keysModal.importPlaceholder')}
            />
            {importError ? (
              <div className={styles.inlineError}>{importError}</div>
            ) : null}
            <div className={styles.inlinePanelFooter}>
              <button
                type="button"
                className={styles.smallButton}
                disabled={busy}
                onClick={() => {
                  setImportOpen(false);
                  setImportText('');
                  setImportError(null);
                }}
              >
                {t('common.cancel')}
              </button>
              <button
                type="button"
                className={`${styles.smallButton} ${styles.smallButtonPrimary}`}
                disabled={busy || importText.trim() === ''}
                onClick={() => void handleImport()}
              >
                {t('plugins.accounts.custom.keysModal.importSubmit', {
                  count: parseCustomChannelApiKeys(importText).length,
                })}
              </button>
            </div>
          </div>
        ) : null}

        {apiKeys.length === 0 ? (
          <div className={styles.inlineEmpty}>
            {t('plugins.accounts.custom.keysModal.empty')}
          </div>
        ) : (
          <div className={`${styles.testList} ${styles.testListKeys}`}>
            <div className={styles.testHeader}>
              <span className={styles.checkboxCell}>
                <Checkbox
                  checked={allSelected}
                  indeterminate={!allSelected && someSelected}
                  onChange={(event) => toggleAllKeys(event.target.checked)}
                  aria-label={t('plugins.accounts.custom.keysModal.selectAll')}
                />
              </span>
              <span>{t('plugins.accounts.custom.keysModal.columnKey')}</span>
              <span>{t('plugins.accounts.custom.keysModal.columnStatus')}</span>
              <span className={styles.testHeaderActions}>
                {t('plugins.accounts.custom.keysModal.columnActions')}
              </span>
            </div>
            {apiKeys.map((key) => {
              const isDisabled = disabledApiKeys.includes(key);
              const state = testStates[key];
              const canDeleteKey = canDeleteCustomChannelApiKeys(
                apiKeys,
                disabledApiKeys,
                [key],
              );
              const canToggleKey = isDisabled || canDisableCustomChannelApiKey(
                apiKeys,
                disabledApiKeys,
                key,
              );
              const isRevealed = revealed.has(key);
              const keyRef = keyRefLookup.get(key) ?? '';
              const quotaEntry = quotaState && !isAccountScope
                ? matchChannelQuotaEntryForKey(key, keyRefLookup, quotaState.entries)
                : null;
              const quotaSummary = quotaEntry
                ? summarizeChannelQuotaSnapshot(quotaEntry, t)
                : null;
              const isRefreshingKey = keyRef !== ''
                && refreshingQuotaKeys.has(keyRef);
              const quotaMetaParts = quotaSummary
                ? [
                  quotaEntry?.plan?.trim(),
                  quotaSummary.secondaryText,
                ].filter((part): part is string => Boolean(part))
                : [];
              const refreshQuotaTitle = hasOverrideApiKey
                ? t('plugins.accounts.custom.keysModal.quotaOverrideActive')
                : !keyRef
                  ? t('plugins.accounts.custom.keysModal.quotaKeyRefUnavailable')
                  : t('plugins.accounts.custom.keysModal.refreshQuota');
              return (
                <div key={key} className={styles.testRow}>
                  <span className={styles.checkboxCell}>
                    <Checkbox
                      checked={selected.has(key)}
                      onChange={(event) => toggleKeySelection(key, event.target.checked)}
                      aria-label={t('plugins.accounts.custom.keysModal.selectKey', {
                        key: maskCustomChannelApiKey(key),
                      })}
                    />
                  </span>
                  <span className={styles.keyCell}>
                    <code className={styles.keyValue}>
                      {isRevealed ? key : maskCustomChannelApiKey(key)}
                    </code>
                    {usageEnabled && !isAccountScope ? (
                      quotaSummary ? (
                        <Tooltip title={renderQuotaTooltip(quotaSummary.tooltipLines)}>
                          <span className={styles.keyQuotaLine}>
                            <span className={`${styles.keyQuotaValue} ${
                              quotaLevelClass(quotaSummary.level)
                            }`}>
                              {quotaSummary.primaryText}
                            </span>
                            {quotaMetaParts.length > 0 ? (
                              <span className={styles.keyQuotaMeta}>
                                {quotaMetaParts.join(' · ')}
                              </span>
                            ) : null}
                          </span>
                        </Tooltip>
                      ) : (
                        <span className={styles.keyQuotaLine}>
                          <span className={styles.keyQuotaMuted}>
                            {hasOverrideApiKey
                              ? t('plugins.accounts.custom.keysModal.quotaOverrideActive')
                              : t('plugins.accounts.custom.keysModal.quotaNotQueried')}
                          </span>
                        </span>
                      )
                    ) : null}
                  </span>
                  <span>{renderStatus(key)}</span>
                  <span className={styles.testRowActions}>
                    {usageEnabled && !isAccountScope ? (
                      <Tooltip title={refreshQuotaTitle}>
                        <span className={styles.keyToggleWrap}>
                          <button
                            type="button"
                            className={styles.rowIconButton}
                            aria-label={t('plugins.accounts.custom.keysModal.refreshQuota')}
                            disabled={
                              busy
                              || !canRefreshPerKey
                              || !keyRef
                              || isRefreshingKey
                              || refreshingAllQuota
                            }
                            onClick={() => void handleRefreshKeyQuota(keyRef)}
                          >
                            <RefreshCw
                              size={14}
                              className={isRefreshingKey ? styles.spinningIcon : undefined}
                              aria-hidden="true"
                            />
                          </button>
                        </span>
                      </Tooltip>
                    ) : null}
                    <Tooltip title={t('plugins.accounts.custom.keysModal.test')}>
                      <button
                        type="button"
                        className={styles.rowIconButton}
                        aria-label={t('plugins.accounts.custom.keysModal.test')}
                        disabled={busy || !hasTestModel || state?.status === 'testing'}
                        onClick={() => void runTests([key])}
                      >
                        <Play size={14} aria-hidden="true" />
                      </button>
                    </Tooltip>
                    <Tooltip title={isRevealed
                      ? t('plugins.accounts.custom.keysModal.hide')
                      : t('plugins.accounts.custom.keysModal.reveal')}
                    >
                      <button
                        type="button"
                        className={styles.rowIconButton}
                        aria-label={isRevealed
                          ? t('plugins.accounts.custom.keysModal.hide')
                          : t('plugins.accounts.custom.keysModal.reveal')}
                        onClick={() => toggleRevealed(key)}
                      >
                        {isRevealed
                          ? <EyeOff size={14} aria-hidden="true" />
                          : <Eye size={14} aria-hidden="true" />}
                      </button>
                    </Tooltip>
                    <Tooltip title={t('plugins.accounts.custom.keysModal.copy')}>
                      <button
                        type="button"
                        className={styles.rowIconButton}
                        aria-label={t('plugins.accounts.custom.keysModal.copy')}
                        onClick={() => void handleCopyKey(key)}
                      >
                        <Copy size={14} aria-hidden="true" />
                      </button>
                    </Tooltip>
                    <Tooltip title={canToggleKey
                      ? t('plugins.accounts.custom.keysModal.enableToggle')
                      : t('plugins.accounts.custom.keysModal.lastEnabledDisable')}
                    >
                      <span className={styles.keyToggleWrap}>
                        <Switch
                          size="small"
                          checked={!isDisabled}
                          loading={busy}
                          disabled={busy || !canToggleKey}
                          aria-label={t('plugins.accounts.custom.keysModal.enableToggle')}
                          onChange={() => void handleToggleKey(key)}
                        />
                      </span>
                    </Tooltip>
                    <Tooltip title={canDeleteKey
                      ? t('plugins.accounts.custom.keysModal.delete')
                      : t('plugins.accounts.custom.keysModal.lastEnabledDelete')}
                    >
                      <span className={styles.keyToggleWrap}>
                        <button
                          type="button"
                          className={`${styles.rowIconButton} ${styles.rowIconButtonDanger}`}
                          aria-label={t('plugins.accounts.custom.keysModal.delete')}
                          disabled={busy || !canDeleteKey}
                          onClick={() => void handleDeleteKeys([key])}
                        >
                          <Trash2 size={14} aria-hidden="true" />
                        </button>
                      </span>
                    </Tooltip>
                  </span>
                </div>
              );
            })}
          </div>
        )}

        <div className={styles.footerActions}>
          <button
            type="button"
            className={styles.actionButton}
            disabled={busy}
            onClick={onClose}
          >
            {t('common.close')}
          </button>
        </div>
      </div>
    </Modal>
  );
};

export default CustomChannelKeysModal;
