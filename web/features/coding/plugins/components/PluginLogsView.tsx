import React from 'react';
import { App, Tooltip } from '@/ui';
import {
  Activity,
  ChevronDown,
  ChevronUp,
  Copy,
  Info,
  Loader2,
  RefreshCw,
  Trash2,
  TriangleAlert,
} from 'lucide-react';
import { useTranslation } from 'react-i18next';
import { SegmentedTabs } from '@/components/common/SegmentedTabs';
import { AppIconButton } from '@/components/common/AppButton';
import { AppSearchInput } from '@/components/common/AppInput';
import {
  ResizableGridHeaderCell,
  useResizableColumns,
} from '@/components/common/TableColumnResize';
import { copyTextToClipboard } from '@/services/clipboardApi';
import {
  clearPluginRuntimeLogs,
  clearPluginToolCallLogs,
  getPluginRuntimeLogs,
  getPluginToolCallLogs,
  listSecurityAuditLogs,
  type PluginRuntimeLogEntry,
  type PluginToolCallLogEntry,
  type SecurityAuditCategory,
  type SecurityAuditRecord,
} from '@/services';
import { formatPluginError, redactPluginLog } from '../utils/pluginFormatters';
import {
  formatSecurityAuditCopyLine,
  formatSecurityAuditTime,
  getSecurityAuditEventLabelKey,
  getSecurityAuditOutcomeLabelKey,
  getSecurityAuditOutcomeTone,
  parseSecurityAuditDetailEntries,
  shouldCollapseSecurityAuditSubject,
} from '../utils/securityAuditHelpers';
import {
  RUNTIME_LOG_TABLE_COLUMN_SPECS,
  SECURITY_AUDIT_TABLE_COLUMN_SPECS,
  TOOL_CALL_TABLE_COLUMN_SPECS,
  buildRuntimeLogTableGridLayout,
  buildSecurityAuditTableGridLayout,
  buildToolCallTableGridLayout,
  countLogLines,
  filterToolCallLogs,
  formatLogClockTime,
  formatToolCallCopyLine,
  formatToolCallDuration,
  getToolCallOutcomeLabelKey,
  getToolCallOutcomeTone,
  sanitizeToolCallLogEntry,
  shouldCollapseRuntimeLogMessage,
  shouldCollapseToolCallDetails,
  type RuntimeLogColumnKey,
  type SecurityAuditColumnKey,
  type ToolCallColumnKey,
  type ToolCallOutcomeFilter,
} from '../utils/pluginLogsHelpers';
import styles from './PluginLogsView.module.less';

type LogFilter = 'all' | 'info' | 'warn' | 'error';
type ViewTab = 'runtime' | 'tools' | 'security';

interface PluginLogsViewProps {
  active: boolean;
  refreshKey: number;
}

const LOG_LIMIT = 300;
const POLL_INTERVAL_MS = 5000;
const TOOL_CALL_LOG_LIMIT = 500;
const SECURITY_AUDIT_LIMIT = 500;
const SECURITY_POLL_INTERVAL_MS = 15000;
const SECURITY_SEARCH_DEBOUNCE_MS = 200;
const TOOL_SEARCH_DEBOUNCE_MS = 200;
const RUNTIME_LOG_COLUMN_WIDTHS_STORAGE_KEY = 'ai-toolbox:plugin-logs:runtime:column-widths';
const TOOL_CALL_COLUMN_WIDTHS_STORAGE_KEY = 'ai-toolbox:plugin-logs:tools:column-widths';
const SECURITY_AUDIT_COLUMN_WIDTHS_STORAGE_KEY = 'ai-toolbox:plugin-logs:security:column-widths';
const SECURITY_CATEGORIES: SecurityAuditCategory[] = [
  'all',
  'panel',
  'access',
  'keys_gateway',
  'system',
];

const redactLogEntries = (entries: PluginRuntimeLogEntry[]): PluginRuntimeLogEntry[] =>
  entries.map((entry) => ({ ...entry, message: redactPluginLog(entry.message) }));

