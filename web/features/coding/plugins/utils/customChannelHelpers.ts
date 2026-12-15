/**
 * Pure helpers behind the custom-channel UI.
 *
 * Custom channels live in the plugin database but are not served by a plugin
 * package. They are projected into the same `PluginProviderRow` shape the rest
 * of the plugin center already understands, so the accounts table, the
 * add-to-CLI flow and the model router can treat them as normal channels.
 *
 * Everything here is deterministic and dependency-free (type-only imports) so
 * it can be unit tested without React, Tauri or the Bun host.
 */

import type { TFunction } from 'i18next';
import type { PresetModel } from '@/constants/presetModels';
import type {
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
  PluginProviderModel,
  PluginProviderRow,
  ReasoningEffortMappingRule,
} from '@/services';

/** Patch the model editor emits for the persisted auto-sync settings. */
export interface CustomChannelAutoSyncPatch {
  autoSyncModels?: boolean;
  autoSyncModelPattern?: string;
}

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
};

/** Protocol choices shown in the editor, in a stable display order. */
export const CUSTOM_CHANNEL_PROTOCOLS: readonly CustomChannelProtocol[] = [
  'openai-chat',
  'openai-responses',
  'anthropic',
  'gemini',
];

/** Default upstream path each protocol uses when no override supplies one. */
export const CUSTOM_CHANNEL_PROTOCOL_DEFAULT_PATHS: Readonly<
  Record<CustomChannelProtocol, string>
> = {
  'openai-chat': '/v1/chat/completions',
  'openai-responses': '/v1/responses',
  anthropic: '/v1/messages',
  gemini: '/v1beta/models/{model}:generateContent',
};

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
 * with `/` so it can never smuggle a second origin.
 */
export function validateCustomChannelEndpointOverride(
  existing: readonly Pick<CustomChannelEndpointOverride, 'protocol'>[],
  draft: CustomChannelEndpointDraft,
): CustomChannelEndpointValidationIssue | null {
  if (!draft.protocol) {
    return 'protocolRequired';
  }
  if (existing.some((endpoint) => endpoint.protocol === draft.protocol)) {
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
  for (const protocol of CUSTOM_CHANNEL_PROTOCOLS) {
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
];

/** npm group that supplies quick-add preset models for one protocol. */
const PROTOCOL_PRESET_NPM: Readonly<Record<CustomChannelProtocol, string>> = {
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
      return false;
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
  | 'status';

export const CHANNEL_OPTIONAL_COLUMNS: readonly ChannelOptionalColumnKey[] = [
  'source',
  'tags',
  'endpoints',
  'account',
  'status',
];

export type ChannelColumnVisibility = Record<ChannelOptionalColumnKey, boolean>;

export const DEFAULT_CHANNEL_COLUMN_VISIBILITY: ChannelColumnVisibility = {
  source: true,
  tags: true,
  endpoints: true,
  account: true,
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

const CHANNEL_TABLE_COLUMN_GAP = 10;
const CHANNEL_TABLE_HORIZONTAL_PADDING = 28;
const CHANNEL_TABLE_CHANNEL_MIN_WIDTH = 200;
const CHANNEL_TABLE_ACTIONS_MIN_WIDTH = 196;
const CHANNEL_TABLE_BULK_CHECKBOX_WIDTH = 28;

const CHANNEL_TABLE_FIXED_CHANNEL_TRACK = `minmax(${CHANNEL_TABLE_CHANNEL_MIN_WIDTH}px, 1.8fr)`;
const CHANNEL_TABLE_FIXED_ACTIONS_TRACK = 'minmax(196px, auto)';

const CHANNEL_OPTIONAL_COLUMN_LAYOUT: Readonly<
  Record<ChannelOptionalColumnKey, { track: string; minWidth: number }>
> = {
  source: { track: '68px', minWidth: 68 },
  tags: { track: 'minmax(124px, 1.05fr)', minWidth: 124 },
  endpoints: { track: '120px', minWidth: 120 },
  account: { track: 'minmax(144px, 1.15fr)', minWidth: 144 },
  status: { track: '68px', minWidth: 68 },
};

/**
 * Build the accounts table grid template for the currently visible columns.
 *
 * Hidden columns drop out of both the track list and the minimum width, so
 * hiding enough columns stops the table from forcing a horizontal scrollbar.
 */
export function buildChannelTableGridLayout(
  visibility: ChannelColumnVisibility,
  bulkMode: boolean,
): { gridTemplateColumns: string; minWidth: number } {
  const normalized = normalizeChannelColumnVisibility(visibility);
  const tracks: string[] = [];
  const minWidths: number[] = [];
  if (bulkMode) {
    tracks.push(`${CHANNEL_TABLE_BULK_CHECKBOX_WIDTH}px`);
    minWidths.push(CHANNEL_TABLE_BULK_CHECKBOX_WIDTH);
  }
  tracks.push(CHANNEL_TABLE_FIXED_CHANNEL_TRACK);
  minWidths.push(CHANNEL_TABLE_CHANNEL_MIN_WIDTH);
  for (const column of CHANNEL_OPTIONAL_COLUMNS) {
    if (!normalized[column]) {
      continue;
    }
    const layout = CHANNEL_OPTIONAL_COLUMN_LAYOUT[column];
    tracks.push(layout.track);
    minWidths.push(layout.minWidth);
  }
  tracks.push(CHANNEL_TABLE_FIXED_ACTIONS_TRACK);
  minWidths.push(CHANNEL_TABLE_ACTIONS_MIN_WIDTH);

  const minWidth = minWidths.reduce((sum, width) => sum + width, 0)
    + CHANNEL_TABLE_HORIZONTAL_PADDING
    + CHANNEL_TABLE_COLUMN_GAP * Math.max(0, tracks.length - 1);
  return {
    gridTemplateColumns: tracks.join(' '),
    minWidth,
  };
}

/**
 * Preset models offered for one protocol, deduped by ID in JSON order.
 *
 * The map is passed in rather than imported so tests and callers can use the
 * live `PRESET_MODELS` object without this module depending on app startup.
 */
export function collectPresetModelsForProtocol(
  presetModelsByNpm: Record<string, PresetModel[]>,
  protocol: CustomChannelProtocol,
): PresetModel[] {
  const npm = PROTOCOL_PRESET_NPM[protocol];
  const seen = new Set<string>();
  const presets: PresetModel[] = [];
  for (const preset of presetModelsByNpm[npm] ?? []) {
    const id = preset.id.trim();
    const key = id.toLowerCase();
    if (!id || seen.has(key)) {
      continue;
    }
    seen.add(key);
    presets.push(preset);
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
