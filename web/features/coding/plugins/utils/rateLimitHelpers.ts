/**
 * Pure helpers behind the channel rate limit UI (plugin providers and custom
 * channels).
 *
 * Everything here is deterministic and dependency-free (type-only `@/`
 * imports) so it can be unit tested without React, Tauri or the Bun host.
 */

import type { TFunction } from 'i18next';
import type {
  ChannelModelRateLimitRule,
  ChannelRateLimitConfig,
  ChannelRateLimitStatus,
  ModelRateLimitStatus,
  RateLimitScope,
  RateLimitWindowMode,
  SubjectRateLimitStatus,
} from '@/services';

/** Request/token dimensions in display order. */
export const RATE_LIMIT_DIMENSION_KEYS = ['rpm', 'rph', 'rpd', 'tpm'] as const;

export type RateLimitDimensionKey = (typeof RATE_LIMIT_DIMENSION_KEYS)[number];

export type RateLimitNumericField =
  | RateLimitDimensionKey
  | 'maxConcurrent'
  | 'queueSize'
  | 'queueTimeoutMs';

/** Editable draft of one per-model rate limit rule. */
export interface ChannelModelRateLimitDraft {
  /** Stable client-side key for React lists (never persisted). */
  id: string;
  /** Models sharing this rule's limits; each model counts independently at runtime. */
  modelIds: string[];
  scope: RateLimitScope;
  windowMode: RateLimitWindowMode;
  rpm: string;
  rph: string;
  rpd: string;
  tpm: string;
  maxConcurrent: string;
  queueSize: string;
  queueTimeoutMs: string;
}

/** Editable draft; every numeric field is kept as a trimmed string. */
export interface ChannelRateLimitDraft {
  scope: RateLimitScope;
  windowMode: RateLimitWindowMode;
  rpm: string;
  rph: string;
  rpd: string;
  tpm: string;
  maxConcurrent: string;
  queueSize: string;
  queueTimeoutMs: string;
  modelRules: ChannelModelRateLimitDraft[];
}

export type RateLimitValidationIssue =
  | { code: 'negative'; field: RateLimitNumericField; ruleIndex?: number }
  | { code: 'invalid_integer'; field: RateLimitNumericField; ruleIndex?: number }
  | { code: 'requires_max_concurrent'; field: 'queueSize' | 'queueTimeoutMs'; ruleIndex?: number }
  | { code: 'model_ids_required'; ruleIndex: number }
  | { code: 'duplicate_model_id'; ruleIndex: number; modelId: string }
  | { code: 'model_rule_limit_required'; ruleIndex: number };

export type RateLimitSeverity = 'none' | 'normal' | 'warning' | 'exhausted';

export interface RateLimitSummaryChipLabels {
  /** Localized label for the concurrency chip; defaults to `并发`. */
  concurrency?: string;
  /**
   * Localized template for the model count chip; `{{count}}` is replaced with
   * the number of distinct models covered by model rules. Defaults to
   * `{{count}} 个模型限流`.
   */
  modelRules?: string;
}

