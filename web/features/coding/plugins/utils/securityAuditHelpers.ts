/**
 * Pure helpers for the read-only security audit tab in `PluginLogsView`.
 *
 * No React or Tauri runtime dependencies (type-only service imports), so the
 * mapping, redaction and copy-line logic stays directly unit-testable.
 */

import type { SecurityAuditRecord } from '@/services/pluginsApi';
import { redactPluginLog } from './pluginFormatters';

/**
 * Static literal i18n keys for every audit `eventType` the backend records.
 * Unknown values fall back to the raw `eventType` in the UI.
 */
export const SECURITY_AUDIT_EVENT_LABEL_KEYS: Record<string, string> = {
  'panel.setup': 'plugins.logs.security.events.panel.setup',
  'panel.login': 'plugins.logs.security.events.panel.login',
  'panel.login_locked': 'plugins.logs.security.events.panel.loginLocked',
  'panel.logout': 'plugins.logs.security.events.panel.logout',
  'panel.change_password': 'plugins.logs.security.events.panel.changePassword',
  'security.ip_whitelist_updated': 'plugins.logs.security.events.security.ipWhitelistUpdated',
  'security.ip_whitelist_denied': 'plugins.logs.security.events.security.ipWhitelistDenied',
  'security.panel_entry_updated': 'plugins.logs.security.events.security.panelEntryUpdated',
  'security.panel_entry_denied': 'plugins.logs.security.events.security.panelEntryDenied',
  'security.ip_brute_force_banned': 'plugins.logs.security.events.security.ipBruteForceBanned',
  'security.ip_ban_removed': 'plugins.logs.security.events.security.ipBanRemoved',
  'security.ip_ban_policy_updated': 'plugins.logs.security.events.security.ipBanPolicyUpdated',
  'security.ip_manual_banned': 'plugins.logs.security.events.security.ipManualBanned',
  'api_key.create': 'plugins.logs.security.events.apiKey.create',
  'api_key.update': 'plugins.logs.security.events.apiKey.update',
  'api_key.rotate': 'plugins.logs.security.events.apiKey.rotate',
  'api_key.delete': 'plugins.logs.security.events.apiKey.delete',
  'api_key.reveal': 'plugins.logs.security.events.apiKey.reveal',
  'api_key.auth_toggled': 'plugins.logs.security.events.apiKey.authToggled',
  'api_key.network_access_updated': 'plugins.logs.security.events.apiKey.networkAccessUpdated',
  'gateway.root_compat_updated': 'plugins.logs.security.events.gateway.rootCompatUpdated',
  'backup.restore': 'plugins.logs.security.events.backup.restore',
  'plugin.install': 'plugins.logs.security.events.plugin.install',
  'plugin.uninstall': 'plugins.logs.security.events.plugin.uninstall',
  'control_api.approval': 'plugins.logs.security.events.controlApi.approval',
};

/** Static literal i18n keys for known audit outcomes; others render raw. */
export const SECURITY_AUDIT_OUTCOME_LABEL_KEYS: Record<string, string> = {
  success: 'plugins.logs.security.outcomes.success',
  approved: 'plugins.logs.security.outcomes.approved',
  failed: 'plugins.logs.security.outcomes.failed',
  // Backup restore records failed runs as `failure`; keep one localized label.
  failure: 'plugins.logs.security.outcomes.failed',
  denied: 'plugins.logs.security.outcomes.denied',
  locked: 'plugins.logs.security.outcomes.locked',
  timeout: 'plugins.logs.security.outcomes.timeout',
};

export type SecurityAuditOutcomeTone = 'success' | 'error' | 'neutral';

/** Low-saturation badge tone for each known outcome. */
export const SECURITY_AUDIT_OUTCOME_TONE: Record<string, SecurityAuditOutcomeTone> = {
  success: 'success',
  approved: 'success',
  failed: 'error',
  failure: 'error',
  denied: 'error',
  locked: 'error',
  timeout: 'error',
};

export const getSecurityAuditEventLabelKey = (eventType: string): string | null =>
  SECURITY_AUDIT_EVENT_LABEL_KEYS[eventType] ?? null;

export const getSecurityAuditOutcomeLabelKey = (outcome: string): string | null =>
  SECURITY_AUDIT_OUTCOME_LABEL_KEYS[outcome] ?? null;

export const getSecurityAuditOutcomeTone = (outcome: string): SecurityAuditOutcomeTone =>
  SECURITY_AUDIT_OUTCOME_TONE[outcome] ?? 'neutral';

