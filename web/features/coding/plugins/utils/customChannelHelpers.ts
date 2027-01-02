/**
 * Pure helpers behind the custom-channel UI.
 *
 * Custom channels live in the plugin database but are not served by a plugin
 * package. They are projected into the same `PluginProviderRow` shape the rest
 * of the plugin center already understands, so the accounts table, the
 * add-to-CLI flow and the model router can treat them as normal channels.
 *
 * Everything here is deterministic and dependency-free (type-only `@/`
 * imports plus the pure non-chat preset table) so it can be unit tested
 * without React, Tauri or the Bun host.
 */

import type { TFunction } from 'i18next';
import type { PresetModel } from '@/constants/presetModels';
import {
  buildColumnWidthSpecs,
  buildResizableGridLayout,
  type ColumnWidthsMap,
  type ResizableGridColumnDef,
} from '../../../../components/common/TableColumnResize/columnWidths.ts';
import { NON_CHAT_PRESET_MODELS } from './nonChatPresetModels.ts';
import type {
  ChannelKeyQuotaSnapshot,
  ChannelQuotaItem,
  ChannelQuotaRecord,
  ChannelScheduleStrategy,
  CustomBodyOverride,
  CustomChannelEndpointOverride,
  CustomChannelFetchedModel,
  CustomChannelModel,
  CustomChannelModelProtocol,
  CustomChannelProtocol,
  CustomChannelView,
  CustomHeaderOverride,
  CustomTransformOptions,
  DetectedCustomChannelEndpoint,
  PluginAccountSummary,
  PluginProviderModel,
  PluginProviderRow,
  PluginUsageWindow,
  ReasoningEffortMappingRule,
} from '@/services';

/** Patch the model editor emits for the persisted auto-sync settings. */
export interface CustomChannelAutoSyncPatch {
  autoSyncModels?: boolean;
  autoSyncModelPattern?: string;
}

export {
  normalizePluginListSortMode,
  normalizePluginOrderIds,
  reorderIdsByDrag,
  sortChannelRows,
  sortItemsByCustomOrder,
  sortPluginPages,
} from './listSortHelpers.ts';

/** Scheduling strategies in display order, shared by channels and plugin accounts. */
export const CHANNEL_SCHEDULE_STRATEGIES: readonly ChannelScheduleStrategy[] = [
  'sticky',
  'random',
  'round_robin',
  'round_robin_on_success',
  'priority',
  'fixed',
];

/**
 * Masked key preview plus the hidden-key count, e.g. `sk-12...ab (+2)`.
 *
 * The backend stores only previews, so this never reconstructs a key.
 */
export function formatCustomChannelKeyPreview(
  channel: Pick<CustomChannelView, 'hasApiKey' | 'apiKeyPreview' | 'keyCount'>,
): string {
  if (!channel.hasApiKey) {
    return '';
  }
  const preview = channel.apiKeyPreview.trim();
  if (!preview) {
    return '';
  }
  return channel.keyCount > 1 ? `${preview} (+${channel.keyCount - 1})` : preview;
}

/** Localized label for a custom channel's multi-key scheduling strategy. */
export function customChannelKeyStrategyLabel(
  t: TFunction,
  strategy: ChannelScheduleStrategy,
): string {
  switch (strategy) {
    case 'sticky':
      return t('plugins.accounts.strategy.key.sticky');
    case 'random':
      return t('plugins.accounts.strategy.key.random');
    case 'round_robin':
      return t('plugins.accounts.strategy.key.roundRobin');
    case 'round_robin_on_success':
      return t('plugins.accounts.strategy.key.roundRobinOnSuccess');
    case 'priority':
      return t('plugins.accounts.strategy.key.priority');
    case 'fixed':
      return t('plugins.accounts.strategy.key.fixed');
    default:
      return strategy;
  }
}

/** Compact label for the channel table's key summary line. */
export function customChannelKeyStrategyShortLabel(
  t: TFunction,
  strategy: ChannelScheduleStrategy,
): string {
  switch (strategy) {
    case 'sticky':
      return t('plugins.accounts.strategy.short.sticky');
    case 'random':
      return t('plugins.accounts.strategy.short.random');
    case 'round_robin':
      return t('plugins.accounts.strategy.short.roundRobin');
    case 'round_robin_on_success':
      return t('plugins.accounts.strategy.short.roundRobinOnSuccess');
    case 'priority':
      return t('plugins.accounts.strategy.short.priority');
    case 'fixed':
      return t('plugins.accounts.strategy.short.fixed');
    default:
      return strategy;
  }
}

/** Localized label for the same strategies applied to plugin accounts. */
export function pluginAccountStrategyLabel(
  t: TFunction,
  strategy: ChannelScheduleStrategy,
): string {
  switch (strategy) {
    case 'sticky':
      return t('plugins.accounts.strategy.account.sticky');
    case 'random':
      return t('plugins.accounts.strategy.account.random');
    case 'round_robin':
      return t('plugins.accounts.strategy.account.roundRobin');
    case 'round_robin_on_success':
      return t('plugins.accounts.strategy.account.roundRobinOnSuccess');
    case 'priority':
      return t('plugins.accounts.strategy.account.priority');
    case 'fixed':
      return t('plugins.accounts.strategy.account.fixed');
    default:
      return strategy;
  }
}

/** Must match `CUSTOM_CHANNEL_PLUGIN_SPEC` in `@/services/pluginsApi`. */
const CUSTOM_CHANNEL_PLUGIN_SPEC = 'builtin:custom-channel';

/** Must match `CUSTOM_CHANNEL_ID_PREFIX` in `@/services/pluginsApi`. */
const CUSTOM_CHANNEL_ID_PREFIX = 'custom-';

/** npm package the gateway uses for each custom-channel protocol. */
export const CUSTOM_CHANNEL_PROTOCOL_NPM: Readonly<Record<CustomChannelProtocol, string>> = {
  'openai-chat': '@ai-sdk/openai-compatible',
  'openai-responses': '@ai-sdk/openai',
  anthropic: '@ai-sdk/anthropic',
  gemini: '@ai-sdk/google',
  'openai-embeddings': '@ai-sdk/openai',
  'jina-embeddings': '@ai-sdk/openai-compatible',
  'gemini-embeddings': '@ai-sdk/google',
  'jina-rerank': '@ai-sdk/openai-compatible',
  'typesafe-systemone': '@ai-sdk/openai-compatible',
  'openai-decisions': '@ai-sdk/openai',
  'openai-image-generation': '@ai-sdk/openai',
  'openai-image-edit': '@ai-sdk/openai',
  'openai-video': '@ai-sdk/openai',
  'seedance-video': '@ai-sdk/openai-compatible',
  'openai-audio-speech': '@ai-sdk/openai',
  'openai-audio-transcriptions': '@ai-sdk/openai',
  'openai-audio-translations': '@ai-sdk/openai',
};

/** Chat protocols; automatic endpoint probing only supports these four. */
export const CUSTOM_CHANNEL_CHAT_PROTOCOLS: readonly CustomChannelProtocol[] = [
  'openai-chat',
  'openai-responses',
  'anthropic',
  'gemini',
];

/** Capability group shown in protocol selectors. */
export type CustomChannelProtocolGroupId =
  | 'chat'
  | 'embedding'
  | 'rerank'
  | 'decision'
  | 'image'
  | 'video'
  | 'audio';

export interface CustomChannelProtocolGroup {
  id: CustomChannelProtocolGroupId;
  protocols: readonly CustomChannelProtocol[];
}

/** Protocol catalog grouped by capability, in stable display order. */
export const CUSTOM_CHANNEL_PROTOCOL_GROUPS: readonly CustomChannelProtocolGroup[] = [
  { id: 'chat', protocols: CUSTOM_CHANNEL_CHAT_PROTOCOLS },
  {
    id: 'embedding',
    protocols: ['openai-embeddings', 'jina-embeddings', 'gemini-embeddings'],
  },
  { id: 'rerank', protocols: ['jina-rerank'] },
  { id: 'decision', protocols: ['typesafe-systemone', 'openai-decisions'] },
  { id: 'image', protocols: ['openai-image-generation', 'openai-image-edit'] },
  { id: 'video', protocols: ['openai-video', 'seedance-video'] },
  {
    id: 'audio',
    protocols: [
      'openai-audio-speech',
      'openai-audio-transcriptions',
      'openai-audio-translations',
    ],
  },
];

/** Protocol choices shown in selectors, flattened in stable display order. */
export const CUSTOM_CHANNEL_PROTOCOLS: readonly CustomChannelProtocol[] =
  CUSTOM_CHANNEL_PROTOCOL_GROUPS.flatMap((group) => group.protocols);

/** Keep only protocols present in `protocols`, grouped in fixed group order. */
export function groupCustomChannelProtocols(
  protocols: readonly CustomChannelProtocol[] = CUSTOM_CHANNEL_PROTOCOLS,
): CustomChannelProtocolGroup[] {
  const included = new Set(protocols);
  return CUSTOM_CHANNEL_PROTOCOL_GROUPS
    .map((group) => ({
      id: group.id,
      protocols: group.protocols.filter((protocol) => included.has(protocol)),
    }))
    .filter((group) => group.protocols.length > 0);
}

/** Default upstream path each protocol uses when no override supplies one. */
export const CUSTOM_CHANNEL_PROTOCOL_DEFAULT_PATHS: Readonly<
  Record<CustomChannelProtocol, string>
> = {
  'openai-chat': '/v1/chat/completions',
  'openai-responses': '/v1/responses',
  anthropic: '/v1/messages',
  gemini: '/v1beta/models/{model}:generateContent',
  'openai-embeddings': '/v1/embeddings',
  'jina-embeddings': '/v1/embeddings',
  'gemini-embeddings': '/v1beta/models/{model}:embedContent',
  'jina-rerank': '/v1/rerank',
  'typesafe-systemone': '/v1/systemone',
  'openai-decisions': '/v1/decisions',
  'openai-image-generation': '/v1/images/generations',
  'openai-image-edit': '/v1/images/edits',
  'openai-video': '/v1/videos',
  'seedance-video': '/api/v3/contents/generations/tasks',
  'openai-audio-speech': '/v1/audio/speech',
  'openai-audio-transcriptions': '/v1/audio/transcriptions',
  'openai-audio-translations': '/v1/audio/translations',
};

/** One-click endpoint group offered by the endpoint dialog. */
export type CustomChannelEndpointPresetId =
  | 'openai-multimodal'
  | 'openai-rag'
  | 'jina-suite'
  | 'jev-decision'
  | 'seedance-video';

export interface CustomChannelEndpointPreset {
  id: CustomChannelEndpointPresetId;
  protocols: readonly CustomChannelProtocol[];
}

