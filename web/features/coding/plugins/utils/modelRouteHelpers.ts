/**
 * Pure helpers behind the model routing view.
 *
 * The view owns fetching and mutations; everything here is a deterministic
 * transform so the grouping, filtering, preset mapping, protocol and
 * weight-preview rules can be unit tested without React or Tauri.
 */

import type { TFunction } from 'i18next';
import type { PresetModel } from '@/constants/presetModels';
import type {
  ModelPricing,
  ModelRouteModelType,
  ModelRouteTarget,
  PluginModelRouteCard,
  PluginModelRouteResolvedPricing,
  PluginProviderModel,
} from '@/services';

/** Built-in model developer (vendor) a route is grouped under. */
export type ModelRouteDeveloper =
  | 'anthropic'
  | 'openai'
  | 'google'
  | 'deepseek'
  | 'qwen'
  | 'zhipu'
  | 'kimi'
  | 'xai'
  | 'minimax'
  | 'meta'
  | 'mistral'
  | 'step'
  | 'other';

/** Display order shared by the group list, collapse-all and summaries. */
export const MODEL_ROUTE_DEVELOPER_ORDER: readonly ModelRouteDeveloper[] = [
  'anthropic',
  'openai',
  'google',
  'deepseek',
  'qwen',
  'zhipu',
  'kimi',
  'xai',
  'minimax',
  'meta',
  'mistral',
  'step',
  'other',
];

/** English brand token `PluginIcon` matches; labels stay localized in the view. */
export const MODEL_DEVELOPER_BRAND: Readonly<Record<ModelRouteDeveloper, string>> = {
  anthropic: 'Anthropic',
  openai: 'OpenAI',
  google: 'Gemini',
  deepseek: 'DeepSeek',
  qwen: 'Qwen',
  zhipu: 'Zhipu',
  kimi: 'Kimi',
  xai: 'xAI',
  minimax: 'MiniMax',
  meta: 'Meta',
  mistral: 'Mistral',
  step: 'StepFun',
  other: 'Other',
};

export function isBuiltinModelRouteDeveloper(value: string): value is ModelRouteDeveloper {
  return (MODEL_ROUTE_DEVELOPER_ORDER as readonly string[]).includes(value);
}

/** Localized label for a built-in developer; custom names pass through. */
export function modelRouteDeveloperLabel(developer: string, t: TFunction): string {
  if (!isBuiltinModelRouteDeveloper(developer)) {
    return developer;
  }
  switch (developer) {
    case 'anthropic':
      return t('plugins.routes.developer.anthropic');
    case 'openai':
      return t('plugins.routes.developer.openai');
    case 'google':
      return t('plugins.routes.developer.google');
    case 'deepseek':
      return t('plugins.routes.developer.deepseek');
    case 'qwen':
      return t('plugins.routes.developer.qwen');
    case 'zhipu':
      return t('plugins.routes.developer.zhipu');
    case 'kimi':
      return t('plugins.routes.developer.kimi');
    case 'xai':
      return t('plugins.routes.developer.xai');
    case 'minimax':
      return t('plugins.routes.developer.minimax');
    case 'meta':
      return t('plugins.routes.developer.meta');
    case 'mistral':
      return t('plugins.routes.developer.mistral');
    case 'step':
      return t('plugins.routes.developer.step');
    default:
      return t('plugins.routes.developer.other');
  }
}

/**
 * Classify a routed model ID into a vendor family.
 *
 * Prefixes are checked in a fixed order so `grok` never falls through to the
 * broader OpenAI match, and the o-series check uses token boundaries so a model
 * such as `proto1` is not mistaken for `o1`.
 */
