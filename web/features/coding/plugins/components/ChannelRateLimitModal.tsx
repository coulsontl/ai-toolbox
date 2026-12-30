import React from 'react';
import { App, AppButton, Button, InlineNotice, Modal } from '@/ui';
import { Gauge, RefreshCw, RotateCcw } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import {
  getChannelRateLimitStatus,
  resetChannelRateLimit,
  setChannelRateLimit,
  type ChannelModelRateLimitRule,
  type ChannelRateLimitConfig,
  type ChannelRateLimitStatus,
  type ModelRateLimitStatus,
} from '@/services';
import {
  createEmptyRateLimitDraft,
  draftToRateLimitConfig,
  formatModelRuleSummaryChips,
  formatRateLimitValidationError,
  formatResetCountdown,
  formatSubjectRateLimitChips,
  getRateLimitSeverity,
  hasActiveRateLimit,
  rateLimitConfigToDraft,
  validateRateLimitDraft,
  type ChannelRateLimitDraft,
  type RateLimitSummaryChip,
} from '../utils/rateLimitHelpers';
import { formatPluginError } from '../utils/pluginFormatters';
import ChannelRateLimitFields, {
  type ChannelRateLimitModelOption,
} from './ChannelRateLimitFields';
import styles from './ChannelRateLimitModal.module.less';

interface ChannelRateLimitModalProps {
  open: boolean;
  channelId: string | null;
  channelName: string;
  /** Plugin channels have accounts; custom channels have API keys. */
  credentialLabel?: 'account' | 'apiKey';
  /** Last known config used until the live status arrives. */
  initialConfig?: ChannelRateLimitConfig | null;
  /** Models offered as autocomplete suggestions for per-model rules. */
  availableModels?: ChannelRateLimitModelOption[];
  onClose: () => void;
  /** Receives the persisted config (`null` when cleared) and the refreshed status. */
  onSaved: (
    channelId: string,
    config: ChannelRateLimitConfig | null,
    status: ChannelRateLimitStatus | null,
  ) => void;
}

const RESET_ALL_KEY = '__all__';

