import type {
  GatewayPrivacyAction,
  GatewayPrivacyCustomRule,
  GatewayPrivacyModelSettings,
  GatewayPrivacyRules,
  GatewayPrivacySettings,
} from '@/services/gatewayPrivacyApi';

export interface GatewayPrivacyPolicyDraft {
  rules: GatewayPrivacyRules;
  actions: Record<string, GatewayPrivacyAction>;
  words: string[];
  words_any_case: boolean;
  words_whole: boolean;
  keep_key_shape: boolean;
  notify_masked: boolean;
  model: GatewayPrivacyModelSettings;
  model_scores: Record<string, number>;
  route_to: string | null;
  /** Per-category switches for plugin privacy rule packs. Optional for older
   * tests that build a draft literal directly; settings-derived drafts always
   * populate it. */
  plugin_rule_categories?: Record<string, boolean>;
}

const RULE_KINDS = new Set<GatewayPrivacyCustomRule['kind']>(['literal', 'regex', 'prefix']);
const MAX_VALUE_KIND_BYTES = 64;
const encoder = new TextEncoder();

/** Built-in kinds are only listed while their source rule is enabled. */
const KIND_SOURCES: Array<{ kind: string; builtins: string[] }> = [
  { kind: 'API_KEY', builtins: ['credentials'] },
  { kind: 'TOKEN', builtins: ['credentials'] },
  { kind: 'PRIVATE_KEY', builtins: ['private_keys'] },
  { kind: 'PASSWORD', builtins: ['passwords'] },
  { kind: 'SECRET', builtins: ['connection_strings'] },
  { kind: 'EMAIL', builtins: ['email'] },
  { kind: 'IP', builtins: ['ip'] },
  { kind: 'PHONE', builtins: ['phone'] },
  { kind: 'ID_CARD', builtins: ['id_card'] },
  { kind: 'BANK_CARD', builtins: ['bank_card'] },
  { kind: 'SSN', builtins: ['ssn'] },
  { kind: 'PASSPORT', builtins: ['passport'] },
  { kind: 'IBAN', builtins: ['iban'] },
  { kind: 'BIRTHDAY', builtins: ['birthday'] },
  { kind: 'MAC', builtins: ['mac'] },
  { kind: 'SERIAL', builtins: ['serial'] },
  { kind: 'USERNAME', builtins: ['username'] },
  { kind: 'HOSTNAME', builtins: ['hostname'] },
  { kind: 'BUCKET', builtins: ['bucket'] },
];

const BUILTIN_KINDS = new Set<string>([
  ...KIND_SOURCES.map((source) => source.kind),
  'TERM',
]);

export function privacyPolicyDraftFromSettings(
  settings: GatewayPrivacySettings,
): GatewayPrivacyPolicyDraft {
  return {
    rules: {
      builtins: [...settings.rules.builtins],
      custom: settings.rules.custom.map((rule) => ({ ...rule })),
      allowlist: [...settings.rules.allowlist],
    },
    actions: { ...settings.actions },
    words: [...settings.words],
    words_any_case: settings.words_any_case,
    words_whole: settings.words_whole,
    keep_key_shape: settings.keep_key_shape,
    notify_masked: settings.notify_masked,
    model: { ...settings.model },
    model_scores: { ...settings.model_scores },
    route_to: settings.route_to ?? null,
    plugin_rule_categories: { ...(settings.plugin_rule_categories ?? {}) },
  };
}

/**
 * Mirrors the backend normalization for custom-rule categories: trim, ASCII
 * uppercase, fold spaces/dots/hyphens into underscores and drop everything
 * else. An empty result falls back to CUSTOM.
 */
export function normalizePrivacyValueKind(raw: string): string {
  let kind = '';
  const upper = raw.trim().replace(/[a-z]/g, (character) => character.toUpperCase());
  for (const character of upper) {
    if (character === ' ' || character === '.' || character === '-') {
      kind += '_';
    } else if (/[A-Z0-9_]/.test(character)) {
      kind += character;
    }
  }
  const trimmed = kind.replace(/^_+|_+$/g, '');
  return trimmed.length > 0 ? trimmed : 'CUSTOM';
}

export function utf8ByteLength(value: string): number {
  return encoder.encode(value).length;
}

/**
 * Kinds shown in the action section: enabled built-in rules, the word list,
 * enabled custom rules, plus any custom kind that already has a saved action so
 * it can be reset even after its rule is disabled.
 */
