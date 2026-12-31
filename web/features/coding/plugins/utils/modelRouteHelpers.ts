/**
 * Pure helpers behind the model routing view.
 *
 * The view owns fetching and mutations; everything here is a deterministic
 * transform so the grouping, filtering, preset mapping, protocol and
 * weight-preview rules can be unit tested without React or Tauri.
 */

import type { TFunction } from 'i18next';
import { applyPublicUrl } from '../../../../utils/publicUrl';
import {
  buildColumnWidthSpecs,
  buildResizableGridLayout,
  type ColumnWidthsMap,
  type ResizableGridColumnDef,
} from '../../../../components/common/TableColumnResize/columnWidths';
import type { CatalogPresetModel, PresetModel } from '@/constants/presetModels';
import {
  findCuratedNonChatPresetById,
  NON_CHAT_PRESET_MODELS,
  type NonChatPresetModel,
} from './nonChatPresetModels';
import type {
  ModelPricing,
  ModelRouteCondition,
  ModelRouteConditionLogic,
  ModelRouteConditionOperator,
  ModelRouteModelType,
  ModelRouteTarget,
  ModelRouteTargetWhen,
  PluginModelRouteCard,
  PluginModelRouteRecord,
  PluginModelRouteResolvedPricing,
  PluginProviderModel,
  PluginProviderRow,
} from '@/services';

/** Must match `MODEL_ROUTER_PROVIDER_ID` in `@/services/pluginsApi`. */
const MODEL_ROUTER_PROVIDER_ID = 'model-router';

/** Must match `MODEL_ROUTER_PLUGIN_SPEC` in `@/services/pluginsApi`. */
const MODEL_ROUTER_PLUGIN_SPEC = 'builtin:model-router';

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
  | 'bytedance'
  | 'tencent'
  | 'xiaomi'
  | 'nvidia'
  | 'cohere'
  | 'jina'
  | 'voyage'
  | 'bfl'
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
  'bytedance',
  'tencent',
  'xiaomi',
  'nvidia',
  'cohere',
  'jina',
  'voyage',
  'bfl',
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
  bytedance: 'ByteDance',
  tencent: 'Tencent',
  xiaomi: 'Xiaomi',
  nvidia: 'Nvidia',
  cohere: 'Cohere',
  jina: 'Jina',
  voyage: 'Voyage',
  bfl: 'BFL',
  other: 'Other',
};

export function isBuiltinModelRouteDeveloper(value: string): value is ModelRouteDeveloper {
  return (MODEL_ROUTE_DEVELOPER_ORDER as readonly string[]).includes(value);
}

/** Model route kinds in editor and filter display order; mirrors the Rust whitelist. */
export const MODEL_ROUTE_MODEL_TYPES: readonly ModelRouteModelType[] = [
  'chat',
  'embedding',
  'rerank',
  'image',
  'video',
  'audio',
  'systemone',
  'decisions',
];

export function isBuiltinModelRouteModelType(value: string): value is ModelRouteModelType {
  return (MODEL_ROUTE_MODEL_TYPES as readonly string[]).includes(value);
}

/** Stored model type normalized for display/filtering; missing values fall back to chat. */
export function normalizeModelRouteModelType(value: string | null | undefined): string {
  const trimmed = (value ?? '').trim();
  return trimmed || 'chat';
}

