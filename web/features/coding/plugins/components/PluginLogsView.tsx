import React from 'react';
import { App, Tooltip } from '@/ui';
import {
  Activity,
  Copy,
  Loader2,
  RefreshCw,
  Trash2,
} from 'lucide-react';
import { useTranslation } from 'react-i18next';
import { SegmentedTabs } from '@/components/common/SegmentedTabs';
import { AppIconButton } from '@/components/common/AppButton';
import { AppSearchInput } from '@/components/common/AppInput';
import { copyTextToClipboard } from '@/services/clipboardApi';
import {
  clearPluginRuntimeLogs,
  getPluginRuntimeLogs,
  listSecurityAuditLogs,
  type PluginRuntimeLogEntry,
  type SecurityAuditCategory,
  type SecurityAuditRecord,
} from '@/services';
import { formatPluginError, redactPluginLog } from '../utils/pluginFormatters';
import {
  formatSecurityAuditCopyLine,
  formatSecurityAuditDetailSummary,
  formatSecurityAuditTime,
  getSecurityAuditEventLabelKey,
  getSecurityAuditOutcomeLabelKey,
  getSecurityAuditOutcomeTone,
} from '../utils/securityAuditHelpers';
import styles from './PluginLogsView.module.less';

type LogFilter = 'all' | 'info' | 'warn' | 'error';
type ViewTab = 'runtime' | 'security';

interface PluginLogsViewProps {
  active: boolean;
  refreshKey: number;
}

const LOG_LIMIT = 300;
const POLL_INTERVAL_MS = 5000;
const SECURITY_AUDIT_LIMIT = 500;
const SECURITY_POLL_INTERVAL_MS = 15000;
const SECURITY_SEARCH_DEBOUNCE_MS = 200;
const SECURITY_CATEGORIES: SecurityAuditCategory[] = [
  'all',
  'panel',
  'access',
  'keys_gateway',
  'system',
];

const redactLogEntries = (entries: PluginRuntimeLogEntry[]): PluginRuntimeLogEntry[] =>
  entries.map((entry) => ({ ...entry, message: redactPluginLog(entry.message) }));