export function availablePrivacyKinds(draft: GatewayPrivacyPolicyDraft): string[] {
  const kinds: string[] = [];
  const seen = new Set<string>();
  const add = (raw: string) => {
    const kind = normalizePrivacyValueKind(raw);
    if (seen.has(kind)) return;
    seen.add(kind);
    kinds.push(kind);
  };

  for (const source of KIND_SOURCES) {
    if (source.builtins.some((id) => draft.rules.builtins.includes(id))) add(source.kind);
  }
  if (draft.words.length > 0) add('TERM');
  for (const rule of draft.rules.custom) {
    if (rule.enabled) add(rule.value_kind);
  }
  for (const kind of Object.keys(draft.actions)) {
    if (!BUILTIN_KINDS.has(normalizePrivacyValueKind(kind))) add(kind);
  }
  return kinds;
}

/** One word per line, commas also separate; trim, drop empties and dedupe. */
export function parsePrivacyWordImport(raw: string): string[] {
  const words: string[] = [];
  const seen = new Set<string>();
  for (const part of raw.split(/[\r\n,]+/)) {
    const word = part.trim();
    if (word.length === 0 || seen.has(word)) continue;
    seen.add(word);
    words.push(word);
  }
  return words;
}

export function mergePrivacyWords(existing: string[], imported: string[]): string[] {
  const merged = [...existing];
  const seen = new Set(existing);
  for (const word of imported) {
    if (seen.has(word)) continue;
    seen.add(word);
    merged.push(word);
  }
  return merged;
}

/** One exact value per line; empty lines are dropped and spaces preserved. */
export function parseAllowlistImport(raw: string): string[] {
  return raw.split(/\r?\n/).filter((value) => value.length > 0);
}

export function mergeAllowlist(existing: string[], imported: string[]): string[] {
  const merged = [...existing];
  const seen = new Set(existing);
  for (const value of imported) {
    if (seen.has(value)) continue;
    seen.add(value);
    merged.push(value);
  }
  return merged;
}

export function customRulesToJson(rules: GatewayPrivacyCustomRule[]): string {
  return JSON.stringify(rules.map((rule) => ({
    id: rule.id,
    name: rule.name,
    enabled: rule.enabled,
    kind: rule.kind,
    pattern: rule.pattern,
    value_kind: rule.value_kind,
    priority: rule.priority,
  })), null, 2);
}

export type CustomRuleImportFailure =
  | { reason: 'invalidJson'; message: string }
  | { reason: 'notArray' }
  | {
    reason: 'notObject' | 'id' | 'name' | 'enabled' | 'kind' | 'pattern' | 'value_kind' | 'priority';
    index: number;
  };

export type CustomRuleImportResult =
  | { ok: true; rules: GatewayPrivacyCustomRule[] }
  | { ok: false; failure: CustomRuleImportFailure };

function importFailure(
  reason: Exclude<CustomRuleImportFailure, { reason: 'invalidJson' | 'notArray' }>['reason'],
  index: number,
): CustomRuleImportResult {
  return { ok: false, failure: { reason, index } };
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

/**
 * Parses an exported rule array. Every entry is validated before anything is
 * returned, so a failed import can leave the current draft untouched.
 */
export function parseCustomRulesJson(raw: string): CustomRuleImportResult {
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch (error) {
    const message = error instanceof Error ? error.message : String(error);
    return { ok: false, failure: { reason: 'invalidJson', message } };
  }
  if (!Array.isArray(parsed)) {
    return { ok: false, failure: { reason: 'notArray' } };
  }

  const rules: GatewayPrivacyCustomRule[] = [];
  for (let index = 0; index < parsed.length; index += 1) {
    const item = parsed[index];
    if (!isRecord(item)) return importFailure('notObject', index);

    const { id, name, enabled, kind, pattern, priority } = item;
    if (typeof id !== 'string' || id.trim().length === 0) return importFailure('id', index);
    if (typeof name !== 'string' || name.trim().length === 0) return importFailure('name', index);
    if (enabled !== undefined && typeof enabled !== 'boolean') return importFailure('enabled', index);
    if (typeof kind !== 'string' || !RULE_KINDS.has(kind as GatewayPrivacyCustomRule['kind'])) {
      return importFailure('kind', index);
    }
    if (typeof pattern !== 'string' || pattern.trim().length === 0) {
      return importFailure('pattern', index);
    }

    const rawValueKind = item.value_kind;
    if (rawValueKind !== undefined && typeof rawValueKind !== 'string') {
      return importFailure('value_kind', index);
    }
    const valueKind = normalizePrivacyValueKind(rawValueKind ?? 'CUSTOM');
    if (utf8ByteLength(valueKind) > MAX_VALUE_KIND_BYTES) {
      return importFailure('value_kind', index);
    }

    if (
      typeof priority !== 'number'
      || !Number.isInteger(priority)
      || priority < -1000
      || priority > 1000
    ) {
      return importFailure('priority', index);
    }

    rules.push({
      id,
      name,
      enabled: enabled ?? true,
      kind: kind as GatewayPrivacyCustomRule['kind'],
      pattern,
      priority,
      value_kind: valueKind,
    });
  }

  return { ok: true, rules };
}