const toggleExpandedKey = <K extends string | number>(
  setter: React.Dispatch<React.SetStateAction<Record<K, boolean>>>,
  key: K,
) => {
  setter((current) => {
    const next = { ...current };
    if (next[key]) {
      delete next[key];
    } else {
      next[key] = true;
    }
    return next;
  });
};

const PluginLogsView: React.FC<PluginLogsViewProps> = ({ active, refreshKey }) => {
  const { t, i18n } = useTranslation();
  const { message, modal } = App.useApp();

  const [viewTab, setViewTab] = React.useState<ViewTab>('runtime');
  const [logs, setLogs] = React.useState<PluginRuntimeLogEntry[]>([]);
  const [loading, setLoading] = React.useState(true);
  const [logsBusy, setLogsBusy] = React.useState(false);
  const [logFilter, setLogFilter] = React.useState<LogFilter>('all');
  const [error, setError] = React.useState<string | null>(null);
  const [expandedLogSeqs, setExpandedLogSeqs] = React.useState<Record<number, boolean>>({});

  const [toolLogs, setToolLogs] = React.useState<PluginToolCallLogEntry[]>([]);
  const [toolLogsLoaded, setToolLogsLoaded] = React.useState(false);
  const [toolLogsBusy, setToolLogsBusy] = React.useState(false);
  const [toolLogsError, setToolLogsError] = React.useState<string | null>(null);
  const [toolOutcomeFilter, setToolOutcomeFilter] = React.useState<ToolCallOutcomeFilter>('all');
  const [toolSearchInput, setToolSearchInput] = React.useState('');
  const [toolSearch, setToolSearch] = React.useState('');
  const [expandedToolIds, setExpandedToolIds] = React.useState<Record<string, boolean>>({});
  const toolRequestSeqRef = React.useRef(0);

  const [securityLogs, setSecurityLogs] = React.useState<SecurityAuditRecord[]>([]);
  const [securityLoaded, setSecurityLoaded] = React.useState(false);
  const [securityBusy, setSecurityBusy] = React.useState(false);
  const [securityError, setSecurityError] = React.useState<string | null>(null);
  const [securityCategory, setSecurityCategory] = React.useState<SecurityAuditCategory>('all');
  const [securitySearchInput, setSecuritySearchInput] = React.useState('');
  const [securitySearch, setSecuritySearch] = React.useState('');
  const [expandedSecurityIds, setExpandedSecurityIds] = React.useState<Record<number, boolean>>({});
  const securityRequestSeqRef = React.useRef(0);

  const {
    columnWidths: runtimeColumnWidths,
    resizingKey: resizingRuntimeColumn,
    startResize: startRuntimeResize,
    resetColumnWidth: resetRuntimeColumnWidth,
  } = useResizableColumns<RuntimeLogColumnKey>({
    storageKey: RUNTIME_LOG_COLUMN_WIDTHS_STORAGE_KEY,
    specs: RUNTIME_LOG_TABLE_COLUMN_SPECS,
  });
  const {
    columnWidths: toolColumnWidths,
    resizingKey: resizingToolColumn,
    startResize: startToolResize,
    resetColumnWidth: resetToolColumnWidth,
  } = useResizableColumns<ToolCallColumnKey>({
    storageKey: TOOL_CALL_COLUMN_WIDTHS_STORAGE_KEY,
    specs: TOOL_CALL_TABLE_COLUMN_SPECS,
  });
  const {
    columnWidths: securityColumnWidths,
    resizingKey: resizingSecurityColumn,
    startResize: startSecurityResize,
    resetColumnWidth: resetSecurityColumnWidth,
  } = useResizableColumns<SecurityAuditColumnKey>({
    storageKey: SECURITY_AUDIT_COLUMN_WIDTHS_STORAGE_KEY,
    specs: SECURITY_AUDIT_TABLE_COLUMN_SPECS,
  });

  const runtimeGridStyle = React.useMemo<React.CSSProperties>(() => {
    const layout = buildRuntimeLogTableGridLayout(runtimeColumnWidths);
    return { gridTemplateColumns: layout.gridTemplateColumns, minWidth: layout.minWidth };
  }, [runtimeColumnWidths]);
  const toolGridStyle = React.useMemo<React.CSSProperties>(() => {
    const layout = buildToolCallTableGridLayout(toolColumnWidths);
    return { gridTemplateColumns: layout.gridTemplateColumns, minWidth: layout.minWidth };
  }, [toolColumnWidths]);
  const securityGridStyle = React.useMemo<React.CSSProperties>(() => {
    const layout = buildSecurityAuditTableGridLayout(securityColumnWidths);
    return { gridTemplateColumns: layout.gridTemplateColumns, minWidth: layout.minWidth };
  }, [securityColumnWidths]);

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

  React.useEffect(() => {
    const timer = window.setTimeout(() => {
      setToolSearch(toolSearchInput.trim());
    }, TOOL_SEARCH_DEBOUNCE_MS);
    return () => window.clearTimeout(timer);
  }, [toolSearchInput]);

  const loadToolLogs = React.useCallback(
    async (options?: { silent?: boolean; manual?: boolean }) => {
      const requestSeq = ++toolRequestSeqRef.current;
      if (options?.manual) {
        setToolLogsBusy(true);
      }
      try {
        const entries = await getPluginToolCallLogs(TOOL_CALL_LOG_LIMIT);
        if (requestSeq !== toolRequestSeqRef.current) {
          return;
        }
        setToolLogs(entries.map(sanitizeToolCallLogEntry));
        setToolLogsError(null);
      } catch (loadError) {
        if (requestSeq !== toolRequestSeqRef.current) {
          return;
        }
        if (!options?.silent) {
          setToolLogsError(
            t('plugins.logs.tools.loadFailed', { error: formatPluginError(loadError) }),
          );
        }
      } finally {
        if (requestSeq === toolRequestSeqRef.current) {
          setToolLogsLoaded(true);
        }
        if (options?.manual) {
          setToolLogsBusy(false);
        }
      }
    },
    [t],
  );

  // Tool call records are stored locally per tool; load on entering the tab,
  // on refresh keys and while the page is active and visible.
  React.useEffect(() => {
    if (!active || viewTab !== 'tools') {
      return;
    }
    void loadToolLogs();
  }, [active, viewTab, loadToolLogs, refreshKey]);

  React.useEffect(() => {
    if (!active || viewTab !== 'tools') {
      return undefined;
    }
    const timer = window.setInterval(() => {
      if (document.visibilityState === 'hidden') {
        return;
      }
      void loadToolLogs({ silent: true });
    }, POLL_INTERVAL_MS);
    return () => window.clearInterval(timer);
  }, [active, viewTab, loadToolLogs]);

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
          setExpandedLogSeqs({});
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

  const filteredToolLogs = React.useMemo(
    () => filterToolCallLogs(toolLogs, toolOutcomeFilter, toolSearch),
    [toolLogs, toolOutcomeFilter, toolSearch],
  );

  const handleCopyLogs = async () => {
    const text = filteredLogs
      .map((entry) => (
        `[${formatLogClockTime(entry.at, i18n.language)}] [${entry.level}] [${entry.source}] ${entry.message}`
      ))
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

  const handleRefreshToolLogs = async () => {
    await loadToolLogs({ manual: true });
  };

  const handleClearToolLogs = () => {
    modal.confirm({
      title: t('plugins.logs.tools.clearConfirmTitle'),
      content: t('plugins.logs.tools.clearConfirmContent'),
      okText: t('common.clear'),
      cancelText: t('common.cancel'),
      okButtonProps: { danger: true },
      onOk: async () => {
        try {
          await clearPluginToolCallLogs();
          setToolLogs([]);
          setExpandedToolIds({});
          message.success(t('plugins.logs.tools.cleared'));
        } catch (clearError) {
          message.error(formatPluginError(clearError));
        }
      },
    });
  };

  const handleCopyToolLogs = async () => {
    const text = filteredToolLogs
      .map((entry) => formatToolCallCopyLine(
        entry,
        formatLogClockTime(entry.at, i18n.language),
      ))
      .join('\n');
    try {
      await copyTextToClipboard(text);
      message.success(t('plugins.logs.tools.copied'));
    } catch (copyError) {
      message.error(
        t('plugins.logs.tools.copyFailed', { error: formatPluginError(copyError) }),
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

  const resolveToolOutcomeLabel = (outcome: string): string => {
    const labelKey = getToolCallOutcomeLabelKey(outcome);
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
    { value: 'tools', label: t('plugins.logs.tabs.tools') },
    { value: 'security', label: t('plugins.logs.tabs.security') },
  ];

  const renderRuntimeRow = (entry: PluginRuntimeLogEntry) => {
    const collapsible = shouldCollapseRuntimeLogMessage(entry.message);
    const expanded = Boolean(expandedLogSeqs[entry.seq]);
    const lineCount = countLogLines(entry.message);
    const time = formatLogClockTime(entry.at, i18n.language);
    return (
      <div key={entry.seq} className={styles.logRow} style={runtimeGridStyle} role="row">
        <span className={styles.logTime} role="cell" title={entry.at || undefined}>
          {time || '-'}
        </span>
        <span className={`${styles.logLevel} ${logLevelClass(entry.level)}`} role="cell">
          {entry.level}
        </span>
        <span className={styles.logSource} role="cell" title={entry.source}>
          {entry.source || '-'}
        </span>
        <div className={styles.logMessageCell} role="cell">
          {collapsible && expanded ? (
            <pre className={styles.logCodeBlock}>{entry.message}</pre>
          ) : (
            <span
              className={`${styles.logMessage} ${
                collapsible ? styles.logMessageCollapsed : ''
              }`}
            >
              {entry.message}
            </span>
          )}
          {collapsible ? (
            <button
              type="button"
              className={styles.expandButton}
              aria-expanded={expanded}
              onClick={() => toggleExpandedKey(setExpandedLogSeqs, entry.seq)}
            >
              {expanded ? (
                <ChevronUp size={12} aria-hidden="true" />
              ) : (
                <ChevronDown size={12} aria-hidden="true" />
              )}
              <span>
                {expanded
                  ? t('plugins.logs.collapse')
                  : t('plugins.logs.expandLines', { count: lineCount })}
              </span>
            </button>
          ) : null}
        </div>
      </div>
    );
  };

  const renderToolRow = (entry: PluginToolCallLogEntry) => {
    const success = getToolCallOutcomeTone(entry.outcome) === 'success';
    const keyLabel = entry.apiKeyName?.trim() || entry.apiKeyId?.trim() || '';
    const callerAgent = entry.callerAgent?.trim() || '';
    const summary = entry.summary?.trim() || '';
    const errorMessage = entry.errorMessage?.trim() || '';
    const collapsible = shouldCollapseToolCallDetails(summary, errorMessage);
    const expanded = Boolean(expandedToolIds[entry.id]);
    const time = formatLogClockTime(entry.at, i18n.language);
    return (
      <div key={entry.id} className={styles.logRow} style={toolGridStyle} role="row">
        <span className={styles.logTime} role="cell" title={entry.at || undefined}>
          {time || '-'}
        </span>
        <span className={styles.outcomeCell} role="cell">
          <span
            className={`${styles.outcomeBadge} ${
              success ? styles.outcomeSuccess : styles.outcomeError
            }`}
            title={entry.outcome || undefined}
          >
            {resolveToolOutcomeLabel(entry.outcome)}
          </span>
        </span>
        <span className={styles.toolName} role="cell" title={entry.toolName}>
          {entry.toolName || '-'}
        </span>
        <span className={styles.toolDuration} role="cell">
          {formatToolCallDuration(entry.durationMs)}
        </span>
        <div className={styles.toolCredentialCell} role="cell">
          {keyLabel ? (
            <span className={styles.toolKeyName} title={keyLabel}>{keyLabel}</span>
          ) : null}
          {callerAgent ? (
            <span className={styles.toolCaller} title={callerAgent}>{callerAgent}</span>
          ) : null}
          {!keyLabel && !callerAgent ? <span className={styles.mutedDash}>-</span> : null}
        </div>
        <div className={styles.toolDetailCell} role="cell">
          <div
            className={`${styles.toolDetailBody} ${
              collapsible && !expanded ? styles.toolDetailCollapsed : ''
            }`}
          >
            {summary ? <div className={styles.toolSummary}>{summary}</div> : null}
            {errorMessage ? (
              <div className={styles.toolErrorBlock}>
                <TriangleAlert size={12} aria-hidden="true" className={styles.toolErrorIcon} />
                <span className={styles.toolErrorText}>{errorMessage}</span>
              </div>
            ) : null}
            {!summary && !errorMessage ? <span className={styles.mutedDash}>-</span> : null}
          </div>
          {collapsible ? (
            <button
              type="button"
              className={styles.expandButton}
              aria-expanded={expanded}
              onClick={() => toggleExpandedKey(setExpandedToolIds, entry.id)}
            >
              {expanded ? (
                <ChevronUp size={12} aria-hidden="true" />
              ) : (
                <ChevronDown size={12} aria-hidden="true" />
              )}
              <span>
                {expanded ? t('plugins.logs.collapse') : t('plugins.logs.expand')}
              </span>
            </button>
          ) : null}
        </div>
      </div>
    );
  };

  const renderSecurityRow = (record: SecurityAuditRecord) => {
    const entries = parseSecurityAuditDetailEntries(record.detailJson);
    const outcomeTone = getSecurityAuditOutcomeTone(record.outcome);
    const outcomeClass = outcomeTone === 'success'
      ? styles.outcomeSuccess
      : outcomeTone === 'error'
        ? styles.outcomeError
        : styles.outcomeNeutral;
    const time = formatSecurityAuditTime(record.createdAt);
    const actor = redactPluginLog(record.actor?.trim() ?? '');
    const target = redactPluginLog(record.target?.trim() ?? '');
    const clientIp = record.clientIp?.trim() ?? '';
    const userAgent = redactPluginLog(record.userAgent?.trim() ?? '');
    const collapsible = shouldCollapseSecurityAuditSubject(actor, target, entries);
    const expanded = Boolean(expandedSecurityIds[record.id]);
    const detailSummary = entries.map((entry) => `${entry.key}=${entry.value}`).join(' · ');
    const hoverTitle = [actor, target, detailSummary, userAgent].filter(Boolean).join(' · ')
      || undefined;
    return (
      <div key={record.id} className={styles.logRow} style={securityGridStyle} role="row">
        <span className={styles.securityTime} role="cell">{time || '-'}</span>
        <span className={styles.outcomeCell} role="cell">
          <span
            className={`${styles.outcomeBadge} ${outcomeClass}`}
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
        <div className={styles.securitySubjectCell} role="cell">
          <div
            className={`${styles.subjectBody} ${
              collapsible && !expanded ? styles.subjectBodyCollapsed : ''
            }`}
            title={hoverTitle}
          >
            {actor ? (
              <span className={styles.subjectIdentity}>
                <span className={styles.subjectIdentityLabel}>
                  {t('plugins.logs.security.fields.actor')}
                </span>
                <code className={styles.subjectIdentityValue}>{actor}</code>
              </span>
            ) : null}
            {target ? (
              <span className={styles.subjectIdentity}>
                <span className={styles.subjectIdentityLabel}>
                  {t('plugins.logs.security.fields.target')}
                </span>
                <code className={styles.subjectIdentityValue}>{target}</code>
              </span>
            ) : null}
            {entries.map((entry, index) => (
              <span key={`${entry.key}-${index}`} className={styles.subjectDetailItem}>
                <span className={styles.subjectDetailKey}>{entry.key}</span>
                <span className={styles.subjectDetailSeparator}>:</span>
                <span className={styles.subjectDetailValue}>{entry.value}</span>
              </span>
            ))}
            {!actor && !target && entries.length === 0 ? (
              <span className={styles.mutedDash}>-</span>
            ) : null}
          </div>
          {collapsible ? (
            <button
              type="button"
              className={styles.expandButton}
              aria-expanded={expanded}
              onClick={() => toggleExpandedKey(setExpandedSecurityIds, record.id)}
            >
              {expanded ? (
                <ChevronUp size={12} aria-hidden="true" />
              ) : (
                <ChevronDown size={12} aria-hidden="true" />
              )}
              <span>
                {expanded ? t('plugins.logs.collapse') : t('plugins.logs.expand')}
              </span>
            </button>
          ) : null}
        </div>
      </div>
    );
  };

  return (
    <div className={styles.view}>
      {viewTab === 'runtime' && error ? (
        <div className={styles.errorNotice} role="alert">{error}</div>
      ) : null}
      {viewTab === 'tools' && toolLogsError ? (
        <div className={styles.errorNotice} role="alert">{toolLogsError}</div>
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
              : viewTab === 'tools'
                ? t('plugins.logs.tools.count', { count: filteredToolLogs.length })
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
                  <AppIconButton
                    size="sm"
                    aria-label={t('plugins.logs.refresh')}
                    disabled={logsBusy}
                    onClick={() => void handleRefreshLogs()}
                    icon={(
                      <RefreshCw
                        size={14}
                        className={logsBusy ? styles.spin : undefined}
                        aria-hidden="true"
                      />
                    )}
                  />
                </Tooltip>
                <Tooltip title={t('plugins.logs.copy')}>
                  <AppIconButton
                    size="sm"
                    aria-label={t('plugins.logs.copy')}
                    disabled={filteredLogs.length === 0}
                    onClick={() => void handleCopyLogs()}
                    icon={<Copy size={14} aria-hidden="true" />}
                  />
                </Tooltip>
                <Tooltip title={t('plugins.logs.clear')}>
                  <AppIconButton
                    size="sm"
                    danger
                    aria-label={t('plugins.logs.clear')}
                    disabled={logs.length === 0}
                    onClick={handleClearLogs}
                    icon={<Trash2 size={14} aria-hidden="true" />}
                  />
                </Tooltip>
              </div>
            </div>

            {loading && logs.length === 0 ? (
              <div className={styles.loading}>
                <Loader2 size={16} className={styles.spin} aria-hidden="true" />
                <span>{t('common.loading')}</span>
              </div>
            ) : (
              <div
                className={styles.tableScroll}
                role="table"
                aria-label={t('plugins.logs.tabs.runtime')}
              >
                <div className={styles.tableHeader} style={runtimeGridStyle} role="row">
                  <ResizableGridHeaderCell
                    onResizeStart={(event) => startRuntimeResize('time', event)}
                    onReset={() => resetRuntimeColumnWidth('time')}
                    active={resizingRuntimeColumn === 'time'}
                    gap={8}
                  >
                    {t('plugins.logs.columns.time')}
                  </ResizableGridHeaderCell>
                  <ResizableGridHeaderCell
                    onResizeStart={(event) => startRuntimeResize('level', event)}
                    onReset={() => resetRuntimeColumnWidth('level')}
                    active={resizingRuntimeColumn === 'level'}
                    gap={8}
                  >
                    {t('plugins.logs.columns.level')}
                  </ResizableGridHeaderCell>
                  <ResizableGridHeaderCell
                    onResizeStart={(event) => startRuntimeResize('source', event)}
                    onReset={() => resetRuntimeColumnWidth('source')}
                    active={resizingRuntimeColumn === 'source'}
                    gap={8}
                  >
                    {t('plugins.logs.columns.source')}
                  </ResizableGridHeaderCell>
                  <ResizableGridHeaderCell
                    onResizeStart={(event) => startRuntimeResize('message', event)}
                    onReset={() => resetRuntimeColumnWidth('message')}
                    active={resizingRuntimeColumn === 'message'}
                    placement="edge"
                  >
                    {t('plugins.logs.columns.message')}
                  </ResizableGridHeaderCell>
                </div>
                {filteredLogs.length === 0 ? (
                  <div className={styles.logsEmpty}>{t('plugins.logs.empty')}</div>
                ) : (
                  filteredLogs.map(renderRuntimeRow)
                )}
              </div>
            )}
          </div>
        ) : viewTab === 'tools' ? (
          <div className={styles.logsCard}>
            <div className={styles.logsToolbar}>
              <SegmentedTabs<ToolCallOutcomeFilter>
                value={toolOutcomeFilter}
                ariaLabel={t('plugins.logs.tools.filterAriaLabel')}
                options={[
                  { value: 'all', label: t('plugins.logs.tools.filter.all') },
                  { value: 'success', label: t('plugins.logs.tools.filter.success') },
                  { value: 'error', label: t('plugins.logs.tools.filter.error') },
                ]}
                onChange={setToolOutcomeFilter}
              />
              <AppSearchInput
                value={toolSearchInput}
                onChange={setToolSearchInput}
                placeholder={t('plugins.logs.tools.searchPlaceholder')}
                clearLabel={t('common.clearSearch')}
                ariaLabel={t('plugins.logs.tools.searchPlaceholder')}
                className={styles.searchInput}
              />
              <div className={styles.logsActions}>
                <Tooltip title={t('plugins.logs.tools.refresh')}>
                  <AppIconButton
                    size="sm"
                    aria-label={t('plugins.logs.tools.refresh')}
                    disabled={toolLogsBusy}
                    onClick={() => void handleRefreshToolLogs()}
                    icon={(
                      <RefreshCw
                        size={14}
                        className={toolLogsBusy ? styles.spin : undefined}
                        aria-hidden="true"
                      />
                    )}
                  />
                </Tooltip>
                <Tooltip title={t('plugins.logs.tools.copy')}>
                  <AppIconButton
                    size="sm"
                    aria-label={t('plugins.logs.tools.copy')}
                    disabled={filteredToolLogs.length === 0}
                    onClick={() => void handleCopyToolLogs()}
                    icon={<Copy size={14} aria-hidden="true" />}
                  />
                </Tooltip>
                <Tooltip title={t('plugins.logs.tools.clear')}>
                  <AppIconButton
                    size="sm"
                    danger
                    aria-label={t('plugins.logs.tools.clear')}
                    disabled={toolLogs.length === 0}
                    onClick={handleClearToolLogs}
                    icon={<Trash2 size={14} aria-hidden="true" />}
                  />
                </Tooltip>
              </div>
            </div>
            <div className={styles.memoryHintRow}>
              <Info size={13} aria-hidden="true" className={styles.memoryHintIcon} />
              <span>{t('plugins.logs.tools.memoryHint')}</span>
            </div>

            {!toolLogsLoaded ? (
              <div className={styles.loading}>
                <Loader2 size={16} className={styles.spin} aria-hidden="true" />
                <span>{t('common.loading')}</span>
              </div>
            ) : (
              <div
                className={styles.tableScroll}
                role="table"
                aria-label={t('plugins.logs.tabs.tools')}
              >
                <div className={styles.tableHeader} style={toolGridStyle} role="row">
                  <ResizableGridHeaderCell
                    onResizeStart={(event) => startToolResize('time', event)}
                    onReset={() => resetToolColumnWidth('time')}
                    active={resizingToolColumn === 'time'}
                    gap={8}
                  >
                    {t('plugins.logs.tools.columns.time')}
                  </ResizableGridHeaderCell>
                  <ResizableGridHeaderCell
                    onResizeStart={(event) => startToolResize('outcome', event)}
                    onReset={() => resetToolColumnWidth('outcome')}
                    active={resizingToolColumn === 'outcome'}
                    gap={8}
                  >
                    {t('plugins.logs.tools.columns.outcome')}
                  </ResizableGridHeaderCell>
                  <ResizableGridHeaderCell
                    onResizeStart={(event) => startToolResize('tool', event)}
                    onReset={() => resetToolColumnWidth('tool')}
                    active={resizingToolColumn === 'tool'}
                    gap={8}
                  >
                    {t('plugins.logs.tools.columns.tool')}
                  </ResizableGridHeaderCell>
                  <ResizableGridHeaderCell
                    onResizeStart={(event) => startToolResize('duration', event)}
                    onReset={() => resetToolColumnWidth('duration')}
                    active={resizingToolColumn === 'duration'}
                    gap={8}
                  >
                    {t('plugins.logs.tools.columns.duration')}
                  </ResizableGridHeaderCell>
                  <ResizableGridHeaderCell
                    onResizeStart={(event) => startToolResize('credential', event)}
                    onReset={() => resetToolColumnWidth('credential')}
                    active={resizingToolColumn === 'credential'}
                    gap={8}
                  >
                    {t('plugins.logs.tools.columns.credential')}
                  </ResizableGridHeaderCell>
                  <ResizableGridHeaderCell
                    onResizeStart={(event) => startToolResize('details', event)}
                    onReset={() => resetToolColumnWidth('details')}
                    active={resizingToolColumn === 'details'}
                    placement="edge"
                  >
                    {t('plugins.logs.tools.columns.details')}
                  </ResizableGridHeaderCell>
                </div>
                {filteredToolLogs.length === 0 ? (
                  <div className={styles.logsEmpty}>
                    {toolLogs.length === 0
                      ? t('plugins.logs.tools.empty')
                      : t('plugins.logs.tools.emptyFiltered')}
                  </div>
                ) : (
                  filteredToolLogs.map(renderToolRow)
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
                className={styles.searchInput}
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
              className={styles.tableScroll}
              role="table"
              aria-label={t('plugins.logs.tabs.security')}
            >
              <div className={styles.tableHeader} style={securityGridStyle} role="row">
                <ResizableGridHeaderCell
                  onResizeStart={(event) => startSecurityResize('time', event)}
                  onReset={() => resetSecurityColumnWidth('time')}
                  active={resizingSecurityColumn === 'time'}
                  gap={8}
                >
                  {t('plugins.logs.security.columns.time')}
                </ResizableGridHeaderCell>
                <ResizableGridHeaderCell
                  onResizeStart={(event) => startSecurityResize('outcome', event)}
                  onReset={() => resetSecurityColumnWidth('outcome')}
                  active={resizingSecurityColumn === 'outcome'}
                  gap={8}
                >
                  {t('plugins.logs.security.columns.outcome')}
                </ResizableGridHeaderCell>
                <ResizableGridHeaderCell
                  onResizeStart={(event) => startSecurityResize('event', event)}
                  onReset={() => resetSecurityColumnWidth('event')}
                  active={resizingSecurityColumn === 'event'}
                  gap={8}
                >
                  {t('plugins.logs.security.columns.event')}
                </ResizableGridHeaderCell>
                <ResizableGridHeaderCell
                  onResizeStart={(event) => startSecurityResize('clientIp', event)}
                  onReset={() => resetSecurityColumnWidth('clientIp')}
                  active={resizingSecurityColumn === 'clientIp'}
                  gap={8}
                >
                  {t('plugins.logs.security.columns.clientIp')}
                </ResizableGridHeaderCell>
                <ResizableGridHeaderCell
                  onResizeStart={(event) => startSecurityResize('subject', event)}
                  onReset={() => resetSecurityColumnWidth('subject')}
                  active={resizingSecurityColumn === 'subject'}
                  placement="edge"
                >
                  {t('plugins.logs.security.columns.subject')}
                </ResizableGridHeaderCell>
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
            : viewTab === 'tools'
              ? t('plugins.logs.tools.autoRefreshHint')
              : t('plugins.logs.security.autoRefreshHint')}
        </span>
      </div>
    </div>
  );
};

export default PluginLogsView;
