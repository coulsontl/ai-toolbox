/**
 * Pure helpers for the diagnostic logs view (`PluginLogsView`).
 *
 * Zero React / Tauri runtime dependencies (type-only service imports and the
 * pure redactor from `pluginFormatters`), so column layouts, tool-call log
 * filtering, duration formatting, copy-line generation and collapse thresholds
 * stay directly unit-testable under Node.
 */

import type { PluginToolCallLogEntry } from '@/services/pluginsApi';
import {
  buildColumnWidthSpecs,
  buildResizableGridLayout,
  type ColumnWidthsMap,
  type ResizableGridColumnDef,
} from '../../../../components/common/TableColumnResize/columnWidths';
import { redactPluginLog } from './pluginFormatters';

// ---- resizable grid table layouts -----------------------------------------

export type RuntimeLogColumnKey = 'time' | 'level' | 'source' | 'message';

export const RUNTIME_LOG_TABLE_COLUMN_DEFS: readonly ResizableGridColumnDef<RuntimeLogColumnKey>[] = [
  { key: 'time', track: 'minmax(80px, 0.6fr)', minWidth: 64, defaultMinWidth: 80 },
  { key: 'level', track: 'minmax(52px, 0.4fr)', minWidth: 44, defaultMinWidth: 52 },
  { key: 'source', track: 'minmax(96px, 0.9fr)', minWidth: 64, defaultMinWidth: 96 },
  { key: 'message', track: 'minmax(260px, 3fr)', minWidth: 140, defaultMinWidth: 260 },
];

export const RUNTIME_LOG_TABLE_COLUMN_SPECS = buildColumnWidthSpecs(
  RUNTIME_LOG_TABLE_COLUMN_DEFS,
);

export const buildRuntimeLogTableGridLayout = (
  columnWidths: ColumnWidthsMap<RuntimeLogColumnKey> = {},
): { gridTemplateColumns: string; minWidth: number } => buildResizableGridLayout({
  columns: RUNTIME_LOG_TABLE_COLUMN_DEFS,
  widths: columnWidths,
  gap: 8,
  horizontalPadding: 24,
});

export type ToolCallColumnKey =
  | 'time'
  | 'outcome'
  | 'tool'
  | 'duration'
  | 'credential'
  | 'details';

export const TOOL_CALL_TABLE_COLUMN_DEFS: readonly ResizableGridColumnDef<ToolCallColumnKey>[] = [
  { key: 'time', track: 'minmax(80px, 0.55fr)', minWidth: 64, defaultMinWidth: 80 },
  { key: 'outcome', track: 'minmax(60px, 0.45fr)', minWidth: 48, defaultMinWidth: 60 },
  { key: 'tool', track: 'minmax(140px, 1.1fr)', minWidth: 72, defaultMinWidth: 140 },
  { key: 'duration', track: 'minmax(70px, 0.55fr)', minWidth: 56, defaultMinWidth: 70 },
  { key: 'credential', track: 'minmax(150px, 1.1fr)', minWidth: 84, defaultMinWidth: 150 },
  { key: 'details', track: 'minmax(260px, 2.6fr)', minWidth: 140, defaultMinWidth: 260 },
];

export const TOOL_CALL_TABLE_COLUMN_SPECS = buildColumnWidthSpecs(
  TOOL_CALL_TABLE_COLUMN_DEFS,
);

export const buildToolCallTableGridLayout = (
  columnWidths: ColumnWidthsMap<ToolCallColumnKey> = {},
): { gridTemplateColumns: string; minWidth: number } => buildResizableGridLayout({
  columns: TOOL_CALL_TABLE_COLUMN_DEFS,
  widths: columnWidths,
  gap: 8,
  horizontalPadding: 24,
});

export type SecurityAuditColumnKey = 'time' | 'outcome' | 'event' | 'clientIp' | 'subject';