/** Quick-add endpoint groups; every protocol is added explicitly to the draft. */
export const CUSTOM_CHANNEL_ENDPOINT_PRESETS: readonly CustomChannelEndpointPreset[] = [
  {
    id: 'openai-multimodal',
    protocols: [
      'openai-embeddings',
      'openai-image-generation',
      'openai-image-edit',
      'openai-audio-speech',
      'openai-audio-transcriptions',
      'openai-audio-translations',
      'openai-video',
    ],
  },
  { id: 'openai-rag', protocols: ['openai-embeddings', 'jina-rerank'] },
  { id: 'jina-suite', protocols: ['jina-embeddings', 'jina-rerank'] },
  { id: 'jev-decision', protocols: ['typesafe-systemone', 'openai-decisions'] },
  { id: 'seedance-video', protocols: ['seedance-video'] },
];

/**
 * Append every protocol in a preset that is not configured yet.
 *
 * Existing overrides keep their order and fields; new rows start blank so they
 * inherit the channel base URL and the protocol default path.
 */
export function applyEndpointPreset(
  existingEndpoints: readonly CustomChannelEndpointOverride[],
  presetProtocols: readonly CustomChannelProtocol[],
): CustomChannelEndpointOverride[] {
  const next = [...existingEndpoints];
  const present = new Set<CustomChannelProtocol>(
    existingEndpoints.map((endpoint) => endpoint.protocol),
  );
  for (const protocol of presetProtocols) {
    if (present.has(protocol)) {
      continue;
    }
    present.add(protocol);
    next.push({ protocol, baseUrl: '', path: '' });
  }
  return next;
}

/** Maximum badge slots (visible badges plus the `+N` overflow chip). */
export const ENDPOINT_PROTOCOL_BADGE_LIMIT = 4;

export interface EndpointProtocolBadgeSummary {
  visible: CustomChannelProtocol[];
  hidden: CustomChannelProtocol[];
  overflowCount: number;
  collapsed: boolean;
}

/**
 * Keep the badge strip within a fixed slot count.
 *
 * Up to `limit` protocols render every badge; beyond that the last slot turns
 * into a `+N` overflow chip so the table row never overflows.
 */
export function summarizeEndpointProtocolBadges(
  protocols: readonly CustomChannelProtocol[],
  limit: number = ENDPOINT_PROTOCOL_BADGE_LIMIT,
): EndpointProtocolBadgeSummary {
  const normalizedLimit = Math.max(1, Math.floor(limit));
  if (protocols.length <= normalizedLimit) {
    return {
      visible: [...protocols],
      hidden: [],
      overflowCount: 0,
      collapsed: false,
    };
  }
  const visibleCount = Math.max(1, normalizedLimit - 1);
  const visible = protocols.slice(0, visibleCount);
  const hidden = protocols.slice(visibleCount);
  return {
    visible,
    hidden,
    overflowCount: hidden.length,
    collapsed: true,
  };
}

/** Default upstream path for one protocol, shown read-only in the endpoint dialog. */
export function defaultEndpointPathForProtocol(
  protocol: CustomChannelProtocol,
): string {
  return CUSTOM_CHANNEL_PROTOCOL_DEFAULT_PATHS[protocol];
}

/**
 * npm package → AI protocol mapping.
 *
 * Must stay in sync with `gateway_bridge::npm_to_ai_protocol` on the Rust side;
 * plugin channels declare one or more npm packages and the gateway resolves
 * their wire protocol from this same table.
 */
const NPM_TO_CUSTOM_CHANNEL_PROTOCOL: Readonly<
  Record<string, CustomChannelProtocol>
> = {
  '@ai-sdk/anthropic': 'anthropic',
  '@ai-sdk/google-vertex/anthropic': 'anthropic',
  '@ai-sdk/openai': 'openai-responses',
  '@ai-sdk/azure': 'openai-responses',
  '@ai-sdk/openai-compatible': 'openai-chat',
  '@ai-sdk/openrouter': 'openai-chat',
  '@ai-sdk/deepseek': 'openai-chat',
  '@ai-sdk/xai': 'openai-chat',
  '@ai-sdk/github-copilot': 'openai-chat',
  '@ai-sdk/google': 'gemini',
  '@ai-sdk/google-vertex': 'gemini',
};

/** Deduplicate protocols and sort them into the fixed display order. */
function orderCustomChannelProtocols(
  protocols: Iterable<CustomChannelProtocol>,
): CustomChannelProtocol[] {
  const present = new Set(protocols);
  return CUSTOM_CHANNEL_PROTOCOLS.filter((protocol) => present.has(protocol));
}

/** Resolve every protocol an npm string stands for; unknown tokens are ignored. */
function protocolsFromNpm(npm: string | null | undefined): CustomChannelProtocol[] {
  if (!npm) {
    return [];
  }
  const protocols: CustomChannelProtocol[] = [];
  for (const token of npm.split(/[\s,;]+/)) {
    const protocol = NPM_TO_CUSTOM_CHANNEL_PROTOCOL[token.trim()];
    if (protocol) {
      protocols.push(protocol);
    }
  }
  return protocols;
}

/**
 * Protocols a custom channel can serve: its primary protocol plus every
 * configured endpoint override, deduplicated and fixed-ordered.
 */
export function resolveCustomChannelSupportedProtocols(
  channel: Pick<CustomChannelView, 'protocol' | 'endpoints'>,
): CustomChannelProtocol[] {
  const protocols: CustomChannelProtocol[] = [channel.protocol];
  for (const endpoint of channel.endpoints ?? []) {
    protocols.push(endpoint.protocol);
  }
  return orderCustomChannelProtocols(protocols);
}

/**
 * Protocols a plugin channel declares through `provider.npm`, every model's
 * `npm`, and every model's `also` list (each may hold several packages).
 */
export function resolvePluginProviderSupportedProtocols(
  provider: Pick<PluginProviderRow, 'npm' | 'models'>,
): CustomChannelProtocol[] {
  const protocols: CustomChannelProtocol[] = protocolsFromNpm(provider.npm);
  for (const model of provider.models ?? []) {
    protocols.push(...protocolsFromNpm(model.npm));
    for (const npm of model.also ?? []) {
      protocols.push(...protocolsFromNpm(npm));
    }
  }
  return orderCustomChannelProtocols(protocols);
}

/** Draft shape accepted by {@link validateCustomChannelEndpointOverride}. */
export interface CustomChannelEndpointDraft {
  protocol: CustomChannelProtocol | '';
  baseUrl?: string;
  path?: string;
}

export type CustomChannelEndpointValidationIssue =
  | 'protocolRequired'
  | 'duplicateProtocol'
  | 'invalidBaseUrl'
  | 'invalidPath';

/** Whether a string is a complete `http(s)` URL. */
function isHttpUrl(value: string): boolean {
  try {
    const url = new URL(value);
    return url.protocol === 'http:' || url.protocol === 'https:';
  } catch {
    return false;
  }
}

/**
 * Validate one endpoint override row before it joins the draft.
 *
 * `baseUrl` may be empty (inherits the channel URL), and `path` may be empty
 * (inherits the protocol default); a supplied path must be relative and start
 * with `/` so it can never smuggle a second origin. `editingProtocol` excludes
 * the row being edited from the duplicate check.
 */
export function validateCustomChannelEndpointOverride(
  existing: readonly Pick<CustomChannelEndpointOverride, 'protocol'>[],
  draft: CustomChannelEndpointDraft,
  editingProtocol?: CustomChannelProtocol | null,
): CustomChannelEndpointValidationIssue | null {
  if (!draft.protocol) {
    return 'protocolRequired';
  }
  if (existing.some(
    (endpoint) => endpoint.protocol === draft.protocol && endpoint.protocol !== editingProtocol,
  )) {
    return 'duplicateProtocol';
  }
  const baseUrl = draft.baseUrl?.trim() ?? '';
  if (baseUrl && !isHttpUrl(baseUrl)) {
    return 'invalidBaseUrl';
  }
  const path = draft.path?.trim() ?? '';
  if (
    path
    && (
      !path.startsWith('/')
      || path.startsWith('//')
      || path.includes('://')
    )
  ) {
    return 'invalidPath';
  }
  return null;
}

/**
 * Enabled model-protocol entries that still reference a protocol being removed.
 *
 * The primary protocol always keeps its default endpoint, so removing it never
 * needs a guard. Disabled entries are allowed to reference a missing protocol
 * and do not block the removal.
 */
export function findBlockingModelProtocolsForEndpointRemoval(
  primaryProtocol: CustomChannelProtocol,
  modelProtocols: readonly CustomChannelModelProtocol[] | undefined,
  protocolToRemove: CustomChannelProtocol,
): string[] {
  if (protocolToRemove === primaryProtocol) {
    return [];
  }
  const blocking: string[] = [];
  for (const entry of modelProtocols ?? []) {
    if (entry.enabled && entry.protocols.includes(protocolToRemove)) {
      blocking.push(entry.model);
    }
  }
  return blocking;
}

/**
 * Append every detected-and-supported protocol that the channel does not
 * expose yet to the override draft. The merged endpoints inherit the channel
 * URL and the protocol default path until the user edits them.
 */
export function mergeDetectedChannelEndpoints(
  primaryProtocol: CustomChannelProtocol,
  currentOverrides: readonly CustomChannelEndpointOverride[],
  detectedResults: readonly DetectedCustomChannelEndpoint[],
): CustomChannelEndpointOverride[] {
  const next = [...currentOverrides];
  const present = new Set<CustomChannelProtocol>(
    currentOverrides.map((endpoint) => endpoint.protocol),
  );
  present.add(primaryProtocol);
  for (const protocol of CUSTOM_CHANNEL_CHAT_PROTOCOLS) {
    const result = detectedResults.find((entry) => entry.protocol === protocol);
    if (result?.supported && !present.has(protocol)) {
      present.add(protocol);
      next.push({ protocol, baseUrl: '', path: '' });
    }
  }
  return next;
}

/** Draft shape accepted by {@link validateCustomChannelModelProtocol}. */
export interface CustomChannelModelProtocolDraft {
  model: string;
  protocols: CustomChannelProtocol[];
}

export type CustomChannelModelProtocolValidationIssue =
  | 'modelRequired'
  | 'duplicateModel'
  | 'protocolsRequired'
  | 'protocolUnavailable';

/**
 * Validate one model-protocol override row.
 *
 * `editingModel` is the model name currently being edited; it is excluded from
 * the duplicate check so saving an edit under the same model is allowed.
 */