/** Local `YYYY-MM-DD HH:mm:ss` time from a Unix-seconds timestamp. */
export const formatSecurityAuditTime = (createdAt: number): string => {
  if (!Number.isFinite(createdAt) || createdAt <= 0) {
    return '';
  }
  const date = new Date(createdAt * 1000);
  if (Number.isNaN(date.getTime())) {
    return '';
  }
  const pad = (value: number) => String(value).padStart(2, '0');
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())} `
    + `${pad(date.getHours())}:${pad(date.getMinutes())}:${pad(date.getSeconds())}`;
};

const stringifyDetailValue = (value: unknown): string => {
  if (typeof value === 'string') {
    return value.trim();
  }
  if (typeof value === 'number' || typeof value === 'boolean') {
    return String(value);
  }
  if (value === null || value === undefined) {
    return '';
  }
  try {
    return JSON.stringify(value) ?? '';
  } catch {
    return '';
  }
};

/** One redacted key/value pair parsed from a stored `detailJson` object. */
export interface SecurityAuditDetailEntry {
  key: string;
  value: string;
}

/**
 * Parse a stored `detailJson` object into ordered, redacted key/value entries.
 *
 * Parsing failures, non-objects and empty objects return `[]`. Each pair is
 * redacted as `key=value` so the key name still gives the redactor context
 * (for example `password=hunter2` becomes `password=***`).
 */
export const parseSecurityAuditDetailEntries = (
  detailJson: string | null | undefined,
): SecurityAuditDetailEntry[] => {
  if (typeof detailJson !== 'string') {
    return [];
  }
  const trimmed = detailJson.trim();
  if (!trimmed) {
    return [];
  }
  let parsed: unknown;
  try {
    parsed = JSON.parse(trimmed);
  } catch {
    return [];
  }
  if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) {
    return [];
  }
  const entries: SecurityAuditDetailEntry[] = [];
  for (const [key, value] of Object.entries(parsed as Record<string, unknown>)) {
    const text = stringifyDetailValue(value);
    if (!text) {
      continue;
    }
    const redactedPair = redactPluginLog(`${key}=${text}`);
    const prefix = `${key}=`;
    const redactedValue = redactedPair.startsWith(prefix)
      ? redactedPair.slice(prefix.length)
      : redactPluginLog(text);
    entries.push({ key, value: redactedValue });
  }
  return entries;
};

/**
 * Turn a stored `detailJson` object into a compact `key=value · key=value`
 * summary. Parsing failures and empty objects return `''`. The summary is
 * redacted again even though the backend already strips secrets.
 */
export const formatSecurityAuditDetailSummary = (
  detailJson: string | null | undefined,
): string => parseSecurityAuditDetailEntries(detailJson)
  .map((entry) => `${entry.key}=${entry.value}`)
  .join(' · ');

/** Maximum characters shown before the audit subject collapses by default. */
export const SECURITY_AUDIT_SUBJECT_COLLAPSE_MAX_CHARS = 140;

/** Maximum detail entries shown before the audit subject collapses by default. */
export const SECURITY_AUDIT_SUBJECT_COLLAPSE_MAX_ENTRIES = 5;

/**
 * Whether an audit row's subject (actor, target and detail entries) is long
 * enough to start collapsed at roughly three lines. Any embedded newline also
 * triggers collapse so multi-line values never blow up the table row.
 */
export const shouldCollapseSecurityAuditSubject = (
  actor: string | null | undefined,
  target: string | null | undefined,
  entries: readonly SecurityAuditDetailEntry[],
  maxChars: number = SECURITY_AUDIT_SUBJECT_COLLAPSE_MAX_CHARS,
): boolean => {
  const actorText = actor ?? '';
  const targetText = target ?? '';
  if (/[\r\n]/.test(actorText) || /[\r\n]/.test(targetText)) {
    return true;
  }
  if (entries.length > SECURITY_AUDIT_SUBJECT_COLLAPSE_MAX_ENTRIES) {
    return true;
  }
  let totalLength = actorText.length + targetText.length;
  for (const entry of entries) {
    if (/[\r\n]/.test(entry.key) || /[\r\n]/.test(entry.value)) {
      return true;
    }
    totalLength += entry.key.length + entry.value.length + 2;
  }
  return totalLength > maxChars;
};

/** One compact plain-text audit line for one-click copying (redacted again). */
export const formatSecurityAuditCopyLine = (
  record: SecurityAuditRecord,
  eventLabel: string,
  outcomeLabel: string,
): string => {
  const time = formatSecurityAuditTime(record.createdAt) || '-';
  const ip = record.clientIp?.trim() || '-';
  const actor = record.actor?.trim() || '-';
  const target = record.target?.trim() || '-';
  const detail = formatSecurityAuditDetailSummary(record.detailJson);
  const parts = [
    `[${time}]`,
    `[${record.eventType}]`,
    eventLabel || record.eventType,
    `[${outcomeLabel || record.outcome || '-'}]`,
    `ip=${ip}`,
    `actor=${actor}`,
    `target=${target}`,
  ];
  if (detail) {
    parts.push(detail);
  }
  const userAgent = record.userAgent?.trim();
  if (userAgent) {
    parts.push(`ua=${userAgent}`);
  }
  return redactPluginLog(parts.join(' · '));
};
