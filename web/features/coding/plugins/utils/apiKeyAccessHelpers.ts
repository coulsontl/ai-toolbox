/**
 * Pure helpers for API key expiry, model allowlists and IP ban durations.
 *
 * Zero React / Tauri / alias runtime dependencies so Node tests load directly.
 */

/** Quick expiry presets offered by the API key editor. */
export type ApiKeyExpiryPreset = 'never' | '1d' | '7d' | '30d' | '90d' | 'custom';

const DAY_MS = 24 * 60 * 60 * 1000;
const EXPIRING_SOON_WINDOW_MS = DAY_MS;

const EXPIRY_PRESET_DAYS: Record<Exclude<ApiKeyExpiryPreset, 'never' | 'custom'>, number> = {
  '1d': 1,
  '7d': 7,
  '30d': 30,
  '90d': 90,
};

const pad2 = (value: number): string => String(value).padStart(2, '0');

const parseIsoTimestamp = (iso: string | null | undefined): number | null => {
  const value = iso?.trim();
  if (!value) {
    return null;
  }
  const timestamp = Date.parse(value);
  return Number.isFinite(timestamp) ? timestamp : null;
};

/**
 * Compute a UTC RFC3339 expiry string `days` in the future for a preset.
 * `'never'` and `'custom'` return an empty string; callers handle them directly.
 */
export const computeExpiryIsoFromPreset = (
  preset: ApiKeyExpiryPreset,
  nowMs: number = Date.now(),
): string => {
  if (preset === 'never' || preset === 'custom') {
    return '';
  }
  const base = Number.isFinite(nowMs) ? nowMs : Date.now();
  return new Date(base + EXPIRY_PRESET_DAYS[preset] * DAY_MS).toISOString();
};

/** Local `YYYY-MM-DDTHH:mm` value ready for `<input type="datetime-local">`. */
export const formatIsoToLocalDateTimeInput = (iso: string | null | undefined): string => {
  const timestamp = parseIsoTimestamp(iso);
  if (timestamp === null) {
    return '';
  }
  const date = new Date(timestamp);
  return `${date.getFullYear()}-${pad2(date.getMonth() + 1)}-${pad2(date.getDate())}`
    + `T${pad2(date.getHours())}:${pad2(date.getMinutes())}`;
};

/** Local `YYYY-MM-DD HH:mm` display label for an ISO expiry string. */
export const formatIsoToLocalDisplay = (iso: string | null | undefined): string =>
  formatIsoToLocalDateTimeInput(iso).replace('T', ' ');

const LOCAL_DATETIME_PATTERN = /^(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2})$/;

/** Parse a local `YYYY-MM-DDTHH:mm` input into a UTC RFC3339 ISO string. */
export const parseLocalDateTimeInputToIso = (localValue: string): string => {
  const match = LOCAL_DATETIME_PATTERN.exec(localValue.trim());
  if (!match) {
    return '';
  }
  const year = Number(match[1]);
  const month = Number(match[2]);
  const day = Number(match[3]);
  const hour = Number(match[4]);
  const minute = Number(match[5]);
  const date = new Date(year, month - 1, day, hour, minute, 0, 0);
  if (Number.isNaN(date.getTime())) {
    return '';
  }
  // Reject out-of-range components that `Date` would silently roll over.
  if (
    date.getFullYear() !== year
    || date.getMonth() !== month - 1
    || date.getDate() !== day
    || date.getHours() !== hour
    || date.getMinutes() !== minute
  ) {
    return '';
  }
  return date.toISOString();
};

export type ApiKeyExpiryState = 'never' | 'active' | 'expiring_soon' | 'expired';

export interface ApiKeyExpiryStatus {
  state: ApiKeyExpiryState;
  remainingMs?: number;
  expiresAtMs?: number;
}

/**
 * Classify an API key's expiry. `<= 24h` left is `expiring_soon`; missing or
 * unparsable values count as `never`.
 */