export function inferModelFamily(modelId: string): ModelRouteDeveloper {
  const normalized = modelId.trim().toLowerCase();
  if (!normalized) {
    return 'other';
  }
  if (normalized.includes('claude') || normalized.includes('anthropic')) {
    return 'anthropic';
  }
  if (normalized.includes('gemini') || normalized.includes('gemma')) {
    return 'google';
  }
  if (normalized.includes('qwen') || normalized.includes('qwq')) {
    return 'qwen';
  }
  if (normalized.includes('deepseek')) {
    return 'deepseek';
  }
  if (
    normalized.includes('glm')
    || normalized.includes('zhipu')
    || normalized.includes('bigmodel')
  ) {
    return 'zhipu';
  }
  if (normalized.includes('kimi') || normalized.includes('moonshot')) {
    return 'kimi';
  }
  if (normalized.includes('grok')) {
    return 'xai';
  }
  if (normalized.includes('minimax') || normalized.includes('abab')) {
    return 'minimax';
  }
  if (normalized.includes('llama')) {
    return 'meta';
  }
  if (normalized.includes('mistral') || normalized.includes('mixtral')) {
    return 'mistral';
  }
  if (normalized.startsWith('step-') || normalized.startsWith('stepfun')) {
    return 'step';
  }
  if (normalized.includes('gpt') || normalized.includes('codex')) {
    return 'openai';
  }
  if (/(?:^|[^a-z0-9])o[134](?:[^a-z0-9]|$)/.test(normalized)) {
    return 'openai';
  }
  return 'other';
}

function normalizeDeveloperName(value: string): string {
  const trimmed = value.trim();
  const normalized = trimmed.toLowerCase();
  return isBuiltinModelRouteDeveloper(normalized) ? normalized : trimmed;
}

/**
 * Pick the developer stored when importing a model from a channel:
 * model ID → display name → source channel name.
 */
export function inferImportedModelDeveloper(options: {
  modelId: string;
  displayName?: string | null;
  providerName?: string | null;
}): string | undefined {
  const byId = inferModelFamily(options.modelId);
  if (byId !== 'other') {
    return byId;
  }
  const byName = options.displayName ? inferModelFamily(options.displayName) : 'other';
  if (byName !== 'other') {
    return byName;
  }
  const fallbackProvider = options.providerName?.trim();
  if (!fallbackProvider) {
    return undefined;
  }
  return normalizeDeveloperName(fallbackProvider);
}

/**
 * Resolve the developer a route belongs to.
 *
 * Precedence: explicit `developer` → model ID inference → display name
 * inference → single source channel display name → `other`. Built-in names are
 * normalized to their canonical lowercase key; custom names pass through.
 */
export function resolveModelRouteDeveloper(
  route: {
    developer?: string | null;
    modelId: string;
    displayName?: string | null;
    targets?: ReadonlyArray<{ providerId: string }>;
  },
  providerNameById?: ReadonlyMap<string, string>,
): string {
  const explicit = route.developer?.trim();
  if (explicit) {
    return normalizeDeveloperName(explicit);
  }
  const byId = inferModelFamily(route.modelId);
  if (byId !== 'other') {
    return byId;
  }
  const byName = route.displayName ? inferModelFamily(route.displayName) : 'other';
  if (byName !== 'other') {
    return byName;
  }
  if (providerNameById && route.targets && route.targets.length > 0) {
    const providerIds = new Set(
      route.targets
        .map((target) => target.providerId.trim())
        .filter((providerId) => providerId.length > 0),
    );
    if (providerIds.size === 1) {
      const [onlyProviderId] = providerIds;
      const providerName = providerNameById.get(onlyProviderId)?.trim();
      if (providerName) {
        return normalizeDeveloperName(providerName);
      }
    }
  }
  return 'other';
}

/** One developer bucket in stable display order. */
export interface ModelRouteFamilyGroup<T> {
  /** Built-in developer key or the user's custom developer name. */
  developer: string;
  routes: T[];
}

/**
 * Group routes by their resolved developer.
 *
 * Built-in developers keep {@link MODEL_ROUTE_DEVELOPER_ORDER}; custom
 * developers follow in case-insensitive alphabetical order; the catch-all
 * `other` bucket stays last. Route order inside each bucket is preserved.
 */
export function groupModelRoutesByFamily<
  T extends {
    developer?: string | null;
    modelId: string;
    displayName?: string | null;
    targets?: ReadonlyArray<{ providerId: string }>;
  },
