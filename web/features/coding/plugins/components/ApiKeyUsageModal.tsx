import React from 'react';
import { App, AppButton, Modal, Spin } from '@/ui';
import { BarChart3, Gauge, RotateCcw } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import InlineNotice from '@/components/common/InlineNotice';
import { SegmentedTabs } from '@/components/common/SegmentedTabs';
import {
  getPluginApiKeyLimitStatus,
  getPluginApiKeyUsage,
  resetPluginApiKeyRateLimit,
  type PluginApiKeyLimitStatus,
  type PluginApiKeyUsageDetail,
  type PluginApiKeyUsageRange,
  type PluginApiKeyView,
} from '@/services';
import {
  formatCompactTokenCount,
  formatSuccessRate,
  formatUsagePercent,
  formatUsdCost,
} from '../utils/apiKeyHelpers';
import { formatIsoToLocalDisplay } from '../utils/apiKeyAccessHelpers';
import {
  apiKeyRateLimitToChannelConfig,
  formatApiKeyCostLimit,
  getApiKeyQuotaSeverity,
  hasActiveApiKeyLimits,
  parseApiKeyCostNumber,
  type ApiKeyQuotaSeverity,
} from '../utils/apiKeyLimitHelpers';
import {
  formatResetCountdown,
  formatSubjectRateLimitChips,
  hasActiveRateLimit,
  type RateLimitSummaryChip,
} from '../utils/rateLimitHelpers';
import { formatPluginError } from '../utils/pluginFormatters';
import modalStyles from './PluginModals.module.less';
import styles from './ApiKeyModals.module.less';

interface ApiKeyUsageModalProps {
  open: boolean;
  apiKey: PluginApiKeyView | null;
  onClose: () => void;
}

const RANGE_OPTIONS: Array<{ value: PluginApiKeyUsageRange; labelKey: string }> = [
  { value: 'today', labelKey: 'plugins.apiKeys.usage.range.today' },
  { value: 'last_7_days', labelKey: 'plugins.apiKeys.usage.range.last7' },
  { value: 'last_30_days', labelKey: 'plugins.apiKeys.usage.range.last30' },
  { value: 'all', labelKey: 'plugins.apiKeys.usage.range.all' },
];