/** Localized label for a model route kind; unknown stored values pass through. */
export function modelRouteModelTypeLabel(modelType: string, t: TFunction): string {
  switch (modelType) {
    case 'chat':
      return t('plugins.routes.modelType.chat');
    case 'embedding':
      return t('plugins.routes.modelType.embedding');
    case 'rerank':
      return t('plugins.routes.modelType.rerank');
    case 'image':
      return t('plugins.routes.modelType.image');
    case 'video':
      return t('plugins.routes.modelType.video');
    case 'audio':
      return t('plugins.routes.modelType.audio');
    case 'systemone':
      return t('plugins.routes.modelType.systemone');
    case 'decisions':
      return t('plugins.routes.modelType.decisions');
    default:
      return modelType;
  }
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
    case 'bytedance':
      return t('plugins.routes.developer.bytedance');
    case 'tencent':
      return t('plugins.routes.developer.tencent');
    case 'xiaomi':
      return t('plugins.routes.developer.xiaomi');
    case 'nvidia':
      return t('plugins.routes.developer.nvidia');
    case 'cohere':
      return t('plugins.routes.developer.cohere');
    case 'jina':
      return t('plugins.routes.developer.jina');
    case 'voyage':
      return t('plugins.routes.developer.voyage');
    case 'bfl':
      return t('plugins.routes.developer.bfl');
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
  if (
    normalized.includes('gemini')
    || normalized.includes('gemma')
    || normalized.startsWith('imagen-')
    || normalized.startsWith('veo-')
    || normalized.startsWith('text-embedding-004')
  ) {
    return 'google';
  }
  if (
    normalized.includes('qwen')
    || normalized.includes('qwq')
    || normalized.startsWith('text-embedding-v')
    || normalized.startsWith('wanx')
    || normalized.startsWith('wan2')
    || normalized.startsWith('gte-rerank')
  ) {
    return 'qwen';
  }
  if (normalized.includes('deepseek')) {
    return 'deepseek';
  }
  if (
    normalized.includes('glm')
    || normalized.includes('zhipu')
    || normalized.includes('bigmodel')
    || normalized.includes('cogview')
    || normalized.includes('cogvideo')
    || normalized === 'embedding-2'
    || normalized === 'embedding-3'
  ) {
    return 'zhipu';
  }
  if (normalized.includes('kimi') || normalized.includes('moonshot')) {
    return 'kimi';
  }
  if (normalized.includes('grok')) {
    return 'xai';
  }
  if (
    normalized.includes('minimax')
    || normalized.includes('abab')
    || normalized.includes('hailuo')
    || normalized.startsWith('speech-02')
    || normalized.startsWith('video-01')
  ) {
    return 'minimax';
  }
  if (
    normalized.startsWith('nvidia/')
    || normalized.startsWith('nemotron')
    || normalized.startsWith('cosmos-')
    || normalized.startsWith('magpie-tts')
  ) {
    return 'nvidia';
  }
  if (normalized.includes('hunyuan') || normalized.startsWith('tencent')) {
    return 'tencent';
  }
  if (normalized.startsWith('mimo-') || normalized.includes('xiaomi')) {
    return 'xiaomi';
  }
  if (
    normalized.includes('doubao')
    || normalized.includes('seedream')
    || normalized.includes('seedance')
    || normalized.includes('bytedance')
  ) {
    return 'bytedance';
  }
  if (normalized.startsWith('jina-') || normalized.startsWith('jina/')) {
    return 'jina';
  }
  if (
    normalized.includes('cohere')
    || normalized.startsWith('embed-v')
    || normalized.startsWith('embed-multilingual')
    || normalized.startsWith('embed-english')
    || normalized.startsWith('rerank-v')
    || normalized.startsWith('rerank-multilingual')
    || normalized.startsWith('rerank-english')
  ) {
    return 'cohere';
  }
  if (normalized.startsWith('voyage-') || normalized.startsWith('rerank-2')) {
    return 'voyage';
  }
  if (
    normalized.startsWith('flux-')
    || normalized.startsWith('flux.')
    || normalized.startsWith('black-forest-labs')
  ) {
    return 'bfl';
  }
  if (
    normalized.includes('mistral')
    || normalized.includes('mixtral')
    || normalized.includes('codestral')
    || normalized.startsWith('voxtral')
  ) {
    return 'mistral';
  }
  if (normalized.includes('llama')) {
    return 'meta';
  }
  if (
    normalized.startsWith('step-')
    || normalized.startsWith('stepfun')
    || normalized.startsWith('stepaudio')
  ) {
    return 'step';
  }
  if (
    normalized.startsWith('text-embedding-')
    || normalized.startsWith('whisper-')
    || normalized.startsWith('tts-1')
    || normalized.startsWith('dall-e-')
    || normalized.startsWith('sora-')
    || normalized.startsWith('gpt-image-')
    || normalized.startsWith('chatgpt-image-')
    || normalized.startsWith('gpt-realtime-')
  ) {
    return 'openai';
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

/** Path the unified model-router entry is mounted under. */
const MODEL_ROUTER_PATH_SUFFIX = '/plugin/model-router';

/**
 * Reduce the resolved model-router base URL to the host root the gateway is
 * mounted under. A reverse-proxy sub-path (`/ai-toolbox`) is kept so root
 * compatibility endpoints share the same public prefix.
 */
function resolveModelRouterRootBase(routerBase: string): string | null {
  const stripped = routerBase.endsWith(MODEL_ROUTER_PATH_SUFFIX)
    ? routerBase.slice(0, -MODEL_ROUTER_PATH_SUFFIX.length)
    : routerBase;
  if (!stripped) {
    return '';
  }
  if (stripped.startsWith('/') && !stripped.startsWith('//')) {
    return stripped.replace(/\/+$/, '');
  }
  try {
    const parsed = new URL(stripped);
    if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') {
      return null;
    }
    const pathname = parsed.pathname.replace(/\/+$/, '');
    return `${parsed.origin}${pathname}`;
  } catch {
    return null;
  }
}

/**
 * Split `.../plugin/model-router/v1` into the three protocol entry points.
 *
 * The gateway routes OpenAI Chat/Responses under `/v1`, Anthropic Messages at
 * the plugin root, and Gemini native under `/v1beta`. With
 * `rootCompatEnabled` the same three entry points are derived from the host
 * root instead (`/v1`, `/`, `/v1beta`), keeping any reverse-proxy sub-path.
 */
export function deriveModelRouterEndpoints(
  endpointUrl: string | null | undefined,
  publicUrl?: string | null,
  rootCompatEnabled = false,
): ModelRouterEndpoints | null {
  const trimmed = applyPublicUrl(endpointUrl, publicUrl).trim().replace(/\/+$/, '');
  if (!trimmed) {
    return null;
  }
  const base = trimmed.endsWith('/v1') ? trimmed.slice(0, -3) : trimmed;
  if (!base) {
    return null;
  }
  if (rootCompatEnabled) {
    const rootBase = resolveModelRouterRootBase(base);
    if (rootBase === null) {
      return null;
    }
    return {
      openai: `${rootBase}/v1`,
      anthropic: rootBase || '/',
      gemini: `${rootBase}/v1beta`,
    };
  }
  return {
    openai: `${base}/v1`,
    anthropic: base,
    gemini: `${base}/v1beta`,
  };
}

/** Status segmented control value (legacy single-select shape). */
export type ModelRouteStatusFilter = 'all' | 'enabled' | 'disabled';

/** Status option used by the faceted multi-select filter. */
export type ModelRouteStatusOption = 'enabled' | 'disabled';

export interface ModelRouteFilterOptions {
  search?: string;
  status?: ModelRouteStatusFilter;
  /** Multi-select status filter; wins over `status` when non-empty. */
  statuses?: readonly ModelRouteStatusOption[];
  /** Keep only routes with at least one target on this channel. */
  providerId?: string;
  /** Keep only routes with a target channel carrying this tag. */
  tag?: string;
  /** Keep only routes of this model type (missing stored types count as `chat`). */
  modelType?: string;
  /** Channel display names keyed by plugin provider id. */
  providerNameById?: ReadonlyMap<string, string>;
  /** Channel tags keyed by plugin provider id. */
  providerTagsById?: ReadonlyMap<string, readonly string[]>;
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

interface ModelRouteTargetChannelRef {
  targets: ReadonlyArray<{ providerId: string }>;
}

export interface ModelRouteProviderOption {
  id: string;
  label: string;
  searchText: string;
  count: number;
}

export interface ModelRouteTagOption {
  tag: string;
  count: number;
}

/**
 * Aggregate every channel referenced by routes with its route count.
 *
 * A route increments a channel at most once even when several rules point at
 * the same channel. The label falls back to the raw channel ID while the
 * channel list is unavailable; options sort case-insensitively by label.
 */
export function collectModelRouteProviderOptions(
  routes: ReadonlyArray<ModelRouteTargetChannelRef>,
  providerNameById?: ReadonlyMap<string, string>,
): ModelRouteProviderOption[] {
  const counts = new Map<string, number>();
  for (const route of routes) {
    const seen = new Set<string>();
    for (const target of route.targets) {
      const providerId = target.providerId.trim();
      if (!providerId || seen.has(providerId)) {
        continue;
      }
      seen.add(providerId);
      counts.set(providerId, (counts.get(providerId) ?? 0) + 1);
    }
  }
  return Array.from(counts.entries())
    .map(([id, count]) => {
      const label = providerNameById?.get(id)?.trim() || id;
      return {
        id,
        label,
        searchText: label === id ? label : `${label} ${id}`,
        count,
      };
    })
    .sort((left, right) => {
      const byLabel = left.label.localeCompare(right.label, undefined, {
        sensitivity: 'base',
      });
      return byLabel !== 0 ? byLabel : left.id.localeCompare(right.id);
    });
}

/**
 * Aggregate distinct channel tags across every route's target channels.
 *
 * A tag shared by several targets of the same route counts once for that route.
 */
export function collectModelRouteTagOptions(
  routes: ReadonlyArray<ModelRouteTargetChannelRef>,
  providerTagsById: ReadonlyMap<string, readonly string[]>,
): ModelRouteTagOption[] {
  const counts = new Map<string, number>();
  for (const route of routes) {
    const seen = new Set<string>();
    for (const target of route.targets) {
      const tags = providerTagsById.get(target.providerId.trim()) ?? [];
      for (const rawTag of tags) {
        const tag = rawTag.trim();
        if (!tag || seen.has(tag)) {
          continue;
        }
        seen.add(tag);
        counts.set(tag, (counts.get(tag) ?? 0) + 1);
      }
    }
  }
  return Array.from(counts.entries())
    .map(([tag, count]) => ({ tag, count }))
    .sort((left, right) => left.tag.localeCompare(right.tag));
}

/**
 * Apply the search box, status, channel and tag filters together.
 *
 * Search covers the exposed model ID, display name, developer, model type,
 * remark, plugin provider ID, the channel display name, channel tags and every
 * upstream target model ID. `statuses` takes precedence over `status` when it
 * contains at least one entry.
 */
export function filterModelRoutes<T extends SearchableModelRoute>(
  routes: readonly T[],
  options: ModelRouteFilterOptions,
): T[] {
  const needle = options.search?.trim().toLowerCase() ?? '';
  const status = options.status ?? 'all';
  const statusSet = options.statuses && options.statuses.length > 0
    ? new Set<ModelRouteStatusOption>(options.statuses)
    : null;
  const providerId = options.providerId?.trim() ?? '';
  const tag = options.tag?.trim() ?? '';
  const modelType = options.modelType?.trim() ?? '';
  return routes.filter((route) => {
    if (statusSet) {
      if (route.enabled ? !statusSet.has('enabled') : !statusSet.has('disabled')) {
        return false;
      }
    } else {
      if (status === 'enabled' && !route.enabled) {
        return false;
      }
      if (status === 'disabled' && route.enabled) {
        return false;
      }
    }
    if (
      providerId
      && !route.targets.some((target) => target.providerId.trim() === providerId)
    ) {
      return false;
    }
    if (modelType && normalizeModelRouteModelType(route.modelType) !== modelType) {
      return false;
    }
    if (tag) {
      const hasTag = route.targets.some((target) => (
        (options.providerTagsById?.get(target.providerId.trim()) ?? [])
          .some((rawTag) => rawTag.trim() === tag)
      ));
      if (!hasTag) {
        return false;
      }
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
        ...(options.providerTagsById?.get(target.providerId.trim()) ?? []),
      );
    }
    return parts.join(' ').toLowerCase().includes(needle);
  });
}

export interface ModelRouteModelTypeOption {
  modelType: string;
  count: number;
}

/**
 * Distinct model types across routes with their route counts.
 *
 * Output follows {@link MODEL_ROUTE_MODEL_TYPES}; unknown stored values are
 * kept after the built-in order so legacy data stays filterable.
 */
export function collectModelRouteModelTypeOptions(
  routes: ReadonlyArray<{ modelType?: string | null }>,
): ModelRouteModelTypeOption[] {
  const counts = new Map<string, number>();
  for (const route of routes) {
    const modelType = normalizeModelRouteModelType(route.modelType);
    counts.set(modelType, (counts.get(modelType) ?? 0) + 1);
  }
  return Array.from(counts.entries())
    .map(([modelType, count]) => ({ modelType, count }))
    .sort((left, right) => {
      const leftIndex = MODEL_ROUTE_MODEL_TYPES.indexOf(left.modelType as ModelRouteModelType);
      const rightIndex = MODEL_ROUTE_MODEL_TYPES.indexOf(right.modelType as ModelRouteModelType);
      const leftRank = leftIndex === -1 ? MODEL_ROUTE_MODEL_TYPES.length : leftIndex;
      const rightRank = rightIndex === -1 ? MODEL_ROUTE_MODEL_TYPES.length : rightIndex;
      if (leftRank !== rightRank) {
        return leftRank - rightRank;
      }
      return left.modelType.localeCompare(right.modelType);
    });
}

// ---- table columns ----------------------------------------------------------

/** Optional route table columns; select, name and actions stay fixed. */
export type ModelRouteOptionalColumnKey =
  | 'modelId'
  | 'strategy'
  | 'associatedChannels'
  | 'enabled';

export const MODEL_ROUTE_OPTIONAL_COLUMNS: readonly ModelRouteOptionalColumnKey[] = [
  'modelId',
  'strategy',
  'associatedChannels',
  'enabled',
];

export type ModelRouteColumnVisibility = Record<ModelRouteOptionalColumnKey, boolean>;

export const DEFAULT_MODEL_ROUTE_COLUMN_VISIBILITY: ModelRouteColumnVisibility = {
  modelId: true,
  strategy: true,
  associatedChannels: true,
  enabled: true,
};

/** Safely restore persisted visibility; missing or non-boolean fields stay visible. */
export function normalizeModelRouteColumnVisibility(
  raw: unknown,
): ModelRouteColumnVisibility {
  const visibility: ModelRouteColumnVisibility = {
    ...DEFAULT_MODEL_ROUTE_COLUMN_VISIBILITY,
  };
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) {
    return visibility;
  }
  const source = raw as Record<string, unknown>;
  for (const column of MODEL_ROUTE_OPTIONAL_COLUMNS) {
    const value = source[column];
    if (typeof value === 'boolean') {
      visibility[column] = value;
    }
  }
  return visibility;
}

