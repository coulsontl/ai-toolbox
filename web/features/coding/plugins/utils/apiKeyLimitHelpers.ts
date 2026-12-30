/**
 * Pure helpers behind API key rate limits and total quotas.
 *
 * Everything here is deterministic and dependency-free (type-only imports) so
 * it can be unit tested without React, Tauri or the Bun host.
 */

import type { TFunction } from 'i18next';
import type {
  ApiKeyRateLimitConfig,
  ChannelRateLimitConfig,
  RateLimitWindowMode,
} from '@/services/pluginsApi';
import type { RateLimitNumericField } from './rateLimitHelpers';

/** Editable draft; every numeric field is kept as a trimmed string. */
export interface ApiKeyLimitsDraft {
  maxTotalCostUsd: string;
  maxTotalRequests: string;
  windowMode: RateLimitWindowMode;
  rpm: string;
  rph: string;
  rpd: string;
  tpm: string;
  maxConcurrent: string;
  queueSize: string;
  queueTimeoutMs: string;
}

/** Shape shared by an API key row, a create payload and a draft-derived view. */
export interface ApiKeyLimitsSource {
  rateLimit?: ApiKeyRateLimitConfig | null;
  maxTotalCostUsd?: string | null;
  maxTotalRequests?: number | null;
}

/** Payload for creating a key; blank limits collapse to `null`. */
export interface ApiKeyCreateLimitPayload {
  rateLimit: ApiKeyRateLimitConfig | null;
  maxTotalCostUsd: string | null;
  maxTotalRequests: number | null;
}

/**
 * Payload for updating a key. Always explicit so cleared fields overwrite the
 * stored values (`rateLimit` all-null object, cost `""`, requests `0`).
 */
export interface ApiKeyUpdateLimitPayload {
  rateLimit: ApiKeyRateLimitConfig;
  maxTotalCostUsd: string;
  maxTotalRequests: number;
}

export type ApiKeyLimitNumericField = RateLimitNumericField;

export type ApiKeyLimitValidationIssue =
  | { code: 'invalid_max_total_cost' }
  | { code: 'invalid_max_total_requests' }
  | { code: 'negative'; field: RateLimitNumericField }
  | { code: 'invalid_integer'; field: RateLimitNumericField }
  | { code: 'requires_max_concurrent'; field: 'queueSize' | 'queueTimeoutMs' };

export type ApiKeyQuotaSeverity = 'normal' | 'warning' | 'exhausted';

export interface ApiKeyLimitsSummaryLabels {
  /** Localized label for the concurrency chip; defaults to `并发`. */
  concurrency?: string;
  /** Localized template for the request quota chip; defaults to `{{count}} 次`. */
  requests?: string;
}

const NUMERIC_FIELDS: readonly RateLimitNumericField[] = [
  'rpm',
  'rph',
  'rpd',
  'tpm',
  'maxConcurrent',
  'queueSize',
  'queueTimeoutMs',
];

const RATE_LIMIT_CHIP_FIELDS = ['rpm', 'rph', 'rpd', 'tpm'] as const;

const COST_PATTERN = /^\d+(\.\d+)?$/;
const INTEGER_PATTERN = /^\d+$/;
const MAX_COST_DECIMALS = 6;
const WARNING_RATIO = 0.8;
const DEFAULT_CONCURRENCY_LABEL = '并发';
const DEFAULT_REQUESTS_CHIP_TEMPLATE = '{{count}} 次';

function normalizeWindowMode(mode: RateLimitWindowMode | null | undefined): RateLimitWindowMode {
  return mode === 'sliding' ? 'sliding' : 'fixed';
}

function positiveNumberText(value: number | null | undefined): string {
  return typeof value === 'number' && Number.isFinite(value) && value > 0
    ? String(Math.floor(value))
    : '';
}

function positiveNumberOrNull(value: number | null | undefined): number | null {
  return typeof value === 'number' && Number.isFinite(value) && value > 0
    ? Math.floor(value)
    : null;
}

function isPositiveNumber(value: number | null | undefined): value is number {
  return typeof value === 'number' && Number.isFinite(value) && value > 0;
}

function parsePositiveInteger(raw: string): number | null {
  const trimmed = raw.trim();
  if (!trimmed || !INTEGER_PATTERN.test(trimmed)) {
    return null;
  }
  const value = Number(trimmed);
  if (!Number.isSafeInteger(value) || value <= 0) {
    return null;
  }
  return value;
}

function parseSafeNonNegativeInteger(raw: string): number | null {
  const trimmed = raw.trim();
  if (!trimmed || !INTEGER_PATTERN.test(trimmed)) {
    return null;
  }
  const value = Number(trimmed);
  return Number.isSafeInteger(value) ? value : null;
}