export const SECURITY_AUDIT_TABLE_COLUMN_DEFS: readonly ResizableGridColumnDef<SecurityAuditColumnKey>[] = [
  { key: 'time', track: 'minmax(140px, 0.9fr)', minWidth: 132, defaultMinWidth: 140 },
  { key: 'outcome', track: 'minmax(64px, 0.5fr)', minWidth: 48, defaultMinWidth: 64 },
  { key: 'event', track: 'minmax(120px, 1fr)', minWidth: 76, defaultMinWidth: 120 },
  { key: 'clientIp', track: 'minmax(104px, 0.8fr)', minWidth: 76, defaultMinWidth: 104 },
  { key: 'subject', track: 'minmax(280px, 3fr)', minWidth: 160, defaultMinWidth: 280 },
];

export const SECURITY_AUDIT_TABLE_COLUMN_SPECS = buildColumnWidthSpecs(
  SECURITY_AUDIT_TABLE_COLUMN_DEFS,
);

export const buildSecurityAuditTableGridLayout = (
  columnWidths: ColumnWidthsMap<SecurityAuditColumnKey> = {},
): { gridTemplateColumns: string; minWidth: number } => buildResizableGridLayout({
  columns: SECURITY_AUDIT_TABLE_COLUMN_DEFS,
  widths: columnWidths,
  gap: 8,
  horizontalPadding: 24,
});

// ---- shared log time formatting --------------------------------------------

/** Local `HH:mm:ss` clock label for a runtime / tool-call log timestamp. */
export const formatLogClockTime = (
  at: string | null | undefined,
  locale?: string,
): string => {
  const value = at?.trim();
  if (!value) {
    return '';
  }
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) {
    return '';
  }
  try {
    return date.toLocaleTimeString(locale, { hour12: false });
  } catch {
    return date.toLocaleTimeString(undefined, { hour12: false });
  }
};

// ---- runtime log collapse helpers ------------------------------------------

export const RUNTIME_LOG_COLLAPSE_MAX_LINES = 4;
export const RUNTIME_LOG_COLLAPSE_MAX_CHARS = 320;

/** Number of lines in a log message (`\r\n`, `\r` and `\n` all break lines). */
export const countLogLines = (message: string): number => {
  if (!message) {
    return 0;
  }
  return message.split(/\r\n|\r|\n/).length;
};

/**
 * Multi-line or very long runtime log messages start collapsed; short single
 * messages render inline without a toggle.
 */
export const shouldCollapseRuntimeLogMessage = (
  message: string,
  maxLines: number = RUNTIME_LOG_COLLAPSE_MAX_LINES,
  maxChars: number = RUNTIME_LOG_COLLAPSE_MAX_CHARS,
): boolean => countLogLines(message) > maxLines || message.length > maxChars;

// ---- tool call log helpers -------------------------------------------------

export type ToolCallOutcomeFilter = 'all' | 'success' | 'error';

export const TOOL_CALL_OUTCOME_LABEL_KEYS: Record<string, string> = {
  success: 'plugins.logs.tools.outcomes.success',
  error: 'plugins.logs.tools.outcomes.error',
};

/** Tool calls succeed only on an explicit `success` outcome; everything else is an error. */
export const isToolCallSuccess = (outcome: string | null | undefined): boolean =>
  (outcome ?? '').trim().toLowerCase() === 'success';

export const getToolCallOutcomeTone = (outcome: string): 'success' | 'error' =>
  isToolCallSuccess(outcome) ? 'success' : 'error';

export const getToolCallOutcomeLabelKey = (outcome: string): string | null =>
  TOOL_CALL_OUTCOME_LABEL_KEYS[(outcome ?? '').trim().toLowerCase()] ?? null;

/** `42 ms` under one second, `1.25 s` from one second up; invalid values read `—`. */
export const formatToolCallDuration = (durationMs: number): string => {
  if (typeof durationMs !== 'number' || !Number.isFinite(durationMs) || durationMs < 0) {
    return '—';
  }
  const roundedMs = Math.round(durationMs);
  if (roundedMs < 1000) {
    return `${roundedMs} ms`;
  }
  return `${(durationMs / 1000).toFixed(2)} s`;
};