export function validateCustomChannelModelProtocol(
  existing: readonly CustomChannelModelProtocol[],
  effectiveProtocols: readonly CustomChannelProtocol[],
  draft: CustomChannelModelProtocolDraft,
  editingModel?: string | null,
): CustomChannelModelProtocolValidationIssue | null {
  const model = draft.model.trim();
  if (!model) {
    return 'modelRequired';
  }
  if (existing.some((entry) => entry.model === model && entry.model !== editingModel)) {
    return 'duplicateModel';
  }
  if (draft.protocols.length === 0) {
    return 'protocolsRequired';
  }
  if (draft.protocols.some((protocol) => !effectiveProtocols.includes(protocol))) {
    return 'protocolUnavailable';
  }
  return null;
}

/** One quick-start template that only fills protocol and base URL. */
export interface CustomChannelPreset {
  id: string;
  /** Brand label; only the blank template needs a translated label. */
  label: string;
  protocol: CustomChannelProtocol;
  baseUrl: string;
}

/** Common upstream templates; fields stay editable after applying one. */
export const CUSTOM_CHANNEL_PRESETS: readonly CustomChannelPreset[] = [
  {
    id: 'blank',
    label: '',
    protocol: 'openai-chat',
    baseUrl: '',
  },
  {
    id: 'newapi',
    label: 'NewAPI',
    protocol: 'openai-chat',
    baseUrl: 'http://localhost:3000/v1',
  },
  {
    id: 'openai',
    label: 'OpenAI',
    protocol: 'openai-responses',
    baseUrl: 'https://api.openai.com/v1',
  },
  {
    id: 'anthropic',
    label: 'Anthropic',
    protocol: 'anthropic',
    baseUrl: 'https://api.anthropic.com',
  },
  {
    id: 'gemini',
    label: 'Gemini',
    protocol: 'gemini',
    baseUrl: 'https://generativelanguage.googleapis.com/v1beta',
  },
  {
    id: 'deepseek',
    label: 'DeepSeek',
    protocol: 'openai-chat',
    baseUrl: 'https://api.deepseek.com/v1',
  },
  {
    id: 'openrouter',
    label: 'OpenRouter',
    protocol: 'openai-chat',
    baseUrl: 'https://openrouter.ai/api/v1',
  },
  {
    id: 'siliconflow',
    label: 'SiliconFlow',
    protocol: 'openai-chat',
    baseUrl: 'https://api.siliconflow.cn/v1',
  },
  {
    id: 'xai',
    label: 'xAI',
    protocol: 'openai-chat',
    baseUrl: 'https://api.x.ai/v1',
  },
  {
    id: 'groq',
    label: 'Groq',
    protocol: 'openai-chat',
    baseUrl: 'https://api.groq.com/openai/v1',
  },
  {
    id: 'mistral',
    label: 'Mistral',
    protocol: 'openai-chat',
    baseUrl: 'https://api.mistral.ai/v1',
  },
  {
    id: 'kimi',
    label: 'Kimi / Moonshot',
    protocol: 'openai-chat',
    baseUrl: 'https://api.moonshot.cn/v1',
  },
  {
    id: 'zhipu',
    label: 'Zhipu GLM',
    protocol: 'openai-chat',
    baseUrl: 'https://open.bigmodel.cn/api/paas/v4',
  },
  {
    id: 'minimax',
    label: 'MiniMax',
    protocol: 'openai-chat',
    baseUrl: 'https://api.minimaxi.com/v1',
  },
  {
    id: 'qwen',
    label: 'Alibaba DashScope',
    protocol: 'openai-chat',
    baseUrl: 'https://dashscope.aliyuncs.com/compatible-mode/v1',
  },
  {
    id: 'volcengine',
    label: 'Volcengine Ark',
    protocol: 'openai-chat',
    baseUrl: 'https://ark.cn-beijing.volces.com/api/v3',
  },
  {
    id: 'stepfun',
    label: 'StepFun',
    protocol: 'openai-chat',
    baseUrl: 'https://api.stepfun.com/v1',
  },
  {
    id: 'ollama',
    label: 'Ollama',
    protocol: 'openai-chat',
    baseUrl: 'http://localhost:11434/v1',
  },
  {
    id: 'lmstudio',
    label: 'LM Studio',
    protocol: 'openai-chat',
    baseUrl: 'http://localhost:1234/v1',
  },
  {
    id: 'jina',
    label: 'Jina AI',
    protocol: 'jina-embeddings',
    baseUrl: 'https://api.jina.ai/v1',
  },
  {
    id: 'typesafe',
    label: 'TypeSafe (Jev)',
    protocol: 'typesafe-systemone',
    baseUrl: '',
  },
];

/** npm group that supplies quick-add preset models for one protocol. */
const PROTOCOL_PRESET_NPM: Readonly<Partial<Record<CustomChannelProtocol, string>>> = {
  'openai-chat': '@ai-sdk/openai-compatible',
  'openai-responses': '@ai-sdk/openai',
  anthropic: '@ai-sdk/anthropic',
  gemini: '@ai-sdk/google',
};

/** Fill the optional fields and trim the required model identifiers. */
export function normalizeCustomChannelModel(model: {
  id: string;
  name?: string;
  apiId?: string;
}): CustomChannelModel {
  const id = model.id.trim();
  const apiId = model.apiId?.trim() || id;
  const name = model.name?.trim() || id;
  return { id, name, apiId };
}

/**
 * Parse comma/newline separated model IDs.
 *
 * Accepts ASCII and full-width Chinese separators and semicolons, trims every
 * token, drops empties and keeps the first occurrence of each duplicate.
 */
export function parseCustomChannelModelIds(raw: string): string[] {
  const seen = new Set<string>();
  const ids: string[] = [];
  for (const token of raw.split(/[\n,，;；]+/)) {
    const id = token.trim();
    if (!id || seen.has(id)) {
      continue;
    }
    seen.add(id);
    ids.push(id);
  }
  return ids;
}

/** Append models by `id`, never overwriting or duplicating an existing entry. */
export function mergeCustomChannelModels(
  current: readonly CustomChannelModel[],
  additions: readonly CustomChannelModel[],
): CustomChannelModel[] {
  const seen = new Set(current.map((model) => model.id));
  const merged = [...current];
  for (const addition of additions) {
    const normalized = normalizeCustomChannelModel(addition);
    if (!normalized.id || seen.has(normalized.id)) {
      continue;
    }
    seen.add(normalized.id);
    merged.push(normalized);
  }
  return merged;
}

/**
 * Compact capsule label: the model ID, or `id → upstream alias` when the two
 * differ. The arrow form is only for display; `id` stays the routing key.
 */
export function customChannelModelAliasLabel(
  model: Pick<CustomChannelModel, 'id' | 'apiId'>,
): string {
  const apiId = model.apiId?.trim() ?? '';
  return apiId && apiId !== model.id ? `${model.id} → ${apiId}` : model.id;
}

/** Filter the supported-model list by ID, display name or upstream alias. */
export function filterCustomChannelModels(
  models: readonly CustomChannelModel[],
  search: string,
): CustomChannelModel[] {
  const needle = search.trim().toLowerCase();
  if (!needle) {
    return [...models];
  }
  return models.filter((model) =>
    `${model.id} ${model.name} ${model.apiId}`.toLowerCase().includes(needle));
}

/** Filter the upstream list by search text and the “missing only” switch. */
export function filterFetchedCustomChannelModels(
  fetchedModels: readonly CustomChannelFetchedModel[],
  existingIds: ReadonlySet<string>,
  options: { search?: string; onlyMissing?: boolean } = {},
): CustomChannelFetchedModel[] {
  const needle = options.search?.trim().toLowerCase() ?? '';
  return fetchedModels.filter((model) => {
    if (options.onlyMissing && existingIds.has(model.id)) {
      return false;
    }
    if (!needle) {
      return true;
    }
    return `${model.id} ${model.name ?? ''} ${model.ownedBy ?? ''}`
      .toLowerCase()
      .includes(needle);
  });
}