>(
  routes: readonly T[],
  providerNameById?: ReadonlyMap<string, string>,
): Array<ModelRouteFamilyGroup<T>> {
  const groups = new Map<string, T[]>();
  for (const route of routes) {
    const developer = resolveModelRouteDeveloper(route, providerNameById);
    const bucket = groups.get(developer);
    if (bucket) {
      bucket.push(route);
    } else {
      groups.set(developer, [route]);
    }
  }

  const ordered: Array<ModelRouteFamilyGroup<T>> = [];
  for (const developer of MODEL_ROUTE_DEVELOPER_ORDER) {
    if (developer === 'other') {
      continue;
    }
    const bucket = groups.get(developer);
    if (bucket && bucket.length > 0) {
      ordered.push({ developer, routes: bucket });
    }
  }
  const customDevelopers = [...groups.keys()]
    .filter((developer) => !isBuiltinModelRouteDeveloper(developer))
    .sort((left, right) => left.localeCompare(right, undefined, { sensitivity: 'base' }));
  for (const developer of customDevelopers) {
    const bucket = groups.get(developer);
    if (bucket && bucket.length > 0) {
      ordered.push({ developer, routes: bucket });
    }
  }
  const other = groups.get('other');
  if (other && other.length > 0) {
    ordered.push({ developer: 'other', routes: other });
  }
  return ordered;
}

/** Wire protocol label shown next to a plugin channel rule. */
export type PluginProtocolLabel =
  | 'Anthropic'
  | 'OpenAI Chat'
  | 'Responses'
  | 'Gemini';

/** Narrow provider shape needed to resolve a rule's wire protocol. */
export interface ProtocolSourceProvider {
  npm: string;
  models: ReadonlyArray<Pick<PluginProviderModel, 'id' | 'apiId' | 'npm'>>;
}

// Mirrors `npm_to_ai_protocol` in the Rust gateway so the badge matches what
// the proxy will actually speak upstream.
const NPM_PROTOCOL_LABELS: Readonly<Record<string, PluginProtocolLabel>> = {
  '@ai-sdk/anthropic': 'Anthropic',
  '@ai-sdk/google-vertex/anthropic': 'Anthropic',
  '@ai-sdk/openai': 'Responses',
  '@ai-sdk/azure': 'Responses',
  '@ai-sdk/openai-compatible': 'OpenAI Chat',
  '@ai-sdk/openrouter': 'OpenAI Chat',
  '@ai-sdk/deepseek': 'OpenAI Chat',
  '@ai-sdk/xai': 'OpenAI Chat',
  '@ai-sdk/github-copilot': 'OpenAI Chat',
  '@ai-sdk/google': 'Gemini',
  '@ai-sdk/google-vertex': 'Gemini',
};

/**
 * Resolve the upstream protocol for one rule.
 *
 * The matched model's own npm package wins over the provider default, which is
 * how the plugin host resolves endpoints when a channel mixes SDK packages.
 */
export function inferPluginProtocolLabel(
  provider: ProtocolSourceProvider | null | undefined,
  targetModel: string,
): PluginProtocolLabel | null {
  if (!provider) {
    return null;
  }
  const modelId = targetModel.trim();
  const matchedModel = modelId
    ? provider.models.find((model) => model.id === modelId)
      ?? provider.models.find((model) => model.apiId === modelId)
    : undefined;
  const npm = matchedModel?.npm?.trim() || provider.npm?.trim() || '';
  if (!npm) {
    return null;
  }
  for (const packageName of npm.split(/[,;\s]+/)) {
    const label = NPM_PROTOCOL_LABELS[packageName];
    if (label) {
      return label;
    }
  }
  return null;
}

/** Direct endpoints a client can point at, derived from the unified URL. */
export interface ModelRouterEndpoints {
  openai: string;
  anthropic: string;
  gemini: string;
}

/**
 * Split `.../plugin/model-router/v1` into the three protocol entry points.
 *
 * The gateway routes OpenAI Chat/Responses under `/v1`, Anthropic Messages at
 * the plugin root, and Gemini native under `/v1beta`.
 */