export interface RateLimitSummaryChip {
  key: RateLimitDimensionKey | 'concurrency' | 'modelRules';
  label: string;
  /** Compact text such as `RPM 30` or `RPM 12/30`. */
  text: string;
  current: number | null;
  limit: number;
  resetInSecs: number | null;
  waiting: number | null;
  exhausted: boolean;
  warning: boolean;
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

const DIMENSION_LABELS: Record<RateLimitDimensionKey, string> = {
  rpm: 'RPM',
  rph: 'RPH',
  rpd: 'RPD',
  tpm: 'TPM',
};

const WARNING_RATIO = 0.8;

const DEFAULT_MODEL_RULES_CHIP_TEMPLATE = '{{count}} 个模型限流';

let modelRuleDraftSequence = 0;

function nextModelRuleDraftId(): string {
  modelRuleDraftSequence += 1;
  return `new-model-rule-${modelRuleDraftSequence}`;
}

/** Trim, drop blanks and dedupe model IDs case-insensitively, keeping first-seen order. */
export function normalizeModelIds(
  ids: readonly string[] | null | undefined,
): string[] {
  const normalized: string[] = [];
  const seen = new Set<string>();
  for (const raw of ids ?? []) {
    if (typeof raw !== 'string') {
      continue;
    }
    const trimmed = raw.trim();
    if (!trimmed) {
      continue;
    }
    const key = trimmed.toLowerCase();
    if (seen.has(key)) {
      continue;
    }
    seen.add(key);
    normalized.push(trimmed);
  }
  return normalized;
}

/** Create one blank per-model rule draft (new rules get a fresh stable id). */
export function createEmptyModelRateLimitDraft(
  overrides: Partial<ChannelModelRateLimitDraft> = {},
): ChannelModelRateLimitDraft {
  return {
    id: overrides.id ?? nextModelRuleDraftId(),
    modelIds: [],
    scope: 'channel',
    windowMode: 'fixed',
    rpm: '',
    rph: '',
    rpd: '',
    tpm: '',
    maxConcurrent: '',
    queueSize: '',
    queueTimeoutMs: '',
    ...overrides,
  };
}

export function createEmptyRateLimitDraft(): ChannelRateLimitDraft {
  return {
    scope: 'channel',
    windowMode: 'fixed',
    rpm: '',
    rph: '',
    rpd: '',
    tpm: '',
    maxConcurrent: '',
    queueSize: '',
    queueTimeoutMs: '',
    modelRules: [],
  };
}

function positiveNumberText(value: number | null | undefined): string {
  return typeof value === 'number' && Number.isFinite(value) && value > 0
    ? String(Math.floor(value))
    : '';
}

/** Convert a persisted config (or `null`) into an editable draft. */
export function rateLimitConfigToDraft(
  config: ChannelRateLimitConfig | null | undefined,
): ChannelRateLimitDraft {
  if (!config) {
    return createEmptyRateLimitDraft();
  }
  const modelRules: ChannelModelRateLimitDraft[] = [];
  (config.modelRules ?? []).forEach((rule, index) => {
    if (!rule) {
      return;
    }
    const modelIds = normalizeModelIds(rule.modelIds);
    if (modelIds.length === 0) {
      return;
    }
    modelRules.push({
      id: `saved-model-rule-${index}`,
      modelIds,
      scope: rule.scope === 'per_credential' ? 'per_credential' : 'channel',
      windowMode: rule.windowMode === 'sliding' ? 'sliding' : 'fixed',
      rpm: positiveNumberText(rule.rpm),
      rph: positiveNumberText(rule.rph),
      rpd: positiveNumberText(rule.rpd),
      tpm: positiveNumberText(rule.tpm),
      maxConcurrent: positiveNumberText(rule.maxConcurrent),
      queueSize: positiveNumberText(rule.queueSize),
      queueTimeoutMs: positiveNumberText(rule.queueTimeoutMs),
    });
  });
  return {
    scope: config.scope === 'per_credential' ? 'per_credential' : 'channel',
    windowMode: config.windowMode === 'sliding' ? 'sliding' : 'fixed',
    rpm: positiveNumberText(config.rpm),
    rph: positiveNumberText(config.rph),
    rpd: positiveNumberText(config.rpd),
    tpm: positiveNumberText(config.tpm),
    maxConcurrent: positiveNumberText(config.maxConcurrent),
    queueSize: positiveNumberText(config.queueSize),
    queueTimeoutMs: positiveNumberText(config.queueTimeoutMs),
    modelRules,
  };
}

function parsePositiveInteger(raw: string): number | null {
  const trimmed = raw.trim();
  if (!trimmed || !/^\d+$/.test(trimmed)) {
    return null;
  }
  const value = Number(trimmed);
  if (!Number.isSafeInteger(value) || value <= 0) {
    return null;
  }
  return value;
}

interface RateLimitNumericSource {
  rpm: string;
  rph: string;
  rpd: string;
  tpm: string;
  maxConcurrent: string;
  queueSize: string;
  queueTimeoutMs: string;
}

interface NormalizedLimitFields {
  rpm: number | null;
  rph: number | null;
  rpd: number | null;
  tpm: number | null;
  maxConcurrent: number | null;
  queueSize: number | null;
  queueTimeoutMs: number | null;
  hasLimit: boolean;
}

function normalizeLimitFields(source: RateLimitNumericSource): NormalizedLimitFields {
  const rpm = parsePositiveInteger(source.rpm);
  const rph = parsePositiveInteger(source.rph);
  const rpd = parsePositiveInteger(source.rpd);
  const tpm = parsePositiveInteger(source.tpm);
  const maxConcurrent = parsePositiveInteger(source.maxConcurrent);
  const hasLimit = rpm !== null
    || rph !== null
    || rpd !== null
    || tpm !== null
    || maxConcurrent !== null;
  return {
    rpm,
    rph,
    rpd,
    tpm,
    maxConcurrent,
    queueSize: maxConcurrent !== null ? parsePositiveInteger(source.queueSize) : null,
    queueTimeoutMs: maxConcurrent !== null ? parsePositiveInteger(source.queueTimeoutMs) : null,
    hasLimit,
  };
}

function modelRuleDraftToRule(
  draft: ChannelModelRateLimitDraft,
): ChannelModelRateLimitRule | null {
  const modelIds = normalizeModelIds(draft.modelIds);
  if (modelIds.length === 0) {
    return null;
  }
  const fields = normalizeLimitFields(draft);
  if (!fields.hasLimit) {
    return null;
  }
  return {
    modelIds,
    scope: draft.scope,
    windowMode: draft.windowMode,
    rpm: fields.rpm,
    rph: fields.rph,
    rpd: fields.rpd,
    tpm: fields.tpm,
    maxConcurrent: fields.maxConcurrent,
    queueSize: fields.queueSize,
    queueTimeoutMs: fields.queueTimeoutMs,
  };
}

/**
 * Convert a draft into a persisted config. Zero and blank values collapse to
 * `null`; per-model rules without any model id or any effective limit are
 * dropped. Returns `null` only when neither the channel defaults nor any model
 * rule enables a limit.
 */
export function draftToRateLimitConfig(
  draft: ChannelRateLimitDraft,
): ChannelRateLimitConfig | null {
  const fields = normalizeLimitFields(draft);
  const modelRules: ChannelModelRateLimitRule[] = [];
  for (const rule of draft.modelRules ?? []) {
    const normalized = modelRuleDraftToRule(rule);
    if (normalized) {
      modelRules.push(normalized);
    }
  }
  if (!fields.hasLimit && modelRules.length === 0) {
    return null;
  }

  const config: ChannelRateLimitConfig = {
    scope: draft.scope,
    windowMode: draft.windowMode,
    rpm: fields.rpm,
    rph: fields.rph,
    rpd: fields.rpd,
    tpm: fields.tpm,
    maxConcurrent: fields.maxConcurrent,
    queueSize: fields.queueSize,
    queueTimeoutMs: fields.queueTimeoutMs,
  };
  if (modelRules.length > 0) {
    config.modelRules = modelRules;
  }
  return config;
}

/**
 * Payload for the partial custom-channel update command. Unlike `null`
 * (which serde treats as "omitted, keep stored"), an all-empty object is
 * normalized by the backend to `None` and clears the stored configuration.
 * `modelRules` is always present so clearing model rules takes effect too.
 */
export function draftToRateLimitPayload(
  draft: ChannelRateLimitDraft,
): ChannelRateLimitConfig {
  const config = draftToRateLimitConfig(draft);
  if (config) {
    return { ...config, modelRules: config.modelRules ?? [] };
  }
  return {
    scope: draft.scope,
    windowMode: draft.windowMode,
    rpm: null,
    rph: null,
    rpd: null,
    tpm: null,
    maxConcurrent: null,
    queueSize: null,
    queueTimeoutMs: null,
    modelRules: [],
  };
}

function validateLimitFields(source: RateLimitNumericSource): RateLimitValidationIssue | null {
  for (const field of NUMERIC_FIELDS) {
    const trimmed = source[field].trim();
    if (!trimmed) {
      continue;
    }
    if (/^-\d+$/.test(trimmed)) {
      return { code: 'negative', field };
    }
    if (!/^\d+$/.test(trimmed) || !Number.isSafeInteger(Number(trimmed))) {
      return { code: 'invalid_integer', field };
    }
  }
  const maxConcurrent = parsePositiveInteger(source.maxConcurrent) ?? 0;
  if (maxConcurrent <= 0) {
    if ((parsePositiveInteger(source.queueSize) ?? 0) > 0) {
      return { code: 'requires_max_concurrent', field: 'queueSize' };
    }
    if ((parsePositiveInteger(source.queueTimeoutMs) ?? 0) > 0) {
      return { code: 'requires_max_concurrent', field: 'queueTimeoutMs' };
    }
  }
  return null;
}

function hasEffectiveLimit(source: RateLimitNumericSource): boolean {
  return parsePositiveInteger(source.rpm) !== null
    || parsePositiveInteger(source.rph) !== null
    || parsePositiveInteger(source.rpd) !== null
    || parsePositiveInteger(source.tpm) !== null
    || parsePositiveInteger(source.maxConcurrent) !== null;
}

/**
 * Validate one per-model rule against its siblings (duplicate detection is
 * case-insensitive across rules within the same channel). `ruleIndex` is
 * attached to every returned issue so callers can expand and annotate the
 * offending card; duplicate issues also carry the offending model id.
 */
export function validateModelRateLimitRule(
  draft: ChannelRateLimitDraft,
  ruleIndex: number,
): RateLimitValidationIssue | null {
  const rule = draft.modelRules[ruleIndex];
  if (!rule) {
    return null;
  }
  const modelIds = normalizeModelIds(rule.modelIds);
  if (modelIds.length === 0) {
    return { code: 'model_ids_required', ruleIndex };
  }
  const priorModelIds = new Set<string>();
  for (let index = 0; index < ruleIndex; index += 1) {
    for (const modelId of normalizeModelIds(draft.modelRules[index].modelIds)) {
      priorModelIds.add(modelId.toLowerCase());
    }
  }
  const duplicateModelId = modelIds.find((modelId) => (
    priorModelIds.has(modelId.toLowerCase())
  ));
  if (duplicateModelId) {
    return { code: 'duplicate_model_id', ruleIndex, modelId: duplicateModelId };
  }
  const numericIssue = validateLimitFields(rule);
  if (numericIssue) {
    return { ...numericIssue, ruleIndex };
  }
  if (!hasEffectiveLimit(rule)) {
    return { code: 'model_rule_limit_required', ruleIndex };
  }
  return null;
}

/**
 * Validate the draft; returns the first offending field or `null` when valid.
 * Pass `{ includeModelRules: false }` when the caller does not edit per-model
 * rules (e.g. the custom-channel editor, which preserves stored rules as-is).
 */
export function validateRateLimitDraft(
  draft: ChannelRateLimitDraft,
  options: { includeModelRules?: boolean } = {},
): RateLimitValidationIssue | null {
  const channelIssue = validateLimitFields(draft);
  if (channelIssue) {
    return channelIssue;
  }
  if (options.includeModelRules === false) {
    return null;
  }
  for (let index = 0; index < (draft.modelRules ?? []).length; index += 1) {
    const ruleIssue = validateModelRateLimitRule(draft, index);
    if (ruleIssue) {
      return ruleIssue;
    }
  }
  return null;
}

/** Whether a persisted config enables at least one rate limit. */
export function hasActiveRateLimit(
  config: ChannelRateLimitConfig | null | undefined,
): boolean {
  if (!config) {
    return false;
  }
  return (config.rpm ?? 0) > 0
    || (config.rph ?? 0) > 0
    || (config.rpd ?? 0) > 0
    || (config.tpm ?? 0) > 0
    || (config.maxConcurrent ?? 0) > 0
    || (config.modelRules ?? []).some((rule) => normalizeModelIds(rule.modelIds).length > 0);
}

/**
 * Whether a per-model rule references a model absent from the channel's
 * current model list. Only reports missing when the list is known and
 * non-empty — an empty or not-yet-loaded list never flags existing rules.
 */
export function isModelRuleMissingFromChannel(
  modelId: string,
  availableModels?: Array<{ id: string; apiId?: string }>,
): boolean {
  if (!availableModels || availableModels.length === 0) {
    return false;
  }
  const normalizedModelId = modelId.trim().toLowerCase();
  if (!normalizedModelId) {
    return false;
  }
  return !availableModels.some((model) => (
    model.id.trim().toLowerCase() === normalizedModelId
    || (model.apiId ?? '').trim().toLowerCase() === normalizedModelId
  ));
}

/**
 * Model IDs of a rule that are no longer present in the channel's current
 * model list. Returns `[]` when the available list is empty or not loaded yet
 * so existing rules are never flagged spuriously.
 */
export function findMissingModelIds(
  modelIds: readonly string[] | null | undefined,
  availableModels?: Array<{ id: string; apiId?: string }>,
): string[] {
  if (!availableModels || availableModels.length === 0) {
    return [];
  }
  return normalizeModelIds(modelIds).filter((modelId) => (
    isModelRuleMissingFromChannel(modelId, availableModels)
  ));
}

function formatValidationFieldLabel(t: TFunction, field: RateLimitNumericField): string {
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

/** Localized inline error for a validation issue. */
export function formatRateLimitValidationError(
  t: TFunction,
  issue: RateLimitValidationIssue | null | undefined,
): string | null {
  if (!issue) {
    return null;
  }
  if (issue.code === 'model_ids_required') {
    return t('plugins.accounts.rateLimit.errors.modelIdsRequired');
  }
  if (issue.code === 'duplicate_model_id') {
    return t('plugins.accounts.rateLimit.errors.duplicateModelId', {
      modelId: issue.modelId,
    });
  }
  if (issue.code === 'model_rule_limit_required') {
    return t('plugins.accounts.rateLimit.errors.modelRuleLimitRequired');
  }
  if (issue.code === 'requires_max_concurrent') {
    return issue.field === 'queueTimeoutMs'
      ? t('plugins.accounts.rateLimit.errors.queueTimeoutRequiresConcurrency')
      : t('plugins.accounts.rateLimit.errors.queueSizeRequiresConcurrency');
  }
  const fieldLabel = formatValidationFieldLabel(t, issue.field);
  return issue.code === 'negative'
    ? t('plugins.accounts.rateLimit.errors.negative', { field: fieldLabel })
    : t('plugins.accounts.rateLimit.errors.invalidInteger', { field: fieldLabel });
}

/** Format a reset countdown such as `42s`, `18m 12s` or `3h 20m`. */
export function formatResetCountdown(
  secs: number | null | undefined,
  _locale?: string,
): string {
  if (secs == null || !Number.isFinite(secs) || secs <= 0) {
    return '';
  }
  const totalSeconds = Math.floor(secs);
  if (totalSeconds < 60) {
    return `${totalSeconds}s`;
  }
  const totalMinutes = Math.floor(totalSeconds / 60);
  const seconds = totalSeconds % 60;
  if (totalMinutes < 60) {
    return seconds > 0 ? `${totalMinutes}m ${seconds}s` : `${totalMinutes}m`;
  }
  const totalHours = Math.floor(totalMinutes / 60);
  const minutes = totalMinutes % 60;
  if (totalHours < 24) {
    return minutes > 0 ? `${totalHours}h ${minutes}m` : `${totalHours}h`;
  }
  const days = Math.floor(totalHours / 24);
  const hours = totalHours % 24;
  return hours > 0 ? `${days}d ${hours}h` : `${days}d`;
}

/** Build compact chips for one subject (or config-only when `subject` is null). */
export function formatSubjectRateLimitChips(
  config: ChannelRateLimitConfig | null | undefined,
  subject: SubjectRateLimitStatus | null | undefined,
  labels?: RateLimitSummaryChipLabels,
): RateLimitSummaryChip[] {
  if (!config || !hasActiveRateLimit(config)) {
    return [];
  }
  const chips: RateLimitSummaryChip[] = [];
  for (const key of RATE_LIMIT_DIMENSION_KEYS) {
    const configuredLimit = config[key] ?? 0;
    if (configuredLimit <= 0) {
      continue;
    }
    const dimension = subject?.[key] ?? null;
    const limit = dimension && dimension.limit > 0 ? dimension.limit : configuredLimit;
    const current = dimension ? dimension.current : null;
    const exhausted = Boolean(dimension?.exhausted);
    const warning = !exhausted
      && current !== null
      && limit > 0
      && current / limit >= WARNING_RATIO;
    const label = DIMENSION_LABELS[key];
    chips.push({
      key,
      label,
      text: current !== null ? `${label} ${current}/${limit}` : `${label} ${configuredLimit}`,
      current,
      limit,
      resetInSecs: dimension?.resetInSecs ?? null,
      waiting: null,
      exhausted,
      warning,
    });
  }
  const configuredConcurrency = config.maxConcurrent ?? 0;
  if (configuredConcurrency > 0) {
    const concurrency = subject?.concurrency ?? null;
    const label = labels?.concurrency ?? '并发';
    if (concurrency) {
      const limit = concurrency.maxConcurrent > 0
        ? concurrency.maxConcurrent
        : configuredConcurrency;
      const exhausted = Boolean(concurrency.exhausted);
      const warning = !exhausted
        && limit > 0
        && concurrency.inFlight / limit >= WARNING_RATIO;
      chips.push({
        key: 'concurrency',
        label,
        text: `${label} ${concurrency.inFlight}/${limit}`,
        current: concurrency.inFlight,
        limit,
        resetInSecs: null,
        waiting: concurrency.waiting,
        exhausted,
        warning,
      });
    } else {
      chips.push({
        key: 'concurrency',
        label,
        text: `${label} ${configuredConcurrency}`,
        current: null,
        limit: configuredConcurrency,
        resetInSecs: null,
        waiting: null,
        exhausted: false,
        warning: false,
      });
    }
  }
  return chips;
}

/**
 * Compact chips for one per-model rule. Uses the model's live `overall`
 * counters when present, otherwise falls back to the configured limits.
 */
export function formatModelRuleSummaryChips(
  rule: ChannelModelRateLimitRule | null | undefined,
  modelStatus?: ModelRateLimitStatus | null,
  labels?: RateLimitSummaryChipLabels,
): RateLimitSummaryChip[] {
  if (!rule) {
    return [];
  }
  const subject = modelStatus?.overall ?? null;
  return formatSubjectRateLimitChips(rule, subject, labels);
}

function collectStatusSubjects(
  overall: SubjectRateLimitStatus | null | undefined,
  subjects: SubjectRateLimitStatus[] | null | undefined,
): SubjectRateLimitStatus[] {
  const collected: SubjectRateLimitStatus[] = [];
  if (overall) {
    collected.push(overall);
  }
  collected.push(...(subjects ?? []));
  return collected;
}

function evaluateStatusSubjects(
  subjects: SubjectRateLimitStatus[],
): 'normal' | 'warning' | 'exhausted' {
  let warning = false;
  for (const subject of subjects) {
    if (subject.exhausted) {
      return 'exhausted';
    }
    for (const key of RATE_LIMIT_DIMENSION_KEYS) {
      const dimension = subject[key];
      if (!dimension) {
        continue;
      }
      if (dimension.exhausted) {
        return 'exhausted';
      }
      if (dimension.limit > 0 && dimension.current / dimension.limit >= WARNING_RATIO) {
        warning = true;
      }
    }
    const concurrency = subject.concurrency;
    if (concurrency) {
      if (concurrency.exhausted) {
        return 'exhausted';
      }
      if (
        concurrency.maxConcurrent > 0
        && concurrency.inFlight / concurrency.maxConcurrent >= WARNING_RATIO
      ) {
        warning = true;
      }
    }
  }
  return warning ? 'warning' : 'normal';
}

/**
 * Compact summary chips for a channel row. Uses live `overall` counters when
 * the status carries them (channel scope), otherwise shows configured limits.
 * Appends one count chip whenever per-model rules are configured, counting the
 * distinct models they cover so it matches the per-model live usage entries.
 */
export function formatRateLimitSummaryChips(
  config: ChannelRateLimitConfig | null | undefined,
  status?: ChannelRateLimitStatus | null,
  labels?: RateLimitSummaryChipLabels,
): RateLimitSummaryChip[] {
  const effectiveConfig = config ?? status?.config ?? null;
  const overall = status?.overall ?? null;
  const chips = formatSubjectRateLimitChips(effectiveConfig, overall, labels);

  const configuredModelIds = new Set<string>();
  for (const rule of effectiveConfig?.modelRules ?? []) {
    for (const modelId of normalizeModelIds(rule.modelIds)) {
      configuredModelIds.add(modelId.toLowerCase());
    }
  }
  const configModelCount = configuredModelIds.size;
  const statusModelCount = status?.models?.length ?? 0;
  const totalModelRules = configModelCount > 0 ? configModelCount : statusModelCount;
  if (totalModelRules > 0) {
    const template = labels?.modelRules ?? DEFAULT_MODEL_RULES_CHIP_TEMPLATE;
    const text = template.replace('{{count}}', String(totalModelRules));
    let modelWarning = false;
    for (const model of status?.models ?? []) {
      if (model.exhausted) {
        modelWarning = true;
        break;
      }
      const severity = evaluateStatusSubjects(
        collectStatusSubjects(model.overall, model.subjects),
      );
      if (severity !== 'normal') {
        modelWarning = true;
        break;
      }
    }
    chips.push({
      key: 'modelRules',
      label: text,
      text,
      current: null,
      limit: totalModelRules,
      resetInSecs: null,
      waiting: null,
      exhausted: false,
      warning: modelWarning,
    });
  }
  return chips;
}

/**
 * Severity of a live status snapshot used to tint badges and chips. A whole
 * channel that is exhausted reports `exhausted`; when only some per-model rules
 * are exhausted (and the channel itself is not) it reports `warning` so the UI
 * can distinguish partial model pressure from a fully limited channel.
 */
export function getRateLimitSeverity(
  status: ChannelRateLimitStatus | null | undefined,
): RateLimitSeverity {
  if (!status) {
    return 'none';
  }
  const models = status.models ?? [];
  const configActive = status.config ? hasActiveRateLimit(status.config) : false;
  if (!configActive && models.length === 0) {
    return 'none';
  }

  const channelSeverity = evaluateStatusSubjects(
    collectStatusSubjects(status.overall, status.subjects),
  );
  if (status.exhausted || channelSeverity === 'exhausted') {
    return 'exhausted';
  }

  let modelExhausted = false;
  let modelWarning = false;
  for (const model of models) {
    const severity = evaluateStatusSubjects(
      collectStatusSubjects(model.overall, model.subjects),
    );
    if (model.exhausted || severity === 'exhausted') {
      modelExhausted = true;
    } else if (severity === 'warning') {
      modelWarning = true;
    }
  }
  if (modelExhausted || channelSeverity === 'warning' || modelWarning) {
    return 'warning';
  }
  return 'normal';
}