/** Project one stored model into the plugin provider model shape. */
function toProviderModel(
  model: CustomChannelModel,
  npm: string,
): PluginProviderModel {
  return {
    id: model.id,
    name: model.name || model.id,
    npm,
    url: '',
    apiId: model.apiId || model.id,
    context: 0,
    input: 0,
    output: 0,
    reasoning: false,
    image: false,
    imageSaid: false,
    inputs: [],
    inputsSaid: false,
    outputs: ['text'],
    outputsSaid: true,
    temperature: true,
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
 * Project a custom channel into the provider row every plugin consumer reads.
 *
 * Custom channels have no sign-in accounts: the API key belongs to the channel
 * itself, so `signedIn` is always true and downstream account checks must be
 * skipped via {@link isCustomChannelProvider}.
 */
export function customChannelToProviderRow(channel: CustomChannelView): PluginProviderRow {
  const npm = CUSTOM_CHANNEL_PROTOCOL_NPM[channel.protocol];
  return {
    id: channel.id,
    spec: CUSTOM_CHANNEL_PLUGIN_SPEC,
    kind: 'custom',
    name: channel.name,
    tags: channel.tags ?? [],
    proxy: channel.proxy ?? null,
    rateLimit: channel.rateLimit ?? null,
    npm,
    api: channel.baseUrl,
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
    signedIn: true,
    authType: 'api',
    accountId: '',
    fellBack: false,
    listError: '',
    accounts: [],
    models: channel.models.map((model) => toProviderModel(model, npm)),
  };
}

/** Whether a provider row is a user-defined channel rather than a plugin one. */
export function isCustomChannelProvider(
  provider: Pick<PluginProviderRow, 'id' | 'spec' | 'kind'> | null | undefined,
): boolean {
  if (!provider) {
    return false;
  }
  return provider.kind === 'custom'
    || provider.spec === CUSTOM_CHANNEL_PLUGIN_SPEC
    || provider.id.startsWith(CUSTOM_CHANNEL_ID_PREFIX);
}

/** Human-scannable origin of a base URL; an invalid URL falls back verbatim. */
export function getCustomChannelOrigin(baseUrl: string): string {
  const trimmed = baseUrl.trim();
  if (!trimmed) {
    return '';
  }
  try {
    return new URL(trimmed).origin;
  } catch {
    return trimmed;
  }
}

/** One merged row in the accounts table. */
export interface ChannelListRow {
  provider: PluginProviderRow;
  /** Present only for user-defined channels. */
  customChannel: CustomChannelView | null;
  accountCount: number;
  /** True while a plugin row is a preview placeholder awaiting the slow provider probe. */
  loadingPlaceholder?: boolean;
  /** True for an uncached dynamic-provider plugin placeholder (no declared provider ids yet). */
  loadingPlaceholderDynamic?: boolean;
  /** Protocols carried by a cached preview snapshot for a loading placeholder row. */
  placeholderProtocols?: CustomChannelProtocol[];
}

/** Trim, drop empty tags and dedupe while keeping first-seen order. */
export function normalizeChannelTags(tags: readonly string[] | undefined): string[] {
  if (!tags || tags.length === 0) {
    return [];
  }
  const seen = new Set<string>();
  const normalized: string[] = [];
  for (const tag of tags) {
    const trimmed = tag.trim();
    if (!trimmed || seen.has(trimmed)) {
      continue;
    }
    seen.add(trimmed);
    normalized.push(trimmed);
  }
  return normalized;
}

/** Tags shown for one table row; custom channels read their own record first. */
export function getChannelRowTags(
  row: Pick<ChannelListRow, 'provider' | 'customChannel'>,
): string[] {
  return normalizeChannelTags(row.customChannel?.tags ?? row.provider.tags);
}

/** One distinct tag with the number of channels carrying it. */
export interface ChannelTagCount {
  tag: string;
  count: number;
}

/**
 * Distinct tags across rows and how many channels carry each tag.
 * Results are sorted with `localeCompare` so the filter menu stays stable.
 */
export function collectChannelTagCounts(
  rows: readonly ChannelListRow[],
): ChannelTagCount[] {
  const counts = new Map<string, number>();
  for (const row of rows) {
    for (const tag of getChannelRowTags(row)) {
      counts.set(tag, (counts.get(tag) ?? 0) + 1);
    }
  }
  return Array.from(counts.entries())
    .map(([tag, count]) => ({ tag, count }))
    .sort((left, right) => left.tag.localeCompare(right.tag));
}

/** Every distinct tag across rows, in the same stable order as the counts. */
export function collectAllChannelTags(rows: readonly ChannelListRow[]): string[] {
  return collectChannelTagCounts(rows).map((entry) => entry.tag);
}

/** Filterable channel status buckets. */
export type ChannelStatusFilterValue = 'active' | 'disabled' | 'unsigned';

/** Derive one row's status: custom channels follow `enabled`, plugins follow account count. */
export function getChannelRowStatus(
  row: Pick<ChannelListRow, 'customChannel' | 'accountCount'>,
): ChannelStatusFilterValue {
  if (row.customChannel) {
    return row.customChannel.enabled ? 'active' : 'disabled';
  }
  return row.accountCount > 0 ? 'active' : 'unsigned';
}

/** Number of channels in each status bucket. */
export function collectChannelStatusCounts(
  rows: readonly ChannelListRow[],
): Record<ChannelStatusFilterValue, number> {
  const counts: Record<ChannelStatusFilterValue, number> = {
    active: 0,
    disabled: 0,
    unsigned: 0,
  };
  for (const row of rows) {
    counts[getChannelRowStatus(row)] += 1;
  }
  return counts;
}

/** One distinct model aggregated across channels with its supporting channel count. */
export interface ChannelModelOption {
  id: string;
  label: string;
  searchText: string;
  count: number;
}

/**
 * Aggregate every model exposed by the rows.
 *
 * IDs are trimmed and counted once per channel; `searchText` collects every
 * distinct id / display name / upstream alias seen for that model so the
 * filter popover can match aliases too.
 */
export function collectChannelModelOptions(
  rows: readonly ChannelListRow[],
): ChannelModelOption[] {
  const aggregates = new Map<string, {
    id: string;
    count: number;
    searchTokens: Set<string>;
  }>();
  for (const row of rows) {
    const seenInRow = new Set<string>();
    for (const model of row.provider.models ?? []) {
      const id = model.id.trim();
      if (!id) {
        continue;
      }
      let aggregate = aggregates.get(id);
      if (!aggregate) {
        aggregate = { id, count: 0, searchTokens: new Set<string>() };
        aggregates.set(id, aggregate);
      }
      aggregate.searchTokens.add(id);
      const name = model.name?.trim() ?? '';
      if (name) {
        aggregate.searchTokens.add(name);
      }
      const apiId = model.apiId?.trim() ?? '';
      if (apiId) {
        aggregate.searchTokens.add(apiId);
      }
      if (!seenInRow.has(id)) {
        seenInRow.add(id);
        aggregate.count += 1;
      }
    }
  }
  return Array.from(aggregates.values())
    .map((aggregate) => ({
      id: aggregate.id,
      label: aggregate.id,
      searchText: Array.from(aggregate.searchTokens).join(' '),
      count: aggregate.count,
    }))
    .sort((left, right) =>
      left.id.localeCompare(right.id, undefined, { sensitivity: 'base' }));
}

/** Tags shared by every selected row, ordered by the first selected row. */
export function computeCommonChannelTags(
  rows: readonly ChannelListRow[],
  selectedIds: readonly string[],
): string[] {
  if (selectedIds.length === 0) {
    return [];
  }
  const rowById = new Map(rows.map((row) => [row.provider.id, row]));
  const selectedTags: string[][] = [];
  for (const id of selectedIds) {
    const row = rowById.get(id);
    if (!row) {
      continue;
    }
    selectedTags.push(getChannelRowTags(row));
  }
  if (selectedTags.length === 0) {
    return [];
  }
  const [first, ...rest] = selectedTags;
  const otherTagSets = rest.map((tags) => new Set(tags));
  return first.filter((tag) => otherTagSets.every((tagSet) => tagSet.has(tag)));
}

/** Tags to add and remove when editing the common tags shared by a selection. */
export function diffBulkChannelTags(
  commonTags: readonly string[],
  nextTags: readonly string[],
): { addTags: string[]; removeTags: string[] } {
  const normalizedCommon = normalizeChannelTags(commonTags);
  const normalizedNext = normalizeChannelTags(nextTags);
  const commonSet = new Set(normalizedCommon);
  const nextSet = new Set(normalizedNext);
  return {
    addTags: normalizedNext.filter((tag) => !commonSet.has(tag)),
    removeTags: normalizedCommon.filter((tag) => !nextSet.has(tag)),
  };
}

/** Source segmented control value. */
export type ChannelSourceFilter = 'all' | 'plugin' | 'custom';

export interface ChannelFilterOptions {
  search?: string;
  source?: ChannelSourceFilter;
  /** Match any listed status; an empty list keeps every status. */
  statuses?: readonly ChannelStatusFilterValue[];
  /** Only keep rows carrying this exact tag (trimmed). */
  tag?: string;
  /** Only keep rows exposing this model ID or upstream alias (trimmed). */
  model?: string;
  /** Custom channels are always visible; empty plugin rows need this flag. */
  showEmptyPlugins?: boolean;
}

/** Whether a row exposes the model under its routing key or upstream alias. */
function rowMatchesChannelModel(row: ChannelListRow, modelId: string): boolean {
  return (row.provider.models ?? []).some((model) => (
    model.id.trim() === modelId
    || (model.apiId?.trim() ?? '') === modelId
  ));
}

/**
 * Apply the search box, source segment, status/tag/model filters and
 * empty-plugin visibility.
 *
 * Selecting the `unsigned` status keeps accountless plugin rows eligible even
 * when `showEmptyPlugins` is off, otherwise picking that filter would show an
 * empty table. Search covers the channel name/ID/spec/npm/API URL, protocol,
 * remark, masked key preview, tags and every model ID/name/upstream mapping.
 */
export function filterChannelRows(
  rows: readonly ChannelListRow[],
  options: ChannelFilterOptions = {},
): ChannelListRow[] {
  const needle = options.search?.trim().toLowerCase() ?? '';
  const source = options.source ?? 'all';
  const statusSet = new Set(options.statuses ?? []);
  const allowEmptyPlugins = Boolean(options.showEmptyPlugins)
    || statusSet.has('unsigned');
  const tag = options.tag?.trim() ?? '';
  const model = options.model?.trim() ?? '';
  return rows.filter((row) => {
    const customChannel = row.customChannel;
    if (source === 'plugin' && customChannel) {
      return false;
    }
    if (source === 'custom' && !customChannel) {
      return false;
    }
    if (!customChannel && !allowEmptyPlugins && row.accountCount === 0) {
      // Dynamic-provider placeholders have no provider id yet, so accounts
      // cannot be matched while loading; keep them visible unless a status
      // filter explicitly narrows the list.
      const keepDynamicPlaceholder = row.loadingPlaceholderDynamic === true
        && statusSet.size === 0;
      if (!keepDynamicPlaceholder) {
        return false;
      }
    }
    if (statusSet.size > 0 && !statusSet.has(getChannelRowStatus(row))) {
      return false;
    }
    const rowTags = getChannelRowTags(row);
    if (tag && !rowTags.includes(tag)) {
      return false;
    }
    if (model && !rowMatchesChannelModel(row, model)) {
      return false;
    }
    if (!needle) {
      return true;
    }
    const parts: string[] = [
      row.provider.id,
      row.provider.name,
      row.provider.spec,
      row.provider.npm,
      row.provider.api,
      ...rowTags,
    ];
    for (const model of row.provider.models) {
      parts.push(model.id, model.name, model.apiId);
    }
    if (customChannel) {
      parts.push(
        customChannel.protocol,
        customChannel.baseUrl,
        customChannel.remark,
        customChannel.apiKeyPreview,
      );
    }
    return parts.join(' ').toLowerCase().includes(needle);
  });
}

/** Totals shown by the filter bar and the source segment. */
export interface ChannelStats {
  channels: number;
  models: number;
  pluginChannels: number;
  customChannels: number;
  emptyPluginChannels: number;
}

export function computeChannelStats(rows: readonly ChannelListRow[]): ChannelStats {
  let pluginChannels = 0;
  let customChannels = 0;
  let emptyPluginChannels = 0;
  let models = 0;
  for (const row of rows) {
    models += row.provider.models.length;
    if (row.customChannel) {
      customChannels += 1;
    } else {
      pluginChannels += 1;
      if (row.accountCount === 0) {
        emptyPluginChannels += 1;
      }
    }
  }
  return {
    channels: pluginChannels + customChannels,
    models,
    pluginChannels,
    customChannels,
    emptyPluginChannels,
  };
}

// ---- accounts table column layout -----------------------------------------

/** Columns the accounts table lets the user hide; channel and actions stay fixed. */
export type ChannelOptionalColumnKey =
  | 'source'
  | 'tags'
  | 'endpoints'
  | 'account'
  | 'quota'
  | 'proxy'
  | 'status';

export const CHANNEL_OPTIONAL_COLUMNS: readonly ChannelOptionalColumnKey[] = [
  'source',
  'tags',
  'endpoints',
  'account',
  'quota',
  'proxy',
  'status',
];

export type ChannelColumnVisibility = Record<ChannelOptionalColumnKey, boolean>;

export const DEFAULT_CHANNEL_COLUMN_VISIBILITY: ChannelColumnVisibility = {
  source: true,
  tags: true,
  endpoints: true,
  account: true,
  quota: true,
  proxy: true,
  status: true,
};

/** Safely restore persisted visibility; missing or non-boolean fields show the column. */
export function normalizeChannelColumnVisibility(raw: unknown): ChannelColumnVisibility {
  const visibility: ChannelColumnVisibility = { ...DEFAULT_CHANNEL_COLUMN_VISIBILITY };
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) {
    return visibility;
  }
  const source = raw as Record<string, unknown>;
  for (const column of CHANNEL_OPTIONAL_COLUMNS) {
    const value = source[column];
    if (typeof value === 'boolean') {
      visibility[column] = value;
    }
  }
  return visibility;
}

/** Columns the accounts table lets the user resize; bulk/drag handles stay fixed. */
export type ChannelResizableColumnKey = 'channel' | ChannelOptionalColumnKey | 'actions';

const CHANNEL_TABLE_COLUMN_GAP = 10;
const CHANNEL_TABLE_HORIZONTAL_PADDING = 28;
const CHANNEL_TABLE_BULK_CHECKBOX_WIDTH = 28;
const CHANNEL_TABLE_DRAG_HANDLE_WIDTH = 28;

const CHANNEL_TABLE_COLUMN_DEFS: Readonly<
  Record<ChannelResizableColumnKey, ResizableGridColumnDef<ChannelResizableColumnKey>>
> = {
  channel: { key: 'channel', track: 'minmax(200px, 1.8fr)', defaultMinWidth: 200, minWidth: 110 },
  source: { key: 'source', track: '68px', defaultMinWidth: 68, minWidth: 48 },
  tags: { key: 'tags', track: 'minmax(124px, 1.05fr)', defaultMinWidth: 124, minWidth: 64 },
  endpoints: { key: 'endpoints', track: '120px', defaultMinWidth: 120, minWidth: 56 },
  account: { key: 'account', track: 'minmax(144px, 1.15fr)', defaultMinWidth: 144, minWidth: 80 },
  quota: { key: 'quota', track: 'minmax(132px, 1fr)', defaultMinWidth: 132, minWidth: 72 },
  proxy: { key: 'proxy', track: 'minmax(132px, 1fr)', defaultMinWidth: 132, minWidth: 72 },
  status: { key: 'status', track: '68px', defaultMinWidth: 68, minWidth: 48 },
  actions: { key: 'actions', track: 'minmax(196px, auto)', defaultMinWidth: 196, minWidth: 84 },
};

const CHANNEL_TABLE_RESIZABLE_COLUMN_DEFS: readonly ResizableGridColumnDef<ChannelResizableColumnKey>[] = [
  CHANNEL_TABLE_COLUMN_DEFS.channel,
  ...CHANNEL_OPTIONAL_COLUMNS.map((column) => CHANNEL_TABLE_COLUMN_DEFS[column]),
  CHANNEL_TABLE_COLUMN_DEFS.actions,
];

/** Default width specs for the resizable accounts-table columns. */
export const CHANNEL_TABLE_COLUMN_SPECS = buildColumnWidthSpecs(
  CHANNEL_TABLE_RESIZABLE_COLUMN_DEFS,
);

type ChannelGridColumnKey = ChannelResizableColumnKey | 'bulk' | 'drag';

/**
 * Build the accounts table grid template for the currently visible columns.
 *
 * Hidden columns drop out of both the track list and the minimum width, so
 * hiding enough columns stops the table from forcing a horizontal scrollbar.
 * Custom column widths override the default track of visible resizable columns
 * (clamped to their spec); hidden columns keep their stored width but do not
 * contribute to `minWidth` until they are shown again.
 */
export function buildChannelTableGridLayout(
  visibility: ChannelColumnVisibility,
  bulkMode: boolean,
  showDragHandle = false,
  columnWidths?: ColumnWidthsMap<ChannelResizableColumnKey>,
): { gridTemplateColumns: string; minWidth: number } {
  const normalized = normalizeChannelColumnVisibility(visibility);
  const columns: ResizableGridColumnDef<ChannelGridColumnKey>[] = [];
  if (bulkMode) {
    columns.push({
      key: 'bulk',
      track: `${CHANNEL_TABLE_BULK_CHECKBOX_WIDTH}px`,
      minWidth: CHANNEL_TABLE_BULK_CHECKBOX_WIDTH,
      resizable: false,
    });
  } else if (showDragHandle) {
    columns.push({
      key: 'drag',
      track: `${CHANNEL_TABLE_DRAG_HANDLE_WIDTH}px`,
      minWidth: CHANNEL_TABLE_DRAG_HANDLE_WIDTH,
      resizable: false,
    });
  }
  columns.push(CHANNEL_TABLE_COLUMN_DEFS.channel);
  for (const column of CHANNEL_OPTIONAL_COLUMNS) {
    if (normalized[column]) {
      columns.push(CHANNEL_TABLE_COLUMN_DEFS[column]);
    }
  }
  columns.push(CHANNEL_TABLE_COLUMN_DEFS.actions);

  return buildResizableGridLayout<ChannelGridColumnKey>({
    columns,
    widths: columnWidths,
    gap: CHANNEL_TABLE_COLUMN_GAP,
    horizontalPadding: CHANNEL_TABLE_HORIZONTAL_PADDING,
  });
}

/**
 * Preset models offered for one protocol, deduped by ID in order.
 *
 * Chat protocols read their npm group from `presetModelsByNpm`; non-chat
 * protocols read from the curated `NON_CHAT_PRESET_MODELS` table by protocol
 * capability. The map is passed in rather than imported so tests and callers
 * can use the live `PRESET_MODELS` object without this module depending on
 * app startup.
 */
export function collectPresetModelsForProtocol(
  presetModelsByNpm: Record<string, PresetModel[]>,
  protocol: CustomChannelProtocol,
): PresetModel[] {
  const seen = new Set<string>();
  const presets: PresetModel[] = [];
  const push = (preset: PresetModel) => {
    const id = preset.id.trim();
    const key = id.toLowerCase();
    if (!id || seen.has(key)) {
      return;
    }
    seen.add(key);
    presets.push(preset);
  };

  const npm = PROTOCOL_PRESET_NPM[protocol];
  if (npm) {
    for (const preset of presetModelsByNpm[npm] ?? []) {
      push(preset);
    }
    return presets;
  }

  for (const preset of NON_CHAT_PRESET_MODELS) {
    if (preset.protocols.includes(protocol)) {
      push(preset);
    }
  }
  return presets;
}

// ---- plaintext API key management -----------------------------------------

/** Default flags for a channel created before transform options existed. */
export const DEFAULT_CUSTOM_TRANSFORM_OPTIONS: CustomTransformOptions = {
  forceArrayInstructions: false,
  forceArrayInputs: false,
  forceArrayStop: false,
  replaceDeveloperRoleWithSystem: false,
  reasoningEffortMapping: [],
};

/** Reasoning-effort levels offered as suggestions in the mapping editor. */
export const REASONING_EFFORT_VALUES: readonly string[] = [
  'none',
  'minimal',
  'low',
  'medium',
  'high',
  'xhigh',
  'max',
];

/**
 * Parse comma / Chinese-comma / semicolon / newline separated API keys.
 *
 * Blank tokens are dropped and exact duplicates keep their first position, so
 * pasting a list twice never creates two identical rows.
 */
export function parseCustomChannelApiKeys(raw: string): string[] {
  return parseCustomChannelModelIds(raw);
}

/** Append unseen keys in order; whitespace is trimmed before comparison. */
export function appendCustomChannelApiKeys(
  current: readonly string[],
  additions: readonly string[],
): string[] {
  const seen = new Set(current);
  const merged = [...current];
  for (const addition of additions) {
    const key = addition.trim();
    if (!key || seen.has(key)) {
      continue;
    }
    seen.add(key);
    merged.push(key);
  }
  return merged;
}

/** Mask a plaintext key as `sk-12****abcd` for the table's default display. */
export function maskCustomChannelApiKey(key: string): string {
  const trimmed = key.trim();
  if (!trimmed) {
    return '';
  }
  if (trimmed.length <= 9) {
    return `${trimmed.slice(0, 2)}****`;
  }
  return `${trimmed.slice(0, 5)}****${trimmed.slice(-4)}`;
}

/** Number of keys that are still eligible for scheduling. */
export function countEnabledCustomChannelApiKeys(
  apiKeys: readonly string[],
  disabledApiKeys: readonly string[],
): number {
  const disabled = new Set(disabledApiKeys);
  return apiKeys.filter((key) => !disabled.has(key)).length;
}

/**
 * Whether `key` may move to the disabled list.
 *
 * Disabling an already-disabled key is a harmless no-op; the guard only stops
 * the last enabled key from being disabled.
 */
export function canDisableCustomChannelApiKey(
  apiKeys: readonly string[],
  disabledApiKeys: readonly string[],
  key: string,
): boolean {
  const disabled = new Set(disabledApiKeys);
  if (disabled.has(key)) {
    return true;
  }
  return apiKeys.some((entry) => entry !== key && !disabled.has(entry));
}

/**
 * Whether deleting the selected keys leaves at least one key and at least one
 * enabled key. Deleting disabled keys only is allowed as long as one enabled
 * key survives.
 */
export function canDeleteCustomChannelApiKeys(
  apiKeys: readonly string[],
  disabledApiKeys: readonly string[],
  keysToDelete: readonly string[],
): boolean {
  const deleting = new Set(keysToDelete);
  const remainingKeys = apiKeys.filter((key) => !deleting.has(key));
  if (remainingKeys.length === 0) {
    return false;
  }
  const remainingDisabled = new Set(
    disabledApiKeys.filter((key) => !deleting.has(key)),
  );
  return remainingKeys.some((key) => !remainingDisabled.has(key));
}

// ---- header / body overrides ----------------------------------------------

/** Trim every field of one header override rule. */
export function trimHeaderOverride(
  entry: CustomHeaderOverride,
): CustomHeaderOverride {
  return {
    op: entry.op,
    name: entry.name.trim(),
    value: entry.value.trim(),
    from: entry.from.trim(),
    to: entry.to.trim(),
  };
}

/** A header row is actionable only when its operation has all inputs. */
export function isMeaningfulHeaderOverride(entry: CustomHeaderOverride): boolean {
  switch (entry.op) {
    case 'set':
      return entry.name.trim() !== '' && entry.value.trim() !== '';
    case 'delete':
      return entry.name.trim() !== '';
    case 'rename':
    case 'copy':
      return entry.from.trim() !== '' && entry.to.trim() !== '';
    default:
      return false;
  }
}

/** Whether the user has not typed anything into a header row yet. */
export function isBlankHeaderOverride(entry: CustomHeaderOverride): boolean {
  return [entry.name, entry.value, entry.from, entry.to]
    .every((value) => value.trim() === '');
}

/** Trim and drop blank or incomplete header rows before saving. */
export function sanitizeHeaderOverrides(
  entries: readonly CustomHeaderOverride[],
): CustomHeaderOverride[] {
  return entries
    .map(trimHeaderOverride)
    .filter(isMeaningfulHeaderOverride);
}

/** A body row is actionable only when its operation has all inputs. */
export function isMeaningfulBodyOverride(entry: CustomBodyOverride): boolean {
  const path = entry.path.trim();
  switch (entry.op) {
    case 'set':
    case 'set_if_absent':
    case 'delete':
    case 'array_append':
    case 'array_prepend':
    case 'array_insert':
      return path !== '';
    case 'rename':
    case 'copy':
      return entry.from.trim() !== '' && entry.to.trim() !== '';
    case 'array_remove':
      return path !== '' && (entry.match?.path.trim() ?? '') !== '';
    default:
      return false;
  }
}

/** Whether the user has not typed anything into a body row yet. */
export function isBlankBodyOverride(entry: CustomBodyOverride): boolean {
  const value = entry.value;
  const valueEmpty = value === undefined || value === null || value === '';
  return entry.path.trim() === ''
    && entry.from.trim() === ''
    && entry.to.trim() === ''
    && valueEmpty
    && !entry.match;
}

/**
 * Parse a body override value typed as text.
 *
 * Valid JSON keeps its type (`0.7`, `true`, `null`, arrays, objects); anything
 * else is stored as the trimmed plain string, so users never need to quote a
 * simple value. An empty input stores an empty string.
 */
export interface ParsedBodyOverrideValue {
  value: unknown;
  /** True when the raw text was valid JSON and kept its parsed type. */
  isJson: boolean;
}

export function parseBodyOverrideValue(raw: string): ParsedBodyOverrideValue {
  const trimmed = raw.trim();
  if (trimmed === '') {
    return { value: '', isJson: false };
  }
  try {
    return { value: JSON.parse(trimmed), isJson: true };
  } catch {
    return { value: trimmed, isJson: false };
  }
}

// ---- reasoning-effort mapping ---------------------------------------------

export type ReasoningEffortMappingIssue =
  | 'fromRequired'
  | 'toRequired'
  | 'duplicateFrom';

/**
 * Validate one new mapping row before it joins the list.
 *
 * `from` is compared case-insensitively so `High` and `high` cannot both exist.
 */
export function validateReasoningEffortMapping(
  rules: readonly ReasoningEffortMappingRule[],
  from: string,
  to: string,
): ReasoningEffortMappingIssue | null {
  const trimmedFrom = from.trim();
  const trimmedTo = to.trim();
  if (!trimmedFrom) {
    return 'fromRequired';
  }
  if (!trimmedTo) {
    return 'toRequired';
  }
  const needle = trimmedFrom.toLowerCase();
  return rules.some((rule) => rule.from.trim().toLowerCase() === needle)
    ? 'duplicateFrom'
    : null;
}

/** Trim mappings and drop empty or duplicate `from` entries (first wins). */
export function normalizeReasoningEffortMapping(
  rules: readonly ReasoningEffortMappingRule[],
): ReasoningEffortMappingRule[] {
  const seen = new Set<string>();
  const normalized: ReasoningEffortMappingRule[] = [];
  for (const rule of rules) {
    const from = rule.from.trim();
    const to = rule.to.trim();
    const key = from.toLowerCase();
    if (!from || !to || seen.has(key)) {
      continue;
    }
    seen.add(key);
    normalized.push({ from, to });
  }
  return normalized;
}

// ---- channel usage / quota summaries --------------------------------------

/** Visual/status bucket shared by plugin-account and custom-channel quotas. */
export type ChannelQuotaLevel = 'normal' | 'warning' | 'error' | 'empty';

/** Plain-data summary rendered by the table quota cell and tooltips. */
export interface ChannelQuotaSummary {
  level: ChannelQuotaLevel;
  primaryText: string;
  secondaryText: string;
  /** Human-readable detail lines, already localized for tooltip rendering. */
  tooltipLines: string[];
  stale: boolean;
  entryCount: number;
}

const CHANNEL_QUOTA_LEVEL_RANK: Readonly<Record<ChannelQuotaLevel, number>> = {
  empty: 0,
  normal: 1,
  warning: 2,
  error: 3,
};

function higherChannelQuotaLevel(
  left: ChannelQuotaLevel,
  right: ChannelQuotaLevel,
): ChannelQuotaLevel {
  return CHANNEL_QUOTA_LEVEL_RANK[left] >= CHANNEL_QUOTA_LEVEL_RANK[right] ? left : right;
}

function emptyChannelQuotaSummary(): ChannelQuotaSummary {
  return {
    level: 'empty',
    primaryText: '',
    secondaryText: '',
    tooltipLines: [],
    stale: false,
    entryCount: 0,
  };
}

function channelQuotaLevelForPercent(percent: number | null): ChannelQuotaLevel {
  if (percent === null) {
    return 'normal';
  }
  if (percent >= 90) {
    return 'error';
  }
  if (percent >= 70) {
    return 'warning';
  }
  return 'normal';
}

/** Compact number formatting matching the Rust `format_number` helper. */
export function formatChannelQuotaNumber(value: number): string {
  if (!Number.isFinite(value)) {
    return '—';
  }
  if (Math.abs(value - Math.round(value)) < 1e-9) {
    return String(Math.round(value));
  }
  return value.toFixed(4).replace(/0+$/, '').replace(/\.$/, '');
}

/** Percent formatting matching the Rust `format_percent` helper. */
export function formatChannelQuotaPercent(value: number): string {
  return `${formatChannelQuotaNumber(value)}%`;
}

/** Currency formatting matching the Rust `format_currency_value` helper. */
export function formatChannelQuotaCurrency(
  value: number,
  unit?: string | null,
): string {
  if (!Number.isFinite(value)) {
    return '—';
  }
  const normalizedUnit = (unit ?? '').trim();
  const symbol = {
    USD: '$',
    CNY: '¥',
    EUR: '€',
    GBP: '£',
  }[normalizedUnit.toUpperCase()];
  if (symbol) {
    return `${symbol}${value.toFixed(2)}`;
  }
  return normalizedUnit ? `${value.toFixed(2)} ${normalizedUnit}` : value.toFixed(2);
}

/** Tightest used percentage of one normalized quota item, if numeric. */
export function getChannelQuotaItemPercent(item: ChannelQuotaItem): number | null {
  if (item.kind !== 'window' || item.isValid === false) {
    return null;
  }
  if (typeof item.percent === 'number' && Number.isFinite(item.percent)) {
    return Math.min(100, Math.max(0, item.percent));
  }
  if (
    typeof item.used === 'number'
    && typeof item.total === 'number'
    && Number.isFinite(item.used)
    && Number.isFinite(item.total)
    && item.total > 0
  ) {
    return Math.min(100, Math.max(0, (item.used / item.total) * 100));
  }
  return null;
}

/** Display text for one normalized quota item (balances, windows, text). */
export function formatChannelQuotaItemDisplay(item: ChannelQuotaItem): string {
  const display = item.display?.trim() ?? '';
  if (item.isValid === false) {
    return item.invalidMessage?.trim() || display || '—';
  }
  if (display) {
    return display;
  }
  if (
    item.kind === 'balance'
    && typeof item.remaining === 'number'
    && Number.isFinite(item.remaining)
  ) {
    return formatChannelQuotaCurrency(item.remaining, item.unit);
  }
  if (item.kind === 'window') {
    const percent = getChannelQuotaItemPercent(item);
    if (percent !== null) {
      return formatChannelQuotaPercent(percent);
    }
  }
  return '—';
}

function channelQuotaItemDetailLine(item: ChannelQuotaItem): string {
  const display = formatChannelQuotaItemDisplay(item);
  const label = item.label?.trim() ?? '';
  const reset = item.resetsAt?.trim() ? ` · ${item.resetsAt.trim()}` : '';
  return label ? `${label}: ${display}${reset}` : `${display}${reset}`;
}

interface QuotaItemsSummary {
  primaryText: string;
  level: ChannelQuotaLevel;
  hasData: boolean;
  hasInvalidItem: boolean;
  tooltipLines: string[];
}

function summarizeQuotaItems(
  items: readonly ChannelQuotaItem[],
  t: TFunction,
): QuotaItemsSummary {
  const tooltipLines = items.map(channelQuotaItemDetailLine).filter(Boolean);
  if (items.length === 0) {
    return {
      primaryText: '',
      level: 'empty',
      hasData: false,
      hasInvalidItem: false,
      tooltipLines,
    };
  }

  const validItems = items.filter((item) => item.isValid !== false);
  const invalidCount = items.length - validItems.length;
  const hasInvalidItem = invalidCount > 0;

  const balanceTexts = validItems
    .filter((item) => item.kind === 'balance')
    .map(formatChannelQuotaItemDisplay)
    .filter((text) => text && text !== '—');

  const windows = validItems.filter((item) => item.kind === 'window');
  let tightestPercent: number | null = null;
  let tightestWindow: ChannelQuotaItem | null = null;
  for (const window of windows) {
    const percent = getChannelQuotaItemPercent(window);
    if (percent === null) {
      continue;
    }
    if (tightestPercent === null || percent > tightestPercent) {
      tightestPercent = percent;
      tightestWindow = window;
    }
  }

  let primaryText = '';
  let level: ChannelQuotaLevel = 'normal';
  if (tightestPercent !== null) {
    level = higherChannelQuotaLevel(level, channelQuotaLevelForPercent(tightestPercent));
  }

  if (balanceTexts.length > 0) {
    primaryText = balanceTexts.join(' · ');
  } else if (tightestWindow && tightestPercent !== null) {
    const label = tightestWindow.label?.trim() ?? '';
    const percentText = formatChannelQuotaPercent(tightestPercent);
    primaryText = label ? `${label} ${percentText}` : percentText;
  } else {
    const fallbackText = validItems
      .map(formatChannelQuotaItemDisplay)
      .find((text) => text && text !== '—');
    if (fallbackText) {
      primaryText = fallbackText;
    }
  }

  if (!primaryText) {
    primaryText = t('plugins.accounts.quota.errorShort');
    level = 'error';
  }
  if (invalidCount > 0) {
    level = validItems.length > 0
      ? higherChannelQuotaLevel(level, 'warning')
      : 'error';
  }

  return {
    primaryText,
    level,
    hasData: validItems.length > 0,
    hasInvalidItem,
    tooltipLines,
  };
}

interface DescribedQuotaSnapshot {
  level: ChannelQuotaLevel;
  primaryText: string;
  secondaryText: string;
  tooltipLines: string[];
  stale: boolean;
  hasUsableData: boolean;
  abnormal: boolean;
}

function describeChannelQuotaSnapshot(
  entry: ChannelKeyQuotaSnapshot,
  t: TFunction,
): DescribedQuotaSnapshot {
  const itemsSummary = summarizeQuotaItems(entry.items ?? [], t);
  const errorText = entry.error?.trim() ?? '';
  const stale = Boolean(entry.stale);
  let primaryText = itemsSummary.primaryText;
  let level = itemsSummary.level;
  let hasUsableData = itemsSummary.hasData && primaryText !== '';

  if (!hasUsableData) {
    if (!entry.ok || errorText) {
      primaryText = t('plugins.accounts.quota.errorShort');
      level = 'error';
    } else {
      primaryText = t('plugins.accounts.quota.emptyShort');
      level = 'empty';
    }
  } else if (stale) {
    level = higherChannelQuotaLevel(level, 'warning');
  }

  const tooltipLines: string[] = [];
  const plan = entry.plan?.trim() ?? '';
  if (plan) {
    tooltipLines.push(t('plugins.accounts.quota.planLine', { plan }));
  }
  tooltipLines.push(...itemsSummary.tooltipLines);
  if (errorText) {
    if (!hasUsableData) {
      tooltipLines.push(t('plugins.accounts.quota.errorLine', { error: errorText }));
    } else if (stale) {
      tooltipLines.push(t('plugins.accounts.quota.staleReason', { error: errorText }));
    } else {
      tooltipLines.push(t('plugins.accounts.quota.errorLine', { error: errorText }));
    }
  }
  if (stale && entry.updatedAt?.trim()) {
    tooltipLines.push(
      t('plugins.accounts.quota.staleUpdatedAt', { time: entry.updatedAt.trim() }),
    );
  }

  const abnormal = !hasUsableData
    ? (!entry.ok || Boolean(errorText) || itemsSummary.hasInvalidItem)
    : itemsSummary.hasInvalidItem || (Boolean(errorText) && !stale);

  return {
    level,
    primaryText,
    secondaryText: stale ? t('plugins.accounts.quota.stale') : '',
    tooltipLines,
    stale,
    hasUsableData,
    abnormal,
  };
}

/** Single-snapshot summary used by the key manager and batch helpers. */
export function summarizeChannelQuotaSnapshot(
  entry: ChannelKeyQuotaSnapshot,
  t: TFunction,
): ChannelQuotaSummary {
  const described = describeChannelQuotaSnapshot(entry, t);
  const keyLabel = entry.keyPreview?.trim()
    || entry.keyRef
    || t('plugins.accounts.quota.unknownKey');
  const tooltipLines = [
    `${keyLabel} · ${described.primaryText}`,
    ...described.tooltipLines,
  ];
  return {
    level: described.level,
    primaryText: described.primaryText,
    secondaryText: described.secondaryText,
    tooltipLines,
    stale: described.stale,
    entryCount: 1,
  };
}

/**
 * Summarize one custom channel's quota snapshot record.
 *
 * Single-key / account-scoped records show their primary balance or tightest
 * window. Multi-key records sum same-currency available balances, add an
 * `N keys` hint plus stale/failed markers, and list each key in the tooltip.
 */
export function summarizeCustomChannelQuota(
  record: ChannelQuotaRecord | null | undefined,
  t: TFunction,
): ChannelQuotaSummary {
  const entries = record?.entries ?? [];
  if (!record || entries.length === 0) {
    return emptyChannelQuotaSummary();
  }

  if (record.accountScope || entries.length === 1) {
    const entry = record.accountScope
      ? entries.find((item) => item.keyRef === '__account__') ?? entries[0]
      : entries[0];
    const described = describeChannelQuotaSnapshot(entry, t);
    const keyLabel = record.accountScope
      ? t('plugins.accounts.quota.accountLabel')
      : entry.keyPreview?.trim()
        || entry.keyRef
        || t('plugins.accounts.quota.unknownKey');
    const tooltipLines = [
      `${keyLabel} · ${described.primaryText}`,
      ...described.tooltipLines,
    ];
    return {
      level: described.level,
      primaryText: described.primaryText,
      secondaryText: described.secondaryText,
      tooltipLines,
      stale: described.stale,
      entryCount: 1,
    };
  }

  const describedEntries = entries.map((entry) => ({
    entry,
    described: describeChannelQuotaSnapshot(entry, t),
  }));
  const stale = describedEntries.some(({ described }) => described.stale);

  const currencyTotals = new Map<string, { unit: string; total: number }>();
  for (const entry of entries) {
    for (const item of entry.items ?? []) {
      if (item.kind !== 'balance' || item.isValid === false) {
        continue;
      }
      if (typeof item.remaining !== 'number' || !Number.isFinite(item.remaining)) {
        continue;
      }
      const unit = (item.unit ?? '').trim();
      const currencyKey = unit.toUpperCase();
      const current = currencyTotals.get(currencyKey) ?? { unit, total: 0 };
      current.total += item.remaining;
      currencyTotals.set(currencyKey, current);
    }
  }

  let primaryText = Array.from(currencyTotals.values())
    .map(({ unit, total }) => formatChannelQuotaCurrency(total, unit))
    .join(' · ');

  if (!primaryText) {
    let tightestPercent: number | null = null;
    let tightestWindow: ChannelQuotaItem | null = null;
    for (const entry of entries) {
      for (const item of entry.items ?? []) {
        const percent = getChannelQuotaItemPercent(item);
        if (percent === null) {
          continue;
        }
        if (tightestPercent === null || percent > tightestPercent) {
          tightestPercent = percent;
          tightestWindow = item;
        }
      }
    }
    if (tightestWindow && tightestPercent !== null) {
      const label = tightestWindow.label?.trim() ?? '';
      const percentText = formatChannelQuotaPercent(tightestPercent);
      primaryText = label ? `${label} ${percentText}` : percentText;
    }
  }

  const usableCount = describedEntries.filter(({ described }) => described.hasUsableData).length;
  const abnormalCount = describedEntries.filter(({ described }) => described.abnormal).length;
  let level: ChannelQuotaLevel = 'normal';
  for (const { described } of describedEntries) {
    if (described.hasUsableData) {
      level = higherChannelQuotaLevel(level, described.level);
    }
  }
  if (usableCount === 0 && abnormalCount > 0) {
    primaryText = t('plugins.accounts.quota.errorShort');
    level = 'error';
  } else if (usableCount === 0) {
    primaryText = t('plugins.accounts.quota.emptyShort');
    level = 'empty';
  } else {
    if (!primaryText) {
      primaryText = describedEntries
        .map(({ described }) => described.primaryText)
        .find(Boolean) ?? t('plugins.accounts.quota.emptyShort');
    }
    if (abnormalCount > 0) {
      level = higherChannelQuotaLevel(level, 'warning');
    }
    if (stale) {
      level = higherChannelQuotaLevel(level, 'warning');
    }
  }

  const secondaryParts = [
    t('plugins.accounts.quota.keyCount', { count: entries.length }),
  ];
  if (abnormalCount > 0) {
    secondaryParts.push(
      t('plugins.accounts.quota.abnormalCount', { count: abnormalCount }),
    );
  }
  if (stale) {
    secondaryParts.push(t('plugins.accounts.quota.stale'));
  }

  const tooltipLines: string[] = [];
  for (const { entry, described } of describedEntries) {
    const keyLabel = entry.keyPreview?.trim()
      || entry.keyRef
      || t('plugins.accounts.quota.unknownKey');
    tooltipLines.push(
      `${keyLabel} · ${described.primaryText}${described.stale
        ? ` (${t('plugins.accounts.quota.stale')})`
        : ''}`,
    );
    tooltipLines.push(...described.tooltipLines);
  }

  return {
    level,
    primaryText,
    secondaryText: secondaryParts.join(' · '),
    tooltipLines,
    stale,
    entryCount: entries.length,
  };
}

function pluginWindowPercent(window: PluginUsageWindow): number | null {
  if (typeof window.used === 'number' && Number.isFinite(window.used)) {
    return Math.min(100, Math.max(0, window.used));
  }
  if (window.limit > 0) {
    return Math.min(100, Math.max(0, (window.amount / window.limit) * 100));
  }
  return null;
}

interface DescribedPluginAccountQuota {
  label: string;
  primaryText: string;
  level: ChannelQuotaLevel;
  tooltipLines: string[];
  tightestPercent: number | null;
  balanceText: string;
  windowText: string;
  hasUsableData: boolean;
  abnormal: boolean;
}

function describePluginAccountQuota(
  account: PluginAccountSummary,
  t: TFunction,
): DescribedPluginAccountQuota | null {
  const quota = account.quota;
  if (!quota) {
    return null;
  }
  const label = account.displayName?.trim()
    || account.account
    || t('plugins.accounts.quota.unknownAccount');
  const errorText = quota.error?.trim() ?? '';
  let tightestPercent: number | null = null;
  let tightestWindow: PluginUsageWindow | null = null;
  for (const window of quota.windows ?? []) {
    const percent = pluginWindowPercent(window);
    if (percent === null) {
      continue;
    }
    if (tightestPercent === null || percent > tightestPercent) {
      tightestPercent = percent;
      tightestWindow = window;
    }
  }
  const balanceText = quota.balance?.trim() ?? '';
  const windowName = tightestWindow
    ? (tightestWindow.name?.trim()
      || tightestWindow.family?.trim()
      || tightestWindow.pool?.trim()
      || tightestWindow.model?.trim()
      || '')
    : '';
  const windowText = tightestWindow && tightestPercent !== null
    ? [windowName, `${Math.round(tightestPercent)}%`].filter(Boolean).join(' ')
    : '';
  const abnormal = Boolean(errorText);
  const hasUsableData = !abnormal && Boolean(balanceText || windowText);

  let primaryText = balanceText || windowText;
  let level = channelQuotaLevelForPercent(tightestPercent);
  if (errorText) {
    level = 'error';
    if (!primaryText) {
      primaryText = t('plugins.accounts.quota.errorShort');
    }
  } else if (!primaryText) {
    level = 'empty';
    primaryText = t('plugins.accounts.quota.emptyShort');
  }

  const tooltipLines: string[] = [];
  if (quota.plan?.trim()) {
    tooltipLines.push(t('plugins.accounts.quota.planLine', { plan: quota.plan.trim() }));
  }
  if (balanceText) {
    tooltipLines.push(`${t('plugins.accounts.quota.balanceLabel')}: ${balanceText}`);
  }
  for (const window of quota.windows ?? []) {
    const percent = pluginWindowPercent(window);
    const percentText = percent === null ? '' : `${Math.round(percent)}%`;
    const name = window.name?.trim()
      || window.family?.trim()
      || window.pool?.trim()
      || window.model?.trim()
      || '';
    const amountText = window.limit > 0
      ? `${formatChannelQuotaNumber(window.amount)} / ${formatChannelQuotaNumber(window.limit)} ${window.unit}`.trim()
      : window.amount > 0
        ? `${formatChannelQuotaNumber(window.amount)} ${window.unit}`.trim()
        : '';
    const detail = [name, percentText || window.display?.trim(), amountText]
      .filter(Boolean)
      .join(' · ');
    if (detail) {
      tooltipLines.push(detail);
    }
  }
  if (errorText) {
    tooltipLines.push(t('plugins.accounts.quota.errorLine', { error: errorText }));
  }

  return {
    label,
    primaryText,
    level,
    tooltipLines,
    tightestPercent,
    balanceText,
    windowText,
    hasUsableData,
    abnormal,
  };
}

/**
 * Anchored single-value balance matcher.
 *
 * Called-out currency symbols, an optional leading/trailing minus sign,
 * thousands separators and a unit suffix are accepted; slashes, digits in the
 * suffix and percentage signs reject compound text such as `250 / 500 魔粒`.
 */
const PLUGIN_BALANCE_PATTERN =
  /^(?<signBefore>-)?(?<prefix>[^\d\s+/-]*)(?<signAfter>-)?(?<number>(?:\d{1,3}(?:,\d{3})+|\d+)(?:\.\d+)?)(?<suffix>[^\d/%]*)$/;

/** Magnitude abbreviations cannot be summed safely without unit conversion. */
const PLUGIN_BALANCE_SCALE_SUFFIX_PATTERN = /^\s*(?:[kmb](?:\b|[^a-z])|[万亿])/i;

interface ParsedPluginBalance {
  value: number;
  prefix: string;
  suffix: string;
  groupKey: string;
}

function parsePluginBalance(raw: string): ParsedPluginBalance | null {
  const trimmed = raw.trim();
  if (!trimmed) {
    return null;
  }
  const groups = PLUGIN_BALANCE_PATTERN.exec(trimmed)?.groups;
  const signBefore = groups?.signBefore ?? '';
  const signAfter = groups?.signAfter ?? '';
  if (!groups || (signBefore && signAfter)) {
    return null;
  }
  const prefix = groups.prefix ?? '';
  const suffix = groups.suffix ?? '';
  if (PLUGIN_BALANCE_SCALE_SUFFIX_PATTERN.test(suffix)) {
    return null;
  }
  const magnitude = Number((groups.number ?? '').replace(/,/g, ''));
  if (!Number.isFinite(magnitude)) {
    return null;
  }
  return {
    value: signBefore || signAfter ? -magnitude : magnitude,
    prefix,
    suffix,
    groupKey: `${prefix.trim().toUpperCase()}\u0000${suffix.trim().toUpperCase()}`,
  };
}

interface PluginBalanceGroup {
  prefix: string;
  suffix: string;
  total: number;
  count: number;
  originalText: string;
}

/**
 * Sum top-level plugin account balance texts grouped by currency prefix and
 * unit suffix. A one-account group keeps its original text verbatim; bigger
 * groups are summed with float rounding and formatted compactly. Unparseable
 * texts never join a numeric sum and only fall back to the first original
 * text when nothing is parseable at all.
 */
export function summarizePluginAccountBalances(balances: readonly string[]): string {
  const groups = new Map<string, PluginBalanceGroup>();
  let firstUnparsedText = '';
  for (const balance of balances) {
    const trimmed = balance.trim();
    if (!trimmed) {
      continue;
    }
    const parsed = parsePluginBalance(trimmed);
    if (!parsed) {
      if (!firstUnparsedText) {
        firstUnparsedText = trimmed;
      }
      continue;
    }
    const existing = groups.get(parsed.groupKey);
    if (existing) {
      existing.total += parsed.value;
      existing.count += 1;
      continue;
    }
    groups.set(parsed.groupKey, {
      prefix: parsed.prefix,
      suffix: parsed.suffix,
      total: parsed.value,
      count: 1,
      originalText: trimmed,
    });
  }
  if (groups.size === 0) {
    return firstUnparsedText;
  }
  return Array.from(groups.values())
    .map((group) => {
      if (group.count === 1) {
        return group.originalText;
      }
      const convergedTotal = Math.round(group.total * 1e6) / 1e6;
      const formattedNumber = formatChannelQuotaNumber(convergedTotal);
      const isNegative = formattedNumber.startsWith('-');
      const magnitudeText = isNegative ? formattedNumber.slice(1) : formattedNumber;
      return `${isNegative ? '-' : ''}${group.prefix}${magnitudeText}${group.suffix}`;
    })
    .join(' · ');
}

/**
 * Aggregate all signed-in plugin accounts' persisted quota into one compact
 * summary. Enabled accounts drive the summed balance, tightest window and
 * status level (falling back to every account when all are disabled); every
 * account, including disabled and unqueried ones, is listed in the tooltip.
 */
export function summarizePluginChannelQuota(
  accounts: readonly PluginAccountSummary[],
  t: TFunction,
): ChannelQuotaSummary {
  if (accounts.length === 0) {
    return emptyChannelQuotaSummary();
  }
  const described = accounts.map((account) => ({
    account,
    label: account.displayName?.trim()
      || account.account
      || t('plugins.accounts.quota.unknownAccount'),
    quotaSummary: describePluginAccountQuota(account, t),
  }));

  const quotaSummaries = described
    .map((entry) => entry.quotaSummary)
    .filter((entry): entry is DescribedPluginAccountQuota => Boolean(entry));
  if (quotaSummaries.length === 0) {
    return emptyChannelQuotaSummary();
  }

  const enabledAccounts = accounts.filter((account) => account.enabled);
  const scopeEntries = enabledAccounts.length > 0
    ? described.filter((entry) => entry.account.enabled)
    : described;
  const scopeQuotaSummaries = scopeEntries
    .map((entry) => entry.quotaSummary)
    .filter((entry): entry is DescribedPluginAccountQuota => Boolean(entry));

  const usableSummaries = scopeQuotaSummaries.filter((entry) => entry.hasUsableData);
  const abnormalCount = scopeQuotaSummaries.filter((entry) => entry.abnormal).length;
  const usableCount = usableSummaries.length;

  let primaryText = '';
  let level: ChannelQuotaLevel = 'empty';
  if (usableCount > 0) {
    level = 'normal';
    const balanceText = summarizePluginAccountBalances(
      usableSummaries.map((entry) => entry.balanceText),
    );
    if (balanceText) {
      primaryText = balanceText;
    } else {
      let tightestSummary: DescribedPluginAccountQuota | null = null;
      for (const summary of usableSummaries) {
        if (summary.tightestPercent === null) {
          continue;
        }
        if (
          tightestSummary === null
          || summary.tightestPercent > (tightestSummary.tightestPercent ?? -1)
        ) {
          tightestSummary = summary;
        }
      }
      primaryText = tightestSummary?.windowText ?? '';
    }
    for (const summary of usableSummaries) {
      level = higherChannelQuotaLevel(level, summary.level);
    }
    if (abnormalCount > 0) {
      level = higherChannelQuotaLevel(level, 'warning');
    }
  } else if (abnormalCount > 0) {
    primaryText = t('plugins.accounts.quota.errorShort');
    level = 'error';
  }

  const tooltipLines: string[] = [];
  for (const { label, quotaSummary } of described) {
    if (!quotaSummary) {
      tooltipLines.push(`${label} · ${t('plugins.accounts.quota.notQueried')}`);
      continue;
    }
    tooltipLines.push(`${label} · ${quotaSummary.primaryText}`);
    tooltipLines.push(...quotaSummary.tooltipLines);
  }

  const isEmpty = level === 'empty';
  const secondaryParts: string[] = [];
  if (scopeEntries.length > 1) {
    secondaryParts.push(
      t('plugins.accounts.quota.accountCount', { count: scopeEntries.length }),
    );
  }
  if (usableCount > 0 && abnormalCount > 0) {
    secondaryParts.push(
      t('plugins.accounts.quota.abnormalCount', { count: abnormalCount }),
    );
  }

  return {
    level,
    primaryText: isEmpty ? '' : primaryText,
    secondaryText: isEmpty ? '' : secondaryParts.join(' · '),
    tooltipLines,
    stale: false,
    entryCount: scopeQuotaSummaries.length,
  };
}

/**
 * Mirror the backend `api_key_preview` format (`sk-a...mnop`) for matching
 * quota snapshots when WebCrypto key refs are unavailable.
 */
export function formatChannelQuotaKeyPreview(apiKey: string): string {
  const key = apiKey.trim();
  const characters = Array.from(key);
  if (characters.length === 0 || characters.length <= 8) {
    return '••••';
  }
  return `${characters.slice(0, 4).join('')}...${characters.slice(-4).join('')}`;
}

/**
 * Compute the stable key reference (`sha256(key)[..16]`) used by the backend's
 * quota cache. Uses WebCrypto so the plaintext key never leaves the webview.
 */
export async function computeChannelKeyRef(apiKey: string): Promise<string> {
  const subtle = globalThis.crypto?.subtle;
  if (!subtle) {
    throw new Error('WebCrypto SHA-256 is unavailable');
  }
  const payload = new TextEncoder().encode(apiKey);
  const digest = await subtle.digest('SHA-256', payload);
  return Array.from(new Uint8Array(digest).slice(0, 8))
    .map((byte) => byte.toString(16).padStart(2, '0'))
    .join('');
}

/** Resolve the cached snapshot for one plaintext key: SHA-256 ref first, preview fallback. */
export function matchChannelQuotaEntryForKey(
  apiKey: string,
  keyRefByKey: ReadonlyMap<string, string>,
  entries: readonly ChannelKeyQuotaSnapshot[],
): ChannelKeyQuotaSnapshot | null {
  const keyRef = keyRefByKey.get(apiKey);
  if (keyRef) {
    const byRef = entries.find((entry) => entry.keyRef === keyRef);
    if (byRef) {
      return byRef;
    }
  }
  const preview = formatChannelQuotaKeyPreview(apiKey);
  return entries.find((entry) => entry.keyPreview === preview) ?? null;
}