export function deriveModelRouterEndpoints(
  endpointUrl: string | null | undefined,
): ModelRouterEndpoints | null {
  const trimmed = endpointUrl?.trim().replace(/\/+$/, '') ?? '';
  if (!trimmed) {
    return null;
  }
  const base = trimmed.endsWith('/v1') ? trimmed.slice(0, -3) : trimmed;
  if (!base) {
    return null;
  }
  return {
    openai: `${base}/v1`,
    anthropic: base,
    gemini: `${base}/v1beta`,
  };
}

/** Status segmented control value. */
export type ModelRouteStatusFilter = 'all' | 'enabled' | 'disabled';

export interface ModelRouteFilterOptions {
  search?: string;
  status?: ModelRouteStatusFilter;
  /** Channel display names keyed by plugin provider id. */
  providerNameById?: ReadonlyMap<string, string>;
}

interface SearchableModelRoute {
  modelId: string;
  displayName: string;
  developer?: string | null;
  modelType?: string;
  remark?: string;
  enabled: boolean;
  targets: ReadonlyArray<{ providerId: string; targetModel: string }>;
}

/**
 * Apply the search box and status segment together.
 *
 * Search covers the exposed model ID, display name, developer, model type,
 * remark, plugin provider ID, the channel display name and every upstream
 * target model ID.
 */
export function filterModelRoutes<T extends SearchableModelRoute>(
  routes: readonly T[],
  options: ModelRouteFilterOptions,
): T[] {
  const needle = options.search?.trim().toLowerCase() ?? '';
  const status = options.status ?? 'all';
  return routes.filter((route) => {
    if (status === 'enabled' && !route.enabled) {
      return false;
    }
    if (status === 'disabled' && route.enabled) {
      return false;
    }
    if (!needle) {
      return true;
    }
    const parts: string[] = [
      route.modelId,
      route.displayName,
      resolveModelRouteDeveloper(route, options.providerNameById),
      route.modelType ?? '',
      route.remark ?? '',
    ];
    for (const target of route.targets) {
      parts.push(
        target.providerId,
        target.targetModel,
        options.providerNameById?.get(target.providerId) ?? '',
      );
    }
    return parts.join(' ').toLowerCase().includes(needle);
  });
}

export interface ModelRouteWeightedTarget {
  priority: number;
  weight: number;
  enabled: boolean;
}

export interface ModelRoutePriorityPreviewEntry<T> {
  target: T;
  /** Share of the enabled weight at this priority; `null` when disabled. */
  percent: number | null;
}

export interface ModelRoutePriorityPreviewGroup<T> {
  priority: number;
  totalEnabledWeight: number;
  entries: Array<ModelRoutePriorityPreviewEntry<T>>;
}

const normalizeWeight = (weight: number): number =>
  Number.isFinite(weight) ? Math.max(1, Math.round(weight)) : 1;

/**
 * Group rules by priority and compute each rule's share of the enabled weight.
 *
 * Disabled rules render at `null` percent and never contribute to the
 * denominator, matching the router's "disabled rules are not selected" rule.
 */
export function computePriorityWeightPreview<T extends ModelRouteWeightedTarget>(
  targets: readonly T[],
): Array<ModelRoutePriorityPreviewGroup<T>> {
  const groups = new Map<number, T[]>();
  for (const target of targets) {
    const bucket = groups.get(target.priority);
    if (bucket) {
      bucket.push(target);
    } else {
      groups.set(target.priority, [target]);
    }
  }
  return [...groups.entries()]
    .sort(([leftPriority], [rightPriority]) => leftPriority - rightPriority)
    .map(([priority, priorityTargets]) => {
      const totalEnabledWeight = priorityTargets.reduce(
        (sum, target) => (target.enabled ? sum + normalizeWeight(target.weight) : sum),
        0,
      );
      return {
        priority,
        totalEnabledWeight,
        entries: priorityTargets.map((target) => ({
          target,
          percent: target.enabled && totalEnabledWeight > 0
            ? Math.round((normalizeWeight(target.weight) / totalEnabledWeight) * 100)
            : null,
        })),
      };
    });
}