const PluginLogsView: React.FC<PluginLogsViewProps> = ({ active, refreshKey }) => {
  const { t, i18n } = useTranslation();
  const { message, modal } = App.useApp();

  const [viewTab, setViewTab] = React.useState<ViewTab>('runtime');
  const [logs, setLogs] = React.useState<PluginRuntimeLogEntry[]>([]);
  const [loading, setLoading] = React.useState(true);
  const [logsBusy, setLogsBusy] = React.useState(false);
  const [logFilter, setLogFilter] = React.useState<LogFilter>('all');
  const [error, setError] = React.useState<string | null>(null);

  const [securityLogs, setSecurityLogs] = React.useState<SecurityAuditRecord[]>([]);
  const [securityLoaded, setSecurityLoaded] = React.useState(false);
  const [securityBusy, setSecurityBusy] = React.useState(false);
  const [securityError, setSecurityError] = React.useState<string | null>(null);
  const [securityCategory, setSecurityCategory] = React.useState<SecurityAuditCategory>('all');
  const [securitySearchInput, setSecuritySearchInput] = React.useState('');
  const [securitySearch, setSecuritySearch] = React.useState('');
  const securityRequestSeqRef = React.useRef(0);

  const loadLogs = React.useCallback(async (): Promise<boolean> => {
    try {
      setLogs(redactLogEntries(await getPluginRuntimeLogs(LOG_LIMIT)));
      setError(null);
      return true;
    } catch (loadError) {
      setError(t('plugins.logs.loadFailed', { error: formatPluginError(loadError) }));
      return false;
    } finally {
      setLoading(false);
    }
  }, [t]);

  React.useEffect(() => {
    void loadLogs();
  }, [loadLogs, refreshKey]);

  // Logs only move while a plugin is running; poll only while this tab is
  // visible and the page is not hidden behind another main module.
  React.useEffect(() => {
    if (!active) {
      return undefined;
    }
    let disposed = false;
    const tick = async () => {
      if (document.visibilityState === 'hidden') {
        return;
      }
      try {
        const entries = await getPluginRuntimeLogs(LOG_LIMIT);
        if (!disposed) {
          setLogs(redactLogEntries(entries));
          setError(null);
        }
      } catch {
        // A failed poll keeps the last good snapshot.
      }
    };
    const timer = window.setInterval(() => void tick(), POLL_INTERVAL_MS);
    return () => {
      disposed = true;
      window.clearInterval(timer);
    };
  }, [active]);

  React.useEffect(() => {
    const timer = window.setTimeout(() => {
      setSecuritySearch(securitySearchInput.trim());
    }, SECURITY_SEARCH_DEBOUNCE_MS);
    return () => window.clearTimeout(timer);
  }, [securitySearchInput]);

  const loadSecurityLogs = React.useCallback(
    async (options?: { silent?: boolean; manual?: boolean }) => {
      const requestSeq = ++securityRequestSeqRef.current;
      if (options?.manual) {
        setSecurityBusy(true);
      }
      try {
        const records = await listSecurityAuditLogs({
          limit: SECURITY_AUDIT_LIMIT,
          category: securityCategory,
          search: securitySearch,
        });
        if (requestSeq !== securityRequestSeqRef.current) {
          return;
        }
        setSecurityLogs(records);
        setSecurityError(null);
      } catch (loadError) {
        if (requestSeq !== securityRequestSeqRef.current) {
          return;
        }
        if (!options?.silent) {
          setSecurityError(
            t('plugins.logs.security.loadFailed', { error: formatPluginError(loadError) }),
          );
        }
      } finally {
        if (requestSeq === securityRequestSeqRef.current) {
          setSecurityLoaded(true);
        }
        if (options?.manual) {
          setSecurityBusy(false);
        }
      }
    },
    [securityCategory, securitySearch, t],
  );

  // Load on entering the security tab, filter changes, manual refresh key and
  // language switches; skip entirely while the tab or page is inactive.
  React.useEffect(() => {
    if (!active || viewTab !== 'security') {
      return;
    }
    void loadSecurityLogs();
  }, [active, viewTab, loadSecurityLogs, refreshKey]);

  // Audit rows are appended by many backend paths; a low-frequency silent poll
  // keeps the read-only view current without hammering SQLite. Stops on leave.
  React.useEffect(() => {
    if (!active || viewTab !== 'security') {
      return undefined;
    }
    const timer = window.setInterval(() => {
      if (document.visibilityState === 'hidden') {
        return;
      }
      void loadSecurityLogs({ silent: true });
    }, SECURITY_POLL_INTERVAL_MS);
    return () => window.clearInterval(timer);
  }, [active, viewTab, loadSecurityLogs]);

  const handleRefreshLogs = async () => {
    setLogsBusy(true);
    try {
      await loadLogs();
    } finally {
      setLogsBusy(false);
    }
  };

  const handleClearLogs = () => {
    modal.confirm({
      title: t('plugins.logs.clearConfirmTitle'),
      content: t('plugins.logs.clearConfirmContent'),
      okText: t('common.clear'),
      cancelText: t('common.cancel'),
      okButtonProps: { danger: true },
      onOk: async () => {
        try {
          await clearPluginRuntimeLogs();
          setLogs([]);
          message.success(t('plugins.logs.cleared'));
        } catch (clearError) {
          message.error(formatPluginError(clearError));
        }
      },
    });
  };

  const filteredLogs = React.useMemo(() => {
    if (logFilter === 'all') return logs;
    if (logFilter === 'info') {
      return logs.filter((entry) => entry.level === 'info' || entry.level === 'debug');
    }
    return logs.filter((entry) => entry.level === logFilter);
  }, [logFilter, logs]);

  const formatLogTime = (value: string) => {
    const date = new Date(value);
    if (Number.isNaN(date.getTime())) return '';
    return date.toLocaleTimeString(i18n.language, { hour12: false });
  };

  const handleCopyLogs = async () => {
    const text = filteredLogs
      .map((entry) => `[${formatLogTime(entry.at)}] [${entry.level}] [${entry.source}] ${entry.message}`)
      .join('\n');
    try {
      await copyTextToClipboard(text);
      message.success(t('plugins.logs.copied'));
    } catch (copyError) {
      message.error(
        t('plugins.logs.copyFailed', { error: formatPluginError(copyError) }),
      );
    }
  };

  const resolveSecurityEventLabel = (eventType: string): string => {
    const labelKey = getSecurityAuditEventLabelKey(eventType);
    return labelKey ? t(labelKey) : eventType;
  };

  const resolveSecurityOutcomeLabel = (outcome: string): string => {
    const labelKey = getSecurityAuditOutcomeLabelKey(outcome);
    return labelKey ? t(labelKey) : outcome || '-';
  };

  const handleRefreshSecurity = async () => {
    await loadSecurityLogs({ manual: true });
  };

  const handleCopySecurityLogs = async () => {
    const text = securityLogs
      .map((record) => formatSecurityAuditCopyLine(
        record,
        resolveSecurityEventLabel(record.eventType),
        resolveSecurityOutcomeLabel(record.outcome),
      ))
      .join('\n');
    try {
      await copyTextToClipboard(text);
      message.success(t('plugins.logs.security.copied'));
    } catch (copyError) {
      message.error(
        t('plugins.logs.security.copyFailed', { error: formatPluginError(copyError) }),
      );
    }
  };

  const logLevelClass = (level: string) => {
    if (level === 'error') return styles.logLevelError;
    if (level === 'warn') return styles.logLevelWarn;
    return styles.logLevelInfo;
  };

  const logFilterLabels: Record<LogFilter, string> = {
    all: t('plugins.logs.filter.all'),
    info: t('plugins.logs.filter.info'),
    warn: t('plugins.logs.filter.warn'),
    error: t('plugins.logs.filter.error'),
  };

  const securityCategoryLabels: Record<SecurityAuditCategory, string> = {
    all: t('plugins.logs.security.categories.all'),
    panel: t('plugins.logs.security.categories.panel'),
    access: t('plugins.logs.security.categories.access'),
    keys_gateway: t('plugins.logs.security.categories.keys_gateway'),
    system: t('plugins.logs.security.categories.system'),
  };

  const viewTabOptions: Array<{ value: ViewTab; label: string }> = [
    { value: 'runtime', label: t('plugins.logs.tabs.runtime') },
    { value: 'security', label: t('plugins.logs.tabs.security') },
  ];

  const renderSecurityRow = (record: SecurityAuditRecord) => {
    const summary = formatSecurityAuditDetailSummary(record.detailJson);
    const outcomeTone = getSecurityAuditOutcomeTone(record.outcome);
    const outcomeClass = outcomeTone === 'success'
      ? styles.securityOutcomeSuccess
      : outcomeTone === 'error'
        ? styles.securityOutcomeError
        : styles.securityOutcomeNeutral;
    const time = formatSecurityAuditTime(record.createdAt);
    const actor = redactPluginLog(record.actor?.trim() ?? '');
    const target = redactPluginLog(record.target?.trim() ?? '');
    const clientIp = record.clientIp?.trim() ?? '';
    const userAgent = redactPluginLog(record.userAgent?.trim() ?? '');
    const hoverTitle = [actor, target, summary, userAgent].filter(Boolean).join(' · ') || undefined;
    return (
      <div key={record.id} className={styles.securityRow} role="row">
        <span className={styles.securityTime} role="cell">{time || '-'}</span>
        <span className={styles.securityOutcomeCell} role="cell">
          <span
            className={`${styles.securityOutcome} ${outcomeClass}`}
            title={record.outcome}
          >
            {resolveSecurityOutcomeLabel(record.outcome)}
          </span>
        </span>
        <span className={styles.securityEvent} role="cell" title={record.eventType}>
          {resolveSecurityEventLabel(record.eventType)}
        </span>
        <span className={styles.securityIp} role="cell" title={clientIp || undefined}>
          {clientIp || '-'}
        </span>
        <span className={styles.securitySubject} role="cell" title={hoverTitle}>
          {actor ? <span className={styles.securityActor}>{actor}</span> : null}
          {target ? <span className={styles.securityTarget}>{target}</span> : null}
          {summary ? <span className={styles.securityDetail}>{summary}</span> : null}
          {!actor && !target && !summary ? (
            <span className={styles.securityDetail}>-</span>
          ) : null}
        </span>
      </div>
    );
  };

  return (
    <div className={styles.view}>
      {viewTab === 'runtime' && error ? (
        <div className={styles.errorNotice} role="alert">{error}</div>
      ) : null}
      {viewTab === 'security' && securityError ? (
        <div className={styles.errorNotice} role="alert">{securityError}</div>
      ) : null}

      <div className={styles.section}>
        <div className={styles.sectionHeader}>
          <h3>{t('plugins.logs.title')}</h3>
          <SegmentedTabs
            value={viewTab}
            role="tablist"
            ariaLabel={t('plugins.logs.tabs.ariaLabel')}
            options={viewTabOptions}
            onChange={setViewTab}
          />
          <span className={styles.sectionHint}>
            {viewTab === 'runtime'
              ? t('plugins.logs.count', { count: filteredLogs.length })
              : t('plugins.logs.security.count', { count: securityLogs.length })}
          </span>
          <span className={styles.sectionHint}>
            {t('plugins.logs.redactedHint')}
          </span>
        </div>

        {viewTab === 'runtime' ? (
          <div className={styles.logsCard}>
            <div className={styles.logsToolbar}>
              <SegmentedTabs
                value={logFilter}
                ariaLabel={t('plugins.logs.title')}
                options={(['all', 'info', 'warn', 'error'] as LogFilter[]).map((key) => ({
                  value: key,
                  label: logFilterLabels[key],
                }))}
                onChange={setLogFilter}
              />
              <div className={styles.logsActions}>
                <Tooltip title={t('plugins.logs.refresh')}>
                  <button
                    type="button"
                    className={styles.iconButton}
                    aria-label={t('plugins.logs.refresh')}
                    disabled={logsBusy}
                    onClick={() => void handleRefreshLogs()}
                  >
                    <RefreshCw
                      size={14}
                      className={logsBusy ? styles.spin : undefined}
                      aria-hidden="true"
                    />
                  </button>
                </Tooltip>
                <Tooltip title={t('plugins.logs.copy')}>
                  <button
                    type="button"
                    className={styles.iconButton}
                    aria-label={t('plugins.logs.copy')}
                    disabled={filteredLogs.length === 0}
                    onClick={() => void handleCopyLogs()}
                  >
                    <Copy size={14} aria-hidden="true" />
                  </button>
                </Tooltip>
                <Tooltip title={t('plugins.logs.clear')}>
                  <button
                    type="button"
                    className={`${styles.iconButton} ${styles.iconButtonDanger}`}
                    aria-label={t('plugins.logs.clear')}
                    disabled={logs.length === 0}
                    onClick={handleClearLogs}
                  >
                    <Trash2 size={14} aria-hidden="true" />
                  </button>
                </Tooltip>
              </div>
            </div>

            {loading && logs.length === 0 ? (
              <div className={styles.loading}>
                <Loader2 size={16} className={styles.spin} aria-hidden="true" />
                <span>{t('common.loading')}</span>
              </div>
            ) : (
              <div className={styles.logsList}>
                {filteredLogs.length === 0 ? (
                  <div className={styles.logsEmpty}>{t('plugins.logs.empty')}</div>
                ) : (
                  filteredLogs.map((entry) => (
                    <div key={entry.seq} className={styles.logRow}>
                      <span className={styles.logTime}>{formatLogTime(entry.at)}</span>
                      <span className={`${styles.logLevel} ${logLevelClass(entry.level)}`}>
                        {entry.level}
                      </span>
                      <span className={styles.logSource} title={entry.source}>
                        {entry.source}
                      </span>
                      <span className={styles.logMessage}>{entry.message}</span>
                    </div>
                  ))
                )}
              </div>
            )}
          </div>
        ) : (
          <div className={styles.logsCard}>
            <div className={styles.logsToolbar}>
              <SegmentedTabs
                value={securityCategory}
                ariaLabel={t('plugins.logs.security.categoryAriaLabel')}
                options={SECURITY_CATEGORIES.map((category) => ({
                  value: category,
                  label: securityCategoryLabels[category],
                }))}
                onChange={setSecurityCategory}
              />
              <AppSearchInput
                value={securitySearchInput}
                onChange={setSecuritySearchInput}
                placeholder={t('plugins.logs.security.searchPlaceholder')}
                clearLabel={t('common.clearSearch')}
                ariaLabel={t('plugins.logs.security.searchPlaceholder')}
                className={styles.securitySearch}
              />
              <div className={styles.logsActions}>
                <Tooltip title={t('plugins.logs.security.refresh')}>
                  <AppIconButton
                    size="sm"
                    aria-label={t('plugins.logs.security.refresh')}
                    disabled={securityBusy}
                    onClick={() => void handleRefreshSecurity()}
                    icon={(
                      <RefreshCw
                        size={14}
                        className={securityBusy ? styles.spin : undefined}
                        aria-hidden="true"
                      />
                    )}
                  />
                </Tooltip>
                <Tooltip title={t('plugins.logs.security.copy')}>
                  <AppIconButton
                    size="sm"
                    aria-label={t('plugins.logs.security.copy')}
                    disabled={securityLogs.length === 0}
                    onClick={() => void handleCopySecurityLogs()}
                    icon={<Copy size={14} aria-hidden="true" />}
                  />
                </Tooltip>
              </div>
            </div>

            <div
              className={styles.securityList}
              role="table"
              aria-label={t('plugins.logs.tabs.security')}
            >
              <div className={styles.securityHeader} role="row">
                <span role="columnheader">{t('plugins.logs.security.columns.time')}</span>
                <span role="columnheader">{t('plugins.logs.security.columns.outcome')}</span>
                <span role="columnheader">{t('plugins.logs.security.columns.event')}</span>
                <span role="columnheader">{t('plugins.logs.security.columns.clientIp')}</span>
                <span role="columnheader">{t('plugins.logs.security.columns.subject')}</span>
              </div>
              {!securityLoaded ? (
                <div className={styles.loading}>
                  <Loader2 size={16} className={styles.spin} aria-hidden="true" />
                  <span>{t('common.loading')}</span>
                </div>
              ) : securityLogs.length === 0 ? (
                <div className={styles.logsEmpty}>
                  {securityCategory === 'all' && !securitySearch
                    ? t('plugins.logs.security.empty')
                    : t('plugins.logs.security.emptyFiltered')}
                </div>
              ) : (
                securityLogs.map(renderSecurityRow)
              )}
            </div>
          </div>
        )}
      </div>

      <div className={styles.footer}>
        <Activity size={13} aria-hidden="true" />
        <span>
          {viewTab === 'runtime'
            ? t('plugins.logs.autoRefreshHint')
            : t('plugins.logs.security.autoRefreshHint')}
        </span>
      </div>
    </div>
  );
};

export default PluginLogsView;
