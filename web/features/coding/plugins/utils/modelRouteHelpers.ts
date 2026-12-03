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
  ModelRouteModelType,
  ModelRouteTarget,
  PluginModelRouteCard,
  PluginModelRouteCost,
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

// ---- model card -------------------------------------------------------------

/** Raw pricing shape accepted from presets, gateway lookups and stored cards. */
export interface ModelRouteCostInput {
  input?: number | null;
  output?: number | null;
  cacheRead?: number | null;
  cacheWrite?: number | null;
  /** Snake_case spelling some gateway payloads use. */
  cache_read?: number | null;
  cache_write?: number | null;
}

/** A non-negative finite token price; `0` stays `0`. */
const normalizeCostAmount = (value: number | null | undefined): number | undefined => {
  if (typeof value !== 'number' || !Number.isFinite(value) || value < 0) {
    return undefined;
  }
  return Object.is(value, -0) ? 0 : value;
};

/**
 * Normalize advertised token pricing.
 *
 * Negative, NaN, infinite and missing values are dropped; `0` is a real price
 * (a free tier) and survives. When no field remains the whole cost is `null`,
 * so clearing every input round-trips as "unset" instead of `{}`.
 */
export function normalizeModelRouteCost(
  cost?: ModelRouteCostInput | null,
): PluginModelRouteCost | null {
  if (!cost) {
    return null;
  }
  const normalized: PluginModelRouteCost = {};
  const input = normalizeCostAmount(cost.input);
  const output = normalizeCostAmount(cost.output);
  const cacheRead = normalizeCostAmount(cost.cacheRead ?? cost.cache_read);
  const cacheWrite = normalizeCostAmount(cost.cacheWrite ?? cost.cache_write);
  if (input !== undefined) normalized.input = input;
  if (output !== undefined) normalized.output = output;
  if (cacheRead !== undefined) normalized.cacheRead = cacheRead;
  if (cacheWrite !== undefined) normalized.cacheWrite = cacheWrite;
  return Object.keys(normalized).length > 0 ? normalized : null;
}

/** Read one canonical field, accepting the snake_case cache spellings. */
const readCostField = (
  cost: ModelRouteCostInput | null | undefined,
  field: keyof PluginModelRouteCost,
): number | null | undefined => {
  switch (field) {
    case 'input':
      return cost?.input;
    case 'output':
      return cost?.output;
    case 'cacheRead':
      return cost?.cacheRead ?? cost?.cache_read;
    default:
      return cost?.cacheWrite ?? cost?.cache_write;
  }
};

/**
 * Layer gateway-resolved pricing over preset-derived pricing field by field.
 *
 * The primary value wins whenever it is present; `0` is a present value, so a
 * free gateway price overrides a non-zero preset fallback.
 */
export function mergeModelRouteCost(
  primary?: ModelRouteCostInput | null,
  fallback?: ModelRouteCostInput | null,
): PluginModelRouteCost | null {
  return normalizeModelRouteCost({
    input: readCostField(primary, 'input') ?? readCostField(fallback, 'input'),
    output: readCostField(primary, 'output') ?? readCostField(fallback, 'output'),
    cacheRead: readCostField(primary, 'cacheRead') ?? readCostField(fallback, 'cacheRead'),
    cacheWrite: readCostField(primary, 'cacheWrite') ?? readCostField(fallback, 'cacheWrite'),
  });
}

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
  cost: null,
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

/** Loose stored card shape; pricing may arrive with snake_case cache keys. */
export interface ModelRouteCardInput extends Omit<Partial<PluginModelRouteCard>, 'cost'> {
  cost?: ModelRouteCostInput | null;
}

/**
 * Fill in a stored card. Image input always implies vision; a stored vision
 * flag is otherwise preserved as-is so preset capability data round-trips.
 */
export function normalizeModelRouteCard(
  card?: ModelRouteCardInput | null,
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
    cost: normalizeModelRouteCost(card?.cost),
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
      cost: normalizeModelRouteCost(preset.cost),
    },
  };
}