/** Columns the route table lets the user resize; the select column stays fixed. */
export type ModelRouteResizableColumnKey = 'name' | ModelRouteOptionalColumnKey | 'actions';

const MODEL_ROUTE_TABLE_COLUMN_GAP = 10;
const MODEL_ROUTE_TABLE_HORIZONTAL_PADDING = 24;
const MODEL_ROUTE_TABLE_SELECT_TRACK = '24px';
const MODEL_ROUTE_TABLE_SELECT_MIN_WIDTH = 24;

const MODEL_ROUTE_TABLE_COLUMN_DEFS: Readonly<
  Record<ModelRouteResizableColumnKey, ResizableGridColumnDef<ModelRouteResizableColumnKey>>
> = {
  name: { key: 'name', track: 'minmax(140px, 1.15fr)', defaultMinWidth: 140, minWidth: 84 },
  modelId: { key: 'modelId', track: 'minmax(160px, 1.35fr)', defaultMinWidth: 160, minWidth: 88 },
  strategy: { key: 'strategy', track: 'minmax(120px, 0.9fr)', defaultMinWidth: 120, minWidth: 72 },
  associatedChannels: {
    key: 'associatedChannels',
    track: 'minmax(82px, 0.55fr)',
    defaultMinWidth: 82,
    minWidth: 56,
  },
  enabled: { key: 'enabled', track: '48px', defaultMinWidth: 48, minWidth: 38 },
  // Three 28px row actions (sticky sessions / edit / delete) plus gaps.
  actions: { key: 'actions', track: '104px', defaultMinWidth: 104, minWidth: 72 },
};

const MODEL_ROUTE_TABLE_RESIZABLE_COLUMN_DEFS: readonly ResizableGridColumnDef<ModelRouteResizableColumnKey>[] = [
  MODEL_ROUTE_TABLE_COLUMN_DEFS.name,
  ...MODEL_ROUTE_OPTIONAL_COLUMNS.map((column) => MODEL_ROUTE_TABLE_COLUMN_DEFS[column]),
  MODEL_ROUTE_TABLE_COLUMN_DEFS.actions,
];

/** Default width specs for the resizable route-table columns. */
export const MODEL_ROUTE_TABLE_COLUMN_SPECS = buildColumnWidthSpecs(
  MODEL_ROUTE_TABLE_RESIZABLE_COLUMN_DEFS,
);

type ModelRouteGridColumnKey = ModelRouteResizableColumnKey | 'select';

/**
 * Build the route table grid template for the currently visible columns.
 *
 * Hidden columns drop out of both the track list and the minimum width so
 * hiding columns visibly shrinks the table instead of keeping a scrollbar.
 * Custom column widths override the default track of visible resizable columns
 * (clamped to their spec); hidden columns keep their stored width but do not
 * contribute to `minWidth` until they are shown again.
 */
