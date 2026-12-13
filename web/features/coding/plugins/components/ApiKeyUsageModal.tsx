import React from 'react';
import { Modal, Spin } from 'antd';
import { BarChart3 } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import InlineNotice from '@/components/common/InlineNotice';
import {
  getPluginApiKeyUsage,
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
  const { t } = useTranslation();

  const [range, setRange] = React.useState<PluginApiKeyUsageRange>('all');
  const [detail, setDetail] = React.useState<PluginApiKeyUsageDetail | null>(null);
  const [loading, setLoading] = React.useState(false);
  const [loadError, setLoadError] = React.useState<string | null>(null);
  const [retryNonce, setRetryNonce] = React.useState(0);

  // Every open starts on the all-time range, matching the list summary.
  React.useEffect(() => {
    if (!open) {
      setRange('all');
      setDetail(null);
      setLoadError(null);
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

  const summary = detail?.summary ?? null;
  const isEmpty = detail !== null
    && detail.summary.requestCount === 0
    && detail.byModel.length === 0
    && detail.byChannel.length === 0;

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
        <div
          className={styles.rangeBar}
          role="group"
          aria-label={t('plugins.apiKeys.usage.rangeLabel')}
        >
          {RANGE_OPTIONS.map((option) => (
            <button
              key={option.value}
              type="button"
              className={`${styles.rangeButton} ${
                range === option.value ? styles.rangeButtonActive : ''
              }`}
              aria-pressed={range === option.value}
              onClick={() => setRange(option.value)}
            >
              {t(option.labelKey)}
            </button>
          ))}
        </div>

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
            <div className={modalStyles.sectionCard}>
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
            </div>

            <div className={modalStyles.sectionCard}>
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
            </div>

            <div className={modalStyles.sectionCard}>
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
            </div>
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