export const getApiKeyExpiryStatus = (
  expiresAt: string | null | undefined,
  nowMs: number = Date.now(),
): ApiKeyExpiryStatus => {
  const expiresAtMs = parseIsoTimestamp(expiresAt);
  if (expiresAtMs === null) {
    return { state: 'never' };
  }
  const base = Number.isFinite(nowMs) ? nowMs : Date.now();
  const remainingMs = expiresAtMs - base;
  if (remainingMs <= 0) {
    return { state: 'expired', remainingMs: 0, expiresAtMs };
  }
  if (remainingMs <= EXPIRING_SOON_WINDOW_MS) {
    return { state: 'expiring_soon', remainingMs, expiresAtMs };
  }
  return { state: 'active', remainingMs, expiresAtMs };
};

/**
 * Trim model rules, drop blanks and de-duplicate case-insensitively while
 * keeping the first-seen spelling and order.
 */
export const normalizeAllowedModels = (models: string[]): string[] => {
  const seen = new Set<string>();
  const normalized: string[] = [];
  for (const raw of Array.isArray(models) ? models : []) {
    const value = typeof raw === 'string' ? raw.trim() : '';
    if (!value) {
      continue;
    }
    const key = value.toLowerCase();
    if (seen.has(key)) {
      continue;
    }
    seen.add(key);
    normalized.push(value);
  }
  return normalized;
};

/** Merge enabled route ids with channel model lists into one de-duplicated set. */
export const deriveApiKeyModelOptions = (
  routeModelIds: string[],
  channelModelLists: string[][],
): string[] => normalizeAllowedModels([
  ...(Array.isArray(routeModelIds) ? routeModelIds : []),
  ...(Array.isArray(channelModelLists) ? channelModelLists.flat() : []),
]);

export interface BanRemainingParts {
  hours: number;
  minutes: number;
  seconds: number;
  totalSeconds: number;
}

/** Split remaining ban seconds into display parts (rounded up, never negative). */
export const splitBanRemainingDuration = (remainingSecs: number): BanRemainingParts => {
  const totalSeconds = Number.isFinite(remainingSecs)
    ? Math.max(0, Math.ceil(remainingSecs))
    : 0;
  const hours = Math.floor(totalSeconds / 3600);
  const minutes = Math.floor((totalSeconds % 3600) / 60);
  const seconds = totalSeconds % 60;
  return { hours, minutes, seconds, totalSeconds };
};

export type BanDurationTranslate = (
  key: string,
  options?: Record<string, unknown>,
) => string;

/**
 * Localized remaining ban duration (`3h 20m` / `59m 30s` / `42s`).
 * `null`/`undefined` represent a permanent ban.
 */
export const formatBanRemainingDuration = (
  remainingSecs: number | null | undefined,
  t?: BanDurationTranslate,
): string => {
  if (remainingSecs === null || remainingSecs === undefined) {
    return t ? t('plugins.apiKeys.ipBans.permanent') : 'Permanent';
  }
  const { hours, minutes, seconds, totalSeconds } = splitBanRemainingDuration(remainingSecs);
  if (totalSeconds <= 0) {
    return t ? t('plugins.apiKeys.ipBans.expired') : 'Expired';
  }
  if (hours > 0) {
    return t
      ? t('plugins.apiKeys.ipBans.durationHoursMinutes', { hours, minutes })
      : `${hours}h ${minutes}m`;
  }
  if (minutes > 0) {
    return t
      ? t('plugins.apiKeys.ipBans.durationMinutesSeconds', { minutes, seconds })
      : `${minutes}m ${seconds}s`;
  }
  return t
    ? t('plugins.apiKeys.ipBans.durationSeconds', { seconds })
    : `${seconds}s`;
};

// ---- manual IP bans & brute-force range validation -------------------------

/** UI options for manual IP ban duration in minutes; `0` means permanent. */
export const MANUAL_BAN_DURATION_OPTIONS = [15, 60, 360, 1440, 10080, 0] as const;

export type ManualBanDurationMinutes = (typeof MANUAL_BAN_DURATION_OPTIONS)[number];

/** Default manual IP ban duration option (1 hour). */
export const DEFAULT_MANUAL_BAN_DURATION_MINUTES: ManualBanDurationMinutes = 60;

export const isManualBanDurationOption = (
  value: number,
): value is ManualBanDurationMinutes =>
  (MANUAL_BAN_DURATION_OPTIONS as readonly number[]).includes(value);