const ApiKeyUsageModal: React.FC<ApiKeyUsageModalProps> = ({
  open,
  apiKey,
  onClose,
}) => {
  const { t, i18n } = useTranslation();
  const { message } = App.useApp();

  const [range, setRange] = React.useState<PluginApiKeyUsageRange>('all');
  const [detail, setDetail] = React.useState<PluginApiKeyUsageDetail | null>(null);
  const [loading, setLoading] = React.useState(false);
  const [loadError, setLoadError] = React.useState<string | null>(null);
  const [retryNonce, setRetryNonce] = React.useState(0);
  const [limitStatus, setLimitStatus] = React.useState<PluginApiKeyLimitStatus | null>(null);
  const [resettingRateLimit, setResettingRateLimit] = React.useState(false);
  const limitStatusSeqRef = React.useRef(0);

  // Every open starts on the all-time range, matching the list summary.
  React.useEffect(() => {
    if (!open) {
      setRange('all');
      setDetail(null);
      setLoadError(null);
      setResettingRateLimit(false);
    }
  }, [open]);

  React.useEffect(() => {
    if (!open || !apiKey) {
      return;
    }
    let disposed = false;
    setLoading(true);
    setLoadError(null);
    setDetail(null);
    getPluginApiKeyUsage(apiKey.id, range)
      .then((value) => {
        if (!disposed) {
          setDetail(value);
        }
      })
      .catch((error) => {
        if (!disposed) {
          setLoadError(formatPluginError(error));
        }
      })
      .finally(() => {
        if (!disposed) {
          setLoading(false);
        }
      });
    return () => {
      disposed = true;
    };
  }, [apiKey, open, range, retryNonce]);

  const refreshLimitStatus = React.useCallback(async (keyId: string) => {
    const seq = limitStatusSeqRef.current + 1;
    limitStatusSeqRef.current = seq;
    try {
      const next = await getPluginApiKeyLimitStatus(keyId);
      if (seq === limitStatusSeqRef.current) {
        setLimitStatus(next);
      }
    } catch {
      // Silent degradation: the usage report stays available without limits.
    }
  }, []);

  React.useEffect(() => {
    limitStatusSeqRef.current += 1;
    setResettingRateLimit(false);
    if (!open || !apiKey || !hasActiveApiKeyLimits(apiKey)) {
      setLimitStatus(null);
      return;
    }
    setLimitStatus(null);
    void refreshLimitStatus(apiKey.id);
    return () => {
      limitStatusSeqRef.current += 1;
    };
  }, [apiKey, open, refreshLimitStatus]);

  const handleResetRateLimit = async () => {
    if (!apiKey || resettingRateLimit) {
      return;
    }
    setResettingRateLimit(true);
    try {
      await resetPluginApiKeyRateLimit(apiKey.id);
      message.success(t('plugins.apiKeys.limits.resetSuccess'));
      await refreshLimitStatus(apiKey.id);
    } catch (error) {
      message.error(t('plugins.apiKeys.limits.resetFailed', {
        error: formatPluginError(error),
      }));
    } finally {
      setResettingRateLimit(false);
    }
  };

  const summary = detail?.summary ?? null;
  const configuredLimits = hasActiveApiKeyLimits(apiKey) || Boolean(limitStatus?.configured);
  const effectiveRateLimitConfig = limitStatus?.rateLimitConfig ?? apiKey?.rateLimit ?? null;
  const channelRateLimitConfig = React.useMemo(
    () => apiKeyRateLimitToChannelConfig(effectiveRateLimitConfig),
    [effectiveRateLimitConfig],
  );
  const hasRateLimit = hasActiveRateLimit(channelRateLimitConfig);
  const maxTotalCostRaw = limitStatus?.maxTotalCostUsd ?? apiKey?.maxTotalCostUsd ?? null;
  const maxTotalCostNumber = parseApiKeyCostNumber(maxTotalCostRaw);
  const effectiveMaxTotalCost = maxTotalCostNumber !== null && maxTotalCostNumber > 0
    ? maxTotalCostNumber
    : null;
  const maxTotalRequestsRaw = limitStatus?.maxTotalRequests ?? apiKey?.maxTotalRequests ?? null;
  const effectiveMaxTotalRequests = typeof maxTotalRequestsRaw === 'number'
    && Number.isFinite(maxTotalRequestsRaw)
    && maxTotalRequestsRaw > 0
    ? Math.floor(maxTotalRequestsRaw)
    : null;
  const currentTotalCostRaw = limitStatus?.totalCostUsd ?? apiKey?.usage.totalCostUsd ?? '0';
  const currentTotalCost = parseApiKeyCostNumber(currentTotalCostRaw) ?? 0;
  const currentTotalRequests = limitStatus?.totalRequests ?? apiKey?.usage.requestCount ?? 0;
  const costSeverity: ApiKeyQuotaSeverity = limitStatus?.costQuotaExhausted
    ? 'exhausted'
    : effectiveMaxTotalCost !== null
      ? getApiKeyQuotaSeverity(currentTotalCost, effectiveMaxTotalCost)
      : 'normal';
  const requestSeverity: ApiKeyQuotaSeverity = limitStatus?.requestQuotaExhausted
    ? 'exhausted'
    : effectiveMaxTotalRequests !== null
      ? getApiKeyQuotaSeverity(currentTotalRequests, effectiveMaxTotalRequests)
      : 'normal';
  const costPercent = effectiveMaxTotalCost !== null
    ? Math.min(100, Math.max(0, (currentTotalCost / effectiveMaxTotalCost) * 100))
    : 0;
  const requestPercent = effectiveMaxTotalRequests !== null
    ? Math.min(100, Math.max(0, (currentTotalRequests / effectiveMaxTotalRequests) * 100))
    : 0;
  const chipLabels = React.useMemo(() => ({
    concurrency: t('plugins.apiKeys.limits.chip.concurrency'),
  }), [t]);
  const rateLimitChips = React.useMemo(
    () => (channelRateLimitConfig
      ? formatSubjectRateLimitChips(
        channelRateLimitConfig,
        limitStatus?.rateLimit?.overall ?? null,
        chipLabels,
      )
      : []),
    [channelRateLimitConfig, chipLabels, limitStatus?.rateLimit?.overall],
  );
  const severityClassName = (severity: ApiKeyQuotaSeverity): string | undefined => {
    if (severity === 'exhausted') {
      return styles.severityExhausted;
    }
    if (severity === 'warning') {
      return styles.severityWarning;
    }
    return undefined;
  };
  const describeRateLimitChip = (chip: RateLimitSummaryChip): string => {
    let text = chip.text;
    if (chip.resetInSecs != null && chip.resetInSecs > 0) {
      text += ` · ${formatResetCountdown(chip.resetInSecs, i18n.language)}`;
    }
    if (chip.waiting != null && chip.waiting > 0) {
      text += ` · ${t('plugins.accounts.rateLimit.queueWaiting', { count: chip.waiting })}`;
    }
    return text;
  };
  const rateLimitChipClassName = (chip: RateLimitSummaryChip): string => {
    if (chip.exhausted) {
      return `${styles.quotaChip} ${styles.quotaChipExhausted}`;
    }
    if (chip.warning) {
      return `${styles.quotaChip} ${styles.quotaChipWarning}`;
    }
    return styles.quotaChip;
  };
  const byTool = detail?.byTool ?? [];
  const totalToolRequests = byTool.reduce((sum, row) => sum + row.requestCount, 0);
  const isEmpty = detail !== null
    && detail.summary.requestCount === 0
    && detail.byModel.length === 0
    && detail.byChannel.length === 0
    && byTool.length === 0;

  const summaryMetrics = summary
    ? [
      {
        label: t('plugins.apiKeys.usage.requests'),
        value: summary.requestCount.toLocaleString(),
      },
      {
        label: t('plugins.apiKeys.usage.successRate'),
        value: formatSuccessRate(summary.successCount, summary.requestCount),
      },
      {
        label: t('plugins.apiKeys.usage.inputTokens'),
        value: formatCompactTokenCount(summary.inputTokens),
      },
      {
        label: t('plugins.apiKeys.usage.outputTokens'),
        value: formatCompactTokenCount(summary.outputTokens),
      },
      {
        label: t('plugins.apiKeys.usage.cacheReadTokens'),
        value: formatCompactTokenCount(summary.cacheReadTokens),
        extra: t('plugins.apiKeys.usage.cacheHitRateValue', {
          value: formatUsagePercent(
            summary.cacheReadTokens,
            summary.inputTokens + summary.cacheReadTokens + summary.cacheCreationTokens,
          ),
        }),
      },
      {
        label: t('plugins.apiKeys.usage.cacheWriteTokens'),
        value: formatCompactTokenCount(summary.cacheCreationTokens),
      },
      {
        label: t('plugins.apiKeys.usage.totalTokens'),
        value: formatCompactTokenCount(summary.totalTokens),
      },
      {
        label: t('plugins.apiKeys.usage.costEstimate'),
        value: formatUsdCost(summary.totalCostUsd),
      },
    ]
    : [];

  const renderBreakdownName = (row: ApiKeyUsageDetailRow) => (
    <div className={styles.breakdownNameCell}>
      <span className={styles.breakdownLabel} title={row.label || row.id}>
        {row.label || row.id}
      </span>
      {row.label && row.label !== row.id ? (
        <span className={styles.breakdownMeta} title={row.id}>{row.id}</span>
      ) : null}
    </div>
  );

  return (
    <Modal
      open={open}
      title={t('plugins.apiKeys.usage.title', { name: apiKey?.name ?? '' })}
      width={880}
      footer={null}
      onCancel={onClose}
      rootClassName={styles.modalRoot}
    >
      <div className={modalStyles.content}>
        <SegmentedTabs<PluginApiKeyUsageRange>
          value={range}
          ariaLabel={t('plugins.apiKeys.usage.rangeLabel')}
          options={RANGE_OPTIONS.map((option) => ({
            value: option.value,
            label: t(option.labelKey),
          }))}
          onChange={setRange}
        />

        {configuredLimits ? (
          <section
            className={styles.quotaCard}
            aria-label={t('plugins.apiKeys.limits.statusTitle')}
          >
            <div className={styles.quotaHeader}>
              <h3 className={styles.quotaTitle}>
                <Gauge size={14} aria-hidden="true" />
                <span>{t('plugins.apiKeys.limits.statusTitle')}</span>
              </h3>
              {hasRateLimit ? (
                <AppButton
                  size="sm"
                  variant="subtle"
                  icon={<RotateCcw size={12} aria-hidden="true" />}
                  loading={resettingRateLimit}
                  disabled={resettingRateLimit}
                  onClick={() => void handleResetRateLimit()}
                >
                  {t('plugins.apiKeys.limits.resetRateLimit')}
                </AppButton>
              ) : null}
            </div>
            {effectiveMaxTotalCost !== null || effectiveMaxTotalRequests !== null ? (
              <div className={styles.quotaProgressList}>
                {effectiveMaxTotalCost !== null ? (
                  <div className={styles.quotaRow}>
                    <div className={styles.quotaRowHeader}>
                      <span className={styles.quotaLabel}>
                        {t('plugins.apiKeys.limits.costLabel')}
                      </span>
                      <span
                        className={[styles.quotaValue, severityClassName(costSeverity)]
                          .filter(Boolean)
                          .join(' ')}
                      >
                        {`${formatUsdCost(currentTotalCostRaw)} / ${
                          formatApiKeyCostLimit(maxTotalCostRaw)
                        }`}
                      </span>
                    </div>
                    <div className={styles.quotaBar} aria-hidden="true">
                      <span
                        className={[styles.quotaBarFill, severityClassName(costSeverity)]
                          .filter(Boolean)
                          .join(' ')}
                        style={{ width: `${costPercent}%` }}
                      />
                    </div>
                  </div>
                ) : null}
                {effectiveMaxTotalRequests !== null ? (
                  <div className={styles.quotaRow}>
                    <div className={styles.quotaRowHeader}>
                      <span className={styles.quotaLabel}>
                        {t('plugins.apiKeys.limits.requestsLabel')}
                      </span>
                      <span
                        className={[styles.quotaValue, severityClassName(requestSeverity)]
                          .filter(Boolean)
                          .join(' ')}
                      >
                        {t('plugins.apiKeys.limits.requestsProgress', {
                          current: currentTotalRequests.toLocaleString(),
                          max: effectiveMaxTotalRequests.toLocaleString(),
                        })}
                      </span>
                    </div>
                    <div className={styles.quotaBar} aria-hidden="true">
                      <span
                        className={[styles.quotaBarFill, severityClassName(requestSeverity)]
                          .filter(Boolean)
                          .join(' ')}
                        style={{ width: `${requestPercent}%` }}
                      />
                    </div>
                  </div>
                ) : null}
              </div>
            ) : null}
            {hasRateLimit && rateLimitChips.length > 0 ? (
              <div className={styles.quotaChips}>
                {rateLimitChips.map((chip) => (
                  <span key={chip.key} className={rateLimitChipClassName(chip)}>
                    {describeRateLimitChip(chip)}
                  </span>
                ))}
              </div>
            ) : null}
          </section>
        ) : null}

        {loading ? (
          <div className={modalStyles.pickerLoading}>
            <Spin size="small" />
            <span>{t('common.loading')}</span>
          </div>
        ) : null}

        {!loading && loadError ? (
          <InlineNotice
            type="error"
            title={t('plugins.apiKeys.usage.loadFailed', { error: loadError })}
            action={(
              <button
                type="button"
                className={modalStyles.textButton}
                onClick={() => setRetryNonce((current) => current + 1)}
              >
                {t('common.retry')}
              </button>
            )}
          />
        ) : null}

        {!loading && !loadError && detail && isEmpty ? (
          <div className={styles.emptyState}>
            <span className={styles.emptyIcon}>
              <BarChart3 size={22} aria-hidden="true" />
            </span>
            <div className={styles.emptyTitle}>{t('plugins.apiKeys.usage.emptyTitle')}</div>
            <p className={styles.emptyDesc}>{t('plugins.apiKeys.usage.emptyDesc')}</p>
          </div>
        ) : null}

        {!loading && !loadError && detail && !isEmpty ? (
          <>
            <section className={styles.usageSection}>
              <h3 className={modalStyles.sectionTitle}>
                {t('plugins.apiKeys.usage.summaryTitle')}
              </h3>
              <div className={styles.summaryGrid}>
                {summaryMetrics.map((metric) => (
                  <div key={metric.label} className={styles.summaryItem}>
                    <span className={styles.summaryLabel}>{metric.label}</span>
                    <span className={styles.summaryValue}>{metric.value}</span>
                    {metric.extra ? (
                      <span className={styles.summaryExtra}>{metric.extra}</span>
                    ) : null}
                  </div>
                ))}
              </div>
            </section>

            {detail.byModel.length > 0 || detail.byChannel.length > 0 || byTool.length === 0 ? (
              <>
                <section className={styles.usageSection}>
                  <h3 className={modalStyles.sectionTitle}>
                    {t('plugins.apiKeys.usage.byModel')}
                  </h3>
                  {detail.byModel.length === 0 ? (
                    <div className={styles.inlineEmpty}>
                      {t('plugins.apiKeys.usage.breakdownEmpty')}
                    </div>
                  ) : (
                    <div className={styles.breakdownTable}>
                      <div className={`${styles.breakdownHeader} ${styles.modelTableGrid}`}>
                        <span>{t('plugins.apiKeys.usage.model')}</span>
                        <span>{t('plugins.apiKeys.usage.requests')}</span>
                        <span>{t('plugins.apiKeys.usage.inputTokens')}</span>
                        <span>{t('plugins.apiKeys.usage.outputTokens')}</span>
                        <span>{t('plugins.apiKeys.usage.cacheTokens')}</span>
                        <span>{t('plugins.apiKeys.usage.share')}</span>
                        <span>{t('plugins.apiKeys.usage.cost')}</span>
                      </div>
                      {detail.byModel.map((row) => (
                        <div
                          key={row.id}
                          className={`${styles.breakdownRow} ${styles.modelTableGrid}`}
                        >
                          {renderBreakdownName(row)}
                          <span className={styles.breakdownNumber}>
                            {row.requestCount.toLocaleString()}
                          </span>
                          <span className={styles.breakdownNumber}>
                            {formatCompactTokenCount(row.inputTokens)}
                          </span>
                          <span className={styles.breakdownNumber}>
                            {formatCompactTokenCount(row.outputTokens)}
                          </span>
                          <span
                            className={styles.breakdownNumber}
                            title={t('plugins.apiKeys.usage.cacheBreakdown', {
                              read: formatCompactTokenCount(row.cacheReadTokens),
                              write: formatCompactTokenCount(row.cacheCreationTokens),
                            })}
                          >
                            {formatCompactTokenCount(
                              row.cacheReadTokens + row.cacheCreationTokens,
                            )}
                          </span>
                          <span className={styles.breakdownNumber}>
                            {formatUsagePercent(row.totalTokens, detail.summary.totalTokens)}
                          </span>
                          <span className={styles.breakdownNumber}>
                            {formatUsdCost(row.totalCostUsd)}
                          </span>
                        </div>
                      ))}
                    </div>
                  )}
                </section>

                <section className={styles.usageSection}>
                  <h3 className={modalStyles.sectionTitle}>
                    {t('plugins.apiKeys.usage.byChannel')}
                  </h3>
                  {detail.byChannel.length === 0 ? (
                    <div className={styles.inlineEmpty}>
                      {t('plugins.apiKeys.usage.breakdownEmpty')}
                    </div>
                  ) : (
                    <div className={styles.breakdownTable}>
                      <div className={`${styles.breakdownHeader} ${styles.channelTableGrid}`}>
                        <span>{t('plugins.apiKeys.usage.channel')}</span>
                        <span>{t('plugins.apiKeys.usage.requests')}</span>
                        <span>{t('plugins.apiKeys.usage.totalTokens')}</span>
                        <span>{t('plugins.apiKeys.usage.share')}</span>
                        <span>{t('plugins.apiKeys.usage.cost')}</span>
                      </div>
                      {detail.byChannel.map((row) => (
                        <div
                          key={row.id}
                          className={`${styles.breakdownRow} ${styles.channelTableGrid}`}
                        >
                          {renderBreakdownName(row)}
                          <span className={styles.breakdownNumber}>
                            {row.requestCount.toLocaleString()}
                          </span>
                          <span className={styles.breakdownNumber}>
                            {formatCompactTokenCount(row.totalTokens)}
                          </span>
                          <span className={styles.breakdownNumber}>
                            {formatUsagePercent(row.totalTokens, detail.summary.totalTokens)}
                          </span>
                          <span className={styles.breakdownNumber}>
                            {formatUsdCost(row.totalCostUsd)}
                          </span>
                        </div>
                      ))}
                    </div>
                  )}
                </section>
              </>
            ) : null}

            {byTool.length > 0 ? (
              <section className={styles.usageSection}>
                <h3 className={modalStyles.sectionTitle}>
                  {t('plugins.apiKeys.usage.byTool')}
                </h3>
                <div className={styles.breakdownTable}>
                  <div className={`${styles.breakdownHeader} ${styles.toolTableGrid}`}>
                    <span>{t('plugins.apiKeys.usage.tool')}</span>
                    <span>{t('plugins.apiKeys.usage.requests')}</span>
                    <span>{t('plugins.apiKeys.usage.successRate')}</span>
                    <span>{t('plugins.apiKeys.usage.share')}</span>
                    <span>{t('plugins.apiKeys.usage.lastUsed')}</span>
                  </div>
                  {byTool.map((row) => (
                    <div
                      key={row.toolName}
                      className={`${styles.breakdownRow} ${styles.toolTableGrid}`}
                    >
                      <code className={styles.breakdownToolName} title={row.toolName}>
                        {row.toolName || '-'}
                      </code>
                      <span className={styles.breakdownNumber}>
                        {row.requestCount.toLocaleString()}
                      </span>
                      <span className={styles.breakdownNumber}>
                        {formatSuccessRate(row.successCount, row.requestCount)}
                      </span>
                      <span className={styles.breakdownNumber}>
                        {formatUsagePercent(row.requestCount, totalToolRequests)}
                      </span>
                      <span
                        className={styles.breakdownTime}
                        title={row.lastUsedAt ?? undefined}
                      >
                        {row.lastUsedAt
                          ? formatIsoToLocalDisplay(row.lastUsedAt) || '-'
                          : '-'}
                      </span>
                    </div>
                  ))}
                </div>
              </section>
            ) : null}
          </>
        ) : null}

        <div className={modalStyles.footerActions}>
          <button
            type="button"
            className={modalStyles.actionButton}
            onClick={onClose}
          >
            {t('plugins.apiKeys.usage.close')}
          </button>
        </div>
      </div>
    </Modal>
  );
};

type ApiKeyUsageDetailRow = PluginApiKeyUsageDetail['byModel'][number];

export default ApiKeyUsageModal;