/**
 * Parse a persisted/current USD cost string. Used for usage totals too, so it
 * accepts any finite non-negative decimal rather than enforcing the 6-decimal
 * limit that applies to user-entered quota caps.
 */
export function parseApiKeyCostNumber(raw: string | null | undefined): number | null {
  const trimmed = (raw ?? '').trim();
  if (!trimmed || !COST_PATTERN.test(trimmed)) {
    return null;
  }
  const value = Number(trimmed);
  return Number.isFinite(value) ? value : null;
}

function hasValidCostDecimals(trimmed: string): boolean {
  return (trimmed.split('.')[1] ?? '').length <= MAX_COST_DECIMALS;
}

function parseCostLimitNumber(raw: string | null | undefined): number | null {
  const trimmed = (raw ?? '').trim();
  if (!trimmed || !COST_PATTERN.test(trimmed) || !hasValidCostDecimals(trimmed)) {
    return null;
  }
  const value = Number(trimmed);
  return Number.isFinite(value) ? value : null;
}

/** Compact USD limit text such as `$10`, `$10.5` or `$0.000001`. */
export function formatApiKeyCostLimit(raw: string | null | undefined): string {
  const trimmed = (raw ?? '').trim();
  if (!trimmed || parseCostLimitNumber(trimmed) === null) {
    return '$0';
  }
  const [integerPart, fractionPart = ''] = trimmed.split('.');
  const normalizedInteger = integerPart.replace(/^0+(?=\d)/, '');
  const normalizedFraction = fractionPart.replace(/0+$/, '');
  return normalizedFraction
    ? `$${normalizedInteger}.${normalizedFraction}`
    : `$${normalizedInteger}`;
}

export function createEmptyApiKeyLimitsDraft(): ApiKeyLimitsDraft {
  return {
    maxTotalCostUsd: '',
    maxTotalRequests: '',
    windowMode: 'fixed',
    rpm: '',
    rph: '',
    rpd: '',
    tpm: '',
    maxConcurrent: '',
    queueSize: '',
    queueTimeoutMs: '',
  };
}

/** Convert a persisted API key view into an editable limits draft. */
export function apiKeyViewToLimitsDraft(
  item: ApiKeyLimitsSource | null | undefined,
): ApiKeyLimitsDraft {
  const config = item?.rateLimit ?? null;
  const costText = (item?.maxTotalCostUsd ?? '').trim();
  const costNumber = parseCostLimitNumber(costText);
  return {
    maxTotalCostUsd: costNumber !== null && costNumber > 0 ? costText : '',
    maxTotalRequests: positiveNumberText(item?.maxTotalRequests),
    windowMode: normalizeWindowMode(config?.windowMode),
    rpm: positiveNumberText(config?.rpm),
    rph: positiveNumberText(config?.rph),
    rpd: positiveNumberText(config?.rpd),
    tpm: positiveNumberText(config?.tpm),
    maxConcurrent: positiveNumberText(config?.maxConcurrent),
    queueSize: positiveNumberText(config?.queueSize),
    queueTimeoutMs: positiveNumberText(config?.queueTimeoutMs),
  };
}

function buildApiKeyRateLimitConfig(draft: ApiKeyLimitsDraft): ApiKeyRateLimitConfig | null {
  const rpm = parsePositiveInteger(draft.rpm);
  const rph = parsePositiveInteger(draft.rph);
  const rpd = parsePositiveInteger(draft.rpd);
  const tpm = parsePositiveInteger(draft.tpm);
  const maxConcurrent = parsePositiveInteger(draft.maxConcurrent);
  const hasLimit = rpm !== null
    || rph !== null
    || rpd !== null
    || tpm !== null
    || maxConcurrent !== null;
  if (!hasLimit) {
    return null;
  }
  return {
    windowMode: normalizeWindowMode(draft.windowMode),
    rpm,
    rph,
    rpd,
    tpm,
    maxConcurrent,
    queueSize: maxConcurrent !== null ? parsePositiveInteger(draft.queueSize) : null,
    queueTimeoutMs: maxConcurrent !== null
      ? parsePositiveInteger(draft.queueTimeoutMs)
      : null,
  };
}

/**
 * Build create payload fields. Blank / zero / invalid items collapse to `null`
 * so a new key without limits sends no effective restriction.
 */
export function draftToApiKeyCreateLimits(
  draft: ApiKeyLimitsDraft,
): ApiKeyCreateLimitPayload {
  const costValue = parseCostLimitNumber(draft.maxTotalCostUsd);
  const requestsValue = parseSafeNonNegativeInteger(draft.maxTotalRequests);
  return {
    rateLimit: buildApiKeyRateLimitConfig(draft),
    maxTotalCostUsd: costValue !== null && costValue > 0
      ? draft.maxTotalCostUsd.trim()
      : null,
    maxTotalRequests: requestsValue !== null && requestsValue > 0 ? requestsValue : null,
  };
}