/**
 * Filter the live preview by channel name, channel ID or upstream model ID.
 *
 * Only entries are hidden; each group keeps its priority and the percentage
 * computed from the full rule set, because filtering is a view concern and must
 * not change the routing math. Empty groups are dropped.
 */
export function filterModelRoutePreviewGroups<T extends {
  providerId: string;
  targetModel: string;
}>(
  groups: ReadonlyArray<ModelRoutePriorityPreviewGroup<T>>,
  query: string,
  providerNameById: ReadonlyMap<string, string> = new Map(),
): Array<ModelRoutePriorityPreviewGroup<T>> {
  const needle = query.trim().toLowerCase();
  if (!needle) {
    return [...groups];
  }
  return groups
    .map((group) => ({
      ...group,
      entries: group.entries.filter(({ target }) => (
        `${target.providerId} ${target.targetModel} ${providerNameById.get(target.providerId) ?? ''}`
          .toLowerCase()
          .includes(needle)
      )),
    }))
    .filter((group) => group.entries.length > 0);
}

/**
 * Count distinct channels a route can currently reach: the rule is enabled,
 * the channel still exists, and at least one account is signed in — unless the
 * channel is accountless (a user-defined channel authenticates with its own
 * API key, so it is usable without a plugin sign-in).
 */
export function countAvailableRouteChannels(
  targets: ReadonlyArray<Pick<ModelRouteTarget, 'providerId' | 'enabled'>>,
  availableProviderIds: ReadonlySet<string>,
  accountCountByProvider: Readonly<Record<string, number>>,
  accountlessProviderIds: ReadonlySet<string> = new Set(),
): number {
  const reachable = new Set<string>();
  for (const target of targets) {
    if (!target.enabled) {
      continue;
    }
    if (!availableProviderIds.has(target.providerId)) {
      continue;
    }
    const hasAccount = (accountCountByProvider[target.providerId] ?? 0) > 0;
    if (!hasAccount && !accountlessProviderIds.has(target.providerId)) {
      continue;
    }
    reachable.add(target.providerId);
  }
  return reachable.size;
}

// ---- global pricing draft ---------------------------------------------------

/**
 * Four editable per-million token prices of the global `model_pricing` row.
 *
 * `null` means the input is blank. A blank draft does not describe a price; it
 * is the signal that saving may remove an exact row.
 */
export interface ModelRoutePricingDraft {
  input: number | null;
  output: number | null;
  cacheRead: number | null;
  cacheWrite: number | null;
}

/** Blank draft used when no global price row backs the model ID. */
export const EMPTY_MODEL_ROUTE_PRICING_DRAFT: ModelRoutePricingDraft = {
  input: null,
  output: null,
  cacheRead: null,
  cacheWrite: null,
};

/** One editable price column. */
export type ModelRoutePricingField = keyof ModelRoutePricingDraft;

/** Keep a finite non-negative price; `-0` normalizes to `0`. */
export function normalizePricingDraftValue(
  value: number | null | undefined,
): number | null {
  if (typeof value !== 'number' || !Number.isFinite(value) || value < 0) {
    return null;
  }
  return Object.is(value, -0) ? 0 : value;
}

/** Fill a draft from a resolved pricing row; a missing row stays blank. */
export function pricingDraftFromResolved(
  resolved: PluginModelRouteResolvedPricing | null,
): ModelRoutePricingDraft {
  return {
    input: normalizePricingDraftValue(resolved?.input),
    output: normalizePricingDraftValue(resolved?.output),
    cacheRead: normalizePricingDraftValue(resolved?.cacheRead),
    cacheWrite: normalizePricingDraftValue(resolved?.cacheWrite),
  };
}

/** True when all four prices are blank. */
export function isPricingDraftEmpty(draft: ModelRoutePricingDraft): boolean {
  return draft.input === null
    && draft.output === null
    && draft.cacheRead === null
    && draft.cacheWrite === null;
}

