import React from 'react';
import { Empty, Tooltip } from '@/ui';
import { RefreshCw, Wallet } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import InlineNotice from '@/components/common/InlineNotice';
import {
  listCustomChannels,
  listCustomChannelQuotas,
  listPluginAccounts,
  refreshCustomChannelUsage,
  type ChannelQuotaRecord,
  type CustomChannelView,
  type PluginAccountSummary,
} from '@/services';
import type { GatewayDashboardWidgetConfig } from '@/services/settingsApi';
import {
  summarizeCustomChannelQuota,
  summarizePluginChannelQuota,
  type ChannelQuotaSummary,
} from '../../plugins/utils/customChannelHelpers';
import { formatPluginError } from '../../plugins/utils/pluginFormatters';
import styles from './GatewayChannelQuotasCard.module.less';

export interface GatewayChannelQuotasCardProps {
  widget: GatewayDashboardWidgetConfig;
  active?: boolean;
  refreshKey?: number;
  loading?: boolean;
  headerActions?: React.ReactNode;
}

interface PluginChannelGroup {
  providerId: string;
  summary: ChannelQuotaSummary;
}

const GatewayChannelQuotasCard: React.FC<GatewayChannelQuotasCardProps> = ({
  widget,
  active = true,
  refreshKey = 0,
  loading = false,
  headerActions,
}) => {
  const { t } = useTranslation();

  const [pluginAccounts, setPluginAccounts] = React.useState<PluginAccountSummary[]>([]);
  const [customChannels, setCustomChannels] = React.useState<CustomChannelView[]>([]);
  const [quotaRecordsByChannelId, setQuotaRecordsByChannelId] = React.useState<
    Map<string, ChannelQuotaRecord>
  >(() => new Map());
  const [pluginAccountsError, setPluginAccountsError] = React.useState<string | null>(null);
  const [customChannelsError, setCustomChannelsError] = React.useState<string | null>(null);
  const [quotaRecordsError, setQuotaRecordsError] = React.useState<string | null>(null);
  const [refreshErrorLines, setRefreshErrorLines] = React.useState<string[]>([]);
  const [hasLoaded, setHasLoaded] = React.useState(false);
  const [internalLoading, setInternalLoading] = React.useState(false);
  const [refreshing, setRefreshing] = React.useState(false);

  const requestSeqRef = React.useRef(0);
  const refreshingRef = React.useRef(false);

  const applyLoadResults = React.useCallback(
    (
      accountsResult: PromiseSettledResult<PluginAccountSummary[]>,
      channelsResult: PromiseSettledResult<CustomChannelView[]>,
      quotasResult: PromiseSettledResult<ChannelQuotaRecord[]>,
    ) => {
      if (accountsResult.status === 'fulfilled') {
        setPluginAccounts(accountsResult.value);
        setPluginAccountsError(null);
      } else {
        setPluginAccountsError(formatPluginError(accountsResult.reason));
      }

      if (channelsResult.status === 'fulfilled') {
        setCustomChannels(channelsResult.value);
        setCustomChannelsError(null);
      } else {
        setCustomChannelsError(formatPluginError(channelsResult.reason));
      }

      if (quotasResult.status === 'fulfilled') {
        setQuotaRecordsByChannelId(new Map(
          quotasResult.value.map((record) => [record.channelId, record]),
        ));
        setQuotaRecordsError(null);
      } else {
        setQuotaRecordsError(formatPluginError(quotasResult.reason));
      }
    },
    [],
  );

  const loadAll = React.useCallback(async () => {
    const seq = ++requestSeqRef.current;
    refreshingRef.current = false;
    setRefreshing(false);
    setRefreshErrorLines([]);
    setInternalLoading(true);

    const [accountsResult, channelsResult, quotasResult] = await Promise.allSettled([
      listPluginAccounts(),
      listCustomChannels(),
      listCustomChannelQuotas(),
    ]);

    if (seq !== requestSeqRef.current) {
      return;
    }

    applyLoadResults(accountsResult, channelsResult, quotasResult);
    setHasLoaded(true);
    setInternalLoading(false);
  }, [applyLoadResults]);

  React.useEffect(() => {
    if (!active) {
      requestSeqRef.current += 1;
      refreshingRef.current = false;
      setInternalLoading(false);
      setRefreshing(false);
      return;
    }

    void loadAll();
    return () => {
      requestSeqRef.current += 1;
    };
  }, [active, refreshKey, loadAll]);

  const handleRefresh = React.useCallback(async () => {
    if (!active || refreshingRef.current) {
      return;
    }
    refreshingRef.current = true;
    const seq = ++requestSeqRef.current;
    setInternalLoading(false);
    setRefreshing(true);
    setRefreshErrorLines([]);

    const refreshTargets = customChannels.filter(
      (channel) => channel.enabled === true && channel.usageQuery?.enabled === true,
    );

    try {
      const refreshResults = refreshTargets.length > 0
        ? await Promise.allSettled(
            refreshTargets.map((channel) =>
              refreshCustomChannelUsage({ channelId: channel.id })),
          )
        : [];

      if (seq !== requestSeqRef.current) {
        return;
      }

      const failureLines: string[] = [];
      refreshResults.forEach((result, index) => {
        const channel = refreshTargets[index];
        if (result.status === 'rejected') {
          failureLines.push(`${channel.name}: ${formatPluginError(result.reason)}`);
          return;
        }
        for (const entry of result.value.entries) {
          if (entry.ok) {
            continue;
          }
          const detail = entry.error?.trim()
            ? formatPluginError(entry.error)
            : t('plugins.accounts.quota.errorShort');
          failureLines.push(`${channel.name}: ${detail}`);
        }
      });

      const [accountsResult, channelsResult, quotasResult] = await Promise.allSettled([
        listPluginAccounts(),
        listCustomChannels(),
        listCustomChannelQuotas(),
      ]);

      if (seq !== requestSeqRef.current) {
        return;
      }

      applyLoadResults(accountsResult, channelsResult, quotasResult);
      setHasLoaded(true);
      setRefreshErrorLines(failureLines);
    } catch (error) {
      if (seq === requestSeqRef.current) {
        setRefreshErrorLines([formatPluginError(error)]);
        setHasLoaded(true);
      }
    } finally {
      refreshingRef.current = false;
      if (seq === requestSeqRef.current) {
        setRefreshing(false);
        setInternalLoading(false);
      }
    }
  }, [active, applyLoadResults, customChannels, t]);

  const pluginChannelGroups = React.useMemo<PluginChannelGroup[]>(() => {
    const grouped = new Map<string, PluginAccountSummary[]>();
    for (const account of pluginAccounts) {
      const accountsForProvider = grouped.get(account.provider);
      if (accountsForProvider) {
        accountsForProvider.push(account);
      } else {
        grouped.set(account.provider, [account]);
      }
    }
    return Array.from(grouped.entries()).map(([providerId, accountsForProvider]) => ({
      providerId,
      summary: summarizePluginChannelQuota(accountsForProvider, t),
    }));
  }, [pluginAccounts, t]);

  const enabledCustomChannels = React.useMemo(
    () => customChannels.filter((channel) => channel.enabled === true),
    [customChannels],
  );

  const loadErrorLines = React.useMemo(() => {
    const lines: string[] = [];
    if (pluginAccountsError) {
      lines.push(
        `${t('gateway.page.statistics.dashboard.channelQuotas.pluginChannels')}: ${pluginAccountsError}`,
      );
    }
    if (customChannelsError || quotaRecordsError) {
      const details = [customChannelsError, quotaRecordsError].filter(Boolean).join(' · ');
      lines.push(
        `${t('gateway.page.statistics.dashboard.channelQuotas.customChannels')}: ${details}`,
      );
    }
    return lines;
  }, [customChannelsError, pluginAccountsError, quotaRecordsError, t]);

  const allSourcesFailed = Boolean(
    pluginAccountsError && customChannelsError && quotaRecordsError,
  );
  const hasLoadError = Boolean(pluginAccountsError || customChannelsError || quotaRecordsError);
  const hasAnyChannel = pluginChannelGroups.length > 0 || enabledCustomChannels.length > 0;
  const showInitialLoading = !hasLoaded && (loading || internalLoading);
  const busy = internalLoading || refreshing;
  const title = widget.title?.trim()
    || t('gateway.page.statistics.dashboard.channelQuotas.title');

  const renderQuotaRow = (
    key: string,
    name: string,
    summary: ChannelQuotaSummary,
    placeholder: string | null,
  ) => {
    const showSummary = placeholder === null;
    const staleLabel = t('plugins.accounts.quota.stale');
    const secondaryText = showSummary && summary.stale
      ? summary.secondaryText
          .split(' · ')
          .filter((part) => part !== staleLabel)
          .join(' · ')
      : summary.secondaryText;
    const pillClassName = [
      styles.valuePill,
      summary.level === 'warning' ? styles.levelWarning : '',
      summary.level === 'error' ? styles.levelError : '',
    ].filter(Boolean).join(' ');
    const pill = showSummary ? (
      <span className={pillClassName}>
        <span className={styles.valueText}>{summary.primaryText}</span>
      </span>
    ) : null;
    const pillWithTooltip = pill && summary.tooltipLines.length > 0 ? (
      <Tooltip
        title={(
          <div className={styles.tooltipLines}>
            {summary.tooltipLines.map((line, index) => (
              <div key={`${index}-${line}`}>{line}</div>
            ))}
          </div>
        )}
      >
        {pill}
      </Tooltip>
    ) : pill;

    return (
      <div className={styles.row} key={key}>
        <div className={styles.rowMain}>
          <span className={styles.rowName} title={name}>{name}</span>
          {showSummary && secondaryText ? (
            <span className={styles.rowSecondary} title={secondaryText}>{secondaryText}</span>
          ) : null}
        </div>
        <div className={styles.rowValue}>
          {showSummary ? (
            <>
              {summary.stale ? <span className={styles.staleBadge}>{staleLabel}</span> : null}
              {pillWithTooltip}
            </>
          ) : (
            <span className={styles.placeholder}>{placeholder}</span>
          )}
        </div>
      </div>
    );
  };

  const hasNotices = loadErrorLines.length > 0 || refreshErrorLines.length > 0;

  return (
    <section className={styles.card}>
      <div className={styles.panelHeader}>
        <div className={styles.headerTitle}>
          <Wallet className={styles.panelIcon} size={14} aria-hidden="true" />
          <span className={styles.titleText} title={title}>{title}</span>
        </div>
        <div className={styles.headerActions}>
          <button
            type="button"
            className={styles.refreshButton}
            onClick={() => void handleRefresh()}
            disabled={!active || busy || !hasLoaded}
            aria-label={t('gateway.page.statistics.dashboard.channelQuotas.refresh')}
            title={t('gateway.page.statistics.dashboard.channelQuotas.refresh')}
          >
            <RefreshCw
              size={14}
              className={busy ? styles.spin : undefined}
              aria-hidden="true"
            />
          </button>
          {headerActions}
        </div>
      </div>
      <div className={styles.cardBody}>
        {hasNotices ? (
          <div className={styles.notices}>
            {loadErrorLines.length > 0 ? (
              <InlineNotice
                type={allSourcesFailed ? 'error' : 'warning'}
                description={(
                  <div className={styles.noticeLines}>
                    {loadErrorLines.map((line, index) => (
                      <div key={`${index}-${line}`} className={styles.noticeLine}>{line}</div>
                    ))}
                  </div>
                )}
              />
            ) : null}
            {refreshErrorLines.length > 0 ? (
              <InlineNotice
                type="warning"
                title={t('gateway.page.statistics.dashboard.channelQuotas.refreshFailed')}
                description={(
                  <div className={styles.noticeLines}>
                    {refreshErrorLines.map((line, index) => (
                      <div key={`${index}-${line}`} className={styles.noticeLine}>{line}</div>
                    ))}
                  </div>
                )}
              />
            ) : null}
          </div>
        ) : null}

        {showInitialLoading ? (
          <div className={styles.loadingState}>{t('common.loading')}</div>
        ) : !hasAnyChannel && !hasLoadError ? (
          <div className={styles.emptyState}>
            <Empty
              image={Empty.PRESENTED_IMAGE_SIMPLE}
              description={t('gateway.page.statistics.dashboard.channelQuotas.empty')}
            />
          </div>
        ) : (
          <>
            {pluginChannelGroups.length > 0 ? (
              <section className={styles.section}>
                <h3 className={styles.sectionTitle}>
                  {t('gateway.page.statistics.dashboard.channelQuotas.pluginChannels')}
                </h3>
                <div className={styles.rows}>
                  {pluginChannelGroups.map(({ providerId, summary }) => {
                    const hasSummary = summary.primaryText !== '';
                    return renderQuotaRow(
                      providerId,
                      providerId,
                      summary,
                      hasSummary
                        ? null
                        : t('gateway.page.statistics.dashboard.channelQuotas.noSnapshot'),
                    );
                  })}
                </div>
              </section>
            ) : null}

            {enabledCustomChannels.length > 0 ? (
              <section className={styles.section}>
                <h3 className={styles.sectionTitle}>
                  {t('gateway.page.statistics.dashboard.channelQuotas.customChannels')}
                </h3>
                <div className={styles.rows}>
                  {enabledCustomChannels.map((channel) => {
                    const usageEnabled = channel.usageQuery?.enabled === true;
                    const summary = summarizeCustomChannelQuota(
                      quotaRecordsByChannelId.get(channel.id),
                      t,
                    );
                    const hasSummary = summary.entryCount > 0 && summary.primaryText !== '';
                    const placeholder = usageEnabled
                      ? t('gateway.page.statistics.dashboard.channelQuotas.noSnapshot')
                      : t('gateway.page.statistics.dashboard.channelQuotas.usageQueryDisabled');
                    return renderQuotaRow(
                      channel.id,
                      channel.name || channel.id,
                      summary,
                      hasSummary ? null : placeholder,
                    );
                  })}
                </div>
              </section>
            ) : null}
          </>
        )}
      </div>
    </section>
  );
};

export { GatewayChannelQuotasCard };
export default GatewayChannelQuotasCard;