export function buildModelRouteTableGridLayout(
  visibility: ModelRouteColumnVisibility,
  columnWidths?: ColumnWidthsMap<ModelRouteResizableColumnKey>,
): { gridTemplateColumns: string; minWidth: number } {
  const normalized = normalizeModelRouteColumnVisibility(visibility);
  const columns: ResizableGridColumnDef<ModelRouteGridColumnKey>[] = [
    {
      key: 'select',
      track: MODEL_ROUTE_TABLE_SELECT_TRACK,
      minWidth: MODEL_ROUTE_TABLE_SELECT_MIN_WIDTH,
      resizable: false,
    },
    MODEL_ROUTE_TABLE_COLUMN_DEFS.name,
  ];
  for (const column of MODEL_ROUTE_OPTIONAL_COLUMNS) {
    if (normalized[column]) {
      columns.push(MODEL_ROUTE_TABLE_COLUMN_DEFS[column]);
    }
  }
  columns.push(MODEL_ROUTE_TABLE_COLUMN_DEFS.actions);

  return buildResizableGridLayout<ModelRouteGridColumnKey>({
    columns,
    widths: columnWidths,
    gap: MODEL_ROUTE_TABLE_COLUMN_GAP,
    horizontalPadding: MODEL_ROUTE_TABLE_HORIZONTAL_PADDING,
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
 * Order upstream rules the way the router evaluates them: lower priority first,
 * then higher weight within the same priority. Equal priority and weight keep
 * their existing relative order.
 */
export function sortModelRouteTargets<
  T extends Pick<ModelRouteWeightedTarget, 'priority' | 'weight'>,
>(targets: readonly T[]): T[] {
  return [...targets].sort((left, right) => {
    if (left.priority !== right.priority) {
      return left.priority - right.priority;
    }
    return normalizeWeight(right.weight) - normalizeWeight(left.weight);
  });
}

/**
 * Default priority and weight for a newly appended rule.
 *
 * Inherits the last rule so the new entry stays at the bottom under
 * `sortModelRouteTargets` instead of jumping ahead of existing tiers.
 */
export function getNextModelRouteTargetDefaults(
  targets: ReadonlyArray<Pick<ModelRouteWeightedTarget, 'priority' | 'weight'>>,
): { priority: number; weight: number } {
  const last = targets[targets.length - 1];
  if (!last) {
    return { priority: 0, weight: 100 };
  }
  return {
    priority: last.priority,
    weight: normalizeWeight(last.weight),
  };
}

/**
 * Group rules by priority and compute each rule's share of the enabled weight.
 *
 * Disabled rules render at `null` percent and never contribute to the
 * denominator, matching the router's "disabled rules are not selected" rule.
 * An optional `isTargetActive` predicate lets callers exclude rules whose
 * channel can no longer serve traffic (disabled custom channel, no enabled
 * account, removed channel) from the same denominator.
 */
export function computePriorityWeightPreview<T extends ModelRouteWeightedTarget>(
  targets: readonly T[],
  isTargetActive?: (target: T) => boolean,
): Array<ModelRoutePriorityPreviewGroup<T>> {
  const countsTowardWeight = (target: T): boolean => (
    target.enabled && (isTargetActive ? isTargetActive(target) : true)
  );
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
        (sum, target) => (countsTowardWeight(target) ? sum + normalizeWeight(target.weight) : sum),
        0,
      );
      return {
        priority,
        totalEnabledWeight,
        entries: priorityTargets.map((target) => ({
          target,
          percent: countsTowardWeight(target) && totalEnabledWeight > 0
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

/** Where one rule's upstream channel currently stands. */
export type ModelRouteTargetChannelStatus =
  | 'available'
  | 'channel_disabled'
  | 'no_enabled_accounts'
  | 'missing';

/** Where one rule's channel and upstream model currently stand. */
export type ModelRouteTargetStatus = ModelRouteTargetChannelStatus | 'model_missing';

/**
 * Channel lists the router needs to judge whether a rule can serve traffic.
 *
 * Custom channels are accountless: they are usable exactly while enabled, and
 * disappear from the merged provider list when the plugin host is unavailable.
 */
export interface ModelRouteChannelAvailability {
  /** Every channel id currently listed (plugin channels + custom channels). */
  providerIdSet: ReadonlySet<string>;
  /** User-defined channels that are switched off. */
  disabledCustomChannelIds: ReadonlySet<string>;
  /** User-defined channels that are switched on. */
  enabledCustomChannelIds: ReadonlySet<string>;
  /** Signed-in and enabled account counts keyed by plugin provider id. */
  enabledAccountCountByProvider: Readonly<Record<string, number>>;
  /**
   * Live upstream model IDs per channel (model id and apiId). Channels whose
   * model list is unavailable (load error or empty custom channel) are omitted
   * so their rules are never falsely flagged as missing a model.
   */
  providerModelIdsByProvider?: ReadonlyMap<string, ReadonlySet<string>>;
}

/**
 * Build the live model-id index used to detect rules whose upstream model was
 * removed from the channel.
 *
 * Providers with a load error or an empty model list are omitted deliberately:
 * a transient plugin failure or an unconfigured custom channel must not mark
 * every existing rule as `model_missing`.
 */
export function buildModelRouteProviderModelIds(
  providers: ReadonlyArray<Pick<PluginProviderRow, 'id' | 'models' | 'listError'>>,
): Map<string, Set<string>> {
  const result = new Map<string, Set<string>>();
  for (const provider of providers) {
    if (provider.listError?.trim() || provider.models.length === 0) {
      continue;
    }
    const modelIds = new Set<string>();
    for (const model of provider.models) {
      const id = model.id.trim();
      if (id) {
        modelIds.add(id);
      }
      const apiId = model.apiId?.trim();
      if (apiId) {
        modelIds.add(apiId);
      }
    }
    if (modelIds.size > 0) {
      result.set(provider.id, modelIds);
    }
  }
  return result;
}

/**
 * Resolve the availability of one rule's channel.
 *
 * A disabled custom channel is reported as disabled even when it is no longer
 * in the merged list, so the list and pickers can explain why instead of
 * treating it as deleted. Plugin channels need at least one enabled account.
 */
export function resolveModelRouteTargetChannelStatus(
  providerId: string,
  availability: ModelRouteChannelAvailability,
): ModelRouteTargetChannelStatus {
  if (availability.disabledCustomChannelIds.has(providerId)) {
    return 'channel_disabled';
  }
  if (availability.enabledCustomChannelIds.has(providerId)) {
    return 'available';
  }
  if (!availability.providerIdSet.has(providerId)) {
    return 'missing';
  }
  if ((availability.enabledAccountCountByProvider[providerId] ?? 0) > 0) {
    return 'available';
  }
  return 'no_enabled_accounts';
}

/**
 * Resolve the availability of one rule's channel and upstream model.
 *
 * Channel-level problems keep precedence. When the channel is available, an
 * upstream model that is no longer present in the channel's live model list is
 * reported as `model_missing`. Rules without a model id and channels omitted
 * from the model index (load error / empty list) stay `available`.
 */
export function resolveModelRouteTargetStatus(
  target: Pick<ModelRouteTarget, 'providerId'> & { targetModel?: string },
  availability: ModelRouteChannelAvailability,
): ModelRouteTargetStatus {
  const channelStatus = resolveModelRouteTargetChannelStatus(target.providerId, availability);
  if (channelStatus !== 'available') {
    return channelStatus;
  }
  const modelId = target.targetModel?.trim() ?? '';
  if (modelId) {
    const modelIds = availability.providerModelIdsByProvider?.get(target.providerId);
    if (modelIds && !modelIds.has(modelId)) {
      return 'model_missing';
    }
  }
  return 'available';
}

/** Channel display name when a model has a distinct upstream alias. */
function upstreamModelAlias(model: Pick<PluginProviderModel, 'id' | 'name'>): string {
  return model.name && model.name !== model.id ? model.name : '';
}

/**
 * Text shown inside the upstream model AutoComplete for a stored model id.
 *
 * The rule keeps storing the upstream model id; only the input swaps in the
 * channel's display name when the model has one. Models without an alias and
 * free-typed ids render as stored.
 */
export function resolveModelRouteTargetModelInputValue(
  targetModel: string,
  models: ReadonlyArray<Pick<PluginProviderModel, 'id' | 'name'>>,
): string {
  if (!targetModel) {
    return '';
  }
  const matched = models.find((model) => model.id === targetModel);
  return matched ? upstreamModelAlias(matched) || targetModel : targetModel;
}

/**
 * Map upstream model input text back to the stored upstream model id.
 *
 * Picking an option or typing the exact id keeps the id; typing the exact
 * alias resolves to its model id so the stored rule and right-hand preview
 * never keep an alias as if it were an id. Any other text stays as typed.
 */
export function resolveModelRouteTargetModelIdFromInput(
  inputText: string,
  models: ReadonlyArray<Pick<PluginProviderModel, 'id' | 'name'>>,
): string {
  if (!inputText) {
    return '';
  }
  if (models.some((model) => model.id === inputText)) {
    return inputText;
  }
  const byAlias = models.find((model) => upstreamModelAlias(model) === inputText);
  return byAlias ? byAlias.id : inputText;
}

export interface ModelRouteChannelAvailabilityCounts {
  /** Distinct channels of enabled rules that can currently serve traffic. */
  availableCount: number;
  /** Distinct channels of enabled rules that are disabled or unusable. */
  unavailableChannelCount: number;
}

/**
 * Count distinct channels of enabled rules by availability.
 *
 * Duplicate rules pointing at the same channel count once, and disabled rules
 * are ignored entirely: they never reach the router, so they must not inflate
 * either side of the list badge. `available` and `unavailable` are mutually
 * exclusive per channel: a channel with at least one available rule counts as
 * available even if another rule on the same channel points at a removed model.
 */
export function countRouteChannelAvailability(
  targets: ReadonlyArray<Pick<ModelRouteTarget, 'providerId' | 'enabled'> & { targetModel?: string }>,
  availability: ModelRouteChannelAvailability,
): ModelRouteChannelAvailabilityCounts {
  const available = new Set<string>();
  const unavailable = new Set<string>();
  for (const target of targets) {
    if (!target.enabled) {
      continue;
    }
    if (resolveModelRouteTargetStatus(target, availability) === 'available') {
      available.add(target.providerId);
      unavailable.delete(target.providerId);
    } else if (!available.has(target.providerId)) {
      unavailable.add(target.providerId);
    }
  }
  return {
    availableCount: available.size,
    unavailableChannelCount: unavailable.size,
  };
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

/** models.dev provider IDs mapped onto a built-in developer when the ID is generic. */
const CATALOG_PROVIDER_DEVELOPER: Readonly<Record<string, ModelRouteDeveloper>> = {
  anthropic: 'anthropic',
  openai: 'openai',
  google: 'google',
  'google-vertex': 'google',
  'google-vertex-anthropic': 'anthropic',
  deepseek: 'deepseek',
  alibaba: 'qwen',
  'alibaba-cn': 'qwen',
  'alibaba-coding-plan': 'qwen',
  'alibaba-coding-plan-cn': 'qwen',
  zhipuai: 'zhipu',
  'zhipuai-coding-plan': 'zhipu',
  zai: 'zhipu',
  'zai-coding-plan': 'zhipu',
  moonshotai: 'kimi',
  'moonshotai-cn': 'kimi',
  'kimi-for-coding': 'kimi',
  xai: 'xai',
  minimax: 'minimax',
  'minimax-cn': 'minimax',
  'minimax-coding-plan': 'minimax',
  'minimax-cn-coding-plan': 'minimax',
  meta: 'meta',
  mistral: 'mistral',
  stepfun: 'step',
  bytedance: 'bytedance',
  volcengine: 'bytedance',
  ark: 'bytedance',
  tencent: 'tencent',
  'tencent-tokenhub': 'tencent',
  'tencent-coding-plan': 'tencent',
  xiaomi: 'xiaomi',
  'xiaomi-token-plan-ams': 'xiaomi',
  'xiaomi-token-plan-cn': 'xiaomi',
  'xiaomi-token-plan-sgp': 'xiaomi',
  nvidia: 'nvidia',
  cohere: 'cohere',
  jina: 'jina',
  voyage: 'voyage',
  'black-forest-labs': 'bfl',
  bfl: 'bfl',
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

/** One preset as offered by the model-route editor, with its route kind resolved. */
export interface ModelRoutePresetModel extends PresetModel {
  developer: ModelRouteDeveloper;
  modelType: ModelRouteModelType;
  /** Additional kinds this preset serves, e.g. `decider` for `decisions`. */
  compatibleModelTypes?: readonly ModelRouteModelType[];
}

/** Minimal preset shape needed to infer a route model type. */
export type PresetModelTypeSource = Partial<PresetModel> & {
  id: string;
  modelType?: string;
};

/**
 * Infer a preset's route model type.
 *
 * An explicit supported `modelType` wins. Otherwise a non-text output modality
 * is decisive; text-output presets fall back to ID keywords so embeddings,
 * rerankers, audio and media generators are recognized without guessing.
 */
export function inferPresetModelType(preset: PresetModelTypeSource): ModelRouteModelType {
  const explicit = preset.modelType?.trim().toLowerCase();
  if (explicit && isBuiltinModelRouteModelType(explicit)) {
    return explicit;
  }
  const normalizedId = preset.id.trim().toLowerCase();
  const outputs = new Set(
    (preset.modalities?.output ?? [])
      .map((modality) => modality.trim().toLowerCase())
      .filter(Boolean),
  );
  if (outputs.has('video')) {
    return 'video';
  }
  if (outputs.has('image')) {
    return 'image';
  }
  if (outputs.has('audio')) {
    return 'audio';
  }
  if (normalizedId.includes('rerank') || normalizedId.includes('colbert')) {
    return 'rerank';
  }
  if (
    normalizedId.includes('embed')
    || normalizedId.includes('bge-')
    || normalizedId.includes('voyage-')
    || normalizedId.includes('jina-clip')
  ) {
    return 'embedding';
  }
  if (
    normalizedId.includes('tts')
    || normalizedId.includes('whisper')
    || normalizedId.includes('transcribe')
    || normalizedId.includes('asr')
    || normalizedId.includes('speech')
    || normalizedId.includes('voxtral')
    || normalizedId.includes('realtime')
    || normalizedId.includes('audio')
    || normalizedId.includes('live-translate')
    || normalizedId.includes('live-preview')
    || normalizedId.includes('magpie')
  ) {
    return 'audio';
  }
  if (
    normalizedId.includes('sora')
    || normalizedId.includes('veo')
    || normalizedId.includes('seedance')
    || normalizedId.includes('cogvideo')
    || normalizedId.includes('hailuo')
    || normalizedId.includes('t2v')
    || normalizedId.includes('i2v')
    || normalizedId.includes('cosmos-transfer')
    || normalizedId.includes('video')
  ) {
    return 'video';
  }
  if (
    normalizedId.includes('image')
    || normalizedId.includes('dall-e')
    || normalizedId.includes('imagen')
    || normalizedId.includes('seedream')
    || normalizedId.includes('cogview')
    || normalizedId.includes('flux-')
    || normalizedId.includes('flux.')
    || normalizedId.includes('wanx')
    || normalizedId.includes('t2i')
  ) {
    return 'image';
  }
  return 'chat';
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

function resolveCatalogModelDeveloper(model: CatalogPresetModel): ModelRouteDeveloper {
  const family = inferModelFamily(model.id);
  if (family !== 'other') {
    return family;
  }
  const provider = CATALOG_PROVIDER_DEVELOPER[model.providerId.trim().toLowerCase()];
  return provider ?? 'other';
}

/** L1 curated presets → curated non-chat presets → L2 models.dev catalog. */
function collectModelRoutePresetCandidates(
  presetModelsByNpm: Record<string, PresetModel[]>,
  catalogModels: readonly CatalogPresetModel[] = [],
): ModelRoutePresetModel[] {
  const seen = new Set<string>();
  const collected: ModelRoutePresetModel[] = [];
  const push = (key: string, preset: ModelRoutePresetModel) => {
    if (!key || seen.has(key)) {
      return;
    }
    seen.add(key);
    collected.push(preset);
  };

  for (const [npm, presets] of Object.entries(presetModelsByNpm)) {
    for (const preset of presets ?? []) {
      const key = preset.id.trim().toLowerCase();
      const nonChatOverride = findCuratedNonChatPresetById(key);
      if (nonChatOverride) {
        // Curated non-chat metadata fully owns shared IDs; never leak L1 chat
        // capabilities such as reasoning/tool_call/attachment/variants.
        push(key, nonChatOverride);
      } else {
        push(key, {
          ...preset,
          developer: inferPresetModelDeveloper(preset, npm),
          modelType: inferPresetModelType(preset),
        });
      }
    }
  }

  for (const preset of NON_CHAT_PRESET_MODELS) {
    push(preset.id.trim().toLowerCase(), preset);
  }

  for (const model of catalogModels) {
    const key = model.id.trim().toLowerCase();
    if (!key || seen.has(key)) {
      continue;
    }
    push(key, {
      ...model,
      developer: resolveCatalogModelDeveloper(model),
      modelType: inferPresetModelType(model),
    });
  }

  return collected;
}

/** Options narrowing the model-route editor's preset pick-list. */
export interface CollectModelRoutePresetsOptions {
  developer?: string;
  modelType?: ModelRouteModelType;
  catalogModels?: readonly CatalogPresetModel[];
}

/**
 * Merge L1 presets, curated non-chat presets and the L2 catalog into one
 * ordered, deduped pick-list.
 *
 * A built-in developer filters by exact developer; empty or custom developers
 * list every preset. A non-chat `modelType` keeps matching presets (including
 * `compatibleModelTypes`, e.g. `decider` for `decisions`); a missing or `chat`
 * type keeps every kind so users can search non-chat models before changing
 * the type.
 */
export function collectModelRoutePresets(
  presetModelsByNpm: Record<string, PresetModel[]>,
  options: CollectModelRoutePresetsOptions = {},
): ModelRoutePresetModel[] {
  const requestedDeveloper = options.developer?.trim().toLowerCase() ?? '';
  const filterDeveloper = requestedDeveloper && isBuiltinModelRouteDeveloper(requestedDeveloper)
    ? requestedDeveloper
    : '';
  const requestedModelType = options.modelType;
  const filterModelType = requestedModelType && requestedModelType !== 'chat'
    ? requestedModelType
    : '';
  return collectModelRoutePresetCandidates(presetModelsByNpm, options.catalogModels)
    .filter((preset) => {
      if (filterDeveloper && preset.developer !== filterDeveloper) {
        return false;
      }
      if (
        filterModelType
        && preset.modelType !== filterModelType
        && !preset.compatibleModelTypes?.includes(filterModelType)
      ) {
        return false;
      }
      return true;
    });
}

/** Exact (case-insensitive) preset lookup: curated non-chat / L1, then L2. */
export function findModelRoutePresetById(
  modelId: string,
  presetModelsByNpm: Record<string, PresetModel[]>,
  catalogModels: readonly CatalogPresetModel[] = [],
): ModelRoutePresetModel | undefined {
  const key = modelId.trim().toLowerCase();
  if (!key) {
    return undefined;
  }
  const nonChat = findCuratedNonChatPresetById(key);
  if (nonChat) {
    return nonChat;
  }
  for (const [npm, presets] of Object.entries(presetModelsByNpm)) {
    for (const preset of presets ?? []) {
      if (preset.id.trim().toLowerCase() !== key) {
        continue;
      }
      return {
        ...preset,
        developer: inferPresetModelDeveloper(preset, npm),
        modelType: inferPresetModelType(preset),
      };
    }
  }
  for (const model of catalogModels) {
    if (model.id.trim().toLowerCase() !== key) {
      continue;
    }
    return {
      ...model,
      developer: resolveCatalogModelDeveloper(model),
      modelType: inferPresetModelType(model),
    };
  }
  return undefined;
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
  preferredModelType?: ModelRouteModelType,
): PresetModelRouteFields {
  const routePreset = preset as Partial<ModelRoutePresetModel>;
  const explicitDeveloper = typeof routePreset.developer === 'string'
    ? routePreset.developer.trim()
    : '';
  const inferredDeveloper = explicitDeveloper || inferModelFamily(preset.id);
  const normalizedDeveloper = normalizeDeveloperName(inferredDeveloper);
  const fallback = fallbackDeveloper?.trim();
  const developer = normalizedDeveloper !== 'other'
    ? normalizedDeveloper
    : fallback || 'other';
  const modelType = preferredModelType
    && routePreset.compatibleModelTypes?.includes(preferredModelType)
    ? preferredModelType
    : inferPresetModelType(preset);
  const explicitVision = Boolean((preset as Partial<NonChatPresetModel>).vision);
  const inputModalities = preset.modalities?.input?.length
    ? [...preset.modalities.input]
    : ['text'];
  const outputModalities = preset.modalities?.output?.length
    ? [...preset.modalities.output]
    : ['text'];
  return {
    modelId: preset.id,
    displayName: preset.name?.trim() || preset.id,
    developer,
    modelType,
    modelCard: {
      contextLimit: preset.contextLimit ?? null,
      maxOutputTokens: preset.outputLimit ?? null,
      toolCall: Boolean(preset.tool_call),
      vision: explicitVision || Boolean(preset.attachment) || inputModalities.includes('image'),
      reasoning: Boolean(preset.reasoning),
      reasoningEfforts: collectPresetReasoningEfforts(preset.variants),
      temperature: modelType === 'chat' ? preset.temperature !== false : Boolean(preset.temperature),
      inputModalities,
      outputModalities,
    },
  };
}

// ---- target conditions ------------------------------------------------------

/** Request formats this gateway exposes; the raw value is stored as-is. */
export const MODEL_ROUTE_REQUEST_FORMATS = [
  'openai/chat_completions',
  'openai/responses',
  'openai/responses_compact',
  'anthropic/messages',
  'gemini/contents',
] as const;

export type ModelRouteRequestFormat = (typeof MODEL_ROUTE_REQUEST_FORMATS)[number];

/** Header names suggested by the editor; custom names stay allowed. */
export const MODEL_ROUTE_HEADER_SUGGESTIONS = [
  'User-Agent',
  'X-Model',
  'X-Request-Id',
  'X-Trace-Id',
  'Accept',
  'Accept-Language',
  'Content-Type',
  'Origin',
  'Referer',
  'X-Session-Id',
] as const;

/** Editable field keys; `request_header` expands to `request_header.<Name>`. */
export const MODEL_ROUTE_CONDITION_FIELD_KEYS = [
  'prompt_tokens',
  'stream',
  'has_image',
  'has_video',
  'has_document',
  'has_audio',
  'request_format',
  'reasoning_effort',
  'daily_time',
  'request_header',
] as const;

export type ModelRouteConditionFieldKey = (typeof MODEL_ROUTE_CONDITION_FIELD_KEYS)[number];

/** `HH:mm-HH:mm` on a 24-hour clock. */
export const MODEL_ROUTE_DAILY_TIME_PATTERN =
  /^([01]\d|2[0-3]):[0-5]\d-([01]\d|2[0-3]):[0-5]\d$/;

const REQUEST_HEADER_FIELD_PREFIX = 'request_header.';

const MODEL_ROUTE_REQUEST_FORMAT_SET: ReadonlySet<string> =
  new Set(MODEL_ROUTE_REQUEST_FORMATS);

const MODEL_ROUTE_CONDITION_OPERATORS: Readonly<
  Record<ModelRouteConditionFieldKey, readonly ModelRouteConditionOperator[]>
> = {
  prompt_tokens: ['lt', 'lte', 'gt', 'gte', 'eq', 'ne'],
  stream: ['eq', 'ne'],
  has_image: ['eq', 'ne'],
  has_video: ['eq', 'ne'],
  has_document: ['eq', 'ne'],
  has_audio: ['eq', 'ne'],
  request_format: ['eq', 'ne'],
  reasoning_effort: ['eq', 'ne'],
  daily_time: ['within', 'not_within'],
  request_header: ['eq', 'ne', 'contains', 'not_contains', 'start_with', 'end_with'],
};

/** Value accepted while editing; `null` means the input is currently empty. */
export type ModelRouteConditionDraftValue = string | number | boolean | null;

/** One editable condition row. `headerName` only applies to request headers. */
export interface ModelRouteConditionDraft {
  field: ModelRouteConditionFieldKey;
  headerName: string;
  operator: ModelRouteConditionOperator;
  value: ModelRouteConditionDraftValue;
}

/**
 * Editor state for one rule's condition gate.
 *
 * `nested` marks a stored tree this single-group editor cannot represent
 * (nested groups or an unknown field). `original` is passed through unchanged
 * until the user explicitly converts it to a single group.
 */
export interface ModelRouteTargetWhenDraft {
  enabled: boolean;
  logic: ModelRouteConditionLogic;
  conditions: ModelRouteConditionDraft[];
  nested: boolean;
  original: ModelRouteCondition | null;
}

export type ModelRouteTargetWhenValidationErrorCode =
  | 'noConditions'
  | 'operator'
  | 'promptTokens'
  | 'boolean'
  | 'requestFormat'
  | 'reasoningEffort'
  | 'dailyTimeFormat'
  | 'dailyTimeRange'
  | 'headerName'
  | 'headerValue';

export interface ModelRouteTargetWhenValidationError {
  code: ModelRouteTargetWhenValidationErrorCode;
  /** Zero-based index of the offending row; absent for group-level errors. */
  index?: number;
}

/** Blank draft used for a new rule and for rules without a saved gate. */
export function createEmptyModelRouteTargetWhenDraft(): ModelRouteTargetWhenDraft {
  return {
    enabled: false,
    logic: 'and',
    conditions: [],
    nested: false,
    original: null,
  };
}

function isModelRouteConditionFieldKey(value: string): value is ModelRouteConditionFieldKey {
  return (MODEL_ROUTE_CONDITION_FIELD_KEYS as readonly string[]).includes(value);
}

/** Map a stored field (`request_header.<Name>`) to the editor's field key. */
export function getModelRouteConditionFieldKey(
  field?: string | null,
): ModelRouteConditionFieldKey | null {
  const trimmed = field?.trim() ?? '';
  if (!trimmed) {
    return null;
  }
  if (trimmed === 'request_header' || trimmed.startsWith(REQUEST_HEADER_FIELD_PREFIX)) {
    return 'request_header';
  }
  return isModelRouteConditionFieldKey(trimmed) ? trimmed : null;
}

function getRequestHeaderName(field?: string | null): string {
  const trimmed = field?.trim() ?? '';
  return trimmed.startsWith(REQUEST_HEADER_FIELD_PREFIX)
    ? trimmed.slice(REQUEST_HEADER_FIELD_PREFIX.length).trim()
    : '';
}

/** Operators the editor offers for one field, in display order. */
export function getAllowedOperatorsForConditionField(
  field: ModelRouteConditionFieldKey,
): ModelRouteConditionOperator[] {
  return [...MODEL_ROUTE_CONDITION_OPERATORS[field]];
}

/** A fresh row when the user picks (or adds) a field. */
export function getDefaultConditionItemForField(
  field: ModelRouteConditionFieldKey,
): ModelRouteConditionDraft {
  switch (field) {
    case 'prompt_tokens':
      return { field, headerName: '', operator: 'lt', value: null };
    case 'stream':
    case 'has_image':
    case 'has_video':
    case 'has_document':
    case 'has_audio':
      return { field, headerName: '', operator: 'eq', value: true };
    case 'request_format':
      return {
        field,
        headerName: '',
        operator: 'eq',
        value: 'openai/chat_completions',
      };
    case 'reasoning_effort':
      return { field, headerName: '', operator: 'eq', value: 'high' };
    case 'daily_time':
      return { field, headerName: '', operator: 'within', value: '09:00-18:00' };
    default:
      return { field: 'request_header', headerName: '', operator: 'eq', value: '' };
  }
}

/**
 * True when a stored tree contains a group below the root.
 *
 * The editor owns exactly one group of leaf conditions, so anything deeper is
 * preserved read-only instead of being flattened implicitly.
 */
export function isNestedModelRouteCondition(
  condition?: ModelRouteCondition | null,
): boolean {
  if (!condition || condition.type !== 'group') {
    return false;
  }
  return (condition.conditions ?? []).some(
    (nested) => nested.type === 'group' || isNestedModelRouteCondition(nested),
  );
}

function draftConditionFromStoredCondition(
  condition: ModelRouteCondition,
): ModelRouteConditionDraft | null {
  const field = getModelRouteConditionFieldKey(condition.field);
  if (!field) {
    return null;
  }
  const fallback = getDefaultConditionItemForField(field);
  const operator = getAllowedOperatorsForConditionField(field)
    .find((candidate) => candidate === condition.operator) ?? fallback.operator;
  const headerName = field === 'request_header' ? getRequestHeaderName(condition.field) : '';
  let value: ModelRouteConditionDraftValue = fallback.value;
  switch (field) {
    case 'prompt_tokens':
      if (typeof condition.value === 'number') {
        value = condition.value;
      }
      break;
    case 'stream':
    case 'has_image':
    case 'has_video':
    case 'has_document':
    case 'has_audio':
      if (typeof condition.value === 'boolean') {
        value = condition.value;
      }
      break;
    default:
      if (typeof condition.value === 'string') {
        value = condition.value;
      }
  }
  return { field, headerName, operator, value };
}

/** Convert a stored gate into editor state. */
export function draftFromTargetWhen(
  when?: ModelRouteTargetWhen | null,
): ModelRouteTargetWhenDraft {
  const enabled = Boolean(when?.enabled);
  const condition = when?.condition ?? null;
  if (!condition) {
    return { ...createEmptyModelRouteTargetWhenDraft(), enabled };
  }
  const logic: ModelRouteConditionLogic = condition.logic === 'or' ? 'or' : 'and';
  const preserve = (): ModelRouteTargetWhenDraft => ({
    enabled,
    logic,
    conditions: [],
    nested: true,
    original: condition,
  });
  if (isNestedModelRouteCondition(condition)) {
    return preserve();
  }
  const leafConditions = condition.type === 'group'
    ? condition.conditions ?? []
    : [condition];
  const conditions: ModelRouteConditionDraft[] = [];
  for (const leaf of leafConditions) {
    if (leaf.type === 'group') {
      return preserve();
    }
    const item = draftConditionFromStoredCondition(leaf);
    if (!item) {
      return preserve();
    }
    conditions.push(item);
  }
  return { enabled, logic, conditions, nested: false, original: null };
}

function isValidDailyTimeRange(value: string): boolean {
  const trimmed = value.trim();
  if (!MODEL_ROUTE_DAILY_TIME_PATTERN.test(trimmed)) {
    return false;
  }
  const [start, end] = trimmed.split('-');
  return start !== end;
}

function isValidRequestHeaderName(name: string): boolean {
  const trimmed = name.trim();
  return trimmed.length > 0 && !/[\s:\u0000-\u001f\u007f]/.test(trimmed);
}

function isCompleteConditionDraftItem(item: ModelRouteConditionDraft): boolean {
  if (!getAllowedOperatorsForConditionField(item.field).includes(item.operator)) {
    return false;
  }
  switch (item.field) {
    case 'prompt_tokens':
      return typeof item.value === 'number'
        && Number.isInteger(item.value)
        && item.value >= 0;
    case 'stream':
    case 'has_image':
    case 'has_video':
    case 'has_document':
    case 'has_audio':
      return typeof item.value === 'boolean';
    case 'request_format':
      return typeof item.value === 'string' && MODEL_ROUTE_REQUEST_FORMAT_SET.has(item.value);
    case 'reasoning_effort':
      return typeof item.value === 'string' && item.value.trim().length > 0;
    case 'daily_time':
      return typeof item.value === 'string' && isValidDailyTimeRange(item.value);
    default:
      return isValidRequestHeaderName(item.headerName)
        && typeof item.value === 'string'
        && item.value.trim().length > 0;
  }
}

function conditionFromDraftItem(
  item: ModelRouteConditionDraft,
): ModelRouteCondition | null {
  if (!isCompleteConditionDraftItem(item)) {
    return null;
  }
  const field = item.field === 'request_header'
    ? `${REQUEST_HEADER_FIELD_PREFIX}${item.headerName.trim()}`
    : item.field;
  let value: string | number | boolean;
  if (item.field === 'prompt_tokens') {
    value = Number(item.value);
  } else if (typeof item.value === 'string') {
    value = item.value.trim();
  } else {
    value = Boolean(item.value);
  }
  return { type: 'condition', field, operator: item.operator, value };
}

/**
 * Serialize editor state for the upsert payload.
 *
 * Incomplete rows are dropped. An empty gate becomes `null`, while a disabled
 * gate with a usable draft still sends its condition so it can be toggled on
 * later without retyping. Nested trees round-trip untouched.
 */
export function targetWhenFromDraft(
  draft: ModelRouteTargetWhenDraft,
): ModelRouteTargetWhen | null {
  if (draft.nested) {
    if (!draft.enabled && !draft.original) {
      return null;
    }
    return { enabled: draft.enabled, condition: draft.original };
  }
  const conditions = draft.conditions
    .map(conditionFromDraftItem)
    .filter((item): item is ModelRouteCondition => item !== null);
  if (!draft.enabled && conditions.length === 0) {
    return null;
  }
  return {
    enabled: draft.enabled,
    condition: conditions.length > 0
      ? { type: 'group', logic: draft.logic, conditions }
      : null,
  };
}

/** Collect every leaf condition in display order, dropping group wrappers. */
export function flattenModelRouteConditions(
  condition?: ModelRouteCondition | null,
): ModelRouteCondition[] {
  if (!condition) {
    return [];
  }
  if (condition.type === 'group') {
    return (condition.conditions ?? []).flatMap(
      (nested) => flattenModelRouteConditions(nested),
    );
  }
  return [condition];
}

/** Number of leaf conditions, including those inside preserved nested groups. */
export function countModelRouteConditions(
  condition?: ModelRouteCondition | null,
): number {
  return flattenModelRouteConditions(condition).length;
}

/**
 * Explicit user action for a nested tree: flatten every leaf into one group.
 *
 * Unknown fields are dropped because the single-group editor cannot represent
 * them; the caller only offers this after the user confirms the conversion.
 */
export function convertModelRouteTargetWhenDraftToSingleGroup(
  draft: ModelRouteTargetWhenDraft,
): ModelRouteTargetWhenDraft {
  if (!draft.nested) {
    return draft;
  }
  const conditions = flattenModelRouteConditions(draft.original)
    .map((condition) => draftConditionFromStoredCondition(condition))
    .filter((item): item is ModelRouteConditionDraft => item !== null);
  return {
    enabled: draft.enabled,
    logic: draft.logic,
    conditions,
    nested: false,
    original: null,
  };
}

/** Localized field label; request-header fields share one label. */
export function modelRouteConditionFieldLabel(
  field: string | undefined,
  t: TFunction,
): string {
  const key = getModelRouteConditionFieldKey(field);
  if (!key) {
    return field?.trim() ?? '';
  }
  switch (key) {
    case 'prompt_tokens':
      return t('plugins.routes.conditions.fields.promptTokens');
    case 'stream':
      return t('plugins.routes.conditions.fields.stream');
    case 'has_image':
      return t('plugins.routes.conditions.fields.hasImage');
    case 'has_video':
      return t('plugins.routes.conditions.fields.hasVideo');
    case 'has_document':
      return t('plugins.routes.conditions.fields.hasDocument');
    case 'has_audio':
      return t('plugins.routes.conditions.fields.hasAudio');
    case 'request_format':
      return t('plugins.routes.conditions.fields.requestFormat');
    case 'reasoning_effort':
      return t('plugins.routes.conditions.fields.reasoningEffort');
    case 'daily_time':
      return t('plugins.routes.conditions.fields.dailyTime');
    default:
      return t('plugins.routes.conditions.fields.requestHeader');
  }
}

/** Localized operator label; unknown stored values pass through. */
export function modelRouteConditionOperatorLabel(
  operator: string | undefined,
  t: TFunction,
): string {
  switch (operator) {
    case 'lt':
      return t('plugins.routes.conditions.operators.lt');
    case 'lte':
      return t('plugins.routes.conditions.operators.lte');
    case 'gt':
      return t('plugins.routes.conditions.operators.gt');
    case 'gte':
      return t('plugins.routes.conditions.operators.gte');
    case 'eq':
      return t('plugins.routes.conditions.operators.eq');
    case 'ne':
      return t('plugins.routes.conditions.operators.ne');
    case 'within':
      return t('plugins.routes.conditions.operators.within');
    case 'not_within':
      return t('plugins.routes.conditions.operators.notWithin');
    case 'contains':
      return t('plugins.routes.conditions.operators.contains');
    case 'not_contains':
      return t('plugins.routes.conditions.operators.notContains');
    case 'start_with':
      return t('plugins.routes.conditions.operators.startWith');
    case 'end_with':
      return t('plugins.routes.conditions.operators.endWith');
    default:
      return operator?.trim() ?? '';
  }
}

export function modelRouteConditionBooleanLabel(value: boolean, t: TFunction): string {
  return value
    ? t('plugins.routes.conditions.values.yes')
    : t('plugins.routes.conditions.values.no');
}

function formatConditionLeaf(condition: ModelRouteCondition, t: TFunction): string {
  const field = condition.field ?? '';
  const fieldLabel = modelRouteConditionFieldLabel(field, t);
  // Select labels keep the symbolic form (`< 小于`); summaries read better
  // without repeating the symbol before the localized comparison.
  const operatorLabel = modelRouteConditionOperatorLabel(condition.operator, t)
    .replace(/^[<>=!]+\s+/, '');
  if (!fieldLabel || !operatorLabel) {
    return '';
  }
  const rawValue = condition.value;
  const valueLabel = typeof rawValue === 'boolean'
    ? modelRouteConditionBooleanLabel(rawValue, t)
    : rawValue == null
      ? ''
      : String(rawValue);
  if (getModelRouteConditionFieldKey(field) === 'request_header') {
    const headerName = getRequestHeaderName(field);
    return `${fieldLabel} ${headerName} ${operatorLabel} ${valueLabel}`.trim();
  }
  return `${fieldLabel} ${operatorLabel} ${valueLabel}`.trim();
}

function formatConditionNode(condition: ModelRouteCondition, t: TFunction): string {
  if (condition.type !== 'group') {
    return formatConditionLeaf(condition, t);
  }
  const logicLabel = condition.logic === 'or'
    ? t('plugins.routes.conditions.logicOr')
    : t('plugins.routes.conditions.logicAnd');
  const parts = (condition.conditions ?? [])
    .map((nested) => formatConditionNode(nested, t))
    .filter((part) => part.length > 0);
  const joined = parts.join(` ${logicLabel} `);
  return parts.length > 1 ? `(${joined})` : joined;
}

/**
 * Human-readable condition summary used by tooltips.
 *
 * The root group is joined without parentheses; nested groups keep them so the
 * logic precedence stays visible.
 */
export function formatModelRouteConditionSummary(
  condition: ModelRouteCondition | null | undefined,
  t: TFunction,
): string {
  if (!condition) {
    return '';
  }
  if (condition.type !== 'group') {
    return formatConditionLeaf(condition, t);
  }
  const logicLabel = condition.logic === 'or'
    ? t('plugins.routes.conditions.logicOr')
    : t('plugins.routes.conditions.logicAnd');
  return (condition.conditions ?? [])
    .map((nested) => formatConditionNode(nested, t))
    .filter((part) => part.length > 0)
    .join(` ${logicLabel} `);
}

/**
 * Validate an enabled gate.
 *
 * A disabled gate is always valid because its draft is retained for later.
 * The first offending row is returned so the editor can focus the exact
 * condition and show a specific message.
 */
export function validateModelRouteTargetWhen(
  draft: ModelRouteTargetWhenDraft,
): ModelRouteTargetWhenValidationError | null {
  if (draft.nested) {
    if (draft.enabled && !draft.original) {
      return { code: 'noConditions' };
    }
    return null;
  }
  if (!draft.enabled) {
    return null;
  }
  if (draft.conditions.length === 0) {
    return { code: 'noConditions' };
  }
  for (let index = 0; index < draft.conditions.length; index += 1) {
    const item = draft.conditions[index];
    if (!getAllowedOperatorsForConditionField(item.field).includes(item.operator)) {
      return { code: 'operator', index };
    }
    switch (item.field) {
      case 'prompt_tokens':
        if (
          typeof item.value !== 'number'
          || !Number.isInteger(item.value)
          || item.value < 0
        ) {
          return { code: 'promptTokens', index };
        }
        break;
      case 'stream':
      case 'has_image':
      case 'has_video':
      case 'has_document':
      case 'has_audio':
        if (typeof item.value !== 'boolean') {
          return { code: 'boolean', index };
        }
        break;
      case 'request_format':
        if (
          typeof item.value !== 'string'
          || !MODEL_ROUTE_REQUEST_FORMAT_SET.has(item.value)
        ) {
          return { code: 'requestFormat', index };
        }
        break;
      case 'reasoning_effort':
        if (typeof item.value !== 'string' || item.value.trim().length === 0) {
          return { code: 'reasoningEffort', index };
        }
        break;
      case 'daily_time': {
        const trimmed = typeof item.value === 'string' ? item.value.trim() : '';
        if (!MODEL_ROUTE_DAILY_TIME_PATTERN.test(trimmed)) {
          return { code: 'dailyTimeFormat', index };
        }
        const [start, end] = trimmed.split('-');
        if (start === end) {
          return { code: 'dailyTimeRange', index };
        }
        break;
      }
      case 'request_header':
        if (!isValidRequestHeaderName(item.headerName)) {
          return { code: 'headerName', index };
        }
        if (typeof item.value !== 'string' || item.value.trim().length === 0) {
          return { code: 'headerValue', index };
        }
        break;
    }
  }
  return null;
}

// ---- virtual model router provider row --------------------------------------

/** Project one enabled route into the provider model the CLI import reads. */
function modelRouterProviderModel(route: PluginModelRouteRecord): PluginProviderModel {
  const card = normalizeModelRouteCard(route.modelCard);
  return {
    id: route.modelId,
    name: route.displayName.trim() || route.modelId,
    npm: '@ai-sdk/openai-compatible',
    url: '',
    apiId: route.modelId,
    context: card.contextLimit ?? 0,
    input: 0,
    output: card.maxOutputTokens ?? 0,
    reasoning: card.reasoning,
    image: card.vision,
    imageSaid: true,
    inputs: card.inputModalities,
    inputsSaid: true,
    outputs: card.outputModalities,
    outputsSaid: true,
    temperature: card.temperature,
    released: '',
    variants: [],
    free: false,
    rate: 0,
    rateWas: 0,
    fast: false,
    serviceTiers: [],
    decides: false,
    searches: false,
    also: [],
  };
}

/**
 * Build the virtual `model-router` provider row used by the import dialog.
 *
 * Only routes that are enabled and still have at least one enabled upstream
 * rule are exposed: the rest never reach the router, so importing them would
 * produce a CLI model that always 404s. Route order is preserved. With no
 * importable route the row is omitted entirely (`null`) so the dialog does not
 * offer an empty channel. Values mirror the virtual row the routes view builds.
 */
export function buildModelRouterProviderRow(
  routerName: string,
  routes: readonly PluginModelRouteRecord[],
): PluginProviderRow | null {
  const enabledRoutes = routes.filter((route) => (
    route.enabled && route.targets.some((target) => target.enabled)
  ));
  if (enabledRoutes.length === 0) {
    return null;
  }
  return {
    id: MODEL_ROUTER_PROVIDER_ID,
    spec: MODEL_ROUTER_PLUGIN_SPEC,
    name: routerName,
    npm: '@ai-sdk/openai-compatible',
    api: '',
    methods: [],
    single: false,
    icon: '',
    usage: false,
    checkin: false,
    calls: false,
    renews: false,
    renewLead: 0,
    rotating: false,
    options: [],
    signedIn: false,
    authType: '',
    accountId: '',
    fellBack: false,
    listError: '',
    accounts: [],
    models: enabledRoutes.map(modelRouterProviderModel),
  };
}

/** Retry-related gateway fields shown read-only in the router settings modal. */
export interface ModelRouterGatewayRetrySettings {
  per_provider_retry_count: number;
  max_retry_count: number;
  retry_interval_secs: number;
  rate_limit_retry_budget_secs: number;
}

/**
 * Compact read-only summary of the gateway retry policy for the model router
 * settings modal. The router keeps no retry knobs of its own; this mirrors the
 * values the gateway will apply so users know where they are configured.
 */
export function formatModelRouterRetrySummary(
  gatewaySettings: ModelRouterGatewayRetrySettings,
  t: TFunction,
): string {
  const retryCounts = {
    perProvider: gatewaySettings.per_provider_retry_count,
    maxRetry: gatewaySettings.max_retry_count,
    interval: gatewaySettings.retry_interval_secs,
  };
  if (gatewaySettings.rate_limit_retry_budget_secs > 0) {
    return t('plugins.routes.settings.retrySummary', {
      ...retryCounts,
      budget: gatewaySettings.rate_limit_retry_budget_secs,
    });
  }
  return t('plugins.routes.settings.retrySummaryBudgetDisabled', retryCounts);
}