/** Field-by-field comparison; drafts are normalized on every write. */
export function pricingDraftsEqual(
  left: ModelRoutePricingDraft,
  right: ModelRoutePricingDraft,
): boolean {
  return left.input === right.input
    && left.output === right.output
    && left.cacheRead === right.cacheRead
    && left.cacheWrite === right.cacheWrite;
}

/** Expand `1e-7`-style exponential text into plain decimal digits. */
function expandExponentialDecimal(text: string): string {
  const match = /^(-?)(\d+)(?:\.(\d+))?e([+-]\d+)$/i.exec(text);
  if (!match) {
    return text;
  }
  const [, sign, integerPart, fractionPart = '', exponentText] = match;
  const digits = `${integerPart}${fractionPart}`;
  const pointIndex = integerPart.length + Number(exponentText);
  if (pointIndex <= 0) {
    return `${sign}0.${'0'.repeat(-pointIndex)}${digits}`;
  }
  if (pointIndex >= digits.length) {
    return `${sign}${digits}${'0'.repeat(pointIndex - digits.length)}`;
  }
  return `${sign}${digits.slice(0, pointIndex)}.${digits.slice(pointIndex)}`;
}

/** Drop trailing fraction zeros while keeping at least one integer digit. */
function trimTrailingDecimalZeros(text: string): string {
  if (!text.includes('.')) {
    return text;
  }
  return text.replace(/0+$/, '').replace(/\.$/, '');
}

/**
 * Render a price as the plain decimal string the backend stores.
 *
 * A blank input becomes `"0"` (an explicit free price). JavaScript's
 * exponential spelling (`1e-7`) is expanded first so a tiny price never leaves
 * the editor as scientific notation; trailing fraction zeros are then dropped.
 */
export function formatPricingDecimal(value: number | null): string {
  const normalized = normalizePricingDraftValue(value) ?? 0;
  const text = expandExponentialDecimal(String(normalized));
  return trimTrailingDecimalZeros(text);
}

/**
 * Build the global `model_pricing` row for a saved route.
 *
 * Blank fields are written as `"0"`; the display name falls back to the model
 * ID so the pricing table never gets an empty label.
 */
export function buildGlobalPricingUpsert(
  modelId: string,
  displayName: string,
  draft: ModelRoutePricingDraft,
): ModelPricing {
  const trimmedModelId = modelId.trim();
  return {
    model_id: trimmedModelId,
    display_name: displayName.trim() || trimmedModelId,
    input_cost_per_million: formatPricingDecimal(draft.input),
    output_cost_per_million: formatPricingDecimal(draft.output),
    cache_read_cost_per_million: formatPricingDecimal(draft.cacheRead),
    cache_creation_cost_per_million: formatPricingDecimal(draft.cacheWrite),
  };
}

/** What saving a route should do to the global `model_pricing` table. */
export type ModelRoutePricingMutation =
  | { kind: 'noop' }
  | { kind: 'upsert'; pricing: ModelPricing }
  | { kind: 'delete'; modelId: string };

/**
 * Decide whether saving the editor must write, delete or ignore a global price.
 *
 * Nothing dirty (or a draft back at its initial values) is a no-op. Clearing
 * all four prices removes an exact row so the gateway matcher can take over;
 * clearing an inherited fallback row would delete another model's pricing, so
 * it stays a no-op. A non-blank edit upserts the exact row that matched (which
 * may differ from the route's id only by case) so editing never clones a
 * duplicate row; otherwise it upserts under the current model ID.
 */
export function decideGlobalPricingMutation(
  modelId: string,
  displayName: string,
  draft: ModelRoutePricingDraft,
  initialDraft: ModelRoutePricingDraft,
  resolvedPricing: PluginModelRouteResolvedPricing | null,
  pricingDirty: boolean,
): ModelRoutePricingMutation {
  if (!pricingDirty || pricingDraftsEqual(draft, initialDraft)) {
    return { kind: 'noop' };
  }
  if (isPricingDraftEmpty(draft)) {
    if (resolvedPricing?.matchKind === 'exact') {
      return { kind: 'delete', modelId: resolvedPricing.matchedModelId };
    }
    return { kind: 'noop' };
  }
  const targetModelId = resolvedPricing?.matchKind === 'exact'
    ? resolvedPricing.matchedModelId
    : modelId;
  return {
    kind: 'upsert',
    pricing: buildGlobalPricingUpsert(targetModelId, displayName, draft),
  };
}