const sanitizeOptionalText = (value: string | null | undefined): string | null => {
  const trimmed = value?.trim();
  return trimmed ? redactPluginLog(trimmed) : null;
};

/** Redact tool-call fields again before rendering or copying (defense in depth). */
export const sanitizeToolCallLogEntry = (
  entry: PluginToolCallLogEntry,
): PluginToolCallLogEntry => ({
  ...entry,
  toolName: redactPluginLog((entry.toolName ?? '').trim()),
  apiKeyId: sanitizeOptionalText(entry.apiKeyId),
  apiKeyName: sanitizeOptionalText(entry.apiKeyName),
  callerAgent: sanitizeOptionalText(entry.callerAgent),
  summary: sanitizeOptionalText(entry.summary),
  errorMessage: sanitizeOptionalText(entry.errorMessage),
});

/**
 * Filter tool call rows by outcome and free-text search across the tool name,
 * API key, caller agent, summary and error message (case-insensitive).
 */
export const filterToolCallLogs = (
  entries: readonly PluginToolCallLogEntry[],
  filter: ToolCallOutcomeFilter,
  search: string,
): PluginToolCallLogEntry[] => {
  const query = search.trim().toLowerCase();
  return entries.filter((entry) => {
    if (filter === 'success' && !isToolCallSuccess(entry.outcome)) {
      return false;
    }
    if (filter === 'error' && isToolCallSuccess(entry.outcome)) {
      return false;
    }
    if (!query) {
      return true;
    }
    const haystack = [
      entry.toolName,
      entry.apiKeyName,
      entry.apiKeyId,
      entry.callerAgent,
      entry.summary,
      entry.errorMessage,
    ]
      .filter((part): part is string => typeof part === 'string' && part.length > 0)
      .join('\n')
      .toLowerCase();
    return haystack.includes(query);
  });
};

/** One compact plain-text tool call line for one-click copying (redacted again). */
export const formatToolCallCopyLine = (
  entry: PluginToolCallLogEntry,
  timeLabel?: string,
): string => {
  const time = (timeLabel ?? formatLogClockTime(entry.at)) || '-';
  const toolName = entry.toolName?.trim() || '-';
  const outcome = entry.outcome?.trim() || 'error';
  const keyLabel = entry.apiKeyName?.trim() || entry.apiKeyId?.trim() || '';
  const parts = [
    `[${time}]`,
    `[${outcome}]`,
    toolName,
    formatToolCallDuration(entry.durationMs),
  ];
  if (keyLabel) {
    parts.push(`key=${keyLabel}`);
  }
  if (entry.callerAgent?.trim()) {
    parts.push(`caller=${entry.callerAgent.trim()}`);
  }
  if (entry.summary?.trim()) {
    parts.push(`summary=${entry.summary.trim()}`);
  }
  if (entry.errorMessage?.trim()) {
    parts.push(`error=${entry.errorMessage.trim()}`);
  }
  return redactPluginLog(parts.join(' · '));
};

export const TOOL_CALL_DETAILS_COLLAPSE_MAX_CHARS = 140;

/**
 * Tool call summary + error block start collapsed when they contain a newline
 * or exceed the compact character budget.
 */
export const shouldCollapseToolCallDetails = (
  summary: string | null | undefined,
  errorMessage: string | null | undefined,
  maxChars: number = TOOL_CALL_DETAILS_COLLAPSE_MAX_CHARS,
): boolean => {
  const summaryText = summary ?? '';
  const errorText = errorMessage ?? '';
  if (/[\r\n]/.test(summaryText) || /[\r\n]/.test(errorText)) {
    return true;
  }
  return summaryText.length + errorText.length > maxChars;
};