const ChannelRateLimitModal: React.FC<ChannelRateLimitModalProps> = ({
  open,
  channelId,
  channelName,
  credentialLabel = 'account',
  initialConfig = null,
  availableModels = [],
  onClose,
  onSaved,
}) => {
  const { t, i18n } = useTranslation();
  const { message } = App.useApp();

  const [draft, setDraft] = React.useState<ChannelRateLimitDraft>(
    () => createEmptyRateLimitDraft(),
  );
  const [status, setStatus] = React.useState<ChannelRateLimitStatus | null>(null);
  const [statusLoading, setStatusLoading] = React.useState(false);
  const [statusError, setStatusError] = React.useState<string | null>(null);
  const [saving, setSaving] = React.useState(false);
  const [resettingKey, setResettingKey] = React.useState<string | null>(null);
  const [formError, setFormError] = React.useState<string | null>(null);
  const dirtyRef = React.useRef(false);
  const statusSeqRef = React.useRef(0);
  const lastInitRef = React.useRef<string | null>(null);

  const loadStatus = React.useCallback(async (targetId: string, silent: boolean) => {
    const seq = statusSeqRef.current + 1;
    statusSeqRef.current = seq;
    if (!silent) {
      setStatusLoading(true);
    }
    try {
      const next = await getChannelRateLimitStatus(targetId);
      if (seq !== statusSeqRef.current) {
        return;
      }
      setStatus(next);
      setStatusError(null);
      if (!dirtyRef.current) {
        setDraft(rateLimitConfigToDraft(next.config ?? null));
      }
    } catch (error) {
      if (seq !== statusSeqRef.current) {
        return;
      }
      setStatusError(formatPluginError(error));
    } finally {
      if (seq === statusSeqRef.current) {
        setStatusLoading(false);
      }
    }
  }, []);

  React.useEffect(() => {
    if (!open || !channelId) {
      lastInitRef.current = null;
      dirtyRef.current = false;
      return;
    }
    if (lastInitRef.current === channelId) {
      return;
    }
    lastInitRef.current = channelId;
    dirtyRef.current = false;
    setDraft(rateLimitConfigToDraft(initialConfig));
    setStatus(null);
    setStatusError(null);
    setFormError(null);
    setSaving(false);
    setResettingKey(null);
    void loadStatus(channelId, false);
  }, [channelId, initialConfig, loadStatus, open]);

  const channelValidationIssue = validateRateLimitDraft(draft, {
    includeModelRules: false,
  });
  const channelValidationError = formatRateLimitValidationError(t, channelValidationIssue);
  const validationIssue = channelValidationIssue ?? validateRateLimitDraft(draft);
  const liveConfig = status?.config ?? null;
  const configured = status
    ? hasActiveRateLimit(status.config)
    : hasActiveRateLimit(initialConfig);
  const channelDefaultConfig: ChannelRateLimitConfig | null = liveConfig
    ? {
      scope: liveConfig.scope,
      windowMode: liveConfig.windowMode,
      rpm: liveConfig.rpm ?? null,
      rph: liveConfig.rph ?? null,
      rpd: liveConfig.rpd ?? null,
      tpm: liveConfig.tpm ?? null,
      maxConcurrent: liveConfig.maxConcurrent ?? null,
      queueSize: liveConfig.queueSize ?? null,
      queueTimeoutMs: liveConfig.queueTimeoutMs ?? null,
    }
    : null;
  const channelConfigured = hasActiveRateLimit(channelDefaultConfig);
  const modelStatuses = status?.models ?? [];
  const showLiveCard = channelConfigured || modelStatuses.length > 0;
  const modelRules = liveConfig?.modelRules ?? initialConfig?.modelRules ?? [];

  const chipLabels = React.useMemo(() => ({
    concurrency: t('plugins.accounts.rateLimit.dimension.concurrency'),
  }), [t]);

  const describeChip = (chip: RateLimitSummaryChip): string => {
    let text = chip.text;
    if (chip.resetInSecs != null && chip.resetInSecs > 0) {
      text += ` · ${formatResetCountdown(chip.resetInSecs, i18n.language)}`;
    }
    if (chip.waiting != null && chip.waiting > 0) {
      text += ` · ${t('plugins.accounts.rateLimit.queueWaiting', { count: chip.waiting })}`;
    }
    return text;
  };

  const chipClassName = (chip: RateLimitSummaryChip): string => {
    if (chip.exhausted) {
      return `${styles.chip} ${styles.chipExhausted}`;
    }
    if (chip.warning) {
      return `${styles.chip} ${styles.chipWarning}`;
    }
    return styles.chip;
  };

  const handleDraftChange = (next: ChannelRateLimitDraft) => {
    dirtyRef.current = true;
    setDraft(next);
    setFormError(null);
  };

  const handleRefreshStatus = () => {
    if (!channelId) {
      return;
    }
    void loadStatus(channelId, false);
  };

  const handleReset = async (subjectKey: string | null) => {
    if (!channelId) {
      return;
    }
    setResettingKey(subjectKey ?? RESET_ALL_KEY);
    try {
      await resetChannelRateLimit(channelId, subjectKey);
      message.success(t('plugins.accounts.rateLimit.resetSuccess'));
      await loadStatus(channelId, true);
    } catch (error) {
      message.error(t('plugins.accounts.rateLimit.resetFailed', {
        error: formatPluginError(error),
      }));
    } finally {
      setResettingKey(null);
    }
  };

  const handleSave = async () => {
    if (!channelId) {
      return;
    }
    if (validationIssue) {
      return;
    }
    setSaving(true);
    setFormError(null);
    try {
      const saved = await setChannelRateLimit(channelId, draftToRateLimitConfig(draft));
      let nextStatus: ChannelRateLimitStatus | null = null;
      try {
        nextStatus = await getChannelRateLimitStatus(channelId);
      } catch {
        nextStatus = null;
      }
      message.success(t('plugins.accounts.rateLimit.saveSuccess'));
      onSaved(channelId, saved, nextStatus);
      onClose();
    } catch (error) {
      setFormError(t('plugins.accounts.rateLimit.saveFailed', {
        error: formatPluginError(error),
      }));
    } finally {
      setSaving(false);
    }
  };

  const handleClear = async () => {
    if (!channelId) {
      return;
    }
    setSaving(true);
    setFormError(null);
    try {
      const saved = await setChannelRateLimit(channelId, null);
      let nextStatus: ChannelRateLimitStatus | null = null;
      try {
        nextStatus = await getChannelRateLimitStatus(channelId);
      } catch {
        nextStatus = null;
      }
      message.success(t('plugins.accounts.rateLimit.clearSuccess'));
      onSaved(channelId, saved, nextStatus);
      onClose();
    } catch (error) {
      setFormError(t('plugins.accounts.rateLimit.clearFailed', {
        error: formatPluginError(error),
      }));
    } finally {
      setSaving(false);
    }
  };

  const severity = getRateLimitSeverity(status);
  const severityLabel = severity === 'exhausted'
    ? t('plugins.accounts.rateLimit.severityExhausted')
    : severity === 'warning'
      ? t('plugins.accounts.rateLimit.severityWarning')
      : t('plugins.accounts.rateLimit.severityNormal');
  const severityClassName = severity === 'exhausted'
    ? styles.severityExhausted
    : severity === 'warning'
      ? styles.severityWarning
      : styles.severityNormal;

  const channelChips = channelConfigured
    ? formatSubjectRateLimitChips(channelDefaultConfig, status?.overall ?? null, chipLabels)
    : [];

  const resolveModelRule = (
    modelStatus: ModelRateLimitStatus,
  ): ChannelModelRateLimitRule => {
    const normalizedModelId = modelStatus.modelId.trim().toLowerCase();
    const matched = modelRules.find((rule) => (
      (rule.modelIds ?? []).some(
        (modelId) => modelId.trim().toLowerCase() === normalizedModelId,
      )
    ));
    if (matched) {
      return matched;
    }
    const subject = modelStatus.overall ?? modelStatus.subjects[0] ?? null;
    return {
      modelIds: [modelStatus.modelId],
      scope: modelStatus.scope,
      windowMode: modelStatus.windowMode,
      rpm: subject?.rpm?.limit ?? null,
      rph: subject?.rph?.limit ?? null,
      rpd: subject?.rpd?.limit ?? null,
      tpm: subject?.tpm?.limit ?? null,
      maxConcurrent: subject?.concurrency?.maxConcurrent ?? null,
    };
  };

  return (
    <Modal
      open={open && Boolean(channelId)}
      title={channelName
        ? t('plugins.accounts.rateLimit.title', { name: channelName })
        : t('plugins.accounts.rateLimit.label')}
      width="min(820px, 92vw)"
      centered
      footer={null}
      onCancel={saving ? undefined : onClose}
      mask={{ closable: !saving }}
      rootClassName={styles.modalRoot}
    >
      <div className={styles.content}>
        {showLiveCard ? (
          <section className={styles.statusCard}>
            <div className={styles.statusHeader}>
              <div className={styles.statusTitleGroup}>
                <h3 className={styles.statusTitle}>
                  <Gauge size={14} aria-hidden="true" />
                  <span>{t('plugins.accounts.rateLimit.liveTitle')}</span>
                </h3>
                <span className={`${styles.severityPill} ${severityClassName}`}>
                  {severityLabel}
                </span>
              </div>
              <div className={styles.statusActions}>
                <AppButton
                  size="sm"
                  variant="subtle"
                  icon={(
                    <RefreshCw
                      size={13}
                      className={statusLoading ? styles.spin : undefined}
                      aria-hidden="true"
                    />
                  )}
                  disabled={statusLoading || saving}
                  onClick={handleRefreshStatus}
                >
                  {t('common.refresh')}
                </AppButton>
                <AppButton
                  size="sm"
                  variant="subtle"
                  icon={<RotateCcw size={13} aria-hidden="true" />}
                  loading={resettingKey === RESET_ALL_KEY}
                  disabled={Boolean(resettingKey) || saving}
                  onClick={() => void handleReset(null)}
                >
                  {t('plugins.accounts.rateLimit.resetAll')}
                </AppButton>
              </div>
            </div>
            {channelConfigured && channelDefaultConfig ? (
              channelDefaultConfig.scope === 'per_credential' ? (
                status && status.subjects.length > 0 ? (
                  <div className={styles.subjectList}>
                    {status.subjects.map((subject) => {
                      const subjectChips = formatSubjectRateLimitChips(
                        channelDefaultConfig,
                        subject,
                        chipLabels,
                      );
                      const subjectLabel = subject.label || subject.subjectKey;
                      return (
                        <div key={subject.subjectKey} className={styles.subjectRow}>
                          <span className={styles.subjectLabel} title={subjectLabel}>
                            {subjectLabel}
                          </span>
                          <div className={styles.subjectChips}>
                            {subjectChips.map((chip) => (
                              <span key={chip.key} className={chipClassName(chip)}>
                                {describeChip(chip)}
                              </span>
                            ))}
                          </div>
                          <AppButton
                            size="sm"
                            variant="subtle"
                            icon={<RotateCcw size={12} aria-hidden="true" />}
                            loading={resettingKey === subject.subjectKey}
                            disabled={Boolean(resettingKey) || saving}
                            onClick={() => void handleReset(subject.subjectKey)}
                          >
                            {t('plugins.accounts.rateLimit.reset')}
                          </AppButton>
                        </div>
                      );
                    })}
                  </div>
                ) : (
                  <span className={styles.subjectEmpty}>
                    {t('plugins.accounts.rateLimit.subjectEmpty')}
                  </span>
                )
              ) : (
                <div className={styles.chipRow}>
                  {channelChips.map((chip) => (
                    <span key={chip.key} className={chipClassName(chip)}>
                      {describeChip(chip)}
                    </span>
                  ))}
                </div>
              )
            ) : null}
            {modelStatuses.length > 0 ? (
              <div className={styles.modelStatusGroup}>
                <span className={styles.modelStatusGroupTitle}>
                  {t('plugins.accounts.rateLimit.modelLiveTitle')}
                </span>
                <div className={styles.modelStatusList}>
                  {modelStatuses.map((modelStatus) => {
                    const rule = resolveModelRule(modelStatus);
                    const modelChips = formatModelRuleSummaryChips(
                      rule,
                      modelStatus,
                      chipLabels,
                    );
                    if (modelStatus.scope === 'per_credential') {
                      return (
                        <div key={modelStatus.modelId} className={styles.modelStatusCard}>
                          <div className={styles.modelStatusTitleRow}>
                            <span
                              className={styles.modelStatusId}
                              title={modelStatus.modelId}
                            >
                              {modelStatus.modelId}
                            </span>
                          </div>
                          {modelStatus.subjects.length > 0 ? (
                            <div className={styles.subjectList}>
                              {modelStatus.subjects.map((subject) => {
                                const subjectChips = formatSubjectRateLimitChips(
                                  rule,
                                  subject,
                                  chipLabels,
                                );
                                const subjectLabel = subject.label || subject.subjectKey;
                                return (
                                  <div
                                    key={subject.subjectKey}
                                    className={styles.subjectRow}
                                  >
                                    <span
                                      className={styles.subjectLabel}
                                      title={subjectLabel}
                                    >
                                      {subjectLabel}
                                    </span>
                                    <div className={styles.subjectChips}>
                                      {subjectChips.map((chip) => (
                                        <span
                                          key={chip.key}
                                          className={chipClassName(chip)}
                                        >
                                          {describeChip(chip)}
                                        </span>
                                      ))}
                                    </div>
                                    <AppButton
                                      size="sm"
                                      variant="subtle"
                                      icon={<RotateCcw size={12} aria-hidden="true" />}
                                      loading={resettingKey === subject.subjectKey}
                                      disabled={Boolean(resettingKey) || saving}
                                      onClick={() => void handleReset(subject.subjectKey)}
                                    >
                                      {t('plugins.accounts.rateLimit.reset')}
                                    </AppButton>
                                  </div>
                                );
                              })}
                            </div>
                          ) : (
                            <span className={styles.subjectEmpty}>
                              {t('plugins.accounts.rateLimit.subjectEmpty')}
                            </span>
                          )}
                        </div>
                      );
                    }
                    const overallSubjectKey = modelStatus.overall?.subjectKey ?? null;
                    return (
                      <div key={modelStatus.modelId} className={styles.modelStatusRow}>
                        <span
                          className={styles.modelStatusId}
                          title={modelStatus.modelId}
                        >
                          {modelStatus.modelId}
                        </span>
                        <div className={styles.subjectChips}>
                          {modelChips.map((chip) => (
                            <span key={chip.key} className={chipClassName(chip)}>
                              {describeChip(chip)}
                            </span>
                          ))}
                        </div>
                        <AppButton
                          size="sm"
                          variant="subtle"
                          icon={<RotateCcw size={12} aria-hidden="true" />}
                          loading={
                            overallSubjectKey !== null
                            && resettingKey === overallSubjectKey
                          }
                          disabled={
                            overallSubjectKey === null
                            || Boolean(resettingKey)
                            || saving
                          }
                          onClick={() => {
                            if (overallSubjectKey !== null) {
                              void handleReset(overallSubjectKey);
                            }
                          }}
                        >
                          {t('plugins.accounts.rateLimit.reset')}
                        </AppButton>
                      </div>
                    );
                  })}
                </div>
              </div>
            ) : null}
          </section>
        ) : null}

        {statusError ? (
          <InlineNotice
            type="warning"
            title={t('plugins.accounts.rateLimit.loadStatusFailed', { error: statusError })}
          />
        ) : null}

        <ChannelRateLimitFields
          value={draft}
          onChange={handleDraftChange}
          validationError={channelValidationError}
          credentialLabel={credentialLabel}
          availableModels={availableModels}
          showModelRules
          compact
        />

        {formError ? <InlineNotice type="error" title={formError} /> : null}

        <div className={styles.footer}>
          <div className={styles.footerLeft}>
            {configured ? (
              <Button danger disabled={saving} onClick={() => void handleClear()}>
                {t('plugins.accounts.rateLimit.clear')}
              </Button>
            ) : null}
          </div>
          <div className={styles.footerActions}>
            <Button disabled={saving} onClick={onClose}>
              {t('common.cancel')}
            </Button>
            <Button type="primary" loading={saving} onClick={() => void handleSave()}>
              {t('common.save')}
            </Button>
          </div>
        </div>
      </div>
    </Modal>
  );
};

export default ChannelRateLimitModal;