/**
 * Build update payload fields. Always returns an explicit all-null `rateLimit`
 * object (when no limiter is set), `""` for cost and `0` for requests so the
 * backend clears previously stored limits instead of treating them as omitted.
 */
export function draftToApiKeyUpdateLimits(
  draft: ApiKeyLimitsDraft,
): ApiKeyUpdateLimitPayload {
  const windowMode = normalizeWindowMode(draft.windowMode);
  const rateLimit = buildApiKeyRateLimitConfig(draft) ?? {
    windowMode,
    rpm: null,
    rph: null,
    rpd: null,
    tpm: null,
    maxConcurrent: null,
    queueSize: null,
    queueTimeoutMs: null,
  };
  const costValue = parseCostLimitNumber(draft.maxTotalCostUsd);
  const requestsValue = parseSafeNonNegativeInteger(draft.maxTotalRequests);
  return {
    rateLimit,
    maxTotalCostUsd: costValue !== null && costValue > 0
      ? draft.maxTotalCostUsd.trim()
      : '',
    maxTotalRequests: requestsValue !== null && requestsValue > 0 ? requestsValue : 0,
  };
}

/** Validate the limits draft; returns the first offending field or `null`. */
export function validateApiKeyLimitsDraft(
  draft: ApiKeyLimitsDraft,
): ApiKeyLimitValidationIssue | null {
  const costTrimmed = draft.maxTotalCostUsd.trim();
  if (costTrimmed) {
    if (!COST_PATTERN.test(costTrimmed) || !hasValidCostDecimals(costTrimmed)) {
      return { code: 'invalid_max_total_cost' };
    }
    const costValue = Number(costTrimmed);
    if (!Number.isFinite(costValue) || costValue < 0) {
      return { code: 'invalid_max_total_cost' };
    }
  }

  const requestsTrimmed = draft.maxTotalRequests.trim();
  if (requestsTrimmed) {
    if (
      !INTEGER_PATTERN.test(requestsTrimmed)
      || !Number.isSafeInteger(Number(requestsTrimmed))
    ) {
      return { code: 'invalid_max_total_requests' };
    }
  }

  for (const field of NUMERIC_FIELDS) {
    const trimmed = draft[field].trim();
    if (!trimmed) {
      continue;
    }
    if (/^-\d+$/.test(trimmed)) {
      return { code: 'negative', field };
    }
    if (!INTEGER_PATTERN.test(trimmed) || !Number.isSafeInteger(Number(trimmed))) {
      return { code: 'invalid_integer', field };
    }
  }

  const maxConcurrent = parsePositiveInteger(draft.maxConcurrent) ?? 0;
  if (maxConcurrent <= 0) {
    if ((parsePositiveInteger(draft.queueSize) ?? 0) > 0) {
      return { code: 'requires_max_concurrent', field: 'queueSize' };
    }
    if ((parsePositiveInteger(draft.queueTimeoutMs) ?? 0) > 0) {
      return { code: 'requires_max_concurrent', field: 'queueTimeoutMs' };
    }
  }
  return null;
}

function formatRateLimitFieldLabel(t: TFunction, field: RateLimitNumericField): string {
  switch (field) {
    case 'rpm':
      return t('plugins.accounts.rateLimit.fields.rpm');
    case 'rph':
      return t('plugins.accounts.rateLimit.fields.rph');
    case 'rpd':
      return t('plugins.accounts.rateLimit.fields.rpd');
    case 'tpm':
      return t('plugins.accounts.rateLimit.fields.tpm');
    case 'maxConcurrent':
      return t('plugins.accounts.rateLimit.fields.maxConcurrent');
    case 'queueSize':
      return t('plugins.accounts.rateLimit.fields.queueSize');
    case 'queueTimeoutMs':
      return t('plugins.accounts.rateLimit.fields.queueTimeoutMs');
    default:
      return field;
  }
}

/** Localized inline error for a limits validation issue. */
export function formatApiKeyLimitValidationError(
  t: TFunction,
  issue: ApiKeyLimitValidationIssue | null | undefined,
): string | null {
  if (!issue) {
    return null;
  }
  if (issue.code === 'invalid_max_total_cost') {
    return t('plugins.apiKeys.limits.errors.invalidCost');
  }
  if (issue.code === 'invalid_max_total_requests') {
    return t('plugins.apiKeys.limits.errors.invalidRequests');
  }
  if (issue.code === 'requires_max_concurrent') {
    return issue.field === 'queueTimeoutMs'
      ? t('plugins.accounts.rateLimit.errors.queueTimeoutRequiresConcurrency')
      : t('plugins.accounts.rateLimit.errors.queueSizeRequiresConcurrency');
  }
  const fieldLabel = formatRateLimitFieldLabel(t, issue.field);
  return issue.code === 'negative'
    ? t('plugins.accounts.rateLimit.errors.negative', { field: fieldLabel })
    : t('plugins.accounts.rateLimit.errors.invalidInteger', { field: fieldLabel });
}