// ---- model card -------------------------------------------------------------

/** Thinking levels the model router can advertise for a route. */
export const MODEL_ROUTE_REASONING_EFFORTS = [
  'none',
  'minimal',
  'low',
  'medium',
  'high',
  'xhigh',
  'max',
] as const;

export type ModelRouteReasoningEffort = (typeof MODEL_ROUTE_REASONING_EFFORTS)[number];

const REASONING_EFFORT_SET: ReadonlySet<string> = new Set(MODEL_ROUTE_REASONING_EFFORTS);

/** Blank capability card used by the create form and for legacy records. */
export const DEFAULT_MODEL_ROUTE_CARD: PluginModelRouteCard = {
  contextLimit: null,
  maxOutputTokens: null,
  toolCall: false,
  vision: false,
  reasoning: false,
  reasoningEfforts: [],
  temperature: true,
  inputModalities: ['text'],
  outputModalities: ['text'],
};

/** Keep only supported levels, de-duplicated and in canonical order. */
function normalizeReasoningEfforts(
  values: readonly string[] | undefined,
): ModelRouteReasoningEffort[] {
  const seen = new Set<string>();
  for (const value of values ?? []) {
    const token = value.trim().toLowerCase();
    if (REASONING_EFFORT_SET.has(token)) {
      seen.add(token);
    }
  }
  return MODEL_ROUTE_REASONING_EFFORTS.filter((level) => seen.has(level));
}

/**
 * Effort levels declared by a preset's variants.
 *
 * Variant keys are matched case-insensitively against the supported levels;
 * explicitly disabled variants are skipped so a preset never advertises a
 * level the provider has turned off.
 */
export function collectPresetReasoningEfforts(
  variants: PresetModel['variants'],
): ModelRouteReasoningEffort[] {
  const found = new Set<string>();
  for (const [key, variant] of Object.entries(variants ?? {})) {
    if (variant?.disabled) {
      continue;
    }
    const level = key.trim().toLowerCase();
    if (REASONING_EFFORT_SET.has(level)) {
      found.add(level);
    }
  }
  return MODEL_ROUTE_REASONING_EFFORTS.filter((level) => found.has(level));
}

const positiveLimitOrNull = (value: number | null | undefined): number | null => {
  if (typeof value !== 'number' || !Number.isFinite(value) || value <= 0) {
    return null;
  }
  return Math.round(value);
};

const uniqueNormalized = (values: readonly string[] | undefined): string[] => {
  const seen = new Set<string>();
  const normalized: string[] = [];
  for (const value of values ?? []) {
    const token = value.trim().toLowerCase();
    if (!token || seen.has(token)) {
      continue;
    }
    seen.add(token);
    normalized.push(token);
  }
  return normalized;
};

/**
 * Fill in a stored card. Image input always implies vision; a stored vision
 * flag is otherwise preserved as-is so preset capability data round-trips.
 * Legacy records may still carry `cost`; it is ignored because pricing lives
 * in the global `model_pricing` table.
 */
export function normalizeModelRouteCard(
  card?: Partial<PluginModelRouteCard> | null,
): PluginModelRouteCard {
  const inputModalities = uniqueNormalized(card?.inputModalities);
  const outputModalities = uniqueNormalized(card?.outputModalities);
  const resolvedInputs = inputModalities.length > 0 ? inputModalities : ['text'];
  return {
    contextLimit: positiveLimitOrNull(card?.contextLimit),
    maxOutputTokens: positiveLimitOrNull(card?.maxOutputTokens),
    toolCall: Boolean(card?.toolCall),
    vision: Boolean(card?.vision) || resolvedInputs.includes('image'),
    reasoning: Boolean(card?.reasoning),
    reasoningEfforts: normalizeReasoningEfforts(card?.reasoningEfforts),
    temperature: card?.temperature !== false,
    inputModalities: resolvedInputs,
    outputModalities: outputModalities.length > 0 ? outputModalities : ['text'],
  };
}