/** Convert a duration option (`0` = permanent) into the RPC payload (`null` = permanent). */
export const manualBanDurationToPayload = (minutes: number): number | null =>
  minutes === 0 ? null : minutes;

export type ManualBanIpValidationError = 'required' | 'invalid';

const IPV4_OCTET_PATTERN = /^(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)$/;
const IPV6_GROUP_PATTERN = /^[0-9a-fA-F]{1,4}$/;

export const isValidIpv4 = (value: string): boolean => {
  const parts = value.split('.');
  return parts.length === 4 && parts.every((part) => IPV4_OCTET_PATTERN.test(part));
};

const countIpv6PartGroups = (part: string): number | null => {
  if (!part) {
    return 0;
  }
  const segments = part.split(':');
  let groupCount = 0;
  for (let index = 0; index < segments.length; index += 1) {
    const segment = segments[index];
    if (!segment) {
      return null;
    }
    if (segment.includes('.')) {
      if (index !== segments.length - 1 || !isValidIpv4(segment)) {
        return null;
      }
      groupCount += 2;
    } else if (IPV6_GROUP_PATTERN.test(segment)) {
      groupCount += 1;
    } else {
      return null;
    }
  }
  return groupCount;
};

/** Validate an IPv6 literal, including compressed and IPv4-embedded forms. */
export const isValidIpv6 = (value: string): boolean => {
  if (!value.includes(':')) {
    return false;
  }
  const doubleColonIndex = value.indexOf('::');
  if (doubleColonIndex >= 0) {
    // Reject a second `::` (including runs like `:::`).
    if (doubleColonIndex !== value.lastIndexOf('::')) {
      return false;
    }
    const headGroups = countIpv6PartGroups(value.slice(0, doubleColonIndex));
    const tailGroups = countIpv6PartGroups(value.slice(doubleColonIndex + 2));
    if (headGroups === null || tailGroups === null) {
      return false;
    }
    return headGroups + tailGroups < 8;
  }
  return countIpv6PartGroups(value) === 8;
};

export const isValidIpAddress = (raw: string): boolean => {
  const value = raw.trim();
  return isValidIpv4(value) || isValidIpv6(value);
};

/** Client-side guard before submitting a manual IP ban. */
export const validateManualBanIp = (raw: string): ManualBanIpValidationError | null => {
  const value = raw.trim();
  if (!value) {
    return 'required';
  }
  return isValidIpAddress(value) ? null : 'invalid';
};

export const parseIntegerInput = (raw: string): number | null => {
  const trimmed = raw.trim();
  if (!/^\d+$/.test(trimmed)) {
    return null;
  }
  const value = Number(trimmed);
  return Number.isSafeInteger(value) ? value : null;
};

export const isValidIntegerInRange = (
  value: number | null | undefined,
  min: number,
  max: number,
): value is number =>
  typeof value === 'number'
  && Number.isInteger(value)
  && value >= min
  && value <= max;

export const parseIntegerInRange = (
  raw: string,
  min: number,
  max: number,
): number | null => {
  const value = parseIntegerInput(raw);
  return isValidIntegerInRange(value, min, max) ? value : null;
};

/** Backend validation ranges shared by both ban policy editors. */
export const PANEL_LOGIN_BAN_LIMITS = {
  failureThreshold: { min: 1, max: 100 },
  baseBanMinutes: { min: 1, max: 1440 },
} as const;

export const GATEWAY_BAN_LIMITS = {
  threshold: { min: 1, max: 10000 },
  windowSecs: { min: 10, max: 86400 },
  banMinutes: { min: 1, max: 43200 },
} as const;

/** Local `YYYY-MM-DD HH:mm` text from Unix seconds (ban timestamps). */
export const formatUnixSecondsToLocalDateTime = (unixSeconds: number): string => {
  if (!Number.isFinite(unixSeconds) || unixSeconds <= 0) {
    return '';
  }
  const date = new Date(unixSeconds * 1000);
  if (Number.isNaN(date.getTime())) {
    return '';
  }
  return `${date.getFullYear()}-${pad2(date.getMonth() + 1)}-${pad2(date.getDate())} `
    + `${pad2(date.getHours())}:${pad2(date.getMinutes())}`;
};
