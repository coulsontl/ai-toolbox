/**
 * Pure helpers for the server-mode panel security section.
 *
 * No React, Tauri or `@/` runtime imports so Node unit tests can load this
 * module directly with type stripping.
 */
import type { PanelIpWhitelistRule } from '../../services/panelSecurityApi';

export const PANEL_ENTRY_MIN_LENGTH = 6;
export const PANEL_ENTRY_MAX_LENGTH = 64;
export const PANEL_ENTRY_PATTERN = /^[A-Za-z0-9_-]{6,64}$/;

/** Paths owned by the server; the entry path must never shadow one of them. */
export const PANEL_ENTRY_RESERVED_PATHS: readonly string[] = [
  'api',
  '_rpc',
  '_plugin',
  'health',
  'web',
  'v1',
  'v1beta',
  'plugin',
  'mcp',
  'agent',
  'anthropic',
  'openai',
  'grok',
  'kimi',
  'gemini',
  'antigravity',
  'workbuddy',
  'codebuddy',
  'claude-desktop',
];

export type PanelEntryValidationError = 'empty' | 'invalid_format' | 'reserved';

const PANEL_ENTRY_ALPHABET =
  'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789_-';

/** Trim and strip leading/trailing slashes from an entry path. */
export const normalizePanelEntryPath = (raw: string): string =>
  raw.trim().replace(/^\/+|\/+$/g, '');

export const validatePanelEntryPath = (raw: string): PanelEntryValidationError | null => {
  const normalized = normalizePanelEntryPath(raw);
  if (!normalized) {
    return 'empty';
  }
  if (PANEL_ENTRY_RESERVED_PATHS.includes(normalized.toLowerCase())) {
    return 'reserved';
  }
  if (!PANEL_ENTRY_PATTERN.test(normalized)) {
    return 'invalid_format';
  }
  return null;
};

/**
 * Cryptographically random entry path. Uses `crypto.getRandomValues` with
 * rejection sampling (the 64-char alphabet divides 256 evenly, so rejection
 * keeps the mapping unbiased if the alphabet ever changes).
 */
export const generateRandomPanelEntryPath = (length = 16): string => {
  const targetLength = Math.min(
    PANEL_ENTRY_MAX_LENGTH,
    Math.max(PANEL_ENTRY_MIN_LENGTH, Math.trunc(length) || 16),
  );
  const alphabetLength = PANEL_ENTRY_ALPHABET.length;
  const rejectionLimit = 256 - (256 % alphabetLength);
  const buffer = new Uint8Array(targetLength * 2);
  let result = '';

  while (result.length < targetLength) {
    globalThis.crypto.getRandomValues(buffer);
    for (const value of buffer) {
      if (value >= rejectionLimit) {
        continue;
      }
      result += PANEL_ENTRY_ALPHABET[value % alphabetLength];
      if (result.length === targetLength) {
        break;
      }
    }
  }
  return result;
};

/** Append a trimmed CIDR rule unless it is empty or already present. */
export const addIpWhitelistRule = (
  rules: readonly PanelIpWhitelistRule[],
  cidr: string,
  remark?: string,
): PanelIpWhitelistRule[] => {
  const normalizedCidr = cidr.trim();
  if (!normalizedCidr) {
    return [...rules];
  }
  const normalizedLower = normalizedCidr.toLowerCase();
  if (rules.some((rule) => rule.cidr.trim().toLowerCase() === normalizedLower)) {
    return [...rules];
  }
  const normalizedRemark = remark?.trim();
  const nextRule: PanelIpWhitelistRule = normalizedRemark
    ? { cidr: normalizedCidr, remark: normalizedRemark }
    : { cidr: normalizedCidr };
  return [...rules, nextRule];
};

export const removeIpWhitelistRule = (
  rules: readonly PanelIpWhitelistRule[],
  cidr: string,
): PanelIpWhitelistRule[] => {
  const target = cidr.trim().toLowerCase();
  return rules.filter((rule) => rule.cidr.trim().toLowerCase() !== target);
};

/** Full dedicated entry URL for the current panel origin, or '' when incomplete. */
export const buildPanelEntryPreviewUrl = (origin: string, entryPath: string): string => {
  const trimmedOrigin = origin.trim().replace(/\/+$/, '');
  const normalizedEntry = normalizePanelEntryPath(entryPath);
  if (!trimmedOrigin || !normalizedEntry) {
    return '';
  }
  return `${trimmedOrigin}/${normalizedEntry}`;
};
