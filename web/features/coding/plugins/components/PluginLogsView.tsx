import React from 'react';
import { App, Tooltip } from 'antd';
import {
  Activity,
  Copy,
  Loader2,
  RefreshCw,
  Trash2,
} from 'lucide-react';
import { useTranslation } from 'react-i18next';
import { copyTextToClipboard } from '@/services/clipboardApi';
import {
  clearPluginRuntimeLogs,
  getPluginRuntimeLogs,
  type PluginRuntimeLogEntry,
} from '@/services';
import { formatPluginError, redactPluginLog } from '../utils/pluginFormatters';
import styles from './PluginLogsView.module.less';

type LogFilter = 'all' | 'info' | 'warn' | 'error';

interface PluginLogsViewProps {
  active: boolean;
  refreshKey: number;
}

const LOG_LIMIT = 300;
const POLL_INTERVAL_MS = 5000;

const redactLogEntries = (entries: PluginRuntimeLogEntry[]): PluginRuntimeLogEntry[] =>
  entries.map((entry) => ({ ...entry, message: redactPluginLog(entry.message) }));

const PluginLogsView: React.FC<PluginLogsViewProps> = ({ active, refreshKey }) => {
  const { t, i18n } = useTranslation();
  const { message, modal } = App.useApp();

  const [logs, setLogs] = React.useState<PluginRuntimeLogEntry[]>([]);
  const [loading, setLoading] = React.useState(true);
  const [logsBusy, setLogsBusy] = React.useState(false);
  const [logFilter, setLogFilter] = React.useState<LogFilter>('all');
  const [error, setError] = React.useState<string | null>(null);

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

  if (loading && logs.length === 0) {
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

      <div className={styles.section}>
        <div className={styles.sectionHeader}>
          <h3>{t('plugins.logs.title')}</h3>
          <span className={styles.sectionHint}>
            {t('plugins.logs.count', { count: filteredLogs.length })}
          </span>
          <span className={styles.sectionHint}>
            {t('plugins.logs.redactedHint')}
          </span>
        </div>

        <div className={styles.logsCard}>
          <div className={styles.logsToolbar}>
            <div className={styles.segmented}>
              {(['all', 'info', 'warn', 'error'] as LogFilter[]).map((key) => (
                <button
                  key={key}
                  type="button"
                  className={`${styles.segmentButton} ${logFilter === key ? styles.segmentButtonActive : ''}`}
                  onClick={() => setLogFilter(key)}
                >
                  {logFilterLabels[key]}
                </button>
              ))}
            </div>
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
        </div>
      </div>

      <div className={styles.footer}>
        <Activity size={13} aria-hidden="true" />
        <span>{t('plugins.logs.autoRefreshHint')}</span>
      </div>
    </div>
  );
};

export default PluginLogsView;