/** Whether a persisted key enables at least one quota or rate limit. */
export function hasActiveApiKeyLimits(
  item: ApiKeyLimitsSource | null | undefined,
): boolean {
  if (!item) {
    return false;
  }
  const costValue = parseCostLimitNumber(item.maxTotalCostUsd);
  if (costValue !== null && costValue > 0) {
    return true;
  }
  if (isPositiveNumber(item.maxTotalRequests)) {
    return true;
  }
  const config = item.rateLimit;
  if (!config) {
    return false;
  }
  return isPositiveNumber(config.rpm)
    || isPositiveNumber(config.rph)
    || isPositiveNumber(config.rpd)
    || isPositiveNumber(config.tpm)
    || isPositiveNumber(config.maxConcurrent);
}

/** Convert a per-key rate limit config to the shared channel config shape. */
export function apiKeyRateLimitToChannelConfig(
  config: ApiKeyRateLimitConfig | null | undefined,
): ChannelRateLimitConfig | null {
  if (!config) {
    return null;
  }
  const rpm = positiveNumberOrNull(config.rpm);
  const rph = positiveNumberOrNull(config.rph);
  const rpd = positiveNumberOrNull(config.rpd);
  const tpm = positiveNumberOrNull(config.tpm);
  const maxConcurrent = positiveNumberOrNull(config.maxConcurrent);
  const hasLimit = rpm !== null
    || rph !== null
    || rpd !== null
    || tpm !== null
    || maxConcurrent !== null;
  if (!hasLimit) {
    return null;
  }
  return {
    scope: 'channel',
    windowMode: normalizeWindowMode(config.windowMode),
    rpm,
    rph,
    rpd,
    tpm,
    maxConcurrent,
    queueSize: maxConcurrent !== null ? positiveNumberOrNull(config.queueSize) : null,
    queueTimeoutMs: maxConcurrent !== null
      ? positiveNumberOrNull(config.queueTimeoutMs)
      : null,
  };
}

/** Compact configured rate-limit chips such as `RPM 30` / `并发 3`. */
export function formatApiKeyRateLimitSummaryChips(
  config: ApiKeyRateLimitConfig | null | undefined,
  labels?: ApiKeyLimitsSummaryLabels,
): string[] {
  if (!config) {
    return [];
  }
  const chips: string[] = [];
  for (const key of RATE_LIMIT_CHIP_FIELDS) {
    const value = config[key];
    if (isPositiveNumber(value)) {
      chips.push(`${key.toUpperCase()} ${Math.floor(value)}`);
    }
  }
  if (isPositiveNumber(config.maxConcurrent)) {
    chips.push(
      `${labels?.concurrency ?? DEFAULT_CONCURRENCY_LABEL} ${Math.floor(config.maxConcurrent)}`,
    );
  }
  return chips;
}

/**
 * Compact summary chips for a key: cost quota, request quota, then configured
 * rate-limit dimensions (e.g. `['$10', '1,000 次', 'RPM 30', '并发 3']`).
 */
export function formatApiKeyLimitsSummaryChips(
  item: ApiKeyLimitsSource | null | undefined,
  labels?: ApiKeyLimitsSummaryLabels,
): string[] {
  if (!item) {
    return [];
  }
  const chips: string[] = [];
  const costValue = parseCostLimitNumber(item.maxTotalCostUsd);
  if (costValue !== null && costValue > 0) {
    chips.push(formatApiKeyCostLimit(item.maxTotalCostUsd));
  }
  if (isPositiveNumber(item.maxTotalRequests)) {
    const requests = Math.floor(item.maxTotalRequests).toLocaleString('en-US');
    const template = labels?.requests ?? DEFAULT_REQUESTS_CHIP_TEMPLATE;
    chips.push(template.replace('{{count}}', requests));
  }
  chips.push(...formatApiKeyRateLimitSummaryChips(item.rateLimit, labels));
  return chips;
}

/** Severity of a quota ratio: >=100% exhausted, >=80% warning, else normal. */
export function getApiKeyQuotaSeverity(
  current: number,
  max: number | null | undefined,
): ApiKeyQuotaSeverity {
  if (max == null || !Number.isFinite(max) || max <= 0) {
    return 'normal';
  }
  if (!Number.isFinite(current)) {
    return 'normal';
  }
  if (current >= max) {
    return 'exhausted';
  }
  if (current / max >= WARNING_RATIO) {
    return 'warning';
  }
  return 'normal';
}