// ---- preset models ----------------------------------------------------------

/** npm package group each preset vendor hint resolves to. */
const PRESET_NPM_DEVELOPER: Readonly<Record<string, ModelRouteDeveloper>> = {
  '@ai-sdk/anthropic': 'anthropic',
  '@ai-sdk/openai': 'openai',
  '@ai-sdk/google': 'google',
  '@ai-sdk/google-vertex': 'google',
  '@ai-sdk/xai': 'xai',
};

/** Developer a preset belongs to; ID inference wins over the npm hint. */
export function inferPresetModelDeveloper(preset: PresetModel, npm?: string): ModelRouteDeveloper {
  const family = inferModelFamily(preset.id);
  if (family !== 'other') {
    return family;
  }
  for (const packageName of (npm ?? '').split(/[,;\s]+/)) {
    const developer = PRESET_NPM_DEVELOPER[packageName];
    if (developer) {
      return developer;
    }
  }
  return 'other';
}

/**
 * Flatten and dedupe every preset group, preserving the original JSON order.
 *
 * A built-in developer (including the `other` catch-all) narrows the list to
 * that developer's presets; no developer or a custom developer lists
 * everything.
 */
export function collectPresetModelsForDeveloper(
  presetModelsByNpm: Record<string, PresetModel[]>,
  developer?: string,
): PresetModel[] {
  const requested = developer?.trim().toLowerCase() ?? '';
  const filterDeveloper = requested && isBuiltinModelRouteDeveloper(requested)
    ? requested
    : '';
  const seen = new Set<string>();
  const collected: PresetModel[] = [];
  for (const [npm, presets] of Object.entries(presetModelsByNpm)) {
    for (const preset of presets ?? []) {
      const key = preset.id.trim().toLowerCase();
      if (!key || seen.has(key)) {
        continue;
      }
      if (filterDeveloper && inferPresetModelDeveloper(preset, npm) !== filterDeveloper) {
        continue;
      }
      seen.add(key);
      collected.push(preset);
    }
  }
  return collected;
}

/** Fields the model-info dialog reads from one picked preset. */
export interface PresetModelRouteFields {
  modelId: string;
  displayName: string;
  developer: string;
  modelType: ModelRouteModelType;
  modelCard: PluginModelRouteCard;
}

/** Convert one preset into the route fields the model-info dialog owns. */
export function presetModelToRouteFields(
  preset: PresetModel,
  fallbackDeveloper?: string,
): PresetModelRouteFields {
  const inferredDeveloper = inferModelFamily(preset.id);
  const fallback = fallbackDeveloper?.trim();
  const developer = inferredDeveloper !== 'other'
    ? inferredDeveloper
    : fallback || 'other';
  const inputModalities = preset.modalities?.input?.length
    ? [...preset.modalities.input]
    : ['text'];
  const outputModalities = preset.modalities?.output?.length
    ? [...preset.modalities.output]
    : ['text'];
  const onlyImageOutput = outputModalities.every((modality) => modality === 'image');
  return {
    modelId: preset.id,
    displayName: preset.name?.trim() || preset.id,
    developer,
    modelType: onlyImageOutput ? 'image' : 'chat',
    modelCard: {
      contextLimit: preset.contextLimit ?? null,
      maxOutputTokens: preset.outputLimit ?? null,
      toolCall: Boolean(preset.tool_call),
      vision: Boolean(preset.attachment) || inputModalities.includes('image'),
      reasoning: Boolean(preset.reasoning),
      reasoningEfforts: collectPresetReasoningEfforts(preset.variants),
      temperature: preset.temperature !== false,
      inputModalities,
      outputModalities,
    },
  };
}
